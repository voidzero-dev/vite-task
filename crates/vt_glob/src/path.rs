//! Glob matching for filesystem **paths**, backed by `globstar`.
//!
//! Paths are `/`-separated. Use `is_match` for a file and `is_match_dir` for a
//! folder. A folder also matches a pattern that names it: `dist/**` and `dist/`
//! match the folder `dist`, but `dist/*` doesn't.
//!
//! [`PathGlob`] matches one pattern, and [`PathGlobSet`] a list. A leading `!`
//! is a literal character in both. A config that excludes with `!` is split
//! into two lists before its patterns get here.

use std::{borrow::Cow, fmt};

use globstar::{Glob, GlobError};
use vt_str::Str;

/// Error compiling a path glob pattern.
#[derive(Debug, thiserror::Error)]
#[error("invalid glob pattern '{pattern}'")]
pub struct PathGlobError {
    pub(crate) pattern: Str,
    #[source]
    pub(crate) source: Box<dyn std::error::Error + Send + Sync>,
}

/// Compiles `patterns` into one union, reading each leading `!` literally.
///
/// # Panics
/// If `patterns` is empty.
fn compile<'p>(patterns: impl IntoIterator<Item = &'p str>) -> Result<Glob, PathGlobError> {
    let patterns = patterns.into_iter().collect::<Vec<_>>();
    assert!(!patterns.is_empty(), "compile needs at least one pattern");
    Glob::union(patterns.iter().map(|pattern| literal_bang(pattern))).map_err(|error| {
        let (index, source) = match error {
            GlobError::InMember { index, error } => (index, *error),
            error => (0, error),
        };
        PathGlobError { pattern: Str::from(patterns[index]), source: source.into() }
    })
}

/// `pattern` with a leading `!` escaped, so globstar reads it literally.
pub(crate) fn literal_bang(pattern: &str) -> Cow<'_, str> {
    if pattern.starts_with('!') { Cow::Owned(["\\", pattern].concat()) } else { pattern.into() }
}

/// One path glob pattern. Two compare equal when their pattern text does.
#[derive(Debug, Clone)]
pub struct PathGlob {
    glob: Glob,
    source: Str,
}

impl PathGlob {
    /// # Errors
    /// Returns an error if `pattern` is not a valid glob.
    pub fn new(pattern: &str) -> Result<Self, PathGlobError> {
        Ok(Self { glob: compile([pattern])?, source: Str::from(pattern) })
    }

    /// Whether `path` matches the pattern.
    #[must_use]
    pub fn is_match(&self, path: impl AsRef<[u8]>) -> bool {
        self.glob.is_match(path.as_ref())
    }

    /// Whether the folder at `path` matches the pattern. Unlike
    /// [`Self::is_match`], it also matches a folder the pattern names, such as
    /// `dist` for `dist/**`.
    #[must_use]
    pub fn is_match_dir(&self, path: impl AsRef<[u8]>) -> bool {
        self.glob.match_dir(path.as_ref()).matches()
    }

    /// The paths the pattern spells out in full: `dist/{a,b}` gives `dist/a` and
    /// `dist/b`, and `dist/*` gives none.
    pub fn literal_paths(&self) -> impl Iterator<Item = Str> {
        self.glob
            .static_prefixes()
            .into_iter()
            .filter(|path| !path.is_empty() && self.glob.is_match(path))
            .filter_map(|path| std::str::from_utf8(&path).ok().map(Str::from))
    }

    /// The pattern text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.source.as_str()
    }
}

impl PartialEq for PathGlob {
    fn eq(&self, other: &Self) -> bool {
        self.source == other.source
    }
}

impl fmt::Display for PathGlob {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.source)
    }
}

/// Matches the paths that any of a list of glob patterns matches. An empty set
/// matches nothing.
#[derive(Debug, Default)]
pub struct PathGlobSet {
    glob: Option<Glob>,
}

impl PathGlobSet {
    /// # Errors
    /// Returns an error if any glob pattern is invalid.
    pub fn new<I>(patterns: I) -> Result<Self, PathGlobError>
    where
        I: IntoIterator,
        I::Item: AsRef<str>,
    {
        let patterns = patterns.into_iter().collect::<Vec<_>>();
        if patterns.is_empty() {
            return Ok(Self::default());
        }
        Ok(Self { glob: Some(compile(patterns.iter().map(AsRef::as_ref))?) })
    }

    /// Whether the set has no patterns, so it matches nothing.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.glob.is_none()
    }

    /// Whether `path` matches the set.
    #[must_use]
    pub fn is_match(&self, path: impl AsRef<[u8]>) -> bool {
        self.glob.as_ref().is_some_and(|glob| glob.is_match(path.as_ref()))
    }

    /// Whether the folder at `path` matches the set, as in
    /// [`PathGlob::is_match_dir`].
    #[must_use]
    pub fn is_match_dir(&self, path: impl AsRef<[u8]>) -> bool {
        self.glob.as_ref().is_some_and(|glob| glob.match_dir(path.as_ref()).matches())
    }
}

/// Splits `pattern` into its literal path prefix and the glob that follows.
///
/// The cut comes before the first component with a wildcard, class or brace,
/// and the prefix has its escapes resolved, so it can be used as a path:
///
/// - `src/**/*.ts` splits into `src/` and `**/*.ts`.
/// - `src/index.ts` is all prefix, and the rest is empty.
/// - `packages/\[lib\]/*` splits into `packages/[lib]/` and `*`.
///
/// A leading `!` is literal.
///
/// # Errors
/// Returns an error if `pattern` is not a valid glob.
pub fn split_prefix(pattern: &str) -> Result<(Str, Str), PathGlobError> {
    let literal = literal_bang(pattern);
    let split = globstar::split_prefix(&literal)
        .map_err(|source| PathGlobError { pattern: Str::from(pattern), source: source.into() })?;
    Ok((Str::from(split.prefix.as_ref()), Str::from(split.rest.as_ref())))
}

/// `text` with glob syntax escaped, so a pattern matches it literally.
pub use globstar::escape;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_set_matches_what_any_pattern_matches() -> Result<(), PathGlobError> {
        let set = PathGlobSet::new(["**/*.log", "dist/**"])?;
        assert!(set.is_match("logs/a.log"));
        assert!(set.is_match("dist/index.js"));
        assert!(!set.is_match("src/index.js"));

        let empty = PathGlobSet::new([""; 0])?;
        assert!(empty.is_empty());
        assert!(!empty.is_match("src/index.js"));
        assert!(!empty.is_match_dir(""));
        Ok(())
    }

    #[test]
    fn a_folder_matches_the_patterns_that_name_it() -> Result<(), PathGlobError> {
        let set = PathGlobSet::new(["build/**"])?;
        assert!(set.is_match_dir("build"));
        // A file named `build` is not in the folder `build`.
        assert!(!set.is_match("build"));

        // These match only what is in the folder.
        let set = PathGlobSet::new(["build/*", "build/**/*.js"])?;
        assert!(!set.is_match_dir("build"));
        assert!(set.is_match_dir("build/a"));

        // A trailing `/` names only folders.
        let glob = PathGlob::new("packages/*/")?;
        assert!(glob.is_match_dir("packages/a"));
        assert!(!glob.is_match("packages/a"));

        // The folder a pattern is matched from is the empty path.
        assert!(PathGlob::new("**")?.is_match_dir(""));
        Ok(())
    }

    #[test]
    fn literal_paths_are_those_spelled_out_in_full() -> Result<(), PathGlobError> {
        let cases: &[(&str, &[&str])] = &[
            ("dist/current", &["dist/current"]),
            ("dist/{a,b}", &["dist/a", "dist/b"]),
            ("dist/\\[a\\]", &["dist/[a]"]),
            ("dist/*", &[]),
            ("dist/**", &[]),
            ("**", &[]),
        ];
        for &(pattern, expected) in cases {
            let mut paths = PathGlob::new(pattern)?.literal_paths().collect::<Vec<_>>();
            paths.sort();
            assert_eq!(paths, expected, "{pattern:?}");
        }
        Ok(())
    }

    #[test]
    fn a_leading_bang_is_literal() -> Result<(), PathGlobError> {
        let set = PathGlobSet::new(["src/**", "!keep"])?;
        assert!(set.is_match("!keep"));
        assert!(!set.is_match("keep"));
        assert!(PathGlob::new("!keep")?.is_match("!keep"));
        Ok(())
    }

    #[test]
    fn invalid_pattern_names_the_pattern() {
        let error = PathGlobSet::new(["src/**", "dist/**", "lib/{a,b"]).unwrap_err();
        assert_eq!(error.to_string(), "invalid glob pattern 'lib/{a,b'");
        assert!(std::error::Error::source(&error).is_some());
    }

    #[test]
    fn split_prefix_cuts_before_the_first_variant_component() -> Result<(), PathGlobError> {
        let cases: &[(&str, &str, &str)] = &[
            ("src/**/*.ts", "src/", "**/*.ts"),
            ("src/index.ts", "src/index.ts", ""),
            ("**/*.ts", "", "**/*.ts"),
            ("../shared/dist/**", "../shared/dist/", "**"),
            ("./packages/*/src", "./packages/", "*/src"),
            ("src/a{b,c}/d", "src/", "a{b,c}/d"),
            ("packages/\\[lib\\]/src/*.ts", "packages/[lib]/src/", "*.ts"),
            ("/abs/*.ts", "/abs/", "*.ts"),
            ("!keep/*", "!keep/", "*"),
        ];
        for &(pattern, prefix, rest) in cases {
            let (got_prefix, got_rest) = split_prefix(pattern)?;
            assert_eq!((got_prefix.as_str(), got_rest.as_str()), (prefix, rest), "{pattern:?}");
        }
        assert!(split_prefix("src/{a,b").is_err());
        Ok(())
    }

    #[test]
    fn escape_round_trips_through_split_prefix() -> Result<(), PathGlobError> {
        for literal in ["packages/[lib]", "a{b,c}", "x*y?z", "!bang"] {
            let escaped = escape(literal);
            let (prefix, rest) = split_prefix(&escaped)?;
            assert_eq!((prefix.as_str(), rest.as_str()), (literal, ""));
            assert!(PathGlob::new(&escaped)?.is_match(literal), "{escaped} matches {literal}");
        }
        Ok(())
    }
}
