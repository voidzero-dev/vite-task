//! Environment edits for injecting fspy into an exec.

use std::alloc::Allocator;

use fspy_exec::Env;
use fspy_nostd::{Error, Result};
use fspy_nostd_alloc::to_vec_in;

/// Ensures the environment variable `name` is set to `value`.
///
/// # Errors
///
/// Returns [`Error::INVAL`] if it already has a different value.
pub fn ensure_env<A: Allocator + Clone>(
    envs: &mut Vec<Env<A>, A>,
    name: &[u8],
    value: &[u8],
) -> Result<()> {
    if let Some(existing) = envs.iter().find_map(|(n, v)| if n == name { v.as_ref() } else { None })
    {
        return if existing == value { Ok(()) } else { Err(Error::INVAL) };
    }
    let allocator = envs.allocator().clone();
    envs.push((to_vec_in(name, allocator.clone()), Some(to_vec_in(value, allocator))));
    Ok(())
}

/// Ensures `value` is the trailing colon-separated entry of env var `name`.
///
/// Used for `DYLD_INSERT_LIBRARIES`, which the dynamic loader treats as a
/// colon-separated list. Appending (rather than overwriting)
/// preserves any user-provided preload, and appending to the *end* keeps
/// fspy's shim as the last interposer so a user preload that short-circuits
/// a call (returning without forwarding to libc) stays invisible to fspy —
/// mirroring what the OS actually did.
///
/// - Absent: inserts `(name, value)`.
/// - Present with `value` already as the last colon-separated entry: no
///   change (idempotent across nested execs within the preloaded shim).
/// - Present otherwise: rewrites to `{existing}:{value}`. If `existing` is
///   empty, sets to `value` alone to avoid a leading `:`.
pub fn append_path_env<A: Allocator + Clone>(envs: &mut Vec<Env<A>, A>, name: &[u8], value: &[u8]) {
    let allocator = envs.allocator().clone();
    if let Some(entry) = envs.iter_mut().find(|(n, _)| n == name) {
        let existing: &[u8] = entry.1.as_deref().unwrap_or_default();
        let already_last = existing == value
            || (existing.len() > value.len()
                && existing.ends_with(value)
                && existing[existing.len() - value.len() - 1] == b':');
        if already_last {
            return;
        }
        let mut new_value = Vec::with_capacity_in(existing.len() + 1 + value.len(), allocator);
        if !existing.is_empty() {
            new_value.extend_from_slice(existing);
            new_value.push(b':');
        }
        new_value.extend_from_slice(value);
        entry.1 = Some(new_value);
    } else {
        envs.push((to_vec_in(name, allocator.clone()), Some(to_vec_in(value, allocator))));
    }
}

#[cfg(test)]
mod tests {
    use super::{Error, append_path_env, ensure_env};

    type Envs = Vec<(Vec<u8>, Option<Vec<u8>>)>;

    fn env(envs: &Envs, name: &[u8]) -> Option<Vec<u8>> {
        envs.iter().find(|(n, _)| n == name).and_then(|(_, v)| v.clone())
    }

    /// (case, envs before the call, appended `DYLD_INSERT_LIBRARIES` value, expected value)
    type AppendCase<'a> = (&'a str, &'a [(&'a str, Option<&'a str>)], &'a str, &'a [u8]);

    #[test]
    fn appends_value_to_the_env_list() {
        let cases: &[AppendCase<'_>] = &[
            ("inserts when absent", &[], "/a.dylib", b"/a.dylib"),
            (
                "noop when equal",
                &[("DYLD_INSERT_LIBRARIES", Some("/a.dylib"))],
                "/a.dylib",
                b"/a.dylib",
            ),
            (
                "noop when value is last entry",
                &[("DYLD_INSERT_LIBRARIES", Some("/user.dylib:/a.dylib"))],
                "/a.dylib",
                b"/user.dylib:/a.dylib",
            ),
            (
                "appends with colon when present and different",
                &[("DYLD_INSERT_LIBRARIES", Some("/user.dylib"))],
                "/a.dylib",
                b"/user.dylib:/a.dylib",
            ),
            (
                "sets without leading colon when existing is empty",
                &[("DYLD_INSERT_LIBRARIES", Some(""))],
                "/a.dylib",
                b"/a.dylib",
            ),
            // `lib/a.dylib` ends with `/a.dylib` as bytes, but the preceding byte is
            // `b` not `:`, so it must NOT be treated as already-present.
            (
                "does not false match prefix without preceding colon",
                &[("DYLD_INSERT_LIBRARIES", Some("/lib/a.dylib"))],
                "a.dylib",
                b"/lib/a.dylib:a.dylib",
            ),
            // An env var present in the list but with `None` value (name without
            // `=`) should be rewritten to `Some(value)`.
            (
                "inserts when present with none value",
                &[("DYLD_INSERT_LIBRARIES", None)],
                "/a.dylib",
                b"/a.dylib",
            ),
        ];
        for &(case, existing, value, expected) in cases {
            let mut envs: Envs = existing
                .iter()
                .map(|&(name, value)| {
                    (name.as_bytes().to_vec(), value.map(|v| v.as_bytes().to_vec()))
                })
                .collect();
            append_path_env(&mut envs, b"DYLD_INSERT_LIBRARIES", value.as_bytes());
            assert_eq!(env(&envs, b"DYLD_INSERT_LIBRARIES"), Some(expected.to_vec()), "{case}");
        }
    }

    #[test]
    fn idempotent_on_repeat() {
        let mut envs = Envs::new();
        append_path_env(&mut envs, b"DYLD_INSERT_LIBRARIES", b"/a.dylib");
        append_path_env(&mut envs, b"DYLD_INSERT_LIBRARIES", b"/a.dylib");
        append_path_env(&mut envs, b"DYLD_INSERT_LIBRARIES", b"/a.dylib");
        assert_eq!(env(&envs, b"DYLD_INSERT_LIBRARIES"), Some(b"/a.dylib".to_vec()));
    }

    #[test]
    fn ensure_env_rejects_a_different_value() {
        let mut envs = Envs::new();
        ensure_env(&mut envs, b"FSPY_PAYLOAD", b"one").unwrap();
        ensure_env(&mut envs, b"FSPY_PAYLOAD", b"one").unwrap();
        assert_eq!(ensure_env(&mut envs, b"FSPY_PAYLOAD", b"two"), Err(Error::INVAL));
        assert_eq!(envs, [(b"FSPY_PAYLOAD".to_vec(), Some(b"one".to_vec()))]);
    }
}
