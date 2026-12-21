//! macOS specifics of the helper: loading the CEF framework from the app
//! bundle and the `NSApplication` subclass Chromium expects.
//!
//! The helper runs as `hermit.app/Contents/MacOS/hermit`, with the framework in
//! `hermit.app/Contents/Frameworks/` and the CEF subprocesses as
//! `hermit Helper*.app` bundles next to it; `make bundle` builds that layout.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use cef::library_loader::LibraryLoader;
use objc2::msg_send;
use objc2::runtime::{AnyClass, AnyObject, AnyProtocol, Bool, ClassBuilder, Sel};
use objc2::sel;

/// Directory name of the CEF framework inside a bundle's `Frameworks`.
const FRAMEWORK_DIR: &str = "Chromium Embedded Framework.framework";

/// Prefix of the executable name of every CEF subprocess bundle.
const HELPER_PREFIX: &str = "hermit Helper";

/// Whether the application is inside `sendEvent:`, as Chromium asks through
/// `isHandlingSendEvent`.
static HANDLING_SEND_EVENT: AtomicBool = AtomicBool::new(false);

/// Returns whether `exe` is one of the CEF subprocess executables.
fn is_subprocess_executable(exe: &Path) -> bool {
    exe.file_name()
        .is_some_and(|name| name.to_string_lossy().starts_with(HELPER_PREFIX))
}

/// Returns where the framework is expected for the executable `exe`.
///
/// The main executable finds it in `Contents/Frameworks` of its own bundle; a
/// subprocess bundle sits inside that `Frameworks` directory, three levels up
/// from its executable.
fn framework_dir(exe: &Path, subprocess: bool) -> Option<PathBuf> {
    let relative = if subprocess {
        "../../.."
    } else {
        "../Frameworks"
    };
    Some(exe.parent()?.join(relative).join(FRAMEWORK_DIR))
}

/// Where the parts of the helper's app bundle are.
#[derive(Debug, PartialEq, Eq)]
pub struct BundleLayout {
    /// The `hermit.app` directory.
    pub bundle: PathBuf,
    /// The CEF framework directory in `Contents/Frameworks`.
    pub framework: PathBuf,
    /// The executable of `hermit Helper.app`, from which CEF derives the
    /// GPU, renderer, plugin and alerts helpers.
    pub subprocess: PathBuf,
}

impl BundleLayout {
    /// Returns the layout of the bundle whose main executable is `exe`
    /// (`hermit.app/Contents/MacOS/hermit`), or `None` when `exe` does not sit
    /// in a bundle.
    pub fn of(exe: &Path) -> Option<Self> {
        let contents = exe.parent()?.parent()?;
        let bundle = contents.parent()?.to_path_buf();
        let frameworks = contents.join("Frameworks");
        Some(Self {
            bundle,
            framework: frameworks.join(FRAMEWORK_DIR),
            subprocess: frameworks
                .join(format!("{HELPER_PREFIX}.app"))
                .join("Contents")
                .join("MacOS")
                .join(HELPER_PREFIX),
        })
    }
}

/// Loads the CEF framework; every CEF call must come after this.
///
/// Returns the loader, which unloads the framework when dropped, or `None`
/// after printing why the framework could not be loaded.
pub fn load_framework() -> Option<LibraryLoader> {
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(error) => {
            eprintln!("hermit: cannot find the executable: {error}");
            return None;
        }
    };
    let subprocess = is_subprocess_executable(&exe);
    if !framework_dir(&exe, subprocess).is_some_and(|dir| dir.exists()) {
        eprintln!(
            "hermit: no {FRAMEWORK_DIR} next to {}; run hermit from its app bundle (make bundle)",
            exe.display()
        );
        return None;
    }
    let loader = LibraryLoader::new(&exe, subprocess);
    if loader.load() {
        Some(loader)
    } else {
        eprintln!("hermit: cannot load the CEF framework");
        None
    }
}

/// `isHandlingSendEvent` of `CrAppProtocol`.
extern "C-unwind" fn is_handling_send_event(_this: &AnyObject, _cmd: Sel) -> Bool {
    Bool::new(HANDLING_SEND_EVENT.load(Ordering::SeqCst))
}

/// `setHandlingSendEvent:` of `CrAppControlProtocol`.
extern "C-unwind" fn set_handling_send_event(_this: &AnyObject, _cmd: Sel, handling: Bool) {
    HANDLING_SEND_EVENT.store(handling.as_bool(), Ordering::SeqCst);
}

/// `sendEvent:` override: marks the event as being handled around the
/// `NSApplication` implementation.
extern "C-unwind" fn send_event(this: &AnyObject, _cmd: Sel, event: *mut AnyObject) {
    let previous = HANDLING_SEND_EVENT.swap(true, Ordering::SeqCst);
    if let Some(superclass) = AnyClass::get(c"NSApplication") {
        let _: () = unsafe { msg_send![super(this, superclass), sendEvent: event] };
    }
    HANDLING_SEND_EVENT.store(previous, Ordering::SeqCst);
}

/// Makes `NSApp` an instance of `HermitApplication`, an `NSApplication`
/// subclass that conforms to `CefAppProtocol`, as CEF requires of the browser
/// process. Call once, before CEF initialises.
pub fn init_application() {
    let Some(superclass) = AnyClass::get(c"NSApplication") else {
        eprintln!("hermit: AppKit is not loaded");
        return;
    };
    let Some(mut builder) = ClassBuilder::new(c"HermitApplication", superclass) else {
        return;
    };
    unsafe {
        builder.add_method(
            sel!(isHandlingSendEvent),
            is_handling_send_event as extern "C-unwind" fn(_, _) -> _,
        );
        builder.add_method(
            sel!(setHandlingSendEvent:),
            set_handling_send_event as extern "C-unwind" fn(_, _, _),
        );
        builder.add_method(
            sel!(sendEvent:),
            send_event as extern "C-unwind" fn(_, _, _),
        );
    }
    for name in [c"CrAppProtocol", c"CrAppControlProtocol", c"CefAppProtocol"] {
        if let Some(protocol) = AnyProtocol::get(name) {
            builder.add_protocol(protocol);
        }
    }
    let class = builder.register();
    let _: *mut AnyObject = unsafe { msg_send![class, sharedApplication] };
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Subprocess executables are told apart from the main one by name.
    #[test]
    fn subprocess_executables_are_recognised() {
        let main = Path::new("/a/hermit.app/Contents/MacOS/hermit");
        let gpu = Path::new(
            "/a/hermit.app/Contents/Frameworks/hermit Helper (GPU).app/Contents/MacOS/hermit Helper (GPU)",
        );
        assert!(!is_subprocess_executable(main));
        assert!(is_subprocess_executable(gpu));
        assert_eq!(
            framework_dir(main, false),
            Some(PathBuf::from(
                "/a/hermit.app/Contents/MacOS/../Frameworks/Chromium Embedded Framework.framework"
            ))
        );
    }

    /// The layout names the bundle, the framework and the base helper.
    #[test]
    fn bundle_layout_follows_the_main_executable() {
        let layout = BundleLayout::of(Path::new("/a/hermit.app/Contents/MacOS/hermit")).unwrap();
        assert_eq!(layout.bundle, PathBuf::from("/a/hermit.app"));
        assert_eq!(
            layout.framework,
            PathBuf::from(
                "/a/hermit.app/Contents/Frameworks/Chromium Embedded Framework.framework"
            )
        );
        assert_eq!(
            layout.subprocess,
            PathBuf::from(
                "/a/hermit.app/Contents/Frameworks/hermit Helper.app/Contents/MacOS/hermit Helper"
            )
        );
    }
}
