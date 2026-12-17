//! Axum-backed HTTP, SSE, and WebSocket transport replacing vendored `tiny_http`.
use axum::{
    body::{Body, Bytes},
    extract::{
        ws::{Message, Utf8Bytes, WebSocket, WebSocketUpgrade},
        FromRequestParts, State,
    },
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode},
    response::IntoResponse,
    routing::any,
    Router,
};
use http_body::Frame;
use serde_json::json;
use std::{
    collections::VecDeque,
    fmt,
    io::{self, Read, Write},
    net::{SocketAddr, TcpListener, ToSocketAddrs},
    pin::Pin,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Condvar, Mutex, OnceLock,
    },
    task::{Context, Poll},
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};

/// Accommodates 64 MiB upload payloads plus multipart framing (`ui_uploads::MAX_BYTES`).
const MAX_REQUEST_BODY: usize = 64 * 1024 * 1024 + 32 * 1024;
const STREAM_CHANNEL_CAPACITY: usize = 32;
const WS_CHANNEL_CAPACITY: usize = 512;

pub(crate) fn runtime() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .worker_threads(4)
            .max_blocking_threads(512)
            .thread_name("kageha-http")
            .build()
            .expect("failed to build HTTP Tokio runtime")
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ListenAddr(pub(crate) SocketAddr);

impl ListenAddr {
    pub(crate) fn to_ip(self) -> Option<SocketAddr> {
        Some(self.0)
    }
}

impl fmt::Display for ListenAddr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Method {
    Get,
    Post,
    Put,
    Delete,
    Patch,
    Head,
    Options,
    NonStandard(String),
}

impl Method {
    fn from_http(method: &axum::http::Method) -> Self {
        match *method {
            axum::http::Method::GET => Self::Get,
            axum::http::Method::POST => Self::Post,
            axum::http::Method::PUT => Self::Put,
            axum::http::Method::DELETE => Self::Delete,
            axum::http::Method::PATCH => Self::Patch,
            axum::http::Method::HEAD => Self::Head,
            axum::http::Method::OPTIONS => Self::Options,
            _ => Self::NonStandard(method.as_str().to_owned()),
        }
    }

    pub(crate) fn as_str(&self) -> &str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Delete => "DELETE",
            Self::Patch => "PATCH",
            Self::Head => "HEAD",
            Self::Options => "OPTIONS",
            Self::NonStandard(s) => s.as_str(),
        }
    }
}

impl fmt::Display for Method {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Debug)]
pub(crate) struct HeaderField(String);

impl HeaderField {
    pub(crate) fn equiv(&self, other: &str) -> bool {
        self.0.eq_ignore_ascii_case(other)
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Header {
    pub(crate) field: HeaderField,
    pub(crate) value: String,
}

impl Header {
    pub(crate) fn from_bytes(
        name: impl AsRef<[u8]>,
        value: impl AsRef<[u8]>,
    ) -> Result<Self, ()> {
        let name = std::str::from_utf8(name.as_ref()).map_err(|_| ())?;
        let value = std::str::from_utf8(value.as_ref()).map_err(|_| ())?;
        HeaderName::from_bytes(name.as_bytes()).map_err(|_| ())?;
        HeaderValue::from_str(value).map_err(|_| ())?;
        Ok(Self {
            field: HeaderField(name.to_owned()),
            value: value.to_owned(),
        })
    }
}

enum ResponseBody {
    Bytes(Vec<u8>),
    File(std::fs::File),
    Stream(mpsc::Receiver<Bytes>),
}

pub(crate) struct Response {
    status: u16,
    headers: Vec<Header>,
    body: ResponseBody,
}

impl Response {
    pub(crate) fn empty(status: u16) -> Self {
        Self::from_data(Vec::new()).with_status_code(status)
    }

    pub(crate) fn from_string(text: impl Into<String>) -> Self {
        Self::from_data(text.into().into_bytes())
    }

    pub(crate) fn from_data(data: impl Into<Vec<u8>>) -> Self {
        Self {
            status: 200,
            headers: Vec::new(),
            body: ResponseBody::Bytes(data.into()),
        }
    }

    pub(crate) fn from_file(file: std::fs::File) -> Self {
        Self {
            status: 200,
            headers: Vec::new(),
            body: ResponseBody::File(file),
        }
    }

    pub(crate) fn with_status_code(mut self, status: u16) -> Self {
        self.status = status;
        self
    }

    pub(crate) fn with_header(mut self, header: Header) -> Self {
        self.headers.push(header);
        self
    }

    pub(crate) fn add_header(&mut self, header: Header) {
        self.headers.push(header);
    }

    fn into_axum(self) -> axum::response::Response {
        let status = StatusCode::from_u16(self.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let mut header_map = HeaderMap::new();
        for header in self.headers {
            if let (Ok(name), Ok(val)) = (
                HeaderName::from_bytes(header.field.0.as_bytes()),
                HeaderValue::from_str(&header.value),
            ) {
                header_map.append(name, val);
            }
        }
        let body = match self.body {
            ResponseBody::Bytes(bytes) => Body::from(bytes),
            ResponseBody::Stream(rx) => Body::new(ChannelBody(rx)),
            ResponseBody::File(mut file) => {
                let len = file.metadata().map(|m| m.len()).unwrap_or(0);
                if len <= 2 * 1024 * 1024 {
                    let mut buf = Vec::with_capacity(len as usize);
                    if file.read_to_end(&mut buf).is_err() {
                        return (StatusCode::INTERNAL_SERVER_ERROR, "file read error").into_response();
                    }
                    Body::from(buf)
                } else {
                    let (tx, rx) = mpsc::channel(STREAM_CHANNEL_CAPACITY);
                    runtime().spawn_blocking(move || {
                        let mut buf = [0u8; 64 * 1024];
                        loop {
                            match file.read(&mut buf) {
                                Ok(0) | Err(_) => break,
                                Ok(n) => {
                                    if tx.blocking_send(Bytes::copy_from_slice(&buf[..n])).is_err() {
                                        break;
                                    }
                                }
                            }
                        }
                    });
                    Body::new(ChannelBody(rx))
                }
            }
        };
        (status, header_map, body).into_response()
    }
}

struct ChannelBody(mpsc::Receiver<Bytes>);

impl http_body::Body for ChannelBody {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        self.0.poll_recv(cx).map(|chunk| chunk.map(|bytes| Ok(Frame::data(bytes))))
    }
}

pub(crate) struct StreamWriter {
    tx: mpsc::Sender<Bytes>,
}

impl Write for StreamWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        self.tx
            .blocking_send(Bytes::copy_from_slice(buf))
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "client disconnected"))?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.tx.is_closed() {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "client disconnected"));
        }
        Ok(())
    }
}

pub(crate) struct WsConnection {
    pub(crate) in_rx: mpsc::Receiver<io::Result<(u8, Vec<u8>)>>,
    pub(crate) out_tx: mpsc::Sender<(u8, Vec<u8>)>,
}

impl WsConnection {
    pub(crate) fn recv(&mut self) -> io::Result<Option<(u8, Vec<u8>)>> {
        self.in_rx.blocking_recv().transpose()
    }

    pub(crate) fn send(&mut self, opcode: u8, payload: &[u8]) -> io::Result<()> {
        self.out_tx
            .blocking_send((opcode, payload.to_vec()))
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "WebSocket client disconnected"))
    }
}

enum ReplyKind {
    Response(Response),
    WebSocket(oneshot::Sender<WsConnection>),
}

pub(crate) struct Request {
    method: Method,
    url: String,
    headers: Vec<Header>,
    body: io::Cursor<Vec<u8>>,
    reply: oneshot::Sender<ReplyKind>,
    ws_available: bool,
}

impl Request {
    pub(crate) fn method(&self) -> &Method {
        &self.method
    }

    pub(crate) fn url(&self) -> &str {
        &self.url
    }

    pub(crate) fn headers(&self) -> &[Header] {
        &self.headers
    }

    pub(crate) fn as_reader(&mut self) -> &mut io::Cursor<Vec<u8>> {
        &mut self.body
    }

    pub(crate) fn body_length(&self) -> Option<usize> {
        Some(self.body.get_ref().len())
    }

    pub(crate) fn respond(self, response: Response) -> io::Result<()> {
        let _ = self.reply.send(ReplyKind::Response(response));
        Ok(())
    }

    pub(crate) fn into_stream_writer(self, status: u16, headers: &[(&str, &str)]) -> StreamWriter {
        let (tx, rx) = mpsc::channel(STREAM_CHANNEL_CAPACITY);
        let headers = headers.iter().filter_map(|&(k, v)| Header::from_bytes(k, v).ok()).collect();
        let _ = self.respond(Response { status, headers, body: ResponseBody::Stream(rx) });
        StreamWriter { tx }
    }

    pub(crate) fn upgrade_ws(self) -> io::Result<Option<WsConnection>> {
        if !self.ws_available {
            self.respond(
                Response::from_string(json!({"error":"Missing Sec-WebSocket-Key"}).to_string())
                    .with_status_code(400)
                    .with_header(Header::from_bytes("Content-Type", "application/json").unwrap()),
            )?;
            return Ok(None);
        }
        let (bridge_tx, bridge_rx) = oneshot::channel();
        let _ = self.reply.send(ReplyKind::WebSocket(bridge_tx));
        bridge_rx.blocking_recv().map(Some).map_err(|_| io::Error::new(
            io::ErrorKind::BrokenPipe, "WebSocket upgrade closed before handshake completed",
        ))
    }
}

async fn bridge_ws(mut ws: WebSocket, tx: oneshot::Sender<WsConnection>) {
    let (in_tx, in_rx) = mpsc::channel(WS_CHANNEL_CAPACITY);
    let (out_tx, mut out_rx) = mpsc::channel::<(u8, Vec<u8>)>(WS_CHANNEL_CAPACITY);
    if tx.send(WsConnection { in_rx, out_tx }).is_err() {
        return;
    }
    let error = loop {
        tokio::select! {
            incoming = ws.recv() => {
                let frame = match incoming {
                    Some(Ok(Message::Text(text))) => (0x1, text.as_bytes().to_vec()),
                    Some(Ok(Message::Binary(bin))) => (0x2, bin.to_vec()),
                    Some(Ok(Message::Ping(_))) => continue,
                    Some(Ok(Message::Pong(p))) => (0xA, p.to_vec()),
                    Some(Ok(Message::Close(frame))) => (0x8, frame.map(|f| format!("{} {}", f.code, f.reason).into_bytes()).unwrap_or_default()),
                    Some(Err(err)) => break err,
                    None => return,
                };
                let closing = frame.0 == 0x8;
                if in_tx.send(Ok(frame)).await.is_err() || closing { return; }
            }
            outgoing = out_rx.recv() => {
                let msg = match outgoing {
                    Some((0x1, data)) => {
                        let Ok(text) = Utf8Bytes::try_from(data) else { continue };
                        Message::Text(text)
                    },
                    Some((0x2, data)) => Message::Binary(Bytes::from(data)),
                    Some((0x9, data)) => Message::Ping(Bytes::from(data)),
                    Some((0x8, _)) | None => {
                        let _ = ws.send(Message::Close(None)).await;
                        return;
                    }
                    _ => continue,
                };
                if let Err(err) = ws.send(msg).await { break err; }
            }
        }
    };
    drop(out_rx);
    let _ = in_tx.send(Err(io::Error::other(format!("Browser WebSocket: {error}")))).await;
}

enum Dispatch {
    Handler(Arc<dyn Fn(Request) + Send + Sync>),
    Queue {
        items: Mutex<VecDeque<Request>>,
        ready: Condvar,
        closed: AtomicBool,
    },
}

async fn handle_axum(
    State(inner): State<Arc<Dispatch>>,
    req: axum::extract::Request,
) -> axum::response::Response {
    let (mut parts, body) = req.into_parts();
    let ws = WebSocketUpgrade::from_request_parts(&mut parts, &inner).await.ok();
    let method = Method::from_http(&parts.method);
    let url = parts
        .uri
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or_else(|| parts.uri.path())
        .to_owned();
    let headers: Vec<Header> = parts
        .headers
        .iter()
        .filter_map(|(k, v)| v.to_str().ok().and_then(|s| Header::from_bytes(k.as_str(), s).ok()))
        .collect();
    let body_bytes = if ws.is_some() {
        Vec::new()
    } else {
        match axum::body::to_bytes(body, MAX_REQUEST_BODY).await {
            Ok(bytes) => bytes.to_vec(),
            Err(_) => {
                return (
                    StatusCode::PAYLOAD_TOO_LARGE,
                    axum::Json(json!({"error":"request body too large"})),
                )
                    .into_response();
            }
        }
    };
    let (reply_tx, reply_rx) = oneshot::channel();
    let request = Request {
        method,
        url,
        headers,
        body: io::Cursor::new(body_bytes),
        reply: reply_tx,
        ws_available: ws.is_some(),
    };
    match inner.as_ref() {
        Dispatch::Handler(handler) => {
            let handler = Arc::clone(handler);
            runtime().spawn_blocking(move || handler(request));
        }
        Dispatch::Queue { items, ready, .. } => {
            if let Ok(mut guard) = items.lock() {
                guard.push_back(request);
                ready.notify_one();
            }
        }
    }
    match reply_rx.await {
        Ok(ReplyKind::Response(response)) => response.into_axum(),
        Ok(ReplyKind::WebSocket(bridge_tx)) => match ws {
            Some(upgrade) => upgrade.on_upgrade(move |socket| bridge_ws(socket, bridge_tx)),
            None => StatusCode::BAD_REQUEST.into_response(),
        },
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

pub(crate) struct Server {
    addr: SocketAddr,
    inner: Arc<Dispatch>,
    // Dropping the last server closes the channel and wakes graceful shutdown.
    _shutdown: oneshot::Sender<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.unblock();
    }
}

impl Server {
    fn start_listener(std_listener: TcpListener, dispatch: Dispatch) -> io::Result<(Self, std::sync::mpsc::Receiver<()>)> {
        std_listener.set_nonblocking(true)?;
        let addr = std_listener.local_addr()?;
        let inner = Arc::new(dispatch);
        let router = Router::new().fallback(any(handle_axum)).with_state(Arc::clone(&inner));
        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let rt = runtime();
        let _guard = rt.enter();
        let listener = tokio::net::TcpListener::from_std(std_listener)?;
        rt.spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(async move {
                    let _ = shutdown_rx.await;
                })
                .await;
            let _ = done_tx.send(());
        });
        Ok((Self { addr, inner, _shutdown: shutdown_tx }, done_rx))
    }

    #[cfg(test)]
    pub(crate) fn http(bind: impl ToSocketAddrs) -> io::Result<Self> {
        let std_listener = TcpListener::bind(bind)?;
        Self::from_listener(std_listener, None)
    }

    pub(crate) fn from_listener(listener: TcpListener, _config: Option<()>) -> io::Result<Self> {
        Self::start_listener(
            listener,
            Dispatch::Queue {
                items: Mutex::new(VecDeque::new()),
                ready: Condvar::new(),
                closed: AtomicBool::new(false),
            },
        ).map(|(server, _)| server)
    }

    /// Runs `handler` per incoming HTTP/SSE/WebSocket request on Tokio's blocking pool while
    /// keeping idle HTTP/1.1 keep-alive connections asynchronous with zero blocked threads.
    pub(crate) fn serve_with<F>(
        bind: impl ToSocketAddrs,
        handler: F,
    ) -> io::Result<(Self, std::sync::mpsc::Receiver<()>)>
    where
        F: Fn(Request) + Send + Sync + 'static,
    {
        Self::start_listener(TcpListener::bind(bind)?, Dispatch::Handler(Arc::new(handler)))
    }

    pub(crate) fn server_addr(&self) -> ListenAddr {
        ListenAddr(self.addr)
    }

    pub(crate) fn unblock(&self) {
        if let Dispatch::Queue { items, ready, closed } = self.inner.as_ref() {
            closed.store(true, Ordering::SeqCst);
            if let Ok(_guard) = items.lock() {
                ready.notify_all();
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn incoming_requests(&self) -> impl Iterator<Item = Request> + '_ {
        std::iter::from_fn(move || self.recv().ok())
    }

    #[cfg(test)]
    pub(crate) fn try_recv(&self) -> io::Result<Option<Request>> {
        self.recv_timeout(Duration::ZERO)
    }

    #[cfg(test)]
    pub(crate) fn recv(&self) -> io::Result<Request> {
        self.receive(None)?.ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "server unblocked"))
    }

    pub(crate) fn recv_timeout(&self, timeout: Duration) -> io::Result<Option<Request>> {
        self.receive(Some(timeout))
    }

    fn receive(&self, timeout: Option<Duration>) -> io::Result<Option<Request>> {
        let Dispatch::Queue { items, ready, closed } = self.inner.as_ref() else {
            return Err(io::Error::other("Server is in callback mode"));
        };
        let poisoned = || io::Error::other("Server queue poisoned");
        let guard = items.lock().map_err(|_| poisoned())?;
        let waiting = |queue: &mut VecDeque<Request>| queue.is_empty() && !closed.load(Ordering::SeqCst);
        let mut queue = match timeout {
            Some(limit) => ready.wait_timeout_while(guard, limit, waiting).map_err(|_| poisoned())?.0,
            None => ready.wait_while(guard, waiting).map_err(|_| poisoned())?,
        };
        Ok(queue.pop_front())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};

    #[test]
    fn axum_server_handles_keepalive_multi_cookie_and_sse_flush() {
        let server = Arc::new(Server::http("127.0.0.1:0").unwrap());
        let addr = server.server_addr();
        let srv = Arc::clone(&server);
        std::thread::spawn(move || {
            for _ in 0..3 {
                let req = srv.recv().unwrap();
                match req.url() {
                    "/logout" => {
                        let resp = Response::from_string("")
                            .with_status_code(303)
                            .with_header(Header::from_bytes("Set-Cookie", "a=1; Path=/").unwrap())
                            .with_header(Header::from_bytes("Set-Cookie", "b=2; Path=/").unwrap());
                        req.respond(resp).unwrap();
                    }
                    "/events" => {
                        let mut writer = req.into_stream_writer(
                            200,
                            &[("Content-Type", "text/event-stream"), ("Cache-Control", "no-store")],
                        );
                        writer.write_all(b"event: ready\ndata: {}\n\n").unwrap();
                        writer.flush().unwrap();
                        std::thread::sleep(Duration::from_millis(50));
                        writer.write_all(b"event: done\ndata: {}\n\n").unwrap();
                        writer.flush().unwrap();
                    }
                    other => {
                        let body = format!("echo:{other}");
                        req.respond(Response::from_string(body)).unwrap();
                    }
                }
            }
        });

        let client = reqwest::blocking::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
        let r1 = client.get(format!("http://{addr}/logout")).send().unwrap();
        assert_eq!(r1.status(), 303);
        let cookies: Vec<_> = r1.headers().get_all("set-cookie").iter().map(|v| v.to_str().unwrap().to_owned()).collect();
        assert_eq!(cookies, vec!["a=1; Path=/", "b=2; Path=/"]);

        let r2 = client.get(format!("http://{addr}/hello")).send().unwrap();
        assert_eq!(r2.text().unwrap(), "echo:/hello");

        let sse = client.get(format!("http://{addr}/events")).send().unwrap();
        let mut lines = BufReader::new(sse);
        let mut first = String::new();
        lines.read_line(&mut first).unwrap();
        assert_eq!(first.trim_end(), "event: ready");
    }

    #[test]
    fn axum_websocket_upgrades_and_echoes_text_and_binary() {
        let server = Arc::new(Server::http("127.0.0.1:0").unwrap());
        let addr = server.server_addr();
        let srv = Arc::clone(&server);
        std::thread::spawn(move || {
            let req = srv.recv().unwrap();
            let mut ws = req.upgrade_ws().unwrap().expect("websocket upgrade");
            ws.send(0x9, &[]).unwrap();
            assert_eq!(ws.recv().unwrap(), Some((0xA, vec![])));
            while let Some((opcode, data)) = ws.recv().unwrap() {
                if opcode == 0x8 {
                    break;
                }
                ws.send(opcode, &data).unwrap();
            }
        });

        let mut stream = std::net::TcpStream::connect(addr.to_ip().unwrap()).unwrap();
        stream
            .write_all(
                format!(
                    "GET /ws HTTP/1.1\r\nHost: {addr}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
                )
                .as_bytes(),
            )
            .unwrap();
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).unwrap();
            head.push(byte[0]);
        }
        let handshake = String::from_utf8_lossy(&head);
        assert!(handshake.starts_with("HTTP/1.1 101"), "{handshake}");
        assert!(handshake.contains("s3pPLMBiTxaQ9kYGzzhZRbK+xOo="));
        let mut ping = [0; 2];
        stream.read_exact(&mut ping).unwrap();
        assert_eq!(ping, [0x89, 0]);
        stream.write_all(&[0x8A, 0x80, 1, 2, 3, 4]).unwrap();

        // Send masked text frame "hi" and binary frame [1,2,3] and verify unmasked server echoes.
        for (opcode, payload) in [(0x81u8, b"hi".as_slice()), (0x82u8, b"\x01\x02\x03".as_slice())] {
            let mask = [0x12u8, 0x34, 0x56, 0x78];
            let mut frame = vec![opcode, 0x80 | (payload.len() as u8)];
            frame.extend_from_slice(&mask);
            for (i, b) in payload.iter().enumerate() {
                frame.push(b ^ mask[i & 3]);
            }
            stream.write_all(&frame).unwrap();
            let mut hdr = [0u8; 2];
            stream.read_exact(&mut hdr).unwrap();
            assert_eq!(hdr[0], opcode);
            let mut reply = vec![0u8; (hdr[1] & 0x7f) as usize];
            stream.read_exact(&mut reply).unwrap();
            assert_eq!(reply, payload);
        }
    }
}
