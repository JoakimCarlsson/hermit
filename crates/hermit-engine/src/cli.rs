//! Command line of the `hermit` helper, parsed by hand with `std` only.

use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::paths;

/// Default width of the page view in pixels.
pub const DEFAULT_WIDTH: u32 = 1280;

/// Default height of the page view in pixels.
pub const DEFAULT_HEIGHT: u32 = 800;

/// Default initial page.
pub const DEFAULT_URL: &str = "about:blank";

/// How the helper presents the browser.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// No visible window; frames are rendered and discarded.
    #[default]
    Headless,
    /// A plain native top-level window.
    Window,
    /// Windowless rendering with frames and input over the wire protocol.
    Offscreen,
}

impl Mode {
    /// Returns the name used on the command line and in the protocol.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Headless => "headless",
            Self::Window => "window",
            Self::Offscreen => "offscreen",
        }
    }
}

impl fmt::Display for Mode {
    /// Writes the mode name.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Mode {
    type Err = CliError;

    /// Parses `headless`, `window` or `offscreen`.
    ///
    /// # Errors
    ///
    /// Returns [`CliError::BadValue`] for any other text.
    fn from_str(text: &str) -> Result<Self, CliError> {
        match text {
            "headless" => Ok(Self::Headless),
            "window" => Ok(Self::Window),
            "offscreen" => Ok(Self::Offscreen),
            other => Err(CliError::BadValue {
                flag: "--mode".into(),
                value: other.into(),
            }),
        }
    }
}

/// A command line problem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliError {
    /// A flag the helper does not know.
    UnknownFlag(String),
    /// A flag that needs a value was the last argument.
    MissingValue(String),
    /// A flag value that does not parse.
    BadValue {
        /// The flag the value belongs to.
        flag: String,
        /// The offending text.
        value: String,
    },
}

impl fmt::Display for CliError {
    /// Writes a one-line description of the problem.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownFlag(flag) => write!(f, "unknown argument {flag}"),
            Self::MissingValue(flag) => write!(f, "{flag} needs a value"),
            Self::BadValue { flag, value } => write!(f, "invalid value {value:?} for {flag}"),
        }
    }
}

impl std::error::Error for CliError {}

/// What the command line asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Parsed {
    /// Run the browser with these options.
    Run(CliOptions),
    /// Print the usage text and exit.
    Help,
}

/// The settings of one helper run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliOptions {
    /// Presentation mode.
    pub mode: Mode,
    /// CDP port on 127.0.0.1, 0 to pick a free one.
    pub cdp_port: u16,
    /// Profile directory, `None` for the default under the hermit cache.
    pub profile: Option<PathBuf>,
    /// Initial page.
    pub url: String,
    /// View width in pixels.
    pub width: u32,
    /// View height in pixels.
    pub height: u32,
    /// File that receives Chromium's network log (`--net-log`), `None` for no log.
    pub net_log: Option<PathBuf>,
    /// True to leave Chromium's vendor background services enabled.
    pub allow_vendor_services: bool,
    /// False to turn the ad and tracker blocker off (`--no-adblock`); on by default.
    pub adblock: bool,
    /// Filter list files (`--adblock-list FILE`, repeatable). When not empty they
    /// replace the default downloaded lists and nothing is downloaded.
    pub adblock_lists: Vec<PathBuf>,
}

impl Default for CliOptions {
    /// Returns the documented defaults: headless, port 0, default profile, blank page.
    fn default() -> Self {
        Self {
            mode: Mode::Headless,
            cdp_port: 0,
            profile: None,
            url: DEFAULT_URL.into(),
            width: DEFAULT_WIDTH,
            height: DEFAULT_HEIGHT,
            net_log: None,
            allow_vendor_services: false,
            adblock: true,
            adblock_lists: Vec::new(),
        }
    }
}

/// Usage text printed for `--help`.
pub const USAGE: &str = "hermit: Chromium helper speaking the hermit wire protocol on stdio

USAGE: hermit [OPTIONS]

OPTIONS:
  --mode headless|window|offscreen  presentation mode (default headless)
  --cdp-port N                      CDP port on 127.0.0.1, 0 picks a free one (default 0)
  --profile DIR                     profile directory (default ~/.cache/hermit/profiles/default)
  --url URL                         initial page (default about:blank)
  --width N                         view width in pixels (default 1280)
  --height N                        view height in pixels (default 800)
  --net-log FILE                    write Chromium's network log (JSON) to FILE
  --allow-vendor-services           keep Chromium's vendor background services (default: off)
  --no-adblock                      turn the ad and tracker blocker off (default: on)
  --adblock-list FILE               use this filter list file instead of the downloaded
                                    EasyList and uBlock lists; repeatable, no downloads
  -h, --help                        print this text
";

/// Reads the value that follows a flag.
fn value_of<I: Iterator<Item = String>>(flag: &str, rest: &mut I) -> Result<String, CliError> {
    rest.next()
        .ok_or_else(|| CliError::MissingValue(flag.into()))
}

/// Parses a numeric flag value.
fn number<T: FromStr>(flag: &str, text: String) -> Result<T, CliError> {
    text.parse().map_err(|_| CliError::BadValue {
        flag: flag.into(),
        value: text,
    })
}

impl CliOptions {
    /// Parses the arguments that follow the program name.
    ///
    /// Both `--flag value` and `--flag=value` are accepted.
    ///
    /// # Errors
    ///
    /// Returns [`CliError`] for unknown flags, missing values and values that do
    /// not parse (including a zero width or height).
    pub fn parse<I: IntoIterator<Item = String>>(args: I) -> Result<Parsed, CliError> {
        let mut options = Self::default();
        let mut rest = args.into_iter();
        while let Some(arg) = rest.next() {
            let (flag, inline) = match arg.split_once('=') {
                Some((flag, value)) if flag.starts_with("--") => {
                    (flag.to_string(), Some(value.to_string()))
                }
                _ => (arg, None),
            };
            if flag == "-h" || flag == "--help" {
                return Ok(Parsed::Help);
            }
            let take = |rest: &mut I::IntoIter| match inline.clone() {
                Some(value) => Ok(value),
                None => value_of(&flag, rest),
            };
            match flag.as_str() {
                "--mode" => options.mode = take(&mut rest)?.parse()?,
                "--cdp-port" => options.cdp_port = number(&flag, take(&mut rest)?)?,
                "--profile" => options.profile = Some(PathBuf::from(take(&mut rest)?)),
                "--url" => options.url = take(&mut rest)?,
                "--width" => options.width = positive(&flag, take(&mut rest)?)?,
                "--height" => options.height = positive(&flag, take(&mut rest)?)?,
                "--net-log" => options.net_log = Some(PathBuf::from(take(&mut rest)?)),
                "--allow-vendor-services" => match inline {
                    None => options.allow_vendor_services = true,
                    Some(value) => return Err(CliError::BadValue { flag, value }),
                },
                "--no-adblock" => match inline {
                    None => options.adblock = false,
                    Some(value) => return Err(CliError::BadValue { flag, value }),
                },
                "--adblock-list" => options.adblock_lists.push(PathBuf::from(take(&mut rest)?)),
                _ => return Err(CliError::UnknownFlag(flag)),
            }
        }
        Ok(Parsed::Run(options))
    }

    /// Returns the profile directory to use, falling back to the default one.
    #[must_use]
    pub fn profile_dir(&self) -> PathBuf {
        self.profile.clone().unwrap_or_else(paths::default_profile)
    }

    /// Renders these options as command line arguments, the inverse of [`Self::parse`].
    #[must_use]
    pub fn to_args(&self) -> Vec<String> {
        let mut args = vec![
            "--mode".to_string(),
            self.mode.as_str().to_string(),
            "--cdp-port".to_string(),
            self.cdp_port.to_string(),
            "--url".to_string(),
            self.url.clone(),
            "--width".to_string(),
            self.width.to_string(),
            "--height".to_string(),
            self.height.to_string(),
        ];
        if let Some(profile) = &self.profile {
            args.push("--profile".into());
            args.push(profile.to_string_lossy().into_owned());
        }
        if let Some(net_log) = &self.net_log {
            args.push("--net-log".into());
            args.push(net_log.to_string_lossy().into_owned());
        }
        if self.allow_vendor_services {
            args.push("--allow-vendor-services".into());
        }
        if !self.adblock {
            args.push("--no-adblock".into());
        }
        for list in &self.adblock_lists {
            args.push("--adblock-list".into());
            args.push(list.to_string_lossy().into_owned());
        }
        args
    }
}

/// Parses a flag value that must be a positive integer.
fn positive(flag: &str, text: String) -> Result<u32, CliError> {
    let value: u32 = number(flag, text.clone())?;
    if value == 0 {
        return Err(CliError::BadValue {
            flag: flag.into(),
            value: text,
        });
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Splits a command line on spaces into owned arguments.
    fn args(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_string).collect()
    }

    /// No arguments give the documented defaults.
    #[test]
    fn defaults_apply() {
        let parsed = CliOptions::parse(args("")).unwrap();
        assert_eq!(parsed, Parsed::Run(CliOptions::default()));
    }

    /// Every flag is read, with a separate or an inline value.
    #[test]
    fn all_flags_parse() {
        let parsed = CliOptions::parse(args(
            "--mode offscreen --cdp-port=9333 --profile /p/q --url https://a.b/ --width 640 --height=480",
        ))
        .unwrap();
        assert_eq!(
            parsed,
            Parsed::Run(CliOptions {
                mode: Mode::Offscreen,
                cdp_port: 9333,
                profile: Some(PathBuf::from("/p/q")),
                url: "https://a.b/".into(),
                width: 640,
                height: 480,
                net_log: None,
                allow_vendor_services: false,
                adblock: true,
                adblock_lists: Vec::new(),
            })
        );
    }

    /// Privacy is the default; the two new flags change it and the log path.
    #[test]
    fn privacy_flags_parse() {
        let Parsed::Run(defaults) = CliOptions::parse(args("")).unwrap() else {
            panic!("expected a run");
        };
        assert!(!defaults.allow_vendor_services);
        assert_eq!(defaults.net_log, None);
        let Parsed::Run(options) =
            CliOptions::parse(args("--allow-vendor-services --net-log=/n/l.json")).unwrap()
        else {
            panic!("expected a run");
        };
        assert!(options.allow_vendor_services);
        assert_eq!(options.net_log, Some(PathBuf::from("/n/l.json")));
    }

    /// `--allow-vendor-services` takes no value and `--net-log` needs one.
    #[test]
    fn privacy_flag_errors() {
        assert!(matches!(
            CliOptions::parse(args("--allow-vendor-services=yes")),
            Err(CliError::BadValue { .. })
        ));
        assert_eq!(
            CliOptions::parse(args("--net-log")),
            Err(CliError::MissingValue("--net-log".into()))
        );
    }

    /// Help short-circuits everything else.
    #[test]
    fn help_is_recognised() {
        assert_eq!(
            CliOptions::parse(args("--mode window -h")),
            Ok(Parsed::Help)
        );
        assert_eq!(CliOptions::parse(args("--help")), Ok(Parsed::Help));
    }

    /// Bad input is reported with the offending flag.
    #[test]
    fn errors_are_reported() {
        assert_eq!(
            CliOptions::parse(args("--bogus")),
            Err(CliError::UnknownFlag("--bogus".into()))
        );
        assert_eq!(
            CliOptions::parse(args("--url")),
            Err(CliError::MissingValue("--url".into()))
        );
        assert!(matches!(
            CliOptions::parse(args("--mode sideways")),
            Err(CliError::BadValue { .. })
        ));
        assert!(matches!(
            CliOptions::parse(args("--cdp-port 70000")),
            Err(CliError::BadValue { .. })
        ));
        assert!(matches!(
            CliOptions::parse(args("--width 0")),
            Err(CliError::BadValue { .. })
        ));
    }

    /// `to_args` and `parse` are inverse to each other.
    #[test]
    fn to_args_round_trips() {
        let options = CliOptions {
            mode: Mode::Window,
            cdp_port: 1234,
            profile: Some(PathBuf::from("/tmp/x y")),
            url: "https://example.com/".into(),
            width: 10,
            height: 20,
            net_log: Some(PathBuf::from("/n/log.json")),
            allow_vendor_services: true,
            adblock: false,
            adblock_lists: vec![PathBuf::from("/l/a.txt"), PathBuf::from("/l/b c.txt")],
        };
        let parsed = CliOptions::parse(options.to_args()).unwrap();
        assert_eq!(parsed, Parsed::Run(options));
    }

    /// The blocker is on by default; `--no-adblock` turns it off and
    /// `--adblock-list` collects files in order.
    #[test]
    fn adblock_flags_parse() {
        let Parsed::Run(defaults) = CliOptions::parse(args("")).unwrap() else {
            panic!("expected a run");
        };
        assert!(defaults.adblock);
        assert!(defaults.adblock_lists.is_empty());
        let Parsed::Run(options) = CliOptions::parse(args(
            "--no-adblock --adblock-list /a.txt --adblock-list=/b.txt",
        ))
        .unwrap() else {
            panic!("expected a run");
        };
        assert!(!options.adblock);
        assert_eq!(
            options.adblock_lists,
            vec![PathBuf::from("/a.txt"), PathBuf::from("/b.txt")]
        );
        assert!(matches!(
            CliOptions::parse(args("--no-adblock=1")),
            Err(CliError::BadValue { .. })
        ));
        assert_eq!(
            CliOptions::parse(args("--adblock-list")),
            Err(CliError::MissingValue("--adblock-list".into()))
        );
    }
}
