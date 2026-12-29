//! Whether dyld loads the preload library into a program, decided from the
//! program's file before it runs.
//!
//! dyld ignores `DYLD_INSERT_LIBRARIES` without an error in a program that
//! doesn't allow it, which then runs untracked. In a program for another
//! architecture, dyld fails to load the library and ends the process.

use std::{alloc::Allocator, mem::MaybeUninit};

use fspy_os::{BorrowedFd, Error, Result, io::pread};

// <mach-o/fat.h>, big-endian.
const FAT_MAGIC: u32 = 0xcafe_babe;
const FAT_HEADER_SIZE: usize = 8;
const FAT_ARCH_SIZE: usize = 20;
/// The kernel only looks for a fat binary's architectures in the first page.
const FAT_MAX_ARCHS: usize = (4096 - FAT_HEADER_SIZE) / FAT_ARCH_SIZE;

// <mach-o/loader.h>, little-endian.
const MH_MAGIC_64: u32 = 0xfeed_facf;
const MACH_HEADER_SIZE: usize = 32;
const LC_SEGMENT_64: u32 = 0x19;
const LC_CODE_SIGNATURE: u32 = 0x1d;
const SEGMENT_COMMAND_SIZE: usize = 72;
const SECTION_SIZE: usize = 80;

// <mach/machine.h>
const CPU_TYPE_X86_64: u32 = 0x0100_0007;
const CPU_TYPE_ARM64: u32 = 0x0100_000c;
/// The bits of a CPU subtype that hold flags.
const CPU_SUBTYPE_MASK: u32 = 0xff00_0000;
const CPU_SUBTYPE_ARM64_V8: u32 = 1;

// <kern/cs_blobs.h>, big-endian.
const CSMAGIC_EMBEDDED_SIGNATURE: u32 = 0xfade_0cc0;
const CSMAGIC_CODEDIRECTORY: u32 = 0xfade_0c02;
const CSMAGIC_EMBEDDED_ENTITLEMENTS: u32 = 0xfade_7171;
const CSMAGIC_EMBEDDED_DER_ENTITLEMENTS: u32 = 0xfade_7172;
const CSSLOT_CODEDIRECTORY: u32 = 0;
const CSSLOT_ENTITLEMENTS: u32 = 5;
const CSSLOT_DER_ENTITLEMENTS: u32 = 7;
/// The program takes no `DYLD_` variables.
const CS_RESTRICT: u32 = 0x800;
/// The program only loads libraries signed by its own team or Apple.
const CS_REQUIRE_LV: u32 = 0x2000;
/// The program has the hardened runtime, which implies both of the above
/// unless its entitlements say otherwise.
const CS_RUNTIME: u32 = 0x1_0000;

/// `SF_RESTRICTED` in <sys/stat.h>: System Integrity Protection protects the
/// file, as it does all of macOS. Such a program takes no `DYLD_` variables.
const SF_RESTRICTED: u32 = 0x8_0000;

const ALLOW_DYLD_VARIABLES: &[u8] = b"com.apple.security.cs.allow-dyld-environment-variables";
const DISABLE_LIBRARY_VALIDATION: &[u8] = b"com.apple.security.cs.disable-library-validation";

/// No real program comes near this many bytes of load commands or
/// entitlements. It keeps a malformed file from asking for more memory.
const MAX_TABLE_SIZE: usize = 1 << 20;

/// Returns whether dyld loads the preload library into the program open at
/// `fd`.
///
/// A file that is not a well-formed program counts as injectable: the kernel
/// refuses to run it, and reports why.
///
/// # Errors
///
/// Fails if the file can't be read.
pub(super) fn is_injectable<A: Allocator + Clone>(
    fd: BorrowedFd<'_>,
    allocator: A,
) -> Result<bool> {
    if file_flags(fd)? & SF_RESTRICTED != 0 {
        return Ok(false);
    }
    let slice = match find_slice(fd, allocator.clone())? {
        Slice::Native(offset) => offset,
        Slice::Foreign => return Ok(false),
        Slice::Malformed => return Ok(true),
    };
    let signature = match read_load_commands(fd, slice, allocator.clone())? {
        LoadCommands::Restricted => return Ok(false),
        LoadCommands::Signed(offset) => slice + u64::from(offset),
        LoadCommands::Unsigned => return Ok(true),
    };
    signature_allows_injection(fd, signature, allocator)
}

fn file_flags(fd: BorrowedFd<'_>) -> Result<u32> {
    let mut stat = MaybeUninit::<libc::stat>::zeroed();
    // SAFETY: `fd` is open and `stat` is writable for the call.
    if unsafe { libc::fstat(fd.as_raw_fd(), stat.as_mut_ptr()) } == -1 {
        return Err(Error::last_os_error());
    }
    // SAFETY: `fstat` succeeded, so it filled `stat`.
    Ok(unsafe { stat.assume_init() }.st_flags)
}

/// The part of a file that runs: all of it, or one architecture of a fat
/// binary.
#[derive(Debug, PartialEq, Eq)]
enum Slice {
    /// Runs as the architecture the preload library is built for, from this
    /// offset in the file.
    Native(u64),
    /// Runs as another architecture, such as an x86-64 program that Rosetta
    /// translates.
    Foreign,
    /// The file is not a program.
    Malformed,
}

fn find_slice<A: Allocator>(fd: BorrowedFd<'_>, allocator: A) -> Result<Slice> {
    let Some(header) = read_array::<12>(fd, 0)? else {
        return Ok(Slice::Malformed);
    };
    if le32(&header, 0) == Some(MH_MAGIC_64) {
        let arch = (le32(&header, 4), le32(&header, 8));
        return Ok(match arch {
            (Some(cpu_type), Some(cpu_subtype)) if is_native(cpu_type, cpu_subtype) => {
                Slice::Native(0)
            }
            _ => Slice::Foreign,
        });
    }
    if be32(&header, 0) != Some(FAT_MAGIC) {
        return Ok(Slice::Malformed);
    }
    let arch_count = be32(&header, 4).map_or(0, |count| count as usize).min(FAT_MAX_ARCHS);
    let Some(archs) = read_vec(fd, FAT_HEADER_SIZE as u64, arch_count * FAT_ARCH_SIZE, allocator)?
    else {
        return Ok(Slice::Malformed);
    };
    let mut native = None;
    for arch in archs.as_chunks::<FAT_ARCH_SIZE>().0 {
        let (Some(cpu_type), Some(cpu_subtype), Some(offset)) =
            (be32(arch, 0), be32(arch, 4), be32(arch, 8))
        else {
            continue;
        };
        if is_native(cpu_type, cpu_subtype) {
            native = Some(u64::from(offset));
        } else if cfg!(target_arch = "aarch64") && cpu_type == CPU_TYPE_ARM64 {
            // The kernel prefers arm64e to arm64.
            return Ok(Slice::Foreign);
        }
    }
    Ok(native.map_or(Slice::Foreign, Slice::Native))
}

/// Whether a program for this CPU loads libraries built for the architecture
/// of this code, which is the preload library's.
const fn is_native(cpu_type: u32, cpu_subtype: u32) -> bool {
    if cfg!(target_arch = "aarch64") {
        // Subtypes above are the arm64e ones, which only load arm64e libraries.
        cpu_type == CPU_TYPE_ARM64 && cpu_subtype & !CPU_SUBTYPE_MASK <= CPU_SUBTYPE_ARM64_V8
    } else {
        cpu_type == CPU_TYPE_X86_64
    }
}

/// What a program's load commands say about injection.
enum LoadCommands {
    /// The program has a `__RESTRICT,__restrict` section, which makes dyld
    /// ignore `DYLD_` variables.
    Restricted,
    /// The program has a code signature at this offset in its slice.
    Signed(u32),
    Unsigned,
}

fn read_load_commands<A: Allocator>(
    fd: BorrowedFd<'_>,
    slice: u64,
    allocator: A,
) -> Result<LoadCommands> {
    let Some(header) = read_array::<MACH_HEADER_SIZE>(fd, slice)? else {
        return Ok(LoadCommands::Unsigned);
    };
    let size = le32(&header, 20).map_or(0, |size| size as usize);
    let Some(commands) = read_vec(fd, slice + MACH_HEADER_SIZE as u64, size, allocator)? else {
        return Ok(LoadCommands::Unsigned);
    };

    let mut signature = None;
    let mut rest = commands.as_slice();
    while let (Some(kind), Some(size)) = (le32(rest, 0), le32(rest, 4)) {
        let Some((command, next)) = rest.split_at_checked(size as usize) else {
            break;
        };
        // A command holds at least its kind and size.
        if command.len() < 8 {
            break;
        }
        match kind {
            LC_SEGMENT_64 if is_restrict_segment(command) => return Ok(LoadCommands::Restricted),
            LC_CODE_SIGNATURE => signature = le32(command, 8),
            _ => {}
        }
        rest = next;
    }
    Ok(signature.map_or(LoadCommands::Unsigned, LoadCommands::Signed))
}

/// Whether an `LC_SEGMENT_64` command holds the `__RESTRICT,__restrict`
/// section.
fn is_restrict_segment(command: &[u8]) -> bool {
    let is_name = |bytes: &[u8], at: usize, name: &[u8; 16]| bytes.get(at..at + 16) == Some(name);
    is_name(command, 8, b"__RESTRICT\0\0\0\0\0\0")
        && command.get(SEGMENT_COMMAND_SIZE..).is_some_and(|sections| {
            sections
                .as_chunks::<SECTION_SIZE>()
                .0
                .iter()
                .any(|section| is_name(section, 0, b"__restrict\0\0\0\0\0\0"))
        })
}

/// Reads the code signature at `signature` in the file.
fn signature_allows_injection<A: Allocator + Clone>(
    fd: BorrowedFd<'_>,
    signature: u64,
    allocator: A,
) -> Result<bool> {
    let Some(header) = read_array::<12>(fd, signature)? else {
        return Ok(true);
    };
    if be32(&header, 0) != Some(CSMAGIC_EMBEDDED_SIGNATURE) {
        return Ok(true);
    }
    let index_size = be32(&header, 8).map_or(0, |count| count as usize).saturating_mul(8);
    let Some(index) = read_vec(fd, signature + 12, index_size, allocator.clone())? else {
        return Ok(true);
    };
    let find_blob = |slot: u32| {
        index
            .as_chunks::<8>()
            .0
            .iter()
            .find(|entry| be32(*entry, 0) == Some(slot))
            .and_then(|entry| be32(entry, 4))
            .map(|offset| signature + u64::from(offset))
    };

    let Some(directory) = find_blob(CSSLOT_CODEDIRECTORY) else {
        return Ok(true);
    };
    let Some(directory) = read_array::<40>(fd, directory)? else {
        return Ok(true);
    };
    let (Some(CSMAGIC_CODEDIRECTORY), Some(flags)) = (be32(&directory, 0), be32(&directory, 12))
    else {
        return Ok(true);
    };
    // Set in the programs that are part of macOS, which take no `DYLD_`
    // variables.
    let platform = directory[38];
    if platform != 0 || flags & (CS_RESTRICT | CS_REQUIRE_LV) != 0 {
        return Ok(false);
    }
    if flags & CS_RUNTIME == 0 {
        return Ok(true);
    }

    // Like the kernel, prefer the DER form of the entitlements. Programs
    // signed by an older `codesign` only have the XML form.
    let (entitlements, magic, has_entitlement): (_, _, HasEntitlement) =
        if let Some(der) = find_blob(CSSLOT_DER_ENTITLEMENTS) {
            (der, CSMAGIC_EMBEDDED_DER_ENTITLEMENTS, der_has_entitlement)
        } else if let Some(xml) = find_blob(CSSLOT_ENTITLEMENTS) {
            (xml, CSMAGIC_EMBEDDED_ENTITLEMENTS, xml_has_entitlement)
        } else {
            return Ok(false);
        };
    let Some(header) = read_array::<8>(fd, entitlements)? else {
        return Ok(false);
    };
    if be32(&header, 0) != Some(magic) {
        return Ok(false);
    }
    let size = be32(&header, 4).map_or(0, |size| (size as usize).saturating_sub(header.len()));
    let Some(entitlements) = read_vec(fd, entitlements + header.len() as u64, size, allocator)?
    else {
        return Ok(false);
    };
    Ok(has_entitlement(&entitlements, ALLOW_DYLD_VARIABLES)
        && has_entitlement(&entitlements, DISABLE_LIBRARY_VALIDATION))
}

/// Whether entitlements, the first argument, have the one named by the second
/// set to true.
type HasEntitlement = fn(&[u8], &[u8]) -> bool;

/// Whether DER-encoded entitlements have `name` set to true: a `UTF8String`
/// followed by a `BOOLEAN`. True is any value but 0: Node.js 18 has 1, which
/// older versions of `codesign` wrote, and newer programs have 0xff.
fn der_has_entitlement(der: &[u8], name: &[u8]) -> bool {
    find_all(der, name).any(|at| {
        der[..at].ends_with(&[0x0c, name.len().to_le_bytes()[0]])
            && matches!(der[at + name.len()..], [0x01, 0x01, value, ..] if value != 0)
    })
}

/// Whether entitlements in an XML property list have `name` set to true.
fn xml_has_entitlement(xml: &[u8], name: &[u8]) -> bool {
    find_all(xml, name).any(|at| {
        xml[..at].ends_with(b"<key>")
            && xml[at + name.len()..]
                .strip_prefix(b"</key>")
                .is_some_and(|value| value.trim_ascii_start().starts_with(b"<true/>"))
    })
}

/// The offsets at which `needle` occurs in `haystack`.
fn find_all(haystack: &[u8], needle: &[u8]) -> impl Iterator<Item = usize> {
    haystack
        .windows(needle.len())
        .enumerate()
        .filter_map(move |(at, window)| (window == needle).then_some(at))
}

fn le32(bytes: &[u8], at: usize) -> Option<u32> {
    bytes.get(at..)?.first_chunk().copied().map(u32::from_le_bytes)
}

fn be32(bytes: &[u8], at: usize) -> Option<u32> {
    bytes.get(at..)?.first_chunk().copied().map(u32::from_be_bytes)
}

/// Reads `N` bytes from `offset`, or returns `None` if the file ends before.
fn read_array<const N: usize>(fd: BorrowedFd<'_>, offset: u64) -> Result<Option<[u8; N]>> {
    let mut array = [0; N];
    Ok((pread(fd, &mut array, offset)? == N).then_some(array))
}

/// Reads `len` bytes from `offset`, or returns `None` if the file ends before
/// or `len` is over [`MAX_TABLE_SIZE`].
fn read_vec<A: Allocator>(
    fd: BorrowedFd<'_>,
    offset: u64,
    len: usize,
    allocator: A,
) -> Result<Option<Vec<u8, A>>> {
    if len > MAX_TABLE_SIZE {
        return Ok(None);
    }
    let mut bytes = Vec::new_in(allocator);
    bytes.resize(len, 0);
    Ok((pread(fd, &mut bytes, offset)? == len).then_some(bytes))
}

#[cfg(test)]
mod tests {
    use std::{alloc::Global, fs::File, io::Write as _, os::fd::AsRawFd as _};

    use super::*;

    fn check(file: &File) -> bool {
        // SAFETY: `file` stays open for the call.
        is_injectable(unsafe { BorrowedFd::borrow_raw(file.as_raw_fd()) }, Global).unwrap()
    }

    fn check_bytes(bytes: &[u8]) -> bool {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(bytes).unwrap();
        check(&file)
    }

    /// The Mach-O header and load commands of a program for a CPU.
    fn program(cpu_type: u32, cpu_subtype: u32, commands: &[u8]) -> Vec<u8> {
        let size = u32::try_from(commands.len()).unwrap();
        let header = [MH_MAGIC_64, cpu_type, cpu_subtype, 2, 1, size, 0, 0];
        let mut program: Vec<u8> = header.into_iter().flat_map(u32::to_le_bytes).collect();
        program.extend_from_slice(commands);
        program
    }

    /// A fat binary with a program without load commands for each CPU.
    fn fat(archs: &[(u32, u32)]) -> Vec<u8> {
        let mut bytes = Vec::new();
        for word in [FAT_MAGIC, u32::try_from(archs.len()).unwrap()] {
            bytes.extend(word.to_be_bytes());
        }
        for (at, &(cpu_type, cpu_subtype)) in archs.iter().enumerate() {
            let offset = 4096 * (u32::try_from(at).unwrap() + 1);
            for word in [cpu_type, cpu_subtype, offset, 32, 12] {
                bytes.extend(word.to_be_bytes());
            }
        }
        for (at, &(cpu_type, cpu_subtype)) in archs.iter().enumerate() {
            bytes.resize(4096 * (at + 1), 0);
            bytes.extend(program(cpu_type, cpu_subtype, &[]));
        }
        bytes
    }

    const ARM64: (u32, u32) = (CPU_TYPE_ARM64, 0);
    const ARM64E: (u32, u32) = (CPU_TYPE_ARM64, 0x8000_0002);
    const X86_64: (u32, u32) = (CPU_TYPE_X86_64, 3);

    #[test]
    fn architectures() {
        let arm64 = cfg!(target_arch = "aarch64");
        assert_eq!(check_bytes(&program(ARM64.0, ARM64.1, &[])), arm64);
        assert_eq!(check_bytes(&program(X86_64.0, X86_64.1, &[])), !arm64);
        assert!(!check_bytes(&program(ARM64E.0, ARM64E.1, &[])));

        assert!(check_bytes(&fat(&[X86_64, ARM64])));
        assert!(check_bytes(&fat(&[ARM64, X86_64])));
        // An arm64 process runs the arm64e program.
        assert_eq!(check_bytes(&fat(&[X86_64, ARM64, ARM64E])), !arm64);
        assert!(!check_bytes(&fat(&[ARM64E])));
    }

    #[test]
    fn restrict_section() {
        let native = if cfg!(target_arch = "aarch64") { ARM64 } else { X86_64 };
        for (section, injectable) in [(&b"__restrict"[..], false), (b"__other", true)] {
            let mut command = vec![0; SEGMENT_COMMAND_SIZE + SECTION_SIZE];
            let size = u32::try_from(command.len()).unwrap();
            command[..4].copy_from_slice(&LC_SEGMENT_64.to_le_bytes());
            command[4..8].copy_from_slice(&size.to_le_bytes());
            command[8..][..10].copy_from_slice(b"__RESTRICT");
            command[SEGMENT_COMMAND_SIZE..][..section.len()].copy_from_slice(section);
            assert_eq!(check_bytes(&program(native.0, native.1, &command)), injectable);
        }
    }

    /// The kernel reports what is wrong with these.
    #[test]
    fn malformed_programs_are_left_to_the_kernel() {
        let native = if cfg!(target_arch = "aarch64") { ARM64 } else { X86_64 };
        let whole = program(native.0, native.1, &[0; 64]);
        for bytes in [&b""[..], b"text", b"longer text than a header", &whole, &whole[..40]] {
            assert!(check_bytes(bytes));
        }
    }

    #[test]
    fn system_and_other_programs() {
        assert!(check(&File::open(std::env::current_exe().unwrap()).unwrap()));
        for program in ["/bin/zsh", "/usr/bin/git", "/usr/bin/perl", "/usr/sbin/sysctl"] {
            assert!(!check(&File::open(program).unwrap()), "{program}");
        }
    }

    #[test]
    fn der_entitlements() {
        let entry = |value: &[u8]| {
            let len = u8::try_from(DISABLE_LIBRARY_VALIDATION.len()).unwrap();
            [&[0x30, len + 5, 0x0c, len], DISABLE_LIBRARY_VALIDATION, value].concat()
        };
        for (value, expected) in [
            (&[0x01, 0x01, 0xff][..], true),
            // In Node.js 18.
            (&[0x01, 0x01, 0x01], true),
            (&[0x01, 0x01, 0x00], false),
            (&[0x01, 0x01], false),
            (&[], false),
        ] {
            assert_eq!(der_has_entitlement(&entry(value), DISABLE_LIBRARY_VALIDATION), expected);
            assert!(!der_has_entitlement(&entry(value), ALLOW_DYLD_VARIABLES));
        }
    }

    #[test]
    fn xml_entitlements() {
        let name = str::from_utf8(DISABLE_LIBRARY_VALIDATION).unwrap();
        for (entry, expected) in [
            (format!("<key>{name}</key>\n\t<true/>"), true),
            (format!("<key>{name}</key><true/>"), true),
            (format!("<key>{name}</key><false/>"), false),
            (format!("<string>{name}</string><true/>"), false),
        ] {
            assert_eq!(xml_has_entitlement(entry.as_bytes(), DISABLE_LIBRARY_VALIDATION), expected);
            assert!(!xml_has_entitlement(entry.as_bytes(), ALLOW_DYLD_VARIABLES));
        }
    }
}
