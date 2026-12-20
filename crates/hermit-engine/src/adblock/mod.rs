//! The built-in ad and tracker blocker of the helper.
//!
//! The filter engine is Brave's `adblock` crate. The pure parts (request type
//! mapping, allowlist, list cache layout, cosmetic script building) compile
//! without it; the engine itself and the [`blocker`] need the `adblock`
//! feature, which the helper's `cef` feature turns on. `docs/privacy.md`
//! documents the network contacts and `docs/cef-runtime.md` the CEF side.

pub mod allow;
pub mod cosmetic;
pub mod kind;
pub mod lists;

#[cfg(feature = "adblock")]
pub mod blocker;
#[cfg(feature = "adblock")]
pub mod engine;
