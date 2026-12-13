//! The target's alternate signal stacks.
//!
//! The kernel writes each `SIGSYS` frame to the trapping thread's alternate
//! signal stack. A target may unmap or free its own stack while it is still
//! registered, as Wasmtime does when a thread exits. Untracked, that is
//! harmless while no signal of the target's own uses the stack. Under the
//! filter, the thread's next trapped syscall, such as the one libc issues to
//! block signals on its way out, would raise `SIGSEGV` instead of `SIGSYS`.
//!
//! So `sigaltstack` is virtual. The kernel gets a stack that the runtime
//! owns, at least as large as the one the target set unless that size can't
//! be mapped, and the target reads back its own. The target's handlers run
//! on the runtime's stack too, and a query from one of them reports that
//! stack: Go's handlers adopt the reported stack when they find themselves
//! outside their own.
//!
//! The runtime never unmaps these stacks. A thread keeps its stack after
//! disabling it, and another thread takes it over once its owner has exited.
//!
//! A thread without a stack gets one while the target blocks every signal,
//! which the target sees as disabled: the kernel writes each frame before
//! the handler switches stacks, and some code that traps runs on less stack
//! than a frame takes. musl's `posix_spawn` child runs on a few KiB, less
//! than an `AArch64` frame, and shares its parent's alternate stack. Each
//! `posix_spawn` blocks every signal around the clone, so that no handler
//! runs on the child's stack, and the parent restores its mask only after
//! the child has exec'd. While every signal is blocked, none of the
//! target's handlers runs on the runtime's stack either.

use core::{
    ptr,
    sync::atomic::{AtomicBool, AtomicI32, AtomicPtr, AtomicU64, AtomicUsize, Ordering},
};

use linux_raw_sys::{
    errno::{EPERM, ESRCH},
    general::{SS_AUTODISARM, SS_DISABLE, SS_ONSTACK, stack_t},
};
use syscalls::Sysno;

use super::{arch::Ucontext, neg_errno, stack};

/// A stack the runtime registers for a thread. This header lies right above
/// the stack's top.
struct Altstack {
    /// The stack mapped before this one, so that [`STACKS`] lists them all.
    next: *const Self,
    bottom: usize,
    size: usize,
    /// `pid << 32 | tid` of the thread that may register the stack.
    owner: AtomicU64,
    /// The stack its owner set.
    target_sp: AtomicUsize,
    target_size: AtomicU64,
    target_flags: AtomicI32,
    /// Whether a handler's frame lies on the stack while the runtime keeps
    /// it disabled (see [`suspend`]).
    suspended: AtomicBool,
}

/// The most recently mapped stack.
static STACKS: AtomicPtr<Altstack> = AtomicPtr::new(ptr::null_mut());

const DISABLED: stack_t =
    stack_t { ss_sp: ptr::null_mut(), ss_flags: SS_DISABLE.cast_signed(), ss_size: 0 };

impl Altstack {
    /// Registers this stack with `flags`.
    fn stack(&self, flags: u32) -> stack_t {
        stack_t {
            ss_sp: ptr::with_exposed_provenance_mut(self.bottom),
            ss_flags: flags.cast_signed(),
            ss_size: self.size as u64,
        }
    }

    fn target(&self) -> stack_t {
        stack_t {
            ss_sp: ptr::with_exposed_provenance_mut(self.target_sp.load(Ordering::Relaxed)),
            ss_flags: self.target_flags.load(Ordering::Relaxed),
            ss_size: self.target_size.load(Ordering::Relaxed),
        }
    }

    fn set_target(&self, stack: &stack_t) {
        self.target_sp.store(stack.ss_sp.expose_provenance(), Ordering::Relaxed);
        self.target_size.store(stack.ss_size, Ordering::Relaxed);
        self.target_flags.store(stack.ss_flags, Ordering::Relaxed);
    }
}

/// Whether the kernel delivers signals to `stack`, a stack it saved. Like
/// the kernel, this goes by the size: exec clears the stack but keeps its
/// flags, so a thread that never set one may have no `SS_DISABLE` flag.
pub const fn is_enabled(stack: &stack_t) -> bool {
    stack.ss_size != 0
}

#[expect(clippy::cast_possible_truncation, reason = "64-bit targets")]
const fn byte_size(stack: &stack_t) -> usize {
    stack.ss_size as usize
}

/// Whether `sp` lies on the `size`-byte stack at `bottom`, as the kernel
/// decides it.
const fn contains(bottom: usize, size: usize, sp: usize) -> bool {
    sp > bottom && sp - bottom <= size
}

/// Gives the thread a stack if it has none, while the target blocks every
/// signal. The target sees it as disabled. The kernel registers it when the
/// handler returns, as it registers the interrupted context's stack again.
///
/// A handler on one of the runtime's stacks, which `SS_AUTODISARM` disabled,
/// keeps it without one: nested frames have room below its own, as
/// untracked. Another of the thread's stacks may hold the frame of an outer
/// such handler, which a claim can't tell from a free stack.
pub fn lend(context: &mut Ucontext) {
    let sp = context.sp();
    if is_enabled(&context.uc_stack)
        || stacks().any(|altstack| contains(altstack.bottom, altstack.size, sp))
    {
        return;
    }
    if let Some(altstack) = claim(0, stack::STACK_SIZE, sp) {
        // The thread may have disabled this stack, which still records the
        // stack it set before.
        altstack.set_target(&DISABLED);
        context.uc_stack = altstack.stack(0);
    }
}

/// Takes back the stack that [`lend`] gave the thread, once the target
/// unblocks a signal. A `vfork` child, which restores its mask before it
/// execs, keeps its parent's stack: its frames would otherwise land on the
/// few KiB it runs on.
pub fn end_loan(context: &mut Ucontext) {
    let Some(altstack) = find(context.uc_stack.ss_sp.expose_provenance()) else {
        return;
    };
    // A stack the target set records it, and a lent one a disabled stack.
    if altstack.target().ss_size == 0
        && current_thread() == Some(altstack.owner.load(Ordering::Relaxed))
    {
        context.uc_stack = DISABLED;
    }
}

/// Marks the runtime's stack that `stack` describes, which the handler has
/// disabled with its frame on it, until the returned guard is dropped. Until
/// then no claim returns it: registering it again would put the frames of
/// later traps over the handler's.
pub fn suspend(stack: &stack_t) -> Option<Suspended> {
    let altstack = find(stack.ss_sp.expose_provenance())?;
    altstack.suspended.store(true, Ordering::Relaxed);
    Some(Suspended(altstack))
}

/// A stack that [`suspend`] marked.
pub struct Suspended(&'static Altstack);

impl Drop for Suspended {
    fn drop(&mut self) {
        self.0.suspended.store(false, Ordering::Relaxed);
    }
}

/// `sigaltstack(ss, old_ss)` against the thread's virtual stack. A new
/// stack takes effect when the handler returns, as the kernel registers the
/// interrupted context's stack again.
///
/// # Safety
///
/// `ss` must be NULL or point at a `stack_t`, and `old_ss` must be NULL or
/// writable for one.
pub unsafe fn sigaltstack(context: &mut Ucontext, args: [usize; 6]) -> isize {
    // The stack the kernel saved at the trap, which it registers again on
    // return. Its flags are the ones it was registered with.
    let saved = context.uc_stack;
    let flags = saved.ss_flags.cast_unsigned();
    let bottom = saved.ss_sp.expose_provenance();
    let enabled = is_enabled(&saved);
    // Whether the thread ran on it, as the kernel decides: an
    // `SS_AUTODISARM` stack is disabled while a handler runs on it.
    let sp = context.sp();
    let on_stack = enabled && flags & SS_AUTODISARM == 0 && contains(bottom, byte_size(&saved), sp);
    let old = if !enabled {
        DISABLED
    } else if on_stack {
        stack_t { ss_flags: SS_ONSTACK.cast_signed(), ..saved }
    } else {
        let reported = stack_t { ss_flags: (flags & SS_AUTODISARM).cast_signed(), ..saved };
        find(bottom).map_or(reported, Altstack::target)
    };

    if args[0] != 0 {
        if on_stack {
            return neg_errno(EPERM);
        }
        // SAFETY: the caller passes `ss` as pointing at a `stack_t`.
        let new = unsafe { ptr::with_exposed_provenance::<stack_t>(args[0]).read_unaligned() };
        let new_flags = new.ss_flags.cast_unsigned();
        // Let the kernel check the new stack, with `SS_AUTODISARM`: then no
        // stack pointer counts as on it, whatever range it covers, and the
        // handler can disable it again. The kernel ignores the flag in its
        // checks.
        let checked = stack_t { ss_flags: (new_flags | SS_AUTODISARM).cast_signed(), ..new };
        // SAFETY: `checked` is a `stack_t`.
        let result = unsafe {
            syscalls::syscall2(Sysno::sigaltstack, (&raw const checked).expose_provenance(), 0)
        };
        if let Err(errno) = result {
            return neg_errno(errno.into_raw().cast_unsigned());
        }
        let disabled = DISABLED;
        // SAFETY: `disabled` is a `stack_t`. The thread then has no alternate
        // stack until the handler returns.
        let _ = unsafe {
            syscalls::syscall2(Sysno::sigaltstack, (&raw const disabled).expose_provenance(), 0)
        };
        let new = stack_t { ss_flags: (new_flags & SS_AUTODISARM).cast_signed(), ..new };
        if new_flags & SS_DISABLE != 0 {
            context.uc_stack = DISABLED;
        } else if let Some(altstack) = claim(bottom, byte_size(&new), sp)
            // A size the runtime can't map, which the kernel accepts, gets
            // a stack of the default size.
            .or_else(|| claim(bottom, stack::STACK_SIZE, sp))
        {
            altstack.set_target(&new);
            context.uc_stack = altstack.stack(new_flags & SS_AUTODISARM);
        } else {
            // Without a stack to spare, the kernel gets the target's.
            context.uc_stack = new;
        }
    }
    if args[1] != 0 {
        // SAFETY: the caller passes `old_ss` as writable for a `stack_t`.
        unsafe { ptr::with_exposed_provenance_mut::<stack_t>(args[1]).write_unaligned(old) };
    }
    0
}

/// The runtime's stack at `bottom`, if there is one.
fn find(bottom: usize) -> Option<&'static Altstack> {
    stacks().find(|altstack| altstack.bottom == bottom)
}

fn stacks() -> impl Iterator<Item = &'static Altstack> {
    // SAFETY: the list holds headers that are written before they are
    // published and never unmapped.
    let mut next = unsafe { STACKS.load(Ordering::Acquire).as_ref() };
    core::iter::from_fn(move || {
        let altstack = next?;
        // SAFETY: as above.
        next = unsafe { altstack.next.as_ref() };
        Some(altstack)
    })
}

/// Returns a stack of at least `size` bytes for the calling thread: the one
/// at `registered`, which only this thread may use, or one that this thread
/// or an exited thread of this process owns, or a new one. Skips the stack
/// at `sp`, which a handler still runs on after its `SS_AUTODISARM` stack
/// was disabled. Returns `None` if none can be mapped or the thread can't be
/// identified.
fn claim(registered: usize, size: usize, sp: usize) -> Option<&'static Altstack> {
    let me = current_thread()?;
    let fits = |altstack: &&Altstack| {
        altstack.size >= size
            && !contains(altstack.bottom, altstack.size, sp)
            && !altstack.suspended.load(Ordering::Relaxed)
    };
    for altstack in stacks().filter(fits) {
        let owner = altstack.owner.load(Ordering::Relaxed);
        let free = altstack.bottom == registered || owner == me || has_exited(owner, me);
        if free
            && altstack
                .owner
                .compare_exchange(owner, me, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
        {
            return Some(altstack);
        }
    }

    let size = size.checked_next_multiple_of(align_of::<Altstack>())?;
    let bottom = stack::map(size.checked_add(size_of::<Altstack>())?)?;
    let header = ptr::with_exposed_provenance_mut::<Altstack>(bottom + size);
    let mut next = STACKS.load(Ordering::Relaxed);
    // SAFETY: `header` lies in the fresh mapping, above the stack.
    unsafe {
        header.write(Altstack {
            next,
            bottom,
            size,
            owner: AtomicU64::new(me),
            target_sp: AtomicUsize::new(0),
            target_size: AtomicU64::new(0),
            target_flags: AtomicI32::new(SS_DISABLE.cast_signed()),
            suspended: AtomicBool::new(false),
        });
    }
    loop {
        match STACKS.compare_exchange_weak(next, header, Ordering::Release, Ordering::Relaxed) {
            // SAFETY: the header is initialized and never unmapped.
            Ok(_) => return Some(unsafe { &*header }),
            Err(head) => {
                next = head;
                // SAFETY: the header is not published yet.
                unsafe { (*header).next = next };
            }
        }
    }
}

/// `pid << 32 | tid` of the calling thread, which identifies it across
/// processes. `None` if the target's filter fails either call, which would
/// give every thread the same one.
fn current_thread() -> Option<u64> {
    // SAFETY: neither takes arguments.
    let pid = unsafe { syscalls::syscall0(Sysno::getpid) }.ok()?;
    // SAFETY: as above.
    let tid = unsafe { syscalls::syscall0(Sysno::gettid) }.ok()?;
    Some((pid as u64) << 32 | tid as u64)
}

/// Whether `owner` was a thread of the same process as thread `me` that has
/// exited. A thread of a process forked from this one may still use the
/// stack it inherited.
#[expect(clippy::cast_possible_truncation, reason = "takes the pid and tid out of their words")]
fn has_exited(owner: u64, me: u64) -> bool {
    owner >> 32 == me >> 32
        // SAFETY: signal 0 only checks that the thread exists.
        && unsafe {
            syscalls::syscall3(Sysno::tgkill, (owner >> 32) as u32 as usize, owner as u32 as usize, 0)
        } == Err(syscalls::Errno::new(ESRCH.cast_signed()))
}
