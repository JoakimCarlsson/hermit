//! Well-known directories of hermit, all below the user's cache directory.

use std::path::{Path, PathBuf};

/// Environment variable that overrides the hermit cache directory.
pub const CACHE_ENV: &str = "HERMIT_CACHE_DIR";

/// Returns the hermit cache root: `$HERMIT_CACHE_DIR` or `~/.cache/hermit`.
///
/// Falls back to `./.hermit-cache` when neither the override nor a home
/// directory is known.
#[must_use]
pub fn cache_root() -> PathBuf {
    if let Some(dir) = std::env::var_os(CACHE_ENV) {
        return PathBuf::from(dir);
    }
    match std::env::home_dir() {
        Some(home) => home.join(".cache").join("hermit"),
        None => PathBuf::from(".hermit-cache"),
    }
}

/// Returns the profile directory used when none is given.
#[must_use]
pub fn default_profile() -> PathBuf {
    cache_root().join("profiles").join("default")
}

/// Finds the directory of the loaded `libcef.so` in the text of `/proc/self/maps`.
///
/// The CEF resources (`resources.pak`, `icudtl.dat`, `locales/`) sit next to it.
#[must_use]
pub fn libcef_dir_from_maps(maps: &str) -> Option<PathBuf> {
    maps.lines().find_map(|line| {
        let path = line.split_whitespace().nth(5)?;
        let path = Path::new(path);
        if path.file_name()? == "libcef.so" {
            path.parent().map(Path::to_path_buf)
        } else {
            None
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The default profile lives below the cache root.
    #[test]
    fn default_profile_is_below_cache_root() {
        assert!(default_profile().starts_with(cache_root()));
        assert!(default_profile().ends_with(Path::new("profiles").join("default")));
    }

    /// The libcef directory is read from a maps line.
    #[test]
    fn libcef_dir_is_found_in_maps() {
        let maps = "7f00-7f10 r-xp 00000000 00:00 12 /usr/lib/libc.so.6\n\
                    7f20-7f30 r--p 00000000 00:00 13 /home/u/.cache/hermit/cef/158.0.7/cef_linux_x86_64/libcef.so\n";
        assert_eq!(
            libcef_dir_from_maps(maps),
            Some(PathBuf::from(
                "/home/u/.cache/hermit/cef/158.0.7/cef_linux_x86_64"
            ))
        );
        assert_eq!(
            libcef_dir_from_maps("7f00-7f10 r-xp 0 0:0 0 /x/libz.so"),
            None
        );
    }
}
