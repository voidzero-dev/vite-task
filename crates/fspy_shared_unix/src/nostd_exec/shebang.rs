use allocator_api2::{alloc::Allocator, vec::Vec};
use bstr::ByteSlice as _;
use fspy_nostd::{Error, Result};

use super::{Exec, to_vec_in};

/// Maximum shebang recursion depth on Linux (`exec_binprm` allows 5 nested
/// `#!` hops and returns `ELOOP` on the 6th).
#[cfg_attr(
    not(any(target_os = "linux", target_os = "none")),
    expect(dead_code, reason = "used on Linux")
)]
pub const LINUX_MAX_RECURSION: usize = 5;

/// Maximum shebang recursion depth on macOS (XNU allows 1 `#!` hop and
/// rejects a nested `#!` interpreter with `ENOEXEC`).
#[cfg_attr(not(target_os = "macos"), expect(dead_code, reason = "used on macOS"))]
pub const MACOS_MAX_RECURSION: usize = 1;

/// Size of the buffer the macOS kernel reads the shebang line into (`IMG_SHSIZE`).
#[cfg_attr(
    not(any(target_os = "macos", test)),
    expect(dead_code, reason = "used on macOS and in cross-platform unit tests")
)]
pub const MACOS_MAX_LINE_LEN: usize = 512;

/// Size of the buffer the Linux kernel reads the shebang line into (`BINPRM_BUF_SIZE`).
pub const LINUX_MAX_LINE_LEN: usize = 256;

#[derive(Debug, Clone)]
pub struct Shebang<A: Allocator> {
    pub interpreter: Vec<u8, A>,
    pub arguments: Vec<Vec<u8, A>, A>,
}

const fn is_whitespace(c: u8) -> bool {
    c == b' ' || c == b'\t'
}

const fn trim_sp_tab_start(mut bytes: &[u8]) -> &[u8] {
    while let Some((&first, rest)) = bytes.split_first() {
        if is_whitespace(first) {
            bytes = rest;
        } else {
            break;
        }
    }
    bytes
}

const fn trim_sp_tab(mut bytes: &[u8]) -> &[u8] {
    bytes = trim_sp_tab_start(bytes);
    while let Some((&last, rest)) = bytes.split_last() {
        if is_whitespace(last) {
            bytes = rest;
        } else {
            break;
        }
    }
    bytes
}

#[derive(Clone, Copy, Debug)]
pub struct ParseShebangOptions {
    /// Whether to parse like XNU (see [`parse_xnu_shebang_line`]) rather than
    /// Linux `binfmt_script`.
    pub xnu: bool,
}

impl ParseShebangOptions {
    #[cfg_attr(
        not(any(target_os = "macos", test)),
        expect(dead_code, reason = "used on macOS and in cross-platform unit tests")
    )]
    #[must_use]
    pub const fn macos() -> Self {
        Self { xnu: true }
    }

    #[cfg_attr(
        not(any(target_os = "linux", target_os = "none", test)),
        expect(dead_code, reason = "used on Linux and in cross-platform unit tests")
    )]
    #[must_use]
    pub const fn linux() -> Self {
        Self { xnu: false }
    }
}

/// Parses the shebang line from an already-peeked file prefix (at most
/// [`LINUX_MAX_LINE_LEN`] or [`MACOS_MAX_LINE_LEN`] bytes), copying the
/// interpreter and arguments into `allocator`.
///
/// Returns [`Error::NOEXEC`] where the kernel would refuse the script instead
/// of running a truncated interpreter path.
pub fn parse_shebang_bytes<A: Allocator + Clone>(
    buf: &[u8],
    options: ParseShebangOptions,
    allocator: A,
) -> Result<Option<Shebang<A>>> {
    let Some(line) = buf.strip_prefix(b"#!") else {
        return Ok(None);
    };
    if options.xnu {
        return parse_xnu_shebang_line(line, allocator).map(Some);
    }
    parse_linux_shebang_line(buf, allocator).map(Some)
}

/// Parses a `#!` line exactly like Linux `binfmt_script`, which works on the
/// file's first [`LINUX_MAX_LINE_LEN`] bytes in a zero-padded buffer:
/// <https://github.com/torvalds/linux/blob/v6.12/fs/binfmt_script.c>.
///
/// The line ends at the first `\n` before any NUL. Without one, it runs to the
/// buffer's last byte, provided the interpreter is followed by a space, tab, or
/// NUL (otherwise it may be cut off). Trailing spaces and tabs are then
/// trimmed, which keeps those right before padding NULs, so `#!/bin/sh x `
/// at EOF passes `"x "`. Everything after the interpreter and its separator
/// is one argument, read up to its NUL.
fn parse_linux_shebang_line<A: Allocator + Clone>(buf: &[u8], allocator: A) -> Result<Shebang<A>> {
    let mut kbuf = [0u8; LINUX_MAX_LINE_LEN];
    let len = buf.len().min(LINUX_MAX_LINE_LEN);
    kbuf[..len].copy_from_slice(&buf[..len]);
    let buf_end = LINUX_MAX_LINE_LEN - 1;
    let next_non_spacetab =
        |kbuf: &[u8], first: usize, last: usize| (first..=last).find(|&i| !is_whitespace(kbuf[i]));
    let next_terminator = |kbuf: &[u8], first: usize, last: usize| {
        (first..=last).find(|&i| is_whitespace(kbuf[i]) || kbuf[i] == 0)
    };

    let mut i_end =
        if let Some(newline) = kbuf.iter().take_while(|&&ch| ch != 0).position(|&ch| ch == b'\n') {
            newline
        } else {
            let first = next_non_spacetab(&kbuf, 2, buf_end).ok_or(Error::NOEXEC)?;
            next_terminator(&kbuf, first, buf_end).ok_or(Error::NOEXEC)?;
            buf_end
        };
    // `kbuf[1]` is `!`, so trimming stops before the `#!` prefix.
    while is_whitespace(kbuf[i_end - 1]) {
        i_end -= 1;
    }
    let i_name = next_non_spacetab(&kbuf, 2, i_end)
        .filter(|&i_name| i_name != i_end)
        .ok_or(Error::NOEXEC)?;
    let i_sep = next_terminator(&kbuf, i_name, i_end);
    let i_arg = i_sep
        .filter(|&i_sep| kbuf[i_sep] != 0)
        .and_then(|i_sep| next_non_spacetab(&kbuf, i_sep, i_end));
    kbuf[i_end] = 0;
    if let (Some(i_sep), Some(_)) = (i_sep, i_arg) {
        kbuf[i_sep] = 0;
    }

    let c_string_at = |start: usize| {
        let bytes = &kbuf[start..];
        &bytes[..bytes.find_byte(0).unwrap_or(bytes.len())]
    };
    let mut arguments = Vec::new_in(allocator.clone());
    if let Some(i_arg) = i_arg {
        arguments.push(to_vec_in(c_string_at(i_arg), allocator.clone()));
    }
    Ok(Shebang { interpreter: to_vec_in(c_string_at(i_name), allocator), arguments })
}

/// Parses the bytes after `#!` like XNU `exec_shell_imgact`: the line must end
/// with `\n` or `#` within the window, and trailing spaces and tabs are
/// stripped from it. XNU then reads it as a C string, so a NUL cuts it short,
/// and splits it on spaces and tabs into the interpreter and its arguments,
/// where a space or tab right before that NUL yields one empty argument.
fn parse_xnu_shebang_line<A: Allocator + Clone>(line: &[u8], allocator: A) -> Result<Shebang<A>> {
    let Some(line_end) = line.find_byteset(b"\n#") else {
        return Err(Error::NOEXEC);
    };
    let line = trim_sp_tab(&line[..line_end]);
    let mut rest = line.find_byte(0).map_or(line, |nul| &line[..nul]);
    let mut interpreter = None;
    let mut arguments = Vec::new_in(allocator.clone());
    loop {
        let len = rest.iter().position(|ch| is_whitespace(*ch)).unwrap_or(rest.len());
        let token = to_vec_in(&rest[..len], allocator.clone());
        if interpreter.is_none() {
            interpreter = Some(token);
        } else {
            arguments.push(token);
        }
        if len == rest.len() {
            break;
        }
        rest = trim_sp_tab_start(&rest[len + 1..]);
    }
    let interpreter = interpreter.unwrap_or_else(|| Vec::new_in(allocator));
    if interpreter.is_empty() {
        return Err(Error::NOEXEC);
    }
    Ok(Shebang { interpreter, arguments })
}

/// Rewrites `exec` for a parsed `#!` hop, inserting `shebang.interpreter`,
/// `shebang.arguments`, and `script_arg` at the front of `exec.args`.
///
/// Safely handles an empty `exec.args` without panicking.
pub fn apply_shebang<A: Allocator + Clone>(
    exec: &mut Exec<A>,
    shebang: Shebang<A>,
    script_arg: Vec<u8, A>,
) {
    let allocator = exec.allocator().clone();
    let tail_len = exec.args.len().saturating_sub(1);
    let mut new_args = Vec::with_capacity_in(2 + shebang.arguments.len() + tail_len, allocator);
    new_args.push(shebang.interpreter.clone());
    new_args.extend(shebang.arguments);
    new_args.push(script_arg);
    let old_args = core::mem::replace(&mut exec.args, new_args);
    exec.args.extend(old_args.into_iter().skip(1));
    exec.program = shebang.interpreter;
}

#[cfg(test)]
mod tests {
    use allocator_api2::alloc::Global;

    use super::*;

    fn parse(content: &[u8], options: ParseShebangOptions) -> Result<Option<Shebang<Global>>> {
        let max_line_len = if options.xnu { MACOS_MAX_LINE_LEN } else { LINUX_MAX_LINE_LEN };
        let len = content.len().min(max_line_len);
        parse_shebang_bytes(&content[..len], options, Global)
    }

    fn script_with_interpreter_len(len: usize) -> (std::vec::Vec<u8>, std::vec::Vec<u8>) {
        let interpreter = [b"/".as_slice(), &vec![b'x'; len - 1]].concat();
        let script = [b"#!".as_slice(), &interpreter, b"\necho hi\n"].concat();
        (script, interpreter)
    }

    #[test]
    fn keeps_interpreter_paths_longer_than_128_bytes() {
        for options in [ParseShebangOptions::macos(), ParseShebangOptions::linux()] {
            let (script, interpreter) = script_with_interpreter_len(200);
            let shebang = parse(&script, options).unwrap().unwrap();
            assert_eq!(shebang.interpreter, interpreter.as_slice());
        }
    }

    #[test]
    fn macos_and_linux_line_limits_and_delimiters() {
        let (script, interpreter) = script_with_interpreter_len(509);
        assert_eq!(
            parse(&script, ParseShebangOptions::macos()).unwrap().unwrap().interpreter,
            interpreter.as_slice()
        );
        let (script, _) = script_with_interpreter_len(510);
        assert_eq!(parse(&script, ParseShebangOptions::macos()).unwrap_err(), Error::NOEXEC);
        assert_eq!(parse(b"#!/bin/sh", ParseShebangOptions::macos()).unwrap_err(), Error::NOEXEC);

        let (script, interpreter) = script_with_interpreter_len(253);
        assert_eq!(
            parse(&script, ParseShebangOptions::linux()).unwrap().unwrap().interpreter,
            interpreter.as_slice()
        );
        let (script, _) = script_with_interpreter_len(254);
        assert_eq!(parse(&script, ParseShebangOptions::linux()).unwrap_err(), Error::NOEXEC);
        assert_eq!(
            parse(b"#!/bin/sh -e", ParseShebangOptions::linux()).unwrap().unwrap().arguments,
            [b"-e"]
        );
        assert_eq!(parse(b"#! \n", ParseShebangOptions::linux()).unwrap_err(), Error::NOEXEC);
        assert!(parse(b"\x7fELF", ParseShebangOptions::linux()).unwrap().is_none());

        // XNU needs `\n` or `#` within its window even after a NUL, then reads
        // the line as a C string: the NUL ends both the interpreter and the
        // arguments, and a space right before it yields one empty argument.
        let macos = ParseShebangOptions::macos();
        assert_eq!(parse(b"#!/bin/sh\0", macos).unwrap_err(), Error::NOEXEC);
        let nul = parse(b"#!/bin/sh\0ignored\n", macos).unwrap().unwrap();
        assert_eq!(nul.interpreter.as_slice(), b"/bin/sh");
        assert!(nul.arguments.is_empty());
        let nul_arg = parse(b"#!helper one\0junk two\n", macos).unwrap().unwrap();
        assert_eq!(nul_arg.interpreter.as_slice(), b"helper");
        assert_eq!(nul_arg.arguments, [b"one"]);
        let nul_empty = parse(b"#!helper \0x\n", macos).unwrap().unwrap();
        assert_eq!(nul_empty.arguments, [b""]);
        let split = parse(b"#!  /bin/sh  -e  -x  \n", macos).unwrap().unwrap();
        assert_eq!(split.interpreter.as_slice(), b"/bin/sh");
        assert_eq!(split.arguments, [b"-e".as_slice(), b"-x"]);

        // Linux trims trailing spaces only where `binfmt_script` does: before a
        // newline, or at the end of a full buffer, but not before the padding
        // NULs after a short file or before an embedded NUL.
        let linux = ParseShebangOptions::linux();
        assert_eq!(parse(b"#!/bin/sh x \n", linux).unwrap().unwrap().arguments, [b"x"]);
        assert_eq!(parse(b"#!/bin/sh x ", linux).unwrap().unwrap().arguments, [b"x "]);
        assert_eq!(parse(b"#!/bin/sh ", linux).unwrap().unwrap().arguments, [b""]);
        assert_eq!(parse(b"#!/bin/sh x \0junk\n", linux).unwrap().unwrap().arguments, [b"x "]);
        assert!(parse(b"#!/bin/sh\n", linux).unwrap().unwrap().arguments.is_empty());
        let padded = |len: usize| {
            let mut script = b"#!/bin/sh ".to_vec();
            script.resize(len - 1, b'a');
            script.push(b' ');
            script
        };
        let arg = |len| parse(&padded(len), linux).unwrap().unwrap().arguments[0].clone();
        assert_eq!(arg(254).last(), Some(&b' '), "254-byte EOF keeps the trailing space");
        assert_eq!(arg(255).last(), Some(&b'a'), "255-byte EOF trims it");

        // Linux & XNU stop at NUL and only trim space/tab (NOT `\r`).
        let crlf = parse(b"#!/bin/sh\r\n", ParseShebangOptions::linux()).unwrap().unwrap();
        assert_eq!(crlf.interpreter.as_slice(), b"/bin/sh\r");
        let crlf_arg = parse(b"#!/bin/sh -e\r\n", ParseShebangOptions::linux()).unwrap().unwrap();
        assert_eq!(crlf_arg.interpreter.as_slice(), b"/bin/sh");
        assert_eq!(crlf_arg.arguments[0].as_slice(), b"-e\r");
        let nul = parse(b"#!/bin/sh\0ignored\n", ParseShebangOptions::linux()).unwrap().unwrap();
        assert_eq!(nul.interpreter.as_slice(), b"/bin/sh");
    }

    #[test]
    fn apply_shebang_handles_empty_and_non_empty_args() {
        let shebang = Shebang {
            interpreter: to_vec_in(b"/bin/sh", Global),
            arguments: {
                let mut v = Vec::new_in(Global);
                v.push(to_vec_in(b"-e", Global));
                v
            },
        };
        let mut exec = Exec {
            program: to_vec_in(b"/tmp/s.sh", Global),
            args: Vec::new_in(Global),
            envs: Vec::new_in(Global),
        };
        apply_shebang(&mut exec, shebang.clone(), to_vec_in(b"/tmp/s.sh", Global));
        assert_eq!(exec.program.as_slice(), b"/bin/sh");
        assert_eq!(
            exec.args.iter().map(Vec::as_slice).collect::<std::vec::Vec<_>>(),
            vec![b"/bin/sh".as_slice(), b"-e", b"/tmp/s.sh"]
        );

        let mut args = Vec::new_in(Global);
        args.push(to_vec_in(b"orig0", Global));
        args.push(to_vec_in(b"a1", Global));
        let mut exec =
            Exec { program: to_vec_in(b"/tmp/s.sh", Global), args, envs: Vec::new_in(Global) };
        apply_shebang(&mut exec, shebang, to_vec_in(b"/tmp/s.sh", Global));
        assert_eq!(
            exec.args.iter().map(Vec::as_slice).collect::<std::vec::Vec<_>>(),
            vec![b"/bin/sh".as_slice(), b"-e", b"/tmp/s.sh", b"a1"]
        );
    }
}
