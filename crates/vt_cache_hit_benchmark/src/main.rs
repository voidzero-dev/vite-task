//! Times `vp run` when every task hits the cache, and compares two builds.
//!
//! Results from different machines aren't comparable, so CI builds `vp run`
//! twice, from the pull request and from its base, and this program runs both
//! by turns on one machine. See the README.
//!
//! The tasks of the generated workspace run this same program, with
//! [`workload::READ`] as its first argument.

mod workload;

use std::{
    env,
    ffi::{OsStr, OsString},
    fs,
    io::{self, Write as _},
    iter,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use vt_path::{AbsolutePath, AbsolutePathBuf};
use vt_str::Str;

/// Runs of each build per row. A row stops at the first even number, so that
/// each build goes first equally often, once it has spent [`ROW_BUDGET`].
const MIN_ITERATIONS: usize = 4;
const MAX_ITERATIONS: usize = 100;
/// Runs take several times longer on Windows and vary more.
const ROW_BUDGET: Duration = Duration::from_secs(if cfg!(windows) { 120 } else { 60 });

fn main() {
    let mut args = env::args_os().skip(1);
    let mut base = None;
    match args.next() {
        None => {}
        Some(arg) if arg == workload::READ => {
            let task = args.next().expect("read needs a task");
            assert!(
                env::var_os(workload::EXPECT_HIT).is_none(),
                "the task ran, but its result should have come from the cache"
            );
            return workload::read(task.to_str().unwrap().parse().unwrap());
        }
        Some(arg) if arg == "--base" => {
            let path = args.next().expect("--base needs the path of a `vt` binary");
            base = Some(vt_path::current_dir().unwrap().join(path));
        }
        Some(arg) => panic!("unknown argument {}, expected --base PATH", arg.to_string_lossy()),
    }
    assert!(args.next().is_none(), "unexpected extra arguments");

    let program = env::current_exe().unwrap();
    let program_dir = AbsolutePath::new(&program).unwrap().parent().unwrap();
    let head = program_dir.join(vt_str::format!("vt{}", env::consts::EXE_SUFFIX));
    assert!(
        head.as_path().is_file(),
        "{} is missing, build it with `cargo build --release -p vt_bin`",
        head.as_path().display()
    );
    Benchmark::new(program_dir, head, base).run();
}

/// A build of `vp run` with a cache of its own, so that two builds can differ
/// in cache format.
struct Build {
    vt: AbsolutePathBuf,
    cache: AbsolutePathBuf,
}

struct Benchmark {
    workspace: AbsolutePathBuf,
    /// Finds the program that the tasks run.
    path_env: OsString,
    head: Build,
    base: Option<Build>,
    _temp_dir: tempfile::TempDir,
}

impl Benchmark {
    fn new(
        program_dir: &AbsolutePath,
        head: AbsolutePathBuf,
        base: Option<AbsolutePathBuf>,
    ) -> Self {
        let temp_dir = tempfile::TempDir::new().unwrap();
        // The temporary folder is behind a symlink on macOS.
        let temp_path = dunce::canonicalize(temp_dir.path()).unwrap();
        let temp_path = AbsolutePath::new(&temp_path).unwrap();

        let workspace = temp_path.join("workspace");
        fs::create_dir(&workspace).unwrap();
        workload::write(&workspace);

        let path = env::var_os("PATH").unwrap_or_default();
        let path_env = env::join_paths(
            iter::once(program_dir.as_path().to_path_buf()).chain(env::split_paths(&path)),
        )
        .unwrap();
        Self {
            workspace,
            path_env,
            head: Build { vt: head, cache: temp_path.join("head-cache") },
            base: base.map(|vt| Build { vt, cache: temp_path.join("base-cache") }),
            _temp_dir: temp_dir,
        }
    }

    fn run(&self) {
        for task in [workload::AUTOMATIC, workload::MANUAL] {
            for build in [Some(&self.head), self.base.as_ref()].into_iter().flatten() {
                self.vp_run(build, &["-r", task], CacheState::Empty);
                self.check_misses(build, task);
            }
            self.measure(&vt_str::format!("{task}, {} tasks", workload::TASKS), &["-r", task]);
            let one_task = vt_str::format!("{}#{task}", workload::package(0));
            self.measure(&vt_str::format!("{task}, 1 task"), &[&one_task]);
        }
    }

    /// Checks that `task` depends on its inputs, by changing one of each kind.
    /// Otherwise hits would be fast only because nothing was looked up.
    fn check_misses(&self, build: &Build, task: &str) {
        let one_task = vt_str::format!("{}#{task}", workload::package(0));
        let assert_miss = |path: &AbsolutePath| {
            let output = self.command(build, &[&one_task], CacheState::Filled).output().unwrap();
            assert!(!output.status.success(), "{} isn't an input", path.as_path().display());
        };

        let file = workload::file_of_first_task(&self.workspace);
        let content = fs::read(&file).unwrap();
        fs::write(&file, "changed").unwrap();
        assert_miss(&file);
        fs::write(&file, content).unwrap();

        // Globs match only files that are there.
        if task == workload::AUTOMATIC {
            let missing = workload::missing_path_of_first_task(&self.workspace);
            fs::write(&missing, "").unwrap();
            assert_miss(&missing);
            fs::remove_file(&missing).unwrap();
        }
    }

    /// Times `vp run` with `args` in both builds and reports the row `name`.
    fn measure(&self, name: &str, args: &[&str]) {
        let builds = [Some(&self.head), self.base.as_ref()];
        let mut times = [Vec::new(), Vec::new()];
        // The first iteration isn't measured.
        for build in builds.into_iter().flatten() {
            self.vp_run(build, args, CacheState::Filled);
        }
        let start = Instant::now();
        for iteration in 0..MAX_ITERATIONS {
            if iteration >= MIN_ITERATIONS
                && iteration.is_multiple_of(2)
                && start.elapsed() >= ROW_BUDGET
            {
                break;
            }
            let order = if iteration.is_multiple_of(2) { [0, 1] } else { [1, 0] };
            for index in order {
                if let Some(build) = builds[index] {
                    times[index].push(self.vp_run(build, args, CacheState::Filled).as_secs_f64());
                }
            }
        }
        let [head, base] = &times;
        report(name, head, self.base.is_some().then_some(base));
    }

    /// Runs `vp run` with `args` and returns its wall time, from its start to
    /// its exit.
    fn vp_run(&self, build: &Build, args: &[&str], cache: CacheState) -> Duration {
        let mut command = self.command(build, args, cache);
        let start = Instant::now();
        let output = command.output().unwrap();
        let time = start.elapsed();
        if !output.status.success() {
            io::stderr().write_all(&output.stdout).unwrap();
            io::stderr().write_all(&output.stderr).unwrap();
            panic!("`vp run` failed with {}", output.status);
        }
        time
    }

    fn command(&self, build: &Build, args: &[&str], cache: CacheState) -> Command {
        let mut command = Command::new(build.vt.as_path());
        command
            .arg("run")
            .args(args)
            .current_dir(&self.workspace)
            .env("PATH", &self.path_env)
            .env("VITE_CACHE_PATH", build.cache.as_path())
            .stdin(Stdio::null());
        match cache {
            CacheState::Empty => command.env_remove(workload::EXPECT_HIT),
            CacheState::Filled => command.env(workload::EXPECT_HIT, OsStr::new("1")),
        };
        command
    }
}

#[derive(Clone, Copy)]
enum CacheState {
    /// Every task runs, and its result is saved.
    Empty,
    /// Every task must hit the cache. One that runs fails.
    Filled,
}

/// Prints a row: how much slower the pull request is than its base, and the
/// times of both. Each is a median, followed by the quartiles.
#[expect(clippy::print_stdout, reason = "the report is the benchmark's output")]
fn report(name: &str, head: &[f64], base: Option<&Vec<f64>>) {
    let count = head.len();
    let head_times = summary(head.iter().copied(), seconds);
    if let Some(base) = base {
        let change = summary(head.iter().zip(base).map(|(head, base)| head / base - 1.0), percent);
        let base_times = summary(base.iter().copied(), seconds);
        println!(
            "{name:<20} change {change}  base {base_times}  head {head_times}  ({count} runs)"
        );
    } else {
        println!("{name:<20} {head_times}  ({count} runs)");
    }
}

fn summary(values: impl Iterator<Item = f64>, format: fn(f64) -> Str) -> Str {
    let mut values: Vec<f64> = values.collect();
    values.sort_unstable_by(f64::total_cmp);
    let quartile = |quarters: usize| {
        let position = (values.len() - 1) * quarters;
        let (low, high) = (values[position / 4], values[position.div_ceil(4)]);
        format((high - low).mul_add([0.0, 0.25, 0.5, 0.75][position % 4], low))
    };
    vt_str::format!("{} [{} .. {}]", quartile(2), quartile(1), quartile(3))
}

fn seconds(value: f64) -> Str {
    vt_str::format!("{value:>6.3} s")
}

fn percent(value: f64) -> Str {
    vt_str::format!("{:>+6.1}%", value * 100.0)
}
