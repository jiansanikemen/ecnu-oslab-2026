use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::{process_table, scheduler, sleep_lock::SleepLock, timer};

use crate::user_access::{copy_from_user, copy_string_from_user, copy_to_user};

pub const SYS_COPYOUT: usize = 1;
pub const SYS_COPYIN: usize = 2;
pub const SYS_COPYINSTR: usize = 3;
pub const SYS_BRK: usize = 4;
pub const SYS_MMAP: usize = 5;
pub const SYS_MUNMAP: usize = 6;

pub const SYS_PRINT_STR: usize = 7;
pub const SYS_PRINT_INT: usize = 8;
pub const SYS_GETPID: usize = 9;
pub const SYS_FORK: usize = 10;
pub const SYS_WAIT: usize = 11;
pub const SYS_EXIT: usize = 12;
pub const SYS_SLEEP: usize = 13;
const SYS_LAB8_TEST: usize = 25;

static PRINT: SleepLock = SleepLock::new();
const TEST_OPTION: usize = 0x6ab6;
static BASE_FRAMES: AtomicUsize = AtomicUsize::new(0);
static BASE_NODES: AtomicUsize = AtomicUsize::new(0);
static LOCK_INSIDE: AtomicUsize = AtomicUsize::new(0);
static LOCK_VISITS: AtomicUsize = AtomicUsize::new(0);
static REPORTED: AtomicBool = AtomicBool::new(false);
static ROLLBACK_VERIFIED: AtomicBool = AtomicBool::new(false);

pub fn dispatch(number: usize, args: [usize; 6]) -> isize {
    match number {
        SYS_COPYOUT => {
            let mut bytes = [0u8; 20];

            for (value, chunk) in [1u32, 2, 3, 4, 5]
                .into_iter()
                .zip(bytes.chunks_exact_mut(4))
            {
                chunk.copy_from_slice(&value.to_le_bytes());
            }

            match copy_to_user(args[0], &bytes) {
                Ok(()) => 0,
                Err(_) => -1,
            }
        }
        SYS_COPYIN => copyin_words(args[0], args[1]),
        SYS_COPYINSTR => {
            let mut bytes = [0u8; 64];

            let Ok(len) = copy_string_from_user(args[0], &mut bytes) else {
                return -1;
            };

            // 上一步返回的 len 不包含末尾 NUL。
            let Ok(text) = core::str::from_utf8(&bytes[..len]) else {
                return -1;
            };

            println!("lab-5 copyinstr: {}", text);
            0
        }
        SYS_BRK => match crate::user_vm::set_brk(args[0]) {
            Ok(top) => top as isize,
            Err(_) => -1,
        },
        SYS_MMAP => match crate::mmap::map(args[0], args[1]) {
            Ok(address) => address as isize,
            Err(_) => -1,
        },
        SYS_MUNMAP => match crate::mmap::unmap(args[0], args[1]) {
            Ok(()) => 0,
            Err(_) => -1,
        },
        SYS_PRINT_STR => print_string(args[0], args[1]),
        SYS_PRINT_INT => {
            PRINT.acquire();
            println!("{}", args[0] as i32);
            PRINT.release();
            0
        }
        SYS_GETPID => process_table::current_pid() as isize,
        SYS_FORK => process_table::fork_current().map_or(-1, |pid| pid as isize),
        SYS_WAIT => process_table::wait_current(args[0]),
        SYS_EXIT if process_table::current_pid() == 1 => -1,
        SYS_EXIT => {
            crate::disk_syscall::release_current_handles();
            process_table::exit_current(args[0] as i32)
        }
        SYS_SLEEP => timer::sleep_ticks(args[0]).map_or(-1, |()| 0),
        crate::disk_syscall::SYS_ALLOC_BLOCK..=crate::disk_syscall::SYS_FLUSH_BUFFER => {
            crate::disk_syscall::dispatch(number, args[0], args[1])
        }
        SYS_LAB8_TEST => crate::disk_syscall::test_files(),
        _ => -1,
    }
}

fn print_string(address: usize, option: usize) -> isize {
    let mut bytes = [0u8; 256];
    let Ok(len) = copy_string_from_user(address, &mut bytes) else {
        return -1;
    };
    let Ok(text) = core::str::from_utf8(&bytes[..len]) else {
        return -1;
    };
    if option == TEST_OPTION {
        return lab_test_command(text);
    }

    PRINT.acquire();
    println!("{}", text);
    PRINT.release();
    0
}

// 独立用户测试镜像通过带保留选项的 PRINT_STR 读取检查指标。
// 普通打印不识别这些字符串，编号 7–13 的课程 ABI 保持原有用途。
fn lab_test_command(text: &str) -> isize {
    match text {
        "ticks" => timer::ticks() as isize,
        "preemptions" => process_table::current_preemptions() as isize,
        "lock probe" => {
            PRINT.acquire();
            assert!(PRINT.holding());
            assert_eq!(LOCK_INSIDE.fetch_add(1, Ordering::AcqRel), 0);
            // 跨一次主动让出和定时睡眠持锁，让其他进程实际进入竞争路径。
            scheduler::yield_now();
            timer::sleep_ticks(2).expect("lock test deadline overflow");
            assert_eq!(LOCK_INSIDE.fetch_sub(1, Ordering::AcqRel), 1);
            LOCK_VISITS.fetch_add(1, Ordering::Relaxed);
            PRINT.release();
            0
        }
        "baseline" if process_table::current_pid() == 1 => {
            let Some(nodes) = crate::mmap::free_node_count() else {
                return -1;
            };
            BASE_FRAMES.store(crate::mm::free_frame_count(), Ordering::Relaxed);
            BASE_NODES.store(nodes, Ordering::Relaxed);
            0
        }
        "fork rollback" if process_table::current_pid() == 1 => {
            let frames = crate::mm::free_frame_count();
            let nodes = crate::mmap::free_node_count();
            let failed = matches!(
                crate::mmap::with_one_free_node(process_table::fork_current),
                Ok(Err("mmap node pool is full")),
            );
            if !failed
                || crate::mm::free_frame_count() != frames
                || crate::mmap::free_node_count() != nodes
                || process_table::wait_current(0) != -1
            {
                println!("lab-6 fork rollback test: FAIL");
                return -1;
            }
            ROLLBACK_VERIFIED.store(true, Ordering::Relaxed);
            println!("lab-6 fork rollback test: PASS");
            0
        }
        "complete" if process_table::current_pid() == 1 => report_lab_tests(),
        _ => -1,
    }
}

fn report_lab_tests() -> isize {
    if REPORTED.load(Ordering::Relaxed) {
        return 0;
    }
    let (ran, yielded, preempted) = scheduler::test_masks();
    let (reaped, adopted) = process_table::lifecycle_counts();
    let both = (1 << scheduler::NCPU) - 1;
    let frames = crate::mm::free_frame_count();
    let nodes = crate::mmap::free_node_count();
    let initial_frames = BASE_FRAMES.load(Ordering::Relaxed);
    let initial_nodes = BASE_NODES.load(Ordering::Relaxed);

    println!(
        "lab-6 harts: ran={:#b} yielded={:#b} preempted={:#b}",
        ran, yielded, preempted
    );
    println!(
        "lab-6 lifecycle: reaped={} adopted={}, free frames {} -> {}, mmap nodes {} -> {}",
        reaped,
        adopted,
        initial_frames,
        frames,
        initial_nodes,
        nodes.unwrap_or(0),
    );
    println!(
        "lab-6 sleeplock: visits={} sleeps={}",
        LOCK_VISITS.load(Ordering::Relaxed),
        PRINT.waits(),
    );
    if !ROLLBACK_VERIFIED.load(Ordering::Relaxed)
        || ran != both
        || yielded != both
        || preempted != both
        || reaped != 8
        || adopted == 0
        || frames != initial_frames
        || nodes != Some(initial_nodes)
        || LOCK_VISITS.load(Ordering::Relaxed) < 4
        || PRINT.waits() == 0
        || LOCK_INSIDE.load(Ordering::Acquire) != 0
    {
        println!("lab-6 runtime checks: FAIL");
        return -1;
    }

    REPORTED.store(true, Ordering::Relaxed);
    println!("lab-6 scheduler test: PASS");
    println!("lab-6 preemption test: PASS");
    println!("lab-6 fork test: PASS");
    println!("lab-6 wait-exit test: PASS");
    println!("lab-6 sleep-wakeup test: PASS");
    println!("lab-6 sleeplock test: PASS");
    println!("lab-6 syscall test: PASS");
    0
}

fn copyin_words(address: usize, count: usize) -> isize {
    const MAX_WORDS: usize = 5;

    if count == 0 || count > MAX_WORDS {
        return -1;
    }

    let mut bytes = [0u8; MAX_WORDS * 4];
    let used = &mut bytes[..count * 4];

    if copy_from_user(address, used).is_err() {
        return -1;
    }

    for (index, chunk) in used.chunks_exact(4).enumerate() {
        let value = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        println!("lab-5 copyin[{}] = {}", index, value);
    }

    0
}
