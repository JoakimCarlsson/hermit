//! Tools that point at elements: outlining one for the person watching,
//! measuring one and filling in several form fields in one call.

use serde_json::{Value, json};

use crate::controls::{diff_of, page_of};
use crate::error::{Error, Result};
use crate::ext::Body;
use crate::page::Page;
use crate::settle::SettleKind;
use crate::tools::ToolSet;

/// The most fields `fill_form` fills in one call.
pub(crate) const MOST_FIELDS: usize = 50;

/// The default time a highlight stays, in milliseconds.
const HIGHLIGHT_FOR: f64 = 2_000.0;

/// The shortest and the longest a highlight stays, in milliseconds.
const HIGHLIGHT_LIMITS: (f64, f64) = (200.0, 10_000.0);

/// The most characters of a highlight's label.
const MOST_LABEL: usize = 80;

/// Draws an outline round the element, `this`, scrolled to the middle of the
/// view, with a caption when `label` is not empty, and removes it after
/// `ms` milliseconds; gives the element's box.
const HIGHLIGHT_JS: &str = "function(label, ms) { this.scrollIntoView({ block: 'center', inline: 'center' }); const r = this.getBoundingClientRect(); const old = document.getElementById('__hermit_highlight'); if (old) old.remove(); const box = document.createElement('div'); box.id = '__hermit_highlight'; box.style.cssText = 'position:fixed;pointer-events:none;z-index:2147483647;box-sizing:border-box;border:3px solid #ff2d95;border-radius:4px;background:rgba(255,45,149,0.12);left:' + r.left + 'px;top:' + r.top + 'px;width:' + r.width + 'px;height:' + r.height + 'px'; if (label) { const tag = document.createElement('span'); tag.textContent = label; tag.style.cssText = 'position:absolute;left:-3px;bottom:100%;background:#ff2d95;color:#fff;font:12px sans-serif;padding:2px 6px;white-space:nowrap'; box.appendChild(tag); } document.documentElement.appendChild(box); setTimeout(() => box.remove(), ms); return { x: r.x, y: r.y, width: r.width, height: r.height }; }";

/// Measures the element, `this`, without moving the page.
const MEASURE_JS: &str = "function() { const r = this.getBoundingClientRect(); return { x: r.x, y: r.y, width: r.width, height: r.height, scrollX: window.scrollX, scrollY: window.scrollY, viewportWidth: window.innerWidth, viewportHeight: window.innerHeight }; }";

/// Says what kind of control the element, `this`, is for filling in: `list`
/// for a select, `box` for a checkbox or radio button, `text` otherwise.
const KIND_JS: &str = "function() { return this.tagName === 'SELECT' ? 'list' : this.type === 'checkbox' || this.type === 'radio' ? 'box' : 'text'; }";

/// The reference an argument names, in the form `e5`: it is given as `5`,
/// `"5"` or `"e5"`.
pub(crate) fn reference_of(args: &Value) -> Option<String> {
    match args.get("ref")? {
        Value::Number(number) => {
            let whole = number.as_i64().or_else(|| {
                number
                    .as_f64()
                    .filter(|float| float.fract() == 0.0 && float.abs() < 9e15)
                    .map(|float| float as i64)
            })?;
            (whole >= 0).then(|| format!("e{whole}"))
        }
        Value::String(text) => {
            let text = text.trim();
            if text.is_empty() {
                None
            } else if text.bytes().all(|byte| byte.is_ascii_digit()) {
                Some(format!("e{text}"))
            } else {
                Some(text.to_string())
            }
        }
        _ => None,
    }
}

/// The remote object of the element the arguments name by `ref` or
/// `selector`; a ref wins over a selector.
///
/// # Errors
/// The errors of [`Page::resolve_target`].
async fn target_object(page: &Page, args: &Value) -> Result<String> {
    let reference = reference_of(args);
    let selector = args.get("selector").and_then(Value::as_str);
    let target = page.resolve_target(reference.as_deref(), selector).await?;
    Ok(target.object)
}

/// How long a highlight stays, from the `duration_ms` argument, in
/// milliseconds.
pub(crate) fn highlight_for(args: &Value) -> f64 {
    args.get("duration_ms")
        .and_then(Value::as_f64)
        .filter(|ms| ms.is_finite())
        .unwrap_or(HIGHLIGHT_FOR)
        .clamp(HIGHLIGHT_LIMITS.0, HIGHLIGHT_LIMITS.1)
}

/// `highlight`: outlines an element for a moment and scrolls it into view.
///
/// # Errors
/// Fails when no element is found for `ref` or `selector`.
pub(crate) async fn highlight(set: &ToolSet, args: &Value) -> Result<Body> {
    let page = page_of(set, args).await?;
    let object = target_object(&page, args).await?;
    let lasts = highlight_for(args);
    let label: String = args
        .get("label")
        .and_then(Value::as_str)
        .map(|label| label.chars().take(MOST_LABEL).collect())
        .unwrap_or_default();
    let found = page
        .call_on(&object, HIGHLIGHT_JS, vec![json!(label), json!(lasts)])
        .await?;
    let shown = |key: &str| found.get(key).cloned().unwrap_or(Value::Null);
    let rounded = |key: &str| {
        found
            .get(key)
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
            .round()
    };
    Ok(Body::text(format!(
        "Highlighted the element for {} seconds: {} by {} at {}, {}.",
        lasts / 1000.0,
        shown("width"),
        shown("height"),
        rounded("x"),
        rounded("y"),
    )))
}

/// Rounds to two decimals.
fn round_two(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

/// A number the page's script said, which is zero when it said none.
fn number(found: &Value, key: &str) -> f64 {
    found.get(key).and_then(Value::as_f64).unwrap_or(0.0)
}

/// The box an element has, from what [`MEASURE_JS`] found: `x` and `y` from
/// the top left of the view, `pageX` and `pageY` from the top left of the
/// page, `width`, `height` and whether it is in the viewport.
pub(crate) fn box_json(found: &Value) -> Value {
    let (x, y) = (number(found, "x"), number(found, "y"));
    let (width, height) = (number(found, "width"), number(found, "height"));
    let seen = x < number(found, "viewportWidth")
        && y < number(found, "viewportHeight")
        && x + width > 0.0
        && y + height > 0.0;
    json!({
        "x": round_two(x),
        "y": round_two(y),
        "width": round_two(width),
        "height": round_two(height),
        "pageX": round_two(x + number(found, "scrollX")),
        "pageY": round_two(y + number(found, "scrollY")),
        "inViewport": seen && width > 0.0 && height > 0.0,
    })
}

/// `bounding_box`: says where an element is, without moving the page.
///
/// # Errors
/// Fails when no element is found for `ref` or `selector`.
pub(crate) async fn bounding_box(set: &ToolSet, args: &Value) -> Result<Body> {
    let page = page_of(set, args).await?;
    let object = target_object(&page, args).await?;
    let found = page.call_on(&object, MEASURE_JS, vec![]).await?;
    Ok(Body::text(box_json(&found).to_string()))
}

/// A field's value as the text a script would make of it.
fn value_text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// Fills in one field as `fill`, `select` or `check` would, by what it is,
/// and says what was done and which control it was, when it has a ref.
///
/// # Errors
/// Fails when the element cannot be found or does not take the value.
async fn fill_field(page: &Page, field: &Value) -> Result<(String, Option<u32>)> {
    let reference = reference_of(field);
    let selector = field.get("selector").and_then(Value::as_str);
    let target = page.resolve_target(reference.as_deref(), selector).await?;
    let kind = page.call_on(&target.object, KIND_JS, vec![]).await?;
    let value = field.get("value").unwrap_or(&Value::Null);
    let quick = page.quick();
    let outcome = match (kind.as_str().unwrap_or("text"), value) {
        ("box", Value::Bool(checked)) => {
            quick
                .check_in(reference.as_deref(), selector, *checked)
                .await?
        }
        ("box", _) => {
            return Err(Error::InvalidArgument(
                "A box takes true or false as its value.".into(),
            ));
        }
        ("list", Value::Bool(_)) => {
            return Err(Error::InvalidArgument(
                "A list takes a string as its value, not true or false.".into(),
            ));
        }
        (_, Value::Bool(_)) => {
            return Err(Error::InvalidArgument(
                "A text field takes a string as its value, not true or false.".into(),
            ));
        }
        ("list", other) => {
            quick
                .select_in(reference.as_deref(), selector, &value_text(other))
                .await?
        }
        (_, other) => {
            quick
                .fill_in(reference.as_deref(), selector, &value_text(other))
                .await?
        }
    };
    Ok((outcome.message, target.number))
}

/// `fill_form`: fills in `fields` in order, each with a `ref` or `selector`
/// and a `value`, and stops at the first that fails.
///
/// # Errors
/// Fails for a missing or too long list, and at the first field that cannot be
/// filled; the failure says which fields were filled before.
pub(crate) async fn fill_form(set: &ToolSet, args: &Value) -> Result<Body> {
    let page = page_of(set, args).await?.with_diff(diff_of(args)?);
    let fields = match args.get("fields").and_then(Value::as_array) {
        Some(fields) if !fields.is_empty() => fields,
        _ => {
            return Err(Error::InvalidArgument(
                "give fields: a list of { ref or selector, value }".into(),
            ));
        }
    };
    if fields.len() > MOST_FIELDS {
        return Err(Error::InvalidArgument(format!(
            "give at most {MOST_FIELDS} fields in one call"
        )));
    }
    let mark = page.mark();
    let mut lines: Vec<String> = Vec::new();
    let mut targets: Vec<u32> = Vec::new();
    for (at, field) in fields.iter().enumerate() {
        let label = format!("field {}", at + 1);
        let before = if lines.is_empty() {
            "Nothing before it was filled.".to_string()
        } else {
            format!("Filled before it ({}): {}", lines.len(), lines.join("; "))
        };
        if !field.is_object() {
            return Err(Error::InvalidArgument(format!(
                "{label} is not an object. {before}"
            )));
        }
        match fill_field(&page, field).await {
            Ok((done, number)) => {
                lines.push(format!("{label}: {done}"));
                targets.extend(number);
            }
            Err(error) => {
                let reason = error.to_string();
                return Err(Error::Page(format!(
                    "{label} failed: {}. {before}",
                    reason.trim_end_matches('.')
                )));
            }
        }
    }
    let outcome = page
        .finish_many(
            &mark,
            format!("Filled {} fields. {}", lines.len(), lines.join("; ")),
            &targets,
            Some(SettleKind::Action),
        )
        .await?;
    Ok(Body::text(outcome.render_capped(set.store())))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A ref is accepted as a number, digits or `e` and digits.
    #[test]
    fn references_take_three_forms() {
        assert_eq!(reference_of(&json!({"ref": 5})).as_deref(), Some("e5"));
        assert_eq!(reference_of(&json!({"ref": 5.0})).as_deref(), Some("e5"));
        assert_eq!(reference_of(&json!({"ref": "5"})).as_deref(), Some("e5"));
        assert_eq!(reference_of(&json!({"ref": "e5"})).as_deref(), Some("e5"));
        assert_eq!(reference_of(&json!({"ref": -1})), None);
        assert_eq!(reference_of(&json!({"ref": ""})), None);
        assert_eq!(reference_of(&json!({"selector": "a"})), None);
    }

    /// A highlight stays two seconds by default and within its limits.
    #[test]
    fn highlight_time_is_limited() {
        assert_eq!(highlight_for(&json!({})), 2_000.0);
        assert_eq!(highlight_for(&json!({"duration_ms": 5})), 200.0);
        assert_eq!(highlight_for(&json!({"duration_ms": 99_999})), 10_000.0);
    }

    /// The box has page coordinates and says whether it is in view.
    #[test]
    fn box_has_page_coordinates() {
        let found = json!({
            "x": 10.126, "y": -50.0, "width": 100.0, "height": 20.0,
            "scrollX": 5.0, "scrollY": 300.0,
            "viewportWidth": 800.0, "viewportHeight": 600.0,
        });
        let boxed = box_json(&found);
        assert_eq!(boxed["x"], 10.13);
        assert_eq!(boxed["pageY"], 250.0);
        assert_eq!(boxed["pageX"], 15.13);
        assert_eq!(boxed["inViewport"], false);
        let inside = json!({
            "x": 1.0, "y": 1.0, "width": 10.0, "height": 10.0,
            "viewportWidth": 800.0, "viewportHeight": 600.0,
        });
        assert_eq!(box_json(&inside)["inViewport"], true);
    }
}
