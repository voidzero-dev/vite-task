//! Frees what an exec in a `vfork` child leaves behind.
//!
//! A trapped exec runs on the handler's private stack, with the new
//! program's arguments built in scratch memory. A child that shares its
//! parent's memory, as `vfork` and `posix_spawn` create, leaves both mapped
//! in the parent once its exec succeeds, with nothing pointing at them.
//!
//! Before such an exec, the handler parks them in a slot and registers the
//! slot's word as the thread's clear-tid address. The kernel writes 0 there
//! once the child has execed or exited, since its memory is shared, and the
//! next trap frees what the slot holds.
//!
//! Only a thread without a clear-tid address parks: a `vfork` or
//! `posix_spawn` child has none, while a libc thread needs its own, and its
//! exec replaces the whole address space anyway. Nor does a thread park once
//! the target has a seccomp filter of its own, which may trap the syscalls
//! that register the word. Such an exec, or one that finds every slot busy,
//! leaves its memory behind as before.
//!
//! All of this runs in a signal handler, so no step waits for another task,
//! which may be stopped or killed at any point. A thread that fails to claim a
//! slot moves on, and only the thread that parked in a slot can claim it while
//! the word is set.

use core::{
    cell::UnsafeCell,
    mem::{MaybeUninit, size_of},
    sync::atomic::{AtomicI32, AtomicUsize, Ordering},
};

use fspy_os::{
    fs::clear_close_on_exec,
    thread::{set_tid_address, tid_address},
};
use syscalls::Sysno;

use super::{Exec, stack, target_filter};

/// Owns the memory that an exec's arguments point into, such as the arena
/// they were built in, and frees it when dropped.
pub struct Scratch {
    // Sized for `bump_scope::Bump` with a pointer-sized base allocator (5 words).
    owner: MaybeUninit<[usize; 5]>,
    drop_owner: unsafe fn(*mut [usize; 5]),
}

impl Scratch {
    /// Keeps `owner` until the exec no longer needs what it owns.
    ///
    /// # Safety
    ///
    /// Dropping `owner` must be sound on any thread of the process, in a
    /// signal handler: a later trap may drop it on another thread.
    pub unsafe fn new<T: 'static>(owner: T) -> Self {
        const {
            assert!(size_of::<T>() <= size_of::<[usize; 5]>());
            assert!(align_of::<T>() <= align_of::<[usize; 5]>());
        }
        let mut storage = MaybeUninit::<[usize; 5]>::uninit();
        // SAFETY: the assertions above make `storage` fit a `T`.
        unsafe { storage.as_mut_ptr().cast::<T>().write(owner) };
        Self { owner: storage, drop_owner: drop_as::<T> }
    }
}

/// # Safety
///
/// `owner` must hold a `T` that is not dropped again.
unsafe fn drop_as<T>(owner: *mut [usize; 5]) {
    // SAFETY: the caller passes storage holding a `T`.
    unsafe { owner.cast::<T>().drop_in_place() };
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // SAFETY: `new` wrote the owner, which only this drops.
        unsafe { (self.drop_owner)(self.owner.as_mut_ptr()) };
    }
}

const SLOTS: usize = 32;

// A slot's state is one of the phases below, plus `USE` for every time a
// thread parked in it. Counting them keeps a reclaim that read the word of one
// parking from claiming a later one.

/// Holds nothing.
const FREE: usize = 0;
/// A thread is filling or emptying the slot, which only it accesses.
const CLAIMED: usize = 1;
/// Holds a child's stack and scratch until the kernel clears the word.
const PARKED: usize = 2;
/// The bits of a state that hold the phase.
const PHASE: usize = 3;
/// What one parking adds to a state. The count wraps around.
const USE: usize = PHASE + 1;

struct Slot {
    state: AtomicUsize,
    /// The parking thread's clear-tid address: 1 while the child may still
    /// run in this memory, 0 once the kernel cleared it.
    word: AtomicI32,
    /// The top of the child's private stack, or 0 for none.
    stack: AtomicUsize,
    /// Written and read only by the thread that claimed the slot.
    scratch: UnsafeCell<MaybeUninit<Scratch>>,
}

// SAFETY: `scratch` is accessed only by the thread that moved `state` to
// `CLAIMED`, after an acquire and before a release of `state`.
unsafe impl Sync for Slot {}

impl Slot {
    /// Claims the slot if its state is still `state`, which was just read.
    fn claim(&self, state: usize) -> bool {
        let claimed = state & !PHASE | CLAIMED;
        self.state.compare_exchange(state, claimed, Ordering::Acquire, Ordering::Relaxed).is_ok()
    }

    /// Ends the claim of a slot that holds nothing anymore.
    fn free(&self) {
        PARKED_COUNT.fetch_sub(1, Ordering::Relaxed);
        // Only this thread writes the state of a slot it claimed.
        let uses = self.state.load(Ordering::Relaxed) & !PHASE;
        self.state.store(uses | FREE, Ordering::Release);
    }
}

static PARKING: [Slot; SLOTS] = [const {
    Slot {
        state: AtomicUsize::new(FREE),
        word: AtomicI32::new(0),
        stack: AtomicUsize::new(0),
        scratch: UnsafeCell::new(MaybeUninit::uninit()),
    }
}; SLOTS];

/// How many slots are parked, so that most traps skip the scan.
static PARKED_COUNT: AtomicUsize = AtomicUsize::new(0);

/// Issues `exec`'s `execve`, after parking `stack`, the top of the private
/// stack the handler runs on or 0 for none, and the scratch memory if this
/// thread can. Returns the result of the call, which failed.
///
/// # Safety
///
/// `exec`'s pointers must be valid `execve` arguments for as long as its
/// scratch lives.
pub unsafe fn exec(exec: Exec, stack: usize) -> isize {
    let Exec { prog, argv, envp, fd, scratch } = exec;
    let parked = park(stack, scratch);
    let result = match clear_close_on_exec(fd.as_fd()) {
        // SAFETY: the caller passes valid arguments that point into the
        // scratch, which the slot or `parked` keeps alive.
        Ok(()) => unsafe { syscalls::raw::syscall3(Sysno::execve as usize, prog, argv, envp) }
            .cast_signed(),
        Err(error) => -(error.raw_os_error() as isize),
    };
    // The exec failed: no new program got the descriptor, and this thread
    // goes on to use its stack and scratch.
    drop(fd);
    let scratch = match parked {
        Ok(slot) => unpark(slot),
        Err(scratch) => scratch,
    };
    drop(scratch);
    result
}

/// Moves `stack` and `scratch` into a free slot whose word the kernel clears
/// once this thread no longer runs in this memory. Returns the scratch if
/// this thread cannot park.
fn park(stack: usize, scratch: Scratch) -> Result<&'static Slot, Scratch> {
    if target_filter() || tid_address() != Ok(0) {
        return Err(scratch);
    }
    let Some(slot) = PARKING.iter().find(|slot| {
        let state = slot.state.load(Ordering::Relaxed);
        state & PHASE == FREE && slot.claim(state)
    }) else {
        return Err(scratch);
    };
    slot.stack.store(stack, Ordering::Relaxed);
    // SAFETY: claiming the slot gave this thread its scratch.
    unsafe { (*slot.scratch.get()).write(scratch) };
    slot.word.store(1, Ordering::Relaxed);
    set_tid_address(Some(&slot.word));
    PARKED_COUNT.fetch_add(1, Ordering::Relaxed);
    // Only this thread writes the state of a slot it claimed.
    let uses = slot.state.load(Ordering::Relaxed) & !PHASE;
    slot.state.store(uses.wrapping_add(USE) | PARKED, Ordering::Release);
    Ok(slot)
}

/// Takes back what this thread parked in `slot` before an exec that failed.
fn unpark(slot: &'static Slot) -> Scratch {
    // First stop the kernel from clearing the word when this thread exits:
    // another exec may park in the slot by then, and the cleared word would
    // free its memory while its child still runs.
    set_tid_address(None);
    // The word is still 1 and nothing will clear it, so no reclaim claims the
    // slot.
    let claimed = slot.claim(slot.state.load(Ordering::Relaxed));
    assert!(claimed, "a reclaim took the slot of a running child");
    // SAFETY: claiming the slot gave this thread back the scratch `park`
    // wrote.
    let scratch = unsafe { (*slot.scratch.get()).assume_init_read() };
    slot.free();
    scratch
}

/// Frees the stack and scratch of every parked child that has execed or
/// exited since.
pub fn reclaim() {
    if PARKED_COUNT.load(Ordering::Relaxed) == 0 {
        return;
    }
    for slot in &PARKING {
        let state = slot.state.load(Ordering::Acquire);
        // The word is read after the state, so it belongs to this parking or a
        // later one, and `claim` fails for a later one.
        if state & PHASE != PARKED || slot.word.load(Ordering::Acquire) != 0 || !slot.claim(state) {
            continue;
        }
        // SAFETY: claiming the slot gave this thread the scratch `park`
        // wrote, and the cleared word says that its child no longer runs in
        // this memory.
        drop(unsafe { (*slot.scratch.get()).assume_init_read() });
        let top = slot.stack.load(Ordering::Relaxed);
        if top != 0 {
            stack::release(top);
        }
        slot.free();
    }
}
