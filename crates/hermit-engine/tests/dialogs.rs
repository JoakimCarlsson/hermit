//! Browser-UI features that need a window must not crash a windowless helper.
//!
//! Each probe starts the real `hermit` helper, loads a tiny local page and asks
//! the page for the feature (FedCM, WebAuthn, pickers, permission prompts, ...).
//! A probe passes when the helper process is still alive afterwards. The FedCM
//! probe also needs an identity provider, which the fixture server plays on
//! `127.0.0.1` while the relying party page lives on `localhost`.

#![cfg(feature = "cef")]

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once};
use std::time::Duration;

use hermit_engine::cdp;
use hermit_engine::launcher::{Helper, HelperOptions, Mode};
use serde_json::{Value, json};
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

/// A page with one of every form control and a video element.
const BLANK_PAGE: &str = "<title>probe</title><body><input id=f type=file><input id=c type=color>\
<input id=d type=date><select id=s><option>a<option>b</select><video id=v muted></video>hi</body>";

/// A page that asks for confirmation before it is left.
const UNLOAD_PAGE: &str = "<title>unload</title><body>stay<script>\
window.addEventListener('beforeunload', e => { e.preventDefault(); e.returnValue = 'stay'; });</script>";

/// Path of the helper: the bundle `hermit.app` next to the binary cargo built
/// for these tests on macOS, that binary itself elsewhere.
fn helper_binary() -> PathBuf {
    let built = PathBuf::from(env!("CARGO_BIN_EXE_hermit"));
    built
        .parent()
        .and_then(hermit_engine::launcher::helper_in)
        .unwrap_or(built)
}

/// Points `TMPDIR` at a short scratch directory once, and returns the scratch root.
///
/// Chromium puts its singleton socket below `$TMPDIR`, and socket paths are
/// limited to about 100 bytes, so the directory has to be short.
fn scratch_root() -> PathBuf {
    static INIT: Once = Once::new();
    let home = std::env::home_dir().expect("the home directory is known");
    let root = home.join(".cache").join("scratch").join("hermit");
    INIT.call_once(|| {
        let tmp = root.join("t");
        std::fs::create_dir_all(&tmp).unwrap();
        unsafe { std::env::set_var("TMPDIR", tmp) };
    });
    root
}

/// A throwaway profile directory, removed on drop.
struct ScratchProfile(PathBuf);

impl ScratchProfile {
    /// Creates the path for a profile called `name`.
    fn new(name: &str) -> Self {
        let dir = scratch_root().join(format!("dialogs-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Self(dir)
    }
}

impl Drop for ScratchProfile {
    /// Deletes the profile directory.
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Builds the response of the fixture server for a request.
///
/// `host` is the `Host` header (`localhost:PORT` is the relying party,
/// `127.0.0.1:PORT` the identity provider) and `authorized` tells whether the
/// request carried an `Authorization` header.
fn respond(host: &str, path: &str, authorized: bool) -> Vec<u8> {
    let idp = format!(
        "http://127.0.0.1:{}",
        host.rsplit(':').next().unwrap_or("0")
    );
    let (status, headers, kind, body): (&str, Vec<String>, &str, String) = match path {
        "/.well-known/web-identity" => (
            "200 OK",
            vec![],
            "application/json",
            json!({"provider_urls": [format!("{idp}/fedcm/config.json")]}).to_string(),
        ),
        "/fedcm/config.json" => (
            "200 OK",
            vec![],
            "application/json",
            json!({
                "accounts_endpoint": "/fedcm/accounts",
                "client_metadata_endpoint": "/fedcm/metadata",
                "id_assertion_endpoint": "/fedcm/assert",
                "login_url": "/fedcm/login",
                "branding": {"name": "Fixture IdP"}
            })
            .to_string(),
        ),
        "/fedcm/accounts" => (
            "200 OK",
            vec![],
            "application/json",
            json!({"accounts": [{
                "id": "1", "name": "Test User", "email": "test@example.invalid",
                "given_name": "Test", "approved_clients": []
            }]})
            .to_string(),
        ),
        "/fedcm/metadata" => (
            "200 OK",
            vec![],
            "application/json",
            json!({"privacy_policy_url": format!("{idp}/pp"), "terms_of_service_url": format!("{idp}/tos")})
                .to_string(),
        ),
        "/fedcm/login" => (
            "200 OK",
            vec!["Set-Login: logged-in".to_string()],
            "text/html",
            "<title>idp</title>signed in".to_string(),
        ),
        "/unload.html" => ("200 OK", vec![], "text/html", UNLOAD_PAGE.to_string()),
        "/basicauth" if authorized => ("200 OK", vec![], "text/html", "<title>authorized</title>ok".into()),
        "/basicauth" => (
            "401 Unauthorized",
            vec!["WWW-Authenticate: Basic realm=\"fixture\"".to_string()],
            "text/html",
            "<title>denied</title>denied".into(),
        ),
        "/download" => (
            "200 OK",
            vec!["Content-Disposition: attachment; filename=\"probe.bin\"".to_string()],
            "application/octet-stream",
            "payload".into(),
        ),
        _ => ("200 OK", vec![], "text/html", BLANK_PAGE.to_string()),
    };
    let mut head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n",
        body.len()
    );
    for header in headers {
        head.push_str(&header);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    head.push_str(&body);
    head.into_bytes()
}

/// Serves one HTTP connection of the fixture server.
fn serve(mut stream: TcpStream) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
        return;
    }
    let (mut host, mut authorized) = (String::new(), false);
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) if line.trim().is_empty() => break,
            Ok(_) => {
                let lower = line.to_ascii_lowercase();
                if let Some(value) = lower.strip_prefix("host:") {
                    host = value.trim().to_string();
                }
                authorized |= lower.starts_with("authorization:");
            }
        }
    }
    let target = request_line.split_whitespace().nth(1).unwrap_or("/");
    let path = target.split(['?', '#']).next().unwrap_or("/");
    let _ = stream.write_all(&respond(&host, path, authorized));
}

/// The fixture server: a relying party and an identity provider on one port.
struct Site {
    /// Port of the server.
    port: u16,
    /// Set to stop the accept loop.
    stop: Arc<AtomicBool>,
}

impl Site {
    /// Starts the server on a free port of the loopback interface.
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        std::thread::spawn(move || {
            while !flag.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        stream.set_nonblocking(false).unwrap();
                        std::thread::spawn(move || serve(stream));
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(10)),
                }
            }
        });
        Self { port, stop }
    }

    /// Returns a URL on the relying party origin (`localhost`).
    fn rp(&self, path: &str) -> String {
        format!("http://localhost:{}{path}", self.port)
    }

    /// Returns a URL on the identity provider origin (`127.0.0.1`).
    fn idp(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }
}

impl Drop for Site {
    /// Stops the accept loop.
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

/// Reports whether process `pid` exists and is not a zombie.
#[cfg(target_os = "linux")]
fn alive(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|stat| {
            stat.rsplit(')')
                .next()
                .and_then(|rest| rest.trim().chars().next())
        })
        .is_some_and(|state| state != 'Z')
}

/// Reports whether process `pid` exists and is not a zombie.
#[cfg(target_os = "macos")]
fn alive(pid: u32) -> bool {
    std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .is_ok_and(|out| {
            let state = String::from_utf8_lossy(&out.stdout);
            !state.trim().is_empty() && !state.trim_start().starts_with('Z')
        })
}

/// Reports whether process `pid` exists.
#[cfg(windows)]
fn alive(pid: u32) -> bool {
    std::process::Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/NH"])
        .output()
        .is_ok_and(|out| String::from_utf8_lossy(&out.stdout).contains(&pid.to_string()))
}

/// A helper with one CDP socket on its first page.
struct Session {
    /// The running helper.
    helper: Helper,
    /// The page's CDP socket.
    socket: WebSocket<MaybeTlsStream<TcpStream>>,
    /// The next command id.
    next: u64,
    /// The profile, removed on drop.
    _profile: ScratchProfile,
}

impl Session {
    /// Starts a helper in `mode` on a fresh profile named `name` and attaches to its page.
    ///
    /// # Panics
    ///
    /// Panics when the helper does not start or has no page target.
    fn start(mode: Mode, name: &str) -> Self {
        let profile = ScratchProfile::new(name);
        let helper = Helper::spawn(HelperOptions {
            mode,
            profile_dir: Some(profile.0.clone()),
            width: 800,
            height: 600,
            helper_path: Some(helper_binary()),
            adblock: false,
            ..HelperOptions::default()
        })
        .unwrap();
        let list = cdp::http_get(helper.cdp_port(), "/json/list").unwrap();
        let list: Value = serde_json::from_str(&list).unwrap();
        let url = list
            .as_array()
            .unwrap()
            .iter()
            .find(|target| target["type"] == "page")
            .and_then(|target| target["webSocketDebuggerUrl"].as_str())
            .unwrap()
            .to_string();
        let (socket, _) = tungstenite::connect(url).unwrap();
        if let MaybeTlsStream::Plain(stream) = socket.get_ref() {
            stream
                .set_read_timeout(Some(Duration::from_secs(12)))
                .unwrap();
        }
        Self {
            helper,
            socket,
            next: 1,
            _profile: profile,
        }
    }

    /// Sends one CDP command and returns its `result`, or an error text when
    /// the socket fails, the read times out or the browser answers with an error.
    fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next;
        self.next += 1;
        let request = json!({"id": id, "method": method, "params": params});
        self.socket
            .send(Message::text(request.to_string()))
            .map_err(|error| format!("send: {error}"))?;
        loop {
            let message = self
                .socket
                .read()
                .map_err(|error| format!("read: {error}"))?;
            let Message::Text(text) = message else {
                continue;
            };
            let value: Value = serde_json::from_str(text.as_str()).unwrap();
            if value["id"] == id {
                return match value.get("error") {
                    Some(error) => Err(error.to_string()),
                    None => Ok(value["result"].clone()),
                };
            }
        }
    }

    /// Navigates the page and waits until its `readyState` is `complete`.
    fn open(&mut self, url: &str) {
        self.call("Page.navigate", json!({"url": url})).unwrap();
        for _ in 0..50 {
            std::thread::sleep(Duration::from_millis(100));
            let state = self.eval_plain("document.readyState");
            if state.as_deref() == Ok("complete")
                && self
                    .eval_plain("location.href")
                    .is_ok_and(|href| href == url)
            {
                return;
            }
        }
    }

    /// Evaluates a plain expression with a user gesture and returns its string value.
    fn eval_plain(&mut self, expression: &str) -> Result<String, String> {
        let result = self.call(
            "Runtime.evaluate",
            json!({"expression": expression, "returnByValue": true, "userGesture": true}),
        )?;
        Ok(result["result"]["value"]
            .as_str()
            .map_or_else(|| result["result"].to_string(), str::to_string))
    }

    /// Runs `body` as an async function in the page, giving it five seconds to
    /// settle, and returns `ok:VALUE`, `rejected:NAME: MESSAGE` or `pending`.
    fn run(&mut self, body: &str) -> Result<String, String> {
        let expression = format!(
            "(async () => {{ try {{ const v = await Promise.race([(async () => {{ {body} }})(), \
new Promise(r => setTimeout(() => r('\\u0000pending'), 5000))]); \
return v === '\\u0000pending' ? 'pending' : 'ok:' + String(v); }} \
catch (e) {{ return 'rejected:' + e.name + ': ' + e.message; }} }})()"
        );
        let result = self.call(
            "Runtime.evaluate",
            json!({"expression": expression, "awaitPromise": true, "returnByValue": true, "userGesture": true}),
        )?;
        Ok(result["result"]["value"]
            .as_str()
            .map_or_else(|| result["result"].to_string(), str::to_string))
    }

    /// Reports whether the helper process is still running.
    fn alive(&self) -> bool {
        alive(self.helper.pid())
    }

    /// Presses and releases the left mouse button at a point of the page and
    /// returns `clicked` or the error text of the failed command.
    fn click(&mut self, x: f64, y: f64) -> String {
        for kind in ["mouseMoved", "mousePressed", "mouseReleased"] {
            let sent = self.call(
                "Input.dispatchMouseEvent",
                json!({"type": kind, "x": x, "y": y, "button": "left", "clickCount": 1}),
            );
            if let Err(error) = sent {
                return format!("error: {error}");
            }
        }
        "clicked".to_string()
    }
}

/// What a probe found.
#[derive(Debug)]
struct Finding {
    /// What the page saw, or why the page could not be asked.
    seen: String,
    /// Whether the helper survived the probe.
    survived: bool,
}

/// Runs one probe: loads `start` (after signing in to the fixture IdP when
/// `login` is set), runs `body` in the page, waits, and checks the helper.
fn probe(site: &Site, mode: Mode, name: &str, start: &str, login: bool, body: &str) -> Finding {
    let mut session = Session::start(mode, name);
    if login {
        session.open(&site.idp("/fedcm/login"));
    }
    session.open(&site.rp(start));
    let mut seen = session
        .run(body)
        .unwrap_or_else(|error| format!("error: {error}"));
    if name.starts_with("click_")
        && let Some((x, y)) = seen
            .strip_prefix("ok:")
            .and_then(|text| text.split_once(','))
        && let (Ok(x), Ok(y)) = (x.parse::<f64>(), y.parse::<f64>())
    {
        seen = session.click(x, y);
    }
    std::thread::sleep(Duration::from_millis(1500));
    let survived = session.alive();
    let seen = if survived {
        let url = session.eval_plain("location.href").unwrap_or_default();
        format!("{seen} [url {url}]")
    } else {
        let status = session.helper.try_wait().ok().flatten();
        format!("{seen} [exit {status:?}]")
    };
    if survived {
        drop(session.socket);
        let _ = session.helper.shutdown();
    }
    Finding { seen, survived }
}

/// The FedCM request script run by the relying party page.
fn fedcm_script(site: &Site) -> String {
    format!(
        "return JSON.stringify(await navigator.credentials.get({{mediation: 'required', identity: \
{{providers: [{{configURL: {:?}, clientId: 'client'}}]}}}}));",
        site.idp("/fedcm/config.json")
    )
}

/// The probes: name, start path and script, after a login to the IdP when the name starts with `fedcm`.
fn probes(site: &Site) -> Vec<(String, String, String)> {
    let mut list: Vec<(String, String, String)> =
        vec![("fedcm".into(), "/blank.html".into(), fedcm_script(site))];
    let scripts: &[(&str, &str)] = &[
        (
            "webauthn_create",
            "return await navigator.credentials.create({publicKey: {challenge: new Uint8Array(32), rp: {name: 'x'}, user: {id: new Uint8Array(4), name: 'u', displayName: 'u'}, pubKeyCredParams: [{type: 'public-key', alg: -7}]}});",
        ),
        (
            "webauthn_get",
            "return await navigator.credentials.get({publicKey: {challenge: new Uint8Array(32), rpId: 'localhost'}});",
        ),
        (
            "webauthn_conditional",
            "return await navigator.credentials.get({mediation: 'conditional', publicKey: {challenge: new Uint8Array(32), rpId: 'localhost'}});",
        ),
        (
            "password_credential",
            "return await navigator.credentials.get({password: true, mediation: 'required'});",
        ),
        (
            "open_file_picker",
            "return await window.showOpenFilePicker();",
        ),
        (
            "save_file_picker",
            "return await window.showSaveFilePicker();",
        ),
        (
            "directory_picker",
            "return await window.showDirectoryPicker();",
        ),
        (
            "input_file_click",
            "document.getElementById('f').click(); return 'clicked';",
        ),
        (
            "input_color_click",
            "document.getElementById('c').click(); return 'clicked';",
        ),
        (
            "input_date_picker",
            "document.getElementById('d').showPicker(); return 'shown';",
        ),
        (
            "select_picker",
            "document.getElementById('s').showPicker(); return 'shown';",
        ),
        ("print", "window.print(); return 'returned';"),
        (
            "notifications",
            "return await Notification.requestPermission();",
        ),
        (
            "geolocation",
            "return await new Promise((ok, no) => navigator.geolocation.getCurrentPosition(p => ok('position'), e => no(new Error('code ' + e.code + ' ' + e.message))));",
        ),
        (
            "camera",
            "return await navigator.mediaDevices.getUserMedia({video: true});",
        ),
        (
            "microphone",
            "return await navigator.mediaDevices.getUserMedia({audio: true});",
        ),
        (
            "screen_capture",
            "return await navigator.mediaDevices.getDisplayMedia({video: true});",
        ),
        (
            "clipboard_read",
            "return await navigator.clipboard.readText();",
        ),
        (
            "clipboard_read_rich",
            "return await navigator.clipboard.read();",
        ),
        (
            "payment",
            "return await new PaymentRequest([{supportedMethods: 'https://example.com/pay'}], {total: {label: 't', amount: {currency: 'USD', value: '1'}}}).show();",
        ),
        (
            "share",
            "return await navigator.share({title: 'x', text: 'y'});",
        ),
        (
            "bluetooth",
            "return await navigator.bluetooth.requestDevice({acceptAllDevices: true});",
        ),
        (
            "usb",
            "return await navigator.usb.requestDevice({filters: []});",
        ),
        ("serial", "return await navigator.serial.requestPort();"),
        (
            "hid",
            "return await navigator.hid.requestDevice({filters: []});",
        ),
        (
            "click_file",
            "const r = document.getElementById('f').getBoundingClientRect(); return (r.x + 5) + ',' + (r.y + 5);",
        ),
        (
            "click_color",
            "const r = document.getElementById('c').getBoundingClientRect(); return (r.x + 5) + ',' + (r.y + 5);",
        ),
        (
            "click_date",
            "const r = document.getElementById('d').getBoundingClientRect(); return (r.x + 5) + ',' + (r.y + 5);",
        ),
        (
            "click_select",
            "const r = document.getElementById('s').getBoundingClientRect(); return (r.x + 5) + ',' + (r.y + 5);",
        ),
        (
            "protocol_mailto",
            "setTimeout(() => { location.href = 'mailto:a@example.invalid'; }, 100); await new Promise(r => setTimeout(r, 2000)); return 'navigated';",
        ),
        (
            "protocol_custom",
            "setTimeout(() => { location.href = 'xyzapp://open'; }, 100); await new Promise(r => setTimeout(r, 2000)); return 'navigated';",
        ),
        (
            "register_protocol_handler",
            "navigator.registerProtocolHandler('web+probe', location.origin + '/h?u=%s'); return 'registered';",
        ),
        ("window_close", "window.close(); return 'closed';"),
        (
            "midi",
            "return await navigator.requestMIDIAccess({sysex: true});",
        ),
        (
            "window_management",
            "return JSON.stringify((await window.getScreenDetails()).screens.length);",
        ),
        (
            "local_fonts",
            "return (await window.queryLocalFonts()).length;",
        ),
        ("eye_dropper", "return await new EyeDropper().open();"),
        (
            "idle_detector",
            "return await IdleDetector.requestPermission();",
        ),
        (
            "storage_access",
            "return await document.requestStorageAccess();",
        ),
        (
            "window_open",
            "const w = window.open('/blank.html', '_blank'); return w ? 'opened' : 'null';",
        ),
        (
            "window_open_features",
            "const w = window.open('/blank.html', 'x', 'popup,width=300,height=200'); return w ? 'opened' : 'null';",
        ),
        (
            "fullscreen_page",
            "return await document.documentElement.requestFullscreen();",
        ),
        (
            "pointer_lock",
            "return await document.body.requestPointerLock();",
        ),
        (
            "pip_video",
            "const v = document.getElementById('v'); const c = document.createElement('canvas'); c.getContext('2d').fillRect(0,0,10,10); v.srcObject = c.captureStream(); await v.play(); return await v.requestPictureInPicture();",
        ),
        (
            "document_pip",
            "return await documentPictureInPicture.requestWindow();",
        ),
        (
            "fullscreen_video",
            "const v = document.getElementById('v'); const c = document.createElement('canvas'); c.getContext('2d').fillRect(0,0,10,10); v.srcObject = c.captureStream(); await v.play(); return await v.requestFullscreen();",
        ),
        (
            "alert",
            "setTimeout(() => { window.__r = alert('x'); window.__done = 1; }, 0); await new Promise(r => setTimeout(r, 1000)); return 'done=' + window.__done;",
        ),
        (
            "confirm",
            "setTimeout(() => { window.__r = confirm('x'); window.__done = 1; }, 0); await new Promise(r => setTimeout(r, 1000)); return 'done=' + window.__done + ' result=' + window.__r;",
        ),
        (
            "prompt",
            "setTimeout(() => { window.__r = prompt('x'); window.__done = 1; }, 0); await new Promise(r => setTimeout(r, 1000)); return 'done=' + window.__done + ' result=' + window.__r;",
        ),
        (
            "presentation",
            "return await new PresentationRequest(['https://example.com/']).start();",
        ),
        (
            "remote_playback",
            "const v = document.getElementById('v'); return await v.remote.prompt();",
        ),
        (
            "web_otp",
            "return await navigator.credentials.get({otp: {transport: ['sms']}});",
        ),
        (
            "digital_credential",
            "return await navigator.credentials.get({digital: {requests: [{protocol: 'openid4vp', data: {}}]}});",
        ),
    ];
    for (name, script) in scripts {
        list.push(((*name).into(), "/blank.html".into(), (*script).into()));
    }
    list.push((
        "beforeunload".into(),
        "/unload.html".into(),
        "setTimeout(() => { location.href = '/blank.html'; }, 100); await new Promise(r => setTimeout(r, 2500)); return 'at ' + location.pathname;".into(),
    ));
    list.push((
        "basic_auth".into(),
        "/blank.html".into(),
        "setTimeout(() => { location.href = '/basicauth'; }, 100); await new Promise(r => setTimeout(r, 2500)); return 'navigating';".into(),
    ));
    list.push((
        "download".into(),
        "/blank.html".into(),
        "setTimeout(() => { location.href = '/download'; }, 100); await new Promise(r => setTimeout(r, 2500)); return 'navigating';".into(),
    ));
    list
}

/// Returns the mode under test: `$PROBE_MODE` (`headless` or `offscreen`), headless by default.
fn mode_under_test() -> Mode {
    match std::env::var("PROBE_MODE").as_deref() {
        Ok("offscreen") => Mode::Offscreen,
        _ => Mode::Headless,
    }
}

/// Runs every probe (or those named in `$PROBE_ONLY`, comma separated) in the
/// mode of `$PROBE_MODE` and prints one line per probe. It asserts nothing, so
/// a crash shows up in the table and not as a failure; run it with
/// `cargo test -p hermit-engine --test dialogs probe_table -- --ignored --nocapture`.
#[test]
#[ignore = "exploration table, takes minutes"]
fn probe_table() {
    let site = Site::start();
    let only = std::env::var("PROBE_ONLY").ok();
    for (name, start, script) in probes(&site) {
        if let Some(only) = &only
            && !only.split(',').any(|wanted| wanted == name)
        {
            continue;
        }
        let finding = probe(
            &site,
            mode_under_test(),
            &name,
            &start,
            name == "fedcm",
            &script,
        );
        println!(
            "PROBE {name:24} {} | {}",
            if finding.survived { "alive" } else { "EXITED" },
            finding.seen
        );
    }
}

/// The Digital Credentials API shows a web-modal dialog that a windowless
/// helper cannot host; with the feature off the helper survives and the
/// request is rejected.
#[test]
fn digital_credentials_request_is_rejected_without_crashing() {
    let site = Site::start();
    let script = "return await navigator.credentials.get({digital: {requests: [{protocol: 'openid4vp', data: {}}]}});";
    for mode in [Mode::Headless, Mode::Offscreen] {
        let finding = probe(&site, mode, "digital-test", "/blank.html", false, script);
        assert!(finding.survived, "{mode:?}: helper died: {finding:?}");
        assert!(
            finding.seen.starts_with("rejected:"),
            "{mode:?}: the promise must reject: {finding:?}"
        );
    }
}

/// `window.print()` returns and the page stays responsive: without a print
/// handler Chromium's print preview has no window and blocks the renderer
/// for good.
#[test]
fn print_returns_and_the_page_stays_responsive() {
    let site = Site::start();
    for mode in [Mode::Headless, Mode::Offscreen] {
        let finding = probe(
            &site,
            mode,
            "print-test",
            "/blank.html",
            false,
            "window.print(); return 'returned';",
        );
        assert!(finding.survived, "{mode:?}: helper died: {finding:?}");
        assert!(
            finding.seen.starts_with("ok:returned")
                && finding.seen.contains("[url http://localhost"),
            "{mode:?}: the page must answer after print: {finding:?}"
        );
    }
}

/// A FedCM request while the profile is signed in to the identity provider must
/// not take the helper down, and the page's promise must settle with a rejection.
#[test]
fn fedcm_request_is_rejected_without_crashing() {
    let site = Site::start();
    for mode in [Mode::Headless, Mode::Offscreen] {
        let finding = probe(
            &site,
            mode,
            "fedcm-test",
            "/blank.html",
            true,
            &fedcm_script(&site),
        );
        assert!(finding.survived, "{mode:?}: helper died: {finding:?}");
        assert!(
            finding.seen.starts_with("rejected:"),
            "{mode:?}: the promise must reject: {finding:?}"
        );
    }
}
