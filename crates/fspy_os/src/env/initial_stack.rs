use core::slice;

use crate::{CStr, Thin};

/// An entry of the Linux auxiliary vector. `getauxval(3)` describes the keys.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(C)]
pub struct AuxEntry {
    /// What the value is, one of the `AT_*` constants.
    pub key: usize,
    /// The value: a number or an address, depending on the key.
    pub value: usize,
}

const _: () = {
    use core::mem::{align_of, offset_of, size_of};
    assert!(size_of::<AuxEntry>() == 2 * size_of::<usize>());
    assert!(align_of::<AuxEntry>() == align_of::<usize>());
    assert!(offset_of!(AuxEntry, key) == 0);
    assert!(offset_of!(AuxEntry, value) == size_of::<usize>());
};

/// The arguments, environment and auxiliary vector that the Linux kernel puts on
/// the stack for a new program.
///
/// Everything is borrowed from the stack. [`main!`](crate::main) passes this to
/// the program's main function.
pub struct InitialStack<'a> {
    arguments: &'a [CStr<'a, Thin>],
    environment: &'a [CStr<'a, Thin>],
    auxiliary: &'a [AuxEntry],
}

impl<'a> InitialStack<'a> {
    /// Reads the stack at `sp`, the value of the stack pointer when the
    /// program's entry point was called.
    ///
    /// The stack pointer inside a Rust function is a different one.
    ///
    /// # Safety
    ///
    /// `sp` must be aligned and point to the layout that Linux passes to a new
    /// program: the argument count, that many non-null argument pointers, a
    /// null pointer, the environment pointers, a null pointer, and auxiliary
    /// entries up to and including `AT_NULL`. All of it must be one allocation
    /// of at most `isize::MAX` bytes.
    ///
    /// Each argument and environment pointer must point to a NUL-terminated
    /// string and be valid for reading all of it. The stack, the strings and
    /// the memory that auxiliary entries point to must stay valid and unchanged
    /// for `'a`.
    #[must_use]
    pub const unsafe fn from_ptr(sp: *const usize) -> Self {
        // SAFETY: the caller supplies argc followed by that many pointers and
        // a terminator, all within the initial-stack allocation. Thin CStr
        // has pointer layout; the counted entries are non-null valid strings.
        let (arguments, environment) = unsafe {
            let count = sp.read();
            let start = sp.add(1).cast::<*const u8>();
            (slice::from_raw_parts(start.cast::<CStr<'a, Thin>>(), count), start.add(count).add(1))
        };
        let mut count = 0;
        // SAFETY: environment pointers are readable through their terminator.
        while !unsafe { environment.add(count).read() }.is_null() {
            count += 1;
        }
        // SAFETY: the scan found the entire environment region; auxiliary
        // pairs follow its terminator and have the same word alignment. The
        // terminator is excluded before borrowing entries as non-null CStrs.
        let (environment, auxiliary) = unsafe {
            (
                slice::from_raw_parts(environment.cast::<CStr<'a, Thin>>(), count),
                environment.add(count).add(1).cast::<AuxEntry>(),
            )
        };
        let mut count = 0;
        // SAFETY: auxiliary pairs are readable through AT_NULL, whose key is 0.
        while unsafe { auxiliary.add(count).read().key } != 0 {
            count += 1;
        }
        // SAFETY: the scan found all non-terminating pairs in the allocation.
        let auxiliary = unsafe { slice::from_raw_parts(auxiliary, count) };
        Self { arguments, environment, auxiliary }
    }

    /// Returns the arguments, starting with `argv[0]`.
    #[must_use]
    pub const fn args(&self) -> &'a [CStr<'a, Thin>] {
        self.arguments
    }

    /// Returns the environment strings, usually `NAME=value`. They are not
    /// checked, so some may have no `=`.
    #[must_use]
    pub const fn envs(&self) -> &'a [CStr<'a, Thin>] {
        self.environment
    }

    /// Returns the auxiliary vector, without the `AT_NULL` entry at its end.
    ///
    /// Some values are addresses of data on the same stack.
    #[must_use]
    pub const fn auxv(&self) -> &'a [AuxEntry] {
        self.auxiliary
    }
}

#[cfg(test)]
mod tests {
    use core::ptr;

    use super::*;

    #[repr(C)]
    struct Stack<const A: usize, const E: usize, const V: usize> {
        count: usize,
        arguments: [*const u8; A],
        arguments_end: *const u8,
        environment: [*const u8; E],
        environment_end: *const u8,
        auxiliary: [AuxEntry; V],
    }

    #[test]
    fn preserves_strings_and_auxiliary_values() {
        let random = [42_u8; 16];
        let raw = Stack {
            count: 3,
            arguments: [
                c"custom-argv-zero".as_ptr().cast(),
                c"".as_ptr().cast(),
                c"\xff".as_ptr().cast(),
            ],
            arguments_end: ptr::null(),
            environment: [
                c"KEY=value=tail".as_ptr().cast(),
                c"EMPTY=".as_ptr().cast(),
                c"NO_EQUALS".as_ptr().cast(),
                c"".as_ptr().cast(),
            ],
            environment_end: ptr::null(),
            auxiliary: [
                AuxEntry { key: 6, value: 4096 },
                AuxEntry { key: 25, value: random.as_ptr().expose_provenance() },
                AuxEntry { key: 0x1234, value: 0 },
                AuxEntry { key: 0, value: 0 },
                AuxEntry { key: 99, value: 99 },
            ],
        };
        // SAFETY: raw models the Linux layout; all strings and auxiliary
        // data remain readable and immutable until the view is discarded.
        let stack = unsafe { InitialStack::from_ptr(ptr::from_ref(&raw).cast()) };
        assert_eq!(stack.args().len(), 3);
        for (arg, expected) in
            stack.args().iter().zip([b"custom-argv-zero".as_slice(), b"", b"\xff"])
        {
            assert_eq!(arg.count().as_units(), expected);
        }
        assert_eq!(stack.envs().len(), 4);
        for (env, expected) in
            stack.envs().iter().zip([b"KEY=value=tail".as_slice(), b"EMPTY=", b"NO_EQUALS", b""])
        {
            assert_eq!(env.count().as_units(), expected);
        }
        assert_eq!(stack.auxv(), &raw.auxiliary[..3]);
        // The arrays and their strings are borrowed, not copied.
        assert_eq!(stack.args()[0].as_ptr(), raw.arguments[0]);
        assert_eq!(stack.args().as_ptr().cast(), raw.arguments.as_ptr());
        assert_eq!(stack.envs().as_ptr().cast(), raw.environment.as_ptr());
        assert_eq!(stack.auxv().as_ptr(), raw.auxiliary.as_ptr());
    }

    #[test]
    fn accepts_empty_regions() {
        let raw = Stack {
            count: 0,
            arguments: [],
            arguments_end: ptr::null(),
            environment: [],
            environment_end: ptr::null(),
            auxiliary: [AuxEntry { key: 0, value: 0 }],
        };
        // SAFETY: argc is zero, both pointer arrays and auxv end immediately.
        let stack = unsafe { InitialStack::from_ptr(ptr::from_ref(&raw).cast()) };
        assert!(stack.args().is_empty());
        assert!(stack.envs().is_empty());
        assert_eq!(stack.auxv(), []);
    }

    #[test]
    fn slices_borrow_storage_independently_of_view() {
        let raw = Stack {
            count: 1,
            arguments: [c"arg".as_ptr().cast()],
            arguments_end: ptr::null(),
            environment: [],
            environment_end: ptr::null(),
            auxiliary: [AuxEntry { key: 0, value: 0 }],
        };
        let args = {
            // SAFETY: backing storage and literal outlive the returned slice.
            let stack = unsafe { InitialStack::from_ptr(ptr::from_ref(&raw).cast()) };
            stack.args()
        };
        assert_eq!(args.len(), 1);
        assert_eq!(args[0].count().as_units(), b"arg");
    }
}
