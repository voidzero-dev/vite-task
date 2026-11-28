mod test_utils;

use std::{
    env::{current_dir, join_paths, split_paths, var_os, vars_os},
    ffi::{OsStr, OsString},
    iter,
    path::PathBuf,
};

use fspy::{PathAccess, PathAccessIterable};
use ntest::test_case;
use test_utils::assert_contains;

fn resolve_runtime(runtime: &str) -> anyhow::Result<(PathBuf, OsString)> {
    let manifest_dir = PathBuf::from(var_os("CARGO_MANIFEST_DIR").unwrap());
    let tools_bin =
        manifest_dir.parent().unwrap().parent().unwrap().join("packages/tools/node_modules/.bin");
    let path =
        join_paths(iter::once(tools_bin).chain(var_os("PATH").iter().flat_map(split_paths)))?;
    let program = which::which_in(runtime, Some(&path), current_dir()?)?;
    Ok((program, path))
}

fn track_script(
    runtime: &str,
    script: &str,
    args: &[&OsStr],
) -> anyhow::Result<PathAccessIterable> {
    let (program, path) = resolve_runtime(runtime)?;

    let mut command = fspy::Command::new(program);
    command.envs(vars_os()).env("PATH", path); // https://github.com/jdx/mise/discussions/5968
    let script = format!(
        "const fs = require('node:fs'); \
         const child_process = require('node:child_process'); \
         {script}"
    );
    if runtime == "deno" {
        command.args(["eval", "--ext=cjs"]).arg(script).args(args);
    } else {
        command.arg("-e").arg(script).args(args);
    }

    // `ntest::test_case` generates synchronous `#[test]` functions, so drive
    // fspy's asynchronous process tracking from this shared helper.
    tokio::runtime::Runtime::new()?.block_on(async {
        let child = command.spawn(tokio_util::sync::CancellationToken::new()).await?;
        let termination = child.wait_handle.await?;
        assert!(termination.status.success());
        Ok(termination
            .path_accesses
            .expect("the tracking region holds every record this run makes"))
    })
}

// Deno does not distribute a musl runtime. Node and Bun are covered on every
// target (Bun's direct syscalls on Linux are traced via `fspy_preload_linux`).
#[test_case("node")]
#[ignore = "requires node"]
#[test_case("bun")]
#[ignore = "requires node"]
#[cfg_attr(not(target_env = "musl"), test_case("deno"))]
#[cfg_attr(not(target_env = "musl"), ignore = "requires node")]
fn read_sync(runtime: &str) -> anyhow::Result<()> {
    let accesses = track_script(runtime, "try { fs.readFileSync('hello') } catch {}", &[])?;
    assert_contains(&accesses, current_dir().unwrap().join("hello").as_path(), PathAccess::Read);
    Ok(())
}

#[test_case("node")]
#[ignore = "requires node"]
#[test_case("bun")]
#[ignore = "requires node"]
#[cfg_attr(not(target_env = "musl"), test_case("deno"))]
#[cfg_attr(not(target_env = "musl"), ignore = "requires node")]
fn exist_sync(runtime: &str) -> anyhow::Result<()> {
    let accesses = track_script(runtime, "try { fs.existsSync('hello') } catch {}", &[])?;
    assert_contains(&accesses, current_dir().unwrap().join("hello").as_path(), PathAccess::Read);
    Ok(())
}

#[test_case("node")]
#[ignore = "requires node"]
#[test_case("bun")]
#[ignore = "requires node"]
#[cfg_attr(not(target_env = "musl"), test_case("deno"))]
#[cfg_attr(not(target_env = "musl"), ignore = "requires node")]
fn stat_sync(runtime: &str) -> anyhow::Result<()> {
    let accesses = track_script(runtime, "try { fs.statSync('hello') } catch {}", &[])?;
    assert_contains(&accesses, current_dir().unwrap().join("hello").as_path(), PathAccess::Read);
    Ok(())
}

#[test_case("node")]
#[ignore = "requires node"]
#[test_case("bun")]
#[ignore = "requires node"]
#[cfg_attr(not(target_env = "musl"), test_case("deno"))]
#[cfg_attr(not(target_env = "musl"), ignore = "requires node")]
fn create_read_stream(runtime: &str) -> anyhow::Result<()> {
    let accesses = track_script(
        runtime,
        "try { fs.createReadStream('hello').on('error', () => {}) } catch {}",
        &[],
    )?;
    assert_contains(&accesses, current_dir().unwrap().join("hello").as_path(), PathAccess::Read);
    Ok(())
}

#[test_case("node")]
#[ignore = "requires node"]
#[test_case("bun")]
#[ignore = "requires node"]
#[cfg_attr(not(target_env = "musl"), test_case("deno"))]
#[cfg_attr(not(target_env = "musl"), ignore = "requires node")]
fn create_write_stream(runtime: &str) -> anyhow::Result<()> {
    let tmpdir = tempfile::tempdir()?;
    let file_path = tmpdir.path().join("hello");
    let accesses = track_script(
        runtime,
        "try { fs.createWriteStream(process.argv.at(-1)).on('error', () => {}) } catch {}",
        &[file_path.as_os_str()],
    )?;
    assert_contains(&accesses, file_path.as_path(), PathAccess::Write);
    Ok(())
}

#[test_case("node")]
#[ignore = "requires node"]
#[test_case("bun")]
#[ignore = "requires node"]
#[cfg_attr(not(target_env = "musl"), test_case("deno"))]
#[cfg_attr(not(target_env = "musl"), ignore = "requires node")]
fn write_sync(runtime: &str) -> anyhow::Result<()> {
    let tmpdir = tempfile::tempdir()?;
    let file_path = tmpdir.path().join("hello");
    let accesses = track_script(
        runtime,
        "try { fs.writeFileSync(process.argv.at(-1), '') } catch {}",
        &[file_path.as_os_str()],
    )?;
    assert_contains(&accesses, &file_path, PathAccess::Write);
    Ok(())
}

#[test_case("node")]
#[ignore = "requires node"]
#[test_case("bun")]
#[ignore = "requires node"]
#[cfg_attr(not(target_env = "musl"), test_case("deno"))]
#[cfg_attr(not(target_env = "musl"), ignore = "requires node")]
fn symlink_junction_sync(runtime: &str) -> anyhow::Result<()> {
    let tmpdir = tempfile::tempdir()?;
    // Long names, as in `rust_std::symlink_destination`.
    let tmp_path = tmpdir.path().canonicalize()?;
    let target = tmp_path.join("target");
    let link = tmp_path.join("link");
    std::fs::create_dir(&target)?;
    // A junction on Windows, as nf3 makes them; a symlink elsewhere.
    let accesses = track_script(
        runtime,
        "try { fs.symlinkSync(process.argv.at(-2), process.argv.at(-1), 'junction') } catch {}",
        &[target.as_os_str(), link.as_os_str()],
    )?;
    #[cfg(unix)]
    assert_contains(&accesses, &link, PathAccess::Write);
    // A junction is a folder, recorded as a mkdir, with a mount point set on
    // it.
    #[cfg(windows)]
    test_utils::assert_includes(&accesses, &link, PathAccess::Write);
    Ok(())
}

#[test_case("node")]
#[ignore = "requires node"]
#[test_case("bun")]
#[ignore = "requires node"]
#[cfg_attr(not(target_env = "musl"), test_case("deno"))]
#[cfg_attr(not(target_env = "musl"), ignore = "requires node")]
fn read_dir_sync(runtime: &str) -> anyhow::Result<()> {
    let accesses = track_script(runtime, "try { fs.readdirSync('.') } catch {}", &[])?;
    assert_contains(&accesses, &current_dir().unwrap(), PathAccess::ReadDir);
    Ok(())
}

#[test_case("node")]
#[ignore = "requires node"]
#[test_case("bun")]
#[ignore = "requires node"]
#[cfg_attr(not(target_env = "musl"), test_case("deno"))]
#[cfg_attr(not(target_env = "musl"), ignore = "requires node")]
fn subprocess(runtime: &str) -> anyhow::Result<()> {
    let cmd = if cfg!(windows) {
        r"'cmd', ['/c', 'type hello']"
    } else {
        r"'/bin/sh', ['-c', 'cat hello']"
    };
    let accesses = track_script(
        runtime,
        &format!("try {{ child_process.spawnSync({cmd}, {{ stdio: 'ignore' }}) }} catch {{}}"),
        &[],
    )?;
    assert_contains(&accesses, current_dir().unwrap().join("hello").as_path(), PathAccess::Read);
    Ok(())
}

#[test_case("node")]
#[ignore = "requires node"]
#[test_case("bun")]
#[ignore = "requires node"]
#[cfg_attr(not(target_env = "musl"), test_case("deno"))]
#[cfg_attr(not(target_env = "musl"), ignore = "requires node")]
fn fork_ipc(runtime: &str) -> anyhow::Result<()> {
    let tmpdir = tempfile::tempdir()?;
    let tmp_path = std::fs::canonicalize(tmpdir.path())?;
    let data_path = tmp_path.join("data.txt");
    std::fs::write(&data_path, "hello-ipc")?;
    let child_path = tmp_path.join("child.cjs");
    std::fs::write(
        &child_path,
        "const fs = require('node:fs');\n\
         const content = fs.readFileSync(process.argv.at(-1), 'utf8');\n\
         process.send(content, () => { process.disconnect(); });\n",
    )?;
    let accesses = track_script(
        runtime,
        "const child = child_process.fork(process.argv.at(-2), [process.argv.at(-1)]); \
         let received = null; \
         child.on('message', (msg) => { received = msg; }); \
         child.on('exit', (code) => { \
           if (code !== 0 || received !== 'hello-ipc') process.exit(1); \
         });",
        &[child_path.as_os_str(), data_path.as_os_str()],
    )?;
    assert_contains(&accesses, &data_path, PathAccess::Read);
    Ok(())
}

/// `process.title` overwrites the argv strings. The tracked program keeps the
/// kernel's argument strings, so `/proc/self/cmdline` shows the new title, both
/// when spawned directly and after a nested `exec`.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires node"]
fn process_title_shows_in_proc_cmdline() -> anyhow::Result<()> {
    let (node, path) = resolve_runtime("node")?;
    let script = "process.title = 'fspy-title-probe'; \
         const cmdline = require('node:fs').readFileSync('/proc/self/cmdline', 'latin1'); \
         if (!cmdline.startsWith('fspy-title-probe\\0')) { \
           console.error(JSON.stringify(cmdline)); process.exit(1); \
         }";
    for nested in [false, true] {
        let mut command = if nested {
            let mut command = fspy::Command::new("/bin/sh");
            command.args(["-c", "exec \"$0\" -e \"$1\""]).arg(&node).arg(script);
            command
        } else {
            let mut command = fspy::Command::new(&node);
            command.arg("-e").arg(script);
            command
        };
        command.envs(vars_os()).env("PATH", &path);
        tokio::runtime::Runtime::new()?.block_on(async {
            let child = command.spawn(tokio_util::sync::CancellationToken::new()).await?;
            let termination = child.wait_handle.await?;
            assert!(termination.status.success(), "nested={nested}: {:?}", termination.status);
            anyhow::Ok(())
        })?;
    }
    Ok(())
}
