// This is a standalone test utility binary that deliberately uses std types
// rather than the project's custom types (vt_str, vt_path, etc.).
#![expect(clippy::disallowed_types, reason = "standalone test utility uses std types")]
#![expect(clippy::disallowed_macros, reason = "standalone test utility uses std macros")]
#![expect(clippy::disallowed_methods, reason = "standalone test utility uses std methods")]
#![expect(clippy::print_stderr, reason = "CLI tool error output")]
#![expect(clippy::print_stdout, reason = "CLI tool output")]

mod age_files;
mod barrier;
mod broken_stdout;
mod check_tty;
mod cp;
mod exit;
mod exit_on_ctrlc;
mod fs;
mod grep_file;
mod hold_reads;
mod list_dir;
mod mkdir;
mod pipe_stdin;
mod pipe_stdout;
mod print;
mod print_color;
mod print_cwd;
mod print_env;
mod print_file;
mod read_link;
mod read_stdin;
mod replace_file_content;
mod rm;
#[cfg(target_os = "linux")]
mod small_dev_shm;
mod stalled_remote_cache;
mod stat_file;
mod stat_many;
mod symlink;
mod touch_file;
#[cfg(windows)]
mod unc_cwd;
mod write_file;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        eprintln!("Usage: vtt <subcommand> [args...]");
        eprintln!(
            "Subcommands: age-files, barrier, broken-stdout, check-tty, cp, exit, exit-on-ctrlc, fs, grep-file, hold-reads, list-dir, mkdir, pipe-stdin, pipe-stdout, print, print-color, print-cwd, print-env, print-file, read-link, read-stdin, replace-file-content, rm, small_dev_shm, stalled-remote-cache, stat-file, stat-many, symlink, touch-file, unc-cwd, write-file"
        );
        std::process::exit(1);
    }

    let result: Result<(), Box<dyn std::error::Error>> = match args[1].as_str() {
        "age-files" => age_files::run(&args[2..]),
        "barrier" => barrier::run(&args[2..]),
        "broken-stdout" => broken_stdout::run(&args[2..]),
        "check-tty" => {
            check_tty::run();
            Ok(())
        }
        "cp" => cp::run(&args[2..]),
        "exit" => exit::run(&args[2..]),
        "exit-on-ctrlc" => exit_on_ctrlc::run(),
        "fs" => fs::run(&args[2..]),
        "grep-file" => {
            grep_file::run(&args[2..]);
            Ok(())
        }
        "hold-reads" => hold_reads::run(&args[2..]),
        "list-dir" => list_dir::run(&args[2..]),
        "mkdir" => mkdir::run(&args[2..]),
        "pipe-stdin" => pipe_stdin::run(&args[2..]),
        "pipe-stdout" => pipe_stdout::run(&args[2..]),
        "print" => {
            print::run(&args[2..]);
            Ok(())
        }
        "print-color" => print_color::run(&args[2..]),
        "print-cwd" => print_cwd::run(),
        "print-env" => print_env::run(&args[2..]),
        "print-file" => print_file::run(&args[2..]),
        "read-link" => read_link::run(&args[2..]),
        "read-stdin" => read_stdin::run(),
        "replace-file-content" => replace_file_content::run(&args[2..]),
        "rm" => rm::run(&args[2..]),
        #[cfg(target_os = "linux")]
        "small_dev_shm" => small_dev_shm::run(&args[2..]).map_err(Into::into),
        #[cfg(not(target_os = "linux"))]
        "small_dev_shm" => Err("vtt small_dev_shm is only supported on Linux".into()),
        "stalled-remote-cache" => stalled_remote_cache::run(&args[2..]),
        "stat-file" => {
            stat_file::run(&args[2..]);
            Ok(())
        }
        "stat-many" => stat_many::run(&args[2..]),
        "symlink" => symlink::run(&args[2..]),
        "touch-file" => touch_file::run(&args[2..]),
        #[cfg(windows)]
        "unc-cwd" => unc_cwd::run(&args[2..]),
        #[cfg(not(windows))]
        "unc-cwd" => Err("vtt unc-cwd is only supported on Windows".into()),
        "write-file" => write_file::run(&args[2..]),
        other => {
            eprintln!("Unknown subcommand: {other}");
            std::process::exit(1);
        }
    };

    if let Err(err) = result {
        eprintln!("{err}");
        std::process::exit(1);
    }
}
