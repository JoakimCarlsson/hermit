//! Measures what the built-in ad and tracker blocker changes on real pages.
//!
//! For each page and for each mode (blocker off, blocker on) it starts a helper
//! on its own profile, loads the page once to warm the HTTP and DNS caches,
//! then loads it again `--runs` times and records: the wall time of the
//! `navigate` tool (which waits for the page to settle), the token estimate of
//! its interactive snapshot, and the requests, finished requests, failures and
//! encoded bytes the helper's pages and frames reported over CDP. It also prints
//! the resident memory of the helper's process tree after the last page.
//!
//! ```text
//! cargo run --release -p hermit-mcp --example adblock_bench -- \
//!     [--runs 3] [--helper PATH] [--list FILE] URL...
//! ```
//!
//! `--list FILE` uses a custom list (see `--adblock-list`) instead of the
//! downloaded ones. Set `HERMIT_ADBLOCK_STATS=1` to make the helper print its
//! per-request check latency at exit.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use hermit_agent::cdp::{Cdp, Event};
use hermit_agent::{ToolOptions, ToolSet};
use hermit_engine::launcher::{Helper, HelperOptions, Mode};
use serde_json::json;

/// Network counters of one page load.
#[derive(Debug, Default, Clone)]
struct Counters {
    /// Requests started, redirects counting again.
    requests: u64,
    /// Requests that finished.
    finished: u64,
    /// Requests that failed or were cancelled.
    failed: u64,
    /// Encoded bytes of the finished requests.
    bytes: u64,
    /// Request ids seen, to count each id once.
    seen: HashSet<String>,
}

/// One measured load.
#[derive(Debug, Clone)]
struct Sample {
    /// Milliseconds the `navigate` tool took.
    millis: f64,
    /// Token estimate of the `navigate` response.
    tokens: usize,
    /// Tokens of the whole snapshot: the shown part plus what the inline cap omitted.
    total_tokens: usize,
    /// Network counters.
    net: Counters,
}

/// Command line options.
struct Args {
    /// Measured loads per page and mode.
    runs: usize,
    /// Helper binary.
    helper: Option<PathBuf>,
    /// Custom list file.
    list: Option<PathBuf>,
    /// Directory that receives the last `navigate` text of every page and mode.
    dump: Option<PathBuf>,
    /// True to measure the blocker-on mode before the blocker-off one.
    on_first: bool,
    /// Pages to load.
    urls: Vec<String>,
}

/// Parses the command line.
fn parse_args() -> Args {
    let mut args = Args {
        runs: 3,
        helper: None,
        list: None,
        dump: None,
        on_first: false,
        urls: Vec::new(),
    };
    let mut rest = std::env::args().skip(1);
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--runs" => args.runs = rest.next().and_then(|v| v.parse().ok()).unwrap_or(3),
            "--helper" => args.helper = rest.next().map(PathBuf::from),
            "--list" => args.list = rest.next().map(PathBuf::from),
            "--dump" => args.dump = rest.next().map(PathBuf::from),
            "--on-first" => args.on_first = true,
            _ => args.urls.push(arg),
        }
    }
    args
}

/// Returns the median of the values.
fn median(mut values: Vec<f64>) -> f64 {
    values.sort_by(|a, b| a.partial_cmp(b).expect("finite"));
    values[values.len() / 2]
}

/// Attaches to a target, enables the network domain and asks for its children.
async fn attach(cdp: &Cdp, target: &str, known: &Arc<Mutex<HashSet<String>>>) {
    if !known.lock().expect("lock").insert(target.to_string()) {
        return;
    }
    let Ok(reply) = cdp
        .send(
            None,
            "Target.attachToTarget",
            json!({"targetId": target, "flatten": true}),
        )
        .await
    else {
        return;
    };
    if let Some(session) = reply["sessionId"].as_str() {
        enable(cdp, session).await;
    }
}

/// Enables network events on a session and auto-attaches its child targets.
async fn enable(cdp: &Cdp, session: &str) {
    let _ = cdp.send(Some(session), "Network.enable", json!({})).await;
    let _ = cdp
        .send(
            Some(session),
            "Target.setAutoAttach",
            json!({"autoAttach": true, "waitForDebuggerOnStart": false, "flatten": true}),
        )
        .await;
}

/// Starts counting network events of every page and frame of the browser.
async fn watch(endpoint: &str) -> (Arc<Mutex<Counters>>, Cdp) {
    let cdp = Cdp::connect(endpoint).await.expect("stats connection");
    let counters = Arc::new(Mutex::new(Counters::default()));
    let known = Arc::new(Mutex::new(HashSet::new()));
    let mut events = cdp.subscribe();
    let task_cdp = cdp.clone();
    let task_counters = counters.clone();
    let task_known = known.clone();
    tokio::spawn(async move {
        while let Ok(event) = events.recv().await {
            handle(&task_cdp, &task_counters, &task_known, event).await;
        }
    });
    let _ = cdp
        .send(None, "Target.setDiscoverTargets", json!({"discover": true}))
        .await;
    if let Ok(list) = cdp.send(None, "Target.getTargets", json!({})).await {
        for info in list["targetInfos"].as_array().cloned().unwrap_or_default() {
            if info["type"] == "page"
                && let Some(id) = info["targetId"].as_str()
            {
                attach(&cdp, id, &known).await;
            }
        }
    }
    (counters, cdp)
}

/// Updates the counters from one event, attaching to new targets.
async fn handle(
    cdp: &Cdp,
    counters: &Arc<Mutex<Counters>>,
    known: &Arc<Mutex<HashSet<String>>>,
    event: Event,
) {
    match event.method.as_str() {
        "Target.targetCreated" => {
            let info = &event.params["targetInfo"];
            if info["type"] == "page"
                && let Some(id) = info["targetId"].as_str()
            {
                attach(cdp, id, known).await;
            }
        }
        "Target.attachedToTarget" if event.session_id.is_some() => {
            if let Some(session) = event.params["sessionId"].as_str() {
                enable(cdp, session).await;
            }
        }
        "Network.requestWillBeSent" => {
            let url = event.params["request"]["url"].as_str().unwrap_or("");
            if url.starts_with("data:") || url.starts_with("blob:") {
                return;
            }
            let mut counters = counters.lock().expect("lock");
            counters.requests += 1;
            if let Some(id) = event.params["requestId"].as_str() {
                counters.seen.insert(id.to_string());
            }
        }
        "Network.loadingFinished" => {
            let mut counters = counters.lock().expect("lock");
            counters.finished += 1;
            counters.bytes += event.params["encodedDataLength"].as_f64().unwrap_or(0.0) as u64;
        }
        "Network.loadingFailed" => counters.lock().expect("lock").failed += 1,
        _ => {}
    }
}

/// Returns the resident memory in MiB of `pid` and all its descendants.
fn tree_rss_mib(pid: u32) -> (f64, f64) {
    let mut parents: HashMap<u32, u32> = HashMap::new();
    let mut rss: HashMap<u32, u64> = HashMap::new();
    for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Some(id) = entry
            .file_name()
            .to_str()
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        let Ok(status) = std::fs::read_to_string(entry.path().join("status")) else {
            continue;
        };
        let field = |name: &str| {
            status
                .lines()
                .find_map(|line| line.strip_prefix(name))
                .and_then(|rest| rest.split_whitespace().next())
                .and_then(|value| value.parse::<u64>().ok())
        };
        if let (Some(parent), Some(kib)) = (field("PPid:"), field("VmRSS:")) {
            parents.insert(id, u32::try_from(parent).unwrap_or(0));
            rss.insert(id, kib);
        }
    }
    let mut total = 0;
    for (id, kib) in &rss {
        let mut cursor = *id;
        let mut descends = cursor == pid;
        while !descends && let Some(parent) = parents.get(&cursor).copied() {
            if parent == pid {
                descends = true;
            }
            if parent == 0 || parent == cursor {
                break;
            }
            cursor = parent;
        }
        if descends {
            total += kib;
        }
    }
    let browser = rss.get(&pid).copied().unwrap_or(0);
    (browser as f64 / 1024.0, total as f64 / 1024.0)
}

/// Measures every page in one mode and returns the samples per page plus the memory.
async fn measure(
    args: &Args,
    adblock: bool,
    label: &str,
) -> (Vec<Vec<Sample>>, (f64, f64), (f64, f64)) {
    let home = std::env::var("HOME").expect("HOME is set");
    let profile = PathBuf::from(home).join(format!(".cache/scratch/hermit/adbench-{label}"));
    let _ = std::fs::remove_dir_all(&profile);
    let helper = Helper::spawn(HelperOptions {
        mode: Mode::Headless,
        profile_dir: Some(profile.clone()),
        helper_path: args.helper.clone(),
        adblock,
        adblock_lists: args.list.iter().cloned().collect(),
        ..HelperOptions::default()
    })
    .expect("start the helper");
    let endpoint = helper.cdp_endpoint().to_string();
    let tools = ToolSet::connect_with(&endpoint, ToolOptions::default())
        .await
        .expect("connect the tools");
    let (counters, _watcher) = watch(&endpoint).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let idle = tree_rss_mib(helper.pid());
    let mut all = Vec::new();
    for (index, url) in args.urls.iter().enumerate() {
        let _ = tools.call("navigate", json!({"url": url})).await;
        tokio::time::sleep(Duration::from_secs(3)).await;
        let mut samples = Vec::new();
        for _ in 0..args.runs {
            let _ = tools.call("navigate", json!({"url": "about:blank"})).await;
            tokio::time::sleep(Duration::from_millis(500)).await;
            *counters.lock().expect("lock") = Counters::default();
            let started = Instant::now();
            let reply = tools.call("navigate", json!({"url": url})).await;
            let millis = started.elapsed().as_secs_f64() * 1000.0;
            tokio::time::sleep(Duration::from_secs(4)).await;
            let tokens = reply.as_ref().map_or(0, |reply| reply.tokens);
            let omitted = reply
                .as_ref()
                .map_or(0, |reply| omitted_tokens(&reply.text));
            if let (Some(dir), Ok(reply)) = (&args.dump, &reply) {
                let _ = std::fs::create_dir_all(dir);
                let _ = std::fs::write(dir.join(format!("{label}-{index}.txt")), &reply.text);
                if let Ok(shot) = tools.call("screenshot", json!({})).await
                    && let Some(image) = shot.image
                {
                    let _ = std::fs::write(dir.join(format!("{label}-{index}.png")), image);
                }
            }
            let net = counters.lock().expect("lock").clone();
            samples.push(Sample {
                millis,
                tokens,
                total_tokens: tokens + omitted,
                net,
            });
        }
        all.push(samples);
    }
    let memory = tree_rss_mib(helper.pid());
    drop(tools);
    let _ = helper.shutdown();
    let _ = std::fs::remove_dir_all(&profile);
    (all, idle, memory)
}

/// Reads the token count of the omitted part from the cap line of a snapshot
/// (`… N lines (~T tokens) omitted; ...`); zero when nothing was omitted.
fn omitted_tokens(text: &str) -> usize {
    text.lines()
        .rev()
        .find(|line| line.contains(" tokens) omitted"))
        .and_then(|line| line.split("(~").nth(1))
        .and_then(|rest| rest.split(' ').next())
        .and_then(|number| number.parse().ok())
        .unwrap_or(0)
}

/// Prints one table row of medians.
fn row(label: &str, samples: &[Sample]) {
    let pick = |f: &dyn Fn(&Sample) -> f64| median(samples.iter().map(f).collect());
    println!(
        "  {label:<4} requests {:>5.0}  finished {:>5.0}  failed {:>4.0}  MB {:>6.2}  navigate ms {:>7.0}  tokens shown {:>5.0}  whole {:>6.0}",
        pick(&|s| s.net.requests as f64),
        pick(&|s| s.net.finished as f64),
        pick(&|s| s.net.failed as f64),
        pick(&|s| s.net.bytes as f64 / 1e6),
        pick(&|s| s.millis),
        pick(&|s| s.tokens as f64),
        pick(&|s| s.total_tokens as f64),
    );
}

/// Runs both modes and prints the comparison.
#[tokio::main]
async fn main() {
    let args = parse_args();
    assert!(!args.urls.is_empty(), "give at least one URL");
    let (off, off_idle, off_memory, on, on_idle, on_memory);
    if args.on_first {
        (on, on_idle, on_memory) = measure(&args, true, "on").await;
        (off, off_idle, off_memory) = measure(&args, false, "off").await;
    } else {
        (off, off_idle, off_memory) = measure(&args, false, "off").await;
        (on, on_idle, on_memory) = measure(&args, true, "on").await;
    }
    for (index, url) in args.urls.iter().enumerate() {
        println!("{url}");
        row("off", &off[index]);
        row("on", &on[index]);
    }
    println!(
        "memory idle on about:blank (MiB): off browser {:.0} tree {:.0}; on browser {:.0} tree {:.0}",
        off_idle.0, off_idle.1, on_idle.0, on_idle.1
    );
    println!(
        "memory after the last page (MiB): off browser {:.0} tree {:.0}; on browser {:.0} tree {:.0}",
        off_memory.0, off_memory.1, on_memory.0, on_memory.1
    );
}
