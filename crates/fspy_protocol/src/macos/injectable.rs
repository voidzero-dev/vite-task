//! Whether dyld loads the preload library into a program, decided from the
//! program's file before it runs.
//!
//! dyld ignores `DYLD_INSERT_LIBRARIES` without an error in a program that
//! doesn't allow it, which then runs untracked. In a program for another
//! architecture, dyld fails to load the library and ends the process.
//!
//! `object`'s `MachOFile` and `LinkeditDataCommand::code_signature` are not
//! used here: the first needs the global allocator, which a preload can't use
//! in the child of `fork()`, and the second needs the whole signature in
//! memory, which is over 1 MB in Node.js.

use alloc::vec::Vec;
use core::{alloc::Allocator, mem::MaybeUninit};

use fspy_os::{BorrowedFd, Error, Result, io::pread};
use object::{
    BigEndian, LittleEndian,
    macho::{
        CPU_SUBTYPE_ARM64_V8, CPU_SUBTYPE_MASK, CPU_TYPE_ARM64, CPU_TYPE_X86_64, CS_REQUIRE_LV,
        CS_RESTRICT, CS_RUNTIME, CSMAGIC_CODEDIRECTORY, CSMAGIC_EMBEDDED_DER_ENTITLEMENTS,
        CSMAGIC_EMBEDDED_ENTITLEMENTS, CSMAGIC_EMBEDDED_SIGNATURE, CSSLOT_CODEDIRECTORY,
        CSSLOT_DER_ENTITLEMENTS, CSSLOT_ENTITLEMENTS, CpuSubtype, CpuType, CsBlobIndex,
        CsCodeDirectoryV0, CsGenericBlob, CsSlot, CsSuperBlob, LC_CODE_SIGNATURE,
        LinkeditDataCommand, MachHeader64,
    },
    pod::{Pod, from_bytes, slice_from_bytes},
    read::macho::{FatArch as _, MachHeader as _, MachOFatFile32, Section as _, Segment as _},
};
use xmlparser::{ElementEnd, Token, Tokenizer};

/// The kernel only looks for a fat binary's architectures in the first page.
const FAT_HEADER_MAX_SIZE: usize = 4096;

/// `SF_RESTRICTED` in <sys/stat.h>: System Integrity Protection protects the
/// file, as it does all of macOS. Such a program takes no `DYLD_` variables.
const SF_RESTRICTED: u32 = 0x8_0000;

const ALLOW_DYLD_VARIABLES: &str = "com.apple.security.cs.allow-dyld-environment-variables";
const DISABLE_LIBRARY_VALIDATION: &str = "com.apple.security.cs.disable-library-validation";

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
    let Some(slice) = find_slice(fd)? else {
        return Ok(false);
    };
    let signature = match read_load_commands(fd, slice, allocator.clone())? {
        LoadCommands::NotInjectable => return Ok(false),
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

/// Finds the offset of the program that runs: the start of the file, or of one
/// architecture of a fat binary. Returns `None` if a fat binary runs as an
/// architecture the preload library is not built for, such as an x86-64
/// program that Rosetta translates.
fn find_slice(fd: BorrowedFd<'_>) -> Result<Option<u64>> {
    let mut header = [0; FAT_HEADER_MAX_SIZE];
    let len = pread(fd, &mut header, 0)?;
    let Ok(fat) = MachOFatFile32::parse(&header[..len]) else {
        return Ok(Some(0));
    };
    let mut native = None;
    for arch in fat.arches() {
        if is_native(arch.cputype(), arch.cpusubtype()) {
            native = Some(arch.offset().into());
        } else if cfg!(target_arch = "aarch64") && arch.cputype() == CPU_TYPE_ARM64 {
            // The kernel prefers arm64e to arm64.
            return Ok(None);
        }
    }
    Ok(native)
}

/// Whether a program for this CPU loads libraries built for the architecture
/// of this code, which is the preload library's.
fn is_native(cpu_type: CpuType, cpu_subtype: CpuSubtype) -> bool {
    if cfg!(target_arch = "aarch64") {
        // Subtypes above are the arm64e ones, which only load arm64e libraries.
        cpu_type == CPU_TYPE_ARM64 && cpu_subtype.0 & !CPU_SUBTYPE_MASK <= CPU_SUBTYPE_ARM64_V8.0
    } else {
        cpu_type == CPU_TYPE_X86_64
    }
}

/// What a program's header and load commands say about injection.
enum LoadCommands {
    /// The program is for another architecture, or has a
    /// `__RESTRICT,__restrict` section, which makes dyld ignore `DYLD_`
    /// variables.
    NotInjectable,
    /// The program has a code signature at this offset in its slice.
    Signed(u32),
    /// The program has no code signature, or is malformed.
    Unsigned,
}

fn read_load_commands<A: Allocator + Clone>(
    fd: BorrowedFd<'_>,
    slice: u64,
    allocator: A,
) -> Result<LoadCommands> {
    let header = read_pod::<MachHeader64<LittleEndian>, _>(fd, slice, allocator.clone())?;
    let Some(header) = header.filter(MachHeader64::is_little_endian) else {
        return Ok(LoadCommands::Unsigned);
    };
    if !is_native(header.cputype(LittleEndian), header.cpusubtype(LittleEndian)) {
        return Ok(LoadCommands::NotInjectable);
    }
    // `load_commands` expects the header in front of the commands.
    let size = size_of_val(&header).saturating_add(header.sizeofcmds(LittleEndian) as usize);
    let Some(bytes) = read_vec(fd, slice, size, allocator)? else {
        return Ok(LoadCommands::Unsigned);
    };
    let Ok(mut commands) = header.load_commands(LittleEndian, bytes.as_slice(), 0) else {
        return Ok(LoadCommands::Unsigned);
    };

    let mut signature = None;
    while let Ok(Some(command)) = commands.next() {
        if let Ok(Some((segment, sections))) = command.segment_64() {
            if segment.name() == b"__RESTRICT"
                && segment.sections(LittleEndian, sections).is_ok_and(|sections| {
                    sections.iter().any(|section| section.name() == b"__restrict")
                })
            {
                return Ok(LoadCommands::NotInjectable);
            }
        } else if command.cmd() == LC_CODE_SIGNATURE {
            signature = command
                .data::<LinkeditDataCommand<LittleEndian>>()
                .ok()
                .map(|command| command.dataoff.get(LittleEndian));
        }
    }
    Ok(signature.map_or(LoadCommands::Unsigned, LoadCommands::Signed))
}

/// Reads the code signature at `signature` in the file.
fn signature_allows_injection<A: Allocator + Clone>(
    fd: BorrowedFd<'_>,
    signature: u64,
    allocator: A,
) -> Result<bool> {
    let Some(header) = read_pod::<CsSuperBlob, _>(fd, signature, allocator.clone())? else {
        return Ok(true);
    };
    if header.magic.get(BigEndian) != CSMAGIC_EMBEDDED_SIGNATURE {
        return Ok(true);
    }
    let count = header.count.get(BigEndian) as usize;
    let Some(index) = read_vec(
        fd,
        signature + size_of_val(&header) as u64,
        count.saturating_mul(size_of::<CsBlobIndex>()),
        allocator.clone(),
    )?
    else {
        return Ok(true);
    };
    let Ok((index, _)) = slice_from_bytes::<CsBlobIndex>(&index, count) else {
        return Ok(true);
    };
    let find_blob = |slot: CsSlot| {
        index
            .iter()
            .find(|entry| entry.slot.get(BigEndian) == slot)
            .map(|entry| signature + u64::from(entry.offset.get(BigEndian)))
    };

    let Some(directory) = find_blob(CSSLOT_CODEDIRECTORY) else {
        return Ok(true);
    };
    let directory = read_pod::<CsCodeDirectoryV0, _>(fd, directory, allocator.clone())?;
    let Some(directory) =
        directory.filter(|directory| directory.magic.get(BigEndian) == CSMAGIC_CODEDIRECTORY)
    else {
        return Ok(true);
    };
    let flags = directory.flags.get(BigEndian);
    // The programs that are part of macOS have a platform, and take no `DYLD_`
    // variables. Neither do those with `CS_RESTRICT`, and those with
    // `CS_REQUIRE_LV` only load libraries signed by their own team or Apple.
    if directory.platform != 0 || flags.intersects(CS_RESTRICT.with(CS_REQUIRE_LV)) {
        return Ok(false);
    }
    // The hardened runtime implies both flags, unless the program's
    // entitlements say otherwise.
    if !flags.contains(CS_RUNTIME) {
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
    let header = read_pod::<CsGenericBlob, _>(fd, entitlements, allocator.clone())?;
    let Some(header) = header.filter(|header| header.magic.get(BigEndian) == magic) else {
        return Ok(false);
    };
    let size = (header.length.get(BigEndian) as usize).saturating_sub(size_of_val(&header));
    let Some(entitlements) =
        read_vec(fd, entitlements + size_of_val(&header) as u64, size, allocator)?
    else {
        return Ok(false);
    };
    Ok(has_entitlement(&entitlements, ALLOW_DYLD_VARIABLES)
        && has_entitlement(&entitlements, DISABLE_LIBRARY_VALIDATION))
}

/// Whether entitlements, the first argument, have the one named by the second
/// set to true.
type HasEntitlement = fn(&[u8], &str) -> bool;

/// Whether DER-encoded entitlements have `name` set to true: a `UTF8String`
/// followed by a `BOOLEAN`. True is any value but 0: Node.js 18 has 1, which
/// older versions of `codesign` wrote, and newer programs have 0xff.
fn der_has_entitlement(der: &[u8], name: &str) -> bool {
    der.windows(name.len()).enumerate().any(|(at, window)| {
        window == name.as_bytes()
            && der[..at].ends_with(&[0x0c, name.len().to_le_bytes()[0]])
            && matches!(der[at + name.len()..], [0x01, 0x01, value, ..] if value != 0)
    })
}

/// Whether entitlements in an XML property list have `name` set to true: a
/// `<key>` with the name, whose next element is `<true/>`.
fn xml_has_entitlement(xml: &[u8], name: &str) -> bool {
    let Ok(xml) = str::from_utf8(xml) else {
        return false;
    };
    let mut in_key = false;
    let mut found = false;
    for token in Tokenizer::from(xml) {
        match token {
            Ok(Token::ElementStart { local, .. }) if found => return local == "true",
            Ok(Token::ElementStart { local, .. }) => in_key = local == "key",
            Ok(Token::Text { text }) if in_key => found = text == name,
            Ok(Token::ElementEnd { end: ElementEnd::Close(..), .. }) => in_key = false,
            Ok(_) => {}
            Err(_) => return false,
        }
    }
    false
}

/// Reads a `T` from `offset`, or returns `None` if the file ends before.
fn read_pod<T: Pod, A: Allocator>(
    fd: BorrowedFd<'_>,
    offset: u64,
    allocator: A,
) -> Result<Option<T>> {
    let bytes = read_vec(fd, offset, size_of::<T>(), allocator)?;
    Ok(bytes.and_then(|bytes| from_bytes(&bytes).ok().map(|(value, _)| *value)))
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

    use object::macho::{FAT_MAGIC, LC_SEGMENT_64, MH_MAGIC_64, Section64, SegmentCommand64};

    use super::*;

    const SEGMENT_COMMAND_SIZE: usize = size_of::<SegmentCommand64<LittleEndian>>();
    const SECTION_SIZE: usize = size_of::<Section64<LittleEndian>>();

    fn check(file: &File) -> bool {
        // SAFETY: `file` stays open for the call.
        is_injectable(unsafe { BorrowedFd::borrow_raw(file.as_raw_fd()) }, Global).unwrap()
    }

    fn check_bytes(bytes: &[u8]) -> bool {
        let dir = fspy_test_dir::tempdir().unwrap();
        let mut file = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(dir.path().join("program"))
            .unwrap();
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

    const ARM64: (u32, u32) = (CPU_TYPE_ARM64.0, 0);
    const ARM64E: (u32, u32) = (CPU_TYPE_ARM64.0, 0x8000_0002);
    const X86_64: (u32, u32) = (CPU_TYPE_X86_64.0, 3);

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
            command[..4].copy_from_slice(&LC_SEGMENT_64.0.to_le_bytes());
            command[4..8].copy_from_slice(&size.to_le_bytes());
            command[8..][..10].copy_from_slice(b"__RESTRICT");
            // The number of sections.
            command[64] = 1;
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
            [&[0x30, len + 5, 0x0c, len], DISABLE_LIBRARY_VALIDATION.as_bytes(), value].concat()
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
        let name = DISABLE_LIBRARY_VALIDATION;
        for (entry, expected) in [
            (format!("<key>{name}</key>\n\t<true/>"), true),
            (format!("<key>{name}</key><true/>"), true),
            (format!("<key>{name}</key><!-- comment --><true></true>"), true),
            (format!("<key>other</key><false/><key>{name}</key><true/>"), true),
            (format!("<key>{name}</key><false/><key>other</key><true/>"), false),
            (format!("<key>{name}</key>"), false),
            (format!("<string>{name}</string><true/>"), false),
            (format!("<!-- <key>{name}</key><true/> -->"), false),
        ] {
            let xml = format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	{entry}
</dict>
</plist>
"#
            );
            assert_eq!(xml_has_entitlement(xml.as_bytes(), name), expected, "{entry}");
            assert!(!xml_has_entitlement(xml.as_bytes(), ALLOW_DYLD_VARIABLES), "{entry}");
        }
    }
}
