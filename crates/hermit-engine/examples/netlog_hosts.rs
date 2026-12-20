//! Dev tool: measure which hosts the helper contacts.
//!
//! ```text
//! cargo run -p hermit-engine --example netlog_hosts -- \
//!     [--secs 45] [--url about:blank] [--allow-vendor-services] [--adblock]
//!     [--keep-log FILE]
//! ```
//!
//! Starts the helper headless on a fresh scratch profile under
//! `~/.cache/scratch/hermit` with `--net-log`, lets it run for `--secs`
//! seconds, shuts it down so the log is complete, then parses the log and
//! prints every distinct host with its request, DNS lookup counts, the log
//! sources that asked for it and the traffic annotation hashes when the log
//! has them. The scratch profile and the log are deleted afterwards unless
//! `--keep-log` names a place for the log. Exits with status 3 when any host
//! was contacted, so it can gate a check.
//!
//! The ad blocker is off for the measurement, since it downloads its filter
//! lists from `easylist.to` and `ublockorigin.github.io` (see `docs/privacy.md`);
//! `--adblock` turns it on and shows that contact, with `HERMIT_CACHE_DIR`
//! pointing at an empty directory so the lists are fetched.

use std::error::Error;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use hermit_engine::launcher::{Helper, HelperOptions};
use hermit_engine::netlog;

/// Result type used throughout this tool.
type Outcome<T> = Result<T, Box<dyn Error>>;

/// What the command line asked for.
#[derive(Debug)]
struct Args {
    /// How long to let the helper run.
    secs: u64,
    /// Page to open.
    url: String,
    /// True to start the helper with the vendor services left on.
    allow_vendor_services: bool,
    /// True to run with the ad blocker on.
    adblock: bool,
    /// Where to keep the raw log, `None` to delete it.
    keep_log: Option<PathBuf>,
}

/// Parses the command line of this tool.
///
/// # Errors
///
/// Returns an error for unknown flags and missing or malformed values.
fn parse_args() -> Outcome<Args> {
    let mut args = Args {
        secs: 45,
        url: "about:blank".into(),
        allow_vendor_services: false,
        adblock: false,
        keep_log: None,
    };
    let mut rest = std::env::args().skip(1);
    while let Some(flag) = rest.next() {
        let mut value = || rest.next().ok_or_else(|| format!("{flag} needs a value"));
        match flag.as_str() {
            "--secs" => args.secs = value()?.parse()?,
            "--url" => args.url = value()?,
            "--keep-log" => args.keep_log = Some(PathBuf::from(value()?)),
            "--allow-vendor-services" => args.allow_vendor_services = true,
            "--adblock" => args.adblock = true,
            other => return Err(format!("unknown argument {other}").into()),
        }
    }
    Ok(args)
}

/// Returns `~/.cache/scratch/hermit`, creating a short `t` directory for `TMPDIR`.
///
/// # Errors
///
/// Returns an error when `HOME` is unset or the directory cannot be created.
fn scratch_root() -> Outcome<PathBuf> {
    let home = std::env::var_os("HOME").ok_or("HOME is not set")?;
    let root = Path::new(&home).join(".cache/scratch/hermit");
    std::fs::create_dir_all(root.join("t"))?;
    unsafe { std::env::set_var("TMPDIR", root.join("t")) };
    Ok(root)
}

/// Runs the helper for the requested time and returns the net-log text.
///
/// # Errors
///
/// Returns any launcher or file error.
fn collect(args: &Args, root: &Path) -> Outcome<String> {
    let stem = format!("netlog-{}", std::process::id());
    let profile = root.join(format!("{stem}-profile"));
    let log = root.join(format!("{stem}.json"));
    let _ = std::fs::remove_dir_all(&profile);
    let started = Instant::now();
    let helper = Helper::spawn(HelperOptions {
        profile_dir: Some(profile.clone()),
        url: Some(args.url.clone()),
        net_log: Some(log.clone()),
        allow_vendor_services: args.allow_vendor_services,
        adblock: args.adblock,
        ..HelperOptions::default()
    })?;
    eprintln!("helper ready after {} ms", started.elapsed().as_millis());
    std::thread::sleep(Duration::from_secs(args.secs).saturating_sub(started.elapsed()));
    helper.shutdown()?;
    let text = std::fs::read_to_string(&log);
    let _ = std::fs::remove_dir_all(&profile);
    if let Some(keep) = &args.keep_log {
        let _ = std::fs::copy(&log, keep);
    }
    let _ = std::fs::remove_file(&log);
    Ok(text?)
}

/// Prints the report as a table.
fn print_report(report: &netlog::Report, args: &Args) {
    println!(
        "{} events, {} s on {} (vendor services {})",
        report.events,
        args.secs,
        args.url,
        if args.allow_vendor_services {
            "allowed"
        } else {
            "blocked"
        }
    );
    println!(
        "{:<48} {:>8} {:>7}  source / annotation",
        "host", "requests", "lookups"
    );
    for (host, stats) in &report.hosts {
        println!(
            "{host:<48} {:>8} {:>7}  {} / {}",
            stats.requests,
            stats.lookups,
            stats.sources.join(","),
            stats.annotations.join(",")
        );
        if let Some(example) = &stats.example {
            println!("    e.g. {example}");
        }
    }
    for (scheme, count) in &report.local {
        println!("(local) {scheme}: {count} request(s)");
    }
    println!("{} distinct host(s) contacted", report.hosts.len());
}

/// Runs the tool.
///
/// # Errors
///
/// Returns any error from launching, reading or parsing.
fn run() -> Outcome<usize> {
    let args = parse_args()?;
    let root = scratch_root()?;
    let report = netlog::parse(&collect(&args, &root)?)?;
    print_report(&report, &args);
    Ok(report.hosts.len())
}

/// Entry point: reports errors on stderr and exits non-zero.
fn main() {
    match run() {
        Ok(0) => {}
        Ok(_) => std::process::exit(3),
        Err(error) => {
            eprintln!("netlog_hosts: {error}");
            std::process::exit(1);
        }
    }
}
