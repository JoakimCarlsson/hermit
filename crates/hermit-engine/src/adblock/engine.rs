//! Compiling, caching and loading the filter engine (Brave's `adblock` crate).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use adblock::Engine;
use adblock::lists::{FilterSet, ParseOptions};

use super::lists::{self, DEFAULT_LISTS};

/// Compiles list texts into one engine.
#[must_use]
pub fn compile(texts: impl IntoIterator<Item = String>) -> Engine {
    let mut set = FilterSet::new(false);
    for text in texts {
        set.add_filter_list(text, ParseOptions::default());
    }
    Engine::new_with_filter_set(set)
}

/// Compiles the lists in `files`, in order.
///
/// # Errors
///
/// Returns the I/O error of the first file that cannot be read as text.
pub fn compile_files(files: &[PathBuf]) -> io::Result<Engine> {
    let mut texts = Vec::with_capacity(files.len());
    for file in files {
        texts.push(fs::read_to_string(file).map_err(|error| {
            io::Error::new(error.kind(), format!("{}: {error}", file.display()))
        })?);
    }
    Ok(compile(texts))
}

/// Compiles the default lists that are cached in `dir`; `None` when none is.
#[must_use]
pub fn compile_cached_lists(dir: &Path) -> Option<Engine> {
    let texts: Vec<String> = DEFAULT_LISTS
        .iter()
        .filter_map(|spec| fs::read_to_string(lists::list_path(dir, spec)).ok())
        .collect();
    (!texts.is_empty()).then(|| compile(texts))
}

/// Loads the compiled engine cache of `dir` when it matches the cached lists.
///
/// Returns `None` when the cache is missing, was built from other list files
/// or by another format version, or is corrupt.
#[must_use]
pub fn load_compiled(dir: &Path) -> Option<Engine> {
    let stored = fs::read_to_string(lists::fingerprint_path(dir)).ok()?;
    if lists::fingerprint(dir)? != stored {
        return None;
    }
    let bytes = fs::read(lists::engine_path(dir)).ok()?;
    let mut engine = Engine::default();
    engine.deserialize(&bytes).ok()?;
    Some(engine)
}

/// Compiles the cached lists of `dir`, stores the compiled engine next to
/// them and returns it; `None` when no list is cached.
///
/// The fingerprint is taken before the lists are read, so a list that changes
/// meanwhile only makes the next start rebuild.
#[must_use]
pub fn rebuild_compiled(dir: &Path) -> Option<Engine> {
    let print = lists::fingerprint(dir)?;
    let engine = compile_cached_lists(dir)?;
    let stored = lists::write_atomic(&lists::engine_path(dir), &engine.serialize())
        .and_then(|()| lists::write_atomic(&lists::fingerprint_path(dir), print.as_bytes()));
    if let Err(error) = stored {
        eprintln!("hermit: adblock: cannot store the compiled engine: {error}");
    }
    Some(engine)
}

#[cfg(test)]
mod tests {
    use super::*;
    use adblock::request::Request;

    /// Returns an empty scratch directory below `~/.cache/scratch/hermit`.
    fn scratch(name: &str) -> PathBuf {
        let home = std::env::var_os("HOME").expect("HOME is set");
        let dir = Path::new(&home)
            .join(".cache/scratch/hermit")
            .join(format!("engine-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Reports whether the engine blocks a third-party script from `ads.test`.
    fn blocks_ads(engine: &Engine) -> bool {
        let request = Request::new(
            "https://ads.test/a.js",
            "https://page.test/",
            "script",
            "get",
        )
        .unwrap();
        engine.check_network_request(&request).should_block()
    }

    /// A compiled engine blocks, honours exceptions, and survives the cache.
    #[test]
    fn engine_blocks_and_round_trips_through_the_cache() {
        let dir = scratch("roundtrip");
        let text = format!(
            "[Adblock Plus 2.0]\n||ads.test^$third-party\n@@||ads.test/ok.js\n{}",
            "! padding line to look like a list\n".repeat(60)
        );
        fs::write(lists::list_path(&dir, &DEFAULT_LISTS[0]), &text).unwrap();
        assert!(load_compiled(&dir).is_none());
        let engine = rebuild_compiled(&dir).unwrap();
        assert!(blocks_ads(&engine));
        let exception = Request::new(
            "https://ads.test/ok.js",
            "https://page.test/",
            "script",
            "get",
        )
        .unwrap();
        assert!(!engine.check_network_request(&exception).should_block());
        let loaded = load_compiled(&dir).expect("cache loads");
        assert!(blocks_ads(&loaded));
        fs::write(lists::list_path(&dir, &DEFAULT_LISTS[1]), &text).unwrap();
        assert!(load_compiled(&dir).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    /// First-party requests are not blocked by a `$third-party` rule.
    #[test]
    fn first_party_is_not_blocked() {
        let engine = compile(["||ads.test^$third-party\n".to_string()]);
        let request = Request::new(
            "https://ads.test/a.js",
            "https://ads.test/",
            "script",
            "get",
        )
        .unwrap();
        assert!(!engine.check_network_request(&request).should_block());
    }
}
