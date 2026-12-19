//! Build script: lets the `hermit` helper find libcef.so at run time.
//!
//! The cef-dll-sys build script publishes the directory holding the CEF runtime
//! as `DEP_CEF_DLL_WRAPPER_CEF_DIR`. That directory (inside `~/.cache/hermit`)
//! and `$ORIGIN` are baked into the executables as rpath entries, so running
//! `build/debug/hermit` needs no `LD_LIBRARY_PATH`.

/// Emits the rpath link arguments when the CEF feature is active.
fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-env-changed=DEP_CEF_DLL_WRAPPER_CEF_DIR");
    if let Ok(dir) = std::env::var("DEP_CEF_DLL_WRAPPER_CEF_DIR") {
        println!("cargo::rustc-link-arg=-Wl,-rpath,{dir}");
        println!("cargo::rustc-link-arg=-Wl,-rpath,$ORIGIN");
    }
}
