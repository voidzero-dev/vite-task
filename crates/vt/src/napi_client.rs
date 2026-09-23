//! The `vt_client_napi` cdylib, on disk so tools can `require()` it at runtime.

use std::sync::LazyLock;

use fspy_artifact::artifact;
use vt_path::{AbsolutePath, AbsolutePathBuf};

/// Path to the `vt_client_napi` `.node` addon.
///
/// # Panics
///
/// Panics if the file isn't available on first call: if we can't write
/// into the system temp dir, the runner can't run tasks anyway.
#[must_use]
pub fn napi_client_path() -> &'static AbsolutePath {
    static PATH: LazyLock<AbsolutePathBuf> = LazyLock::new(|| {
        let path = artifact!("vt_client_napi.node", "CARGO_CDYLIB_FILE_VT_CLIENT_NAPI")
            .path("vp_run")
            .expect("get the path of vt_client_napi");
        AbsolutePathBuf::new(path).expect("the path of vt_client_napi is absolute")
    });
    PATH.as_absolute_path()
}
