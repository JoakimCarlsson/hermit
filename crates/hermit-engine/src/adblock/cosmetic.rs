//! Builds the JavaScript the helper runs in a frame to hide ad containers.
//!
//! The selectors come from the filter engine; this module only turns them into
//! a constructable style sheet adopted by the document, which needs no
//! `<head>`, is not subject to the page's content security policy and is
//! invisible to the page's own `document.styleSheets`.

/// Returns true when a selector is safe to put in front of a declaration block:
/// non-empty and without characters that would end the rule or start a new one.
#[must_use]
pub fn is_plain_selector(selector: &str) -> bool {
    !selector.trim().is_empty() && !selector.contains(['{', '}', '\n', '\r', '<'])
}

/// Builds one `display: none` rule per selector.
///
/// Each selector gets its own rule so that one the browser cannot parse (an
/// extended uBlock Origin selector, say) drops only itself.
#[must_use]
pub fn stylesheet<'a>(selectors: impl IntoIterator<Item = &'a str>) -> String {
    let mut css = String::new();
    for selector in selectors {
        if is_plain_selector(selector) {
            css.push_str(selector.trim());
            css.push_str("{display:none!important}\n");
        }
    }
    css
}

/// Returns the script that adopts `css` as a style sheet of the document, or
/// `None` when there is nothing to hide.
#[must_use]
pub fn adopt_script(css: &str) -> Option<String> {
    if css.is_empty() {
        return None;
    }
    let literal = serde_json::to_string(css).unwrap_or_else(|_| "\"\"".into());
    Some(format!(
        "(function(){{try{{var s=new CSSStyleSheet();s.replaceSync({literal});\
         document.adoptedStyleSheets=[...document.adoptedStyleSheets,s];}}catch(e){{}}}})();"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each selector becomes its own rule; selectors that could break out of
    /// the rule are dropped.
    #[test]
    fn rules_are_per_selector_and_safe() {
        let css = stylesheet([".ad", "#banner ", "a{b}", "x\ny", "", "div[id^=\"ad-\"]"]);
        assert_eq!(
            css,
            ".ad{display:none!important}\n#banner{display:none!important}\ndiv[id^=\"ad-\"]{display:none!important}\n"
        );
    }

    /// The script embeds the style sheet as a JSON string literal.
    #[test]
    fn script_quotes_the_css() {
        assert_eq!(adopt_script(""), None);
        let script = adopt_script("a[href=\"x\"]{display:none!important}\n").unwrap();
        assert!(script.contains("replaceSync(\"a[href=\\\"x\\\"]{display:none!important}\\n\")"));
        assert!(script.contains("adoptedStyleSheets"));
    }
}
