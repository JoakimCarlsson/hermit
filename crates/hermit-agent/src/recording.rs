//! Recordings of what agent sessions did, kept as steps, and the `record`
//! tool.
//!
//! `record` starts and stops the recording of the session that calls it. While
//! one is under way every tool call of that session is kept as a step, with
//! what it was given, what it answered and a screenshot taken after it, in a
//! folder of its own with a readable summary. What is typed into secret fields
//! and arguments named like secrets are never kept, and secret fields are
//! blurred in the screenshots.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::answer::{Caller, Step, bare};
use crate::cdp::lock;
use crate::downloads;
use crate::error::{Error, Result};
use crate::ext::Body;
use crate::page::Page;
use crate::record::{REDACTED, civil_day, redact_call};
use crate::tools::{ToolDef, ToolSet};

/// The most steps one recording keeps; the recording stops itself past it.
pub(crate) const MOST_STEPS: usize = 500;

/// The most characters of a tool's arguments a step keeps.
const MOST_ARGUMENTS: usize = 2000;

/// The most characters of a tool's answer a step keeps.
const MOST_ANSWER: usize = 600;

/// How long the screenshot after a step may take.
const SHOT_TIME: Duration = Duration::from_millis(5000);

/// A recording under way.
#[derive(Clone, Debug, Default)]
pub(crate) struct Recording {
    /// Where its files go.
    folder: String,
    /// When it started, in milliseconds since the epoch.
    started: u64,
    /// The key of the agent session it records.
    session: String,
    /// What the session is called, for the summary.
    name: String,
    /// Its steps, in the order they ended.
    steps: Vec<Step>,
    /// How many step numbers were handed out, which calls running side by side
    /// never share.
    taken: u32,
}

/// The recordings of all agent sessions, by session.
#[derive(Default)]
pub(crate) struct Recordings {
    /// Where recordings go when the agent names no folder.
    root: Mutex<Option<PathBuf>>,
    /// The recordings under way.
    active: Mutex<Vec<Recording>>,
}

/// The milliseconds since the epoch now.
fn now_ms() -> u64 {
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
}

/// The calendar day, hours, minutes and seconds of a time in milliseconds
/// since the epoch, in UTC.
fn clock_parts(at: u64) -> (String, u64, u64, u64) {
    let seconds = at / 1000;
    let (year, month, day) = civil_day(i64::try_from(seconds).unwrap_or(i64::MAX));
    let of_day = seconds % 86_400;
    (
        format!("{year:04}-{month:02}-{day:02}"),
        of_day / 3600,
        of_day % 3600 / 60,
        of_day % 60,
    )
}

/// A time as a name a folder can have, such as `2026-11-22T10-04-05`.
pub(crate) fn stamp(at: u64) -> String {
    let (day, hours, minutes, seconds) = clock_parts(at);
    format!("{day}T{hours:02}-{minutes:02}-{seconds:02}")
}

/// A time of day as `HH:MM:SS`, in UTC.
pub(crate) fn clock(at: u64) -> String {
    let (_, hours, minutes, seconds) = clock_parts(at);
    format!("{hours:02}:{minutes:02}:{seconds:02}")
}

/// Text as a part of a folder's name: letters, digits and dashes, at most 40
/// of them; empty when nothing of it is left.
pub(crate) fn slug(text: &str) -> String {
    let mut out = String::new();
    let mut gap = false;
    for letter in text.to_lowercase().chars() {
        if letter.is_ascii_lowercase() || letter.is_ascii_digit() {
            if gap && !out.is_empty() {
                out.push('-');
            }
            gap = false;
            out.push(letter);
        } else {
            gap = true;
        }
    }
    out.truncate(40);
    out.trim_end_matches('-').to_string()
}

/// The name of the folder of a recording started at `at` by the session called
/// `name` with the key `session`.
pub(crate) fn folder_name(at: u64, name: &str, session: &str) -> String {
    [stamp(at), slug(name), slug(session)]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}

/// `text` cut to at most `max` characters, with `suffix` when it was cut.
fn cut(text: &str, max: usize, suffix: &str) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let head: String = text.chars().take(max).collect();
    format!("{head}{suffix}")
}

/// The readable summary of a recording: a heading, then one numbered line per
/// step with its tool, arguments, outcome, address and picture.
fn summary(recording: &Recording, finished: bool) -> String {
    let count = recording.steps.len();
    let mut lines = vec![
        format!("# Recording {}", stamp(recording.started)),
        String::new(),
    ];
    if !recording.name.is_empty() || !recording.session.is_empty() {
        let who = if recording.name.is_empty() {
            &recording.session
        } else {
            &recording.name
        };
        lines.push(format!("Session: {who}"));
        lines.push(String::new());
    }
    lines.push(format!(
        "{count} step{}{}. Times are UTC.",
        if count == 1 { "" } else { "s" },
        if finished { "" } else { ", still recording" }
    ));
    lines.push(String::new());
    for step in &recording.steps {
        let outcome = if step.ok { "ok" } else { "failed" };
        let picture = if step.picture.is_empty() {
            String::new()
        } else {
            let file = Path::new(&step.picture)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            format!(" ![step {}]({file})", step.index)
        };
        let answer = step.text.split_whitespace().collect::<Vec<_>>().join(" ");
        let url = if step.url.is_empty() {
            "no address"
        } else {
            &step.url
        };
        lines.push(format!(
            "{}. {} `{}` {} — {outcome}: {} ({url}){picture}",
            step.index,
            clock(step.at),
            step.tool,
            step.arguments,
            cut(&answer, 200, "…")
        ));
    }
    lines.push(String::new());
    lines.join("\n")
}

/// A step as the JSON a recording keeps.
fn step_json(step: &Step) -> Value {
    json!({
        "folder": step.folder,
        "index": step.index,
        "tool": step.tool,
        "arguments": step.arguments,
        "ok": step.ok,
        "text": step.text,
        "at": step.at,
        "page": step.page,
        "url": step.url,
        "picture": step.picture,
        "session": step.session,
        "session_name": step.session_name,
    })
}

/// Serialises `steps` as a JSON array indented with one space, a newline after.
fn steps_json(steps: &[Step]) -> String {
    let items: Vec<String> = steps
        .iter()
        .filter_map(|step| serde_json::to_string_pretty(&step_json(step)).ok())
        .map(|text| {
            text.lines()
                .map(|line| {
                    let body = line.trim_start_matches(' ');
                    let spaces = line.len() - body.len();
                    format!(" {}{body}", " ".repeat(spaces / 2))
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .collect();
    if items.is_empty() {
        return "[]\n".to_string();
    }
    format!("[\n{}\n]\n", items.join(",\n"))
}

/// Writes a recording's summary and its steps as JSON into its folder.
///
/// # Errors
/// Why a file could not be written.
fn save(recording: &Recording, finished: bool) -> std::io::Result<()> {
    let folder = Path::new(&recording.folder);
    fs::write(folder.join("summary.md"), summary(recording, finished))?;
    fs::write(folder.join("steps.json"), steps_json(&recording.steps))
}

impl Recordings {
    /// Sets where recordings go when the agent names no folder.
    pub(crate) fn set_root(&self, folder: PathBuf) {
        *lock(&self.root) = Some(folder);
    }

    /// Where recordings go when the agent names no folder.
    fn root(&self) -> PathBuf {
        lock(&self.root)
            .clone()
            .unwrap_or_else(|| downloads::default_dir().with_file_name("recordings"))
    }

    /// Whether the calls of the session `session` are recorded.
    pub(crate) fn is_recording(&self, session: &str) -> bool {
        lock(&self.active).iter().any(|r| r.session == session)
    }

    /// Starts a recording of the calls of `caller`'s session in `folder`, or
    /// in a new folder under the root named by the time and the session.
    /// Says where it records.
    ///
    /// # Errors
    /// Fails when the session records already, the folder is not absolute or
    /// taken by another session, or cannot be made.
    fn start(&self, folder: Option<&Value>, caller: &Caller) -> Result<String> {
        let mut all = lock(&self.active);
        if let Some(own) = all.iter().find(|r| r.session == caller.session) {
            return Err(Error::InvalidArgument(format!(
                "A recording of this session is already under way in {}, with {} steps; stop it first.",
                own.folder,
                own.steps.len()
            )));
        }
        let named = match folder {
            None | Some(Value::Null) => None,
            Some(Value::String(text)) if Path::new(text).is_absolute() => Some(PathBuf::from(text)),
            Some(_) => {
                return Err(Error::InvalidArgument(
                    "give folder as an absolute path, or leave it out".into(),
                ));
            }
        };
        let started = now_ms();
        let chosen = named
            .unwrap_or_else(|| {
                self.root()
                    .join(folder_name(started, &caller.name, &caller.session))
            })
            .to_string_lossy()
            .into_owned();
        if all.iter().any(|other| other.folder == chosen) {
            return Err(Error::InvalidArgument(format!(
                "Another session records into {chosen}; name another folder."
            )));
        }
        fs::create_dir_all(&chosen).map_err(|error| {
            Error::Io(format!("the folder {chosen} could not be made: {error}"))
        })?;
        let recording = Recording {
            folder: chosen.clone(),
            started,
            session: caller.session.clone(),
            name: caller.name.clone(),
            ..Recording::default()
        };
        let _ = save(&recording, false);
        all.push(recording);
        Ok(chosen)
    }

    /// Stops the recording of `caller`'s session and says what it holds.
    ///
    /// # Errors
    /// Fails when the session is not recording.
    fn stop(&self, caller: &Caller) -> Result<String> {
        let recording = {
            let mut all = lock(&self.active);
            match all.iter().position(|r| r.session == caller.session) {
                Some(at) => all.remove(at),
                None => {
                    return Err(Error::NotFound(
                        "No recording of this session is under way.".into(),
                    ));
                }
            }
        };
        let _ = save(&recording, true);
        Ok(format!(
            "Recording stopped. Its files are in {}: summary.md, steps.json and one picture per step.\n\n{}",
            recording.folder,
            summary(&recording, true)
        ))
    }

    /// Says whether the session of `caller` records.
    fn status(&self, caller: &Caller) -> String {
        let all = lock(&self.active);
        match all.iter().find(|r| r.session == caller.session) {
            Some(own) => format!(
                "Recording into {}: {} steps so far.",
                own.folder,
                own.steps.len()
            ),
            None => "No recording of this session is under way.".to_string(),
        }
    }

    /// Hands out the next step number of the session `session`'s recording,
    /// with its folder; nothing when the session is not recorded.
    fn reserve(&self, session: &str) -> Option<(String, u32)> {
        let mut all = lock(&self.active);
        let recorded = all.iter_mut().find(|r| r.session == session)?;
        recorded.taken += 1;
        Some((recorded.folder.clone(), recorded.taken))
    }

    /// Adds `step` to the recording of its session, saves the files and ends
    /// the recording when it holds [`MOST_STEPS`].
    fn push(&self, step: &Step) {
        let mut all = lock(&self.active);
        let Some(at) = all.iter().position(|r| r.session == step.session) else {
            return;
        };
        all[at].steps.push(step.clone());
        if save(&all[at], false).is_err() {
            return;
        }
        if all[at].steps.len() >= MOST_STEPS {
            let done = all.remove(at);
            let _ = save(&done, true);
        }
    }
}

/// The tools of this family for the tool listing.
pub(crate) fn definitions() -> Vec<ToolDef> {
    vec![ToolDef {
        name: "record".into(),
        description: "Record what you do with the browser so it can be reviewed: `start` begins a recording of your session, after which every tool call your session makes on any tab (except record itself) is kept as a step with its arguments, the start of its answer, the page's address and a screenshot taken after it; other sessions keep recordings of their own. `stop` ends it and gives back a numbered summary of the steps. The files go in `folder` (an absolute path on the machine running the browser) or else in a new folder named by the time and your session under the recordings folder: summary.md, steps.json and one PNG per step. `status` says whether your recording is under way. Text typed into password and one-time-code fields and arguments named like passwords, tokens or secrets are kept as [redacted], and password fields are blurred in the screenshots.".into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ["start", "stop", "status"], "description": "What to do; status when omitted."},
                "folder": {"type": "string", "description": "For start: the absolute path of the folder to record into."},
            },
        }),
    }]
}

/// Runs `name` when it is the `record` tool; nothing otherwise.
pub(crate) async fn call(
    set: &ToolSet,
    caller: &Caller,
    name: &str,
    args: &Value,
) -> Option<Result<Body>> {
    if bare(name) != "record" {
        return None;
    }
    let recordings = &set.browser().shared().recordings;
    let action = match args.get("action") {
        None | Some(Value::Null) => "status",
        Some(Value::String(text)) => text.as_str(),
        Some(_) => "",
    };
    let text = match action {
        "start" => recordings.start(args.get("folder"), caller).map(|folder| {
            format!(
                "Recording into {folder}. Every tool call of this session from now on is kept with its arguments (secrets typed into secret fields and arguments named like passwords or tokens are redacted) and a screenshot taken after it, with secret fields blurred, until record with action \"stop\". Other sessions are not recorded here."
            )
        }),
        "stop" => recordings.stop(caller),
        "status" => Ok(recordings.status(caller)),
        _ => Err(Error::InvalidArgument(
            "give action as start, stop or status".into(),
        )),
    };
    Some(text.map(Body::text))
}

/// `text` with what a call typed into secret fields replaced by the redaction
/// mark; `secret` is as for [`redact_call`].
pub(crate) fn scrub(tool: &str, args: &Value, secret: &[bool], text: &str) -> String {
    let mut text = text.to_string();
    for typed in typed_secrets(tool, args, secret) {
        text = text.replace(&typed, REDACTED);
    }
    text
}

/// What a call typed into the fields that hold a secret, as text.
fn typed_secrets(tool: &str, args: &Value, secret: &[bool]) -> Vec<String> {
    let value_of = |entry: &Value| {
        ["text", "value"]
            .iter()
            .filter_map(|key| entry.get(*key).and_then(Value::as_str))
            .filter(|typed| !typed.is_empty())
            .map(str::to_string)
            .collect::<Vec<_>>()
    };
    match tool {
        "type" | "fill" if secret.first().copied().unwrap_or(false) => value_of(args),
        "fill_form" => args
            .get("fields")
            .and_then(Value::as_array)
            .map(|fields| {
                fields
                    .iter()
                    .enumerate()
                    .filter(|(at, _)| secret.get(*at).copied().unwrap_or(false))
                    .flat_map(|(_, entry)| value_of(entry))
                    .collect()
            })
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

impl ToolSet {
    /// Whether the calls of `caller`'s session are recorded.
    pub(crate) fn is_recording(&self, caller: &Caller) -> bool {
        self.browser()
            .shared()
            .recordings
            .is_recording(&caller.session)
    }

    /// Keeps a tool call as a step of the recording of the session that made
    /// it, with a screenshot of `page` after it.
    ///
    /// `page` is the page it ran on, nothing when it ran on none; the step
    /// then has no picture. `secret` says, for the tools that type, whether
    /// each field they typed into holds a secret, whose text is then not kept
    /// in the arguments or the answer. Gives the step, or nothing when the
    /// session is not recorded or the tool is `record`.
    pub(crate) async fn keep_step(
        &self,
        caller: &Caller,
        page: Option<&Page>,
        tool: &str,
        arguments: &str,
        outcome: (bool, &str),
        secret: &[bool],
    ) -> Option<Step> {
        let name = bare(tool);
        if name == "record" {
            return None;
        }
        let recordings = &self.browser().shared().recordings;
        let (folder, index) = recordings.reserve(&caller.session)?;
        let stopped = page.is_some_and(|page| {
            self.browser()
                .host()
                .is_some_and(|host| host.dialog_pending(page.id()))
        });
        let live = page.filter(|_| !stopped);
        let picture = match live {
            Some(page) => tokio::time::timeout(SHOT_TIME, page.shoot_masked())
                .await
                .ok()
                .flatten(),
            None => None,
        };
        let mut file = String::new();
        if let Some(bytes) = picture {
            let path = Path::new(&folder).join(format!("{index:03}-{name}.png"));
            if fs::write(&path, bytes).is_ok() {
                file = path.to_string_lossy().into_owned();
            }
        }
        let url = match live {
            Some(page) => page.url().await.unwrap_or_default(),
            None => String::new(),
        };
        let parsed = serde_json::from_str::<Value>(arguments);
        let kept = match &parsed {
            Ok(args) => redact_call(name, args, secret).to_string(),
            Err(_) => "(arguments that are not JSON, not kept)".to_string(),
        };
        let text = match &parsed {
            Ok(args) => scrub(name, args, secret, outcome.1),
            Err(_) => outcome.1.to_string(),
        };
        let step = Step {
            folder,
            index,
            tool: tool.to_string(),
            arguments: cut(&kept, MOST_ARGUMENTS, "…"),
            ok: outcome.0,
            text: cut(&text, MOST_ANSWER, "…"),
            at: now_ms(),
            page: page.map(|page| page.id().to_string()).unwrap_or_default(),
            url,
            picture: file,
            session: caller.session.clone(),
            session_name: caller.name.clone(),
        };
        recordings.push(&step);
        Some(step)
    }

    /// Keeps in the recording of `caller`'s session a call the embedder
    /// answered itself, such as the listing of tabs, with a picture of `page`.
    ///
    /// `page` may name no open page; the step then has no picture. Gives the
    /// step, or nothing when the session is not recorded.
    pub async fn record_external(
        &self,
        caller: &Caller,
        page: &str,
        tool: &str,
        arguments: &str,
        ok: bool,
        text: &str,
    ) -> Option<Step> {
        if !self.is_recording(caller) {
            return None;
        }
        let page = if page.is_empty() {
            None
        } else {
            self.browser().page(Some(page)).await.ok()
        };
        self.keep_step(caller, page.as_ref(), tool, arguments, (ok, text), &[])
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A time becomes the folder stamp and the clock text.
    #[test]
    fn stamps_and_clock() {
        let at = 1_795_341_845_000;
        assert_eq!(stamp(at), "2026-11-22T10-04-05");
        assert_eq!(clock(at), "10:04:05");
    }

    /// Slugs keep letters, digits and single dashes, at most 40 of them.
    #[test]
    fn slugs() {
        assert_eq!(slug("  Fix the Login! "), "fix-the-login");
        assert_eq!(slug("***"), "");
        assert!(slug(&"a".repeat(80)).len() <= 40);
        assert_eq!(slug(&format!("{} b", "a".repeat(39))), "a".repeat(39));
    }

    /// The folder joins the stamp and the non-empty parts with dashes.
    #[test]
    fn folder_names() {
        let at = 1_795_341_845_000;
        assert_eq!(folder_name(at, "", ""), "2026-11-22T10-04-05");
        assert_eq!(
            folder_name(at, "Fix Login", "s-7"),
            "2026-11-22T10-04-05-fix-login-s-7"
        );
        assert_eq!(folder_name(at, "", "abc"), "2026-11-22T10-04-05-abc");
    }

    /// The summary counts steps and names each one.
    #[test]
    fn summary_text() {
        let step = Step {
            index: 1,
            tool: "click".into(),
            arguments: "{}".into(),
            ok: true,
            text: "done  now".into(),
            at: 1_795_341_845_000,
            url: "http://x/".into(),
            picture: "/r/001-click.png".into(),
            ..Step::default()
        };
        let recording = Recording {
            started: step.at,
            name: "Agent".into(),
            steps: vec![step],
            ..Recording::default()
        };
        let text = summary(&recording, false);
        assert!(text.contains("Session: Agent"));
        assert!(text.contains("1 step, still recording."));
        assert!(text.contains(
            "1. 10:04:05 `click` {} — ok: done now (http://x/) ![step 1](001-click.png)"
        ));
        assert!(steps_json(&recording.steps).starts_with("[\n {\n  \"arguments\""));
    }

    /// Typed secrets are found per field.
    #[test]
    fn typed_secret_values() {
        let args = json!({"fields": [{"value": "a"}, {"value": "b"}]});
        assert_eq!(typed_secrets("fill_form", &args, &[false, true]), vec!["b"]);
        assert_eq!(
            typed_secrets("type", &json!({"text": "pw"}), &[true]),
            vec!["pw"]
        );
        assert!(typed_secrets("type", &json!({"text": "pw"}), &[false]).is_empty());
    }
}
