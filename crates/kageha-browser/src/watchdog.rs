//! A private pipe ties Chromium's lifetime to its owning daemon, including
//! when the daemon exits before its normal shutdown code can run.
use crate::cdp::Result;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};

pub struct OwnedChromium {
    child: Child,
    lease: Option<ChildStdin>,
    pub profile: PathBuf,
}

impl OwnedChromium {
    pub async fn spawn(executable: &Path, root: &Path) -> Result<Self> {
        let worker = std::env::current_exe().map_err(|_| "browser_launch_failed")?;
        let mut child = Command::new(worker)
            .arg("--watch-owned-chromium")
            .arg(executable)
            .arg(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| "browser_launch_failed")?;
        let lease = child.stdin.take().ok_or("browser_launch_failed")?;
        let mut output = BufReader::new(child.stdout.take().ok_or("browser_launch_failed")?);
        let mut name = String::new();
        output
            .read_line(&mut name)
            .await
            .map_err(|_| "browser_launch_failed")?;
        let name = name.trim_end();
        if !name.starts_with("chromium-")
            || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err("browser_launch_failed");
        }
        Ok(Self {
            child,
            lease: Some(lease),
            profile: root.join(name),
        })
    }

    pub fn alive(&mut self) -> Result<bool> {
        self.child
            .try_wait()
            .map(|status| status.is_none())
            .map_err(|_| "browser_process_error")
    }

    pub async fn wait(&mut self) -> Result<()> {
        self.child
            .wait()
            .await
            .map(|_| ())
            .map_err(|_| "browser_process_error")
    }

    pub async fn stop(&mut self) -> Result<()> {
        self.lease.take();
        tokio::time::timeout(Duration::from_secs(3), self.wait())
            .await
            .map_err(|_| "browser_cleanup_pending")?
    }
}

const COMMON_CHROME_ARGS: &[&str] = &[
    "--window-size=1280,800",
    "--no-first-run",
    "--no-default-browser-check",
    "--disable-background-networking",
    "--disable-background-timer-throttling",
    "--disable-backgrounding-occluded-windows",
    "--disable-renderer-backgrounding",
    "--disable-extensions",
    "--disable-popup-blocking",
    "--site-per-process",
    "--disable-breakpad",
    "--remote-debugging-address=127.0.0.1",
    "--remote-debugging-port=0",
];

fn env_nonempty(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| !v.is_empty())
}

/// Decides whether Private Kageha Browser should launch headed-but-hidden
/// (enabling instant 1-click "Open Window" with live JS/form state) or
/// fall back to `--headless` on display-less, SSH, CI, or explicit-headless runs.
pub(crate) fn should_use_headed_private() -> bool {
    let headless_env = std::env::var("KAGEHA_PRIVATE_BROWSER_HEADLESS")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"));
    let ci = std::env::var("CI")
        .ok()
        .is_some_and(|v| !v.is_empty() && v != "0" && !v.eq_ignore_ascii_case("false"));
    if headless_env || ci || env_nonempty("SSH_CONNECTION") || env_nonempty("SSH_TTY") {
        return false;
    }
    #[cfg(target_os = "macos")]
    { true }
    #[cfg(target_os = "linux")]
    { env_nonempty("DISPLAY") || env_nonempty("WAYLAND_DISPLAY") }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    { false }
}

#[cfg(target_os = "macos")]
fn app_bundle_for(executable: &Path) -> Option<PathBuf> {
    let macos = executable.parent().filter(|p| p.file_name().and_then(|n| n.to_str()) == Some("MacOS"))?;
    let contents = macos.parent().filter(|p| p.file_name().and_then(|n| n.to_str()) == Some("Contents"))?;
    contents.parent().filter(|p| p.extension().and_then(|e| e.to_str()) == Some("app")).map(Path::to_path_buf)
}

fn silent_command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut command = Command::new(program);
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true);
    command
}

pub(crate) fn chrome_command(executable: &Path, profile: &Path) -> Command {
    let mut user_data = std::ffi::OsString::from("--user-data-dir=");
    user_data.push(profile);
    let mut command = silent_command(executable);
    command.arg("--headless").args(COMMON_CHROME_ARGS).arg(user_data);
    command
}

pub(crate) fn chrome_command_private(
    executable: &Path,
    profile: &Path,
    headed: bool,
    launch_arg: &str,
) -> Command {
    if !headed {
        let mut command = chrome_command(executable, profile);
        command.arg(launch_arg);
        return command;
    }
    let mut user_data = std::ffi::OsString::from("--user-data-dir=");
    user_data.push(profile);
    #[cfg(target_os = "macos")]
    if let Some(bundle) = app_bundle_for(executable) {
        let mut command = silent_command("/usr/bin/open");
        command.args(["-g", "-j", "-n", "-W", "-a"]).arg(bundle).arg("--args")
            .args(COMMON_CHROME_ARGS).arg(user_data).arg(launch_arg);
        return command;
    }
    let mut command = silent_command(executable);
    command.args(COMMON_CHROME_ARGS).arg("--start-minimized").arg(user_data).arg(launch_arg);
    command
}

pub async fn watch(executable: &Path, root: &Path) -> io::Result<()> {
    let profile = tempfile::Builder::new()
        .prefix("chromium-")
        .tempdir_in(root)?;
    let mut child = chrome_command(executable, profile.path())
        .arg("about:blank")
        .spawn()?;
    let name = profile
        .path()
        .file_name()
        .expect("temporary directory name");
    let announced =
        writeln!(io::stdout(), "{}", name.to_string_lossy()).and_then(|_| io::stdout().flush());
    if announced.is_ok() {
        let mut stdin = tokio::io::stdin();
        let mut lease = [0u8; 1];
        tokio::select! {
            status = child.wait() => { status?; return Ok(()); },
            _ = stdin.read(&mut lease) => {},
        }
    }
    // Signal only the unreaped child spawned above. Its PID cannot be
    // reused while the child is still live or awaiting reaping.
    if let Some(pid) = child.id() {
        unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
    }
    if tokio::time::timeout(Duration::from_secs(1), child.wait())
        .await
        .is_err()
    {
        child.kill().await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{chrome_command, chrome_command_private};
    use std::path::Path;

    #[test]
    fn chrome_command_sets_modern_default_window_size() {
        let cmd = chrome_command(Path::new("/usr/bin/chromium"), Path::new("/tmp/prof"));
        let args: Vec<_> = cmd
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(args.iter().any(|a| a == "--headless"), "{args:?}");
        assert!(args.iter().any(|a| a == "--window-size=1280,800"), "{args:?}");
    }

    #[test]
    fn chrome_command_private_omits_headless_when_headed() {
        let headless = chrome_command_private(
            Path::new("/usr/bin/chromium"),
            Path::new("/tmp/prof"),
            false,
            "about:blank",
        );
        let h_args: Vec<_> = headless
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(h_args.iter().any(|a| a == "--headless"), "{h_args:?}");

        let headed_raw = chrome_command_private(
            Path::new("/usr/bin/chromium"),
            Path::new("/tmp/prof"),
            true,
            "about:blank",
        );
        let r_args: Vec<_> = headed_raw
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(!r_args.iter().any(|a| a == "--headless"), "{r_args:?}");
        assert!(r_args.iter().any(|a| a == "--start-minimized"), "{r_args:?}");

        #[cfg(target_os = "macos")]
        {
            let headed_app = chrome_command_private(
                Path::new("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"),
                Path::new("/tmp/prof"),
                true,
                "about:blank",
            );
            assert_eq!(headed_app.as_std().get_program(), "/usr/bin/open");
            let a_args: Vec<_> = headed_app
                .as_std()
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            assert!(a_args.iter().any(|a| a == "-g") && a_args.iter().any(|a| a == "-j"));
            assert!(!a_args.iter().any(|a| a == "--headless"), "{a_args:?}");
        }
    }
}
