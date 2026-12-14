use core::cell::UnsafeCell;
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::process::UserProcess;
use crate::scheduler;
use crate::sync::{SpinLock, SpinLockGuard};

pub const NPROC: usize = 32;
pub const KERNEL_STACK_SIZE: usize = 128 * 1024;
const INIT_SLOT: usize = 0;

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ProcessState {
    Unused,
    Embryo,
    Runnable,
    Running,
    SwitchingRunnable,
    SwitchingSleep,
    Sleeping,
    SwitchingZombie,
    Zombie,
    Reaping,
}

#[derive(Copy, Clone)]
struct ProcessSlot {
    pid: usize,
    state: ProcessState,
    parent: Option<usize>,
    exit_code: i32,
    sleep_channel: Option<usize>,
    wake_pending: bool,
    preemptions: usize,
}

impl ProcessSlot {
    const EMPTY: Self = Self {
        pid: 0,
        state: ProcessState::Unused,
        parent: None,
        exit_code: 0,
        sleep_channel: None,
        wake_pending: false,
        preemptions: 0,
    };
}

struct Table {
    slots: [ProcessSlot; NPROC],
    next_pid: usize,
}

struct SlotStorage(UnsafeCell<MaybeUninit<UserProcess>>);

// 进程对象由 Embryo 的构造者、Running 的所属 hart 或 Reaping 的回收者独占。
unsafe impl Sync for SlotStorage {}

#[repr(align(4096))]
struct KernelStack([u8; KERNEL_STACK_SIZE]);

static TABLE_LOCK: SpinLock = SpinLock::new();
static mut TABLE: Table = Table {
    slots: [ProcessSlot::EMPTY; NPROC],
    next_pid: 1,
};
static PROCESSES: [SlotStorage; NPROC] =
    [const { SlotStorage(UnsafeCell::new(MaybeUninit::uninit())) }; NPROC];
static mut KERNEL_STACKS: [KernelStack; NPROC] =
    [const { KernelStack([0; KERNEL_STACK_SIZE]) }; NPROC];

static REAPED: AtomicUsize = AtomicUsize::new(0);
static ORPHANS: AtomicUsize = AtomicUsize::new(0);

fn with_table<R>(f: impl FnOnce(&mut Table) -> R) -> R {
    let _guard = TABLE_LOCK.lock();
    f(unsafe { &mut *core::ptr::addr_of_mut!(TABLE) })
}

pub fn init() {
    with_table(|table| {
        assert!(table
            .slots
            .iter()
            .all(|slot| slot.state == ProcessState::Unused));
        table.next_pid = 1;
    });
}

pub fn kernel_stack_top(slot: usize) -> usize {
    assert!(slot < NPROC);
    let bottom = unsafe { core::ptr::addr_of_mut!(KERNEL_STACKS[slot].0) as usize };
    let top = bottom + KERNEL_STACK_SIZE;
    assert_eq!(top % 16, 0);
    top
}

pub fn alloc() -> Result<usize, &'static str> {
    with_table(|table| {
        let index = table
            .slots
            .iter()
            .position(|slot| slot.state == ProcessState::Unused)
            .ok_or("process table is full")?;
        let pid = table.next_pid;
        // PID 保持在可通过有符号系统调用返回值表示的范围内。
        if pid > isize::MAX as usize {
            return Err("PID space exhausted");
        }
        table.next_pid = pid + 1;
        table.slots[index] = ProcessSlot {
            pid,
            state: ProcessState::Embryo,
            ..ProcessSlot::EMPTY
        };
        Ok(index)
    })
}

// 仅在调用方持有该槽位的独占使用权时访问指针所指向的进程。
pub(crate) fn process_ptr(slot: usize) -> *mut UserProcess {
    PROCESSES[slot].0.get().cast()
}

fn publish(slot: usize, process: UserProcess, parent: Option<usize>) -> usize {
    // Embryo 尚不可调度。初始化进程对象后通过表锁发布。
    unsafe { process_ptr(slot).write(process) };
    with_table(|table| {
        let entry = &mut table.slots[slot];
        assert_eq!(entry.state, ProcessState::Embryo);
        entry.parent = parent;
        entry.state = ProcessState::Runnable;
        entry.pid
    })
}

#[inline(never)]
pub fn create_root() -> Result<(), &'static str> {
    let slot = alloc()?;
    assert_eq!(slot, INIT_SLOT);

    let result = (|| {
        let mut process = UserProcess::from_elf(crate::user_image::USER_ELF)?;
        if !process.layout_check() {
            return Err("invalid root address space");
        }
        process.initialize_trap_context()?;
        Ok(process)
    })();

    if let Ok(process) = result {
        assert_eq!(publish(slot, process, None), 1);
        Ok(())
    } else {
        free(slot).expect("cannot release failed root slot");
        result.map(|_| ())
    }
}

pub fn free(slot: usize) -> Result<(), &'static str> {
    let resident = with_table(|table| {
        let entry = table.slots.get_mut(slot).ok_or("invalid process slot")?;
        let resident = match entry.state {
            ProcessState::Embryo => false,
            ProcessState::Zombie => true,
            _ => return Err("process is not safe to reclaim"),
        };
        entry.state = ProcessState::Reaping;
        Ok(resident)
    })?;

    if resident {
        unsafe { process_ptr(slot).drop_in_place() };
    }
    with_table(|table| {
        assert_eq!(table.slots[slot].state, ProcessState::Reaping);
        table.slots[slot] = ProcessSlot::EMPTY;
    });
    if resident {
        REAPED.fetch_add(1, Ordering::Relaxed);
    }
    Ok(())
}

pub fn current_pid() -> usize {
    let slot = scheduler::current_slot().expect("no current process");
    with_table(|table| table.slots[slot].pid)
}

pub fn current_preemptions() -> usize {
    let slot = scheduler::current_slot().expect("no current process");
    with_table(|table| table.slots[slot].preemptions)
}

pub fn take_runnable(hart: usize, cursor: &mut usize) -> Option<usize> {
    with_table(|table| {
        for offset in 0..NPROC {
            let slot = (*cursor + offset) % NPROC;
            if slot % scheduler::NCPU == hart && table.slots[slot].state == ProcessState::Runnable {
                table.slots[slot].state = ProcessState::Running;
                *cursor = (slot + 1) % NPROC;
                return Some(slot);
            }
        }
        None
    })
}

pub fn begin_yield(slot: usize, preempted: bool) {
    with_table(|table| {
        let entry = &mut table.slots[slot];
        assert_eq!(entry.state, ProcessState::Running);
        if preempted {
            entry.preemptions += 1;
        }
        entry.state = ProcessState::SwitchingRunnable;
    });
}

fn wait_channel(slot: usize) -> usize {
    // 以稳定的进程存储地址为等待通道，此地址不会被解引用。
    process_ptr(slot) as usize
}

fn wake_locked(table: &mut Table, channel: usize) {
    for entry in &mut table.slots {
        if entry.sleep_channel != Some(channel) {
            continue;
        }
        match entry.state {
            ProcessState::Sleeping => {
                entry.state = ProcessState::Runnable;
                entry.sleep_channel = None;
            }
            ProcessState::SwitchingSleep => entry.wake_pending = true,
            _ => {}
        }
    }
}

pub fn finish_switch(slot: usize) {
    with_table(|table| {
        let entry = &mut table.slots[slot];
        match entry.state {
            ProcessState::SwitchingRunnable => entry.state = ProcessState::Runnable,
            ProcessState::SwitchingSleep if entry.wake_pending => {
                entry.wake_pending = false;
                entry.sleep_channel = None;
                entry.state = ProcessState::Runnable;
            }
            ProcessState::SwitchingSleep => entry.state = ProcessState::Sleeping,
            ProcessState::SwitchingZombie => {
                entry.state = ProcessState::Zombie;
                let parent = entry.parent.expect("non-root process has no parent");
                wake_locked(table, wait_channel(parent));
            }
            _ => panic!("invalid process switch state"),
        }
    });
}

#[inline(never)]
pub fn fork_current() -> Result<usize, &'static str> {
    let parent_slot = scheduler::current_slot().ok_or("no current process")?;
    let child_slot = alloc()?;
    let child = unsafe { (&*process_ptr(parent_slot)).clone_for_fork(child_slot) };
    match child {
        Ok(process) => Ok(publish(child_slot, process, Some(parent_slot))),
        Err(error) => {
            free(child_slot).expect("cannot release failed fork slot");
            Err(error)
        }
    }
}

pub fn exit_current(code: i32) -> ! {
    let slot = scheduler::current_slot().expect("no current process");
    assert_ne!(slot, INIT_SLOT, "root process cannot exit");
    with_table(|table| {
        for child in &mut table.slots {
            if child.parent == Some(slot) {
                child.parent = Some(INIT_SLOT);
                ORPHANS.fetch_add(1, Ordering::Relaxed);
            }
        }
        wake_locked(table, wait_channel(INIT_SLOT));
        let entry = &mut table.slots[slot];
        assert_eq!(entry.state, ProcessState::Running);
        entry.exit_code = code;
        entry.state = ProcessState::SwitchingZombie;
    });
    scheduler::sched();
    panic!("exited process was rescheduled");
}

fn begin_sleep(table: &mut Table, slot: usize, channel: usize) {
    let entry = &mut table.slots[slot];
    assert_eq!(entry.state, ProcessState::Running);
    entry.sleep_channel = Some(channel);
    entry.wake_pending = false;
    entry.state = ProcessState::SwitchingSleep;
}

pub fn wait_current(exit_code_addr: usize) -> isize {
    let slot = scheduler::current_slot().expect("no current process");
    enum Wait {
        Child { slot: usize, pid: usize, code: i32 },
        NoChildren,
        Sleeping,
    }
    loop {
        let result = with_table(|table| {
            let mut children = false;
            for (child_slot, child) in table.slots.iter().enumerate() {
                if child.parent != Some(slot) {
                    continue;
                }
                children = true;
                if child.state == ProcessState::Zombie {
                    return Wait::Child {
                        slot: child_slot,
                        pid: child.pid,
                        code: child.exit_code,
                    };
                }
            }
            if children {
                begin_sleep(table, slot, wait_channel(slot));
                Wait::Sleeping
            } else {
                Wait::NoChildren
            }
        });

        match result {
            Wait::Child { slot, pid, code } => {
                // 当前进程是唯一可回收该子进程的父进程。
                if exit_code_addr != 0
                    && crate::user_access::copy_to_user(exit_code_addr, &code.to_le_bytes())
                        .is_err()
                {
                    return -1;
                }
                free(slot).expect("cannot reap waited child");
                return pid as isize;
            }
            Wait::NoChildren => return -1,
            Wait::Sleeping => scheduler::sched(),
        }
    }
}

pub fn sleep_guarded(channel: usize, guard: SpinLockGuard<'_>) {
    let slot = scheduler::current_slot().expect("no current process");
    with_table(|table| {
        drop(guard);
        begin_sleep(table, slot, channel);
    });
    scheduler::sched();
}

pub fn wakeup(channel: usize) {
    with_table(|table| wake_locked(table, channel));
}

pub fn lifecycle_counts() -> (usize, usize) {
    (
        REAPED.load(Ordering::Relaxed),
        ORPHANS.load(Ordering::Relaxed),
    )
}

static ALLOCATED: AtomicUsize = AtomicUsize::new(0);
static RELEASED: AtomicUsize = AtomicUsize::new(0);
static TEST_DONE: AtomicBool = AtomicBool::new(false);

fn barrier(counter: &AtomicUsize) {
    counter.fetch_add(1, Ordering::AcqRel);
    while counter.load(Ordering::Acquire) < scheduler::NCPU {
        core::hint::spin_loop();
    }
}

pub fn self_test() {
    let hart = crate::arch::hart_id();
    let mut held = [0; NPROC / scheduler::NCPU];
    for slot in &mut held {
        *slot = alloc().expect("concurrent process table allocation failed");
    }
    barrier(&ALLOCATED);

    // 两个 hart 都先完成满表检查，才允许释放任一槽位。
    assert!(alloc().is_err());
    with_table(|table| {
        for (index, entry) in table.slots.iter().enumerate() {
            assert_eq!(entry.state, ProcessState::Embryo);
            assert_ne!(entry.pid, 0);
            assert!(table.slots[..index]
                .iter()
                .all(|other| other.pid != entry.pid));
        }
    });
    static CHECKED: AtomicUsize = AtomicUsize::new(0);
    barrier(&CHECKED);

    for slot in held {
        free(slot).expect("cannot free reserved slot");
    }
    barrier(&RELEASED);
    if hart == 0 {
        let slot = alloc().expect("cannot reuse process slot");
        assert_eq!(slot, INIT_SLOT);
        free(slot).expect("cannot release reused slot");
        init();
        println!("lab-6 process-table test: PASS");
        TEST_DONE.store(true, Ordering::Release);
    } else {
        while !TEST_DONE.load(Ordering::Acquire) {
            core::hint::spin_loop();
        }
    }
}
