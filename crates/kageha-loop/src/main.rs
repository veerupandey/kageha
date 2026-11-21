use std::io;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(unix)]
    unsafe {
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) == 0 {
            let target: libc::rlim_t = 10240;
            if limit.rlim_cur < target {
                limit.rlim_cur = if limit.rlim_max == libc::RLIM_INFINITY || limit.rlim_max >= target {
                    target
                } else {
                    limit.rlim_max
                };
                let _ = libc::setrlimit(libc::RLIMIT_NOFILE, &limit);
            }
        }
    }

    if std::env::args().nth(1).as_deref() == Some("extract-document-stdin") {
        use std::io::Read;
        kageha_workspace::worker_limits();
        let suffix = std::env::args()
            .nth(2)
            .ok_or("document extension required")?;
        let mut bytes = Vec::new();
        std::io::stdin()
            .take((kageha_workspace::DOCUMENT_LIMIT + 1) as u64)
            .read_to_end(&mut bytes)?;
        print!(
            "{}",
            kageha_loop::documents::extract_bytes(&bytes, &suffix)?
        );
        return Ok(());
    }
    if std::env::args().nth(1).as_deref() == Some("extract-document") {
        let path = std::env::args_os().nth(2).ok_or("document path required")?;
        #[cfg(unix)]
        unsafe {
            let limit = libc::rlimit {
                rlim_cur: 1024 * 1024 * 1024,
                rlim_max: 1024 * 1024 * 1024,
            };
            libc::setrlimit(libc::RLIMIT_AS, &limit);
        }
        print!(
            "{}",
            kageha_loop::documents::extract(std::path::Path::new(&path))?
        );
        return Ok(());
    }
    if std::env::args().nth(1).as_deref() == Some("serve") {
        let args: Vec<_> = std::env::args().skip(2).collect();
        if !(2..=3).contains(&args.len()) {
            return Err("usage: kageha-loop serve WORKSPACE STATE_DIR [BIND]".into());
        }
        return kageha_loop::server::run(
            std::path::Path::new(&args[0]),
            std::path::Path::new(&args[1]),
            args.get(2).map(String::as_str).unwrap_or("127.0.0.1:8081"),
        );
    }
    if std::env::args().nth(1).as_deref() == Some("chat") {
        let args: Vec<String> = std::env::args().skip(2).collect();
        if args.first().map(String::as_str) == Some("--offline") {
            if args.len() != 2 {
                return Err("usage: kageha-loop chat --offline WORKSPACE".into());
            }
            kageha_loop::native_chat::run(
                std::path::Path::new(&args[1]),
                io::stdin().lock(),
                io::stdout().lock(),
            )?;
        } else {
            kageha_loop::session_client::cli::run(args)?;
        }
        return Ok(());
    }
    #[cfg(unix)]
    if std::env::args().nth(1).as_deref() == Some("ssh") {
        return kageha_loop::ssh::run(&std::env::args().skip(2).collect::<Vec<_>>());
    }
    Err("usage: kageha-loop <serve|chat|ssh|capture-device|extract-document|extract-document-stdin> ...".into())
}
