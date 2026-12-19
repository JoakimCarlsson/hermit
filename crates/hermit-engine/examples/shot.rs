//! Dev tool: start the helper, open a page, run some JavaScript and take a screenshot.
//!
//! ```text
//! cargo run -p hermit-engine --example shot -- \
//!     --mode headless --url https://example.com --out shot.png [--profile DIR] \
//!     [--eval JS]... [--cdp METHOD=JSON]... [--wait-ms N] [--frame-out frame.png] [--hold-ms N]
//! ```
//!
//! The screenshot is taken through CDP `Page.captureScreenshot` on the first
//! page target. `--eval` runs `Runtime.evaluate` and prints each result.
//! With `--mode offscreen`, `--frame-out` additionally dumps the last frame
//! received over the wire protocol as a PNG. `--hold-ms` keeps the helper
//! (and its window) alive for that long after the screenshot.

use std::error::Error;
use std::fs::File;
use std::io::BufWriter;
use std::net::TcpStream;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use hermit_engine::cdp;
use hermit_engine::launcher::{Helper, HelperOptions, Mode};
use hermit_engine::protocol::{Frame, HelperMessage, HostMessage, Resize};
use serde_json::{Value, json};
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

/// Result type used throughout this tool.
type Outcome<T> = Result<T, Box<dyn Error>>;

/// What the command line asked for.
#[derive(Debug, Default)]
struct Args {
    /// Presentation mode of the helper.
    mode: Mode,
    /// Page to open.
    url: String,
    /// Where to write the CDP screenshot.
    out: Option<PathBuf>,
    /// Profile directory.
    profile: Option<PathBuf>,
    /// JavaScript expressions to evaluate before the screenshot.
    evals: Vec<String>,
    /// Raw CDP commands, each `METHOD=JSON`, run in order after the evaluations.
    cdp_calls: Vec<String>,
    /// Extra time to wait after the page reports loaded.
    wait_ms: u64,
    /// Where to write the last wire-protocol frame (offscreen mode).
    frame_out: Option<PathBuf>,
    /// How long to keep the helper alive after the screenshot.
    hold_ms: u64,
}

/// Parses the command line of this tool.
///
/// # Errors
///
/// Returns an error for unknown flags and missing or malformed values.
fn parse_args() -> Outcome<Args> {
    let mut args = Args {
        url: "about:blank".into(),
        wait_ms: 1500,
        ..Args::default()
    };
    let mut rest = std::env::args().skip(1);
    while let Some(flag) = rest.next() {
        let mut value = || rest.next().ok_or_else(|| format!("{flag} needs a value"));
        match flag.as_str() {
            "--mode" => args.mode = value()?.parse()?,
            "--url" => args.url = value()?,
            "--out" => args.out = Some(PathBuf::from(value()?)),
            "--profile" => args.profile = Some(PathBuf::from(value()?)),
            "--eval" => args.evals.push(value()?),
            "--cdp" => args.cdp_calls.push(value()?),
            "--wait-ms" => args.wait_ms = value()?.parse()?,
            "--frame-out" => args.frame_out = Some(PathBuf::from(value()?)),
            "--hold-ms" => args.hold_ms = value()?.parse()?,
            other => return Err(format!("unknown argument {other}").into()),
        }
    }
    Ok(args)
}

/// A minimal CDP client over one websocket.
struct Cdp {
    /// The websocket to the page target.
    socket: WebSocket<MaybeTlsStream<TcpStream>>,
    /// Id of the next request.
    next_id: u64,
}

impl Cdp {
    /// Connects to the first page target of the CDP server on `port`.
    ///
    /// # Errors
    ///
    /// Returns an error when no page target exists or the websocket fails.
    fn connect(port: u16) -> Outcome<Self> {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let list: Value = serde_json::from_str(&cdp::http_get(port, "/json/list")?)?;
            let url = list
                .as_array()
                .into_iter()
                .flatten()
                .find(|target| target["type"] == "page")
                .and_then(|target| target["webSocketDebuggerUrl"].as_str());
            if let Some(url) = url {
                let (socket, _) = tungstenite::connect(url)?;
                return Ok(Self { socket, next_id: 1 });
            }
            if Instant::now() >= deadline {
                return Err("no page target appeared".into());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Sends a command and waits for its response.
    ///
    /// # Errors
    ///
    /// Returns an error when the socket fails or the browser answers with an error.
    fn call(&mut self, method: &str, params: Value) -> Outcome<Value> {
        let id = self.next_id;
        self.next_id += 1;
        let request = json!({"id": id, "method": method, "params": params});
        self.socket.send(Message::text(request.to_string()))?;
        loop {
            let message = self.socket.read()?;
            let Message::Text(text) = message else {
                continue;
            };
            let value: Value = serde_json::from_str(text.as_str())?;
            if value["id"] == id {
                if let Some(error) = value.get("error") {
                    return Err(format!("{method} failed: {error}").into());
                }
                return Ok(value["result"].clone());
            }
        }
    }

    /// Waits until `document.readyState` is `complete` and the URL is not blank.
    ///
    /// # Errors
    ///
    /// Returns an error on timeout or socket failure.
    fn wait_loaded(&mut self, expect_blank: bool) -> Outcome<()> {
        let deadline = Instant::now() + Duration::from_secs(60);
        while Instant::now() < deadline {
            let state = self.call(
                "Runtime.evaluate",
                json!({"expression": "document.readyState + ' ' + location.href"}),
            )?;
            let text = state["result"]["value"].as_str().unwrap_or_default();
            if text.starts_with("complete") && (expect_blank || !text.ends_with("about:blank")) {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        Err("page did not finish loading".into())
    }
}

/// Decodes standard base64, ignoring whitespace.
///
/// # Errors
///
/// Returns an error on a character outside the base64 alphabet.
fn base64_decode(text: &str) -> Outcome<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let mut buffer = 0u32;
    let mut bits = 0;
    for byte in text.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' | b'\n' | b'\r' | b' ' => continue,
            other => return Err(format!("bad base64 byte {other}").into()),
        };
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    Ok(out)
}

/// Writes a BGRA premultiplied frame as an RGBA PNG.
///
/// # Errors
///
/// Returns an error when the file or the encoder fails.
fn write_frame_png(frame: &Frame, path: &PathBuf) -> Outcome<()> {
    let mut rgba = Vec::with_capacity(frame.pixels.len());
    for row in 0..frame.height as usize {
        let start = row * frame.stride as usize;
        let (pixels, _) = frame.pixels[start..start + frame.width as usize * 4].as_chunks::<4>();
        for pixel in pixels {
            let alpha = u32::from(pixel[3]);
            let straight = |channel: u8| {
                (u32::from(channel) * 255 + alpha / 2)
                    .checked_div(alpha)
                    .unwrap_or(0)
                    .min(255) as u8
            };
            rgba.extend_from_slice(&[
                straight(pixel[2]),
                straight(pixel[1]),
                straight(pixel[0]),
                pixel[3],
            ]);
        }
    }
    let mut encoder = png::Encoder::new(
        BufWriter::new(File::create(path)?),
        frame.width,
        frame.height,
    );
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header()?.write_image_data(&rgba)?;
    Ok(())
}

/// Reads frames until none arrives for a second and returns the last one.
///
/// # Errors
///
/// Returns an error when the helper misbehaves or no frame arrived at all.
fn last_frame(helper: &Helper) -> Outcome<Frame> {
    let mut last = None;
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        match helper.recv_timeout(Duration::from_millis(1500))? {
            Some(HelperMessage::Frame(frame)) => last = Some(frame),
            Some(_) => {}
            None if last.is_some() => break,
            None => {}
        }
    }
    last.ok_or_else(|| "no frame received".into())
}

/// Runs the tool.
///
/// # Errors
///
/// Returns any error from launching, CDP or file output.
fn run() -> Outcome<()> {
    let args = parse_args()?;
    let mut helper = Helper::spawn(HelperOptions {
        mode: args.mode,
        profile_dir: args.profile.clone(),
        url: Some(args.url.clone()),
        ..HelperOptions::default()
    })?;
    eprintln!(
        "helper ready: {} ({})",
        helper.cdp_endpoint(),
        helper.ws_url()
    );
    if args.mode == Mode::Offscreen {
        helper.send(&HostMessage::Resize(Resize {
            width: 1280,
            height: 800,
            device_scale_factor: 1.0,
        }))?;
    }
    let mut cdp = Cdp::connect(helper.cdp_port())?;
    cdp.wait_loaded(args.url == "about:blank")?;
    std::thread::sleep(Duration::from_millis(args.wait_ms));
    for expression in &args.evals {
        let result = cdp.call(
            "Runtime.evaluate",
            json!({"expression": expression, "awaitPromise": true, "returnByValue": true}),
        )?;
        println!("{}", result["result"]["value"]);
    }
    for call in &args.cdp_calls {
        let (method, params) = call.split_once('=').unwrap_or((call.as_str(), "{}"));
        let result = cdp.call(method, serde_json::from_str(params)?)?;
        println!("{result}");
        std::thread::sleep(Duration::from_millis(300));
    }
    if let Some(out) = &args.out {
        let shot = cdp.call("Page.captureScreenshot", json!({"format": "png"}))?;
        let bytes = base64_decode(shot["data"].as_str().ok_or("no screenshot data")?)?;
        std::fs::write(out, bytes)?;
        eprintln!("screenshot written to {}", out.display());
    }
    if let Some(path) = &args.frame_out {
        let frame = last_frame(&helper)?;
        write_frame_png(&frame, path)?;
        eprintln!(
            "frame {}x{} written to {}",
            frame.width,
            frame.height,
            path.display()
        );
    }
    std::thread::sleep(Duration::from_millis(args.hold_ms));
    helper.shutdown()?;
    Ok(())
}

/// Entry point: reports errors on stderr and exits non-zero.
fn main() {
    if let Err(error) = run() {
        eprintln!("shot: {error}");
        std::process::exit(1);
    }
}
