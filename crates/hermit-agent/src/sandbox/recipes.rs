//! Saved scripts of the `run` tool: recipes kept by name, in a folder when the
//! tool set has one and in memory otherwise.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::cdp::lock;

/// The longest a saved recipe's name may be, in characters.
const MOST_NAME: usize = 60;

/// The settings of a run that a recipe keeps and a call may override.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    /// The address relative addresses are taken from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// Whether clicks are made the way a person makes them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub human: Option<bool>,
    /// How many pages of new contexts may be open at once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<i64>,
    /// How long the script may stay quiet, in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// Whether the run records its steps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record: Option<bool>,
}

impl Settings {
    /// These settings with every one `over` names replacing the one here.
    #[must_use]
    pub fn overlaid(mut self, over: &Settings) -> Settings {
        if over.base_url.is_some() {
            self.base_url.clone_from(&over.base_url);
        }
        self.human = over.human.or(self.human);
        self.limit = over.limit.or(self.limit);
        self.timeout_ms = over.timeout_ms.or(self.timeout_ms);
        self.record = over.record.or(self.record);
        self
    }
}

/// A saved script with the settings it runs with.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Recipe {
    /// The name it is kept under.
    pub name: String,
    /// The script's source.
    pub script: String,
    /// When it was saved, in milliseconds since the epoch.
    #[serde(default)]
    pub saved: u64,
    /// The settings it runs with.
    #[serde(flatten)]
    pub settings: Settings,
}

/// The name a recipe is kept under: lower case letters, digits and dashes.
///
/// Runs of other characters become one dash, dashes at either end are dropped
/// and at most 60 characters are kept. The result is empty when nothing of the
/// name is left.
#[must_use]
pub fn recipe_name(name: &str) -> String {
    let mut made = String::new();
    let mut dash = false;
    for letter in name.to_lowercase().chars() {
        if letter.is_ascii_lowercase() || letter.is_ascii_digit() {
            if dash && !made.is_empty() {
                made.push('-');
            }
            dash = false;
            made.push(letter);
        } else {
            dash = true;
        }
    }
    made.chars().take(MOST_NAME).collect()
}

/// The first line of a script, cut to 120 characters, as the list shows it.
fn first_line(script: &str) -> String {
    script
        .trim()
        .lines()
        .next()
        .unwrap_or("")
        .chars()
        .take(120)
        .collect()
}

/// Where recipes are kept.
#[derive(Debug, Default)]
pub struct Recipes {
    /// The folder of one `.json` file per recipe, or `None` for memory only.
    dir: Option<PathBuf>,
    /// The recipes kept in memory, by name.
    memory: Mutex<BTreeMap<String, Recipe>>,
}

impl Recipes {
    /// Recipes kept in `dir`, or in memory when there is none.
    #[must_use]
    pub fn new(dir: Option<PathBuf>) -> Recipes {
        Recipes {
            dir,
            memory: Mutex::new(BTreeMap::new()),
        }
    }

    /// The file of the recipe `name`, when there is a folder.
    fn file(&self, name: &str) -> Option<PathBuf> {
        self.dir
            .as_ref()
            .map(|dir| dir.join(format!("{name}.json")))
    }

    /// The saved recipe `name`: nothing when there is none or it holds no script.
    #[must_use]
    pub fn load(&self, name: &str) -> Option<Recipe> {
        let Some(file) = self.file(name) else {
            return lock(&self.memory).get(name).cloned();
        };
        let text = std::fs::read_to_string(file).ok()?;
        let recipe: Recipe = serde_json::from_str(&text).ok()?;
        (!recipe.script.is_empty()).then_some(recipe)
    }

    /// Saves `script` with `settings` as the recipe `name`, replacing one of
    /// the same name.
    ///
    /// # Errors
    /// The text of the failure when the folder or the file cannot be written.
    pub fn save(&self, name: &str, script: &str, settings: &Settings) -> Result<(), String> {
        let saved = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| u64::try_from(since.as_millis()).unwrap_or(0));
        let recipe = Recipe {
            name: name.to_string(),
            script: script.to_string(),
            saved,
            settings: settings.clone(),
        };
        let Some(file) = self.file(name) else {
            lock(&self.memory).insert(name.to_string(), recipe);
            return Ok(());
        };
        if let Some(folder) = file.parent() {
            std::fs::create_dir_all(folder).map_err(|error| error.to_string())?;
        }
        let text = serde_json::to_string_pretty(&recipe).map_err(|error| error.to_string())?;
        std::fs::write(file, text).map_err(|error| error.to_string())
    }

    /// Every saved recipe, newest first.
    fn all(&self) -> Vec<Recipe> {
        let mut found: Vec<Recipe> = match &self.dir {
            None => lock(&self.memory).values().cloned().collect(),
            Some(dir) => std::fs::read_dir(dir)
                .map(|entries| {
                    entries
                        .flatten()
                        .filter_map(|entry| {
                            let file = entry.file_name().to_string_lossy().into_owned();
                            self.load(file.strip_suffix(".json")?)
                        })
                        .collect()
                })
                .unwrap_or_default(),
        };
        found.sort_by_key(|recipe| std::cmp::Reverse(recipe.saved));
        found
    }

    /// The saved recipes, newest first, each as `{ name, saved, first }`.
    #[must_use]
    pub fn list(&self) -> Vec<Value> {
        self.all()
            .iter()
            .map(|recipe| {
                json!({
                    "name": recipe.name,
                    "saved": recipe.saved,
                    "first": first_line(&recipe.script),
                })
            })
            .collect()
    }

    /// The names of the saved recipes, newest first.
    #[must_use]
    pub fn names(&self) -> Vec<String> {
        self.all().into_iter().map(|recipe| recipe.name).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Names are made of lower case letters, digits and single dashes, and cut to 60 characters.
    #[test]
    fn recipe_names_are_made_safe() {
        assert_eq!(recipe_name("  Log In: Shop!! "), "log-in-shop");
        assert_eq!(recipe_name("a/b"), "a-b");
        assert_eq!(recipe_name("---"), "");
        assert_eq!(recipe_name(&"x".repeat(100)).chars().count(), 60);
    }

    /// A call's settings replace a recipe's where it names them.
    #[test]
    fn settings_are_overlaid() {
        let saved = Settings {
            base_url: Some("http://a".into()),
            limit: Some(2),
            ..Settings::default()
        };
        let call = Settings {
            limit: Some(5),
            human: Some(true),
            ..Settings::default()
        };
        let both = saved.overlaid(&call);
        assert_eq!(both.base_url.as_deref(), Some("http://a"));
        assert_eq!(both.limit, Some(5));
        assert_eq!(both.human, Some(true));
    }

    /// A recipe saved in memory is loaded and listed again.
    #[test]
    fn memory_recipes_round_trip() {
        let recipes = Recipes::new(None);
        recipes
            .save(
                "shop",
                "await page.goto('/')\nreturn 1",
                &Settings::default(),
            )
            .unwrap();
        assert_eq!(recipes.load("shop").unwrap().script.lines().count(), 2);
        assert_eq!(recipes.names(), ["shop"]);
        assert_eq!(recipes.list()[0]["first"], "await page.goto('/')");
        assert!(recipes.load("other").is_none());
    }
}
