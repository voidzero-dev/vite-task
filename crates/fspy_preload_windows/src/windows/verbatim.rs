//! Puts the paths the preload tracks in verbatim Win32 form (`\\?\…`).

const SEP: u16 = b'\\' as u16;
const QUERY: u16 = b'?' as u16;
const DOT: u16 = b'.' as u16;
const COLON: u16 = b':' as u16;

/// `ascii` as UTF-16 code units.
const fn wide<const N: usize>(ascii: &[u8; N]) -> [u16; N] {
    let mut units = [0; N];
    let mut i = 0;
    while i < N {
        units[i] = ascii[i] as u16;
        i += 1;
    }
    units
}

const VERBATIM: &[u16] = &wide(br"\\?\");
const VERBATIM_UNC: &[u16] = &wide(br"\\?\UNC\");
const VERBATIM_GLOBALROOT: &[u16] = &wide(br"\\?\GLOBALROOT");

/// Splits `path`, as the preload resolved it, into `[prefix, rest]`, which
/// together are the verbatim Win32 path naming the same object.
///
/// The preload sees NT paths (`\??\C:\…`) as well as Win32 ones, depending
/// on how the traced process named the file:
///
/// - `\??\…` becomes `\\?\…`;
/// - any other NT path, such as `\Device\HarddiskVolume1\…`, becomes
///   `\\?\GLOBALROOT\Device\HarddiskVolume1\…`;
/// - `\\.\…` becomes `\\?\…`, `\\server\share\…` becomes
///   `\\?\UNC\server\share\…`, and `C:\…` becomes `\\?\C:\…`.
///
/// Verbatim paths, and anything else such as a relative path, are kept as
/// they are. Plain paths reach the preload only after Windows has normalized
/// them, so prefixing them names the same object.
///
/// Only ASCII code units are looked at, so the rest, unpaired surrogates
/// included, is kept as it is.
pub fn split_verbatim(path: &[u16]) -> [&[u16]; 2] {
    match path {
        [SEP, SEP, QUERY, SEP, ..] => [&[], path],
        [SEP, QUERY, QUERY, SEP, rest @ ..] | [SEP, SEP, DOT, SEP, rest @ ..] => [VERBATIM, rest],
        [SEP, SEP, rest @ ..] => [VERBATIM_UNC, rest],
        [SEP, ..] => [VERBATIM_GLOBALROOT, path],
        [drive, COLON, SEP, ..] if u8::try_from(*drive).is_ok_and(|d| d.is_ascii_alphabetic()) => {
            [VERBATIM, path]
        }
        _ => [&[], path],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_verbatim(path: &str, expected: &str) {
        let path: Vec<u16> = path.encode_utf16().collect();
        assert_eq!(String::from_utf16(&split_verbatim(&path).concat()).unwrap(), expected);
    }

    #[test]
    fn dos_device_paths_become_verbatim() {
        assert_verbatim(r"\??\C:\foo\bar", r"\\?\C:\foo\bar");
        assert_verbatim(r"\??\UNC\server\share\foo", r"\\?\UNC\server\share\foo");
        assert_verbatim(r"\??\pipe\foo", r"\\?\pipe\foo");
    }

    #[test]
    fn other_nt_paths_go_through_globalroot() {
        assert_verbatim(
            r"\Device\HarddiskVolume1\foo",
            r"\\?\GLOBALROOT\Device\HarddiskVolume1\foo",
        );
        assert_verbatim(r"\GLOBAL??\C:\foo", r"\\?\GLOBALROOT\GLOBAL??\C:\foo");
    }

    #[test]
    fn plain_win32_paths_become_verbatim() {
        assert_verbatim(r"C:\foo", r"\\?\C:\foo");
        assert_verbatim(r"\\server\share\foo", r"\\?\UNC\server\share\foo");
        assert_verbatim(r"\\.\pipe\foo", r"\\?\pipe\foo");
    }

    #[test]
    fn verbatim_and_relative_paths_are_kept() {
        for path in [r"\\?\C:\foo", r"\\?\UNC\server\share\foo", r"foo\bar", "C:foo", ""] {
            assert_verbatim(path, path);
        }
    }

    #[test]
    fn unpaired_surrogates_are_kept() {
        let path = [SEP, QUERY, QUERY, SEP, u16::from(b'C'), COLON, SEP, 0xD800];
        assert_eq!(
            split_verbatim(&path).concat(),
            [SEP, SEP, QUERY, SEP, u16::from(b'C'), COLON, SEP, 0xD800]
        );
    }
}
