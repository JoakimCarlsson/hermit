//! What a page asks of the embedder and the handles the embedder answers with: JavaScript dialogs, file choosers and permission prompts.
//!
//! Each question carries a reply handle. The embedder keeps the handle and
//! answers once, now or later; a handle dropped without an answer refuses.

use std::path::PathBuf;

use cef::{
    CefString, CefStringList, FileDialogCallback, ImplFileDialogCallback, ImplJsdialogCallback,
    ImplMediaAccessCallback, ImplPermissionPromptCallback, JsdialogCallback, MediaAccessCallback,
    MediaAccessPermissionTypes, PermissionPromptCallback, PermissionRequestResult,
    PermissionRequestTypes,
};

/// Which JavaScript dialog a page opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsDialogKind {
    /// `alert`: a message with OK.
    Alert,
    /// `confirm`: a question with OK and Cancel.
    Confirm,
    /// `prompt`: a question with a line to type in, OK and Cancel.
    Prompt,
}

/// Answers one JavaScript dialog; the page stays stopped until it is answered.
#[derive(Clone)]
pub struct DialogReply(pub(super) JsdialogCallback);

impl DialogReply {
    /// Gives the page the answer: `accept` is OK, and `text` is what a prompt returns when accepted.
    pub fn answer(&self, accept: bool, text: &str) {
        self.0.cont(i32::from(accept), Some(&CefString::from(text)));
    }
}

/// A JavaScript dialog a page opened.
#[derive(Clone)]
pub struct JsDialog {
    /// Which dialog it is.
    pub kind: JsDialogKind,
    /// What it says.
    pub message: String,
    /// The text a prompt starts with.
    pub default_text: String,
    /// The address of the frame that opened it.
    pub origin: String,
    /// Answers it.
    pub reply: DialogReply,
}

/// What a file chooser of a page wants.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileDialogKind {
    /// One file to open.
    Open,
    /// Several files to open.
    OpenMultiple,
    /// A folder to open.
    Folder,
    /// A file name to save under.
    Save,
}

/// Answers one file chooser.
#[derive(Clone)]
pub struct FileReply(pub(super) FileDialogCallback);

impl FileReply {
    /// Gives the page the files the reader chose.
    pub fn choose(&self, paths: &[PathBuf]) {
        let mut list = CefStringList::new();
        for path in paths {
            list.append(&path.to_string_lossy());
        }
        self.0.cont(Some(&mut list));
    }

    /// Tells the page the reader chose nothing.
    pub fn cancel(&self) {
        self.0.cancel();
    }
}

/// A file chooser a page opened, such as the one of `<input type=file>`.
#[derive(Clone)]
pub struct FileDialog {
    /// What it wants.
    pub kind: FileDialogKind,
    /// Its title, possibly empty.
    pub title: String,
    /// The path it starts at, possibly empty.
    pub default_path: String,
    /// What the input accepts: MIME types such as `image/*` and extensions such as `.pdf`.
    pub accept: Vec<String>,
    /// Answers it.
    pub reply: FileReply,
}

/// What a page asks to use of the reader's machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionKind {
    /// The camera.
    Camera,
    /// The microphone.
    Microphone,
    /// Sharing the screen or a window.
    ScreenShare,
    /// The reader's location.
    Geolocation,
    /// Notifications.
    Notifications,
    /// Reading the clipboard.
    Clipboard,
    /// MIDI devices.
    Midi,
    /// Locking the mouse pointer.
    PointerLock,
    /// Idle detection.
    IdleDetection,
    /// Window management.
    WindowManagement,
    /// Anything else.
    Other,
}

impl PermissionKind {
    /// The words a question to the reader uses for it.
    #[must_use]
    pub fn words(self) -> &'static str {
        match self {
            Self::Camera => "camera",
            Self::Microphone => "microphone",
            Self::ScreenShare => "screen sharing",
            Self::Geolocation => "location",
            Self::Notifications => "notifications",
            Self::Clipboard => "clipboard",
            Self::Midi => "MIDI devices",
            Self::PointerLock => "mouse pointer lock",
            Self::IdleDetection => "idle detection",
            Self::WindowManagement => "window management",
            Self::Other => "something else",
        }
    }
}

/// Which kind each permission bit of a prompt stands for.
fn prompt_kinds() -> [(PermissionRequestTypes, PermissionKind); 9] {
    [
        (
            PermissionRequestTypes::GEOLOCATION,
            PermissionKind::Geolocation,
        ),
        (
            PermissionRequestTypes::NOTIFICATIONS,
            PermissionKind::Notifications,
        ),
        (PermissionRequestTypes::CLIPBOARD, PermissionKind::Clipboard),
        (PermissionRequestTypes::MIDI_SYSEX, PermissionKind::Midi),
        (
            PermissionRequestTypes::POINTER_LOCK,
            PermissionKind::PointerLock,
        ),
        (
            PermissionRequestTypes::IDLE_DETECTION,
            PermissionKind::IdleDetection,
        ),
        (
            PermissionRequestTypes::WINDOW_MANAGEMENT,
            PermissionKind::WindowManagement,
        ),
        (
            PermissionRequestTypes::CAMERA_STREAM,
            PermissionKind::Camera,
        ),
        (
            PermissionRequestTypes::MIC_STREAM,
            PermissionKind::Microphone,
        ),
    ]
}

/// The numeric value of a prompt permission bit.
fn prompt_bit(kind: &PermissionRequestTypes) -> u32 {
    *kind.as_ref() as u32
}

/// The numeric value of a media permission bit.
fn media_bit(kind: &MediaAccessPermissionTypes) -> u32 {
    *kind.as_ref() as u32
}

/// The kinds a prompt's permission bits ask for; [`PermissionKind::Other`] stands for any bit this list does not know.
pub(super) fn kinds_of_prompt(bits: u32) -> Vec<PermissionKind> {
    let mut kinds = Vec::new();
    let mut known = 0;
    for (bit, kind) in prompt_kinds() {
        let value = prompt_bit(&bit);
        known |= value;
        if bits & value != 0 {
            kinds.push(kind);
        }
    }
    if bits & !known != 0 {
        kinds.push(PermissionKind::Other);
    }
    kinds
}

/// The kinds a media request's permission bits ask for.
pub(super) fn kinds_of_media(bits: u32) -> Vec<PermissionKind> {
    let mut kinds = Vec::new();
    if bits & media_bit(&MediaAccessPermissionTypes::DEVICE_VIDEO_CAPTURE) != 0 {
        kinds.push(PermissionKind::Camera);
    }
    if bits & media_bit(&MediaAccessPermissionTypes::DEVICE_AUDIO_CAPTURE) != 0 {
        kinds.push(PermissionKind::Microphone);
    }
    let desktop = media_bit(&MediaAccessPermissionTypes::DESKTOP_VIDEO_CAPTURE)
        | media_bit(&MediaAccessPermissionTypes::DESKTOP_AUDIO_CAPTURE);
    if bits & desktop != 0 {
        kinds.push(PermissionKind::ScreenShare);
    }
    kinds
}

/// How a permission question is answered: the engine has two kinds of questions.
#[derive(Clone)]
enum Callback {
    /// A request for the camera, the microphone or the screen, with the bits asked for.
    Media(MediaAccessCallback, u32),
    /// Any other request.
    Prompt(PermissionPromptCallback),
}

/// Answers one permission question.
#[derive(Clone)]
pub struct PermissionReply(Callback);

impl PermissionReply {
    /// A reply to a media request for the permission `bits`.
    pub(super) fn media(callback: MediaAccessCallback, bits: u32) -> Self {
        Self(Callback::Media(callback, bits))
    }

    /// A reply to a prompt.
    pub(super) fn prompt(callback: PermissionPromptCallback) -> Self {
        Self(Callback::Prompt(callback))
    }

    /// Lets the page have what it asked for.
    pub fn allow(&self) {
        match &self.0 {
            Callback::Media(callback, bits) => callback.cont(*bits),
            Callback::Prompt(callback) => callback.cont(PermissionRequestResult::ACCEPT),
        }
    }

    /// Refuses the page.
    pub fn deny(&self) {
        match &self.0 {
            Callback::Media(callback, _) => callback.cancel(),
            Callback::Prompt(callback) => callback.cont(PermissionRequestResult::DENY),
        }
    }
}

/// A page asks to use something of the reader's machine.
#[derive(Clone)]
pub struct PermissionRequest {
    /// The engine's number for the question; [`PageListener::on_permission_dismissed`](super::PageListener::on_permission_dismissed) names it.
    pub id: u64,
    /// The origin that asks, such as `https://example.com`.
    pub origin: String,
    /// What it asks for.
    pub kinds: Vec<PermissionKind>,
    /// Answers it.
    pub reply: PermissionReply,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Words for the kinds read as a sentence the reader is asked.
    #[test]
    fn kinds_have_words() {
        assert_eq!(PermissionKind::Camera.words(), "camera");
        assert_eq!(PermissionKind::Notifications.words(), "notifications");
    }
}
