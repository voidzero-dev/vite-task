mod redact;

use std::{
    collections::BTreeMap,
    env::{self, join_paths, split_paths},
    ffi::OsStr,
    io::Write,
    sync::{Arc, Mutex, mpsc},
    time::Duration,
};

use cp_r::CopyOptions;
use redact::redact_e2e_output;
use vec1::Vec1;
use vt_path::{AbsolutePath, AbsolutePathBuf, RelativePathBuf};
use vt_pty_terminal::{geo::ScreenSize, terminal::CommandBuilder};
use vt_pty_terminal_test::TestTerminal;
use vt_str::Str;
use vt_workspace::find_workspace_root;

/// Timeout for each step in e2e tests.
/// Windows CI and `x86_64` macOS CI need longer for process and browser startup.
const STEP_TIMEOUT: Duration =
    if cfg!(any(windows, all(target_os = "macos", target_arch = "x86_64"))) {
        Duration::from_secs(60)
    } else {
        Duration::from_secs(20)
    };

/// Screen size for the PTY terminal. Large enough to avoid line wrapping
/// unless a step narrows it with `cols`.
const SCREEN_SIZE: ScreenSize = ScreenSize { rows: 500, cols: 500 };

#[derive(serde::Deserialize, Debug)]
#[serde(untagged)]
enum Step {
    /// Shorthand: `["vt", "run", "build"]`
    Simple(Vec1<Str>),
    /// Detailed: `{ argv = ["vt", "run"], comment = "cache miss", ... }`
    Detailed(StepConfig),
}

#[derive(serde::Deserialize, Debug)]
#[serde(deny_unknown_fields)]
struct StepConfig {
    argv: Vec1<Str>,
    /// Optional working directory for this step, relative to the staged fixture root.
    /// Defaults to the case-level `cwd`.
    #[serde(default)]
    cwd: Option<RelativePathBuf>,
    /// Shown under the step's heading in the snapshot.
    #[serde(default)]
    comment: Option<Str>,
    /// Extra environment variables set for this step.
    #[serde(default)]
    envs: Vec<(Str, Str)>,
    /// Terminal width in columns, defaulting to [`SCREEN_SIZE`]'s. The height
    /// stays the same, so output still never scrolls off the screen.
    #[serde(default)]
    cols: Option<u16>,
    #[serde(default)]
    interactions: Vec<Interaction>,
    /// When true, render the terminal snapshot with inline ANSI escape codes
    /// (made visible as `\e[…m`) so colour/style attributes are part of the
    /// assertion. Default `false` keeps the plain-text behaviour.
    #[serde(default, rename = "formatted-snapshot")]
    formatted_snapshot: bool,
    /// Regex → replacement pairs for output that varies between runs, applied
    /// in key order after the global redactions.
    #[serde(default, deserialize_with = "deserialize_redactions")]
    redact: Vec<(regex::Regex, Str)>,
}

impl Step {
    fn argv(&self) -> &[Str] {
        match self {
            Self::Simple(argv) => argv,
            Self::Detailed(config) => &config.argv,
        }
    }

    /// Shell-escaped command line including any env-var prefix and non-default
    /// cwd, without the comment (e.g. `cd packages/a && MY_ENV=1 vt run test`).
    /// The comment is surfaced separately by [`Self::comment`].
    #[expect(clippy::disallowed_types, reason = "String required by join/format")]
    fn display_command_line(&self, default_cwd: &RelativePathBuf) -> String {
        let argv_str = self
            .argv()
            .iter()
            .map(|a| {
                let s = a.as_str();
                if s.contains(|c: char| c.is_whitespace() || c == '"') {
                    shell_escape::escape(s.into())
                } else {
                    s.into()
                }
            })
            .collect::<Vec<_>>()
            .join(" ");

        let command = match self {
            Self::Simple(_) => argv_str,
            Self::Detailed(config) => {
                let mut parts = String::new();
                for (k, v) in &config.envs {
                    parts.push_str(vt_str::format!("{k}={v} ").as_str());
                }
                parts.push_str(&argv_str);
                parts
            }
        };

        let cwd = self.cwd().unwrap_or(default_cwd);
        if cwd == default_cwd {
            command
        } else {
            let cwd = if cwd.as_str().is_empty() { "." } else { cwd.as_str() };
            let mut display = String::new();
            display.push_str("cd ");
            display.push_str(shell_escape::escape(cwd.into()).as_ref());
            display.push_str(" && ");
            display.push_str(&command);
            display
        }
    }

    fn comment(&self) -> Option<&str> {
        match self {
            Self::Detailed(config) => config.comment.as_deref(),
            Self::Simple(_) => None,
        }
    }

    fn interactions(&self) -> &[Interaction] {
        match self {
            Self::Detailed(config) => &config.interactions,
            Self::Simple(_) => &[],
        }
    }

    fn envs(&self) -> &[(Str, Str)] {
        match self {
            Self::Detailed(config) => &config.envs,
            Self::Simple(_) => &[],
        }
    }

    const fn cwd(&self) -> Option<&RelativePathBuf> {
        match self {
            Self::Detailed(config) => config.cwd.as_ref(),
            Self::Simple(_) => None,
        }
    }

    const fn screen_size(&self) -> ScreenSize {
        match self {
            Self::Detailed(StepConfig { cols: Some(cols), .. }) => {
                ScreenSize { rows: SCREEN_SIZE.rows, cols: *cols }
            }
            _ => SCREEN_SIZE,
        }
    }

    const fn formatted_snapshot(&self) -> bool {
        match self {
            Self::Detailed(config) => config.formatted_snapshot,
            Self::Simple(_) => false,
        }
    }

    fn redactions(&self) -> &[(regex::Regex, Str)] {
        match self {
            Self::Detailed(config) => &config.redact,
            Self::Simple(_) => &[],
        }
    }
}

#[derive(serde::Deserialize, Debug, Clone)]
#[serde(untagged)]
enum Interaction {
    ExpectMilestone(ExpectMilestoneInteraction),
    Write(WriteInteraction),
    WriteLine(WriteLineInteraction),
    WriteKey(WriteKeyInteraction),
}

#[derive(serde::Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
struct ExpectMilestoneInteraction {
    #[serde(rename = "expect-milestone")]
    expect_milestone: Str,
}

#[derive(serde::Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
struct WriteInteraction {
    write: Str,
}

#[derive(serde::Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
struct WriteLineInteraction {
    #[serde(rename = "write-line")]
    write_line: Str,
}

#[derive(serde::Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
struct WriteKeyInteraction {
    #[serde(rename = "write-key")]
    write_key: WriteKey,
}

#[derive(serde::Deserialize, Debug, Clone, Copy)]
#[serde(rename_all = "kebab-case")]
enum WriteKey {
    Up,
    Down,
    Enter,
    Escape,
    Backspace,
    CtrlC,
}

impl WriteKey {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Up => "up",
            Self::Down => "down",
            Self::Enter => "enter",
            Self::Escape => "escape",
            Self::Backspace => "backspace",
            Self::CtrlC => "ctrl-c",
        }
    }

    const fn bytes(self) -> &'static [u8] {
        match self {
            Self::Up => b"\x1b[A",
            Self::Down => b"\x1b[B",
            Self::Enter => b"\r",
            Self::Escape => b"\x1b",
            Self::Backspace => b"\x7f",
            Self::CtrlC => b"\x03",
        }
    }
}

/// Compiles a step's `redact` table in key order, so an invalid regex fails
/// when the fixtures load.
fn deserialize_redactions<'de, D>(deserializer: D) -> Result<Vec<(regex::Regex, Str)>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let table = <BTreeMap<Str, Str> as serde::Deserialize>::deserialize(deserializer)?;
    table
        .into_iter()
        .map(|(pattern, replacement)| {
            let regex = regex::Regex::new(pattern.as_str()).map_err(serde::de::Error::custom)?;
            Ok((regex, replacement))
        })
        .collect()
}

fn deserialize_cfg_expr<'de, D>(
    deserializer: D,
) -> Result<Option<cargo_platform::CfgExpr>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = <Str as serde::Deserialize>::deserialize(deserializer)?;
    value.parse().map(Some).map_err(serde::de::Error::custom)
}

#[derive(serde::Deserialize, Debug)]
struct E2e {
    pub name: Str,
    /// Free-form description rendered under the H1 heading of the generated snapshot.
    #[serde(default)]
    pub comment: Option<Str>,
    #[serde(default)]
    pub cwd: RelativePathBuf,
    pub steps: Vec<Step>,
    /// Optional Rust cfg expression. The test only runs when it matches the
    /// current compilation target.
    #[serde(default, deserialize_with = "deserialize_cfg_expr")]
    pub cfg: Option<cargo_platform::CfgExpr>,
    /// When true, the generated libtest-mimic trial is marked `#[ignore]`
    /// (skipped by default, runnable with `cargo test -- --ignored`).
    #[serde(default)]
    pub ignore: bool,
}

#[derive(serde::Deserialize, Default)]
struct SnapshotsFile {
    #[serde(rename = "e2e", default)] // toml usually uses singular for arrays
    pub e2e_cases: Vec<E2e>,
}

/// Fixture folder names and `[[e2e]].name` values must be made of
/// `[A-Za-z0-9_]` only so trial names round-trip through shell filters
/// and snapshot filenames don't carry whitespace or special characters.
fn assert_identifier_like(kind: &str, value: &str) {
    assert!(
        !value.is_empty() && value.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
        "{kind} '{value}' must contain only ASCII letters, digits, and '_'"
    );
}

#[expect(clippy::disallowed_types, reason = "Path required for fixture path handling")]
fn load_snapshots_file(fixture_path: &std::path::Path) -> SnapshotsFile {
    let cases_toml_path = fixture_path.join("snapshots.toml");
    match std::fs::read(&cases_toml_path) {
        Ok(content) => toml::from_slice(&content).unwrap(),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => SnapshotsFile::default(),
        Err(err) => {
            let fixture_name = fixture_path.file_name().unwrap().to_str().unwrap();
            panic!("Failed to read cases.toml for fixture {fixture_name}: {err}");
        }
    }
}

fn cfg_ident(name: &str) -> cargo_platform::Ident {
    cargo_platform::Ident { name: name.to_owned(), raw: false }
}

fn compile_time_cfgs() -> Vec<cargo_platform::Cfg> {
    let target_env = if cfg!(target_env = "gnu") {
        "gnu"
    } else if cfg!(target_env = "msvc") {
        "msvc"
    } else if cfg!(target_env = "musl") {
        "musl"
    } else {
        ""
    };

    vec![
        cargo_platform::Cfg::Name(cfg_ident(std::env::consts::FAMILY)),
        cargo_platform::Cfg::KeyPair(cfg_ident("target_os"), std::env::consts::OS.to_owned()),
        cargo_platform::Cfg::KeyPair(cfg_ident("target_env"), target_env.to_owned()),
        cargo_platform::Cfg::KeyPair(cfg_ident("target_arch"), std::env::consts::ARCH.to_owned()),
    ]
}

enum TerminationState {
    Exited(i64),
    TimedOut,
}

/// Substitutes sentinels in step env values with values only known at
/// test-run time. Keeps the raw sentinel in the snapshot's displayed command
/// line, so snapshots stay machine-independent.
fn resolve_env_placeholder(raw: &str) -> std::borrow::Cow<'_, OsStr> {
    if raw == "<PRELOAD_TEST_LIB_PATH>" {
        let path = env::var_os("CARGO_CDYLIB_FILE_VT_PRELOAD_TEST_LIB").unwrap_or_else(|| {
            panic!(
                "CARGO_CDYLIB_FILE_VT_PRELOAD_TEST_LIB not set; the e2e harness requires \
                 the vt_preload_test_lib cdylib artifact to be built by cargo"
            )
        });
        std::borrow::Cow::Owned(path)
    } else {
        std::borrow::Cow::Borrowed(OsStr::new(raw))
    }
}

/// Render the byte stream produced by `screen_contents_formatted` (which uses
/// `vt100::Screen::rows_formatted` — see [`vt_pty_terminal`]) into a
/// snapshot-friendly string. Newlines (added as row separators by the PTY
/// helper) stay literal so the snapshot remains multi-line; SGR escapes and
/// other bytes outside printable ASCII come out as `\xNN`, `\t`, etc.
#[expect(clippy::disallowed_types, reason = "String required for snapshot rendering")]
fn render_formatted_screen(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        match b {
            b'\n' => out.push('\n'),
            _ => out.extend(std::ascii::escape_default(b).map(char::from)),
        }
    }
    out
}

/// `packages/tools` is the Node environment for e2e fixtures: link its
/// pnpm-resolved `node_modules` into the tempdir that holds every staged
/// fixture workspace, so Node's upward resolution walk lets any fixture import
/// the packages declared in `packages/tools/package.json` (`vite`,
/// `@voidzero-dev/vite-task-client`, ...) by bare specifier — the user-facing
/// flow — without writing a `node_modules` into any staged workspace.
/// Best-effort: skipped when pnpm install hasn't run; only the ignored Node
/// e2e fixtures resolve through it.
#[expect(clippy::disallowed_types, reason = "std::path::Path required for filesystem operations")]
fn link_tools_node_modules(tmp_dir: &std::path::Path) {
    let manifest_dir = std::path::PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let repo_root = manifest_dir.parent().unwrap().parent().unwrap();
    let src = repo_root.join("packages/tools/node_modules");
    if !src.is_dir() {
        return;
    }
    let link = tmp_dir.join("node_modules");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&src, &link).unwrap();
    #[cfg(windows)]
    std::os::windows::fs::symlink_dir(&src, &link).unwrap();
}

/// Append a fenced markdown block containing `body`. The opening and closing
/// fences sit on their own lines, and trailing whitespace inside `body` is
/// trimmed so the close fence isn't preceded by blank lines.
///
/// Trailing spaces are also trimmed from every line. They look the same as
/// empty cells, but Windows `ConPTY` sometimes clears the end of a wrapped
/// row by writing spaces, where Unix leaves the cells empty.
///
/// The `^C` that Unix terminal drivers echo when ETX (0x03) is written to the
/// PTY is removed first, so a screen left with only the echo is as empty as
/// on Windows, whose `ConPTY` doesn't echo it.
#[expect(clippy::disallowed_types, reason = "String required by mutable appender")]
fn push_fenced_block(out: &mut String, body: &str) {
    use cow_utils::CowUtils as _;
    let body = body.cow_replace("^C", "");
    let trimmed = body.trim_end_matches(['\n', ' ', '\t']);
    out.push_str("```\n");
    if !trimmed.is_empty() {
        for line in trimmed.split('\n') {
            out.push_str(line.trim_end_matches(' '));
            out.push('\n');
        }
    }
    out.push_str("```\n");
}

#[expect(
    clippy::too_many_lines,
    reason = "e2e test runner with process management necessarily has many lines"
)]
#[expect(
    clippy::disallowed_types,
    reason = "Path required for fixture handling; String required by from_utf8_lossy and string accumulation"
)]
fn run_case(
    tmpdir: &AbsolutePath,
    fixture_path: &std::path::Path,
    fixture_name: &str,
    case_index: usize,
    e2e: &E2e,
) -> Result<(), String> {
    let snapshots = vt_snapshot_test::Snapshots::new(fixture_path.join("snapshots"));

    // Copy the fixture to a per-case staging directory so the test runs in
    // isolation and workspace-root discovery doesn't walk past the fixture.
    let e2e_stage_path = tmpdir.join(vt_str::format!("{fixture_name}_case_{case_index}"));
    CopyOptions::new().copy_tree(fixture_path, e2e_stage_path.as_path()).unwrap();

    let (workspace_root, _cwd) = find_workspace_root(&e2e_stage_path).unwrap();
    assert_eq!(
        &e2e_stage_path, &*workspace_root.path,
        "folder '{fixture_name}' should be a workspace root"
    );

    // Prepare PATH for e2e tests: include vt and vtt binary directories.
    let bin_dirs: [Arc<OsStr>; 2] = ["CARGO_BIN_EXE_vt", "CARGO_BIN_EXE_vtt"].map(|var| {
        let bin_path = env::var_os(var).unwrap_or_else(|| panic!("{var} not set"));
        let bin = AbsolutePathBuf::new(std::path::PathBuf::from(bin_path)).unwrap();
        Arc::<OsStr>::from(bin.parent().unwrap().as_path().as_os_str())
    });

    // Also expose tool bins installed under packages/tools/node_modules/.bin
    // (e.g. `vite`) so ignored e2e fixtures can exercise real toolchains.
    #[expect(clippy::disallowed_types, reason = "PathBuf needed for workspace path arithmetic")]
    let tools_bin_dir: Option<Arc<OsStr>> = {
        let manifest_dir = std::path::PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
        let repo_root = manifest_dir.parent().unwrap().parent().unwrap();
        let tools_bin = repo_root.join("packages/tools/node_modules/.bin");
        tools_bin.is_dir().then(|| Arc::<OsStr>::from(tools_bin.into_os_string()))
    };

    let e2e_env_path = join_paths(
        bin_dirs.iter().cloned().chain(tools_bin_dir.iter().cloned()).chain(
            // the existing PATH
            split_paths(&env::var_os("PATH").unwrap())
                .map(|path| Arc::<OsStr>::from(path.into_os_string())),
        ),
    )
    .unwrap();

    let e2e_stage_path_str = e2e_stage_path.as_path().to_str().unwrap();

    let mut e2e_outputs = String::new();
    e2e_outputs.push_str(vt_str::format!("# {}\n", e2e.name).as_str());
    if let Some(comment) = e2e.comment.as_deref() {
        // Normalize CRLF → LF; on Windows, git checkouts with autocrlf embed
        // `\r\n` inside TOML multi-line strings, which would make `actual`
        // diverge from the stored `.md` (loaded via `\r\n` → `\n` normalization).
        let normalized = {
            use cow_utils::CowUtils as _;
            comment.cow_replace("\r\n", "\n").into_owned()
        };
        let trimmed = normalized.trim_matches('\n');
        if !trimmed.is_empty() {
            e2e_outputs.push('\n');
            e2e_outputs.push_str(trimmed);
            e2e_outputs.push('\n');
        }
    }
    {
        for step in &e2e.steps {
            let step_display = step.display_command_line(&e2e.cwd);
            let step_comment = step.comment().map(str::to_owned);

            let argv = step.argv();

            let program = argv[0].as_str();
            let step_cwd = e2e_stage_path.join(step.cwd().unwrap_or(&e2e.cwd));
            // Resolve the locally built task binaries exactly. Other programs
            // are resolved through the prepared PATH, allowing ignored tests
            // to opt into external toolchains without weakening the default
            // suite's self-contained execution. They're resolved like `vp`
            // resolves task programs: portable-pty's own search on Windows
            // prefers an exact name over `PATHEXT` extensions, so it would
            // pick an extensionless shell shim such as `node_modules/.bin/pnpm`
            // over `pnpm.cmd`, which Windows can't execute.
            //
            // `canonicalize` gives the staged workspace a verbatim (`\\?\`)
            // path on Windows. `cmd.exe`, which runs npm-style `.cmd` shims
            // such as pnpm's, rejects that as a working directory, so other
            // programs start in its simplified form.
            let (mut cmd, spawn_cwd) = if matches!(program, "vt" | "vtt") {
                let exe_env = vt_str::format!("CARGO_BIN_EXE_{program}");
                let resolved =
                    env::var_os(exe_env.as_str()).unwrap_or_else(|| panic!("{exe_env} not set"));
                (CommandBuilder::new(resolved), step_cwd.as_path())
            } else {
                let resolved = which::which_in(program, Some(&e2e_env_path), step_cwd.as_path())
                    .unwrap_or_else(|err| panic!("failed to resolve {program}: {err}"));
                (CommandBuilder::new(resolved), dunce::simplified(step_cwd.as_path()))
            };
            for arg in &argv[1..] {
                cmd.arg(arg.as_str());
            }
            cmd.env_clear();
            cmd.env("PATH", &e2e_env_path);
            // Use `xterm-256color` and report color support so the runner does
            // NOT wrap its output writers with [`anstream::StripStream`]. The
            // strip layer would otherwise eat OSC title sequences that
            // the test harness relies on to synchronise with the child. ANSI
            // escapes emitted by the runner still get flattened to plain text
            // by vt100's `Screen::contents()` when the snapshot is rendered,
            // so this does not introduce colour-noise into existing snapshots.
            cmd.env("TERM", "xterm-256color");
            // `vp run` checks cache entries on rayon's pool, and a task starts
            // once its check finishes. With one thread, the checks finish in
            // the order they're submitted, so tasks that become ready
            // together start, and print their commands, in the same order
            // every run.
            cmd.env("RAYON_NUM_THREADS", "1");
            // The macOS x64 CI shard needs Playwright to select an x64 browser
            // while running under Rosetta on Apple Silicon.
            if let Some(value) = env::var_os("PLAYWRIGHT_HOST_PLATFORM_OVERRIDE") {
                cmd.env("PLAYWRIGHT_HOST_PLATFORM_OVERRIDE", value);
            }
            // On Windows, ensure common executable extensions are included in PATHEXT for command resolution in subprocesses.
            if cfg!(windows) {
                cmd.env("PATHEXT", ".COM;.EXE;.BAT;.CMD;.VBS;.VBE;.JS;.JSE;.WSF;.WSH;.MSC");
                // Forward the Windows env vars Node needs to find a real
                // temp directory. Without these, Node's compile cache and
                // similar helpers fall back to a workspace-relative path
                // and break cached runs. Values come from cargo-test's
                // own env when present.
                for name in [
                    "TMP",
                    "TEMP",
                    "APPDATA",
                    "LOCALAPPDATA",
                    "PROGRAMDATA",
                    "USERPROFILE",
                    "HOMEDRIVE",
                    "HOMEPATH",
                    "WINDIR",
                    "SYSTEMROOT",
                    "SYSTEMDRIVE",
                    "ProgramFiles",
                    "ProgramFiles(x86)",
                ] {
                    if let Some(value) = env::var_os(name) {
                        cmd.env(name, value);
                    }
                }
            }
            for (k, v) in step.envs() {
                let resolved = resolve_env_placeholder(v.as_str());
                cmd.env(k.as_str(), AsRef::<OsStr>::as_ref(&resolved));
            }
            cmd.cwd(spawn_cwd);

            let terminal = TestTerminal::spawn(step.screen_size(), cmd).unwrap();
            let mut killer = terminal.child_handle.clone();
            let interactions = step.interactions().to_vec();
            let formatted_snapshot = step.formatted_snapshot();
            let output = Arc::new(Mutex::new(String::new()));
            let output_for_thread = Arc::clone(&output);
            let (tx, rx) = mpsc::channel();
            std::thread::spawn(move || {
                let mut terminal = terminal;

                for interaction in interactions {
                    match interaction {
                        Interaction::ExpectMilestone(expect) => {
                            output_for_thread.lock().unwrap().push_str(
                                vt_str::format!(
                                    "**→ expect-milestone:** `{}`\n\n",
                                    expect.expect_milestone
                                )
                                .as_str(),
                            );
                            let milestone_screen =
                                terminal.reader.expect_milestone(expect.expect_milestone.as_str());
                            let mut output = output_for_thread.lock().unwrap();
                            push_fenced_block(&mut output, &milestone_screen);
                            output.push('\n');
                        }
                        Interaction::Write(write) => {
                            output_for_thread.lock().unwrap().push_str(
                                vt_str::format!("**← write:** `{}`\n\n", write.write).as_str(),
                            );
                            terminal.writer.write_all(write.write.as_str().as_bytes()).unwrap();
                            terminal.writer.flush().unwrap();
                        }
                        Interaction::WriteLine(write_line) => {
                            output_for_thread.lock().unwrap().push_str(
                                vt_str::format!(
                                    "**← write-line:** `{}`\n\n",
                                    write_line.write_line
                                )
                                .as_str(),
                            );
                            terminal
                                .writer
                                .write_line(write_line.write_line.as_str().as_bytes())
                                .unwrap();
                        }
                        Interaction::WriteKey(write_key) => {
                            let key_name = write_key.write_key.as_str();
                            output_for_thread.lock().unwrap().push_str(
                                vt_str::format!("**← write-key:** `{key_name}`\n\n").as_str(),
                            );
                            terminal.writer.write_all(write_key.write_key.bytes()).unwrap();
                            terminal.writer.flush().unwrap();
                        }
                    }
                }

                let status = terminal.reader.wait_for_exit().unwrap();
                let screen = if formatted_snapshot {
                    render_formatted_screen(&terminal.reader.screen_contents_formatted())
                } else {
                    terminal.reader.screen_contents()
                };

                {
                    let mut output = output_for_thread.lock().unwrap();
                    push_fenced_block(&mut output, &screen);
                }

                let _ = tx.send(i64::from(status.exit_code()));
            });

            let (termination_state, output) = match rx.recv_timeout(STEP_TIMEOUT) {
                Ok(exit_code) => {
                    let output = output.lock().unwrap().clone();
                    (TerminationState::Exited(exit_code), output)
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    let _ = killer.kill();
                    let output = output.lock().unwrap().clone();
                    (TerminationState::TimedOut, output)
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    panic!("Terminal thread panicked");
                }
            };

            // Blank line separator before every `##` (between the file's `#`
            // heading and the first step, and between consecutive steps).
            e2e_outputs.push('\n');

            e2e_outputs.push_str("## `");
            e2e_outputs.push_str(&step_display);
            e2e_outputs.push_str("`\n\n");

            if let Some(comment) = &step_comment {
                e2e_outputs.push_str(comment);
                e2e_outputs.push_str("\n\n");
            }

            match &termination_state {
                TerminationState::TimedOut => {
                    e2e_outputs.push_str("**Exit code:** timeout\n\n");
                }
                TerminationState::Exited(exit_code) => {
                    if *exit_code != 0 {
                        e2e_outputs
                            .push_str(vt_str::format!("**Exit code:** {exit_code}\n\n").as_str());
                    }
                }
            }

            e2e_outputs.push_str(&redact_e2e_output(output, e2e_stage_path_str, step.redactions()));

            // Skip remaining steps if timed out
            if matches!(termination_state, TerminationState::TimedOut) {
                break;
            }
        }
    }
    snapshots.check_snapshot(vt_str::format!("{}.md", e2e.name).as_str(), &e2e_outputs)?;
    Ok(())
}

#[expect(clippy::disallowed_types, reason = "Path required for CARGO_MANIFEST_DIR path traversal")]
fn main() {
    // On Windows CI, stage the fixtures in `RUNNER_TEMP`, on the checkout's
    // drive: the staged workspaces resolve `node_modules` into the checkout,
    // and Next.js builds its client entry from a path relative to the project,
    // which can't cross drives.
    let tmp_dir = match std::env::var_os("RUNNER_TEMP") {
        Some(runner_temp) if cfg!(windows) => tempfile::tempdir_in(runner_temp).unwrap(),
        _ => tempfile::tempdir().unwrap(),
    };
    let tmp_dir_path = AbsolutePathBuf::new(tmp_dir.path().canonicalize().unwrap()).unwrap();
    // End the search for a git repository here, whatever the temp directory is
    // in: a `.git` file that names no repository.
    std::fs::write(tmp_dir.path().join(".git"), "gitdir: none").unwrap();

    let manifest_dir = std::path::PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());

    // Copy .node-version to the tmp dir so version manager shims can resolve the correct
    // Node.js binary when running task commands.
    let repo_root = manifest_dir.parent().unwrap().parent().unwrap();
    std::fs::copy(repo_root.join(".node-version"), tmp_dir.path().join(".node-version")).unwrap();

    // Shared by all staged fixture workspaces via Node's upward resolution walk.
    link_tools_node_modules(tmp_dir.path());

    let fixtures_dir = manifest_dir.join("tests/e2e_snapshots/fixtures");

    let mut fixture_paths = std::fs::read_dir(fixtures_dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| !n.starts_with('.')))
        .collect::<Vec<_>>();
    fixture_paths.sort();

    let mut args = libtest_mimic::Arguments::from_args();
    // On Linux, running e2e fixtures in parallel causes PTY and signal-routing
    // contention (ctrl-c test intermittently fails). macOS and Windows are
    // unaffected, so only force sequential execution on Linux.
    if cfg!(target_os = "linux") && args.test_threads.is_none() {
        args.test_threads = Some(1);
    }

    let compile_time_cfgs = compile_time_cfgs();

    let tests: Vec<libtest_mimic::Trial> = fixture_paths
        .into_iter()
        .flat_map(|fixture_path| {
            let compile_time_cfgs = compile_time_cfgs.clone();
            let fixture_path = Arc::<std::path::Path>::from(fixture_path);
            let fixture_name: Arc<str> =
                Arc::from(fixture_path.file_name().unwrap().to_str().unwrap());
            assert_identifier_like("fixture folder", &fixture_name);
            let cases_file = load_snapshots_file(&fixture_path);
            cases_file.e2e_cases.into_iter().enumerate().filter_map({
                let fixture_path = Arc::clone(&fixture_path);
                let fixture_name = Arc::clone(&fixture_name);
                let tmp_dir_path = tmp_dir_path.clone();
                move |(case_index, e2e)| {
                    assert_identifier_like("e2e case name", e2e.name.as_str());
                    // Skip cases whose cfg filter doesn't match this build.
                    if e2e.cfg.as_ref().is_some_and(|cfg| !cfg.matches(&compile_time_cfgs)) {
                        return None;
                    }
                    let trial_name = vt_str::format!("{fixture_name}::{}", e2e.name);
                    let ignored = e2e.ignore;
                    let fixture_path = Arc::clone(&fixture_path);
                    let fixture_name = Arc::clone(&fixture_name);
                    let tmp_dir_path = tmp_dir_path.clone();
                    Some(
                        libtest_mimic::Trial::test(trial_name.as_str(), move || {
                            run_case(&tmp_dir_path, &fixture_path, &fixture_name, case_index, &e2e)
                                .map_err(Into::into)
                        })
                        .with_ignored_flag(ignored),
                    )
                }
            })
        })
        .collect();

    libtest_mimic::run(&args, tests).exit();
}
