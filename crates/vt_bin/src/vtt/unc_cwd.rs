use std::{ffi::OsString, os::windows::ffi::OsStrExt as _, path::PathBuf};

const USAGE: &str = "Usage: vtt unc-cwd [--verbatim] -- <command> [args...]";

/// unc-cwd \[`--verbatim`\] -- `<command>` \[`<args>`...\]
///
/// Runs `<command>` in the current directory reached through the local admin
/// share, as `\\localhost\C$\…`, or as `\\?\UNC\localhost\C$\…` with
/// `--verbatim`, and exits with its exit code.
pub fn run(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let (verbatim, args) = match args {
        [flag, args @ ..] if flag == "--verbatim" => (true, args),
        args => (false, args),
    };
    let [separator, program, args @ ..] = args else {
        return Err(USAGE.into());
    };
    if separator != "--" {
        return Err(USAGE.into());
    }

    let cwd = std::env::current_dir()?;
    let wide: Vec<u16> = cwd.as_os_str().encode_wide().collect();
    let local = wide.strip_prefix(&[0x5C, 0x5C, 0x3F, 0x5C][..]).unwrap_or(&wide);
    let [drive, colon, rest @ ..] = local else {
        return Err(format!("{} is not on a drive", cwd.display()).into());
    };
    if *colon != u16::from(b':') || rest.first() != Some(&u16::from(b'\\')) {
        return Err(format!("{} is not on a drive", cwd.display()).into());
    }
    let share = if verbatim { r"\\?\UNC\localhost\" } else { r"\\localhost\" };
    let mut unc: Vec<u16> = share.encode_utf16().collect();
    unc.push(*drive);
    unc.push(u16::from(b'$'));
    unc.extend_from_slice(rest);
    let unc = PathBuf::from(<OsString as std::os::windows::ffi::OsStringExt>::from_wide(&unc));

    let status = std::process::Command::new(program).args(args).current_dir(unc).status()?;
    std::process::exit(status.code().unwrap_or(1));
}
