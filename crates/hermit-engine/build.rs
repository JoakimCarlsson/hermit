//! Build script: lets the `hermit` helper find libcef.so at run time on Linux,
//! and tells dependent crates where the CEF runtime is.
//!
//! The cef-dll-sys build script publishes the directory holding the CEF runtime
//! as `DEP_CEF_DLL_WRAPPER_CEF_DIR`. On Linux that directory (inside
//! `~/.cache/hermit`) and `$ORIGIN` are baked into the executables of this
//! package as rpath entries, so running `build/debug/hermit` needs no
//! `LD_LIBRARY_PATH`. Link arguments do not reach dependent crates, so the same
//! directory is also published as the build metadata `cef_dir`, which a
//! dependent crate's own build script reads as `DEP_HERMIT_ENGINE_CEF_DIR` to
//! emit the same rpath arguments. Windows finds `libcef.dll` next to the
//! executable and macOS loads the framework from the app bundle, so neither
//! gets an rpath.

/// Emits the rpath link arguments when the CEF feature is active on Linux, and the `cef_dir` metadata.
fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-env-changed=DEP_CEF_DLL_WRAPPER_CEF_DIR");
    if let Ok(dir) = std::env::var("DEP_CEF_DLL_WRAPPER_CEF_DIR") {
        println!("cargo::metadata=cef_dir={dir}");
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("linux") {
        return;
    }
    if let Ok(dir) = std::env::var("DEP_CEF_DLL_WRAPPER_CEF_DIR") {
        println!("cargo::rustc-link-arg=-Wl,-rpath,{dir}");
        println!("cargo::rustc-link-arg=-Wl,-rpath,$ORIGIN");
    }
}
