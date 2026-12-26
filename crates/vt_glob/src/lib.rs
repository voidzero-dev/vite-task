//! Glob matching, split by use case:
//!
//! - [`mod@env`] — environment-variable **name** matching (flat strings),
//!   backed by `globset` with path semantics disabled.
//! - [`mod@package_name`] — package **name** matching (flat strings, so `*`
//!   crosses the `/` of a scoped name), backed by `globset`.
//! - [`mod@path`] — filesystem **path** matching, backed by `globstar`.
//! - [`mod@walk`] — walking a folder for the files that path globs select.
//!
//! Each matcher module owns its own error type ([`env::EnvGlobError`] /
//! [`package_name::PackageNameGlobError`] / [`path::PathGlobError`]).

pub mod env;
pub mod package_name;
pub mod path;
pub mod walk;
