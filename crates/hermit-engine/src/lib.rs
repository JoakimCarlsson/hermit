//! Chromium engine host for hermit: drives an unmodified CEF runtime over CDP.
//!
//! Without the `cef` feature this library never links CEF. It offers the wire
//! [`protocol`] spoken by the `hermit` helper binary, the [`launcher`] that
//! starts and talks to that helper, the helper's [`cli`] parsing, and small
//! `std`-only utilities. With the default `cef` feature it also holds the CEF
//! side: [`host`], everything the `hermit` binary does, and [`embed`], the API
//! for programs that run CEF themselves and drive windowless browsers.

#[cfg(feature = "cef")]
extern crate self as hermit_engine;

pub mod adblock;
pub mod cdp;
pub mod cli;
#[cfg(feature = "cef")]
pub mod embed;
#[cfg(feature = "cef")]
pub mod host;
pub mod launcher;
pub mod netlog;
pub mod paths;
pub mod privacy;
pub mod protocol;
pub mod writer;
