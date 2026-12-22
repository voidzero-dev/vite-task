#[cfg(feature = "absolute-redaction")]
pub mod redaction;

use std::{
    ffi::OsStr,
    fmt::{Debug, Display},
    hash::Hash,
    ops::Deref,
    path::{Component, Path, PathBuf},
    sync::Arc,
};

use ref_cast::{RefCastCustom, ref_cast_custom};
use serde::Serialize;

use crate::relative::{FromPathError, InvalidPathDataError, RelativePathBuf};

/// A path that is guaranteed to be absolute
#[derive(RefCastCustom, PartialEq, Eq, PartialOrd, Ord)]
#[repr(transparent)]
pub struct AbsolutePath(Path);
impl AsRef<Self> for AbsolutePath {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl Debug for AbsolutePath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        Debug::fmt(&self.0, f)
    }
}

impl Display for AbsolutePath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        Display::fmt(&self.0.display(), f)
    }
}

impl Serialize for AbsolutePath {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        #[cfg(feature = "absolute-redaction")]
        if let Some(redacted_path) = self.try_redact().map_err(serde::ser::Error::custom)? {
            return serializer.serialize_str(&redacted_path);
        }
        self.as_path().serialize(serializer)
    }
}

impl PartialEq<AbsolutePathBuf> for AbsolutePath {
    fn eq(&self, other: &AbsolutePathBuf) -> bool {
        self.0 == other.0
    }
}
impl PartialEq<AbsolutePathBuf> for &AbsolutePath {
    fn eq(&self, other: &AbsolutePathBuf) -> bool {
        self.0 == other.0
    }
}

impl Hash for AbsolutePath {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.0.hash(state);
    }
}

impl From<&AbsolutePath> for Arc<AbsolutePath> {
    fn from(path: &AbsolutePath) -> Self {
        let arc: Arc<Path> = path.0.into();
        let arc_raw = Arc::into_raw(arc) as *const AbsolutePath;
        // SAFETY: AbsolutePath is #[repr(transparent)] over Path, so the pointer cast
        // from Arc<Path> to Arc<AbsolutePath> preserves layout. The source path is
        // already verified absolute since it comes from an &AbsolutePath.
        unsafe { Self::from_raw(arc_raw) }
    }
}

impl From<&AbsolutePath> for Box<AbsolutePath> {
    fn from(path: &AbsolutePath) -> Self {
        let path_box: Box<Path> = path.0.into();
        let path_box_raw = Box::into_raw(path_box) as *mut AbsolutePath;
        // SAFETY: AbsolutePath is #[repr(transparent)] over Path, so the pointer cast
        // from Box<Path> to Box<AbsolutePath> preserves layout. The source path is
        // already verified absolute since it comes from an &AbsolutePath.
        unsafe { Self::from_raw(path_box_raw) }
    }
}

impl AbsolutePath {
    /// Creates a [`AbsolutePath`] if the give path is absolute.
    pub fn new<P: AsRef<Path> + ?Sized>(path: &P) -> Option<&Self> {
        let path = path.as_ref();
        if path.is_absolute() {
            // SAFETY: We just verified that path.is_absolute() is true.
            Some(unsafe { Self::assume_absolute(path) })
        } else {
            None
        }
    }

    #[cfg(feature = "absolute-redaction")]
    #[expect(
        clippy::disallowed_types,
        clippy::disallowed_macros,
        reason = "try_redact returns std String and uses std format!"
    )]
    fn try_redact(&self) -> Result<Option<String>, String> {
        use redaction::REDACTION_PREFIX;

        if let Some(redaction_prefix) = REDACTION_PREFIX
            .with(|redaction_prefix| redaction_prefix.borrow().as_ref().map(Arc::clone))
        {
            match self.strip_prefix(redaction_prefix) {
                Ok(Some(stripped_path)) => {
                    return Ok(Some(format!("<redacted>/{}", stripped_path.as_str())));
                }
                Err(strip_error) => {
                    return Err(format!(
                        "Failed to redact absolute path '{}': {}",
                        self.as_path().display(),
                        strip_error
                    ));
                }
                Ok(None) => { /* continue to serialize full path */ }
            }
        }
        Ok(None)
    }

    #[ref_cast_custom]
    pub(crate) unsafe fn assume_absolute(abs_path: &Path) -> &Self;

    /// Gets the underlying [`Path`]
    #[must_use]
    pub const fn as_path(&self) -> &Path {
        &self.0
    }

    /// Converts `self` to an owned [`AbsolutePathBuf`].
    #[must_use]
    pub fn to_absolute_path_buf(&self) -> AbsolutePathBuf {
        // SAFETY: self is already an AbsolutePath, so its path data is absolute.
        unsafe { AbsolutePathBuf::assume_absolute(self.0.to_path_buf()) }
    }

    /// Returns the path relative to `base`, or `Ok(None)` if `self` is not
    /// under `base`.
    ///
    /// On Windows, the plain, `\\?\`, and `\\.\` spellings of the same root
    /// match each other:
    /// - `C:\`, `\\?\C:\`, and `\\.\C:\`
    /// - `\\server\share` and `\\?\UNC\server\share`
    /// - `\\.\dev` and `\\?\dev`
    ///
    /// Also returns `Ok(None)` on Windows if the remainder is not a relative
    /// path (for example, stripping `C:\a` from a malformed path `C:\a\C:\b`
    /// leaves `C:\b`).
    ///
    /// # Errors
    ///
    /// Returns an error if the remainder cannot be represented as a
    /// [`RelativePathBuf`] (for example, it is not valid UTF-8).
    pub fn strip_prefix<P: AsRef<Self>>(
        &self,
        base: P,
    ) -> Result<Option<RelativePathBuf>, StripPrefixError<'_>> {
        let base = base.as_ref();
        let Some(stripped_path) = strip_raw_prefix(&self.0, &base.0) else {
            return Ok(None);
        };
        match RelativePathBuf::new(stripped_path) {
            Ok(relative_path) => Ok(Some(relative_path)),
            // On Windows, stripping a prefix from a malformed path with an embedded
            // drive (e.g. `C:\a\C:\b` stripped of `C:\a`) yields `C:\b`, which is
            // not a relative path.
            Err(FromPathError::NonRelative) => Ok(None),
            Err(FromPathError::InvalidPathData(invalid_path_data_error)) => {
                Err(StripPrefixError { stripped_path, invalid_path_data_error })
            }
        }
    }

    /// Creates an owned [`AbsolutePathBuf`] with `path` adjoined to `self`.
    pub fn join<P: AsRef<Path>>(&self, path: P) -> AbsolutePathBuf {
        let mut absolute_path_buf = self.to_absolute_path_buf();
        absolute_path_buf.push(path);
        absolute_path_buf
    }

    /// Returns the parent directory of `self`, or `None` if `self` is the root.
    #[must_use]
    pub fn parent(&self) -> Option<&Self> {
        let parent_path = self.0.parent()?;
        // SAFETY: The parent of an absolute path is always absolute.
        Some(unsafe { Self::assume_absolute(parent_path) })
    }

    /// Creates an owned [`AbsolutePathBuf`] like `self` but with the extension added.
    pub fn with_extension<S: AsRef<OsStr>>(&self, extension: S) -> AbsolutePathBuf {
        let path = self.0.with_extension(extension);
        // SAFETY: Changing the extension of an absolute path preserves its absoluteness.
        unsafe { AbsolutePathBuf::assume_absolute(path) }
    }

    /// Returns true if `self` ends with `path`.
    pub fn ends_with<P: AsRef<Path>>(&self, path: P) -> bool {
        self.0.ends_with(path.as_ref())
    }

    /// Whether [`clean`](Self::clean) would keep the path's components as they
    /// are.
    ///
    /// A path with a `.` or `..` component isn't clean. On Windows, neither is
    /// one with a component that reads as more than a name on its own, like the
    /// second `C:` in `C:\a\C:\b`: cleaning starts the path over from there.
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.0.components().all(|component| match component {
            Component::CurDir | Component::ParentDir => false,
            Component::Normal(name) => Path::new(name).components().eq([component]),
            Component::Prefix(_) | Component::RootDir => true,
        })
    }

    /// Lexically normalizes the path by resolving `.` and `..` components
    /// without accessing the filesystem.
    ///
    /// **Symlink limitation**: Because this is purely lexical, it can produce
    /// incorrect results when symlinks are involved. For example, if
    /// `/a/link` is a symlink to `/x/y`, then cleaning `/a/link/../c`
    /// yields `/a/c` instead of the correct `/x/c`. Use
    /// [`std::fs::canonicalize`] when you need symlink-correct resolution.
    ///
    /// Returns [`None`] if the cleaned path is no longer absolute. This can
    /// happen on Windows when a malformed path such as `C:\a\C:\b` is cleaned:
    /// cleaning starts over at the second `C:`, which gives `C:b`.
    #[must_use]
    pub fn clean(&self) -> Option<AbsolutePathBuf> {
        use path_clean::PathClean as _;

        AbsolutePathBuf::new(self.0.clean())
    }

    /// The verbatim form of `self` on Windows (`\\?\C:\…`,
    /// `\\?\UNC\server\share\…`), as `std::fs::canonicalize` and fspy report
    /// paths there, without resolving symlinks. Other platforms have no
    /// verbatim form, so this returns `Some(self.to_absolute_path_buf())`.
    ///
    /// Returns [`None`] on Windows if `self` cannot be converted to an
    /// absolute verbatim path (for example, when it contains an interior NUL).
    #[cfg_attr(
        not(windows),
        expect(
            clippy::unnecessary_wraps,
            reason = "returns None on Windows when verbatim conversion fails"
        )
    )]
    #[must_use]
    pub fn to_verbatim(&self) -> Option<AbsolutePathBuf> {
        #[cfg(windows)]
        {
            use std::path::Component;

            let mut verbatim = omnipath::windows::WinPathExt::to_verbatim(&self.0).ok()?;
            // A bare verbatim prefix (`\\?\C:`, `\\?\UNC\server\share`,
            // `\\?\Volume{…}`) has no physical `RootDir` component — either
            // because `omnipath::to_verbatim` stripped the trailing `\` when
            // `self` did not end with one (e.g. `C:\foo\..`, `\\server\share`)
            // or because `self` was already a bare verbatim root. Appending
            // `\` ensures `is_absolute()` holds for `VerbatimDisk` and that
            // `Path::strip_prefix` strips `RootDir` for child paths under any
            // verbatim root.
            let mut components = verbatim.components();
            if let (Some(Component::Prefix(prefix)), None) = (components.next(), components.next())
                && prefix.kind().is_verbatim()
            {
                verbatim.as_mut_os_string().push(r"\");
            }
            AbsolutePathBuf::new(verbatim)
        }
        #[cfg(not(windows))]
        {
            Some(self.to_absolute_path_buf())
        }
    }
}

/// Strips `base` from `path` lexically, treating equivalent Windows root
/// spellings (`C:\` / `\\?\C:\` / `\\.\C:\`, `\\server\share` /
/// `\\?\UNC\server\share`, `\\.\dev` / `\\?\dev`) as equal.
#[cfg(windows)]
fn strip_raw_prefix<'a>(path: &'a Path, base: &Path) -> Option<&'a Path> {
    use std::path::Prefix;

    #[derive(PartialEq, Eq)]
    enum NormalizedPrefix<'a> {
        Disk(u8),
        Unc(&'a OsStr, &'a OsStr),
        Device(&'a OsStr),
    }

    fn normalize_prefix(prefix: Prefix<'_>) -> NormalizedPrefix<'_> {
        match prefix {
            Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) => {
                NormalizedPrefix::Disk(drive.to_ascii_uppercase())
            }
            Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
                NormalizedPrefix::Unc(server, share)
            }
            Prefix::DeviceNS(device) => match device.as_encoded_bytes() {
                [drive, b':'] if drive.is_ascii_alphabetic() => {
                    NormalizedPrefix::Disk(drive.to_ascii_uppercase())
                }
                _ => NormalizedPrefix::Device(device),
            },
            Prefix::Verbatim(device) => NormalizedPrefix::Device(device),
        }
    }

    fn skip_root_dir(components: &mut std::path::Components<'_>) {
        let mut peek = components.clone();
        if matches!(peek.next(), Some(Component::RootDir)) {
            *components = peek;
        }
    }

    let mut path_components = path.components();
    let mut base_components = base.components();

    match (path_components.next(), base_components.next()) {
        (Some(Component::Prefix(path_prefix)), Some(Component::Prefix(base_prefix)))
            if normalize_prefix(path_prefix.kind()) == normalize_prefix(base_prefix.kind()) => {}
        _ => return None,
    }

    // Both paths are absolute, so both are rooted, but `std::path::Components`
    // omits the implicit `RootDir` on verbatim roots without a trailing `\`
    // (e.g. `\\?\UNC\server\share` vs `\\server\share`; rust-lang/rust#155183).
    // Consume `RootDir` from each side independently so those forms match and
    // no leading `\` leaks into the remainder.
    skip_root_dir(&mut path_components);
    skip_root_dir(&mut base_components);

    for base_component in base_components {
        if path_components.next() != Some(base_component) {
            return None;
        }
    }

    Some(path_components.as_path())
}

#[cfg(not(windows))]
fn strip_raw_prefix<'a>(path: &'a Path, base: &Path) -> Option<&'a Path> {
    path.strip_prefix(base).ok()
}

/// An Error returned from [`AbsolutePath::strip_prefix`] if the stripped path is not a valid `RelativePath`
#[derive(thiserror::Error, Debug)]
pub struct StripPrefixError<'a> {
    pub stripped_path: &'a Path,
    #[source]
    pub invalid_path_data_error: InvalidPathDataError,
}

impl Display for StripPrefixError<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_fmt(format_args!(
            "{}: {}",
            self.stripped_path.display(),
            self.invalid_path_data_error
        ))
    }
}

impl AsRef<Path> for AbsolutePath {
    fn as_ref(&self) -> &Path {
        self.as_path()
    }
}

/// An owned path buf that is guaranteed to be absolute
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AbsolutePathBuf(PathBuf);

impl From<AbsolutePathBuf> for Arc<AbsolutePath> {
    fn from(path: AbsolutePathBuf) -> Self {
        let arc: Arc<Path> = path.0.into();
        let arc_raw = Arc::into_raw(arc) as *const AbsolutePath;
        // SAFETY: AbsolutePath is #[repr(transparent)] over Path, so the pointer cast
        // from Arc<Path> to Arc<AbsolutePath> preserves layout. The source path is
        // already verified absolute since it comes from an AbsolutePathBuf.
        unsafe { Self::from_raw(arc_raw) }
    }
}

impl AbsolutePathBuf {
    #[must_use]
    pub fn new(path: PathBuf) -> Option<Self> {
        if path.is_absolute() {
            // SAFETY: We just verified that path.is_absolute() is true.
            Some(unsafe { Self::assume_absolute(path) })
        } else {
            None
        }
    }

    /// # Safety
    /// The caller must ensure that `abs_path` is an absolute path.
    #[must_use]
    pub const unsafe fn assume_absolute(abs_path: PathBuf) -> Self {
        Self(abs_path)
    }

    #[must_use]
    pub fn as_absolute_path(&self) -> &AbsolutePath {
        // SAFETY: self is an AbsolutePathBuf, so its inner PathBuf is guaranteed absolute.
        unsafe { AbsolutePath::assume_absolute(self.0.as_path()) }
    }

    /// Extends `self` with `path`.
    ///
    /// `path` replaces `self` only when `path` is absolute. Either way, the resulting `self` is always absolute.
    pub fn push<P: AsRef<Path>>(&mut self, path: P) {
        self.0.push(path.as_ref());
    }

    #[must_use]
    pub fn into_path_buf(self) -> PathBuf {
        self.0
    }
}

impl PartialEq<AbsolutePath> for AbsolutePathBuf {
    fn eq(&self, other: &AbsolutePath) -> bool {
        self.as_absolute_path().eq(other)
    }
}
impl PartialEq<&AbsolutePath> for AbsolutePathBuf {
    fn eq(&self, other: &&AbsolutePath) -> bool {
        self.as_absolute_path().eq(*other)
    }
}

impl AsRef<Path> for AbsolutePathBuf {
    fn as_ref(&self) -> &Path {
        self.as_absolute_path().as_path()
    }
}
impl AsRef<AbsolutePath> for AbsolutePathBuf {
    fn as_ref(&self) -> &AbsolutePath {
        self.as_absolute_path()
    }
}

impl Deref for AbsolutePathBuf {
    type Target = AbsolutePath;

    fn deref(&self) -> &Self::Target {
        self.as_absolute_path()
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    #[test]
    fn non_absolute() {
        assert!(AbsolutePath::new(Path::new("foo/bar")).is_none());
    }

    #[test]
    fn strip_prefix() {
        let abs_path = AbsolutePath::new(Path::new(if cfg!(windows) {
            "C:\\Users\\foo\\bar"
        } else {
            "/home/foo/bar"
        }))
        .unwrap();

        let prefix =
            AbsolutePath::new(Path::new(if cfg!(windows) { "C:\\Users" } else { "/home" }))
                .unwrap();

        let rel_path = abs_path.strip_prefix(prefix).unwrap().unwrap();
        assert_eq!(rel_path.as_str(), "foo/bar");

        assert_eq!(prefix.join(&rel_path), abs_path);
        let mut pushed_path = prefix.to_absolute_path_buf();
        pushed_path.push(rel_path);

        assert_eq!(pushed_path, abs_path);
    }

    #[test]
    fn strip_prefix_trailing_slash() {
        let abs_path = AbsolutePath::new(Path::new(if cfg!(windows) {
            "C:\\Users\\foo\\bar"
        } else {
            "/home/foo/bar"
        }))
        .unwrap();

        let prefix =
            AbsolutePath::new(Path::new(if cfg!(windows) { "C:\\Users\\" } else { "/home//" }))
                .unwrap();

        let rel_path = abs_path.strip_prefix(prefix).unwrap().unwrap();
        assert_eq!(rel_path.as_str(), "foo/bar");
    }

    #[test]
    fn strip_prefix_not_found() {
        let abs_path = AbsolutePath::new(Path::new(if cfg!(windows) {
            "C:\\Users\\foo\\bar"
        } else {
            "/home/foo/bar"
        }))
        .unwrap();

        let prefix = AbsolutePath::new(Path::new(if cfg!(windows) {
            "C:\\Users\\barz"
        } else {
            "/home/baz"
        }))
        .unwrap();

        let rel_path = abs_path.strip_prefix(prefix).unwrap();
        assert!(rel_path.is_none());
    }

    #[test]
    fn strip_prefix_preserves_dot_dot_lexically() {
        let abs_path =
            AbsolutePath::new(Path::new(if cfg!(windows) { r"C:\a\b\..\c" } else { "/a/b/../c" }))
                .unwrap();
        let prefix =
            AbsolutePath::new(Path::new(if cfg!(windows) { r"C:\a" } else { "/a" })).unwrap();

        let rel_path = abs_path.strip_prefix(prefix).unwrap().unwrap();
        assert_eq!(rel_path.as_str(), "b/../c");
    }

    #[cfg(windows)]
    #[test]
    fn strip_prefix_matches_equivalent_windows_prefixes() {
        let strip = |path: &str, base: &str| {
            AbsolutePath::new(Path::new(path))
                .unwrap()
                .strip_prefix(AbsolutePath::new(Path::new(base)).unwrap())
                .unwrap()
                .map(|rel| vt_str::Str::from(rel.as_str()))
        };

        // Drive: plain, verbatim, device, forward slashes, mixed drive-letter casing, root, exact match
        assert_eq!(strip(r"\\?\C:\Users\foo\bar", r"C:\Users").as_deref(), Some("foo/bar"));
        assert_eq!(strip(r"C:\Users\foo\bar", r"\\?\C:\Users").as_deref(), Some("foo/bar"));
        assert_eq!(strip("C:/Users/foo/bar", r"\\?\C:\Users").as_deref(), Some("foo/bar"));
        assert_eq!(strip(r"\\?\c:\Users\foo\bar", r"C:\Users").as_deref(), Some("foo/bar"));
        assert_eq!(strip(r"\\.\C:\Users\foo\bar", r"C:\Users").as_deref(), Some("foo/bar"));
        assert_eq!(strip(r"\\.\c:\Users\foo\bar", r"\\?\C:\Users").as_deref(), Some("foo/bar"));
        assert_eq!(strip(r"\\?\C:\foo", r"C:\").as_deref(), Some("foo"));
        assert_eq!(strip(r"\\?\C:\foo", r"\\.\C:").as_deref(), Some("foo"));
        assert_eq!(strip(r"\\?\C:\Users", r"C:\Users\").as_deref(), Some(""));
        assert_eq!(strip(r"\\?\C:\Users\foo", r"D:\Users"), None);

        // UNC: plain vs verbatim, share root with or without trailing slash, mismatches
        assert_eq!(
            strip(r"\\?\UNC\server\share\repo\a.txt", r"\\server\share\repo").as_deref(),
            Some("a.txt")
        );
        assert_eq!(
            strip(r"\\server\share\repo\a.txt", r"\\?\UNC\server\share\repo").as_deref(),
            Some("a.txt")
        );
        assert_eq!(
            strip(r"\\?\UNC\server\share\a.txt", r"\\server\share").as_deref(),
            Some("a.txt")
        );
        assert_eq!(
            strip(r"\\?\UNC\server\share\a.txt", r"\\?\UNC\server\share").as_deref(),
            Some("a.txt")
        );
        assert_eq!(
            strip(r"\\server\share\a.txt", r"\\?\UNC\server\share").as_deref(),
            Some("a.txt")
        );
        assert_eq!(strip(r"\\?\UNC\server\share", r"\\server\share\").as_deref(), Some(""));
        assert_eq!(strip(r"\\server\share", r"\\?\UNC\server\share").as_deref(), Some(""));
        assert_eq!(strip(r"\\?\UNC\server\share\a.txt", r"\\server\other"), None);
        assert_eq!(strip(r"\\?\UNC\server\share\a.txt", r"\\?\server\share"), None);

        // Device namespace: \\.\ vs \\?\, with and without trailing slash
        assert_eq!(strip(r"\\.\pipe\foo\bar", r"\\?\pipe\foo").as_deref(), Some("bar"));
        assert_eq!(strip(r"\\?\pipe\foo\bar", r"\\.\pipe\foo").as_deref(), Some("bar"));
        assert_eq!(strip(r"\\?\pipe\foo", r"\\?\pipe").as_deref(), Some("foo"));
        assert_eq!(strip(r"\\?\pipe", r"\\.\pipe").as_deref(), Some(""));

        // Malformed path with embedded drive does not panic
        assert_eq!(strip(r"C:\repo\C:\foo", r"C:\repo"), None);
        assert_eq!(strip(r"\\?\C:\repo\C:\foo", r"C:\repo"), None);
    }

    #[cfg(unix)]
    #[test]
    fn strip_prefix_invalid_relative() {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

        use assert2::assert;

        let mut abs_path = b"/home/".to_vec();
        abs_path.push(0xC0);
        let abs_path = AbsolutePath::new(Path::new(OsStr::from_bytes(&abs_path))).unwrap();

        let prefix = AbsolutePath::new(Path::new("/home")).unwrap();
        assert!(let Err(err) = abs_path.strip_prefix(prefix));

        assert_eq!(err.stripped_path.as_os_str().as_bytes(), &[0xC0]);
        assert!(let InvalidPathDataError::NonUtf8 = err.invalid_path_data_error);
    }

    #[test]
    #[cfg(not(windows))]
    fn with_extension() {
        let abs_path = AbsolutePath::new(Path::new("/home/foo/bar")).unwrap();
        let abs_path_with_extension = abs_path.with_extension("txt");
        assert_eq!(abs_path_with_extension.as_path().as_os_str(), "/home/foo/bar.txt");
        let abs_path_with_extension = abs_path.with_extension("txt").with_extension("tgz");
        assert_eq!(abs_path_with_extension.as_path().as_os_str(), "/home/foo/bar.tgz");
        // abs_path is not changed
        assert_eq!(abs_path.as_path().as_os_str(), "/home/foo/bar");
    }
    #[test]
    #[cfg(windows)]
    fn with_extension() {
        let abs_path = AbsolutePath::new(Path::new("C:\\home\\foo\\bar")).unwrap();
        let abs_path_with_extension = abs_path.with_extension("txt");
        assert_eq!(abs_path_with_extension.as_path().as_os_str(), "C:\\home\\foo\\bar.txt");
        let abs_path_with_extension = abs_path.with_extension("txt").with_extension("tgz");
        assert_eq!(abs_path_with_extension.as_path().as_os_str(), "C:\\home\\foo\\bar.tgz");
        // abs_path is not changed
        assert_eq!(abs_path.as_path().as_os_str(), "C:\\home\\foo\\bar");
    }

    #[test]
    fn is_clean() {
        let is_clean = |path: &str| AbsolutePath::new(Path::new(path)).unwrap().is_clean();
        #[cfg(not(windows))]
        let (clean, unclean) = (["/a/b", "/a//b/", "/a/C:/b"], ["/a/../b", "/a/b/.."]);
        #[cfg(windows)]
        let (clean, unclean) = (
            [r"C:\a\b", r"\\?\C:\a\b"],
            [r"C:\a\..\b", r"\\?\C:\a\..\b", r"\\?\C:\a\.\b", r"C:\a\C:\b", r"\\?\C:\a\C:\b"],
        );
        for path in clean {
            assert!(is_clean(path), "{path}");
        }
        for path in unclean {
            assert!(!is_clean(path), "{path}");
        }
    }

    #[test]
    fn clean() {
        let clean = |path: &str| AbsolutePath::new(Path::new(path)).unwrap().clean();
        #[cfg(not(windows))]
        assert_eq!(clean("/a/./b/../c").unwrap().as_path(), Path::new("/a/c"));
        #[cfg(windows)]
        {
            assert_eq!(clean(r"C:\a\.\b\..\c").unwrap().as_path(), Path::new(r"C:\a\c"));
            assert_eq!(clean(r"\\?\C:\a\b\..\c").unwrap().as_path(), Path::new(r"\\?\C:\a\c"));
            // Cleaning starts over at the second `C:`.
            assert!(clean(r"C:\a\C:\b").is_none());
            assert!(clean(r"\\?\C:\a\C:\b").is_none());
        }
    }

    #[test]
    fn to_verbatim() {
        let to_verbatim = |path: &str| AbsolutePath::new(Path::new(path)).unwrap().to_verbatim();
        #[cfg(not(windows))]
        assert_eq!(to_verbatim("/a/b").unwrap().as_path(), Path::new("/a/b"));
        #[cfg(windows)]
        {
            assert_eq!(to_verbatim(r"C:\a\b").unwrap().as_path(), Path::new(r"\\?\C:\a\b"));
            assert_eq!(to_verbatim(r"C:\").unwrap().as_path(), Path::new(r"\\?\C:\"));
            assert_eq!(to_verbatim(r"C:\foo\..").unwrap().as_path(), Path::new(r"\\?\C:\"));
            assert_eq!(to_verbatim(r"\\.\C:").unwrap().as_path(), Path::new(r"\\?\C:\"));
            assert_eq!(
                to_verbatim(r"\\server\share").unwrap().as_path(),
                Path::new(r"\\?\UNC\server\share\")
            );
            assert_eq!(
                to_verbatim(r"\\?\UNC\server\share").unwrap().as_path(),
                Path::new(r"\\?\UNC\server\share\")
            );
            assert_eq!(
                to_verbatim(r"\\server\share\foo\..").unwrap().as_path(),
                Path::new(r"\\?\UNC\server\share\")
            );
            assert_eq!(
                to_verbatim(r"\\server\share\a").unwrap().as_path(),
                Path::new(r"\\?\UNC\server\share\a")
            );
            assert_eq!(to_verbatim(r"\\?\C:\a\b").unwrap().as_path(), Path::new(r"\\?\C:\a\b"));
            assert!(to_verbatim("C:\\a\0b").is_none());
        }
    }
}
