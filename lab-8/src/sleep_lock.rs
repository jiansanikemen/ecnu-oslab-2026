use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicUsize, Ordering};

use crate::{process_table, sync::SpinLock};

struct SleepLockState {
    locked: bool,
    owner_pid: usize,
}

pub struct SleepLock {
    guard: SpinLock,
    state: UnsafeCell<SleepLockState>,
    waits: AtomicUsize,
}

// state 只在持有 guard 时读写。
unsafe impl Sync for SleepLock {}

impl SleepLock {
    pub const fn new() -> Self {
        Self {
            guard: SpinLock::new(),
            state: UnsafeCell::new(SleepLockState {
                locked: false,
                owner_pid: 0,
            }),
            waits: AtomicUsize::new(0),
        }
    }

    pub fn acquire(&self) {
        let pid = process_table::current_pid();
        loop {
            let guard = self.guard.lock();
            let state = unsafe { &mut *self.state.get() };
            if !state.locked {
                state.locked = true;
                state.owner_pid = pid;
                return;
            }
            assert_ne!(state.owner_pid, pid, "recursive sleep lock");
            self.waits.fetch_add(1, Ordering::Relaxed);
            process_table::sleep_guarded(self.channel(), guard);
        }
    }

    pub fn release(&self) {
        let pid = process_table::current_pid();
        let _guard = self.guard.lock();
        let state = unsafe { &mut *self.state.get() };
        assert!(state.locked && state.owner_pid == pid);
        state.locked = false;
        state.owner_pid = 0;
        process_table::wakeup(self.channel());
    }

    pub fn holding(&self) -> bool {
        let pid = process_table::current_pid();
        let _guard = self.guard.lock();
        let state = unsafe { &*self.state.get() };
        state.locked && state.owner_pid == pid
    }

    pub fn waits(&self) -> usize {
        self.waits.load(Ordering::Relaxed)
    }

    fn channel(&self) -> usize {
        self as *const Self as usize
    }
}
