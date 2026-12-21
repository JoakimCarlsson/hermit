//! Applies hermit's privacy preferences to the global request context.

use cef::{
    CefString, ImplListValue, ImplPreferenceManager, ImplValue, RequestContext, Value,
    list_value_create, request_context_get_global_context, value_create,
};
use hermit_engine::privacy::{PRIVACY_PREFERENCES, PrefValue};

/// Builds the CEF value for a preference value.
fn cef_value(value: PrefValue) -> Option<Value> {
    let cef = value_create()?;
    let stored = match value {
        PrefValue::Bool(flag) => cef.set_bool(i32::from(flag)),
        PrefValue::Int(number) => cef.set_int(number),
        PrefValue::Str(text) => cef.set_string(Some(&CefString::from(text))),
        PrefValue::EmptyList => {
            let mut list = list_value_create()?;
            list.set_size(0);
            cef.set_list(Some(&mut list))
        }
    };
    (stored == 1).then_some(cef)
}

/// Returns the string CEF writes a preference error into.
///
/// CEF refuses `set_preference` when the error pointer is null, which is what
/// a default-constructed [`CefString`] passes, so the slot starts as an empty
/// string.
fn error_slot() -> CefString {
    CefString::from("")
}

/// Sets one preference on `context` and returns the reason it could not be set, if any.
fn set_one(context: &RequestContext, name: &str, value: PrefValue) -> Option<String> {
    let key = CefString::from(name);
    if context.has_preference(Some(&key)) != 1 {
        return Some(format!("{name}: not registered"));
    }
    if context.can_set_preference(Some(&key)) != 1 {
        return Some(format!("{name}: not settable"));
    }
    let Some(mut cef) = cef_value(value) else {
        return Some(format!("{name}: value could not be built"));
    };
    let mut error = error_slot();
    if context.set_preference(Some(&key), Some(&mut cef), Some(&mut error)) == 1 {
        None
    } else {
        Some(format!("{name}: {error}"))
    }
}

/// Sets every privacy preference and returns the failures, one line each.
///
/// Must run on the CEF UI thread after the context is initialised.
pub fn apply_privacy_preferences() -> Vec<String> {
    let Some(context) = request_context_get_global_context() else {
        return vec!["no global request context".to_string()];
    };
    PRIVACY_PREFERENCES
        .iter()
        .filter_map(|(name, value)| set_one(&context, name, *value))
        .collect()
}

/// Applies the privacy preferences and reports the ones that failed on stderr.
pub fn apply_and_report() {
    let failures = apply_privacy_preferences();
    if !failures.is_empty() {
        eprintln!(
            "hermit: privacy preferences not set: {}",
            failures.join("; ")
        );
    }
}

/// Turns printing off where CEF has no print handler (macOS and Windows), so
/// `window.print()` in a windowless browser returns at once instead of
/// blocking the renderer on a system print dialog that has no window.
/// Linux cancels the dialog in the print handler instead.
pub fn disable_native_printing() {
    if cfg!(target_os = "linux") {
        return;
    }
    let Some(context) = request_context_get_global_context() else {
        return;
    };
    if let Some(failure) = set_one(&context, "printing.enabled", PrefValue::Bool(false)) {
        eprintln!("hermit: printing not turned off: {failure}");
    }
}
