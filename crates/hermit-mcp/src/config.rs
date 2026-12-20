//! Command line parsing for `hermit-mcp`.

use std::fmt;
use std::path::PathBuf;

use hermit_agent::Profile;
use hermit_engine::launcher::Mode;

/// Port used by `--http` when no port is given.
pub const DEFAULT_HTTP_PORT: u16 = 8808;

/// Usage text printed by `--help`.
pub const USAGE: &str = "\
hermit-mcp: serve the hermit browser tools over the Model Context Protocol

USAGE:
    hermit-mcp [OPTIONS]

TRANSPORT:
    (default)            newline-delimited JSON-RPC on stdin/stdout, logs on stderr
    --http [PORT]        Streamable HTTP on 127.0.0.1:PORT/mcp (default port 8808, 0 picks a free one)

BROWSER:
    --cdp ENDPOINT       attach to a running browser (http://127.0.0.1:PORT or ws://...), start nothing
    --mode MODE          headless (default) or window; ignored with --cdp
    --profile DIR        profile directory of the helper; ignored with --cdp
    --helper PATH        path of the hermit helper binary; ignored with --cdp
    --allow-vendor-services
                         keep Chromium's vendor background services (default: off); ignored with --cdp
    --net-log FILE       write Chromium's network log to FILE; ignored with --cdp
    --no-adblock         turn the helper's built-in ad and tracker blocker off (default: on); ignored with --cdp
    --adblock-list FILE  use this filter list instead of the downloaded EasyList and uBlock lists
                         (repeatable, no downloads); ignored with --cdp

TOOLS:
    --tools PROFILE      full (default): every tool listed; run: only `run` and `read_output` listed
    --download-dir DIR   where downloads and PDFs are saved (default ~/.cache/hermit/downloads)
    --record DIR         record every session into DIR/<session-id>/ (steps.jsonl and screenshots, default: off)

REPLAY:
    hermit-mcp replay DIR/<session-id>
                         write DIR/<session-id>/index.html, a self-contained viewer of the recording, and print its path

    -h, --help           print this text
    -V, --version        print the version
";

/// How the MCP client talks to the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    /// Newline-delimited JSON-RPC on stdin and stdout.
    Stdio,
    /// HTTP POST endpoint on the loopback interface, on this port.
    Http(u16),
}

/// Where the browser comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrowserSource {
    /// Attach to an existing CDP endpoint and start nothing.
    Attach(String),
    /// Start the hermit helper.
    Launch(LaunchOptions),
}

/// Options for starting the hermit helper.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchOptions {
    /// Presentation mode of the browser.
    pub mode: Mode,
    /// Profile directory; the helper's default when `None`.
    pub profile: Option<PathBuf>,
    /// Helper binary; searched for when `None`.
    pub helper: Option<PathBuf>,
    /// Keep the helper's vendor background services enabled.
    pub allow_vendor_services: bool,
    /// File receiving the helper's network log.
    pub net_log: Option<PathBuf>,
    /// False to turn the helper's ad and tracker blocker off.
    pub adblock: bool,
    /// Filter list files that replace the default downloaded lists.
    pub adblock_lists: Vec<PathBuf>,
}

/// A fully parsed command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// The chosen transport.
    pub transport: Transport,
    /// The chosen browser source.
    pub source: BrowserSource,
    /// The tool profile `tools/list` answers with.
    pub tools: Profile,
    /// Download directory; the agent's default when `None`.
    pub download_dir: Option<PathBuf>,
    /// Directory receiving one recording folder per session; nothing is
    /// recorded when `None`.
    pub record_dir: Option<PathBuf>,
}

/// What the command line asks the program to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Serve with this configuration.
    Serve(Config),
    /// Print the usage text and exit.
    Help,
    /// Print the version and exit.
    Version,
    /// Write `index.html` into this recorded session directory and print its path.
    Replay(PathBuf),
}

/// A command line error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    /// A flag that is not known.
    UnknownFlag(String),
    /// A flag that needs a value was last on the line.
    MissingValue(String),
    /// A flag value that could not be understood.
    BadValue {
        /// The flag.
        flag: String,
        /// The offending value.
        value: String,
    },
}

impl fmt::Display for ConfigError {
    /// Writes a one-line description of the error.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownFlag(flag) => write!(f, "unknown option {flag}"),
            Self::MissingValue(flag) => write!(f, "option {flag} needs a value"),
            Self::BadValue { flag, value } => write!(f, "bad value {value:?} for {flag}"),
        }
    }
}

impl std::error::Error for ConfigError {}

/// Parses a mode name, accepting only `headless` and `window`.
fn parse_mode(value: &str) -> Result<Mode, ConfigError> {
    match value {
        "headless" => Ok(Mode::Headless),
        "window" => Ok(Mode::Window),
        other => Err(ConfigError::BadValue {
            flag: "--mode".into(),
            value: other.into(),
        }),
    }
}

/// Parses a tool profile name, accepting only `full` and `run`.
fn parse_profile(value: &str) -> Result<Profile, ConfigError> {
    match value {
        "full" => Ok(Profile::Full),
        "run" => Ok(Profile::Run),
        other => Err(ConfigError::BadValue {
            flag: "--tools".into(),
            value: other.into(),
        }),
    }
}

/// Returns the value following a flag, consuming it.
fn value_of<I: Iterator<Item = String>>(flag: &str, args: &mut I) -> Result<String, ConfigError> {
    args.next()
        .ok_or_else(|| ConfigError::MissingValue(flag.into()))
}

/// Parses the program arguments (without the program name).
///
/// `--http` takes an optional port: the next argument is used as the port
/// when it is a number, and left alone otherwise.
///
/// # Errors
///
/// Returns a [`ConfigError`] for unknown flags, missing values and values
/// that do not parse.
pub fn parse<I: IntoIterator<Item = String>>(args: I) -> Result<Command, ConfigError> {
    let mut args = args.into_iter().peekable();
    let mut transport = Transport::Stdio;
    let mut mode = Mode::Headless;
    let mut profile = None;
    let mut helper = None;
    let mut cdp = None;
    let mut tools = Profile::Full;
    let mut download_dir = None;
    let mut record_dir = None;
    let mut allow_vendor_services = false;
    let mut net_log = None;
    let mut adblock = true;
    let mut adblock_lists = Vec::new();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(Command::Help),
            "-V" | "--version" => return Ok(Command::Version),
            "--http" => {
                let port = match args.peek().map(|next| next.parse::<u16>()) {
                    Some(Ok(port)) => {
                        args.next();
                        port
                    }
                    _ => DEFAULT_HTTP_PORT,
                };
                transport = Transport::Http(port);
            }
            "--mode" => mode = parse_mode(&value_of(&arg, &mut args)?)?,
            "--profile" => profile = Some(PathBuf::from(value_of(&arg, &mut args)?)),
            "--helper" => helper = Some(PathBuf::from(value_of(&arg, &mut args)?)),
            "--cdp" => cdp = Some(value_of(&arg, &mut args)?),
            "--tools" => tools = parse_profile(&value_of(&arg, &mut args)?)?,
            "--download-dir" => download_dir = Some(PathBuf::from(value_of(&arg, &mut args)?)),
            "--record" => record_dir = Some(PathBuf::from(value_of(&arg, &mut args)?)),
            "replay" => return Ok(Command::Replay(PathBuf::from(value_of(&arg, &mut args)?))),
            "--allow-vendor-services" => allow_vendor_services = true,
            "--net-log" => net_log = Some(PathBuf::from(value_of(&arg, &mut args)?)),
            "--no-adblock" => adblock = false,
            "--adblock-list" => adblock_lists.push(PathBuf::from(value_of(&arg, &mut args)?)),
            _ => {
                if let Some(port) = arg.strip_prefix("--http=") {
                    let port = port.parse::<u16>().map_err(|_| ConfigError::BadValue {
                        flag: "--http".into(),
                        value: port.into(),
                    })?;
                    transport = Transport::Http(port);
                } else if let Some(value) = arg.strip_prefix("--tools=") {
                    tools = parse_profile(value)?;
                } else {
                    return Err(ConfigError::UnknownFlag(arg));
                }
            }
        }
    }
    let source = match cdp {
        Some(endpoint) => BrowserSource::Attach(endpoint),
        None => BrowserSource::Launch(LaunchOptions {
            mode,
            profile,
            helper,
            allow_vendor_services,
            net_log,
            adblock,
            adblock_lists,
        }),
    };
    Ok(Command::Serve(Config {
        transport,
        source,
        tools,
        download_dir,
        record_dir,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Splits a command line into owned arguments.
    fn args(line: &str) -> Vec<String> {
        line.split_whitespace().map(String::from).collect()
    }

    /// No arguments mean stdio, a headless helper and default options.
    #[test]
    fn defaults() {
        let Command::Serve(config) = parse(args("")).unwrap() else {
            panic!("expected serve");
        };
        assert_eq!(config.transport, Transport::Stdio);
        assert_eq!(
            config.source,
            BrowserSource::Launch(LaunchOptions {
                mode: Mode::Headless,
                profile: None,
                helper: None,
                allow_vendor_services: false,
                net_log: None,
                adblock: true,
                adblock_lists: Vec::new(),
            })
        );
        assert_eq!(config.tools, Profile::Full);
        assert_eq!(config.download_dir, None);
    }

    /// `--http` with and without a port.
    #[test]
    fn http_port_is_optional() {
        let port = |line: &str| match parse(args(line)).unwrap() {
            Command::Serve(config) => config.transport,
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!(port("--http"), Transport::Http(DEFAULT_HTTP_PORT));
        assert_eq!(port("--http 9000"), Transport::Http(9000));
        assert_eq!(port("--http=0"), Transport::Http(0));
        assert_eq!(
            port("--http --mode window"),
            Transport::Http(DEFAULT_HTTP_PORT)
        );
    }

    /// `--cdp` wins over the launch options.
    #[test]
    fn cdp_attaches() {
        let Command::Serve(config) =
            parse(args("--cdp http://127.0.0.1:9222 --mode window")).unwrap()
        else {
            panic!("expected serve");
        };
        assert_eq!(
            config.source,
            BrowserSource::Attach("http://127.0.0.1:9222".into())
        );
    }

    /// Launch options are collected.
    #[test]
    fn launch_options() {
        let Command::Serve(config) =
            parse(args("--mode window --profile /p --helper /bin/hermit")).unwrap()
        else {
            panic!("expected serve");
        };
        assert_eq!(
            config.source,
            BrowserSource::Launch(LaunchOptions {
                mode: Mode::Window,
                profile: Some("/p".into()),
                helper: Some("/bin/hermit".into()),
                allow_vendor_services: false,
                net_log: None,
                adblock: true,
                adblock_lists: Vec::new(),
            })
        );
    }

    /// The tool profile, download directory and helper passthrough options are collected.
    #[test]
    fn tools_and_passthrough_options() {
        let Command::Serve(config) = parse(args(
            "--tools run --download-dir /d --allow-vendor-services --net-log /n.json",
        ))
        .unwrap() else {
            panic!("expected serve");
        };
        assert_eq!(config.tools, Profile::Run);
        assert_eq!(config.download_dir, Some("/d".into()));
        let BrowserSource::Launch(launch) = config.source else {
            panic!("expected launch");
        };
        assert!(launch.allow_vendor_services);
        assert_eq!(launch.net_log, Some("/n.json".into()));
        let Command::Serve(config) = parse(args("--tools=full")).unwrap() else {
            panic!("expected serve");
        };
        assert_eq!(config.tools, Profile::Full);
        assert!(matches!(
            parse(args("--tools nope")),
            Err(ConfigError::BadValue { .. })
        ));
    }

    /// The blocker is on by default; `--no-adblock` and `--adblock-list` change it.
    #[test]
    fn adblock_options() {
        let launch = |line: &str| match parse(args(line)).unwrap() {
            Command::Serve(Config {
                source: BrowserSource::Launch(launch),
                ..
            }) => launch,
            other => panic!("unexpected {other:?}"),
        };
        assert!(launch("").adblock);
        let off = launch("--no-adblock --adblock-list /a.txt --adblock-list /b.txt");
        assert!(!off.adblock);
        assert_eq!(
            off.adblock_lists,
            vec![PathBuf::from("/a.txt"), PathBuf::from("/b.txt")]
        );
        assert_eq!(
            parse(args("--adblock-list")),
            Err(ConfigError::MissingValue("--adblock-list".into()))
        );
    }

    /// Bad input is reported precisely.
    #[test]
    fn errors() {
        assert_eq!(
            parse(args("--nope")),
            Err(ConfigError::UnknownFlag("--nope".into()))
        );
        assert_eq!(
            parse(args("--cdp")),
            Err(ConfigError::MissingValue("--cdp".into()))
        );
        assert!(matches!(
            parse(args("--mode offscreen")),
            Err(ConfigError::BadValue { .. })
        ));
        assert!(matches!(
            parse(args("--http=99999")),
            Err(ConfigError::BadValue { .. })
        ));
    }

    /// Recording is off by default, `--record` turns it on and `replay` takes a directory.
    #[test]
    fn record_and_replay() {
        let record = |line: &str| match parse(args(line)).unwrap() {
            Command::Serve(config) => config.record_dir,
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!(record(""), None);
        assert_eq!(record("--record /r"), Some("/r".into()));
        assert_eq!(
            parse(args("replay /r/abc")),
            Ok(Command::Replay("/r/abc".into()))
        );
        assert_eq!(
            parse(args("replay")),
            Err(ConfigError::MissingValue("replay".into()))
        );
    }

    /// Help and version short-circuit.
    #[test]
    fn help_and_version() {
        assert_eq!(parse(args("-h")), Ok(Command::Help));
        assert_eq!(parse(args("--version")), Ok(Command::Version));
    }
}
