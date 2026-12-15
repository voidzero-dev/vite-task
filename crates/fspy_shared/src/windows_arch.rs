//! Pure decision logic for detecting cross-architecture Windows processes.
//!
//! Separated from `windows` so the architecture matrix can be
//! unit-tested on non-Windows hosts as well as on Windows.

pub const IMAGE_FILE_MACHINE_UNKNOWN: u16 = 0;
pub const IMAGE_FILE_MACHINE_I386: u16 = 0x014c;
pub const IMAGE_FILE_MACHINE_AMD64: u16 = 0x8664;
#[cfg(any(all(windows, target_arch = "aarch64"), test))]
pub const IMAGE_FILE_MACHINE_ARM64: u16 = 0xaa64;

/// Converts `IsWow64Process` booleans (used on Windows versions before 1709
/// that predate `IsWow64Process2`, where only x86-on-x64 WOW64 exists) into
/// the `(child_wow, native_machine, self_wow)` tuple accepted by
/// [`detect_unsupported_machine`].
#[must_use]
pub const fn wow64_fallback_from_is_wow64(
    current_machine: u16,
    child_is_wow64: bool,
    self_is_wow64: bool,
) -> (u16, u16, u16) {
    let child_wow =
        if child_is_wow64 { IMAGE_FILE_MACHINE_I386 } else { IMAGE_FILE_MACHINE_UNKNOWN };
    let self_wow = if self_is_wow64 { IMAGE_FILE_MACHINE_I386 } else { IMAGE_FILE_MACHINE_UNKNOWN };
    let native_machine = if self_is_wow64 || current_machine == IMAGE_FILE_MACHINE_AMD64 {
        IMAGE_FILE_MACHINE_AMD64
    } else {
        current_machine
    };
    (child_wow, native_machine, self_wow)
}

/// Determines whether a target Windows process has an architecture that differs
/// from `current_machine`, returning the target's `IMAGE_FILE_MACHINE_*` value
/// when they do not match.
///
/// - `process_machine_info`: result of
///   `GetProcessInformation(ProcessMachineTypeInfo)` (Windows 11+, build
///   22000+), which reports the process's actual architecture—including
///   distinguishing emulated x64 processes from native ARM64 processes on
///   Windows on ARM.
/// - `wow64_fallback`: fallback `(child_wow, native_machine, self_wow)` from
///   `IsWow64Process2` when `ProcessMachineTypeInfo` is unavailable (e.g.,
///   Windows 10). Comparing `child_wow` against `self_wow` avoids
///   misclassifying emulated x64 processes as ARM64 because `IsWow64Process2`
///   reports `IMAGE_FILE_MACHINE_UNKNOWN` for both native ARM64 and emulated
///   x64 processes.
#[must_use]
pub const fn detect_unsupported_machine(
    current_machine: u16,
    process_machine_info: Option<u16>,
    wow64_fallback: Option<(u16, u16, u16)>,
) -> Option<u16> {
    if let Some(target_machine) = process_machine_info
        && target_machine != IMAGE_FILE_MACHINE_UNKNOWN
    {
        return if target_machine == current_machine { None } else { Some(target_machine) };
    }

    let Some((child_wow, native_machine, self_wow)) = wow64_fallback else {
        return None;
    };
    if child_wow == self_wow {
        return None;
    }
    let effective =
        if child_wow == IMAGE_FILE_MACHINE_UNKNOWN { native_machine } else { child_wow };
    if effective == IMAGE_FILE_MACHINE_UNKNOWN { None } else { Some(effective) }
}

#[cfg(test)]
mod tests {
    use super::{
        IMAGE_FILE_MACHINE_AMD64 as AMD64, IMAGE_FILE_MACHINE_ARM64 as ARM64,
        IMAGE_FILE_MACHINE_I386 as I386, IMAGE_FILE_MACHINE_UNKNOWN, detect_unsupported_machine,
        wow64_fallback_from_is_wow64,
    };

    const ARMNT: u16 = 0x01c4;

    #[test]
    fn is_wow64_process_fallback_pre_1709() {
        // 64-bit x64 tracker on Server 2016 spawning x64 child -> matches.
        assert_eq!(
            detect_unsupported_machine(
                AMD64,
                None,
                Some(wow64_fallback_from_is_wow64(AMD64, false, false)),
            ),
            None
        );
        // 64-bit x64 tracker on Server 2016 spawning 32-bit x86 child -> mismatch.
        assert_eq!(
            detect_unsupported_machine(
                AMD64,
                None,
                Some(wow64_fallback_from_is_wow64(AMD64, true, false)),
            ),
            Some(I386)
        );
        // 32-bit x86 tracker under WOW64 spawning 32-bit x86 child -> matches.
        assert_eq!(
            detect_unsupported_machine(
                I386,
                None,
                Some(wow64_fallback_from_is_wow64(I386, true, true)),
            ),
            None
        );
        // 32-bit x86 tracker under WOW64 spawning 64-bit x64 child -> mismatch.
        assert_eq!(
            detect_unsupported_machine(
                I386,
                None,
                Some(wow64_fallback_from_is_wow64(I386, false, true)),
            ),
            Some(AMD64)
        );
        // 32-bit x86 tracker on 32-bit Windows spawning 32-bit x86 child -> matches.
        assert_eq!(
            detect_unsupported_machine(
                I386,
                None,
                Some(wow64_fallback_from_is_wow64(I386, false, false)),
            ),
            None
        );
    }

    #[test]
    fn win11_x64_host() {
        // x64 tracker spawning x64 child -> matches.
        assert_eq!(detect_unsupported_machine(AMD64, Some(AMD64), None), None);
        // x64 tracker spawning 32-bit x86 child -> mismatch.
        assert_eq!(detect_unsupported_machine(AMD64, Some(I386), None), Some(I386));
    }

    #[test]
    fn win11_arm64_host_native_arm64_tracker() {
        // Native ARM64 tracker spawning ARM64 child -> matches.
        assert_eq!(detect_unsupported_machine(ARM64, Some(ARM64), None), None);
        // Native ARM64 tracker spawning emulated x64 child -> mismatch.
        assert_eq!(detect_unsupported_machine(ARM64, Some(AMD64), None), Some(AMD64));
        // Native ARM64 tracker spawning 32-bit x86 child -> mismatch.
        assert_eq!(detect_unsupported_machine(ARM64, Some(I386), None), Some(I386));
        // Native ARM64 tracker spawning 32-bit ARM child -> mismatch.
        assert_eq!(detect_unsupported_machine(ARM64, Some(ARMNT), None), Some(ARMNT));
    }

    #[test]
    fn win11_arm64_host_emulated_x64_tracker() {
        // Emulated x64 tracker spawning emulated x64 child -> matches.
        assert_eq!(detect_unsupported_machine(AMD64, Some(AMD64), None), None);
        // Emulated x64 tracker spawning native ARM64 child -> mismatch.
        assert_eq!(detect_unsupported_machine(AMD64, Some(ARM64), None), Some(ARM64));
        // Emulated x64 tracker spawning 32-bit x86 child -> mismatch.
        assert_eq!(detect_unsupported_machine(AMD64, Some(I386), None), Some(I386));
    }

    #[test]
    fn wow64_fallback_x64_host() {
        // x64 tracker (self_wow = UNKNOWN) spawning x64 child (child_wow = UNKNOWN).
        assert_eq!(
            detect_unsupported_machine(
                AMD64,
                None,
                Some((IMAGE_FILE_MACHINE_UNKNOWN, AMD64, IMAGE_FILE_MACHINE_UNKNOWN)),
            ),
            None
        );
        // x64 tracker spawning 32-bit x86 child.
        assert_eq!(
            detect_unsupported_machine(
                AMD64,
                None,
                Some((I386, AMD64, IMAGE_FILE_MACHINE_UNKNOWN)),
            ),
            Some(I386)
        );
        // 32-bit x86 tracker spawning 32-bit x86 child -> matches.
        assert_eq!(detect_unsupported_machine(I386, None, Some((I386, AMD64, I386))), None);
        // 32-bit x86 tracker spawning 64-bit x64 child -> mismatch reported as AMD64.
        assert_eq!(
            detect_unsupported_machine(I386, None, Some((IMAGE_FILE_MACHINE_UNKNOWN, AMD64, I386))),
            Some(AMD64)
        );
    }

    #[test]
    fn wow64_fallback_emulated_x64_on_arm64_does_not_false_positive() {
        // If `ProcessMachineTypeInfo` is unavailable, `IsWow64Process2` returns
        // UNKNOWN for both emulated x64 and native ARM64 processes on an ARM64
        // host. Comparing `child_wow` against `self_wow` avoids misclassifying
        // every x64 child as ARM64.
        assert_eq!(
            detect_unsupported_machine(
                AMD64,
                None,
                Some((IMAGE_FILE_MACHINE_UNKNOWN, ARM64, IMAGE_FILE_MACHINE_UNKNOWN)),
            ),
            None
        );
        // A 32-bit x86 child is still detected via WOW64.
        assert_eq!(
            detect_unsupported_machine(
                AMD64,
                None,
                Some((I386, ARM64, IMAGE_FILE_MACHINE_UNKNOWN)),
            ),
            Some(I386)
        );
    }

    #[test]
    fn unknown_process_machine_info_falls_back_to_wow64() {
        assert_eq!(
            detect_unsupported_machine(
                AMD64,
                Some(IMAGE_FILE_MACHINE_UNKNOWN),
                Some((I386, AMD64, IMAGE_FILE_MACHINE_UNKNOWN)),
            ),
            Some(I386)
        );
        assert_eq!(detect_unsupported_machine(AMD64, None, None), None);
        assert_eq!(
            detect_unsupported_machine(
                AMD64,
                None,
                Some((IMAGE_FILE_MACHINE_UNKNOWN, IMAGE_FILE_MACHINE_UNKNOWN, I386)),
            ),
            None
        );
    }
}
