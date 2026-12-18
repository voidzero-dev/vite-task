//! Converts the paths the Windows preload sends to Win32 paths.

/// The longest a plain Win32 path can be, NUL included.
const MAX_PATH: usize = 260;
/// The longest a file name can be.
const MAX_NAME_LEN: usize = 255;

const SEP: u16 = b'\\' as u16;
const VERBATIM: &[u8] = br"\\?\";

/// Converts `path`, as the Windows preload sent it, to a Win32 path.
///
/// The preload sends NT paths (`\??\C:\…`) as well as Win32 ones, depending
/// on how the traced process named the file. NT paths become the Win32
/// paths that name the same objects:
///
/// - `\??\…` becomes `\\?\…`;
/// - any other NT path, such as `\Device\HarddiskVolume1\…`, becomes
///   `\\?\GLOBALROOT\Device\HarddiskVolume1\…`.
///
/// Then [`simplify`] turns a verbatim drive path into a plain one where that
/// names the same file. Anything else is returned as is.
///
/// Only ASCII code units are looked at, so the rest, unpaired surrogates
/// included, is kept as is.
pub fn to_win32(path: &[u16]) -> Vec<u16> {
    let nt_rest = strip_ascii_prefix(path, br"\??\");
    let prefix: &[u8] = match nt_rest {
        Some(_) => VERBATIM,
        // A single `\` starts an NT path; `\\` starts a Win32 one.
        None if path.first() == Some(&SEP) && path.get(1) != Some(&SEP) => br"\\?\GLOBALROOT",
        None => &[],
    };
    let rest = nt_rest.unwrap_or(path);
    let path: Vec<u16> =
        prefix.iter().copied().map(u16::from).chain(rest.iter().copied()).collect();
    simplify(&path).unwrap_or(path)
}

/// The plain form of the verbatim drive path `path` (`\\?\C:\…`), if that
/// names the same file.
///
/// The rules are the `dunce` crate's: the plain path (`C:\…`) must be what
/// the Win32 API leaves as is. So it is shorter than `MAX_PATH`, and each
/// name in it is a valid file name that isn't a reserved device name such as
/// `NUL`, and doesn't end in `.` or a space, which rules out `.` and `..`.
fn simplify(path: &[u16]) -> Option<Vec<u16>> {
    let plain = strip_ascii_prefix(path, VERBATIM)?;
    if !is_drive_root(plain) || plain.len() >= MAX_PATH {
        return None;
    }
    let mut names = plain.get(3..)?.split(|&unit| unit == SEP).peekable();
    while let Some(name) = names.next() {
        // A trailing separator, as in `C:\`, leaves an empty last name.
        let is_trailing = name.is_empty() && names.peek().is_none();
        if !is_trailing && !is_valid_name(name) {
            return None;
        }
    }
    Some(plain.to_vec())
}

/// Whether `path` starts with a drive root, such as `C:\`.
fn is_drive_root(path: &[u16]) -> bool {
    matches!(path, [drive, colon, sep, ..]
        if u8::try_from(*drive).is_ok_and(|drive| drive.is_ascii_alphabetic())
            && *colon == u16::from(b':')
            && *sep == SEP)
}

/// Whether `name` is a valid file name that the Win32 API leaves as is.
fn is_valid_name(name: &[u16]) -> bool {
    const INVALID: &[u8] = br#"<>:"/\|?*"#;
    !name.is_empty()
        && name.len() <= MAX_NAME_LEN
        && !name
            .iter()
            .any(|&unit| unit < 32 || u8::try_from(unit).is_ok_and(|unit| INVALID.contains(&unit)))
        && !name.last().is_some_and(|&unit| unit == u16::from(b'.') || unit == u16::from(b' '))
        && !is_reserved(name)
}

/// Whether `name` is a reserved device name, such as `NUL` or `com1.txt`.
fn is_reserved(name: &[u16]) -> bool {
    const NAMES: [&[u8]; 6] = [b"CON", b"PRN", b"AUX", b"NUL", b"CONIN$", b"CONOUT$"];
    // The extension doesn't matter, nor do spaces before it.
    let stem = name.split(|&unit| unit == u16::from(b'.')).next().unwrap_or_default();
    let stem = stem
        .iter()
        .rposition(|&unit| unit != u16::from(b' '))
        .map_or(&[][..], |last| stem.get(..=last).unwrap_or_default());
    let is = |ascii: &[u8]| stem.len() == ascii.len() && strip_ascii_prefix(stem, ascii).is_some();
    NAMES.into_iter().any(is)
        || matches!(stem, [_, _, _, number]
            if (strip_ascii_prefix(stem, b"COM").is_some()
                || strip_ascii_prefix(stem, b"LPT").is_some())
                // `0`–`9`, `¹`, `²` and `³`.
                && ((u16::from(b'0')..=u16::from(b'9')).contains(number)
                    || [0xB9, 0xB2, 0xB3].contains(number)))
}

/// `path` without the ASCII `prefix`, compared ignoring ASCII case, if it
/// starts with it.
fn strip_ascii_prefix<'a>(path: &'a [u16], prefix: &[u8]) -> Option<&'a [u16]> {
    let (head, rest) = path.split_at_checked(prefix.len())?;
    head.iter()
        .zip(prefix)
        .all(|(&unit, byte)| u8::try_from(unit).is_ok_and(|unit| unit.eq_ignore_ascii_case(byte)))
        .then_some(rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wide(path: &str) -> Vec<u16> {
        path.encode_utf16().collect()
    }

    #[track_caller]
    fn assert_win32(path: &str, expected: &str) {
        assert_eq!(String::from_utf16(&to_win32(&wide(path))).unwrap(), expected);
    }

    #[test]
    fn nt_paths_become_win32_paths() {
        assert_win32(r"\??\C:\foo\bar", r"C:\foo\bar");
        assert_win32(r"\??\C:\", r"C:\");
        assert_win32(r"\??\UNC\server\share\foo", r"\\?\UNC\server\share\foo");
        assert_win32(r"\??\pipe\foo", r"\\?\pipe\foo");
    }

    #[test]
    fn other_nt_paths_go_through_globalroot() {
        assert_win32(r"\Device\HarddiskVolume1\foo", r"\\?\GLOBALROOT\Device\HarddiskVolume1\foo");
        assert_win32(r"\GLOBAL??\C:\foo", r"\\?\GLOBALROOT\GLOBAL??\C:\foo");
    }

    #[test]
    fn verbatim_drive_paths_are_simplified() {
        assert_win32(r"\\?\C:\foo", r"C:\foo");
        assert_win32(r"\\?\c:\foo\", r"c:\foo\");
    }

    #[test]
    fn win32_paths_are_otherwise_kept() {
        assert_win32(r"\\?\UNC\server\share\foo", r"\\?\UNC\server\share\foo");
        assert_win32(r"\\?\Volume{1234}\foo", r"\\?\Volume{1234}\foo");
        assert_win32(r"\\.\C:\foo", r"\\.\C:\foo");
        assert_win32(r"\\server\share\foo", r"\\server\share\foo");
        assert_win32(r"C:\foo.\bar", r"C:\foo.\bar");
        assert_win32(r"foo\bar", r"foo\bar");
        assert_win32("", "");
    }

    #[test]
    fn long_paths_stay_verbatim() {
        // 259 long, which fits in `MAX_PATH` with the NUL.
        let fits = format!(r"C:\{}\{}", "a".repeat(100), "b".repeat(155));
        let too_long = format!(r"C:\{}\{}", "a".repeat(100), "b".repeat(156));
        assert_win32(&format!(r"\??\{fits}"), &fits);
        assert_win32(&format!(r"\??\{too_long}"), &format!(r"\\?\{too_long}"));
    }

    #[test]
    fn reserved_names_stay_verbatim() {
        for name in ["NUL", "con", "Aux.txt", "CON .txt", "com1", "LPT9.log", "COM¹", "CONIN$"] {
            assert_win32(&format!(r"\??\C:\foo\{name}"), &format!(r"\\?\C:\foo\{name}"));
        }
        for name in ["NULL", "con1", "COM", "COM10", "nul_", "xCON"] {
            assert_win32(&format!(r"\??\C:\foo\{name}"), &format!(r"C:\foo\{name}"));
        }
    }

    #[test]
    fn names_the_win32_api_would_change_stay_verbatim() {
        for name in ["foo.", "foo ", ".", "..", "a/b", "a:b", "a*b", "a\tb"] {
            assert_win32(&format!(r"\??\C:\{name}\bar"), &format!(r"\\?\C:\{name}\bar"));
        }
        assert_win32(r"\??\C:\foo\\bar", r"\\?\C:\foo\\bar");
        let long_name = "a".repeat(256);
        assert_win32(&format!(r"\??\C:\{long_name}"), &format!(r"\\?\C:\{long_name}"));
    }

    #[test]
    fn unpaired_surrogates_are_kept() {
        let mut path = wide(r"\??\C:\foo");
        path.push(0xD800);
        let mut expected = wide(r"C:\foo");
        expected.push(0xD800);
        assert_eq!(to_win32(&path), expected);
    }
}
