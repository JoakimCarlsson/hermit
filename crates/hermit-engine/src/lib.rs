//! Chromium engine host for hermit: drives an unmodified CEF runtime over CDP.
//!
//! This library never links CEF. It offers the wire [`protocol`] spoken by the
//! `hermit` helper binary, the [`launcher`] that starts and talks to that
//! helper, the helper's [`cli`] parsing, and small `std`-only utilities. The
//! helper itself (which links CEF) is the `hermit` binary, built with the
//! default `cef` feature.

pub mod adblock;
pub mod cdp;
pub mod cli;
pub mod launcher;
pub mod netlog;
pub mod paths;
pub mod privacy;
pub mod protocol;
pub mod writer;
