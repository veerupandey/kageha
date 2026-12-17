//! One dedicated Chrome profile and detached keeper per chat. The daemon can
//! reconnect to the same renderer without restoring or replaying page input.
use crate::state::{private_metadata, read_private, replace_private};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::process::Command;

const PROFILES: &str = "private-profiles";
const ACTIVITY: &str = "activity.json";
const RESTORE: &str = "resume.json";
const HEADED_MARKER: &str = "headed";
const CHROME_PID: &str = "chrome.pid";
pub(crate) const IDLE_MS: u64 = 15 * 60 * 1_000;
pub(crate) const CAPACITY_EVICT_IDLE_MS: u64 = 60 * 1_000;
const ACTIVITY_WINDOW_MS: u64 = 30_000;

#[derive(Clone, Debug)]
pub(crate) struct PrivateProfile {
    path: PathBuf,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub(crate) struct Session {
    pub browser_id: String,
    pub debugger_path: String,
    pub targets: Vec<String>,
    pub selected: String,
    pub active: bool,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Activity {
    pub workspace: String,
    // An upper bound lets frequent input share one durable write per window.
    pub last_use_ms: u64,
}

pub(crate) fn idle(last_use_ms: u64, now: u64) -> bool {
    now.checked_sub(last_use_ms).is_some_and(|age| age >= IDLE_MS)
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Restore {
    pub debugger_path: String,
    pub pages: Vec<String>,
}

fn directory(path: &Path, create: bool) -> io::Result<()> {
    if create {
        match DirBuilder::new().mode(0o700).create(path) {
            Ok(()) => (),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
            Err(error) => return Err(error),
        }
    }
    private_metadata(path, true)
}

impl PrivateProfile {
    pub(crate) fn for_workspace(root: &Path, workspace: &str, create: bool) -> io::Result<Self> {
        let profiles = root.join(PROFILES);
        directory(&profiles, create)?;
        let key = crate::private_idle::fingerprint(workspace);
        let path = profiles.join(key);
        directory(&path, create)?;
        directory(&path.join("chrome"), create)?;
        Ok(Self { path })
    }

    fn chrome(&self) -> PathBuf {
        self.path.join("chrome")
    }

    fn lock(&self) -> io::Result<File> {
        let path = self.path.join("keeper.lock");
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)?;
        private_metadata(&path, false)?;
        Ok(file)
    }

    pub(crate) fn running(&self) -> io::Result<bool> {
        match self.lock()?.try_lock_exclusive() {
            Ok(()) => Ok(false),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(true),
            Err(error) => Err(error),
        }
    }

    pub(crate) fn profiles(root: &Path) -> io::Result<Vec<Self>> {
        let profiles = root.join(PROFILES);
        match directory(&profiles, false) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(Vec::new())
            }
            Err(error) => return Err(error),
            Ok(()) => (),
        }
        let mut result = Vec::new();
        for entry in fs::read_dir(profiles)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir()
                || !entry.file_name().to_str().is_some_and(|name| {
                    name.len() == 64 && name.bytes().all(|byte| byte.is_ascii_hexdigit())
                })
            {
                continue;
            }
            private_metadata(&entry.path(), true)?;
            result.push(Self { path: entry.path() });
        }
        Ok(result)
    }

    pub(crate) fn inventory(root: &Path) -> io::Result<(usize, BTreeSet<u16>)> {
        let mut count = 0;
        let mut ports = BTreeSet::new();
        for profile in Self::profiles(root)? {
            if profile.running()? {
                count += 1;
                if let Ok(data) = profile.endpoint() {
                    if let Some(port) = data
                        .lines()
                        .next()
                        .and_then(|line| line.parse::<u16>().ok())
                    {
                        ports.insert(port);
                    }
                }
            }
        }
        Ok((count, ports))
    }

    pub(crate) fn load(&self) -> io::Result<Option<Session>> {
        match read_private(&self.path.join("session.json"), 16384) {
            Ok(data) => Ok(Some(serde_json::from_slice(&data)?)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub(crate) fn save(&self, session: &Session) -> io::Result<()> {
        replace_private(&self.path, "session.json", &serde_json::to_vec(session)?)
    }

    pub(crate) fn activity(&self) -> io::Result<Activity> {
        Ok(serde_json::from_slice(&read_private(&self.path.join(ACTIVITY), 2048)?)?)
    }

    pub(crate) fn key(&self) -> &str {
        self.path.file_name().and_then(|name| name.to_str()).unwrap_or_default()
    }

    pub(crate) fn last_use(&self) -> io::Result<(Option<String>, u64)> {
        match self.activity() {
            Ok(activity) => Ok((Some(activity.workspace), activity.last_use_ms)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                // Older installations recorded the session but had no activity file.
                let session = self.path.join("session.json");
                private_metadata(&session, false)?;
                let endpoint = self.chrome().join("DevToolsActivePort");
                let modified = fs::metadata(session)?.modified()?.max(fs::symlink_metadata(endpoint)?.modified()?);
                let millis = modified.duration_since(std::time::UNIX_EPOCH)
                    .map_err(io::Error::other)?.as_millis();
                Ok((None, millis.try_into().map_err(io::Error::other)?))
            }
            Err(error) => Err(error),
        }
    }

    pub(crate) fn note_use(&self, workspace: &str, now: u64) -> io::Result<()> {
        if self.activity().is_ok_and(|saved| saved.workspace == workspace
            && (now..=now.saturating_add(ACTIVITY_WINDOW_MS)).contains(&saved.last_use_ms))
        {
            return Ok(());
        }
        let activity = Activity {
            workspace: workspace.to_owned(),
            last_use_ms: now.saturating_add(ACTIVITY_WINDOW_MS),
        };
        replace_private(&self.path, ACTIVITY, &serde_json::to_vec(&activity)?)
    }

    pub(crate) fn restore(&self) -> io::Result<Option<Restore>> {
        match read_private(&self.path.join(RESTORE), 8192) {
            Ok(data) => Ok(Some(serde_json::from_slice(&data)?)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub(crate) fn save_restore(&self, restore: &Restore) -> io::Result<()> {
        replace_private(&self.path, RESTORE, &serde_json::to_vec(restore)?)
    }

    pub(crate) fn clear_restore(&self) -> io::Result<()> {
        match fs::remove_file(self.path.join(RESTORE)) {
            Ok(()) => File::open(&self.path)?.sync_all(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    pub(crate) fn endpoint(&self) -> io::Result<String> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.chrome().join("DevToolsActivePort"))?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.uid() != crate::state::uid() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "invalid private Chromium endpoint",
            ));
        }
        let mut data = String::new();
        file.take(513).read_to_string(&mut data)?;
        if data.len() > 512 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid private Chromium endpoint",
            ));
        }
        Ok(data)
    }

    pub(crate) fn headed_pid(&self) -> Option<u32> {
        if !self.path.join(HEADED_MARKER).exists() {
            return None;
        }
        let pid = singleton_lock_pid(&self.chrome()).or_else(|| {
            read_private(&self.path.join(CHROME_PID), 32)
                .ok()
                .and_then(|bytes| String::from_utf8(bytes).ok())
                .and_then(|s| s.trim().parse::<u32>().ok())
        })?;
        (pid > 1 && unsafe { libc::kill(pid as libc::pid_t, 0) } == 0).then_some(pid)
    }

    pub(crate) fn launch_keeper(&self, chromium: &Path) -> io::Result<tokio::process::Child> {
        let mut worker = Command::new(std::env::current_exe()?);
        worker
            .arg("--keep-private-chromium")
            .arg(chromium)
            .arg(&self.path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // LaunchAgents clean up their process group when a service exits. Keep
        // the profile's guardian and Chrome in a distinct session.
        unsafe {
            worker.pre_exec(|| {
                if libc::setsid() < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        worker.spawn()
    }
}

pub(crate) async fn keep(chromium: &Path, path: &Path) -> io::Result<()> {
    if !path.is_absolute() || !chromium.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected absolute private profile and executable paths",
        ));
    }
    let profile = PrivateProfile { path: path.into() };
    directory(&profile.path, false)?;
    let chrome = profile.chrome();
    directory(&chrome, false)?;
    let lock = profile.lock()?;
    lock.try_lock_exclusive()?;
    match fs::remove_file(chrome.join("DevToolsActivePort")) {
        Ok(()) => (),
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        Err(error) => return Err(error),
    }
    let restore = profile.restore()?.is_some() || profile.load()?
        .is_some_and(|session| session.active && !session.targets.is_empty());
    let headed = crate::watchdog::should_use_headed_private();
    if headed {
        let _ = replace_private(&profile.path, HEADED_MARKER, b"1");
    } else {
        let _ = fs::remove_file(profile.path.join(HEADED_MARKER));
    }
    let _ = fs::remove_file(profile.path.join(CHROME_PID));
    let launch_arg = if restore {
        "--restore-last-session"
    } else {
        "about:blank"
    };
    let mut command = crate::watchdog::chrome_command_private(chromium, &chrome, headed, launch_arg);
    let mut child = command.spawn()?;
    if headed {
        if let Some(pid) = child.id() {
            let _ = replace_private(&profile.path, CHROME_PID, pid.to_string().as_bytes());
        }
        #[cfg(target_os = "macos")]
        {
            let chrome_dir = chrome.clone();
            let profile_dir = profile.path.clone();
            tokio::spawn(async move {
                let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
                while tokio::time::Instant::now() < deadline {
                    if let Some(pid) = singleton_lock_pid(&chrome_dir) {
                        let _ = replace_private(&profile_dir, CHROME_PID, pid.to_string().as_bytes());
                        let script = format!(
                            "ObjC.import('AppKit'); const a = $.NSRunningApplication.runningApplicationWithProcessIdentifier({pid}); if (!a.isNil()) {{ a.hide; }}"
                        );
                        let _ = Command::new("/usr/bin/osascript")
                            .args(["-l", "JavaScript", "-e", &script])
                            .stdin(Stdio::null())
                            .stdout(Stdio::null())
                            .stderr(Stdio::null())
                            .status()
                            .await;
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
            });
        }
    }
    let status = child.wait().await?;
    let _ = fs::remove_file(profile.path.join(CHROME_PID));
    let _ = fs::remove_file(profile.path.join(HEADED_MARKER));
    if !status.success() {
        return Err(io::Error::other("private Chromium exited unsuccessfully"));
    }
    Ok(())
}

fn singleton_lock_pid(chrome_dir: &Path) -> Option<u32> {
    let target = fs::read_link(chrome_dir.join("SingletonLock")).ok()?;
    target
        .to_str()?
        .rsplit_once('-')?
        .1
        .parse::<u32>()
        .ok()
        .filter(|pid| *pid > 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_requires_a_full_day_since_the_persisted_activity_window() {
        let root = tempfile::tempdir().unwrap();
        let profile = PrivateProfile::for_workspace(root.path(), "session", true).unwrap();
        assert_eq!(profile.activity().unwrap_err().kind(), io::ErrorKind::NotFound);
        let initial = 1_000;
        profile.note_use("session", initial).unwrap();
        profile.note_use("session", initial + ACTIVITY_WINDOW_MS - 1).unwrap();
        let activity = PrivateProfile::for_workspace(root.path(), "session", false).unwrap().activity().unwrap();
        assert!(!idle(activity.last_use_ms, initial));
        assert!(!idle(activity.last_use_ms, activity.last_use_ms + IDLE_MS - 1));
        assert!(idle(activity.last_use_ms, activity.last_use_ms + IDLE_MS));
        profile.note_use("session", activity.last_use_ms + IDLE_MS).unwrap();
        assert!(!idle(profile.activity().unwrap().last_use_ms, activity.last_use_ms + IDLE_MS));
    }
}
