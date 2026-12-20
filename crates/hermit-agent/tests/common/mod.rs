//! Shared test support: a fixture HTTP server and a refcounted test browser.
#![allow(dead_code)]

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use hermit_agent::{Browser, Page};

/// Address of the fixture server, started on first use.
static SERVER: OnceLock<SocketAddr> = OnceLock::new();

/// Counter making profile directory names unique within the process.
static PROFILE_COUNTER: AtomicUsize = AtomicUsize::new(0);

/// A browser process shared by the tests of one binary.
struct Running {
    /// The browser process.
    child: Child,
    /// Its profile directory, removed on shutdown.
    profile: PathBuf,
    /// Its CDP endpoint.
    endpoint: String,
}

/// Bookkeeping of the shared browser.
struct Shared {
    /// Number of live [`Lease`]s.
    users: usize,
    /// The browser, when one was launched.
    running: Option<Running>,
}

/// The shared browser, guarded by a mutex.
static SHARED: Mutex<Shared> = Mutex::new(Shared {
    users: 0,
    running: None,
});

/// Directory holding fixtures.
fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

/// Scratch directory for profiles (never `/tmp`).
pub fn scratch_dir() -> PathBuf {
    let home = std::env::var("HOME").expect("HOME is set");
    PathBuf::from(home).join(".cache/scratch/hermit")
}

/// Serves one HTTP connection from the fixture directory.
fn serve(mut stream: TcpStream) {
    let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).is_err() {
        return;
    }
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) if line == "\r\n" || line == "\n" => break,
            Ok(_) => {}
        }
    }
    let target = request_line.split_whitespace().nth(1).unwrap_or("/");
    let path = target.split(['?', '#']).next().unwrap_or("/");
    let name = path.trim_start_matches('/');
    let name = if name.is_empty() { "basic.html" } else { name };
    let file = fixture_dir().join(name);
    let response = match std::fs::read(&file) {
        Ok(body) if !name.contains("..") => {
            let mut out = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .into_bytes();
            out.extend(body);
            out
        }
        _ => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
    };
    let _ = stream.write_all(&response);
    let _ = stream.flush();
}

/// Base URL of the fixture server, starting it on first use.
pub fn base_url() -> String {
    let addr = SERVER.get_or_init(|| {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fixture server");
        let addr = listener.local_addr().expect("local addr");
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                std::thread::spawn(move || serve(stream));
            }
        });
        addr
    });
    format!("http://{addr}")
}

/// Launches the browser and waits for its DevTools port.
#[allow(clippy::zombie_processes)]
fn launch() -> Running {
    let binary =
        std::env::var("HERMIT_TEST_BROWSER").unwrap_or_else(|_| "/usr/bin/chromium".into());
    let n = PROFILE_COUNTER.fetch_add(1, Ordering::SeqCst);
    let scratch = scratch_dir();
    let profile = scratch.join(format!("test-profile-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&profile).expect("create profile dir");
    let mut child = Command::new(binary)
        .args([
            "--headless=new",
            "--remote-debugging-port=0",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-gpu",
            "--disable-dev-shm-usage",
            "--disable-extensions",
            "--disable-background-networking",
            "--no-sandbox",
        ])
        .arg(format!("--user-data-dir={}", profile.display()))
        .arg("about:blank")
        .env("TMPDIR", &profile)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("launch browser");
    let port_file = profile.join("DevToolsActivePort");
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Ok(text) = std::fs::read_to_string(&port_file)
            && let Some(port) = text
                .lines()
                .next()
                .and_then(|l| l.trim().parse::<u16>().ok())
        {
            return Running {
                child,
                profile,
                endpoint: format!("http://127.0.0.1:{port}"),
            };
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_dir_all(&profile);
            panic!("browser did not start");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Stops a launched browser and removes its profile.
fn shutdown(mut running: Running) {
    let _ = running.child.kill();
    let _ = running.child.wait();
    let _ = Command::new("pkill")
        .arg("-f")
        .arg(running.profile.display().to_string())
        .status();
    let _ = std::fs::remove_dir_all(&running.profile);
}

/// A claim on the shared browser; the last lease dropped stops it.
pub struct Lease {
    /// CDP endpoint of the browser.
    pub endpoint: String,
}

impl Lease {
    /// Acquires the shared browser (or `HERMIT_TEST_CDP` when set),
    /// launching it when no test currently uses one.
    pub fn acquire() -> Lease {
        if let Ok(endpoint) = std::env::var("HERMIT_TEST_CDP") {
            return Lease { endpoint };
        }
        let mut shared = SHARED.lock().unwrap_or_else(|e| e.into_inner());
        if shared.running.is_none() {
            shared.running = Some(launch());
        }
        shared.users += 1;
        let endpoint = shared.running.as_ref().expect("running").endpoint.clone();
        Lease { endpoint }
    }
}

impl Drop for Lease {
    /// Releases the claim and stops the browser when no claims remain.
    fn drop(&mut self) {
        if std::env::var("HERMIT_TEST_CDP").is_ok() {
            return;
        }
        let mut shared = SHARED.lock().unwrap_or_else(|e| e.into_inner());
        shared.users -= 1;
        if shared.users == 0
            && let Some(running) = shared.running.take()
        {
            shutdown(running);
        }
    }
}

/// One test's environment: its own connection and tab.
pub struct Env {
    /// Connection to the browser.
    pub browser: Browser,
    /// The test's tab.
    pub page: Page,
    /// Keeps the shared browser alive.
    lease: Lease,
}

impl Env {
    /// Connects and opens a fresh tab.
    pub async fn new() -> Env {
        let lease = Lease::acquire();
        let browser = Browser::connect(&lease.endpoint).await.expect("connect");
        let (page, _) = browser.open("about:blank").await.expect("open tab");
        Env {
            browser,
            page,
            lease,
        }
    }

    /// Connects, opens a tab and navigates to a fixture.
    pub async fn at(fixture: &str) -> Env {
        let env = Env::new().await;
        env.page
            .navigate(&env.url(fixture))
            .await
            .expect("navigate");
        env
    }

    /// Absolute URL of a fixture.
    pub fn url(&self, fixture: &str) -> String {
        format!("{}/{fixture}", base_url())
    }

    /// A second connection to the same browser, as another session would
    /// make.
    pub async fn other_session(&self) -> Browser {
        Browser::connect(&self.lease.endpoint)
            .await
            .expect("connect")
    }

    /// The CDP endpoint in use.
    pub fn endpoint(&self) -> &str {
        &self.lease.endpoint
    }

    /// Closes the test's tab.
    pub async fn close(self) {
        let _ = self.browser.close(self.page.id()).await;
    }
}

/// Drops the fence header and end marker lines of a response, keeping the
/// body and the token footer.
pub fn unfenced(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    assert!(
        lines[0].starts_with("[UNTRUSTED_PAGE_CONTENT nonce="),
        "{text}"
    );
    let end = lines.len() - 2;
    assert!(
        lines[end].starts_with("[END_UNTRUSTED_PAGE_CONTENT nonce="),
        "{text}"
    );
    let mut kept = lines[1..end].to_vec();
    kept.push(lines[end + 1]);
    kept.join("\n")
}

/// Finds the ref (`eN`) of the first snapshot line containing `needle`.
pub fn ref_in(snapshot: &str, needle: &str) -> String {
    let line = snapshot
        .lines()
        .find(|l| l.contains(needle))
        .unwrap_or_else(|| panic!("no line containing {needle:?} in:\n{snapshot}"));
    let start = line.find("[ref=").expect("line has a ref") + 5;
    let end = line[start..].find(']').expect("ref closes") + start;
    line[start..end].to_string()
}
