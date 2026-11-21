use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
};
use tokio_tungstenite::{
    client_async_with_config,
    tungstenite::{http::Uri, protocol::WebSocketConfig, Message},
    WebSocketStream,
};

pub type Result<T> = std::result::Result<T, &'static str>;

pub struct Cdp {
    socket: WebSocketStream<TcpStream>,
    next_id: u64,
    pub file_chooser: Option<Value>,
    pub javascript_dialog: Option<Value>,
    pub main_frame_navigated: Option<(String, String)>,
    capture_console: bool,
    console_events: Vec<Value>,
}

fn local_port(uri: &Uri) -> Option<u16> {
    if !matches!(uri.host(), Some("localhost" | "127.0.0.1"))
        || uri.authority()?.as_str().contains('@')
        || uri.query().is_some()
    {
        return None;
    }
    uri.port_u16().filter(|port| *port > 0)
}

pub fn debugger_path(path: &str) -> bool {
    path.strip_prefix("/devtools/browser/")
        .is_some_and(|id| id.len() == 36 && uuid::Uuid::parse_str(id).is_ok())
}

fn websocket_endpoint(uri: &Uri) -> Option<(u16, String)> {
    if uri.scheme_str() != Some("ws") || !debugger_path(uri.path()) {
        return None;
    }
    Some((local_port(uri)?, uri.path().to_owned()))
}

pub(crate) fn endpoint_port(endpoint: &str) -> Option<u16> {
    let uri: Uri = endpoint.parse().ok()?;
    match uri.scheme_str() {
        Some("http") if uri.path() == "/" => local_port(&uri),
        Some("ws") => websocket_endpoint(&uri).map(|(port, _)| port),
        _ => None,
    }
}

pub async fn discover(endpoint: &str) -> Result<(u16, String)> {
    let uri: Uri = endpoint.parse().map_err(|_| "cdp_invalid_endpoint")?;
    if let Some(address) = websocket_endpoint(&uri) {
        return Ok(address);
    }
    let port = local_port(&uri).ok_or("cdp_invalid_endpoint")?;
    if uri.scheme_str() != Some("http") || uri.path() != "/" {
        return Err("cdp_invalid_endpoint");
    }
    let mut tcp = TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port))
        .await
        .map_err(|_| "cdp_unavailable")?;
    tcp.write_all(
        format!(
            "GET /json/version HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
        )
        .as_bytes(),
    )
    .await
    .map_err(|_| "cdp_unavailable")?;
    // Chromium can leave the socket open after its HTTP response.
    let mut reply = BufReader::new(tcp).take(16 * 1024);
    let mut line = String::new();
    reply
        .read_line(&mut line)
        .await
        .map_err(|_| "cdp_invalid_reply")?;
    if !line.starts_with("HTTP/1.1 200 ") {
        return Err("cdp_invalid_reply");
    }
    let mut content_length = None;
    loop {
        line.clear();
        reply
            .read_line(&mut line)
            .await
            .map_err(|_| "cdp_invalid_reply")?;
        if line == "\r\n" {
            break;
        }
        let (name, value) = line.split_once(':').ok_or("cdp_invalid_reply")?;
        if name.eq_ignore_ascii_case("content-length") {
            content_length = value.trim().parse::<usize>().ok();
        }
    }
    let size = content_length
        .filter(|size| *size as u64 <= reply.limit())
        .ok_or("cdp_invalid_reply")?;
    let mut body = vec![0; size];
    reply
        .read_exact(&mut body)
        .await
        .map_err(|_| "cdp_invalid_reply")?;
    let version: Value = serde_json::from_slice(&body).map_err(|_| "cdp_invalid_reply")?;
    let debugger: Uri = field(&version, "webSocketDebuggerUrl")?
        .parse()
        .map_err(|_| "cdp_invalid_endpoint")?;
    websocket_endpoint(&debugger)
        .filter(|(debugger_port, _)| *debugger_port == port)
        .ok_or("cdp_invalid_endpoint")
}

impl Cdp {
    pub async fn connect(port: u16, path: &str) -> Result<Self> {
        let tcp = TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port))
            .await
            .map_err(|_| "cdp_unavailable")?;
        let _ = tcp.set_nodelay(true);
        let config = WebSocketConfig::default()
            .max_message_size(Some(8 * 1024 * 1024))
            .max_frame_size(Some(8 * 1024 * 1024));
        let (socket, _) =
            client_async_with_config(format!("ws://127.0.0.1:{port}{path}"), tcp, Some(config))
                .await
                .map_err(|_| "cdp_unavailable")?;
        Ok(Self {
            socket,
            next_id: 0,
            file_chooser: None,
            javascript_dialog: None,
            main_frame_navigated: None,
            capture_console: false,
            console_events: Vec::new(),
        })
    }

    pub fn start_console_capture(&mut self) {
        self.console_events.clear();
        self.capture_console = true;
    }

    pub fn take_console_events(&mut self) -> Vec<Value> {
        self.capture_console = false;
        std::mem::take(&mut self.console_events)
    }

    pub fn take_main_frame_navigated(&mut self) -> Option<(String, String)> {
        self.main_frame_navigated.take()
    }

    pub fn check_url(&self, url: &str) -> Result<()> {
        if crate::browser::fixture_url(url) {
            return Ok(());
        }
        if url.len() <= 2048
            && url.parse::<Uri>().is_ok_and(|uri| {
                matches!(uri.scheme_str(), Some("http" | "https"))
                    && uri.host().is_some()
                    && uri
                        .authority()
                        .is_some_and(|authority| !authority.as_str().contains('@'))
            })
        {
            return Ok(());
        }
        Err("unsupported_page_url")
    }

    pub async fn call(
        &mut self,
        session: Option<&str>,
        method: &str,
        params: Value,
    ) -> Result<Value> {
        let id = self.send_call(session, method, params).await?;
        self.wait_for_reply(id).await
    }

    pub async fn send_call(
        &mut self,
        session: Option<&str>,
        method: &str,
        params: Value,
    ) -> Result<u64> {
        self.next_id += 1;
        let id = self.next_id;
        let mut command = json!({"id": id, "method": method, "params": params});
        if let Some(session) = session {
            command["sessionId"] = json!(session);
        }
        self.socket
            .send(Message::Text(command.to_string().into()))
            .await
            .map_err(|_| "cdp_disconnected")?;
        Ok(id)
    }

    async fn wait_for_reply(&mut self, id: u64) -> Result<Value> {
        loop {
            let response = self.receive().await?;
            if response["id"].as_u64() != Some(id) {
                if response["method"] == "Page.screencastFrame" {
                    let frame_sid = response["params"]["sessionId"].clone();
                    let cdp_session = response["sessionId"].as_str().map(str::to_owned);
                    let _ = self
                        .send_call(
                            cdp_session.as_deref(),
                            "Page.screencastFrameAck",
                            json!({"sessionId": frame_sid}),
                        )
                        .await;
                }
                continue;
            }
            if response["error"]["code"] == -32602
                && response["error"]["message"] == "Position out of bounds"
            {
                return Err("cdp_input_position_out_of_bounds");
            }
            if response.get("error").is_some() {
                return Err("cdp_command_failed");
            }
            return response.get("result").cloned().ok_or("cdp_invalid_reply");
        }
    }

    async fn receive(&mut self) -> Result<Value> {
        while let Some(message) = self.socket.next().await {
            match message.map_err(|_| "cdp_disconnected")? {
                Message::Text(text) => {
                    let event: Value = serde_json::from_str(&text).map_err(|_| "cdp_invalid_reply")?;
                    match event["method"].as_str() {
                        Some("Page.fileChooserOpened") => {
                            self.file_chooser = Some(event.clone());
                        }
                        Some("Page.javascriptDialogOpening") => {
                            self.javascript_dialog = Some(event["params"].clone());
                        }
                        Some("Page.javascriptDialogClosed") => {
                            self.javascript_dialog = None;
                        }
                        Some("Page.frameNavigated")
                            if event["params"]["frame"]["parentId"].is_null() =>
                        {
                            if let (Some(fid), Some(loader)) = (
                                event["params"]["frame"]["id"].as_str(),
                                event["params"]["frame"]["loaderId"].as_str(),
                            ) {
                                self.main_frame_navigated =
                                    Some((fid.to_owned(), loader.to_owned()));
                            }
                        }
                        Some("Runtime.consoleAPICalled" | "Runtime.exceptionThrown")
                            if self.capture_console =>
                        {
                            if self.console_events.len() >= 50 {
                                self.console_events.remove(0);
                            }
                            self.console_events.push(event.clone());
                        }
                        _ => {}
                    }
                    return Ok(event);
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
        Err("cdp_disconnected")
    }

    pub async fn next_event(&mut self) -> Result<Value> {
        self.receive().await
    }

    pub async fn attach(&mut self, target: &str) -> Result<String> {
        let result = self
            .call(
                None,
                "Target.attachToTarget",
                json!({"targetId": target, "flatten": true}),
            )
            .await?;
        Ok(field(&result, "sessionId")?.to_owned())
    }

    pub async fn detach(&mut self, session: &str) -> Result<()> {
        self.call(
            None,
            "Target.detachFromTarget",
            json!({"sessionId": session}),
        )
        .await?;
        Ok(())
    }
}

pub fn field<'a>(value: &'a Value, name: &str) -> Result<&'a str> {
    value[name]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("cdp_invalid_reply")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn call_acks_interleaved_screencast_frames_without_starving() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let path = format!("/devtools/browser/{}", uuid::Uuid::new_v4());
        let ack_received = std::sync::Arc::new(tokio::sync::Mutex::new(None::<Value>));
        let ack_slot = ack_received.clone();

        let server = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
            // Receive the client's call (e.g. Runtime.evaluate).
            let req_text = match ws.next().await.unwrap().unwrap() {
                Message::Text(t) => t,
                other => panic!("unexpected msg: {other:?}"),
            };
            let req: Value = serde_json::from_str(&req_text).unwrap();
            let req_id = req["id"].as_u64().unwrap();
            let req_session = req["sessionId"].as_str().unwrap().to_owned();

            // Send an interleaved Page.screencastFrame BEFORE replying to req_id.
            let frame_event = json!({
                "method": "Page.screencastFrame",
                "sessionId": req_session,
                "params": {
                    "data": "",
                    "metadata": {},
                    "sessionId": 42
                }
            });
            ws.send(Message::Text(frame_event.to_string().into()))
                .await
                .unwrap();

            // Expect the client to immediately send Page.screencastFrameAck before we reply to req_id.
            let ack_text = match ws.next().await.unwrap().unwrap() {
                Message::Text(t) => t,
                other => panic!("unexpected ack msg: {other:?}"),
            };
            let ack: Value = serde_json::from_str(&ack_text).unwrap();
            *ack_slot.lock().await = Some(ack);

            // Now reply to the original command id.
            let reply = json!({
                "id": req_id,
                "sessionId": req_session,
                "result": {"ok": true}
            });
            ws.send(Message::Text(reply.to_string().into()))
                .await
                .unwrap();
        });

        let mut cdp = Cdp::connect(port, &path).await.unwrap();
        let res = cdp
            .call(Some("sess-1"), "Runtime.evaluate", json!({"expression": "1"}))
            .await
            .unwrap();
        assert_eq!(res["ok"], true);
        server.await.unwrap();

        let ack = ack_received.lock().await.clone().expect("ack should be sent");
        assert_eq!(ack["method"], "Page.screencastFrameAck");
        assert_eq!(ack["sessionId"], "sess-1");
        assert_eq!(ack["params"]["sessionId"], 42);
    }
}
