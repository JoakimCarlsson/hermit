//! Starts and talks to the `hermit` helper process. Needs no CEF to build or use.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub use crate::cli::Mode;
use crate::cli::{CliOptions, DEFAULT_HEIGHT, DEFAULT_WIDTH};
use crate::protocol::{self, AdblockAllowlist, HelperMessage, HostMessage, ProtocolError, Ready};

/// Environment variable that names the helper binary.
pub const HELPER_ENV: &str = "HERMIT_HELPER";

/// File name of the helper binary, without the platform's executable suffix.
pub const HELPER_NAME: &str = "hermit";

/// Where the helper executable sits relative to a directory that holds it.
///
/// On macOS the helper must run from its app bundle (`hermit.app`), since CEF
/// loads its framework and helper apps relative to the bundle. On Windows the
/// file is `hermit.exe`.
#[cfg(target_os = "macos")]
const HELPER_PATHS: &[&str] = &["hermit.app/Contents/MacOS/hermit"];

/// Where the helper executable sits relative to a directory that holds it.
#[cfg(windows)]
const HELPER_PATHS: &[&str] = &["hermit.exe"];

/// Where the helper executable sits relative to a directory that holds it.
#[cfg(not(any(target_os = "macos", windows)))]
const HELPER_PATHS: &[&str] = &["hermit"];

/// Returns the helper executable inside `dir`, if there is one.
///
/// Looks for the platform's layout: `hermit`, `hermit.exe`, or the macOS app
/// bundle `hermit.app`.
#[must_use]
pub fn helper_in(dir: &Path) -> Option<PathBuf> {
    HELPER_PATHS
        .iter()
        .map(|relative| dir.join(relative))
        .find(|candidate| candidate.is_file())
}

/// Environment variable that names a directory holding another CEF runtime
/// (for example the codec-enabled build of `make cef-codecs`). The helper
/// is started with it first in `LD_LIBRARY_PATH`, which beats the runpath the
/// binary was linked with, so `libcef.so` is taken from there.
pub const CEF_DIR_ENV: &str = "HERMIT_CEF_DIR";

/// Returns `LD_LIBRARY_PATH` with `dir` in front of the `existing` value.
fn library_path_with(dir: &Path, existing: Option<std::ffi::OsString>) -> std::ffi::OsString {
    let mut joined = dir.as_os_str().to_os_string();
    if let Some(existing) = existing.filter(|value| !value.is_empty()) {
        joined.push(":");
        joined.push(existing);
    }
    joined
}

/// How long [`Helper::spawn`] waits for the `ready` message.
pub const READY_TIMEOUT: Duration = Duration::from_secs(60);

/// How long a shutdown waits for the helper to exit before killing it.
pub const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);

/// Everything that can go wrong while launching or talking to the helper.
#[derive(Debug)]
pub enum LauncherError {
    /// No helper binary was found; the text lists where was looked.
    HelperNotFound(String),
    /// Starting the process or talking to its pipes failed.
    Io(io::Error),
    /// The helper sent something that is not valid protocol.
    Protocol(ProtocolError),
    /// The helper exited or closed its output before sending `ready`.
    ExitedEarly,
    /// The helper did not send `ready` in time.
    ReadyTimeout,
    /// The first message of the helper was not `ready`.
    UnexpectedFirstMessage,
}

/// Result type of the launcher.
pub type Result<T> = std::result::Result<T, LauncherError>;

impl fmt::Display for LauncherError {
    /// Writes a one-line description of the error.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HelperNotFound(searched) => write!(f, "hermit helper not found ({searched})"),
            Self::Io(error) => write!(f, "helper i/o error: {error}"),
            Self::Protocol(error) => write!(f, "helper protocol error: {error}"),
            Self::ExitedEarly => f.write_str("helper exited before it was ready"),
            Self::ReadyTimeout => f.write_str("helper did not become ready in time"),
            Self::UnexpectedFirstMessage => f.write_str("helper's first message was not ready"),
        }
    }
}

impl std::error::Error for LauncherError {
    /// Returns the wrapped I/O or protocol error, when there is one.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Protocol(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for LauncherError {
    /// Wraps an I/O error.
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<ProtocolError> for LauncherError {
    /// Wraps a protocol error.
    fn from(error: ProtocolError) -> Self {
        Self::Protocol(error)
    }
}

/// Options for [`Helper::spawn`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelperOptions {
    /// Presentation mode.
    pub mode: Mode,
    /// Profile directory; `None` lets the helper use its default.
    pub profile_dir: Option<PathBuf>,
    /// CDP port on 127.0.0.1, 0 to let the helper pick a free one.
    pub cdp_port: u16,
    /// Initial page; `None` opens `about:blank`.
    pub url: Option<String>,
    /// View width in pixels.
    pub width: u32,
    /// View height in pixels.
    pub height: u32,
    /// Path of the helper binary; `None` searches for it, see [`find_helper`].
    pub helper_path: Option<PathBuf>,
    /// File that receives Chromium's network log; `None` for no log.
    pub net_log: Option<PathBuf>,
    /// True to leave Chromium's vendor background services enabled.
    pub allow_vendor_services: bool,
    /// False to turn the built-in ad and tracker blocker off; on by default.
    pub adblock: bool,
    /// Filter list files that replace the default downloaded lists (the
    /// helper's `--adblock-list`); empty for the defaults.
    pub adblock_lists: Vec<PathBuf>,
}

impl Default for HelperOptions {
    /// Headless, free port, default profile, blank page, 1280x800.
    fn default() -> Self {
        Self {
            mode: Mode::Headless,
            profile_dir: None,
            cdp_port: 0,
            url: None,
            width: DEFAULT_WIDTH,
            height: DEFAULT_HEIGHT,
            helper_path: None,
            net_log: None,
            allow_vendor_services: false,
            adblock: true,
            adblock_lists: Vec::new(),
        }
    }
}

impl HelperOptions {
    /// Converts these options to the helper's command line options.
    #[must_use]
    pub fn to_cli(&self) -> CliOptions {
        let defaults = CliOptions::default();
        CliOptions {
            mode: self.mode,
            cdp_port: self.cdp_port,
            profile: self.profile_dir.clone(),
            url: self.url.clone().unwrap_or(defaults.url),
            width: self.width,
            height: self.height,
            net_log: self.net_log.clone(),
            allow_vendor_services: self.allow_vendor_services,
            adblock: self.adblock,
            adblock_lists: self.adblock_lists.clone(),
        }
    }
}

/// Returns the directories searched next to the current executable.
///
/// That is the executable's own directory and, when it is a cargo `deps` or
/// `examples` directory, its parent, where cargo puts the binaries.
fn exe_dirs() -> Vec<PathBuf> {
    let Ok(exe) = std::env::current_exe() else {
        return Vec::new();
    };
    let Some(dir) = exe.parent() else {
        return Vec::new();
    };
    let in_cargo_subdir = dir
        .file_name()
        .is_some_and(|name| name == "deps" || name == "examples");
    let mut dirs = vec![dir.to_path_buf()];
    dirs.extend(
        dir.parent()
            .filter(|_| in_cargo_subdir)
            .map(Path::to_path_buf),
    );
    dirs
}

/// Looks for the helper in the `PATH` directories.
fn search_path() -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths).find_map(|dir| helper_in(&dir))
}

/// Locates the helper binary.
///
/// Order: the explicit `helper_path`, `$HERMIT_HELPER`, next to the current
/// executable (and its parent when that is a cargo `deps` or `examples` directory), then `PATH`.
///
/// # Errors
///
/// Returns [`LauncherError::HelperNotFound`] when none of those has a file.
pub fn find_helper(explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(path) = explicit {
        return if path.is_file() {
            Ok(path.to_path_buf())
        } else {
            Err(LauncherError::HelperNotFound(format!(
                "helper_path {} is not a file",
                path.display()
            )))
        };
    }
    if let Some(path) = std::env::var_os(HELPER_ENV).map(PathBuf::from) {
        return if path.is_file() {
            Ok(path)
        } else {
            Err(LauncherError::HelperNotFound(format!(
                "{HELPER_ENV}={} is not a file",
                path.display()
            )))
        };
    }
    if let Some(found) = exe_dirs().iter().find_map(|dir| helper_in(dir)) {
        return Ok(found);
    }
    search_path().ok_or_else(|| {
        LauncherError::HelperNotFound(format!(
            "no helper_path, no {HELPER_ENV}, none next to the executable, none on PATH"
        ))
    })
}

/// A running helper process.
///
/// Dropping it shuts the helper down, killing it when it does not exit.
#[derive(Debug)]
pub struct Helper {
    /// The helper process.
    child: Child,
    /// Pipe to the helper's stdin, `None` once closed.
    stdin: Option<ChildStdin>,
    /// Messages the reader thread decoded from the helper's stdout.
    messages: Receiver<std::result::Result<HelperMessage, ProtocolError>>,
    /// Thread decoding the helper's stdout.
    reader: Option<JoinHandle<()>>,
    /// The `ready` message.
    ready: Ready,
}

impl Helper {
    /// Starts the helper and waits until it has sent `ready`.
    ///
    /// # Errors
    ///
    /// Returns [`LauncherError`] when the binary is missing, cannot start, exits
    /// before `ready`, speaks invalid protocol or takes longer than
    /// [`READY_TIMEOUT`].
    pub fn spawn(options: HelperOptions) -> Result<Self> {
        let binary = find_helper(options.helper_path.as_deref())?;
        let mut command = Command::new(&binary);
        command
            .args(options.to_cli().to_args())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        if let Some(dir) = std::env::var_os(CEF_DIR_ENV).filter(|dir| !dir.is_empty()) {
            command.env(
                "LD_LIBRARY_PATH",
                library_path_with(Path::new(&dir), std::env::var_os("LD_LIBRARY_PATH")),
            );
        }
        let mut child = command.spawn()?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().ok_or(LauncherError::ExitedEarly)?;
        let (sender, messages) = mpsc::channel();
        let reader = thread::spawn(move || {
            let mut stdout = stdout;
            loop {
                match protocol::read_helper(&mut stdout) {
                    Ok(Some(message)) => {
                        if sender.send(Ok(message)).is_err() {
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(error) => {
                        let _ = sender.send(Err(error));
                        break;
                    }
                }
            }
        });
        let mut helper = Self {
            child,
            stdin,
            messages,
            reader: Some(reader),
            ready: Ready {
                protocol: 0,
                mode: options.mode,
                pid: 0,
                cdp_port: 0,
                cdp_endpoint: String::new(),
                ws_url: String::new(),
                width: 0,
                height: 0,
            },
        };
        helper.ready = helper.await_ready()?;
        Ok(helper)
    }

    /// Waits for the first message, which must be `ready`.
    fn await_ready(&mut self) -> Result<Ready> {
        match self.messages.recv_timeout(READY_TIMEOUT) {
            Ok(Ok(HelperMessage::Ready(ready))) => Ok(ready),
            Ok(Ok(_)) => Err(LauncherError::UnexpectedFirstMessage),
            Ok(Err(error)) => Err(error.into()),
            Err(RecvTimeoutError::Timeout) => Err(LauncherError::ReadyTimeout),
            Err(RecvTimeoutError::Disconnected) => Err(LauncherError::ExitedEarly),
        }
    }

    /// Returns the `ready` message the helper sent.
    #[must_use]
    pub fn ready(&self) -> &Ready {
        &self.ready
    }

    /// Returns the CDP HTTP endpoint, `http://127.0.0.1:PORT`.
    #[must_use]
    pub fn cdp_endpoint(&self) -> &str {
        &self.ready.cdp_endpoint
    }

    /// Returns the browser-level CDP websocket URL.
    #[must_use]
    pub fn ws_url(&self) -> &str {
        &self.ready.ws_url
    }

    /// Returns the CDP port.
    #[must_use]
    pub fn cdp_port(&self) -> u16 {
        self.ready.cdp_port
    }

    /// Returns the process id of the helper.
    #[must_use]
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Reports how the helper process ended, without blocking: `None` while
    /// it still runs. The first call after the exit reaps the process, so
    /// later calls return the same status again.
    ///
    /// # Errors
    ///
    /// Returns [`LauncherError::Io`] when the operating system cannot say.
    pub fn try_wait(&mut self) -> Result<Option<ExitStatus>> {
        Ok(self.child.try_wait()?)
    }

    /// Sends a message to the helper.
    ///
    /// # Errors
    ///
    /// Returns [`LauncherError::Protocol`] when the pipe is closed or broken.
    pub fn send(&mut self, message: &HostMessage) -> Result<()> {
        let stdin = self.stdin.as_mut().ok_or_else(|| {
            LauncherError::Io(io::Error::new(io::ErrorKind::BrokenPipe, "stdin closed"))
        })?;
        protocol::write_host(stdin, message)?;
        Ok(())
    }

    /// Replaces the sites on which the helper's blocker does nothing.
    ///
    /// `sites` is the complete list (hosts such as `example.com`, which also
    /// covers subdomains); an empty list clears it. The helper keeps it in memory
    /// only, so send it again after starting a new helper.
    ///
    /// # Errors
    ///
    /// Returns [`LauncherError::Protocol`] when the pipe is closed or broken.
    pub fn set_adblock_allowlist(&mut self, sites: &[String]) -> Result<()> {
        self.send(&HostMessage::AdblockAllowlist(AdblockAllowlist {
            sites: sites.to_vec(),
        }))
    }

    /// Waits for the next helper message; `None` once the helper closed its output.
    ///
    /// # Errors
    ///
    /// Returns [`LauncherError::Protocol`] when the helper sent invalid data.
    pub fn recv(&self) -> Result<Option<HelperMessage>> {
        match self.messages.recv() {
            Ok(Ok(message)) => Ok(Some(message)),
            Ok(Err(error)) => Err(error.into()),
            Err(_) => Ok(None),
        }
    }

    /// Like [`Self::recv`] but gives up after `timeout`, returning `Ok(None)`.
    ///
    /// # Errors
    ///
    /// Returns [`LauncherError::Protocol`] when the helper sent invalid data.
    pub fn recv_timeout(&self, timeout: Duration) -> Result<Option<HelperMessage>> {
        match self.messages.recv_timeout(timeout) {
            Ok(Ok(message)) => Ok(Some(message)),
            Ok(Err(error)) => Err(error.into()),
            Err(_) => Ok(None),
        }
    }

    /// Returns a pending helper message without blocking.
    ///
    /// # Errors
    ///
    /// Returns [`LauncherError::Protocol`] when the helper sent invalid data.
    pub fn try_recv(&self) -> Result<Option<HelperMessage>> {
        match self.messages.try_recv() {
            Ok(Ok(message)) => Ok(Some(message)),
            Ok(Err(error)) => Err(error.into()),
            Err(_) => Ok(None),
        }
    }

    /// Asks the helper to shut down and waits for it, killing it after [`SHUTDOWN_TIMEOUT`].
    ///
    /// # Errors
    ///
    /// Returns [`LauncherError::Io`] when waiting for the process fails.
    pub fn shutdown(mut self) -> Result<()> {
        self.stop(SHUTDOWN_TIMEOUT)?;
        Ok(())
    }

    /// Sends `shutdown`, closes stdin and waits up to `grace` before killing.
    fn stop(&mut self, grace: Duration) -> io::Result<()> {
        if let Some(mut stdin) = self.stdin.take() {
            let _ = protocol::write_host(&mut stdin, &HostMessage::Shutdown);
        }
        let deadline = Instant::now() + grace;
        loop {
            if self.child.try_wait()?.is_some() {
                break;
            }
            if Instant::now() >= deadline {
                let _ = self.child.kill();
                self.child.wait()?;
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        Ok(())
    }
}

impl Drop for Helper {
    /// Shuts the helper down, killing it when it does not exit in time.
    fn drop(&mut self) {
        let _ = self.stop(Duration::from_secs(5));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The codec build directory comes first in the library path, and the
    /// existing value stays after it.
    #[test]
    fn cef_dir_is_prepended_to_the_library_path() {
        let joined = library_path_with(Path::new("/c/cef"), Some("/a:/b".into()));
        assert_eq!(joined, std::ffi::OsString::from("/c/cef:/a:/b"));
        let alone = library_path_with(Path::new("/c/cef"), None);
        assert_eq!(alone, std::ffi::OsString::from("/c/cef"));
    }

    /// An explicit path that is not a file is an error naming the path.
    #[test]
    fn missing_explicit_helper_is_reported() {
        let error = find_helper(Some(Path::new("/definitely/not/here/hermit"))).unwrap_err();
        assert!(
            matches!(error, LauncherError::HelperNotFound(text) if text.contains("/definitely/not/here"))
        );
    }

    /// Options convert to the helper's command line options.
    #[test]
    fn options_convert_to_cli() {
        let options = HelperOptions {
            mode: Mode::Offscreen,
            profile_dir: Some(PathBuf::from("/p")),
            cdp_port: 5,
            url: Some("https://a/".into()),
            width: 3,
            height: 4,
            helper_path: None,
            net_log: Some(PathBuf::from("/n.json")),
            allow_vendor_services: true,
            adblock: false,
            adblock_lists: vec![PathBuf::from("/l.txt")],
        };
        let cli = options.to_cli();
        assert_eq!(cli.mode, Mode::Offscreen);
        assert_eq!(cli.profile, Some(PathBuf::from("/p")));
        assert_eq!(cli.net_log, Some(PathBuf::from("/n.json")));
        assert!(cli.allow_vendor_services);
        assert!(!cli.adblock);
        assert_eq!(cli.adblock_lists, vec![PathBuf::from("/l.txt")]);
        assert!(HelperOptions::default().adblock);
        assert_eq!(cli.url, "https://a/");
        assert_eq!((cli.cdp_port, cli.width, cli.height), (5, 3, 4));
        assert_eq!(HelperOptions::default().to_cli().url, "about:blank");
    }
}
