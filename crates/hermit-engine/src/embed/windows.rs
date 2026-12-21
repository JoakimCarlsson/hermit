//! What a page asks for beyond its own view: new windows, navigations, the menu of a right click and certificates it cannot trust.

use std::rc::Rc;

use cef::{Callback, ImplCallback};

use super::listener::{PageId, PageListener};

/// How a page asked for a new window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewWindowKind {
    /// `window.open` with features: a window that keeps its `window.opener`.
    Popup,
    /// A link with `target=_blank`, `window.open` without features, or a click with a modifier: a tab.
    Tab,
}

/// A page asks for a new window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewWindow {
    /// Where it goes; empty or `about:blank` for a window the page's script fills in.
    pub url: String,
    /// How it was asked for.
    pub kind: NewWindowKind,
    /// Whether a click or a key of the reader caused it.
    pub user_gesture: bool,
    /// The width the page asked for in device-independent pixels, when it named one.
    pub width: Option<u32>,
    /// The height the page asked for in device-independent pixels, when it named one.
    pub height: Option<u32>,
}

/// What the embedder makes of a request for a new window.
pub enum NewWindowChoice {
    /// Opens nothing.
    Block,
    /// Lets the engine make the window as a windowless browser named `page`, which keeps its opener and reports to `listener`.
    Open {
        /// The embedder's number for the new browser.
        page: PageId,
        /// Where it reports.
        listener: Rc<dyn PageListener>,
    },
}

/// A navigation about to start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Navigation {
    /// Where it goes.
    pub url: String,
    /// Whether the top frame goes there.
    pub main_frame: bool,
    /// Whether the page started it, by a link, a form or a script, rather than the embedder, the history or a reload.
    pub from_page: bool,
    /// Whether it follows a redirect.
    pub redirect: bool,
}

/// The menu of a right click, as far as the engine tells.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContextMenuInfo {
    /// Device-independent pixels from the left of the view.
    pub x: i32,
    /// Device-independent pixels from the top of the view.
    pub y: i32,
    /// The address of the link under the pointer, or nothing.
    pub link_url: String,
    /// The address of the picture or media under the pointer, or nothing.
    pub source_url: String,
    /// Whether the pointer is over a picture.
    pub is_image: bool,
    /// The text that is marked.
    pub selection_text: String,
    /// Whether the pointer is over something the reader can type in.
    pub editable: bool,
    /// Whether something can be cut.
    pub can_cut: bool,
    /// Whether something can be copied.
    pub can_copy: bool,
    /// Whether something can be pasted.
    pub can_paste: bool,
    /// The misspelt word under the pointer, or nothing.
    pub misspelled: String,
    /// The words the spelling checker suggests for it.
    pub suggestions: Vec<String>,
    /// Whether the page can go back.
    pub can_back: bool,
    /// Whether the page can go forward.
    pub can_forward: bool,
}

/// Answers the question about a certificate the engine does not trust.
#[derive(Clone)]
pub struct CertificateReply(pub(super) Callback);

impl CertificateReply {
    /// Loads the site anyway.
    pub fn proceed(&self) {
        self.0.cont();
    }

    /// Refuses the site; its load fails.
    pub fn refuse(&self) {
        self.0.cancel();
    }
}

/// A site whose certificate the engine does not trust.
#[derive(Clone)]
pub struct CertificateProblem {
    /// The address that was being opened.
    pub url: String,
    /// The engine's number for what is wrong, such as -202.
    pub code: i32,
    /// The engine's name for it, such as `ERR_CERT_AUTHORITY_INVALID`.
    pub name: String,
    /// Who the certificate was issued to.
    pub subject: String,
    /// Who issued it.
    pub issuer: String,
    /// The certificate in DER form, for fingerprints.
    pub der: Vec<u8>,
    /// When it expires, as seconds since 1970, when known.
    pub expires: Option<i64>,
    /// Answers the question; the load waits until it is answered.
    pub reply: CertificateReply,
}

/// The engine's name for a certificate error number, `ERR_CERT_` and the like, or `ERR_CERT_INVALID` for one this list does not know.
#[must_use]
pub fn certificate_error_name(code: i32) -> &'static str {
    match code {
        -200 => "ERR_CERT_COMMON_NAME_INVALID",
        -201 => "ERR_CERT_DATE_INVALID",
        -202 => "ERR_CERT_AUTHORITY_INVALID",
        -203 => "ERR_CERT_CONTAINS_ERRORS",
        -204 => "ERR_CERT_NO_REVOCATION_MECHANISM",
        -205 => "ERR_CERT_UNABLE_TO_CHECK_REVOCATION",
        -206 => "ERR_CERT_REVOKED",
        -208 => "ERR_CERT_WEAK_SIGNATURE_ALGORITHM",
        -210 => "ERR_CERT_NON_UNIQUE_NAME",
        -211 => "ERR_CERT_WEAK_KEY",
        -212 => "ERR_CERT_NAME_CONSTRAINT_VIOLATION",
        -213 => "ERR_CERT_VALIDITY_TOO_LONG",
        -214 => "ERR_CERTIFICATE_TRANSPARENCY_REQUIRED",
        -217 => "ERR_CERT_KNOWN_INTERCEPTION_BLOCKED",
        -218 => "ERR_SSL_OBSOLETE_VERSION",
        _ => "ERR_CERT_INVALID",
    }
}

/// Seconds since 1970 of an engine time, which counts microseconds since 1601; nothing for an unset time.
#[must_use]
pub fn unix_seconds(microseconds_since_1601: i64) -> Option<i64> {
    const EPOCH_GAP: i64 = 11_644_473_600;
    (microseconds_since_1601 > 0).then(|| microseconds_since_1601 / 1_000_000 - EPOCH_GAP)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Known certificate errors have their names and the rest the general one.
    #[test]
    fn certificate_errors_are_named() {
        assert_eq!(certificate_error_name(-202), "ERR_CERT_AUTHORITY_INVALID");
        assert_eq!(certificate_error_name(-299), "ERR_CERT_INVALID");
    }

    /// The engine's epoch is 1601 and an unset time is nothing.
    #[test]
    fn times_are_unix() {
        assert_eq!(unix_seconds(11_644_473_600_000_000), Some(0));
        assert_eq!(unix_seconds(0), None);
    }
}
