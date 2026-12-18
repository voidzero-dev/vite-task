//! Converts the paths the Windows preload sends to Win32 paths.

/// The longest a plain Win32 path can be, NUL included.
const MAX_PATH: usize = 260;
/// The longest a file name can be.
const MAX_NAME_LEN: usize = 255;

const SEP: u16 = b'\\' as u16;
const VERBATIM: &[u8] = br"\\?\";

/// Converts `path`, as the Windows preload sent it, to a Win32 path.
///
/// The preload sends NT paths (`\??\C:\…`), verbatim paths (`\\?\C:\…`) and
/// plain ones (`C:\…`), depending on how the traced process named the file.
/// Each is the name the kernel was asked to open, so it first becomes the
/// verbatim path for that name:
///
/// - `\??\…`, `\GLOBAL??\…` and `\\.\…` become `\\?\…`;
/// - any other NT path, such as `\Device\HarddiskVolume1\…`, becomes
///   `\\?\GLOBALROOT\Device\HarddiskVolume1\…`;
/// - `C:\…` becomes `\\?\C:\…`, and `\\server\share\…` becomes
///   `\\?\UNC\server\share\…`.
///
/// Then [`simplify`] turns it into a plain path where that names the same
/// file. Anything else, such as a relative path, is returned as is.
///
/// Only ASCII code units are looked at, so the rest, unpaired surrogates
/// included, is kept as is.
pub fn to_win32(path: &[u16]) -> Vec<u16> {
    let Some(verbatim) = to_verbatim(path) else {
        return path.to_vec();
    };
    simplify(&verbatim).unwrap_or(verbatim)
}

fn to_verbatim(path: &[u16]) -> Option<Vec<u16>> {
    let (prefix, rest): (&[u8], &[u16]) = if strip_ascii_prefix(path, VERBATIM).is_some() {
        return Some(path.to_vec());
    } else if let Some(rest) = strip_ascii_prefix(path, br"\??\")
        .or_else(|| strip_ascii_prefix(path, br"\GLOBAL??\"))
        .or_else(|| strip_ascii_prefix(path, br"\\.\"))
    {
        (VERBATIM, rest)
    } else if let Some(rest) = strip_ascii_prefix(path, br"\\") {
        (br"\\?\UNC\", rest)
    } else if path.first() == Some(&SEP) {
        (br"\\?\GLOBALROOT", path)
    } else if is_drive_root(path) {
        (VERBATIM, path)
    } else {
        return None;
    };
    Some(prefix.iter().copied().map(u16::from).chain(rest.iter().copied()).collect())
}

/// The plain form of the verbatim path `path`, if that names the same file.
///
/// The rules are the `dunce` crate's, extended to UNC paths. Only
/// `\\?\C:\…` and `\\?\UNC\server\share\…` have a plain form (`C:\…` and
/// `\\server\share\…`), and only when the Win32 API would leave it as is:
/// it is shorter than `MAX_PATH`, and each name in it is a valid file name
/// that isn't a reserved device name such as `NUL`, and doesn't end in `.`
/// or a space. So `.` and `..` keep a path verbatim, too.
fn simplify(path: &[u16]) -> Option<Vec<u16>> {
    let rest = strip_ascii_prefix(path, VERBATIM)?;
    let (plain_prefix, plain_rest, names): (&[u16], &[u16], &[u16]) =
        if let Some(unc) = strip_ascii_prefix(rest, br"UNC\") {
            // The share must be there; the server is checked below.
            if unc.split(|&unit| unit == SEP).nth(1).is_none_or(<[u16]>::is_empty) {
                return None;
            }
            (&[SEP, SEP], unc, unc)
        } else if is_drive_root(rest) {
            (&[], rest, rest.get(3..)?)
        } else {
            return None;
        };

    let mut names = names.split(|&unit| unit == SEP).peekable();
    while let Some(name) = names.next() {
        // A trailing separator, as in `C:\`, leaves an empty last name.
        let is_trailing = name.is_empty() && names.peek().is_none();
        if !is_trailing && !is_valid_name(name) {
            return None;
        }
    }
    if plain_prefix.len() + plain_rest.len() >= MAX_PATH {
        return None;
    }
    Some([plain_prefix, plain_rest].concat())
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
        assert_win32(r"\GLOBAL??\C:\foo", r"C:\foo");
        assert_win32(r"\??\UNC\server\share\foo", r"\\server\share\foo");
        assert_win32(r"\??\C:\", r"C:\");
    }

    #[test]
    fn other_nt_paths_go_through_globalroot() {
        assert_win32(r"\Device\HarddiskVolume1\foo", r"\\?\GLOBALROOT\Device\HarddiskVolume1\foo");
        assert_win32(r"\SystemRoot\foo", r"\\?\GLOBALROOT\SystemRoot\foo");
    }

    #[test]
    fn verbatim_paths_are_simplified() {
        assert_win32(r"\\?\C:\foo", r"C:\foo");
        assert_win32(r"\\?\UNC\server\share\foo", r"\\server\share\foo");
        assert_win32(r"\\?\UNC\server\share", r"\\server\share");
        assert_win32(r"\\.\C:\foo", r"C:\foo");
    }

    #[test]
    fn verbatim_paths_without_a_plain_form_are_kept() {
        assert_win32(r"\\?\Volume{1234}\foo", r"\\?\Volume{1234}\foo");
        assert_win32(r"\\?\GLOBALROOT\Device\foo", r"\\?\GLOBALROOT\Device\foo");
        // No share.
        assert_win32(r"\\?\UNC\server", r"\\?\UNC\server");
        assert_win32(r"\\?\UNC\server\", r"\\?\UNC\server\");
    }

    #[test]
    fn plain_paths_are_kept() {
        assert_win32(r"C:\foo\bar", r"C:\foo\bar");
        assert_win32(r"c:\foo\", r"c:\foo\");
        assert_win32(r"\\server\share\foo", r"\\server\share\foo");
    }

    #[test]
    fn relative_paths_are_kept() {
        assert_win32(r"foo\bar", r"foo\bar");
        assert_win32(r"C:foo", r"C:foo");
        assert_win32("", "");
    }

    #[test]
    fn long_paths_stay_verbatim() {
        // 259 long, which fits in `MAX_PATH` with the NUL.
        let fits = format!(r"C:\{}\{}", "a".repeat(100), "b".repeat(155));
        let too_long = format!(r"C:\{}\{}", "a".repeat(100), "b".repeat(156));
        assert_win32(&format!(r"\??\{fits}"), &fits);
        assert_win32(&format!(r"\??\{too_long}"), &format!(r"\\?\{too_long}"));
        // Plain paths become verbatim, too, so a long path has one form.
        assert_win32(&too_long, &format!(r"\\?\{too_long}"));
        let unc = format!(r"\\server\share\{}", "a".repeat(250));
        assert_win32(&unc, &format!(r"\\?\UNC\{}", unc.get(2..).unwrap()));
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
        // The same names make a plain path verbatim.
        assert_win32(r"C:\foo.\bar", r"\\?\C:\foo.\bar");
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
