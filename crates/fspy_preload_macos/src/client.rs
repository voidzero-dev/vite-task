use std::sync::OnceLock;

use convert::{ToAbsolutePath, ToAccessMode};
pub use fspy_client_unix::{Client, convert};

static CLIENT: OnceLock<Client<'static>> = OnceLock::new();

pub fn global_client() -> Option<&'static Client<'static>> {
    CLIENT.get()
}

// The handler needs no re-entry guard: dyld never applies `__interpose`
// tuples to the interposing image's own bindings, the same exemption every
// `original()` forward relies on.
pub fn handle_open(path: impl ToAbsolutePath, mode: impl ToAccessMode) {
    if let Some(client) = global_client() {
        preserve_errno(|| client.handle_open(path, mode, fspy_nostd_alloc::pooled_bump()));
    }
}

/// Runs `f` and puts `errno` back to what it was.
///
/// A successful call leaves `errno` alone, and some callers rely on it: after
/// `readdir` returns null, a changed `errno` means an error rather than the
/// end of the directory.
pub fn preserve_errno<T>(f: impl FnOnce() -> T) -> T {
    // SAFETY: `__error` returns a valid pointer to the calling thread's errno
    let errno = unsafe { libc::__error() };
    // SAFETY: as above
    let saved = unsafe { errno.read() };
    let result = f();
    // SAFETY: as above, and `f` ran on this same thread
    unsafe { errno.write(saved) };
    result
}

#[cfg(not(test))]
#[ctor::ctor(unsafe)]
fn init_client() {
    // SAFETY: the ctor only reads the process environment while constructing
    // the client and does not retain borrowed environment views.
    let current = unsafe { fspy_nostd::env::current() }.unwrap();
    // The attach's storage: one page-backed bump housed in a static, so
    // its borrow is 'static by construction and the client comes out as
    // Client<'static> with no lifetime promotion anywhere. The bump is not
    // Sync, so this handle cannot be stored globally by any safe code, and
    // the Send/Sync assertion on Client proves the client keeps no handle.
    static BUMP: static_cell::StaticCell<fspy_nostd_alloc::PageBump> =
        static_cell::StaticCell::new();
    let bump: &'static fspy_nostd_alloc::PageBump = BUMP.init(fspy_nostd_alloc::page_bump());
    let client = Client::from_env(current.envs(), bump);
    CLIENT.set(client).unwrap();
}
