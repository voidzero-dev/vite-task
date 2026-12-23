use std::{alloc::Allocator, ffi::OsStr, os::unix::ffi::OsStrExt, path::Path};

use fspy_exec::{Exec, absolute};
use fspy_nostd::BorrowedFd;
use fspy_nostd_alloc::to_vec_in;
use phf::{Set, phf_set};

use super::env::{append_path_env, ensure_env};
use crate::payload::{EncodedPayload, PAYLOAD_ENV_NAME};

/// Prepares a resolved exec to run tracked: swaps the program for fspy's own
/// build where the system's can't be injected into, and sets the environment
/// variables that inject the preload library.
///
/// A relative program is made absolute in the directory open at `cwd`, if that
/// directory's path can be read.
///
/// # Errors
///
/// Returns `EINVAL` if the environment already holds a different payload.
pub fn inject<A: Allocator + Clone>(
    command: &mut Exec<A>,
    cwd: BorrowedFd<'_>,
    encoded_payload: &EncodedPayload,
) -> nix::Result<()> {
    const DYLD_INSERT_LIBRARIES: &[u8] = b"DYLD_INSERT_LIBRARIES";

    let absolute = absolute(&command.program, cwd, command.allocator().clone());
    if !command.program.starts_with(b"/") {
        if let Ok(absolute) = &absolute {
            command.program.clone_from(absolute);
        } else if !command.program.contains(&b'/') {
            // The directory's path can't be read, so the program stays
            // relative. Without a slash, `posix_spawnp` would look for it in
            // `PATH` again.
            let mut program = to_vec_in(b"./", command.allocator().clone());
            program.extend_from_slice(&command.program);
            command.program = program;
        }
    }

    let program_path = absolute.unwrap_or_else(|_| command.program.clone());
    let program_path = Path::new(OsStr::from_bytes(&program_path));

    let injectable = if let (Some(parent), Some(file_name)) =
        (program_path.parent(), program_path.file_name())
    {
        if matches!(parent.as_os_str().as_bytes(), b"/bin" | b"/usr/bin") {
            let artifacts = &encoded_payload.payload.artifacts;
            if matches!(file_name.as_bytes(), b"sh" | b"bash") {
                command.program = to_vec_in(
                    artifacts.bash_path.as_os_str().as_bytes(),
                    command.allocator().clone(),
                );
                true
            } else if COREUTILS_FUNCTIONS.contains(file_name.as_bytes()) {
                command.program = to_vec_in(
                    artifacts.coreutils_path.as_os_str().as_bytes(),
                    command.allocator().clone(),
                );
                true
            } else {
                false
            }
        } else {
            true
        }
    } else {
        true
    };

    if injectable {
        // Append (don't overwrite) so a user-provided DYLD_INSERT_LIBRARIES
        // keeps working. fspy's shim goes last so user preloads that
        // short-circuit a libc call stay invisible to fspy — what the OS
        // actually executed is what we want to record.
        append_path_env(
            &mut command.envs,
            DYLD_INSERT_LIBRARIES,
            encoded_payload.payload.preload_path.as_os_str().as_bytes(),
        );
        ensure_env(&mut command.envs, PAYLOAD_ENV_NAME, encoded_payload.encoded_string)?;
    } else {
        command.envs.retain(|(name, _)| {
            name != DYLD_INSERT_LIBRARIES && name != PAYLOAD_ENV_NAME.as_bytes()
        });
    }
    Ok(())
}

pub static COREUTILS_FUNCTIONS: Set<&'static [u8]> = phf_set! {
    b"[", b"arch", b"b2sum", b"base32", b"base64", b"basename", b"basenc", b"cat",
    b"chgrp", b"chmod", b"chown", b"chroot", b"cksum", b"comm", b"cp", b"csplit",
    b"cut", b"date", b"dd", b"df", b"dir", b"dircolors", b"dirname", b"du", b"echo",
    b"env", b"expand", b"expr", b"factor", b"false", b"fmt", b"fold", b"groups",
    b"hashsum", b"head", b"hostid", b"hostname", b"id", b"install", b"join", b"kill",
    b"link", b"ln", b"logname", b"ls", b"md5sum", b"mkdir", b"mkfifo", b"mknod",
    b"mktemp", b"more", b"mv", b"nice", b"nl", b"nohup", b"nproc", b"numfmt", b"od",
    b"paste", b"pathchk", b"pinky", b"pr", b"printenv", b"printf", b"ptx", b"pwd",
    b"readlink", b"realpath", b"rm", b"rmdir", b"seq", b"sha1sum", b"sha224sum",
    b"sha256sum", b"sha384sum", b"sha512sum", b"shred", b"shuf", b"sleep", b"sort",
    b"split", b"stat", b"stdbuf", b"stty", b"sum", b"sync", b"tac", b"tail", b"tee",
    b"test", b"timeout", b"touch", b"tr", b"true", b"truncate", b"tsort", b"tty",
    b"uname", b"unexpand", b"uniq", b"unlink", b"uptime", b"users", b"vdir", b"wc",
    b"who", b"whoami", b"yes"
};
