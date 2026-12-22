//! Fields that hold secrets, kept out of recordings and answers: what is typed
//! into them is not recorded, and they are blurred in the screenshots a
//! recording takes.
//!
//! A field is secret when it is a password field, asks for a one-time code or
//! a password through `autocomplete`, is named like a secret or a token, or an
//! agent typed a secret into it before; the last are remembered, so a page
//! that turns a password field into a plain one to show what it holds does
//! not unmask it.

use serde_json::{Value, json};

use crate::page::Page;

/// The function that says whether the element it is given is a secret field,
/// and remembers it when it is.
const PREDICATE: &str = r#"(el) => {
    if (!el || !(el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement)) return false;
    const known = window.__hermitSecrets;
    if (known && known.has(el)) return true;
    let secret = el instanceof HTMLInputElement && el.type === 'password';
    if (!secret) {
      const tokens = String(el.getAttribute('autocomplete') || '').toLowerCase().split(/\s+/);
      secret = tokens.includes('current-password') || tokens.includes('new-password') || tokens.includes('one-time-code');
    }
    if (!secret) {
      const label = String(el.getAttribute('name') || '') + ' ' + String(el.id || '');
      secret = /passw|secret|token|(^|[^a-z])otp([^a-z]|$)/i.test(label);
    }
    if (secret) {
      if (!known) Object.defineProperty(window, '__hermitSecrets', { value: new WeakSet(), configurable: true });
      window.__hermitSecrets.add(el);
    }
    return secret;
  }"#;

/// The script that blurs every secret field of the page and keeps how each
/// was styled, to be put back after.
fn mask_script() -> String {
    format!(
        r#"(() => {{
    const secret = {PREDICATE};
    const masked = [];
    for (const el of document.querySelectorAll('input, textarea')) {{
      if (!secret(el)) continue;
      const style = el.style;
      masked.push([el, style.getPropertyValue('filter'), style.getPropertyPriority('filter'), style.getPropertyValue('-webkit-text-security'), style.getPropertyPriority('-webkit-text-security')]);
      style.setProperty('filter', 'blur(8px)', 'important');
      style.setProperty('-webkit-text-security', 'disc', 'important');
    }}
    Object.defineProperty(window, '__hermitMasked', {{ value: masked, configurable: true, writable: true }});
    return masked.length;
  }})()"#
    )
}

/// The script that styles the fields [`mask_script`] blurred as they were
/// before.
const UNMASK: &str = r#"(() => {
    for (const [el, filter, filterPriority, security, securityPriority] of window.__hermitMasked || []) {
      if (filter) el.style.setProperty('filter', filter, filterPriority); else el.style.removeProperty('filter');
      if (security) el.style.setProperty('-webkit-text-security', security, securityPriority); else el.style.removeProperty('-webkit-text-security');
    }
    window.__hermitMasked = [];
    return 0;
  })()"#;

/// How a call names the field it types into.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Target {
    /// The element a ref names.
    Ref(String),
    /// The first element a CSS selector matches.
    Selector(String),
    /// The element that has the focus.
    Focused,
}

/// The ref a value names, given as a string or a number.
fn ref_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) if !text.is_empty() => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

/// The field an object of arguments (a call's, or one entry of `fields`)
/// types into.
fn target_of(args: &Value) -> Target {
    if let Some(reference) = args.get("ref").and_then(ref_text) {
        return Target::Ref(reference);
    }
    match args.get("selector").and_then(Value::as_str) {
        Some(selector) if !selector.is_empty() => Target::Selector(selector.to_string()),
        _ => Target::Focused,
    }
}

/// The fields a call to the tool `tool` (without a `browser_` prefix) types
/// into, in order; none for tools that do not type.
pub(crate) fn typed_fields(tool: &str, args: &Value) -> Vec<Target> {
    match tool {
        "type" | "fill" => vec![target_of(args)],
        "fill_form" => args
            .get("fields")
            .and_then(Value::as_array)
            .map(|fields| fields.iter().map(target_of).collect())
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

impl Page {
    /// Whether the element of `target` takes a secret; it is remembered as
    /// secret when it does. Answers `true` when it cannot tell.
    pub(crate) async fn is_secret(&self, target: &Target) -> bool {
        let function = format!("function() {{ return ({PREDICATE})(this); }}");
        let answer = match target {
            Target::Ref(reference) => match self.resolve(reference).await {
                Ok((_, object)) => self.call_on(&object, &function, vec![]).await,
                Err(e) => Err(e),
            },
            Target::Selector(selector) => {
                let quoted = json!(selector);
                self.eval(&format!(
                    "({function}).call(document.querySelector({quoted}))"
                ))
                .await
            }
            Target::Focused => {
                self.eval(&format!("({function}).call(document.activeElement)"))
                    .await
            }
        };
        answer.map_or(true, |v| v != Value::Bool(false))
    }

    /// A PNG of the page as it is with every secret field blurred, or nothing
    /// when the fields could not be blurred or the picture not taken; a
    /// picture with a visible secret is never given.
    pub(crate) async fn shoot_masked(&self) -> Option<Vec<u8>> {
        self.eval(&mask_script()).await.ok()?;
        let picture = self.screenshot(false).await.ok();
        let _ = self.eval(UNMASK).await;
        picture
    }
}

/// For the tool `tool`, whether each field it types into holds a secret, as
/// [`typed_fields`] orders them.
pub(crate) async fn secret_fields(page: &Page, tool: &str, args: &Value) -> Vec<bool> {
    let mut found = Vec::new();
    for target in typed_fields(tool, args) {
        found.push(page.is_secret(&target).await);
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Refs may be strings or numbers; a selector or nothing falls back.
    #[test]
    fn fields_are_found() {
        assert_eq!(
            typed_fields("type", &json!({"ref": 5})),
            vec![Target::Ref("5".into())]
        );
        assert_eq!(
            typed_fields("fill", &json!({"selector": "#p"})),
            vec![Target::Selector("#p".into())]
        );
        assert_eq!(typed_fields("type", &json!({})), vec![Target::Focused]);
        let form = json!({"fields": [{"ref": "e1"}, {"selector": "input"}]});
        assert_eq!(typed_fields("fill_form", &form).len(), 2);
        assert!(typed_fields("click", &json!({"ref": "e1"})).is_empty());
    }

    /// The blur script carries the secret test.
    #[test]
    fn mask_uses_predicate() {
        assert!(mask_script().contains(PREDICATE));
    }
}
