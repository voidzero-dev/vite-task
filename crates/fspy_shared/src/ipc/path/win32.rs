//! Converts the paths the Windows preload sends to Win32 paths.

const SEP: u16 = b'\\' as u16;
const QUERY: u16 = b'?' as u16;
const DOT: u16 = b'.' as u16;
const COLON: u16 = b':' as u16;

/// Converts `path`, as the Windows preload sent it, to the verbatim Win32
/// path that names the same object.
///
/// The preload sends NT paths (`\??\C:\…`) as well as Win32 ones, depending
/// on how the traced process named the file:
///
/// - `\??\…` becomes `\\?\…`;
/// - any other NT path, such as `\Device\HarddiskVolume1\…`, becomes
///   `\\?\GLOBALROOT\Device\HarddiskVolume1\…`;
/// - `\\.\…` becomes `\\?\…`, `\\server\share\…` becomes
///   `\\?\UNC\server\share\…`, and `C:\…` becomes `\\?\C:\…`.
///
/// Verbatim paths, and anything else such as a relative path, are returned
/// as is. The preload sends plain paths only after Windows has normalized
/// them, so prefixing them names the same object.
///
/// Only ASCII code units are looked at, so the rest, unpaired surrogates
/// included, is kept as is.
pub fn to_win32(path: &[u16]) -> Vec<u16> {
    let (prefix, rest): (&[u8], &[u16]) = match path {
        [SEP, SEP, QUERY, SEP, ..] => (&[], path),
        [SEP, QUERY, QUERY, SEP, rest @ ..] | [SEP, SEP, DOT, SEP, rest @ ..] => (br"\\?\", rest),
        [SEP, SEP, rest @ ..] => (br"\\?\UNC\", rest),
        [SEP, ..] => (br"\\?\GLOBALROOT", path),
        [drive, COLON, SEP, ..] if u8::try_from(*drive).is_ok_and(|d| d.is_ascii_alphabetic()) => {
            (br"\\?\", path)
        }
        _ => (&[], path),
    };
    prefix.iter().copied().map(u16::from).chain(rest.iter().copied()).collect()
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
    fn dos_device_paths_become_verbatim() {
        assert_win32(r"\??\C:\foo\bar", r"\\?\C:\foo\bar");
        assert_win32(r"\??\UNC\server\share\foo", r"\\?\UNC\server\share\foo");
        assert_win32(r"\??\pipe\foo", r"\\?\pipe\foo");
    }

    #[test]
    fn other_nt_paths_go_through_globalroot() {
        assert_win32(r"\Device\HarddiskVolume1\foo", r"\\?\GLOBALROOT\Device\HarddiskVolume1\foo");
        assert_win32(r"\GLOBAL??\C:\foo", r"\\?\GLOBALROOT\GLOBAL??\C:\foo");
    }

    #[test]
    fn plain_win32_paths_become_verbatim() {
        assert_win32(r"C:\foo", r"\\?\C:\foo");
        assert_win32(r"\\server\share\foo", r"\\?\UNC\server\share\foo");
        assert_win32(r"\\.\pipe\foo", r"\\?\pipe\foo");
    }

    #[test]
    fn verbatim_and_relative_paths_are_kept() {
        for path in [r"\\?\C:\foo", r"\\?\UNC\server\share\foo", r"foo\bar", r"C:foo", ""] {
            assert_win32(path, path);
        }
    }

    #[test]
    fn unpaired_surrogates_are_kept() {
        let mut path = wide(r"\??\C:\foo");
        path.push(0xD800);
        let mut expected = wide(r"\\?\C:\foo");
        expected.push(0xD800);
        assert_eq!(to_win32(&path), expected);
    }
}
