//! The filter lists the blocker uses and where they are cached.
//!
//! The list texts are never part of this repository: EasyList and EasyPrivacy
//! are GPLv3 / CC BY-SA and the uBlock Origin lists are GPLv3. They are
//! downloaded at run time into `~/.cache/hermit/adblock/` (see
//! `docs/privacy.md`).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::paths;

/// A list that is downloaded by default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListSpec {
    /// Stable short name, also the cache file stem.
    pub id: &'static str,
    /// HTTPS address the list is downloaded from.
    pub url: &'static str,
}

/// The lists used unless `--adblock-list` names others.
pub const DEFAULT_LISTS: &[ListSpec] = &[
    ListSpec {
        id: "easylist",
        url: "https://easylist.to/easylist/easylist.txt",
    },
    ListSpec {
        id: "easyprivacy",
        url: "https://easylist.to/easylist/easyprivacy.txt",
    },
    ListSpec {
        id: "ublock-filters",
        url: "https://ublockorigin.github.io/uAssets/filters/filters.txt",
    },
    ListSpec {
        id: "ublock-unbreak",
        url: "https://ublockorigin.github.io/uAssets/filters/unbreak.txt",
    },
];

/// A cached list is refreshed once it is older than this.
pub const REFRESH_AFTER: Duration = Duration::from_secs(4 * 24 * 60 * 60);

/// How long to wait before looking again for lists that need a refresh.
pub const RECHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);

/// How long to wait before retrying after a failed download.
pub const RETRY_AFTER: Duration = Duration::from_secs(60 * 60);

/// A downloaded list smaller than this is rejected as not being a list.
pub const MIN_LIST_BYTES: usize = 1024;

/// A downloaded list larger than this is rejected.
pub const MAX_LIST_BYTES: usize = 64 * 1024 * 1024;

/// Version tag stored in the cache fingerprint, so a new engine format never
/// reads an old compiled cache.
pub const ENGINE_FORMAT: &str = "adblock-0.13";

/// Returns the directory that holds the cached lists and the compiled engine.
#[must_use]
pub fn cache_dir() -> PathBuf {
    paths::cache_root().join("adblock")
}

/// Returns the cache file of a list below `dir`.
#[must_use]
pub fn list_path(dir: &Path, spec: &ListSpec) -> PathBuf {
    dir.join(format!("{}.txt", spec.id))
}

/// Returns the compiled engine cache file below `dir`.
#[must_use]
pub fn engine_path(dir: &Path) -> PathBuf {
    dir.join("engine.dat")
}

/// Returns the fingerprint file of the compiled engine below `dir`.
#[must_use]
pub fn fingerprint_path(dir: &Path) -> PathBuf {
    dir.join("engine.fingerprint")
}

/// Reports whether a file modified at `modified` is due for a refresh at `now`.
///
/// A modification time in the future counts as fresh.
#[must_use]
pub fn is_stale(modified: SystemTime, now: SystemTime) -> bool {
    now.duration_since(modified)
        .is_ok_and(|age| age > REFRESH_AFTER)
}

/// Returns the default lists below `dir` that are missing or stale at `now`.
#[must_use]
pub fn stale_lists(dir: &Path, now: SystemTime) -> Vec<ListSpec> {
    DEFAULT_LISTS
        .iter()
        .filter(|spec| {
            fs::metadata(list_path(dir, spec))
                .and_then(|meta| meta.modified())
                .map_or(true, |modified| is_stale(modified, now))
        })
        .copied()
        .collect()
}

/// Returns a fingerprint of the cached lists: their names, sizes and
/// modification times, plus [`ENGINE_FORMAT`]. `None` when no list is cached.
#[must_use]
pub fn fingerprint(dir: &Path) -> Option<String> {
    let mut parts = vec![ENGINE_FORMAT.to_string()];
    for spec in DEFAULT_LISTS {
        let Ok(meta) = fs::metadata(list_path(dir, spec)) else {
            continue;
        };
        let seconds = meta
            .modified()
            .ok()
            .and_then(|time| time.duration_since(SystemTime::UNIX_EPOCH).ok())
            .map_or(0, |age| age.as_secs());
        parts.push(format!("{}:{}:{seconds}", spec.id, meta.len()));
    }
    (parts.len() > 1).then(|| parts.join("\n"))
}

/// Checks that downloaded bytes look like a filter list and not an error page.
///
/// # Errors
///
/// Returns the reason as text when the body is too small, too large, not
/// UTF-8 or HTML.
pub fn validate_download(body: &[u8]) -> Result<(), String> {
    if body.len() < MIN_LIST_BYTES {
        return Err(format!("only {} bytes", body.len()));
    }
    if body.len() > MAX_LIST_BYTES {
        return Err(format!("{} bytes is too large", body.len()));
    }
    let head = String::from_utf8_lossy(&body[..body.len().min(512)]).to_ascii_lowercase();
    if head.contains("<html") || head.contains("<!doctype") {
        return Err("the answer is an HTML page".into());
    }
    if std::str::from_utf8(body).is_err() {
        return Err("not UTF-8 text".into());
    }
    Ok(())
}

/// Writes `bytes` to `path` through a temporary file in the same directory,
/// so readers never see a half-written file.
///
/// # Errors
///
/// Returns the I/O error when the directory, the temporary file or the rename fails.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(dir)?;
    let name = path
        .file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
    let temporary = dir.join(format!(".{name}.{}.part", std::process::id()));
    fs::write(&temporary, bytes)?;
    fs::rename(&temporary, path).inspect_err(|_| {
        let _ = fs::remove_file(&temporary);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Creates an empty scratch directory below the build output.
    fn scratch(name: &str) -> PathBuf {
        let home = std::env::var_os("HOME").expect("HOME is set");
        let dir = Path::new(&home)
            .join(".cache/scratch/hermit")
            .join(format!("lists-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Files older than the refresh age are stale, younger and future ones are not.
    #[test]
    fn staleness_follows_the_age() {
        let now = SystemTime::now();
        assert!(!is_stale(now, now));
        assert!(!is_stale(now - Duration::from_secs(3 * 24 * 3600), now));
        assert!(is_stale(now - Duration::from_secs(5 * 24 * 3600), now));
        assert!(!is_stale(now + Duration::from_secs(3600), now));
    }

    /// A cache directory without lists reports every default list as stale
    /// and has no fingerprint; fresh files change both.
    #[test]
    fn missing_lists_are_stale() {
        let dir = scratch("stale");
        assert_eq!(
            stale_lists(&dir, SystemTime::now()).len(),
            DEFAULT_LISTS.len()
        );
        assert_eq!(fingerprint(&dir), None);
        fs::write(list_path(&dir, &DEFAULT_LISTS[0]), "||ads.test^\n").unwrap();
        assert_eq!(
            stale_lists(&dir, SystemTime::now()).len(),
            DEFAULT_LISTS.len() - 1
        );
        let print = fingerprint(&dir).unwrap();
        assert!(print.contains("easylist:"));
        assert!(print.starts_with(ENGINE_FORMAT));
        let _ = fs::remove_dir_all(&dir);
    }

    /// Downloads that are not lists are rejected.
    #[test]
    fn bad_downloads_are_rejected() {
        assert!(validate_download(b"tiny").is_err());
        let html = format!("<!DOCTYPE html><html>{}", "x".repeat(2000));
        assert!(validate_download(html.as_bytes()).is_err());
        let list = format!("[Adblock Plus 2.0]\n{}", "||ads.test^\n".repeat(200));
        assert!(validate_download(list.as_bytes()).is_ok());
        let mut binary = list.into_bytes();
        binary.push(0xff);
        assert!(validate_download(&binary).is_err());
    }

    /// An atomic write replaces the file and leaves no temporary behind.
    #[test]
    fn atomic_write_replaces_the_file() {
        let dir = scratch("atomic");
        let path = dir.join("x.txt");
        write_atomic(&path, b"one").unwrap();
        write_atomic(&path, b"two").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"two");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        let _ = fs::remove_dir_all(&dir);
    }
}
