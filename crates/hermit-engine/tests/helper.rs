//! End-to-end tests: they start the real `hermit` helper (and thus Chromium).

#![cfg(feature = "cef")]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Once;
use std::time::{Duration, Instant};

use hermit_engine::cdp;
use hermit_engine::launcher::{Helper, HelperOptions, Mode};
use hermit_engine::protocol::{self, HelperMessage, HostMessage, Navigate, Resize};

/// Path of the helper binary cargo built for these tests.
fn helper_binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_hermit"))
}

/// Points `TMPDIR` at a short scratch directory once, and returns the scratch root.
///
/// Chromium puts its singleton socket below `$TMPDIR`, and socket paths are
/// limited to about 100 bytes, so the directory has to be short. Every test
/// calls this before it starts anything, and the `Once` keeps the environment
/// change ahead of all of them.
fn scratch_root() -> PathBuf {
    static INIT: Once = Once::new();
    let home = std::env::var_os("HOME").expect("HOME is set");
    let root = Path::new(&home)
        .join(".cache")
        .join("scratch")
        .join("hermit");
    INIT.call_once(|| {
        let tmp = root.join("t");
        std::fs::create_dir_all(&tmp).unwrap();
        unsafe { std::env::set_var("TMPDIR", tmp) };
    });
    root
}

/// A throwaway profile directory below `~/.cache/scratch/hermit`, removed on drop.
struct ScratchProfile(PathBuf);

impl ScratchProfile {
    /// Creates the path for a profile called `name` (the helper creates the directory).
    fn new(name: &str) -> Self {
        let dir = scratch_root().join(format!("engine-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Self(dir)
    }

    /// Returns the profile directory.
    fn path(&self) -> PathBuf {
        self.0.clone()
    }
}

impl Drop for ScratchProfile {
    /// Deletes the profile directory.
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Builds launcher options for the test helper.
fn options(mode: Mode, profile: &ScratchProfile) -> HelperOptions {
    HelperOptions {
        mode,
        profile_dir: Some(profile.path()),
        width: 800,
        height: 600,
        helper_path: Some(helper_binary()),
        ..HelperOptions::default()
    }
}

/// Reports whether a process with this id still exists.
fn process_exists(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

/// Headless mode announces CDP, serves `/json/version`, and shuts down cleanly.
#[test]
fn headless_serves_cdp_and_shuts_down() {
    let profile = ScratchProfile::new("headless");
    let helper = Helper::spawn(options(Mode::Headless, &profile)).unwrap();
    assert!(helper.cdp_endpoint().starts_with("http://127.0.0.1:"));
    assert!(helper.ws_url().starts_with("ws://127.0.0.1:"));
    assert_eq!(helper.ready().mode, Mode::Headless);
    let version = cdp::http_get(helper.cdp_port(), "/json/version").unwrap();
    assert!(version.contains("webSocketDebuggerUrl"));
    assert!(version.contains("Chrome"));
    let pid = helper.pid();
    helper.shutdown().unwrap();
    assert!(!process_exists(pid), "helper {pid} outlived shutdown");
}

/// Offscreen mode paints frames of the size the host asked for.
#[test]
fn offscreen_delivers_frames_of_the_requested_size() {
    let profile = ScratchProfile::new("offscreen");
    let mut helper = Helper::spawn(options(Mode::Offscreen, &profile)).unwrap();
    helper
        .send(&HostMessage::Navigate(Navigate {
            url: "data:text/html,<body style='background:%23c33'>hermit</body>".into(),
        }))
        .unwrap();
    helper
        .send(&HostMessage::Resize(Resize {
            width: 640,
            height: 480,
            device_scale_factor: 1.0,
        }))
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut found = None;
    while found.is_none() && Instant::now() < deadline {
        if let Some(HelperMessage::Frame(frame)) =
            helper.recv_timeout(Duration::from_millis(500)).unwrap()
            && (frame.width, frame.height) == (640, 480)
        {
            found = Some(frame);
        }
    }
    let frame = found.expect("a 640x480 frame arrives");
    assert_eq!(frame.pixels.len(), 640 * 480 * 4);
    assert_eq!(frame.stride, 640 * 4);
    helper.shutdown().unwrap();
}

/// SIGTERM makes the helper send `closed` and exit with status 0.
#[test]
fn sigterm_closes_the_helper_cleanly() {
    let profile = ScratchProfile::new("sigterm");
    let mut child = Command::new(helper_binary())
        .arg("--profile")
        .arg(profile.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let first = protocol::read_helper(&mut stdout).unwrap().unwrap();
    assert!(matches!(first, HelperMessage::Ready(_)));
    let pid = child.id();
    assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGTERM) }, 0);
    let mut closed = false;
    while let Some(message) = protocol::read_helper(&mut stdout).unwrap() {
        closed |= matches!(message, HelperMessage::Closed(_));
    }
    let status = child.wait().unwrap();
    assert!(closed, "no closed message after SIGTERM");
    assert!(status.success(), "exit status {status:?}");
}

/// Closing the helper's stdin shuts it down.
#[test]
fn stdin_eof_shuts_the_helper_down() {
    let profile = ScratchProfile::new("eof");
    let mut child = Command::new(helper_binary())
        .arg("--profile")
        .arg(profile.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let first = protocol::read_helper(&mut stdout).unwrap().unwrap();
    assert!(matches!(first, HelperMessage::Ready(_)));
    drop(child.stdin.take());
    while protocol::read_helper(&mut stdout).unwrap().is_some() {}
    assert!(child.wait().unwrap().success());
}
