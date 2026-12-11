//! Environment edits for injecting fspy into an exec.

use allocator_api2::{SliceExt, alloc::Allocator, vec::Vec};
use bstr::{BStr, ByteSlice as _};
use fspy_exec::Env;

/// Ensures an environment variable is set to the specified value
///
/// If the variable doesn't exist, it is added. If it exists with the same value,
/// no change is made. If it exists with a different value, an error is returned.
///
/// # Errors
///
/// Returns `Err(nix::Error::EINVAL)` if the environment variable already exists with a different value.
pub fn ensure_env<A: Allocator + Clone>(
    envs: &mut Vec<Env<A>, A>,
    name: impl AsRef<BStr>,
    value: impl AsRef<BStr>,
) -> nix::Result<()> {
    let name = name.as_ref();
    let value = value.as_ref();
    let existing_value =
        envs.iter().find_map(|(n, v)| if n.as_bstr() == name { v.as_ref() } else { None });
    if let Some(existing_value) = existing_value {
        return if existing_value.as_bstr() == value { Ok(()) } else { Err(nix::Error::EINVAL) };
    }
    let allocator = envs.allocator().clone();
    envs.push((
        SliceExt::to_vec_in(&**name, allocator.clone()),
        Some(SliceExt::to_vec_in(&**value, allocator)),
    ));
    Ok(())
}

/// Ensures `value` is the trailing colon-separated entry of env var `name`.
///
/// Used for `LD_PRELOAD` / `DYLD_INSERT_LIBRARIES`, which the dynamic loader
/// treats as colon-separated lists. Appending (rather than overwriting)
/// preserves any user-provided preload, and appending to the *end* keeps
/// fspy's shim as the last interposer so a user preload that short-circuits
/// a call (returning without forwarding to libc) stays invisible to fspy —
/// mirroring what the OS actually did.
///
/// - Absent: inserts `(name, value)`.
/// - Present with `value` already as the last colon-separated entry: no
///   change (idempotent across nested execs within the preloaded shim).
/// - Present otherwise: rewrites to `{existing}:{value}`. If `existing` is
///   empty, sets to `value` alone to avoid a leading `:` (which glibc's
///   `ld.so` interprets as the current directory).
pub fn append_path_env<A: Allocator + Clone>(
    envs: &mut Vec<Env<A>, A>,
    name: impl AsRef<BStr>,
    value: impl AsRef<BStr>,
) {
    let name = name.as_ref();
    let value_bytes: &[u8] = value.as_ref();
    let allocator = envs.allocator().clone();
    if let Some(entry) = envs.iter_mut().find(|(n, _)| n.as_bstr() == name) {
        let existing: &[u8] = entry.1.as_deref().unwrap_or_default();
        let already_last = existing == value_bytes
            || (existing.len() > value_bytes.len()
                && existing.ends_with(value_bytes)
                && existing[existing.len() - value_bytes.len() - 1] == b':');
        if already_last {
            return;
        }
        let mut new_value =
            Vec::with_capacity_in(existing.len() + 1 + value_bytes.len(), allocator);
        if !existing.is_empty() {
            new_value.extend_from_slice(existing);
            new_value.push(b':');
        }
        new_value.extend_from_slice(value_bytes);
        entry.1 = Some(new_value);
    } else {
        envs.push((
            SliceExt::to_vec_in(&**name, allocator.clone()),
            Some(SliceExt::to_vec_in(value_bytes, allocator)),
        ));
    }
}

#[cfg(test)]
mod tests {
    use allocator_api2::{SliceExt, alloc::Global, vec::Vec};

    use super::append_path_env;

    type Envs = Vec<(Vec<u8>, Option<Vec<u8>>)>;

    fn env(envs: &Envs, name: &[u8]) -> Option<std::vec::Vec<u8>> {
        envs.iter().find(|(n, _)| n == name).and_then(|(_, v)| v.as_ref().map(|v| v.to_vec()))
    }

    /// (case, envs before the call, appended `LD_PRELOAD` value, expected value)
    type AppendCase<'a> = (&'a str, &'a [(&'a str, Option<&'a str>)], &'a str, &'a [u8]);

    #[test]
    fn appends_value_to_the_env_list() {
        let cases: &[AppendCase<'_>] = &[
            ("inserts when absent", &[], "/a.so", b"/a.so"),
            ("noop when equal", &[("LD_PRELOAD", Some("/a.so"))], "/a.so", b"/a.so"),
            (
                "noop when value is last entry",
                &[("LD_PRELOAD", Some("/user.so:/a.so"))],
                "/a.so",
                b"/user.so:/a.so",
            ),
            (
                "appends with colon when present and different",
                &[("LD_PRELOAD", Some("/user.so"))],
                "/a.so",
                b"/user.so:/a.so",
            ),
            (
                "sets without leading colon when existing is empty",
                &[("LD_PRELOAD", Some(""))],
                "/a.so",
                b"/a.so",
            ),
            // `lib/a.so` ends with `/a.so` as bytes, but the preceding byte is
            // `b` not `:`, so it must NOT be treated as already-present.
            (
                "does not false match prefix without preceding colon",
                &[("LD_PRELOAD", Some("/lib/a.so"))],
                "a.so",
                b"/lib/a.so:a.so",
            ),
            // An env var present in the list but with `None` value (name without
            // `=`) should be rewritten to `Some(value)`.
            ("inserts when present with none value", &[("LD_PRELOAD", None)], "/a.so", b"/a.so"),
        ];
        for &(case, existing, value, expected) in cases {
            let mut envs: Envs = existing
                .iter()
                .map(|&(name, value)| {
                    (
                        SliceExt::to_vec_in(name.as_bytes(), Global),
                        value.map(|v| SliceExt::to_vec_in(v.as_bytes(), Global)),
                    )
                })
                .collect();
            append_path_env(&mut envs, "LD_PRELOAD", value);
            assert_eq!(env(&envs, b"LD_PRELOAD"), Some(expected.to_vec()), "{case}");
        }
    }

    #[test]
    fn idempotent_on_repeat() {
        let mut envs = Envs::new();
        append_path_env(&mut envs, "LD_PRELOAD", "/a.so");
        append_path_env(&mut envs, "LD_PRELOAD", "/a.so");
        append_path_env(&mut envs, "LD_PRELOAD", "/a.so");
        assert_eq!(env(&envs, b"LD_PRELOAD"), Some(b"/a.so".to_vec()));
    }
}
