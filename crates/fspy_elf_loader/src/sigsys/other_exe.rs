//! Name another tracked process's program through its `exe` link.
//!
//! The kernel's `exe` link of a tracked process names the launcher it
//! exec'd. The loader points the process's `startcode` at the program's code
//! (see `records`), so the program's file is the mapping in its `maps` that
//! holds `startcode`. Reading `stat` and `maps` takes the access that
//! reading the `exe` link does.

use core::{
    mem::MaybeUninit,
    ops::Range,
    ptr::{self, NonNull},
    slice,
};

use fspy_nostd::{
    BorrowedFd, CStr, Thin,
    fs::{Mode, OFlags, PATH_MAX, openat, readlinkat},
    io,
    mm::{self, MapFlags, ProtFlags},
};

use crate::{mapping::Mapping, records::stat_fields};

/// The base name of every launcher file.
const LAUNCHER_PREFIX: &[u8] = b"fspy_preload_";
/// Scratch for the answer, the `exe` link's target, and a window into `maps`
/// of two `PATH_MAX`, room for the longest line.
const SCRATCH: usize = 4 * PATH_MAX;
/// What the kernel appends to the path of a file that was unlinked.
const DELETED: &[u8] = b" (deleted)";

/// The program another tracked process runs, as its `exe` link names it
/// untracked: a path, NUL-terminated in scratch memory that lives as long as
/// this.
pub struct Program {
    scratch: Mapping,
    len: usize,
}

impl Program {
    pub const fn as_bytes(&self) -> &[u8] {
        // SAFETY: `program` wrote `len` bytes at the start of the scratch.
        unsafe { slice::from_raw_parts(self.scratch.ptr.as_ptr(), self.len) }
    }

    /// The path as a syscall argument. The path of a program that was
    /// unlinked reaches what replaced it, as this process's own link does.
    pub fn path_arg(&mut self) -> usize {
        if let Some(path) = self.as_bytes().strip_suffix(DELETED) {
            self.len = path.len();
            // SAFETY: `program` wrote more than `len` bytes at the start of
            // the scratch, which only `self` accesses.
            unsafe { self.scratch.ptr.as_ptr().add(self.len).write(0) };
        }
        self.scratch.ptr.as_ptr().expose_provenance()
    }
}

/// Names the program of the process whose `/proc/<pid>` or
/// `/proc/<pid>/task/<tid>` directory is `dir`, if its `exe` link names a
/// launcher. `dir` keeps naming that process, even once its pid is reused.
pub fn program(dir: BorrowedFd<'_>) -> Option<Program> {
    // SAFETY: a fresh private mapping, which only `scratch` owns.
    let scratch = unsafe {
        mm::mmap_anonymous(
            ptr::null_mut(),
            SCRATCH,
            ProtFlags::READ | ProtFlags::WRITE,
            MapFlags::PRIVATE,
        )
    }
    .ok()?;
    let scratch = Mapping { ptr: NonNull::new(scratch.cast())?, len: SCRATCH };
    let base = scratch.ptr.as_ptr();
    // SAFETY: the mapping is `SCRATCH` bytes, split into disjoint parts that
    // are dropped before `scratch` moves.
    let (answer, link, window) = unsafe {
        (
            slice::from_raw_parts_mut(base, PATH_MAX),
            slice::from_raw_parts_mut(base.add(PATH_MAX).cast::<MaybeUninit<u8>>(), PATH_MAX),
            slice::from_raw_parts_mut(base.add(2 * PATH_MAX), 2 * PATH_MAX),
        )
    };
    let link = readlinkat(dir, CStr::<Thin>::from(c"exe"), link).ok()?;
    let name = link.rsplit(|&unit| unit == b'/').next().unwrap_or(link);
    if !name.starts_with(LAUNCHER_PREFIX) {
        return None;
    }
    // A second try for a process that exec'd between the reads.
    for _ in 0..2 {
        let code = start_code(dir)?;
        let len = mapped_path(dir, code, window)
            .and_then(|path| unescape(&window[path], answer))
            // The launcher's own code holds `startcode` while the program
            // loads, or where its records could not change.
            .filter(|&len| answer[..len] != *link);
        if start_code(dir)? == code {
            return len.map(|len| Program { scratch, len });
        }
    }
    None
}

/// Reads `startcode` from `dir`'s `stat`. The kernel shows 0 for a process
/// without memory, such as a zombie, and 1 to a reader without access.
fn start_code(dir: BorrowedFd<'_>) -> Option<usize> {
    let stat =
        openat(dir, CStr::<Thin>::from(c"stat"), OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty())
            .ok()?;
    let [start_code] = stat_fields(stat.as_fd(), [26])?;
    usize::try_from(start_code).ok().filter(|&start_code| start_code > 1)
}

/// Finds the mapping that holds `address` in `dir`'s `maps`, and returns
/// where in `window` the path in its line lies.
fn mapped_path(dir: BorrowedFd<'_>, address: usize, window: &mut [u8]) -> Option<Range<usize>> {
    let maps =
        openat(dir, CStr::<Thin>::from(c"maps"), OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty())
            .ok()?;
    let mut filled = 0;
    loop {
        let read = io::read(maps.as_fd(), &mut window[filled..]).ok()?;
        filled += read;
        let mut line_start = 0;
        while let Some(len) = window[line_start..filled].iter().position(|&unit| unit == b'\n') {
            let line = line_start..line_start + len;
            line_start = line.end + 1;
            let (addresses, path) = maps_line(&window[line.clone()])?;
            // Lines come in ascending address order.
            if addresses.start > address {
                return None;
            }
            if address < addresses.end {
                return Some(line.end - path.len()..line.end);
            }
        }
        if read == 0 {
            return None;
        }
        // Carry the partial line over to the next read.
        window.copy_within(line_start..filled, 0);
        filled -= line_start;
        if filled == window.len() {
            return None;
        }
    }
}

/// Splits a `maps` line into its address range and path. The line is
/// `start-end perms offset major:minor inode`, then, for a file, spaces and
/// the path.
fn maps_line(line: &[u8]) -> Option<(Range<usize>, &[u8])> {
    let mut fields = line.splitn(6, |&unit| unit == b' ');
    let (start, end) = split_once(fields.next()?, b'-')?;
    let addresses = hex(start)?..hex(end)?;
    for _ in 0..4 {
        fields.next()?;
    }
    Some((addresses, fields.next().unwrap_or_default().trim_ascii_start()))
}

/// Writes `path` from a `maps` line to `out` with a NUL, undoing the
/// kernel's escape of a newline as `\012`, and returns its length. Only a
/// path that names a file, starting with `/`, fits.
fn unescape(path: &[u8], out: &mut [u8]) -> Option<usize> {
    if !path.starts_with(b"/") {
        return None;
    }
    let mut len = 0;
    let mut rest = path;
    while let Some((&unit, tail)) = rest.split_first() {
        let (unit, tail) = rest.strip_prefix(b"\\012").map_or((unit, tail), |tail| (b'\n', tail));
        *out.get_mut(len)? = unit;
        len += 1;
        rest = tail;
    }
    *out.get_mut(len)? = 0;
    Some(len)
}

fn split_once(bytes: &[u8], separator: u8) -> Option<(&[u8], &[u8])> {
    let index = bytes.iter().position(|&unit| unit == separator)?;
    Some((&bytes[..index], &bytes[index + 1..]))
}

fn hex(digits: &[u8]) -> Option<usize> {
    if digits.is_empty() {
        return None;
    }
    digits.iter().try_fold(0_usize, |value, &digit| {
        let digit = char::from(digit).to_digit(16)?;
        value.checked_mul(16)?.checked_add(usize::try_from(digit).ok()?)
    })
}

#[cfg(test)]
mod tests {
    use super::{maps_line, unescape};

    #[test]
    fn splits_maps_lines() {
        let line = b"7f12a000-7f12b000 r-xp 00001000 fd:01 1234                       /usr/bin/a b";
        assert_eq!(maps_line(line), Some((0x7f12_a000..0x7f12_b000, &b"/usr/bin/a b"[..])));
        let anonymous = b"7f12c000-7f12d000 rw-p 00000000 00:00 0 ";
        assert_eq!(maps_line(anonymous), Some((0x7f12_c000..0x7f12_d000, &b""[..])));
        let bracketed = b"7ffd1000-7ffd2000 rw-p 00000000 00:00 0                          [stack]";
        assert_eq!(maps_line(bracketed).unwrap().1, b"[stack]");
        assert_eq!(maps_line(b"7f12c000 rw-p"), None);
    }

    #[test]
    fn unescapes_paths_of_files_only() {
        let mut out = [0xff; 32];
        let len = unescape(b"/a\\012b (deleted)", &mut out).unwrap();
        assert_eq!(&out[..=len], b"/a\nb (deleted)\0");
        assert_eq!(unescape(b"[stack]", &mut out), None);
        assert_eq!(unescape(b"", &mut out), None);
        // No room for the NUL.
        assert_eq!(unescape(&[b'/'; 32], &mut out), None);
    }
}
