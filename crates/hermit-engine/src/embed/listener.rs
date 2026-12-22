//! The callbacks through which a browser reports to the embedder.

use super::downloads::{DownloadDecision, DownloadStart, DownloadStatus};
use super::prompts::{FileDialog, JsDialog, PermissionRequest};
use super::windows::{CertificateProblem, ContextMenuInfo, Navigation, NewWindow, NewWindowChoice};

/// The embedder's number for a browser.
pub type PageId = u64;

/// A rectangle of a paint that changed, in device pixels from the top left.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirtyRect {
    /// Pixels from the left.
    pub x: u32,
    /// Pixels from the top.
    pub y: u32,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

/// Whether a browser is loading and what its history allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LoadingState {
    /// A load is under way.
    pub loading: bool,
    /// There is a page to go back to.
    pub can_go_back: bool,
    /// There is a page to go forward to.
    pub can_go_forward: bool,
}

/// What a search of the page found so far.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FindResult {
    /// The number of the match that is marked, from 1; 0 when there is none.
    pub active: u32,
    /// How many matches the page has.
    pub total: u32,
    /// The count is final: no more updates follow for this search step.
    pub last: bool,
}

/// How a renderer process ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminationKind {
    /// It exited with a non-zero code.
    Abnormal,
    /// It was killed by a signal.
    Killed,
    /// It crashed.
    Crashed,
    /// It ran out of memory.
    OutOfMemory,
    /// It could not be started.
    LaunchFailed,
    /// It failed an integrity check.
    IntegrityFailure,
}

impl TerminationKind {
    /// A short stable name of the kind: `abnormal-exit`, `killed`, `crashed`, `oom`, `launch-failed` or `integrity-failure`.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Abnormal => "abnormal-exit",
            Self::Killed => "killed",
            Self::Crashed => "crashed",
            Self::OutOfMemory => "oom",
            Self::LaunchFailed => "launch-failed",
            Self::IntegrityFailure => "integrity-failure",
        }
    }
}

/// The end of a renderer process that a page lived in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Termination {
    /// How it ended.
    pub kind: TerminationKind,
    /// The process' own error code.
    pub code: i32,
    /// CEF's description of the error, possibly empty.
    pub text: String,
}

/// A rectangle in device-independent pixels from the top left of the view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ViewRect {
    /// Pixels from the left.
    pub x: i32,
    /// Pixels from the top.
    pub y: i32,
    /// Width in pixels.
    pub width: i32,
    /// Height in pixels.
    pub height: i32,
}

/// The frame a script runs in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScriptFrame {
    /// The top frame of the page.
    Main,
    /// The frame that holds the keyboard, or the top frame when none does.
    Focused,
}

/// A load of the main frame that failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadError {
    /// The address that did not load.
    pub url: String,
    /// CEF's number for the error, such as -105.
    pub code: i32,
    /// CEF's name for the error, such as `ERR_NAME_NOT_RESOLVED`.
    pub text: String,
}

/// Receives everything one browser reports. Every method runs on the CEF UI thread.
///
/// All methods but [`PageListener::on_paint`] do nothing unless implemented.
pub trait PageListener {
    /// A frame was painted.
    ///
    /// `bgra` holds `width * height * 4` bytes, row after row without padding,
    /// and is only valid during the call. `dirty` lists the parts that changed
    /// since the previous paint, in device pixels; it is empty when the whole
    /// picture may have changed.
    fn on_paint(&self, page: PageId, bgra: &[u8], width: u32, height: u32, dirty: &[DirtyRect]);

    /// The browser object exists; commands that arrived earlier were kept or dropped as documented.
    fn on_created(&self, _page: PageId) {}

    /// The title of the page changed.
    fn on_title(&self, _page: PageId, _title: &str) {}

    /// The address of the main frame changed.
    fn on_address(&self, _page: PageId, _url: &str) {}

    /// The pointer should look different, named as the CSS `cursor` property names it.
    fn on_cursor(&self, _page: PageId, _css_cursor: &str) {}

    /// Loading started or ended, or the history changed.
    fn on_loading_state(&self, _page: PageId, _state: LoadingState) {}

    /// The main frame started loading `url`.
    fn on_load_start(&self, _page: PageId, _url: &str) {}

    /// The main frame finished loading with the HTTP status `http_status`.
    fn on_load_end(&self, _page: PageId, _http_status: i32) {}

    /// The main frame could not load an address.
    fn on_load_error(&self, _page: PageId, _error: &LoadError) {}

    /// A message of the DevTools protocol arrived: a method result or an event, as JSON.
    fn on_devtools_message(&self, _page: PageId, _message: &[u8]) {}

    /// The browser is gone; `requested` tells whether the embedder closed it, rather than the page itself.
    fn on_closed(&self, _page: PageId, _requested: bool) {}

    /// A search of the page has a new count or marked match.
    fn on_find_result(&self, _page: PageId, _result: &FindResult) {}

    /// The page asks for a tooltip with `text`; empty text hides it. `x` and `y` are where the pointer last was, in device-independent pixels. The embedder draws it.
    fn on_tooltip(&self, _page: PageId, _text: &str, _x: i32, _y: i32) {}

    /// The address the pointer rests on, or an empty text when it rests on none.
    fn on_hovered_link(&self, _page: PageId, _url: &str) {}

    /// An element of the page entered or left fullscreen.
    fn on_fullscreen(&self, _page: PageId, _on: bool) {}

    /// The page started or stopped making sound. Reported only for browsers opened with [`super::BrowserOptions::audio_events`].
    fn on_audio(&self, _page: PageId, _audible: bool) {}

    /// The renderer process of the page ended without the page asking for it.
    fn on_terminated(&self, _page: PageId, _termination: &Termination) {}

    /// The renderer process stopped answering (`false`) or answers again (`true`).
    fn on_responsive(&self, _page: PageId, _responsive: bool) {}

    /// A frame wrote `message` to its console. Return `true` to keep it out of the engine's own log.
    fn on_console(&self, _page: PageId, _message: &str, _source: &str, _line: i32) -> bool {
        false
    }

    /// The boxes of the characters under composition changed; empty when no composition is under way.
    fn on_composition_bounds(&self, _page: PageId, _bounds: &[ViewRect]) {}

    /// A page opened a JavaScript dialog and stops until `dialog.reply` answers. Return `true` when the embedder will answer, now or later; when `false` the engine dismisses the dialog.
    fn on_dialog(&self, _page: PageId, _dialog: JsDialog) -> bool {
        false
    }

    /// A page asks to stay with a `beforeunload` prompt while it is left. Return `true` to let it go, `false` to keep it.
    fn on_leave_prompt(&self, _page: PageId, _reload: bool) -> bool {
        true
    }

    /// The open dialog of the page ended without an answer, as when the page went to another address.
    fn on_dialog_reset(&self, _page: PageId) {}

    /// A page opened a file chooser. Return `true` when the embedder will answer through `dialog.reply`; when `false` the chooser is cancelled.
    fn on_file_dialog(&self, _page: PageId, _dialog: FileDialog) -> bool {
        false
    }

    /// A page asks to use something of the reader's machine. Return `true` when the embedder will answer through `request.reply`; when `false` the page is refused.
    fn on_permission_request(&self, _page: PageId, _request: PermissionRequest) -> bool {
        false
    }

    /// The permission question `id` is no longer open: the page went away or the engine gave up on it.
    fn on_permission_dismissed(&self, _page: PageId, _id: u64) {}

    /// A download starts; the answer says whether and where to save it. By default it is refused.
    fn on_download_start(&self, _page: PageId, _download: &DownloadStart) -> DownloadDecision {
        DownloadDecision::Cancel
    }

    /// A download moved on or ended.
    fn on_download_status(&self, _page: PageId, _status: &DownloadStatus) {}

    /// The page asks for a new window. By default none opens.
    fn on_new_window(&self, _page: PageId, _window: &NewWindow) -> NewWindowChoice {
        NewWindowChoice::Block
    }

    /// A navigation is about to start. Return `false` to stop it; by default every navigation goes ahead.
    fn on_navigation(&self, _page: PageId, _navigation: &Navigation) -> bool {
        true
    }

    /// The reader pressed the secondary button on the page; the engine shows no menu of its own.
    fn on_context_menu(&self, _page: PageId, _menu: &ContextMenuInfo) {}

    /// The site of `problem.url` has a certificate the engine does not trust. Return `true` when the embedder will answer through `problem.reply`, now or later; when `false` the site is refused.
    fn on_certificate_error(&self, _page: PageId, _problem: CertificateProblem) -> bool {
        false
    }
}
