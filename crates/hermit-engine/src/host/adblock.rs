//! Process-wide setup of the ad and tracker blocker: the one [`Blocker`], the
//! thread that loads the engine, the thread that reports counters and the
//! latency statistics printed at exit.

use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

use hermit_engine::adblock::blocker::Blocker;
use hermit_engine::adblock::{engine, lists};
use hermit_engine::cli::CliOptions;
use hermit_engine::protocol::{Blocked, HelperMessage};

use super::state;

/// Environment variable that makes the helper print check latencies at exit.
pub const STATS_ENV: &str = "HERMIT_ADBLOCK_STATS";

/// How long `ready` waits for a cached or custom engine to load.
pub const LOAD_WAIT: Duration = Duration::from_secs(5);

/// How often changed counters are pushed to the host.
const REPORT_EVERY: Duration = Duration::from_millis(500);

/// The one blocker of this process, set only when the blocker is on.
static BLOCKER: OnceLock<Blocker> = OnceLock::new();

/// Returns the blocker, or `None` when it is turned off.
pub fn get() -> Option<&'static Blocker> {
    BLOCKER.get()
}

/// Creates the blocker when `options` ask for it and starts loading the engine
/// on a background thread; does nothing with `--no-adblock`.
///
/// With `--adblock-list` the files are compiled, otherwise the compiled cache
/// of the default lists is loaded, or built from the cached list texts when the
/// compiled cache is missing or outdated. Nothing here touches the network.
pub fn install(options: &CliOptions) {
    if !options.adblock {
        return;
    }
    let statistics = std::env::var_os(STATS_ENV).is_some();
    let blocker = BLOCKER.get_or_init(|| Blocker::new(statistics));
    let files = options.adblock_lists.clone();
    thread::spawn(move || load_engine(blocker, &files));
    spawn_reporter();
}

/// Loads the first engine and installs it, then marks the first load done.
fn load_engine(blocker: &'static Blocker, files: &[std::path::PathBuf]) {
    let started = Instant::now();
    if !files.is_empty() {
        match engine::compile_files(files) {
            Ok(engine) => blocker.set_engine(engine),
            Err(error) => {
                eprintln!("hermit: adblock: cannot read a list: {error}");
                blocker.mark_loaded();
            }
        }
        return;
    }
    let dir = lists::cache_dir();
    if let Some(engine) = engine::load_compiled(&dir) {
        blocker.set_engine(engine);
        report_load(started, "compiled cache");
        return;
    }
    blocker.mark_loaded();
    if let Some(engine) = engine::rebuild_compiled(&dir) {
        blocker.set_engine(engine);
        report_load(started, "cached lists");
    }
}

/// Prints how long loading took when statistics are on.
fn report_load(started: Instant, source: &str) {
    if std::env::var_os(STATS_ENV).is_some() {
        eprintln!(
            "hermit: adblock: engine from {source} in {} ms",
            started.elapsed().as_millis()
        );
    }
}

/// Starts the thread that pushes changed per-tab counters to the host.
fn spawn_reporter() {
    thread::spawn(|| {
        let shared = state::shared();
        while !shared.stopping.load(std::sync::atomic::Ordering::SeqCst) {
            thread::sleep(REPORT_EVERY);
            if let Some(tabs) = get().and_then(Blocker::take_changed_counts) {
                shared.output.send(HelperMessage::Blocked(Blocked { tabs }));
            }
        }
    });
}

/// Prints the latency summary to stderr when statistics are on.
pub fn print_statistics() {
    let Some(summary) = get().and_then(Blocker::latency_summary) else {
        return;
    };
    eprintln!(
        "hermit: adblock: {} checks, median {} us, p99 {} us, max {} us",
        summary.count, summary.median_us, summary.p99_us, summary.max_us
    );
}
