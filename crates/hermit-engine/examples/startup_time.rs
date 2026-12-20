//! Dev tool: measure how long the helper takes to start.
//!
//! ```text
//! cargo run --release -p hermit-engine --example startup_time -- \
//!     [--runs 5] [--mode headless] [--profile DIR] [--allow-vendor-services]
//! ```
//!
//! One unmeasured run warms the profile; then each run spawns the helper and
//! records the time until `ready` arrives and the time until the answer to a
//! first CDP command (`Browser.getVersion` over the browser websocket). Prints
//! every run and the median of each column in milliseconds.

use std::error::Error;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use hermit_engine::launcher::{Helper, HelperOptions, Mode};
use serde_json::json;
use tungstenite::Message;

/// Result type used throughout this tool.
type Outcome<T> = Result<T, Box<dyn Error>>;

/// What the command line asked for.
#[derive(Debug)]
struct Args {
    /// Number of measured runs.
    runs: usize,
    /// Presentation mode of the helper.
    mode: Mode,
    /// Profile directory, `None` for a scratch profile.
    profile: Option<PathBuf>,
    /// True to leave the vendor services on.
    allow_vendor_services: bool,
    /// False to start the helper without the ad and tracker blocker.
    adblock: bool,
}

/// Parses the command line of this tool.
///
/// # Errors
///
/// Returns an error for unknown flags and missing or malformed values.
fn parse_args() -> Outcome<Args> {
    let mut args = Args {
        runs: 5,
        mode: Mode::Headless,
        profile: None,
        allow_vendor_services: false,
        adblock: true,
    };
    let mut rest = std::env::args().skip(1);
    while let Some(flag) = rest.next() {
        let mut value = || rest.next().ok_or_else(|| format!("{flag} needs a value"));
        match flag.as_str() {
            "--runs" => args.runs = value()?.parse()?,
            "--mode" => args.mode = value()?.parse()?,
            "--profile" => args.profile = Some(PathBuf::from(value()?)),
            "--allow-vendor-services" => args.allow_vendor_services = true,
            "--no-adblock" => args.adblock = false,
            other => return Err(format!("unknown argument {other}").into()),
        }
    }
    Ok(args)
}

/// Starts the helper once and returns (time to ready, time to first CDP answer).
///
/// # Errors
///
/// Returns any launcher or websocket error.
fn one_run(args: &Args, profile: &Path) -> Outcome<(Duration, Duration)> {
    let started = Instant::now();
    let helper = Helper::spawn(HelperOptions {
        mode: args.mode,
        profile_dir: Some(profile.to_path_buf()),
        allow_vendor_services: args.allow_vendor_services,
        adblock: args.adblock,
        ..HelperOptions::default()
    })?;
    let ready = started.elapsed();
    let (mut socket, _) = tungstenite::connect(helper.ws_url())?;
    socket.send(Message::text(
        json!({"id": 1, "method": "Browser.getVersion"}).to_string(),
    ))?;
    loop {
        if let Message::Text(text) = socket.read()?
            && text.contains("\"id\":1")
        {
            break;
        }
    }
    let answered = started.elapsed();
    drop(socket);
    helper.shutdown()?;
    Ok((ready, answered))
}

/// Returns the median of the values.
fn median(mut values: Vec<Duration>) -> Duration {
    values.sort();
    values[values.len() / 2]
}

/// Runs the tool.
///
/// # Errors
///
/// Returns any error from a run.
fn run() -> Outcome<()> {
    let args = parse_args()?;
    let home = std::env::var_os("HOME").ok_or("HOME is not set")?;
    let root = PathBuf::from(home).join(".cache/scratch/hermit");
    std::fs::create_dir_all(root.join("t"))?;
    unsafe { std::env::set_var("TMPDIR", root.join("t")) };
    let scratch = root.join(format!("startup-{}", std::process::id()));
    let profile = args.profile.clone().unwrap_or_else(|| scratch.clone());
    one_run(&args, &profile)?;
    let mut ready = Vec::new();
    let mut answered = Vec::new();
    for run in 1..=args.runs {
        let (to_ready, to_answer) = one_run(&args, &profile)?;
        println!(
            "run {run}: ready {} ms, first CDP answer {} ms",
            to_ready.as_millis(),
            to_answer.as_millis()
        );
        ready.push(to_ready);
        answered.push(to_answer);
    }
    println!(
        "median: ready {} ms, first CDP answer {} ms",
        median(ready).as_millis(),
        median(answered).as_millis()
    );
    if args.profile.is_none() {
        let _ = std::fs::remove_dir_all(&scratch);
    }
    Ok(())
}

/// Entry point: reports errors on stderr and exits non-zero.
fn main() {
    if let Err(error) = run() {
        eprintln!("startup_time: {error}");
        std::process::exit(1);
    }
}
