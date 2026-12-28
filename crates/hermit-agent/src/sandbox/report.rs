//! What a script run reports besides its value: the checks it made, its steps
//! and the recipe and recording of the call, and the JSON answer built of them.

use serde_json::{Value, json};

use super::RunOutcome;

/// The most characters of the JSON answer.
const MOST_ANSWER: usize = 20_000;

/// How many of the last log lines a cut answer keeps.
const KEPT_LOGS: usize = 20;

/// A check the script made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Check {
    /// What was checked.
    pub name: String,
    /// Whether it held.
    pub ok: bool,
    /// What the script said of it.
    pub detail: String,
}

/// The script API's account of a run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// The checks made, in order.
    pub checks: Vec<Check>,
    /// How many browser steps ran.
    pub steps: u64,
    /// Whether the script used a call only the script API has, which makes
    /// the JSON answer the natural one.
    pub api_used: bool,
    /// The name of the recipe the run came from or was saved as.
    pub recipe: Option<String>,
    /// The folder of the recording the run made, when it started one.
    pub recording: Option<String>,
    /// What happened to popups during the run.
    pub popups: Vec<String>,
}

impl Report {
    /// How many checks did not hold.
    #[must_use]
    pub fn failed(&self) -> usize {
        self.checks.iter().filter(|check| !check.ok).count()
    }

    /// How many checks held.
    #[must_use]
    pub fn passed(&self) -> usize {
        self.checks.len() - self.failed()
    }
}

/// The answer as text: cut when longer than the most, keeping the end of the
/// logs and dropping the value.
#[must_use]
pub fn shape_answer(answer: &Value) -> String {
    let text = answer.to_string();
    let length = text.chars().count();
    if length <= MOST_ANSWER {
        return text;
    }
    let mut cut = answer.clone();
    cut["value"] = json!(format!("[the value was cut: {length} characters]"));
    if let Some(logs) = answer.get("logs").and_then(Value::as_array) {
        let skip = logs.len().saturating_sub(KEPT_LOGS);
        cut["logs"] = Value::Array(logs.iter().skip(skip).cloned().collect());
    }
    cut.to_string()
}

impl RunOutcome {
    /// Whether the script returned and every check held.
    #[must_use]
    pub fn ok(&self) -> bool {
        self.error.is_none() && self.report.failed() == 0
    }

    /// The JSON answer: `ok`, `value`, `error`, `checks`, `passed`, `failed`,
    /// `logs`, `steps`, `ms`, `recipe` and `recording`, and `popups` when any
    /// opened or closed, as text cut to a size an agent can read.
    #[must_use]
    pub fn render_json(&self) -> String {
        let checks: Vec<Value> = self
            .report
            .checks
            .iter()
            .map(|check| json!({ "name": check.name, "ok": check.ok, "detail": check.detail }))
            .collect();
        let mut answer = json!({
            "ok": self.ok(),
            "value": self.value.clone().unwrap_or(Value::Null),
            "error": self.error,
            "checks": checks,
            "passed": self.report.passed(),
            "failed": self.report.failed(),
            "logs": self.logs,
            "steps": self.report.steps,
            "ms": self.elapsed_ms,
            "recipe": self.report.recipe,
            "recording": self.report.recording,
        });
        if !self.report.popups.is_empty() {
            answer["popups"] = json!(self.report.popups);
        }
        shape_answer(&answer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An answer under the most is kept whole.
    #[test]
    fn short_answers_stay_whole() {
        let answer = json!({ "ok": true, "value": 1, "logs": [] });
        assert_eq!(shape_answer(&answer), answer.to_string());
    }

    /// An answer over the most loses its value and keeps the last twenty log lines.
    #[test]
    fn long_answers_are_cut() {
        let logs: Vec<String> = (0..30).map(|n| format!("line {n}")).collect();
        let answer = json!({ "ok": true, "value": "x".repeat(MOST_ANSWER), "logs": logs });
        let cut: Value = serde_json::from_str(&shape_answer(&answer)).unwrap();
        assert!(
            cut["value"]
                .as_str()
                .unwrap()
                .starts_with("[the value was cut")
        );
        assert_eq!(cut["logs"].as_array().unwrap().len(), KEPT_LOGS);
        assert_eq!(cut["logs"][0], "line 10");
    }

    /// A failed check makes the run not ok and is counted.
    #[test]
    fn failed_checks_fail_the_run() {
        let outcome = RunOutcome {
            value: Some(json!(1)),
            logs: Vec::new(),
            error: None,
            outcome: None,
            elapsed_ms: 3,
            report: Report {
                checks: vec![
                    Check {
                        name: "a".into(),
                        ok: true,
                        detail: String::new(),
                    },
                    Check {
                        name: "b".into(),
                        ok: false,
                        detail: "no".into(),
                    },
                ],
                ..Report::default()
            },
        };
        assert!(!outcome.ok());
        let answer: Value = serde_json::from_str(&outcome.render_json()).unwrap();
        assert_eq!(
            (answer["passed"].as_u64(), answer["failed"].as_u64()),
            (Some(1), Some(1))
        );
        assert_eq!(answer["ok"], false);
    }
}
