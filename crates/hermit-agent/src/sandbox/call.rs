//! The `run` tool: picks the script (given whole or a saved recipe), saves it
//! when asked, runs it with the call's settings and renders the answer.

use std::time::Duration;

use serde_json::json;

use super::recipes::{Recipes, Settings, recipe_name};
use super::script::{DEFAULT_LIMIT, MOST_LIMIT, ScriptOptions, unfence};
use super::{MAX_TOTAL, RunOptions, run};
use crate::answer::Caller;
use crate::diff::DiffMode;
use crate::error::{Error, Result};
use crate::tools::{RunArgs, ToolSet};

/// The least a script may be given to stay quiet, in milliseconds.
const LEAST_TIMEOUT_MS: u64 = 1_000;

/// What a call of `run` answers with.
pub struct Called {
    /// The text of the answer, before the response is built.
    pub text: String,
    /// Whether the answer is the JSON of the script API.
    pub json: bool,
    /// Whether the script returned and every check held; only the JSON
    /// answer fails the call.
    pub ok: bool,
}

/// The script a call runs and what to run it with.
struct Chosen {
    /// The script's source.
    script: String,
    /// The settings: the call's, or a recipe's with the call's laid over them.
    settings: Settings,
    /// The recipe's name, or empty for a script given whole.
    recipe: String,
}

/// The settings a call names.
fn call_settings(args: &RunArgs) -> Settings {
    Settings {
        base_url: args.base_url.clone(),
        human: args.human,
        limit: args.limit,
        timeout_ms: args
            .timeout_ms
            .filter(|time| time.is_finite())
            .map(|time| time.max(0.0) as u64),
        record: args.record,
    }
}

/// The script a call runs: the one given, or a recipe by name whose settings
/// the call can override.
///
/// # Errors
/// `InvalidArgument` saying why there is no script: no recipe of that name,
/// or neither `script` nor `recipe` given.
fn choose(recipes: &Recipes, args: &RunArgs) -> Result<Chosen> {
    let given = call_settings(args);
    if let Some(asked) = &args.recipe {
        let name = recipe_name(asked);
        let recipe = if name.is_empty() {
            None
        } else {
            recipes.load(&name)
        };
        let Some(recipe) = recipe else {
            let names = recipes.names();
            let shown = if names.is_empty() {
                "none".to_string()
            } else {
                names.join(", ")
            };
            return Err(Error::InvalidArgument(format!(
                "there is no recipe {asked}; saved recipes: {shown}"
            )));
        };
        return Ok(Chosen {
            script: recipe.script,
            settings: recipe.settings.overlaid(&given),
            recipe: name,
        });
    }
    match &args.script {
        Some(script) if !script.trim().is_empty() => Ok(Chosen {
            script: script.clone(),
            settings: given,
            recipe: String::new(),
        }),
        _ => Err(Error::InvalidArgument(
            "give script, the body of an async function, or recipe, the name of a saved one".into(),
        )),
    }
}

/// The folder a recording started by the run writes into, from the text the
/// recording tool said.
fn recording_folder(text: &str) -> String {
    let Some(rest) = text.strip_prefix("Recording into ") else {
        return text.to_string();
    };
    rest.find(". ")
        .map_or_else(|| text.to_string(), |end| rest[..end].to_string())
}

/// Starts a recording for `caller` unless one is under way; gives its folder
/// when this call started it.
///
/// # Errors
/// What the recording tool failed with.
async fn start_recording(set: &ToolSet, caller: &Caller) -> Result<Option<String>> {
    let status = set
        .call_as(caller, "record", json!({ "action": "status" }))
        .await?;
    if unfence(&status.text).starts_with("Recording into") {
        return Ok(None);
    }
    let started = set
        .call_as(caller, "record", json!({ "action": "start" }))
        .await?;
    Ok(Some(recording_folder(&unfence(&started.text))))
}

/// Whether the call asks for the JSON answer by what it names.
fn wants_json(args: &RunArgs) -> bool {
    match args.format.as_deref() {
        Some("json") => true,
        Some(_) => false,
        None => {
            args.recipe.is_some()
                || args.save.is_some()
                || args.base_url.is_some()
                || args.human.is_some()
                || args.limit.is_some()
                || args.record.is_some()
        }
    }
}

/// Runs the `run` tool for `caller`.
///
/// `args` holds `script` or `recipe`, `save`, `list`, `base_url`, `human`,
/// `limit`, `timeout_ms`, `record`, `tab`, `diff` and `format`. The answer is
/// the native text (`result:`, logs, final diff) unless the call or the
/// script used the script API, in which case it is JSON with `ok`, `value`,
/// `error`, `checks`, `passed`, `failed`, `logs`, `steps`, `ms`, `recipe` and
/// `recording`.
///
/// # Errors
/// `InvalidArgument` when the call itself is wrong (no script, no such
/// recipe, a recipe that cannot be saved), and what the recording tool or the
/// run fail with.
pub(crate) async fn call(set: &ToolSet, caller: &Caller, args: &RunArgs) -> Result<Called> {
    let recipes = set.recipes();
    if args.list {
        return Ok(Called {
            text: json!({ "recipes": recipes.list() }).to_string(),
            json: true,
            ok: true,
        });
    }
    let chosen = choose(recipes, args)?;
    let saving = args.save.as_deref().map(recipe_name);
    if let Some(name) = &saving {
        if name.is_empty() {
            return Err(Error::InvalidArgument(
                "give save as a name of letters, digits and dashes".into(),
            ));
        }
        recipes
            .save(name, &chosen.script, &chosen.settings)
            .map_err(|error| {
                Error::InvalidArgument(format!("the recipe could not be saved: {error}"))
            })?;
    }
    let settings = &chosen.settings;
    let limit = settings.limit.map_or(DEFAULT_LIMIT, |wanted| {
        usize::try_from(wanted.clamp(1, MOST_LIMIT as i64)).unwrap_or(DEFAULT_LIMIT)
    });
    let json_first = wants_json(args);
    let mut options = RunOptions {
        diff: if json_first {
            DiffMode::None
        } else {
            args.diff
        },
        script: ScriptOptions {
            tools: Some(set.clone()),
            caller: caller.clone(),
            tab: args.tab.clone(),
            base_url: settings.base_url.clone().unwrap_or_default(),
            limit,
            human: settings.human == Some(true),
        },
        ..RunOptions::default()
    };
    if let Some(ms) = settings.timeout_ms {
        let most = u64::try_from(MAX_TOTAL.as_millis()).unwrap_or(u64::MAX);
        options.budget = Duration::from_millis(ms.clamp(LEAST_TIMEOUT_MS, most));
    }
    let recording = if settings.record == Some(true) {
        start_recording(set, caller).await?
    } else {
        None
    };
    let result = run(set.browser(), &chosen.script, options).await;
    if recording.is_some() {
        let _ = set
            .call_as(caller, "record", json!({ "action": "stop" }))
            .await;
    }
    let mut outcome = result?;
    outcome.report.recording = recording;
    outcome.report.recipe = if chosen.recipe.is_empty() {
        saving
    } else {
        Some(chosen.recipe)
    };
    let json = json_first || outcome.report.api_used;
    let text = if json {
        outcome.render_json()
    } else {
        outcome.render_capped(set.store())
    };
    Ok(Called {
        text,
        json,
        ok: outcome.ok(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The folder is what the recording tool names between the prefix and the first full stop and space.
    #[test]
    fn recording_folder_is_parsed() {
        assert_eq!(
            recording_folder("Recording into /a/b. Stop it with record."),
            "/a/b"
        );
        assert_eq!(recording_folder("other"), "other");
    }

    /// Neither a script nor a recipe is an error naming both.
    #[test]
    fn a_call_needs_a_script_or_a_recipe() {
        let args = RunArgs::default();
        let error = choose(&Recipes::new(None), &args).err().unwrap();
        assert!(error.to_string().contains("give script"));
    }

    /// A recipe's settings are kept under the call's own.
    #[test]
    fn a_recipe_runs_with_its_settings() {
        let recipes = Recipes::new(None);
        let kept = Settings {
            limit: Some(2),
            human: Some(true),
            ..Settings::default()
        };
        recipes.save("shop", "return 1", &kept).unwrap();
        let args = RunArgs {
            recipe: Some("Shop".into()),
            limit: Some(6),
            ..RunArgs::default()
        };
        let chosen = choose(&recipes, &args).unwrap();
        assert_eq!(chosen.script, "return 1");
        assert_eq!(
            (chosen.settings.limit, chosen.settings.human),
            (Some(6), Some(true))
        );
        let missing = RunArgs {
            recipe: Some("nope".into()),
            ..RunArgs::default()
        };
        assert!(
            choose(&recipes, &missing)
                .err()
                .unwrap()
                .to_string()
                .contains("saved recipes: shop")
        );
    }
}
