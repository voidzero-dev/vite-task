//! Glob matching for **package names** (flat strings, never paths).
//!
//! Backed by `globset` with path-separator handling disabled. As in pnpm, the
//! `/` in a scoped name is an ordinary character, so `*` matches `@scope/pkg`
//! and `*-utils` matches `@scope/my-utils`. Matching is case-sensitive on every
//! platform.

use globset::{GlobBuilder, GlobMatcher};

/// Error compiling a package name pattern.
#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct PackageNameGlobError(#[from] globset::Error);

/// Matches a package name against one glob pattern.
///
/// A leading `!` is an ordinary character here; callers handle exclusion.
#[derive(Debug, Clone)]
pub struct PackageNameGlob {
    matcher: GlobMatcher,
}

impl PackageNameGlob {
    /// Compiles `pattern` into a package name matcher.
    ///
    /// # Errors
    /// Returns an error if `pattern` is not a valid glob.
    pub fn new(pattern: &str) -> Result<Self, PackageNameGlobError> {
        let glob = GlobBuilder::new(pattern)
            .literal_separator(false)
            // Off by default on Windows, where `\` separates path components.
            .backslash_escape(true)
            .build()?;
        Ok(Self { matcher: glob.compile_matcher() })
    }

    /// Returns the pattern this glob was compiled from.
    #[must_use]
    pub fn pattern(&self) -> &str {
        self.matcher.glob().glob()
    }

    /// Returns whether the pattern has no glob syntax, so it can only match itself.
    #[must_use]
    pub fn is_literal(&self) -> bool {
        !self.pattern().contains(['*', '?', '[', '{', '\\'])
    }

    /// Returns whether `name` matches the pattern.
    #[must_use]
    pub fn is_match(&self, name: &str) -> bool {
        self.matcher.is_match(name)
    }
}

impl PartialEq for PackageNameGlob {
    fn eq(&self, other: &Self) -> bool {
        self.pattern() == other.pattern()
    }
}

#[cfg(test)]
mod tests {
    use super::PackageNameGlob;

    #[test]
    fn star_crosses_the_scope_separator() {
        for (pattern, matching, other) in [
            ("*", &["y", "@s/x"][..], &[][..]),
            ("*-utils", &["my-utils", "@acme/my-utils"], &["utils", "@acme/my-utils-extra"]),
            ("@*", &["@s/x"], &["y"]),
            ("@s/*", &["@s/x"], &["y", "@st/x"]),
            ("*/x", &["@s/x"], &["x", "@s/xx"]),
        ] {
            let glob = PackageNameGlob::new(pattern).unwrap();
            for name in matching {
                assert!(glob.is_match(name), "{pattern} should match {name}");
            }
            for name in other {
                assert!(!glob.is_match(name), "{pattern} should not match {name}");
            }
        }
    }

    #[test]
    fn matching_is_case_sensitive() {
        assert!(!PackageNameGlob::new("Foo*").unwrap().is_match("foo-bar"));
    }

    #[test]
    fn is_literal_without_glob_syntax() {
        assert!(PackageNameGlob::new("@scope/pkg.name").unwrap().is_literal());
        for pattern in ["@scope/*", "pk?", "pk[gh]", "{a,b}-utils", r"a\*"] {
            assert!(!PackageNameGlob::new(pattern).unwrap().is_literal(), "{pattern}");
        }
    }
}
