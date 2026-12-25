//! The kernel names a tracked process after the launcher it execs. Other
//! processes must still see the process named after the file it exec'd, as
//! untracked: `pgrep`, `pkill`, `killall` and `ps` find processes by that
//! name. The kernel's records of the process under `/proc/<pid>` must
//! describe the program too, and its `exe` link must name the program to
//! tracked observers.
#![cfg(target_os = "linux")]

mod test_utils;

use std::{
    ffi::{CStr, CString, OsStr},
    fs,
    io::{self, BufRead as _, BufReader, Read, Write as _},
    mem::{offset_of, size_of},
    os::{
        fd::AsRawFd as _,
        unix::{
            ffi::OsStrExt as _,
            fs::{MetadataExt as _, PermissionsExt as _},
            process::CommandExt as _,
        },
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    ptr::{self, null},
};

use libc::c_char;
use test_log::test;
use test_utils::command_for_fn;

/// A shell script that prints a line once it runs, then waits for its input
/// to close.
const SHELL: &str = "echo ready; read line; true";

unsafe extern "C" {
    static environ: *const *const c_char;
}

/// The kernel keeps the first 15 bytes of a process's name.
fn comm_of(name: &OsStr) -> String {
    let name = name.as_bytes();
    String::from_utf8(name[..name.len().min(15)].to_vec()).unwrap()
}

/// Returns `pid`'s name as other processes see it, on which `comm`, `stat`
/// and `status` agree.
fn name_of_pid(pid: u32) -> String {
    let comm = fs::read_to_string(format!("/proc/{pid}/comm")).unwrap();
    let comm = comm.strip_suffix('\n').unwrap();
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let stat_name = &stat[stat.find('(').unwrap() + 1..stat.rfind(')').unwrap()];
    let status = fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
    let status_name = status.lines().find_map(|line| line.strip_prefix("Name:\t")).unwrap();
    assert_eq!((stat_name, status_name), (comm, comm));
    comm.to_owned()
}

/// Returns the processes named `name`, found as `pgrep -x` does.
fn pids_named(name: &str) -> Vec<u32> {
    fs::read_dir("/proc")
        .unwrap()
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
        .filter(|pid| {
            fs::read_to_string(format!("/proc/{pid}/comm"))
                .is_ok_and(|comm| comm.strip_suffix('\n') == Some(name))
        })
        .collect()
}

/// Waits for a [`SHELL`] with process ID `pid` to print its line on `stdout`,
/// and returns its name, by which `pgrep -x` finds it.
fn name_once_ready(pid: u32, stdout: impl Read) -> String {
    BufReader::new(stdout).read_line(&mut String::new()).unwrap();
    let name = name_of_pid(pid);
    assert!(pids_named(&name).contains(&pid), "pgrep -x {name} misses {pid}");
    name
}

/// Runs `command`, a [`SHELL`], and returns what `inspect` returns for its
/// process ID once it runs.
fn while_running<T>(command: &mut Command, inspect: impl FnOnce(u32) -> T) -> T {
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut String::new()).unwrap();
    let result = inspect(child.id());
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
    result
}

/// Runs `command`, a [`SHELL`], and returns its name while it runs.
fn name_while_running(command: &mut Command) -> String {
    while_running(command, |pid| name_once_ready(pid, io::empty()))
}

/// Whether the file name of the `exe` link target `exe` is a launcher's.
fn is_launcher(exe: &Path) -> bool {
    exe.file_name().unwrap().as_bytes().starts_with(b"fspy_preload_")
}

/// Arguments for `execveat`: C strings and the null-terminated array of
/// pointers to them.
struct Argv {
    _strings: Vec<CString>,
    pointers: Vec<*const c_char>,
}

impl Argv {
    const fn as_ptr(&self) -> *const *const c_char {
        self.pointers.as_ptr()
    }
}

// SAFETY: the pointers point into `_strings`, which `Argv` owns.
unsafe impl Send for Argv {}
// SAFETY: as above, and `Argv` is never written to.
unsafe impl Sync for Argv {}

/// Makes `command` run `argv` with `execveat(dirfd, path, …, flags)`.
fn exec_at(command: &mut Command, dirfd: i32, path: &CStr, flags: i32, argv: &[&CStr]) {
    let path = path.to_owned();
    let strings: Vec<CString> = argv.iter().map(|&arg| arg.to_owned()).collect();
    let mut pointers: Vec<*const c_char> = strings.iter().map(|arg| arg.as_ptr()).collect();
    pointers.push(null());
    let argv = Argv { _strings: strings, pointers };
    // SAFETY: the closure only makes a system call, with `path` and `argv`,
    // which move into it, and `environ`, which `Command` sets up before it.
    unsafe {
        command.pre_exec(move || {
            libc::syscall(libc::SYS_execveat, dirfd, path.as_ptr(), argv.as_ptr(), environ, flags);
            Err(io::Error::last_os_error())
        });
    }
}

/// Writes the [`SHELL`] script `dir/ident.sh`.
fn write_script(dir: &Path) -> io::Result<()> {
    let script = dir.join("ident.sh");
    fs::write(&script, format!("#!/bin/sh\n{SHELL}\n"))?;
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755))
}

#[test(tokio::test)]
async fn tracked_processes_are_named_after_what_they_exec() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    write_script(dir.path())?;
    std::os::unix::fs::symlink("/bin/sh", dir.path().join("a-long-program-name"))?;
    let dir = dir.path().to_str().unwrap().to_owned();
    track_fn!(dir, |dir: String| {
        let dir = Path::new(&dir);
        assert_eq!(name_while_running(Command::new("/bin/sh").args(["-c", SHELL])), "sh");
        // A script is named after itself, not its interpreter.
        assert_eq!(name_while_running(&mut Command::new(dir.join("ident.sh"))), "ident.sh");
        // BusyBox picks its applet by `argv[0]`.
        let long = name_while_running(
            Command::new(dir.join("a-long-program-name")).arg0("sh").args(["-c", SHELL]),
        );
        assert_eq!(long, "a-long-program-");

        // `fexecve` names it after the program's file, as Linux 6.14+ does.
        let shell = fs::canonicalize("/bin/sh").unwrap();
        let file = fs::File::open(&shell).unwrap();
        let mut command = Command::new("/bin/sh");
        let script = CString::new(SHELL).unwrap();
        exec_at(&mut command, file.as_raw_fd(), c"", libc::AT_EMPTY_PATH, &[c"sh", c"-c", &script]);
        assert_eq!(name_while_running(&mut command), comm_of(shell.file_name().unwrap()));
    })
    .await?;
    Ok(())
}

#[test(tokio::test)]
async fn untracked_observers_see_the_name() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    write_script(dir.path())?;
    for (program, args, expected) in [
        (Path::new("/bin/sh"), &["-c", SHELL][..], "sh"),
        (&dir.path().join("ident.sh"), &[], "ident.sh"),
    ] {
        let (stdin, stdin_writer) = io::pipe()?;
        let (stdout_reader, stdout) = io::pipe()?;
        let mut command = fspy::Command::new(program);
        command.args(args).stdin(stdin).stdout(stdout);
        let (mut child, tracker) = command.spawn(|mut cmd| cmd.spawn())?;
        let pid = child.id();
        assert_eq!(name_once_ready(pid, stdout_reader), expected);
        // Only tracked observers see the program in the `exe` link.
        assert!(is_launcher(&fs::read_link(format!("/proc/{pid}/exe"))?));
        drop(stdin_writer);
        assert!(child.wait()?.success());
        tracker.finish()?;
    }
    Ok(())
}

/// Installs a seccomp filter that answers `prctl(option, …)` with `action`,
/// as a sandbox may.
fn filter_prctl(option: i32, action: u32) -> io::Result<()> {
    let ld = u16::try_from(libc::BPF_LD | libc::BPF_W | libc::BPF_ABS).unwrap();
    let jeq = u16::try_from(libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K).unwrap();
    let ret = u16::try_from(libc::BPF_RET | libc::BPF_K).unwrap();
    let nr = u32::try_from(offset_of!(libc::seccomp_data, nr)).unwrap();
    // The low half of the first argument, on little-endian machines.
    let first = u32::try_from(offset_of!(libc::seccomp_data, args)).unwrap();
    let mut filter = [
        libc::sock_filter { code: ld, jt: 0, jf: 0, k: nr },
        libc::sock_filter { code: jeq, jt: 0, jf: 3, k: u32::try_from(libc::SYS_prctl).unwrap() },
        libc::sock_filter { code: ld, jt: 0, jf: 0, k: first },
        libc::sock_filter { code: jeq, jt: 0, jf: 1, k: u32::try_from(option).unwrap() },
        libc::sock_filter { code: ret, jt: 0, jf: 0, k: action },
        libc::sock_filter { code: ret, jt: 0, jf: 0, k: libc::SECCOMP_RET_ALLOW },
    ];
    let program =
        libc::sock_fprog { len: u16::try_from(filter.len()).unwrap(), filter: filter.as_mut_ptr() };
    // SAFETY: `program` points at `filter`, which outlives the calls.
    let installed = unsafe {
        libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == 0
            && libc::syscall(
                libc::SYS_seccomp,
                libc::SECCOMP_SET_MODE_FILTER,
                0,
                &raw const program,
            ) == 0
    };
    if installed { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// Where a filter traps renaming, the program still runs.
#[test(tokio::test)]
async fn programs_run_where_renaming_traps() -> anyhow::Result<()> {
    track_fn!((), |(): ()| {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "echo ran"]);
        // SAFETY: the closure only makes system calls.
        unsafe { command.pre_exec(|| filter_prctl(libc::PR_SET_NAME, libc::SECCOMP_RET_TRAP)) };
        let output = command.stderr(Stdio::inherit()).output().unwrap();
        assert!(output.status.success(), "{}", output.status);
        assert_eq!(output.stdout, b"ran\n");
    })
    .await?;
    Ok(())
}

/// The program gets `AT_EXECFN` and its name from what the exec named, as
/// the kernel gives them.
#[test(tokio::test)]
async fn exec_name_reaches_the_program() -> anyhow::Result<()> {
    track_fn!((), |(): ()| {
        let report = command_for_fn!((), |(): ()| {
            // SAFETY: the kernel gives every process `AT_EXECFN`, a C string.
            let execfn =
                unsafe { CStr::from_ptr(libc::getauxval(libc::AT_EXECFN) as *const c_char) };
            let comm = fs::read_to_string("/proc/self/comm").unwrap();
            writeln!(io::stdout(), "{} {}", execfn.to_str().unwrap(), comm.trim_end()).unwrap();
        });
        let argv: Vec<CString> = std::iter::once(&report.program)
            .chain(&report.args)
            .map(|arg| CString::new(arg.as_bytes()).unwrap())
            .collect();
        let argv: Vec<&CStr> = argv.iter().map(CString::as_c_str).collect();
        let exe = std::env::current_exe().unwrap();
        let (exe_dir, name) = (exe.parent().unwrap(), exe.file_name().unwrap().to_str().unwrap());
        let file = fs::File::open(&exe).unwrap();
        let dir = fs::File::open(exe_dir).unwrap();
        let (file_fd, dir_fd) = (file.as_raw_fd(), dir.as_raw_fd());
        let absolute = CString::new(exe.as_os_str().as_bytes()).unwrap();
        let relative = CString::new(name).unwrap();
        for (dirfd, path, flags, execfn) in [
            (libc::AT_FDCWD, &*absolute, 0, exe.to_str().unwrap().to_owned()),
            (dir_fd, &*absolute, 0, exe.to_str().unwrap().to_owned()),
            (libc::AT_FDCWD, &*relative, 0, name.to_owned()),
            (dir_fd, &*relative, 0, format!("/dev/fd/{dir_fd}/{name}")),
            (file_fd, c"", libc::AT_EMPTY_PATH, format!("/dev/fd/{file_fd}")),
        ] {
            let mut command = Command::from(report.clone());
            command.current_dir(exe_dir);
            exec_at(&mut command, dirfd, path, flags, &argv);
            let output = command.stderr(Stdio::inherit()).output().unwrap();
            assert!(output.status.success());
            let expected = format!("{execfn} {}\n", comm_of(OsStr::new(name)));
            assert_eq!(String::from_utf8(output.stdout).unwrap(), expected);
        }
    })
    .await?;
    Ok(())
}

/// Checks, from inside a tracked process, that the kernel's records of it
/// describe the program, as they do after an untracked exec.
fn check_own_records() {
    // Overwrite `argv[0]` in place, as `setproctitle` and Node's
    // `process.title` do. The argument strings end where the environment
    // strings start, and `cmdline` holds them before the overwrite.
    let cmdline = fs::read("/proc/self/cmdline").unwrap();
    // SAFETY: the test's environment, which tracked processes inherit, has
    // entries. Each is a C string.
    let envs_start = unsafe { *environ }.addr();
    let args = ptr::with_exposed_provenance_mut::<u8>(envs_start - cmdline.len());
    // SAFETY: the argument strings lie right below the environment strings,
    // writable and used by nothing else.
    let args = unsafe { std::slice::from_raw_parts_mut(args, cmdline.len()) };
    assert_eq!(args, &cmdline[..], "the argument strings are not below the environment");
    let title_len = args.iter().position(|&unit| unit == 0).unwrap();
    args[..title_len].fill(b'x');
    let cmdline = fs::read("/proc/self/cmdline").unwrap();
    assert_eq!(String::from_utf8_lossy(&cmdline), String::from_utf8_lossy(args), "cmdline");

    let mut own_envs = Vec::new();
    // SAFETY: `environ` is a null-terminated array of C strings.
    unsafe {
        let mut env = environ;
        while !(*env).is_null() {
            own_envs.extend_from_slice(CStr::from_ptr(*env).to_bytes_with_nul());
            env = env.add(1);
        }
    }
    // Without showing the environment, which may hold secrets.
    assert!(fs::read("/proc/self/environ").unwrap() == own_envs, "environ differs");

    // `stat` fields, numbered from 1 as in `proc_pid_stat(5)`; field 3 starts
    // after the last `)`.
    let stat = fs::read_to_string("/proc/self/stat").unwrap();
    let fields: Vec<&str> = stat[stat.rfind(')').unwrap() + 2..].split(' ').collect();
    let field = |number: usize| fields[number - 3].parse::<usize>().unwrap();
    let maps = fs::read_to_string("/proc/self/maps").unwrap();
    let mapping_of = |address: usize| {
        maps.lines()
            .find(|line| {
                let (low, high) = line.split_once(' ').unwrap().0.split_once('-').unwrap();
                (usize::from_str_radix(low, 16).unwrap()..usize::from_str_radix(high, 16).unwrap())
                    .contains(&address)
            })
            .unwrap()
    };
    let exe = std::env::current_exe().unwrap();
    let code = mapping_of(field(26));
    assert!(code.ends_with(exe.to_str().unwrap()), "startcode is in {code}");
    let local = 0_u8;
    let stack = mapping_of(ptr::from_ref(&local).addr());
    assert_eq!(mapping_of(field(28)), stack, "startstack");
    assert!(stack.ends_with("[stack]"), "the stack is {stack}");

    let auxv = fs::read("/proc/self/auxv").unwrap();
    let auxv: Vec<usize> = auxv
        .as_chunks::<{ size_of::<usize>() }>()
        .0
        .iter()
        .map(|word| usize::from_ne_bytes(*word))
        .collect();
    let auxv = auxv.as_chunks::<2>().0;
    for key in [
        libc::AT_PHDR,
        libc::AT_PHENT,
        libc::AT_PHNUM,
        libc::AT_ENTRY,
        libc::AT_BASE,
        libc::AT_FLAGS,
        libc::AT_EXECFN,
        libc::AT_RANDOM,
    ] {
        let key = usize::try_from(key).unwrap();
        let value = auxv.iter().find(|entry| entry[0] == key).map(|entry| entry[1]);
        // SAFETY: `getauxval` takes any key.
        let expected = usize::try_from(unsafe { libc::getauxval(key.try_into().unwrap()) });
        assert_eq!(value, Some(expected.unwrap()), "auxv entry {key}");
    }
}

#[test(tokio::test)]
async fn proc_records_describe_the_program() -> anyhow::Result<()> {
    // Started by fspy, then by a tracked process.
    track_fn!((), |(): ()| check_own_records()).await?;
    track_fn!((), |(): ()| {
        let records = command_for_fn!((), |(): ()| check_own_records());
        assert!(Command::from(records).status().unwrap().success());
    })
    .await?;
    Ok(())
}

/// Where the kernel's records can't change, the program still runs, named
/// after what it exec'd.
#[test(tokio::test)]
async fn programs_run_where_proc_records_cannot_change() -> anyhow::Result<()> {
    track_fn!((), |(): ()| {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", SHELL]);
        let deny = libc::SECCOMP_RET_ERRNO | u32::try_from(libc::EPERM).unwrap();
        // SAFETY: the closure only makes system calls.
        unsafe { command.pre_exec(move || filter_prctl(libc::PR_SET_MM, deny)) };
        let (name, exe) = while_running(&mut command, |pid| {
            (name_once_ready(pid, io::empty()), fs::read_link(format!("/proc/{pid}/exe")).unwrap())
        });
        assert_eq!(name, "sh");
        // Without its records, a tracked observer can't find the program.
        assert!(is_launcher(&exe), "{}", exe.display());
    })
    .await?;
    Ok(())
}

/// Returns the `exe` link `name` at `dir`'s target, as `readlinkat` does.
fn read_link_at(dir: &fs::File, name: &CStr) -> PathBuf {
    let mut target = vec![0_u8; 4096];
    // SAFETY: `name` is a C string and `target` is writable for its length.
    let len = unsafe {
        libc::readlinkat(dir.as_raw_fd(), name.as_ptr(), target.as_mut_ptr().cast(), target.len())
    };
    target.truncate(usize::try_from(len).unwrap());
    PathBuf::from(OsStr::from_bytes(&target))
}

/// Returns the processes whose `exe` link names `program`, found as
/// `pidof /path` and `killall /path` do.
fn pids_running(program: &Path) -> Vec<u32> {
    fs::read_dir("/proc")
        .unwrap()
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
        .filter(|pid| fs::read_link(format!("/proc/{pid}/exe")).is_ok_and(|exe| exe == program))
        .collect()
}

/// Tracked processes see the `exe` links of other tracked processes name
/// their programs, as untracked.
#[test(tokio::test)]
async fn exe_links_name_programs_to_tracked_observers() -> anyhow::Result<()> {
    track_fn!((), |(): ()| {
        let shell = fs::canonicalize("/bin/sh").unwrap();
        while_running(Command::new("/bin/sh").args(["-c", SHELL]), |pid| {
            let exe = format!("/proc/{pid}/exe");
            for link in
                [&exe, &format!("/proc/{pid}/task/{pid}/exe"), &format!("/proc//{pid}/./exe")]
            {
                assert_eq!(fs::read_link(link).unwrap(), shell, "{link}");
            }
            let dir = fs::File::open(format!("/proc/{pid}")).unwrap();
            assert_eq!(read_link_at(&dir, c"exe"), shell);
            assert_eq!(fs::canonicalize(&exe).unwrap(), shell);
            // Following the link reaches the program.
            let (link, file) = (fs::metadata(&exe).unwrap(), fs::metadata(&shell).unwrap());
            assert_eq!((link.dev(), link.ino()), (file.dev(), file.ino()));
            assert!(
                fs::read(&exe).unwrap() == fs::read(&shell).unwrap(),
                "{exe} reads another file"
            );
            let output = Command::new(&exe).arg0("sh").args(["-c", "echo works"]).output().unwrap();
            assert_eq!(String::from_utf8_lossy(&output.stdout), "works\n");
            assert!(pids_running(&shell).contains(&pid), "pidof {} misses {pid}", shell.display());
        });

        // A zombie has no program, so its link names nothing.
        let mut child = Command::new("/bin/sh").args(["-c", "exit 0"]).spawn().unwrap();
        let pid = child.id();
        // SAFETY: `info` is writable, and `WNOWAIT` leaves the child a zombie.
        let exited = unsafe {
            let mut info = std::mem::zeroed::<libc::siginfo_t>();
            libc::waitid(libc::P_PID, pid, &raw mut info, libc::WEXITED | libc::WNOWAIT)
        };
        assert_eq!(exited, 0);
        let error = fs::read_link(format!("/proc/{pid}/exe")).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::ENOENT));
        assert!(child.wait().unwrap().success());

        // The link of a program replaced on disk reaches the replacement, as
        // a process's own link does.
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("replaced");
        fs::copy(&shell, &program).unwrap();
        while_running(Command::new(&program).arg0("sh").args(["-c", SHELL]), |pid| {
            fs::remove_file(&program).unwrap();
            fs::write(&program, "replacement").unwrap();
            let exe = format!("/proc/{pid}/exe");
            let mut deleted = program.clone().into_os_string();
            deleted.push(" (deleted)");
            assert_eq!(fs::read_link(&exe).unwrap(), Path::new(&deleted));
            assert!(fs::read(&exe).unwrap() == b"replacement", "{exe} reads another file");
        });
    })
    .await?;
    Ok(())
}
