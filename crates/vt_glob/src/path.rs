//! Glob matching for filesystem **paths**.
//!
//! Backed by `globstar`. A path is matched as `/`-separated text: `*`, `?`
//! and classes stay within one component, and `**` matches any number of
//! whole components, zero included. A folder also matches a pattern that
//! names it as a folder, with a trailing `/` or a `**` that takes no
//! component: `dist/**` matches the folder `dist` as well as everything below
//! it, while `dist/*` matches only what is in it.
//!
//! Leading `!`s negate a pattern when they are odd in number, as globstar
//! reads them, and `\!` is a literal `!`. [`PathGlobSet`] and the other readers
//! of a list take them off with [`split_negation`], to sort the patterns into
//! includes and excludes; [`PathGlob`] and [`split_prefix`] read them as
//! globstar does.
//!
//! [`PathGlobSet`] matches a set where a negated pattern excludes what it
//! matches, whatever the order. [`PathGlob`] matches one pattern.

use std::fmt;

use globstar::{Glob, GlobError};
use vt_str::Str;

/// Error compiling a path glob pattern.
#[derive(Debug, thiserror::Error)]
#[error("invalid glob pattern '{pattern}'")]
pub struct PathGlobError {
    pub(crate) pattern: Str,
    /// What is wrong with it: a [`GlobError`], or why the walker refuses it.
    #[source]
    pub(crate) source: Box<dyn std::error::Error + Send + Sync>,
}

/// Splits the `!`s off the start of `pattern`, one of a list.
///
/// Returns whether there is an odd number of them, so the pattern excludes
/// what it matches, and the pattern after them. They cancel in pairs, as in
/// globstar, picomatch and npm's `workspaces`, so `!!a` includes `a`. A pattern
/// for a name that starts with `!` escapes it: `\!a` includes the name `!a`,
/// and `!\!a` excludes it.
#[must_use]
pub fn split_negation(pattern: &str) -> (bool, &str) {
    let rest = pattern.trim_start_matches('!');
    ((pattern.len() - rest.len()) % 2 == 1, rest)
}

/// Compiles the union of `patterns`, none of them negated.
///
/// # Panics
/// If `patterns` is empty.
pub(crate) fn compile<'p>(
    patterns: impl IntoIterator<Item = &'p str>,
) -> Result<Glob, PathGlobError> {
    let patterns = patterns.into_iter().collect::<Vec<_>>();
    assert!(!patterns.is_empty(), "compile needs at least one pattern");
    Glob::union(&patterns).map_err(|error| {
        let (index, source) = match error {
            GlobError::InMember { index, error } => (index, *error),
            error => (0, error),
        };
        PathGlobError { pattern: Str::from(patterns[index]), source: source.into() }
    })
}

/// One path glob pattern. Two compare equal when their pattern text does.
#[derive(Debug, Clone)]
pub struct PathGlob {
    glob: Glob,
    source: Str,
}

impl PathGlob {
    /// A pattern with an odd number of leading `!`s matches what the pattern
    /// after them doesn't.
    ///
    /// # Errors
    /// Returns an error if `pattern` is not a valid glob.
    pub fn new(pattern: &str) -> Result<Self, PathGlobError> {
        let glob = Glob::new(pattern).map_err(|source| PathGlobError {
            pattern: Str::from(pattern),
            source: source.into(),
        })?;
        Ok(Self { glob, source: Str::from(pattern) })
    }

    /// Whether `path`, `/`-separated, matches the pattern.
    #[must_use]
    pub fn is_match(&self, path: impl AsRef<[u8]>) -> bool {
        self.glob.is_match(path.as_ref())
    }

    /// Whether the folder at `path`, `/`-separated, matches the pattern: as
    /// [`Self::is_match`] does, or as a folder the pattern names (see the
    /// [module docs](self)).
    #[must_use]
    pub fn is_match_dir(&self, path: impl AsRef<[u8]>) -> bool {
        self.glob.match_dir(path.as_ref()).matches()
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

/// Matches filesystem paths against a set of glob patterns, with negation.
///
/// A pattern with an odd number of leading `!`s is an **exclude**, any other
/// pattern an **include** (see [`split_negation`]). A path matches when it
/// matches some include and no exclude, whatever order they come in: a later
/// include doesn't bring back what an exclude left out. This is how pnpm reads
/// the `packages` of `pnpm-workspace.yaml`, and how [`crate::env::EnvGlobSet`]
/// reads env patterns. A set with no include matches nothing, and the default
/// set has no patterns.
#[derive(Debug, Default)]
pub struct PathGlobSet {
    /// The union of the includes, if there are any. Boxed, as is `exclude`, so
    /// a set stays two pointers wide where it is held inline, as in a running
    /// task's tracking state.
    include: Option<Box<Glob>>,
    /// The union of the excludes, their `!`s taken off, if there are any.
    exclude: Option<Box<Glob>>,
}

impl PathGlobSet {
    /// # Errors
    /// Returns an error if any glob pattern is invalid.
    pub fn new<I>(match_patterns: I) -> Result<Self, PathGlobError>
    where
        I: IntoIterator,
        I::Item: AsRef<str>,
    {
        let patterns = match_patterns.into_iter().collect::<Vec<_>>();
        let (mut include, mut exclude) = (Vec::new(), Vec::new());
        for pattern in &patterns {
            let (negated, pattern) = split_negation(pattern.as_ref());
            if negated { &mut exclude } else { &mut include }.push(pattern);
        }
        let union = |patterns: Vec<&str>| {
            if patterns.is_empty() {
                Ok(None)
            } else {
                compile(patterns).map(|glob| Some(Box::new(glob)))
            }
        };
        Ok(Self { include: union(include)?, exclude: union(exclude)? })
    }

    /// Whether the set has no patterns, so it matches nothing.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.include.is_none() && self.exclude.is_none()
    }

    /// Whether `path`, `/`-separated, matches the set.
    #[must_use]
    pub fn is_match(&self, path: impl AsRef<[u8]>) -> bool {
        let path = path.as_ref();
        self.matches(|glob| glob.is_match(path))
    }

    /// Whether the folder at `path`, `/`-separated, matches the set, each
    /// pattern as in [`PathGlob::is_match_dir`].
    #[must_use]
    pub fn is_match_dir(&self, path: impl AsRef<[u8]>) -> bool {
        let path = path.as_ref();
        self.matches(|glob| glob.match_dir(path).matches())
    }

    fn matches(&self, matches: impl Fn(&Glob) -> bool) -> bool {
        self.include.as_deref().is_some_and(&matches)
            && !self.exclude.as_deref().is_some_and(&matches)
    }
}

/// `pattern` split into its literal path prefix and the glob that follows.
///
/// The cut comes before the first component that holds a wildcard, a class or
/// a brace. The prefix is the literal components before it as a path, escapes
/// resolved, empty or ending in `/`; the rest is the pattern from that component
/// on. When every component is literal, the prefix is the whole pattern and the
/// rest is empty. The leading `!`s are split off first: `negated` says whether
/// they are odd in number, and the prefix and rest are of the pattern after
/// them.
///
/// `src/**/*.ts` splits into `src/` and `**/*.ts`, and `src/index.ts` is all
/// prefix. Braces are not expanded: `{src,lib}/*.ts` has no prefix. `!dist/*`
/// is negated, with `dist/` and `*`.
///
/// # Errors
/// Returns an error if `pattern` is not a valid glob.
pub fn split_prefix(pattern: &str) -> Result<Split<'_>, PathGlobError> {
    globstar::split_prefix(pattern)
        .map_err(|source| PathGlobError { pattern: Str::from(pattern), source: source.into() })
}

/// A pattern split by [`split_prefix`].
pub use globstar::Split;
/// `text` with a backslash before every byte a glob would read as syntax,
/// so a pattern matches it as written. On Windows each `\` of a path becomes
/// `/`.
pub use globstar::escape;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_match_ignores_node_modules() -> Result<(), PathGlobError> {
        let patterns = vec![
            // ignore all paths
            "**/*",
            // keep node_modules directories themselves
            "!**/node_modules",
            "!node_modules",
            // keep lock files and package.json
            "!**/package.json",
            "!**/package-lock.json",
            "!**/yarn.lock",
            "!**/pnpm-lock.yaml",
        ];
        let ignores = PathGlobSet::new(&patterns)?;

        // Should ignore paths inside node_modules
        assert!(ignores.is_match("node_modules/react/index.js"));
        assert!(ignores.is_match("apps/web/node_modules/react/index.js"));
        assert!(ignores.is_match("packages/cli/node_modules/@types/node/index.d.ts"));

        // Should ignore paths outside node_modules
        assert!(ignores.is_match("src/index.js"));
        assert!(ignores.is_match("tsbuildinfo.json"));

        // Should NOT ignore node_modules directories themselves (due to negation)
        assert!(!ignores.is_match("node_modules"));
        assert!(!ignores.is_match("apps/web/node_modules"));
        assert!(!ignores.is_match("packages/cli/node_modules"));

        // Should NOT ignore lock files and package.json
        assert!(!ignores.is_match("package.json"));
        assert!(!ignores.is_match("apps/web/package.json"));
        assert!(!ignores.is_match("package-lock.json"));
        assert!(!ignores.is_match("apps/web/yarn.lock"));
        assert!(!ignores.is_match("pnpm-lock.yaml"));
        assert!(!ignores.is_match("node_modules/react/package.json"));

        Ok(())
    }

    #[test]
    fn test_match_ignores_with_file_patterns() -> Result<(), PathGlobError> {
        let patterns = vec!["*.log", "**/*.tmp", "!important.log"];
        let ignores = PathGlobSet::new(&patterns)?;

        // Should ignore matching files
        assert!(ignores.is_match("debug.log"));
        assert!(ignores.is_match("error.log"));
        assert!(ignores.is_match("temp/file.tmp"));
        assert!(ignores.is_match("deep/nested/path/cache.tmp"));
        assert!(ignores.is_match(Str::from("deep/nested/path/cache.tmp").as_str()));
        assert!(ignores.is_match(b"deep/nested/path/cache.tmp"));

        // Should NOT ignore negated patterns
        assert!(!ignores.is_match("important.log"));

        // Should NOT ignore non-matching files
        assert!(!ignores.is_match("file.txt"));
        assert!(!ignores.is_match("logs/file.txt"));

        Ok(())
    }

    #[test]
    fn test_match_ignores_directory_patterns() -> Result<(), PathGlobError> {
        let patterns = vec!["dist/**", "build/**", "!dist/public/**"];
        let ignores = PathGlobSet::new(&patterns)?;

        // Should ignore paths in dist and build
        assert!(ignores.is_match("dist/bundle.js"));
        assert!(ignores.is_match("dist/assets/style.css"));
        assert!(ignores.is_match("build/output.js"));
        assert!(ignores.is_match("build/assets/image.png"));

        // Should NOT ignore negated paths
        assert!(!ignores.is_match("dist/public/index.html"));
        assert!(!ignores.is_match("dist/public/assets/logo.png"));

        // Should NOT ignore paths outside target directories
        assert!(!ignores.is_match("src/index.js"));
        assert!(!ignores.is_match("public/index.html"));

        Ok(())
    }

    #[test]
    fn test_match_ignores_complex_patterns() -> Result<(), PathGlobError> {
        let patterns = vec![
            "**/*.test.js",
            "**/*.spec.ts",
            "**/test/**",
            "**/tests/**",
            "!**/integration/tests/**",
        ];
        let ignores = PathGlobSet::new(&patterns)?;

        // Should ignore test files
        assert!(ignores.is_match("src/utils.test.js"));
        assert!(ignores.is_match("components/Button.spec.ts"));
        assert!(ignores.is_match("lib/test/helper.js"));
        assert!(ignores.is_match("src/tests/unit/math.js"));

        // Should NOT ignore negated patterns
        assert!(!ignores.is_match("integration/tests/e2e.js"));
        assert!(!ignores.is_match("integration/tests/api/user.js"));

        // Should NOT ignore non-test files
        assert!(!ignores.is_match("src/index.js"));
        assert!(!ignores.is_match("lib/utils.js"));

        Ok(())
    }

    #[test]
    fn test_match_ignores_empty_patterns() -> Result<(), PathGlobError> {
        let patterns: Vec<&str> = vec![];
        let ignores = PathGlobSet::new(&patterns)?;

        // Should not ignore anything with empty patterns
        assert!(!ignores.is_match("node_modules/package.json"));
        assert!(!ignores.is_match("src/index.js"));
        assert!(!ignores.is_match("dist/bundle.js"));

        Ok(())
    }

    #[test]
    fn test_match_ignores_with_wildcards() -> Result<(), PathGlobError> {
        let patterns = vec!["*.{js,ts,jsx,tsx}", "!index.js", "!main.ts"];
        let ignores = PathGlobSet::new(&patterns)?;

        // Should ignore matching extensions
        assert!(ignores.is_match("utils.js"));
        assert!(ignores.is_match("component.tsx"));
        assert!(ignores.is_match("service.ts"));
        assert!(ignores.is_match("App.jsx"));

        // Should NOT ignore negated files
        assert!(!ignores.is_match("index.js"));
        assert!(!ignores.is_match("main.ts"));

        // Should NOT ignore other extensions
        assert!(!ignores.is_match("styles.css"));
        assert!(!ignores.is_match("data.json"));

        Ok(())
    }

    #[test]
    fn test_match_ignores_dotfiles() -> Result<(), PathGlobError> {
        let patterns = vec![".*", "!.gitignore", "!.env.example"];
        let ignores = PathGlobSet::new(&patterns)?;

        // Should ignore dotfiles
        assert!(ignores.is_match(".env"));
        assert!(ignores.is_match(".DS_Store"));
        assert!(ignores.is_match(".vscode"));

        // Should NOT ignore negated dotfiles
        assert!(!ignores.is_match(".gitignore"));
        assert!(!ignores.is_match(".env.example"));

        // Should NOT ignore regular files
        assert!(!ignores.is_match("README.md"));
        assert!(!ignores.is_match("src/index.js"));

        Ok(())
    }

    #[test]
    fn test_match_ignores_root_patterns() -> Result<(), PathGlobError> {
        let patterns = vec![
            "**/dist", // Match dist at any level
            "!dist/public",
            "**/node_modules",
        ];
        let ignores = PathGlobSet::new(&patterns)?;
        // Patterns match at any level
        assert!(ignores.is_match("dist"));
        assert!(ignores.is_match("src/dist")); // Also matches nested

        // Negation works
        assert!(!ignores.is_match("dist/public"));

        // Node_modules patterns
        assert!(ignores.is_match("node_modules"));
        assert!(ignores.is_match("src/node_modules"));
        assert!(ignores.is_match("packages/app/node_modules"));

        Ok(())
    }

    #[test]
    fn test_match_ignores_mixed_patterns() -> Result<(), PathGlobError> {
        let patterns = vec![
            "**/*.log", // Match .log files at any depth
            "**/temp/**",
            "node_modules/**",
            "!**/temp/keep/**",
            "!debug.log",
        ];
        let ignores = PathGlobSet::new(&patterns)?;

        // Test various patterns together
        assert!(ignores.is_match("error.log"));
        assert!(ignores.is_match("src/app.log"));
        assert!(!ignores.is_match("debug.log")); // Negated

        assert!(ignores.is_match("temp/file.txt"));
        assert!(ignores.is_match("src/temp/cache.dat"));
        assert!(!ignores.is_match("temp/keep/important.txt")); // Negated

        assert!(ignores.is_match("node_modules/react/index.js"));
        assert!(ignores.is_match("node_modules/@types/node/index.d.ts"));

        assert!(!ignores.is_match("src/index.js"));
        assert!(!ignores.is_match("package.json"));

        Ok(())
    }

    #[expect(clippy::disallowed_types, reason = "tests that new accepts various argument types")]
    #[test]
    fn test_generic_api_with_different_types() -> Result<(), PathGlobError> {
        // Test with Vec<&str>
        let patterns_str = vec!["*.log", "!important.log"];
        let ignores_str = PathGlobSet::new(&patterns_str)?;
        assert!(ignores_str.is_match("debug.log"));
        assert!(!ignores_str.is_match("important.log"));

        // Test with Vec<String>
        let patterns_string = vec![String::from("*.tmp"), String::from("!keep.tmp")];
        let ignores_string = PathGlobSet::new(&patterns_string)?;
        assert!(ignores_string.is_match("temp.tmp"));
        assert!(!ignores_string.is_match("keep.tmp"));

        // Test with Vec<Str>
        let patterns_vt_str = vec![Str::from("*.rs"), Str::from("!main.rs")];
        let ignores_vt_str = PathGlobSet::new(&patterns_vt_str)?;
        assert!(ignores_vt_str.is_match("lib.rs"));
        assert!(!ignores_vt_str.is_match("main.rs"));

        // Test with array
        let patterns_array = ["build/**", "!build/dist/**"];
        let ignores_array = PathGlobSet::new(patterns_array)?;
        assert!(ignores_array.is_match("build/src/main.js"));
        assert!(!ignores_array.is_match("build/dist/bundle.js"));

        // Test with iterator
        let patterns_iter = ["*.md", "!README.md"].iter();
        let ignores_iter = PathGlobSet::new(patterns_iter)?;
        assert!(ignores_iter.is_match("CHANGELOG.md"));
        assert!(!ignores_iter.is_match("README.md"));

        Ok(())
    }

    #[test]
    fn an_exclude_wins_whatever_the_order() -> Result<(), PathGlobError> {
        // An include after an exclude doesn't bring back what it left out.
        let set = PathGlobSet::new(["logs/**", "!logs/important.log", "logs/important.log"])?;
        assert!(set.is_match("logs/error.log"));
        assert!(set.is_match("logs/src/app.log"));
        assert!(!set.is_match("logs/important.log"));

        let set = PathGlobSet::new(["!logs/important.log", "logs/**"])?;
        assert!(set.is_match("logs/error.log"));
        assert!(!set.is_match("logs/important.log"));

        // Excludes alone match nothing.
        let set = PathGlobSet::new(["!logs/important.log"])?;
        assert!(!set.is_empty());
        assert!(!set.is_match("logs/important.log"));
        assert!(!set.is_match("src/index.ts"));

        Ok(())
    }

    #[test]
    fn a_folder_matches_the_patterns_that_name_it() -> Result<(), PathGlobError> {
        let set = PathGlobSet::new(["build/**", "!build/keep/**"])?;
        assert!(set.is_match_dir("build"));
        assert!(set.is_match("build/out.js"));
        assert!(set.is_match_dir("build/assets"));
        assert!(!set.is_match_dir("build/keep"));
        assert!(!set.is_match("build/keep/a.js"));
        assert!(!set.is_match_dir("builds"));
        // A file named `build` is not in the folder `build`.
        assert!(!set.is_match("build"));

        // These match only what is in the folder.
        let set = PathGlobSet::new(["build/*", "build/**/*.js"])?;
        assert!(!set.is_match_dir("build"));
        assert!(set.is_match("build/a"));
        assert!(set.is_match_dir("build/a"));

        assert!(PathGlob::new("**")?.is_match(""));
        assert!(PathGlob::new("**")?.is_match_dir(""));
        assert!(PathGlob::new("packages/{a,b}/**")?.is_match_dir("packages/b"));
        assert!(PathGlob::new("packages/{a,b}/")?.is_match_dir("packages/a"));
        assert!(!PathGlob::new("packages/{a,b}/")?.is_match("packages/a"));
        Ok(())
    }

    #[test]
    fn leading_bangs_cancel_in_pairs_and_an_escaped_one_is_literal() -> Result<(), PathGlobError> {
        let set = PathGlobSet::new(["!!keep"])?;
        assert!(set.is_match("keep"));
        assert!(!set.is_match("!keep"));

        let set = PathGlobSet::new(["**", "!!!keep"])?;
        assert!(!set.is_match("keep"));
        assert!(set.is_match("!keep"));

        // `\!` names a leading `!`.
        let set = PathGlobSet::new(["**", "!\\!keep"])?;
        assert!(!set.is_match("!keep"));
        assert!(set.is_match("keep"));
        assert!(PathGlobSet::new(["\\!keep"])?.is_match("!keep"));
        assert!(PathGlob::new("\\!keep")?.is_match("!keep"));

        // One pattern reads its `!`s as globstar does.
        let glob = PathGlob::new("!keep")?;
        assert!(!glob.is_match("keep"));
        assert!(glob.is_match("other"));
        assert!(PathGlob::new("!!keep")?.is_match("keep"));
        Ok(())
    }

    #[test]
    fn split_negation_counts_leading_bangs() {
        let cases = [
            ("a", false, "a"),
            ("!a", true, "a"),
            ("!!a", false, "a"),
            ("!!!a", true, "a"),
            ("\\!a", false, "\\!a"),
            ("!\\!a", true, "\\!a"),
            ("a!", false, "a!"),
            ("", false, ""),
        ];
        for (pattern, negated, rest) in cases {
            assert_eq!(split_negation(pattern), (negated, rest), "{pattern:?}");
        }
    }

    #[test]
    fn invalid_pattern_names_the_pattern() {
        let error = PathGlobSet::new(["src/**", "!dist/**", "!lib/{a,b"]).unwrap_err();
        assert_eq!(error.to_string(), "invalid glob pattern 'lib/{a,b'");
        assert!(std::error::Error::source(&error).is_some());
    }

    #[test]
    fn split_prefix_cuts_before_the_first_variant_component() -> Result<(), PathGlobError> {
        let cases: &[(&str, &str, &str)] = &[
            ("src/**/*.ts", "src/", "**/*.ts"),
            ("src/index.ts", "src/index.ts", ""),
            ("**/*.ts", "", "**/*.ts"),
            ("*", "", "*"),
            ("../shared/dist/**", "../shared/dist/", "**"),
            ("./packages/*/src", "./packages/", "*/src"),
            ("src/a{b,c}/d", "src/", "a{b,c}/d"),
            ("src/{a/b,c}", "src/", "{a/b,c}"),
            ("packages/\\[lib\\]/src/*.ts", "packages/[lib]/src/", "*.ts"),
            ("a]b/c}d/*", "a]b/c}d/", "*"),
            ("/abs/*.ts", "/abs/", "*.ts"),
            ("/*.ts", "/", "*.ts"),
            ("\\!keep/*", "!keep/", "*"),
        ];
        for &(pattern, prefix, rest) in cases {
            let split = split_prefix(pattern)?;
            assert_eq!((&*split.prefix, &*split.rest), (prefix, rest), "{pattern:?}");
            assert!(!split.negated, "{pattern:?}");
        }
        assert!(split_prefix("src/{a,b").is_err());
        Ok(())
    }

    #[test]
    fn split_prefix_splits_negation_off_first() -> Result<(), PathGlobError> {
        let cases = [
            ("!dist/*", true, "dist/", "*"),
            ("!!dist/*", false, "dist/", "*"),
            ("!\\!keep/*", true, "!keep/", "*"),
            ("!src/index.ts", true, "src/index.ts", ""),
        ];
        for (pattern, negated, prefix, rest) in cases {
            let split = split_prefix(pattern)?;
            assert_eq!(
                (split.negated, &*split.prefix, &*split.rest),
                (negated, prefix, rest),
                "{pattern:?}"
            );
        }
        assert!(split_prefix("!").is_err());
        Ok(())
    }

    #[test]
    fn escape_round_trips_through_split_prefix() -> Result<(), PathGlobError> {
        for literal in ["packages/[lib]", "a{b,c}", "x*y?z", "!bang", "plain/path"] {
            let escaped = escape(literal);
            let split = split_prefix(&escaped)?;
            assert_eq!((split.negated, &*split.prefix, &*split.rest), (false, literal, ""));
            assert!(PathGlob::new(&escaped)?.is_match(literal), "{escaped} matches {literal}");
        }
        assert_eq!(escape("packages/[lib]"), "packages/\\[lib\\]");
        // On Windows a `\` in a path is a separator, and escape writes it `/`.
        let escaped = escape("back\\slash");
        let split = split_prefix(&escaped)?;
        assert_eq!(split.prefix, if cfg!(windows) { "back/slash" } else { "back\\slash" });
        Ok(())
    }
}
