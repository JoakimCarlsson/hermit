//! Settings of the embedded CEF runtime and of each browser, and the errors of the embedding API.

use std::fmt;
use std::path::PathBuf;

/// A Chromium command line switch: its name and, when it takes one, its value.
pub type Switch = (String, Option<String>);

/// Frame rate of a windowless browser unless the embedder asks for another.
pub const DEFAULT_FRAME_RATE: i32 = 60;

/// How the embedded CEF runtime starts.
#[derive(Debug, Clone)]
pub struct Config {
    /// Directory holding the profile: cookies, storage, cache and the CEF log.
    pub cache_dir: PathBuf,
    /// Switches appended to the browser process command line.
    pub switches: Vec<Switch>,
    /// Port of the CDP remote debugging server, or 0 for none.
    pub remote_debugging_port: u16,
}

impl Config {
    /// A configuration that keeps its profile in `cache_dir` and adds no switches.
    #[must_use]
    pub fn new(cache_dir: impl Into<PathBuf>) -> Self {
        Self {
            cache_dir: cache_dir.into(),
            switches: Vec::new(),
            remote_debugging_port: 0,
        }
    }

    /// A configuration for windowless browsers with hermit's defaults: the privacy and
    /// background-service switches, muted audio, and the X11 or headless Ozone platform
    /// depending on whether `DISPLAY` is set. X11 shares the clipboard with the desktop;
    /// the helper's windowless modes never use it, because browser contexts made over CDP
    /// crash on it while no monitor is on, and embedded pages use profiles instead.
    #[must_use]
    pub fn windowless(cache_dir: impl Into<PathBuf>) -> Self {
        let options = crate::cli::CliOptions {
            mode: crate::cli::Mode::Offscreen,
            ..Default::default()
        };
        let has_display = std::env::var_os("DISPLAY").is_some();
        let switches = crate::privacy::browser_switches(&options, has_display)
            .into_iter()
            .map(|(name, value)| match name {
                "ozone-platform" if has_display => (name.to_string(), Some("x11".to_string())),
                _ => (name.to_string(), value),
            })
            .collect();
        Self {
            cache_dir: cache_dir.into(),
            switches,
            remote_debugging_port: 0,
        }
    }

    /// Adds a switch without a value, such as `mute-audio`.
    #[must_use]
    pub fn switch(mut self, name: &str) -> Self {
        self.switches.push((name.to_string(), None));
        self
    }

    /// Adds a switch with a value, such as `ozone-platform` and `headless`.
    #[must_use]
    pub fn switch_value(mut self, name: &str, value: &str) -> Self {
        self.switches
            .push((name.to_string(), Some(value.to_string())));
        self
    }
}

/// A profile a browser can live in: its own request context, so its cookies, storage and cache are apart from every other profile's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    /// The name browsers share the profile by.
    pub key: String,
    /// The folder it is kept in, inside the configuration's `cache_dir`; `None` keeps it in memory only, emptied when its last browser closes.
    pub path: Option<PathBuf>,
}

/// What a new windowless browser looks like.
#[derive(Debug, Clone)]
pub struct BrowserOptions {
    /// The address it opens.
    pub url: String,
    /// Width in device-independent pixels.
    pub width: u32,
    /// Height in device-independent pixels.
    pub height: u32,
    /// Device scale factor; paints are `width * scale` by `height * scale` pixels.
    pub scale: f32,
    /// Frames per second it paints at most.
    pub frame_rate: i32,
    /// Report [`PageListener::on_audio`](super::PageListener::on_audio). CEF then captures the page's sound instead of playing it, so the page is silent unless the embedder plays the packets itself, which this API does not offer yet.
    pub audio_events: bool,
    /// The profile the browser keeps its cookies, storage and cache in; `None` is the profile every such browser shares, kept in the configuration's `cache_dir`.
    pub profile: Option<Profile>,
    /// The browser shows a document that may not reach the network or leave itself: only `data:`, `blob:` and `about:` requests go ahead, it lives in a request context of its own kept in memory with a proxy that goes nowhere and no WebRTC route, and the ad blocker leaves it alone. `profile` is ignored.
    pub sealed: bool,
}

impl BrowserOptions {
    /// Options for a browser opening `url` at the given size and scale, painting at the default frame rate.
    #[must_use]
    pub fn new(url: &str, width: u32, height: u32, scale: f32) -> Self {
        Self {
            url: url.to_string(),
            width,
            height,
            scale,
            frame_rate: DEFAULT_FRAME_RATE,
            audio_events: false,
            profile: None,
            sealed: false,
        }
    }
}

/// Why the embedding API could not do what was asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EmbedError {
    /// CEF refused to initialise; the text says why, such as a profile already in use.
    Initialize(String),
    /// CEF refused to create the browser.
    CreateBrowser,
    /// A browser with this page id exists already.
    DuplicatePage(u64),
    /// [`run`](super::run) was called again in a process that ran CEF already.
    AlreadyRunning,
}

impl fmt::Display for EmbedError {
    /// Writes a one-line description of the error.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Initialize(reason) => write!(formatter, "CEF failed to initialise: {reason}"),
            Self::CreateBrowser => write!(formatter, "CEF could not create the browser"),
            Self::DuplicatePage(page) => write!(formatter, "page {page} exists already"),
            Self::AlreadyRunning => write!(formatter, "CEF ran in this process already"),
        }
    }
}

impl std::error::Error for EmbedError {}
