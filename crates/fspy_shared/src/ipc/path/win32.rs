//! Converts the paths the Windows preload sends to Win32 paths.

const SEP: u16 = b'\\' as u16;

/// Converts `path`, as the Windows preload sent it, to a Win32 path.
///
/// The preload sends NT paths (`\??\C:\…`) as well as Win32 ones, depending
/// on how the traced process named the file. NT paths become the verbatim
/// Win32 paths that name the same objects:
///
/// - `\??\…` becomes `\\?\…`;
/// - any other NT path, such as `\Device\HarddiskVolume1\…`, becomes
///   `\\?\GLOBALROOT\Device\HarddiskVolume1\…`.
///
/// Win32 paths are returned as is.
///
/// Only ASCII code units are looked at, so the rest, unpaired surrogates
/// included, is kept as is.
pub fn to_win32(path: &[u16]) -> Vec<u16> {
    let nt_rest = path.strip_prefix(&[SEP, u16::from(b'?'), u16::from(b'?'), SEP][..]);
    let prefix: &[u8] = match nt_rest {
        Some(_) => br"\\?\",
        // A single `\` starts an NT path; `\\` starts a Win32 one.
        None if path.first() == Some(&SEP) && path.get(1) != Some(&SEP) => br"\\?\GLOBALROOT",
        None => &[],
    };
    let rest = nt_rest.unwrap_or(path);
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
    fn win32_paths_are_kept() {
        for path in [
            r"\\?\C:\foo",
            r"\\?\UNC\server\share\foo",
            r"\\.\C:\foo",
            r"\\server\share\foo",
            r"C:\foo",
            r"foo\bar",
            "",
        ] {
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
