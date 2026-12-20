//! Opt-in session recording and its replay viewer.
//!
//! A [`Recorder`] writes one directory per session: `steps.jsonl` with a line
//! per tool call and `NNNN.png` with the acting tab after each call that acts
//! on a page. [`write_replay`] turns such a directory into one self-contained
//! `index.html`. Recordings stay on the local disk; secrets are redacted by
//! [`redact_args`] and `Page::is_secret_field` before anything is written.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};

use crate::page::Page;

/// Longest result text kept in a step, in bytes.
const RESULT_CAP: usize = 4096;

/// Replacement for every redacted value.
pub const REDACTED: &str = "[redacted]";

/// Argument key fragments whose values are always redacted.
const SECRET_KEYS: [&str; 3] = ["password", "token", "secret"];

/// Function body telling whether `this` is a credential input.
const SECRET_JS: &str = "function() { if (!(this instanceof HTMLInputElement)) return false; if (this.type === 'password') return true; return /(^|\\s)(one-time-code|current-password|new-password)(\\s|$)/i.test(this.getAttribute('autocomplete') || ''); }";

/// The replay page; `__STEPS__` is replaced by the steps as JSON.
const REPLAY_HTML: &str = include_str!("replay.html");

/// Writes the steps of one session into its directory.
#[derive(Debug)]
pub struct Recorder {
    /// The session directory.
    dir: PathBuf,
    /// Number of steps written so far.
    seq: AtomicU64,
}

/// One tool call to record.
pub struct Step<'a> {
    /// Tool name.
    pub tool: &'a str,
    /// Arguments, already redacted.
    pub args: Value,
    /// When the call started.
    pub started: SystemTime,
    /// How long the call took, in milliseconds.
    pub ms: u64,
    /// Whether the call succeeded.
    pub ok: bool,
    /// Result or error text, already redacted.
    pub result: &'a str,
    /// URL of the tab after the call.
    pub url: Option<String>,
    /// Title of the tab after the call.
    pub title: Option<String>,
    /// PNG of the tab after the call.
    pub png: Option<Vec<u8>>,
}

impl Recorder {
    /// Creates a recorder for the session directory `dir`; nothing is
    /// written until the first step.
    #[must_use]
    pub fn new(dir: PathBuf) -> Recorder {
        Recorder {
            dir,
            seq: AtomicU64::new(0),
        }
    }

    /// Appends `step` to `steps.jsonl` and saves its screenshot.
    ///
    /// # Errors
    /// Returns the I/O error when the directory or a file cannot be written.
    pub fn write(&self, step: Step<'_>) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        let seq = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
        let shot = match &step.png {
            Some(png) => {
                let name = format!("{seq:04}.png");
                fs::write(self.dir.join(&name), png)?;
                Some(name)
            }
            None => None,
        };
        let line = json!({
            "seq": seq,
            "ts": utc(step.started),
            "tool": step.tool,
            "args": step.args,
            "ms": step.ms,
            "ok": step.ok,
            "result": truncate(step.result, RESULT_CAP),
            "url": step.url,
            "title": step.title,
            "screenshot": shot,
        });
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.join("steps.jsonl"))?;
        writeln!(file, "{line}")
    }
}

impl Page {
    /// Whether the element of `reference` (the focused element when `None`)
    /// takes credentials: `type=password` or an `autocomplete` of
    /// `one-time-code`, `current-password` or `new-password`. Answers
    /// `true` when it cannot tell.
    pub(crate) async fn is_secret_field(&self, reference: Option<&str>) -> bool {
        let answer = match reference {
            Some(r) => match self.resolve(r).await {
                Ok((_, object)) => self.call_on(&object, SECRET_JS, vec![]).await,
                Err(e) => Err(e),
            },
            None => {
                self.eval(&format!("({SECRET_JS}).call(document.activeElement)"))
                    .await
            }
        };
        answer.map_or(true, |v| v != Value::Bool(false))
    }
}

/// Copies `args` with the value of every key named like a password, token or
/// secret replaced by [`REDACTED`], at any depth. With `secret_field` the
/// top-level `text` and `value` arguments are replaced too.
#[must_use]
pub fn redact_args(args: &Value, secret_field: bool) -> Value {
    match args {
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| {
                    let lower = k.to_lowercase();
                    let hide = SECRET_KEYS.iter().any(|s| lower.contains(s))
                        || (secret_field && (k == "text" || k == "value"));
                    let v = if hide {
                        Value::String(REDACTED.into())
                    } else {
                        redact_args(v, false)
                    };
                    (k.clone(), v)
                })
                .collect::<Map<_, _>>(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(|v| redact_args(v, false)).collect()),
        other => other.clone(),
    }
}

/// Cuts `text` to at most `max` bytes on a character boundary.
fn truncate(text: &str, max: usize) -> &str {
    let mut end = max.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Formats `time` as `YYYY-MM-DDTHH:MM:SS.mmmZ` in UTC.
fn utc(time: SystemTime) -> String {
    let d = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = i64::try_from(d.as_secs()).unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let rest = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60,
        d.subsec_millis()
    )
}

/// Writes `index.html` into the session directory `dir`: the steps of
/// `steps.jsonl` embedded as data, the screenshots referenced by relative
/// path, no network access. Run it again to pick up new steps. Returns the
/// path of the page.
///
/// # Errors
/// Returns the I/O error when `steps.jsonl` cannot be read or the page
/// cannot be written.
pub fn write_replay(dir: &Path) -> io::Result<PathBuf> {
    let steps: Vec<Value> = fs::read_to_string(dir.join("steps.jsonl"))?
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    let data = Value::Array(steps).to_string().replace('<', "\\u003c");
    let path = dir.join("index.html");
    fs::write(&path, REPLAY_HTML.replace("__STEPS__", &data))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The epoch and a known instant format correctly.
    #[test]
    fn utc_formats() {
        assert_eq!(utc(UNIX_EPOCH), "1970-01-01T00:00:00.000Z");
        let t = UNIX_EPOCH + std::time::Duration::from_millis(1_709_210_096_789);
        assert_eq!(utc(t), "2024-02-29T12:34:56.789Z");
    }

    /// Secret keys are redacted at any depth; `text` only for secret fields.
    #[test]
    fn redaction() {
        let args = json!({"ref": "e1", "text": "x", "opts": {"Auth_Token": "t", "n": 1}});
        let plain = redact_args(&args, false);
        assert_eq!(plain["text"], "x");
        assert_eq!(plain["opts"]["Auth_Token"], REDACTED);
        assert_eq!(plain["opts"]["n"], 1);
        assert_eq!(redact_args(&args, true)["text"], REDACTED);
    }

    /// Truncation never splits a character.
    #[test]
    fn truncates_on_boundary() {
        assert_eq!(truncate("aéb", 2), "a");
        assert_eq!(truncate("abc", 10), "abc");
    }
}
