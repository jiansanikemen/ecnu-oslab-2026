use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicUsize, Ordering};

use crate::{arch, process_table, task_context::TaskContext};

pub const NCPU: usize = 2;
const IDLE: usize = usize::MAX;

struct Cpu {
    current: AtomicUsize,
    context: UnsafeCell<TaskContext>,
}

// 只有对应 hart 的调度器与其固定槽位的进程访问 context。
unsafe impl Sync for Cpu {}

static CPUS: [Cpu; NCPU] = [const {
    Cpu {
        current: AtomicUsize::new(IDLE),
        context: UnsafeCell::new(TaskContext::zero()),
    }
}; NCPU];
static RAN: AtomicUsize = AtomicUsize::new(0);
static YIELDED: AtomicUsize = AtomicUsize::new(0);
static PREEMPTED: AtomicUsize = AtomicUsize::new(0);

unsafe extern "C" {
    fn __switch(current: *mut TaskContext, next: *const TaskContext);
}

pub fn current_slot() -> Option<usize> {
    match CPUS[arch::hart_id()].current.load(Ordering::Relaxed) {
        IDLE => None,
        slot => Some(slot),
    }
}

pub fn scheduler() -> ! {
    let hart = arch::hart_id();
    let cpu = &CPUS[hart];
    let mut cursor = hart;
    loop {
        arch::disable_interrupts();
        if let Some(slot) = process_table::take_runnable(hart, &mut cursor) {
            assert_eq!(cpu.current.swap(slot, Ordering::Relaxed), IDLE);
            RAN.fetch_or(1 << hart, Ordering::Relaxed);
            let process = process_table::process_ptr(slot);
            // 不跨 __switch 保留任何 Rust 可变引用或自旋锁。
            unsafe {
                __switch(
                    cpu.context.get(),
                    core::ptr::addr_of!((*process).task_context),
                )
            };
            process_table::finish_switch(slot);
            assert_eq!(cpu.current.swap(IDLE, Ordering::Relaxed), slot);
            // 让待处理的 S-mode 中断有机会在下一次选择前运行。
            arch::enable_interrupts();
        } else {
            arch::enable_interrupts();
            // 周期时钟会唤醒没有可运行进程的 hart。
            arch::wait_for_interrupt();
        }
    }
}

pub fn sched() {
    assert!(!arch::interrupts_enabled());
    assert!(crate::sync::no_locks_held());
    let hart = arch::hart_id();
    let slot = current_slot().expect("sched without a current process");
    let process = process_table::process_ptr(slot);
    unsafe {
        __switch(
            core::ptr::addr_of_mut!((*process).task_context),
            CPUS[hart].context.get(),
        )
    };
    assert_eq!(current_slot(), Some(slot));
}

fn switch_out(preempted: bool) {
    let slot = current_slot().expect("yield without a current process");
    process_table::begin_yield(slot, preempted);
    let bit = 1 << arch::hart_id();
    if preempted {
        PREEMPTED.fetch_or(bit, Ordering::Relaxed);
    } else {
        YIELDED.fetch_or(bit, Ordering::Relaxed);
    }
    sched();
}

pub fn yield_now() {
    switch_out(false);
}

pub fn on_user_timer() {
    crate::timer::update(arch::hart_id());
    switch_out(true);
}

pub fn test_masks() -> (usize, usize, usize) {
    (
        RAN.load(Ordering::Relaxed),
        YIELDED.load(Ordering::Relaxed),
        PREEMPTED.load(Ordering::Relaxed),
    )
}
