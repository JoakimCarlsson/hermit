//! Mapping from Chromium resource types to the request types of the filter
//! engine. Pure data, no CEF and no engine dependency.

/// The kind of a network request as the helper sees it, one variant per
/// Chromium resource type the helper treats differently.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceKind {
    /// A top-level document: never blocked.
    MainFrame,
    /// A document loaded in a frame (`<iframe>`, `<frame>`).
    SubFrame,
    /// A style sheet.
    Stylesheet,
    /// A script.
    Script,
    /// An image.
    Image,
    /// A web font.
    Font,
    /// A generic sub-resource (for example `fetch` without a better type).
    SubResource,
    /// An `<object>` or `<embed>` resource.
    Object,
    /// Audio or video.
    Media,
    /// A dedicated worker script.
    Worker,
    /// A shared worker script.
    SharedWorker,
    /// A prefetch.
    Prefetch,
    /// A favicon.
    Favicon,
    /// An `XMLHttpRequest` or `fetch`.
    Xhr,
    /// A beacon or hyperlink ping.
    Ping,
    /// A service worker script.
    ServiceWorker,
    /// A CSP violation report: never blocked.
    CspReport,
    /// Anything else.
    Other,
}

impl ResourceKind {
    /// Maps the numeric value of Chromium's `cef_resource_type_t`.
    ///
    /// Navigation preloads count as the document type they preload; unknown
    /// values are [`ResourceKind::Other`].
    #[must_use]
    pub fn from_cef_code(code: i32) -> Self {
        match code {
            0 | 19 => Self::MainFrame,
            1 | 20 => Self::SubFrame,
            2 => Self::Stylesheet,
            3 => Self::Script,
            4 => Self::Image,
            5 => Self::Font,
            6 => Self::SubResource,
            7 | 17 => Self::Object,
            8 => Self::Media,
            9 => Self::Worker,
            10 => Self::SharedWorker,
            11 => Self::Prefetch,
            12 => Self::Favicon,
            13 => Self::Xhr,
            14 => Self::Ping,
            15 => Self::ServiceWorker,
            16 => Self::CspReport,
            _ => Self::Other,
        }
    }

    /// Returns the request type name the filter engine understands, or `None`
    /// for requests that are never checked (top-level documents and CSP reports).
    #[must_use]
    pub fn engine_type(self) -> Option<&'static str> {
        match self {
            Self::MainFrame | Self::CspReport => None,
            Self::SubFrame => Some("subdocument"),
            Self::Stylesheet => Some("stylesheet"),
            Self::Script | Self::Worker | Self::SharedWorker | Self::ServiceWorker => {
                Some("script")
            }
            Self::Image | Self::Favicon => Some("image"),
            Self::Font => Some("font"),
            Self::Object => Some("object"),
            Self::Media => Some("media"),
            Self::Xhr => Some("xmlhttprequest"),
            Self::Ping => Some("ping"),
            Self::SubResource | Self::Prefetch | Self::Other => Some("other"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every Chromium resource type maps to the documented request type.
    #[test]
    fn cef_codes_map_to_engine_types() {
        let table = [
            (0, None),
            (1, Some("subdocument")),
            (2, Some("stylesheet")),
            (3, Some("script")),
            (4, Some("image")),
            (5, Some("font")),
            (6, Some("other")),
            (7, Some("object")),
            (8, Some("media")),
            (9, Some("script")),
            (10, Some("script")),
            (11, Some("other")),
            (12, Some("image")),
            (13, Some("xmlhttprequest")),
            (14, Some("ping")),
            (15, Some("script")),
            (16, None),
            (17, Some("object")),
            (19, None),
            (20, Some("subdocument")),
            (99, Some("other")),
        ];
        for (code, expected) in table {
            assert_eq!(
                ResourceKind::from_cef_code(code).engine_type(),
                expected,
                "code {code}"
            );
        }
    }

    /// Only documents and CSP reports are exempt from checking.
    #[test]
    fn documents_are_never_checked() {
        assert_eq!(ResourceKind::from_cef_code(0), ResourceKind::MainFrame);
        assert_eq!(ResourceKind::from_cef_code(19), ResourceKind::MainFrame);
        assert_eq!(ResourceKind::MainFrame.engine_type(), None);
        assert_eq!(ResourceKind::CspReport.engine_type(), None);
    }
}
