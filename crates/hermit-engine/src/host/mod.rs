//! The CEF-linked half of the helper: everything the `hermit` binary does.

mod adblock;
mod app;
mod fetch;
mod filter;
pub(crate) mod handlers;
mod input;
#[cfg(target_os = "macos")]
mod mac;
mod prefs;
mod process;
mod scan;
mod state;
mod storage;
pub(crate) mod ui;
mod views;

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use cef::args::Args;
use cef::{
    CefString, ImplCommandLine, LogSeverity, Settings, api_hash, execute_process, initialize,
    run_message_loop, shutdown,
};
use hermit_engine::cdp;
use hermit_engine::cli::{CliOptions, Mode, Parsed, USAGE};
use hermit_engine::privacy;
use hermit_engine::protocol::{self, HelperMessage, HostMessage, PROTOCOL_VERSION, Ready};
use hermit_engine::writer::Output;

use state::{Shared, ViewSize};

/// How long the helper waits for the CDP server to answer.
const CDP_TIMEOUT: Duration = Duration::from_secs(30);

/// Exit code for command line errors.
const EXIT_USAGE: u8 = 2;

/// Exit code for runtime failures.
const EXIT_FAILURE: u8 = 1;

/// Runs the helper: a CEF subprocess, or the browser process.
pub fn main() -> ExitCode {
    #[cfg(target_os = "macos")]
    let Some(_library) = mac::load_framework() else {
        return ExitCode::from(EXIT_FAILURE);
    };
    let _ = api_hash(cef::sys::CEF_API_VERSION_LAST, 0);
    let args = Args::new();
    let is_browser = args
        .as_cmd_line()
        .is_some_and(|line| line.has_switch(Some(&CefString::from("type"))) == 0);
    if !is_browser {
        return run_subprocess(&args);
    }
    match CliOptions::parse(std::env::args().skip(1)) {
        Ok(Parsed::Help) => {
            let _ = io::stdout().write_all(USAGE.as_bytes());
            ExitCode::SUCCESS
        }
        Ok(Parsed::Run(options)) => run_browser(&args, options),
        Err(error) => {
            eprintln!("hermit: {error}\n\n{USAGE}");
            ExitCode::from(EXIT_USAGE)
        }
    }
}

/// Runs a renderer, GPU or utility process until CEF is done with it.
fn run_subprocess(args: &Args) -> ExitCode {
    let mut app = scan::new_subprocess_app();
    let code = execute_process(
        Some(args.as_main_args()),
        Some(&mut app),
        std::ptr::null_mut(),
    );
    ExitCode::from(u8::try_from(code).unwrap_or(EXIT_FAILURE))
}

/// Returns the absolute form of the profile directory, creating it.
///
/// Chromium keeps a few small scratch files (and its singleton socket) below
/// `$TMPDIR`; keep that path short, since socket paths are limited to about
/// 100 bytes.
fn prepare_profile(options: &CliOptions) -> io::Result<PathBuf> {
    let profile = options.profile_dir();
    fs::create_dir_all(&profile)?;
    fs::canonicalize(profile)
}

/// Builds the CEF settings for this run.
fn build_settings(options: &CliOptions, profile: &Path, port: u16) -> Settings {
    let text = |value: &Path| CefString::from(value.to_string_lossy().as_ref());
    let mut settings = Settings {
        no_sandbox: 1,
        command_line_args_disabled: 1,
        disable_signal_handlers: 1,
        persist_session_cookies: 1,
        windowless_rendering_enabled: i32::from(options.mode != Mode::Window),
        remote_debugging_port: i32::from(port),
        log_severity: LogSeverity::WARNING,
        root_cache_path: text(profile),
        cache_path: text(profile),
        log_file: text(&profile.join("hermit-cef.log")),
        locale: CefString::from("en-US"),
        ..Default::default()
    };
    apply_resource_dirs(&mut settings);
    settings
}

/// Points CEF at the resources next to the loaded `libcef.so`.
///
/// The library may come from the cache directory through the runpath, not from
/// next to the executable, so its real location is read from
/// `/proc/self/maps`; `resources.pak`, `icudtl.dat` and `locales/` sit there.
#[cfg(target_os = "linux")]
fn apply_resource_dirs(settings: &mut Settings) {
    let maps = fs::read_to_string("/proc/self/maps").unwrap_or_default();
    if let Some(dir) = hermit_engine::paths::libcef_dir_from_maps(&maps) {
        settings.resources_dir_path = CefString::from(dir.to_string_lossy().as_ref());
        settings.locales_dir_path = CefString::from(dir.join("locales").to_string_lossy().as_ref());
    }
}

/// Points CEF at the app bundle layout on macOS: the main bundle, the
/// framework in its `Contents/Frameworks` and the `hermit Helper.app`
/// subprocess executable next to it. Without these CEF starts its
/// subprocesses from the main executable, which Chromium does not allow.
#[cfg(target_os = "macos")]
fn apply_resource_dirs(settings: &mut Settings) {
    if let Some(layout) = std::env::current_exe()
        .ok()
        .as_deref()
        .and_then(mac::BundleLayout::of)
    {
        let text = |value: &Path| CefString::from(value.to_string_lossy().as_ref());
        settings.main_bundle_path = text(&layout.bundle);
        settings.framework_dir_path = text(&layout.framework);
        settings.browser_subprocess_path = text(&layout.subprocess);
    }
}

/// Leaves the resource directories to CEF, which finds them next to
/// `libcef.dll` on Windows.
#[cfg(windows)]
fn apply_resource_dirs(_settings: &mut Settings) {}

/// Sends `ready` once CDP answers and the browser exists.
fn announce_ready(port: u16) {
    let shared = state::shared();
    let started = std::time::Instant::now();
    let ws_url = cdp::wait_for_ws_url(port, CDP_TIMEOUT);
    while !shared.created.load(Ordering::SeqCst) && started.elapsed() < CDP_TIMEOUT {
        thread::sleep(Duration::from_millis(20));
    }
    let ws_url = match ws_url {
        Ok(url) if shared.created.load(Ordering::SeqCst) => url,
        Ok(_) | Err(_) => {
            eprintln!("hermit: the browser did not come up in time");
            state::request_shutdown("error");
            return;
        }
    };
    if let Some(blocker) = adblock::get() {
        let _ = blocker.wait_loaded(adblock::LOAD_WAIT);
    }
    let size = shared.view.lock().map(|view| *view);
    let (width, height) = size.map_or((0, 0), |view| (view.width, view.height));
    shared.output.send(HelperMessage::Ready(Ready {
        protocol: PROTOCOL_VERSION,
        mode: shared.options.mode,
        pid: std::process::id(),
        cdp_port: port,
        cdp_endpoint: format!("http://127.0.0.1:{port}"),
        ws_url,
        width,
        height,
    }));
}

/// Reads host messages from stdin until it ends, then asks for shutdown.
fn read_commands(mut input: fs::File) {
    loop {
        match protocol::read_host(&mut input) {
            Ok(Some(HostMessage::AdblockAllowlist(list))) => {
                if let Some(blocker) = adblock::get() {
                    blocker.set_allowlist(&list.sites);
                }
            }
            Ok(Some(message)) => ui::post(move || input::apply(message)),
            Ok(None) => break,
            Err(error) => {
                eprintln!("hermit: bad message from host: {error}");
                break;
            }
        }
    }
    state::request_shutdown("stdin-eof");
}

/// Sets the privacy environment variables before CEF or any thread starts.
///
/// Changing the environment is only sound while the process is single
/// threaded, which is the case at the top of [`run_browser`]; the browser's
/// child processes inherit the values.
fn apply_environment(options: &CliOptions) {
    for (name, value) in privacy::environment(options) {
        unsafe { std::env::set_var(name, value) };
    }
}

/// Runs the browser process to completion.
fn run_browser(args: &Args, options: CliOptions) -> ExitCode {
    apply_environment(&options);
    let stdio = match process::take_stdio() {
        Ok(stdio) => stdio,
        Err(error) => {
            eprintln!("hermit: cannot take over stdio: {error}");
            return ExitCode::from(EXIT_FAILURE);
        }
    };
    let profile = match prepare_profile(&options) {
        Ok(profile) => profile,
        Err(error) => {
            eprintln!("hermit: cannot prepare the profile directory: {error}");
            return ExitCode::from(EXIT_FAILURE);
        }
    };
    let port = match options.cdp_port {
        0 => cdp::pick_free_port().unwrap_or(0),
        port => port,
    };
    if port == 0 {
        eprintln!("hermit: no free local port for CDP");
        return ExitCode::from(EXIT_FAILURE);
    }
    let output = Output::start(stdio.output);
    state::init(Shared {
        view: Mutex::new(ViewSize {
            width: options.width,
            height: options.height,
            scale: 1.0,
        }),
        options: options.clone(),
        output: output.handle(),
        stopping: AtomicBool::new(false),
        created: AtomicBool::new(false),
    });
    adblock::install(&options);
    let mut cef_app = app::new_app();
    execute_process(
        Some(args.as_main_args()),
        Some(&mut cef_app),
        std::ptr::null_mut(),
    );
    let settings = build_settings(&options, &profile, port);
    #[cfg(target_os = "macos")]
    mac::init_application();
    if initialize(
        Some(args.as_main_args()),
        Some(&settings),
        Some(&mut cef_app),
        std::ptr::null_mut(),
    ) != 1
    {
        eprintln!(
            "hermit: CEF failed to initialise (is another hermit using the profile {}?)",
            profile.display()
        );
        output.finish();
        return ExitCode::from(EXIT_FAILURE);
    }
    if let Err(error) = process::install_signal_shutdown() {
        eprintln!("hermit: cannot install signal handlers: {error}");
    }
    thread::spawn(move || read_commands(stdio.input));
    thread::spawn(move || announce_ready(port));
    run_message_loop();
    shutdown();
    adblock::print_statistics();
    output.finish();
    ExitCode::SUCCESS
}
