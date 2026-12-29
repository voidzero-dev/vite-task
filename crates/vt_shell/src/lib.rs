use std::{collections::BTreeMap, fmt::Display, ops::Range};

use brush_parser::{
    Parser, ParserImpl, ParserOptions,
    ast::{
        AndOr, Assignment, AssignmentName, AssignmentValue, Command, CommandPrefix,
        CommandPrefixOrSuffixItem, CommandSuffix, CompoundListItem, Pipeline, Program,
        SeparatorOperator, SimpleCommand, SourceLocation, Word,
    },
    word::{WordPiece, WordPieceWithSource},
};
use serde::{Deserialize, Serialize};
use vt_casefold::EnvName;
use vt_str::Str;

/// "FOO=BAR program arg1 arg2"
#[derive(Serialize, Deserialize, Debug, PartialEq, Eq, Clone)]
pub struct TaskParsedCommand {
    /// Later assignments override earlier ones with the same name under the
    /// platform's rules; the first spelling is kept.
    pub envs: BTreeMap<EnvName<Str>, Str>,
    pub program: Str,
    pub args: Vec<Str>,
    /// Whether the program or an argument has an unquoted glob, which a POSIX
    /// shell would expand. `program` and `args` hold the pattern itself.
    #[serde(default)]
    pub has_unquoted_glob: bool,
}

impl Display for TaskParsedCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // BTreeMap ensures stable iteration order
        for (name, value) in &self.envs {
            Display::fmt(
                &format_args!("{}={} ", name.inner(), shell_escape::escape(value.as_str().into())),
                f,
            )?;
        }
        Display::fmt(&shell_escape::escape(self.program.as_str().into()), f)?;
        for arg in &self.args {
            Display::fmt(" ", f)?;
            Display::fmt(&shell_escape::escape(arg.as_str().into()), f)?;
        }

        Ok(())
    }
}

/// Parser options matching those used in [`try_parse_as_and_list`].
const PARSER_OPTIONS: ParserOptions = ParserOptions {
    enable_extended_globbing: false,
    posix_mode: true,
    sh_mode: true,
    tilde_expansion_at_word_start: false,
    tilde_expansion_after_colon: false,
    parser_impl: ParserImpl::Peg,
};

/// Remove shell quoting from a word value, respecting quoting context.
///
/// Uses `brush_parser::word::parse` to properly handle nested quoting
/// (e.g. single quotes inside double quotes are preserved as literal characters).
/// Returns `None` if the word contains expansions that cannot be statically resolved
/// (parameter expansion, command substitution, arithmetic).
fn unquote(word: &Word) -> Option<Str> {
    let Word { value, loc: _ } = word;
    let pieces = brush_parser::word::parse(value.as_str(), &PARSER_OPTIONS).ok()?;
    let mut result = Str::with_capacity(value.len());
    flatten_pieces(&pieces, &mut result)?;
    Some(result)
}

/// Recursively extract literal text from parsed word pieces.
///
/// Returns `None` if any piece requires runtime expansion.
fn flatten_pieces(pieces: &[WordPieceWithSource], result: &mut Str) -> Option<()> {
    for piece in pieces {
        match &piece.piece {
            WordPiece::Text(s) | WordPiece::SingleQuotedText(s) | WordPiece::AnsiCQuotedText(s) => {
                result.push_str(s);
            }
            // EscapeSequence contains the raw sequence (e.g. `\"` as two chars);
            // the escaped character is everything after the leading backslash.
            WordPiece::EscapeSequence(s) => {
                result.push_str(s.strip_prefix('\\').unwrap_or(s));
            }
            WordPiece::DoubleQuotedSequence(inner)
            | WordPiece::GettextDoubleQuotedSequence(inner) => {
                flatten_pieces(inner, result)?;
            }
            // Tilde prefix, parameter expansion, command substitution, arithmetic
            // cannot be statically resolved — bail out.
            _ => return None,
        }
    }
    Some(())
}

/// Finds globs that a POSIX shell would expand in one word.
///
/// This may report a word that isn't quite a glob, such as `[a/b]`. That is
/// harmless, because the shell then leaves the word as it is.
#[derive(Default)]
struct GlobDetector {
    in_bracket: bool,
}

impl GlobDetector {
    fn has_unquoted_glob(word: &Word) -> bool {
        brush_parser::word::parse(word.value.as_str(), &PARSER_OPTIONS).is_ok_and(|pieces| {
            let mut detector = Self::default();
            // Quoted and escaped characters are separate pieces, never `Text`.
            pieces.iter().any(|piece| match &piece.piece {
                WordPiece::Text(text) => detector.push(text),
                _ => false,
            })
        })
    }

    fn push(&mut self, text: &str) -> bool {
        for char in text.chars() {
            match char {
                '*' | '?' => return true,
                '[' => self.in_bracket = true,
                ']' if self.in_bracket => return true,
                _ => {}
            }
        }
        false
    }
}

fn pipeline_to_command(pipeline: &Pipeline) -> Option<(TaskParsedCommand, Range<usize>)> {
    let location = pipeline.location()?;
    // brush-parser reports UTF-8 byte offsets into the parsed command string.
    let range = location.start.byte_offset..location.end.byte_offset;

    let Pipeline { timed: None, bang: false, seq } = pipeline else {
        return None;
    };
    let [Command::Simple(simple_command)] = seq.as_slice() else {
        return None;
    };
    let SimpleCommand { prefix, word_or_name: Some(program), suffix } = simple_command else {
        return None;
    };
    let mut envs = BTreeMap::<EnvName<Str>, Str>::new();
    if let Some(prefix) = prefix {
        let CommandPrefix(items) = prefix;
        for item in items {
            let CommandPrefixOrSuffixItem::AssignmentWord(
                Assignment { name, value, append: false, loc: _ },
                _,
            ) = item
            else {
                return None;
            };
            let AssignmentName::VariableName(name) = name else {
                return None;
            };
            let AssignmentValue::Scalar(value) = value else {
                return None;
            };
            envs.insert(EnvName::new(Str::from(name.as_str())), unquote(value)?);
        }
    }
    // Assignment values aren't checked: a shell doesn't expand globs in them.
    let mut has_unquoted_glob = GlobDetector::has_unquoted_glob(program);
    let mut args = Vec::<Str>::new();
    if let Some(CommandSuffix(suffix_items)) = suffix {
        for suffix_item in suffix_items {
            let CommandPrefixOrSuffixItem::Word(word) = suffix_item else {
                return None;
            };
            has_unquoted_glob |= GlobDetector::has_unquoted_glob(word);
            args.push(unquote(word)?);
        }
    }
    Some((TaskParsedCommand { envs, program: unquote(program)?, args, has_unquoted_glob }, range))
}

/// Parses `cmd` as simple commands joined by `&&`.
///
/// Each command is returned with its byte range in `cmd`.
#[must_use]
pub fn try_parse_as_and_list(cmd: &str) -> Option<Vec<(TaskParsedCommand, Range<usize>)>> {
    let mut parser = Parser::new(cmd.as_bytes(), &PARSER_OPTIONS);
    let Program { complete_commands } = parser.parse_program().ok()?;
    let [compound_list] = complete_commands.as_slice() else {
        return None;
    };
    let [CompoundListItem(and_or_list, SeparatorOperator::Sequence)] = compound_list.0.as_slice()
    else {
        return None;
    };

    let mut commands = Vec::<(TaskParsedCommand, Range<usize>)>::new();
    commands.push(pipeline_to_command(&and_or_list.first)?);
    for and_or in &and_or_list.additional {
        let AndOr::And(pipeline) = and_or else {
            return None;
        };
        commands.push(pipeline_to_command(pipeline)?);
    }
    Some(commands)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(name: &str) -> EnvName<Str> {
        EnvName::new(Str::from(name))
    }

    #[test]
    fn test_parse_single_command() {
        let source = r"A=B hello world";
        let list = try_parse_as_and_list(source).unwrap();
        assert_eq!(list.len(), 1);
        let (cmd, range) = &list[0];
        assert_eq!(&source[range.clone()], source);
        assert_eq!(
            cmd,
            &TaskParsedCommand {
                envs: [(env("A"), "B".into())].into(),
                program: "hello".into(),
                args: vec!["world".into()],
                has_unquoted_glob: false
            }
        );
    }

    #[test]
    fn test_parse_command() {
        let source = r#"A=B hello world && FOO="BE\"R" program "arg1" "arg\"2" && zzz"#;
        let list = try_parse_as_and_list(source).unwrap();

        let commands = list.iter().map(|(cmd, _)| cmd).collect::<Vec<_>>();
        assert_eq!(
            commands,
            vec![
                &TaskParsedCommand {
                    envs: [(env("A"), "B".into())].into(),
                    program: "hello".into(),
                    args: vec!["world".into()],
                    has_unquoted_glob: false
                },
                &TaskParsedCommand {
                    envs: [(env("FOO"), "BE\"R".into())].into(),
                    program: "program".into(),
                    args: vec!["arg1".into(), "arg\"2".into()],
                    has_unquoted_glob: false
                },
                &TaskParsedCommand {
                    envs: [].into(),
                    program: "zzz".into(),
                    args: vec![],
                    has_unquoted_glob: false
                }
            ]
        );

        let substrs = list.iter().map(|(_, range)| &source[range.clone()]).collect::<Vec<_>>();

        assert_eq!(
            substrs,
            vec!["A=B hello world", r#"FOO="BE\"R" program "arg1" "arg\"2""#, "zzz"]
        );
    }

    #[test]
    fn command_ranges_are_byte_ranges_after_multi_byte_characters() {
        // `あ` is 3 bytes, `é` is 2 bytes, and `🎉` is 4 bytes in UTF-8, so
        // character and byte positions diverge after each of them.
        let source = "echo ああ && FOO=é echo 🎉 && echo done";
        let list = try_parse_as_and_list(source).unwrap();

        let substrs = list.iter().map(|(_, range)| source.get(range.clone())).collect::<Vec<_>>();
        assert_eq!(substrs, [Some("echo ああ"), Some("FOO=é echo 🎉"), Some("echo done")]);
    }

    #[test]
    fn test_task_parsed_command_stable_env_ordering() {
        // Test that environment variables maintain stable ordering
        let cmd = TaskParsedCommand {
            envs: [
                (env("ZEBRA"), "last".into()),
                (env("ALPHA"), "first".into()),
                (env("MIDDLE"), "middle".into()),
            ]
            .into(),
            program: "test".into(),
            args: vec![],
            has_unquoted_glob: false,
        };

        // Convert to string multiple times and verify it's always the same
        let str1 = cmd.to_string();
        let str2 = cmd.to_string();
        let str3 = cmd.to_string();

        assert_eq!(str1, str2);
        assert_eq!(str2, str3);

        // Verify the order is alphabetical (BTreeMap sorts by key)
        assert!(str1.starts_with("ALPHA=first MIDDLE=middle ZEBRA=last"));
    }

    #[test]
    fn test_unquote_preserves_nested_quotes() {
        // Single quotes inside double quotes are preserved
        let cmd = r#"echo "hello 'world'""#;
        let list = try_parse_as_and_list(cmd).unwrap();
        assert_eq!(list[0].0.args[0].as_str(), "hello 'world'");

        // Double quotes inside single quotes are preserved
        let cmd = r#"echo 'hello "world"'"#;
        let list = try_parse_as_and_list(cmd).unwrap();
        assert_eq!(list[0].0.args[0].as_str(), "hello \"world\"");

        // Backslash escaping in double quotes
        let cmd = r#"echo "hello\"world""#;
        let list = try_parse_as_and_list(cmd).unwrap();
        assert_eq!(list[0].0.args[0].as_str(), "hello\"world");

        // Backslash escaping outside quotes
        let cmd = r"echo hello\ world";
        let list = try_parse_as_and_list(cmd).unwrap();
        assert_eq!(list[0].0.args[0].as_str(), "hello world");
    }

    #[test]
    fn test_flatten_pieces_recursion() {
        fn parse_and_flatten(input: &str) -> Option<Str> {
            let pieces = brush_parser::word::parse(input, &PARSER_OPTIONS).ok()?;
            let mut result = Str::default();
            flatten_pieces(&pieces, &mut result)?;
            Some(result)
        }

        // DoubleQuotedSequence containing Text + EscapeSequence + Text
        assert_eq!(parse_and_flatten(r#""hello\"world""#).unwrap(), "hello\"world");

        // DoubleQuotedSequence with single quotes preserved as literal text
        assert_eq!(parse_and_flatten(r#""it's a 'test'""#).unwrap(), "it's a 'test'");

        // Nested escape sequences inside double quotes
        assert_eq!(parse_and_flatten(r#""a\\b""#).unwrap(), "a\\b");

        // DoubleQuotedSequence bails on parameter expansion inside
        assert!(parse_and_flatten(r#""hello $VAR""#).is_none());

        // DoubleQuotedSequence bails on command substitution inside
        assert!(parse_and_flatten(r#""hello $(cmd)""#).is_none());
    }

    #[test]
    fn finds_unquoted_globs() {
        for (cmd, expected) in [
            ("rm *.txt", true),
            ("tool packages/?/src", true),
            ("tool packages/[ab]/src", true),
            ("tool packages/[!ab]/src", true),
            ("tool [\"a b\"]", true),
            ("tool --include=*", true),
            ("tool 'packages'/*", true),
            ("packages/*/bin --help", true),
            ("tool plain", false),
            ("tool '*.txt'", false),
            (r#"tool "packages/*/src""#, false),
            (r"tool \*.txt", false),
            (r"tool \[ab\]", false),
            ("tool a[b", false),
            ("tool a]b", false),
            ("tool a[ b]", false),
            ("PATTERN=* tool", false),
        ] {
            let list = try_parse_as_and_list(cmd).unwrap();
            assert_eq!(list[0].0.has_unquoted_glob, expected, "{cmd}");
        }
    }

    #[test]
    fn unquoted_globs_are_reported_per_command() {
        let list = try_parse_as_and_list("tool a && tool *.txt && tool b").unwrap();
        let globs = list.iter().map(|(cmd, _)| cmd.has_unquoted_glob).collect::<Vec<_>>();
        assert_eq!(globs, [false, true, false]);
        assert_eq!(list[1].0.args, ["*.txt"]);
    }

    #[test]
    fn test_parse_urllib_prepare() {
        let cmd = r#"node -e "const v = parseInt(process.versions.node, 10); if (v >= 20) require('child_process').execSync('vp config', {stdio: 'inherit'});""#;
        let result = try_parse_as_and_list(cmd);
        let (parsed, _) = &result.as_ref().unwrap()[0];
        // Single quotes inside double quotes must be preserved as literal characters
        assert_eq!(
            parsed.args[1].as_str(),
            "const v = parseInt(process.versions.node, 10); if (v >= 20) require('child_process').execSync('vp config', {stdio: 'inherit'});"
        );
    }

    #[test]
    fn later_assignments_override_earlier_ones() {
        let parsed = try_parse_as_and_list("Foo=first FOO=last program").unwrap();
        let envs: Vec<_> = parsed[0]
            .0
            .envs
            .iter()
            .map(|(name, value)| (name.inner().as_str(), value.as_str()))
            .collect();
        if cfg!(windows) {
            assert_eq!(envs, [("Foo", "last")]);
        } else {
            assert_eq!(envs, [("FOO", "last"), ("Foo", "first")]);
        }
    }
}
