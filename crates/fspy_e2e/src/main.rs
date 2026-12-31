use std::{
    collections::BTreeSet,
    env::{self, args},
    fs::{File, read},
    io::{BufWriter, Write as _, stderr},
    path::PathBuf,
    process::{self, Stdio},
};

use fspy::PathAccess;
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
struct Config {
    cases: FxHashMap<String, Case>,
}

#[derive(Serialize, Deserialize)]
struct Case {
    dir: String,
    cmd: Vec<String>,
}

struct AccessCollector {
    dir: PathBuf,
    /// One line per distinct access, with paths relative to `dir`.
    accesses: BTreeSet<String>,
}

impl AccessCollector {
    pub const fn new(dir: PathBuf) -> Self {
        Self { dir, accesses: BTreeSet::new() }
    }

    pub fn iter(&self) -> impl Iterator<Item = &str> {
        self.accesses.iter().map(String::as_str)
    }

    pub fn add(&mut self, access: PathAccess) {
        let relative = |path: &fspy::Path| {
            path.to_path().strip_prefix(&self.dir).ok().and_then(|p| p.to_str().map(str::to_owned))
        };
        let line = match access {
            PathAccess::Move { source, target } => {
                self.accesses.extend(relative(source).map(|path| format!("{path}: MoveSource")));
                relative(target).map(|path| format!("{path}: MoveTarget"))
            }
            PathAccess::Copy { source, target } => {
                self.accesses.extend(relative(source).map(|path| format!("{path}: CopySource")));
                relative(target).map(|path| format!("{path}: CopyTarget"))
            }
            PathAccess::Read(path) => relative(path).map(|path| format!("{path}: Read")),
            PathAccess::Write(path) => relative(path).map(|path| format!("{path}: Write")),
            PathAccess::ReadWrite(path) => relative(path).map(|path| format!("{path}: ReadWrite")),
            PathAccess::ReadDir { path, changed: _ } => {
                relative(path).map(|path| format!("{path}: ReadDir"))
            }
            PathAccess::Mkdir(path) => relative(path).map(|path| format!("{path}: Mkdir")),
            PathAccess::BlockedExec(path) => {
                relative(path).map(|path| format!("{path}: BlockedExec"))
            }
        };
        self.accesses.extend(line);
    }
}

#[tokio::main]
#[expect(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "CLI tool that outputs results and errors to stdout/stderr"
)]
async fn main() {
    let mut args = args();
    args.next(); // skip the first argument (the program name)
    let filter = args.next();
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let config = read(manifest_dir.join("e2e_config.toml")).unwrap();
    let config: Config = toml::from_slice(&config).unwrap();
    for (name, case) in config.cases {
        if let Some(filter) = &filter
            && !name.contains(filter)
        {
            continue;
        }
        println!("Running case `{}` in dir `{}`", name, case.dir);
        let mut cmd = fspy::Command::new(case.cmd[0].clone());
        let dir = manifest_dir.join(&case.dir);
        cmd.args(&case.cmd[1..])
            .envs(env::vars_os())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .current_dir(&dir);

        let (child, tracker) = cmd.spawn().unwrap();
        let output = child.wait_with_output().await.unwrap();

        if !output.status.success() {
            eprintln!("----- stdout begin -----");
            stderr().write_all(&output.stdout).unwrap();
            eprintln!("----- stdout end -----");
            eprintln!("----- stderr begin-----");
            stderr().write_all(&output.stderr).unwrap();
            eprintln!("----- stderr end -----");

            eprintln!("Case `{}` failed with status: {}", name, output.status);
            process::exit(1);
        }

        let accesses =
            tracker.finish().expect("the tracking region holds every record this run makes");
        // fspy reports verbatim paths on Windows.
        #[cfg(windows)]
        let dir = omnipath::windows::WinPathExt::to_verbatim(dir.as_path()).unwrap();
        let mut collector = AccessCollector::new(dir);
        for access in accesses.iter() {
            collector.add(access);
        }
        let snap_file = File::create(manifest_dir.join(format!("snaps/{name}.txt"))).unwrap();
        let mut snap_writer = BufWriter::new(snap_file);
        for line in collector.iter() {
            writeln!(snap_writer, "{line}").unwrap();
        }
    }
}
