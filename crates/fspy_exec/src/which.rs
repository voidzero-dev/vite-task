use alloc::vec::Vec;
use core::alloc::Allocator;

use fspy_nostd::{Error, Result};
use fspy_nostd_alloc::to_vec_in;

/// Searches `path` for `file` the way Apple libc's `execvp` and
/// `posix_spawnp` do, returning the candidate that runs and what `exec`
/// returned for it.
///
/// Like libc, which calls `execve` or `posix_spawn` on each candidate in
/// turn, this calls `exec` on each candidate and moves on to the next
/// `PATH` entry when it fails with an errno libc moves on after. `exists`
/// stands in for the `stat` libc calls to decide on other errnos.
///
/// Reference: `execvPe` in `gen/FreeBSD/exec.c` and `posix_spawnp` in
/// `sys/posix_spawn.c` of Apple's Libc. Differences:
/// - A candidate that fails with `ENOEXEC` ends the search with `ENOEXEC`,
///   where libc runs it with `/bin/sh`.
/// - A candidate too long for `PATH_MAX` fails with `ENAMETOOLONG` and the
///   search moves on, as `execvp` does after printing a message, where
///   `posix_spawnp` ends the search with `ENAMETOOLONG`.
pub fn which<T, A: Allocator>(
    file: &[u8],
    path: &[u8],
    mut exec: impl FnMut(&[u8]) -> Result<T>,
    mut exists: impl FnMut(&[u8]) -> bool,
    allocator: A,
) -> Result<(Vec<u8, A>, T)> {
    if file.contains(&b'/') {
        let resolved = exec(file)?;
        return Ok((to_vec_in(file, allocator), resolved));
    }
    if file.is_empty() {
        return Err(Error::NOENT);
    }
    let mut eacces = false;
    let mut candidate = Vec::new_in(allocator);
    for dir in path.split(|&ch| ch == b':') {
        candidate.clear();
        // An empty entry is the current directory.
        candidate.extend_from_slice(if dir.is_empty() { b"." } else { dir });
        candidate.push(b'/');
        candidate.extend_from_slice(file);
        let err = match exec(&candidate) {
            Ok(resolved) => return Ok((candidate, resolved)),
            Err(err) => err,
        };
        match err {
            Error::LOOP | Error::NAMETOOLONG | Error::NOENT | Error::NOTDIR => {}
            Error::TOOBIG | Error::NOMEM | Error::TXTBSY | Error::NOEXEC => return Err(err),
            // An `EACCES` for a file that exists is remembered; one for an
            // inaccessible directory is not. Any errno for a file that
            // doesn't exist moves on.
            _ if !exists(&candidate) => {}
            Error::ACCES => eacces = true,
            _ => return Err(err),
        }
    }
    Err(if eacces { Error::ACCES } else { Error::NOENT })
}

#[cfg(test)]
mod tests {
    use alloc::alloc::Global;

    use super::*;

    /// (case, file, PATH, the outcome of `exec` for each candidate it
    /// doesn't fail with `ENOENT` (`None` succeeds), the candidates `exists`
    /// finds, the candidate found or the error).
    type WhichCase<'a> = (
        &'a str,
        &'a [u8],
        &'a str,
        &'a [(&'a str, Option<Error>)],
        &'a [&'a str],
        core::result::Result<&'a str, Error>,
    );

    /// Runs [`which`] with `exec` failing as `outcomes` say, or with `ENOENT`.
    fn search(
        file: &[u8],
        path: &str,
        outcomes: &[(&str, Option<Error>)],
        existing: &[&str],
    ) -> Result<Vec<u8>> {
        let exec = |candidate: &[u8]| {
            let candidate = core::str::from_utf8(candidate).unwrap();
            outcomes
                .iter()
                .find(|(path, _)| *path == candidate)
                .map_or(Err(Error::NOENT), |(_, err)| err.map_or(Ok(()), Err))
        };
        let exists =
            |candidate: &[u8]| existing.contains(&core::str::from_utf8(candidate).unwrap());
        which(file, path.as_bytes(), exec, exists, Global).map(|(found, ())| found)
    }

    #[test]
    fn test_which() {
        let long_name = vec![b'a'; 256];
        let cases: &[WhichCase<'_>] = &[
            ("found", b"foo", "/bin:/usr/bin", &[("/usr/bin/foo", None)], &[], Ok("/usr/bin/foo")),
            ("not found", b"foo", "/bin:/usr/bin", &[], &[], Err(Error::NOENT)),
            (
                "moves on after a missing interpreter",
                b"foo",
                "/a:/b",
                &[("/b/foo", None)],
                &["/a/foo"],
                Ok("/b/foo"),
            ),
            (
                "moves on after ENOTDIR, ELOOP and ENAMETOOLONG, then fails with ENOENT",
                b"foo",
                "/a:/b:/c",
                &[
                    ("/a/foo", Some(Error::NOTDIR)),
                    ("/b/foo", Some(Error::LOOP)),
                    ("/c/foo", Some(Error::NAMETOOLONG)),
                ],
                &[],
                Err(Error::NOENT),
            ),
            (
                "EACCES for an existing file wins",
                b"foo",
                "/a:/b",
                &[("/a/foo", Some(Error::ACCES))],
                &["/a/foo"],
                Err(Error::ACCES),
            ),
            (
                "EACCES for an inaccessible directory is not remembered",
                b"foo",
                "/a:/b",
                &[("/a/foo", Some(Error::ACCES))],
                &[],
                Err(Error::NOENT),
            ),
            (
                "moves on after EACCES",
                b"foo",
                "/a:/b",
                &[("/a/foo", Some(Error::ACCES)), ("/b/foo", None)],
                &["/a/foo"],
                Ok("/b/foo"),
            ),
            (
                "stops at ENOEXEC",
                b"foo",
                "/a:/b",
                &[("/a/foo", Some(Error::NOEXEC)), ("/b/foo", None)],
                &["/a/foo"],
                Err(Error::NOEXEC),
            ),
            (
                "stops at another errno for an existing file",
                b"foo",
                "/a:/b",
                &[("/a/foo", Some(Error::INVAL)), ("/b/foo", None)],
                &["/a/foo"],
                Err(Error::INVAL),
            ),
            (
                "moves on after another errno for a missing file",
                b"foo",
                "/a:/b",
                &[("/a/foo", Some(Error::INVAL)), ("/b/foo", None)],
                &[],
                Ok("/b/foo"),
            ),
            (
                "slash in file",
                b"/a/foo",
                "/b",
                &[("/a/foo", Some(Error::NOEXEC))],
                &[],
                Err(Error::NOEXEC),
            ),
            ("empty file", b"", "/bin:/usr/bin", &[], &[], Err(Error::NOENT)),
            ("empty path entry", b"foo", "/a::/b", &[("./foo", None)], &[], Ok("./foo")),
            ("file too long", &long_name, "/a:/b", &[], &[], Err(Error::NOENT)),
        ];
        for &(case, file, path, outcomes, existing, expected) in cases {
            let found = search(file, path, outcomes, existing);
            assert_eq!(found, expected.map(|found| found.as_bytes().to_vec()), "{case}");
        }
    }
}
