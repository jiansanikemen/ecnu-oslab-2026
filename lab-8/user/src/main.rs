#![no_std]
#![no_main]

use core::{arch::asm, hint::black_box, panic::PanicInfo};

mod disk_tests;

const SYS_BRK: usize = 4;
const SYS_MMAP: usize = 5;
const SYS_PRINT_STR: usize = 7;
const SYS_PRINT_INT: usize = 8;
const SYS_GETPID: usize = 9;
const SYS_FORK: usize = 10;
const SYS_WAIT: usize = 11;
const SYS_EXIT: usize = 12;
const SYS_SLEEP: usize = 13;
const SYS_LAB8_TEST: usize = 25;

const TEST_OPTION: usize = 0x6ab6;
const PAGE_SIZE: usize = 4096;

#[inline(always)]
fn call(number: usize, arg0: usize, arg1: usize) -> isize {
    let mut result = arg0;
    unsafe {
        asm!(
            "ecall",
            inlateout("a0") result,
            in("a1") arg1,
            in("a7") number,
            options(nostack),
        );
    }
    result as isize
}

fn syscall(number: usize, arg: usize) -> isize {
    call(number, arg, 0)
}

fn print_str(text: &'static [u8]) -> isize {
    syscall(SYS_PRINT_STR, text.as_ptr() as usize)
}

fn diagnostic(command: &'static [u8]) -> isize {
    call(SYS_PRINT_STR, command.as_ptr() as usize, TEST_OPTION)
}

fn pid() -> isize {
    let pid = syscall(SYS_GETPID, 0);
    assert!(pid > 0);
    pid
}

fn fork() -> isize {
    let child = syscall(SYS_FORK, 0);
    assert!(child >= 0);
    child
}

fn wait() -> (isize, i32) {
    let mut code = 0i32;
    let child = syscall(SYS_WAIT, (&mut code as *mut i32) as usize);
    assert!(child > 0);
    (child, code)
}

fn exit(code: i32) -> ! {
    let _ = syscall(SYS_EXIT, code as usize);
    panic!("child exit returned");
}

fn preemption_probe() {
    let before = diagnostic(b"preemptions\0");
    assert!(before >= 0);

    // 用户态持续执行，不调用 sleep 或主动让出，直到至少两次时钟抢占。
    let mut count = 0u64;
    while diagnostic(b"preemptions\0") < before + 2 {
        for _ in 0..100_000 {
            count = black_box(count.wrapping_add(1));
        }
    }
    assert_ne!(count, 0);
}

fn sleep_checked(duration: usize) {
    let start = diagnostic(b"ticks\0");
    assert!(start >= 0);
    assert_eq!(syscall(SYS_SLEEP, duration), 0);
    assert!(diagnostic(b"ticks\0") - start >= duration as isize);
}

fn check_reaped_pair(first: (isize, i32), second: (isize, i32)) {
    let a = wait();
    let b = wait();
    assert!((a == first && b == second) || (a == second && b == first));
}

fn test_parallel_sleep() {
    let start = diagnostic(b"ticks\0");
    let slow = fork();
    if slow == 0 {
        sleep_checked(30);
        exit(30);
    }
    let fast = fork();
    if fast == 0 {
        sleep_checked(12);
        exit(12);
    }
    check_reaped_pair((slow, 30), (fast, 12));
    assert!(diagnostic(b"ticks\0") - start >= 30);
    assert_eq!(syscall(SYS_SLEEP, 0), 0);
    assert_eq!(syscall(SYS_SLEEP, usize::MAX), -1);
}

fn test_reparent() {
    let intermediate = fork();
    if intermediate == 0 {
        if fork() == 0 {
            sleep_checked(8);
            exit(320);
        }
        exit(321);
    }

    let a = wait();
    let b = wait();
    let orphan = if a == (intermediate, 321) {
        b
    } else {
        assert_eq!(b, (intermediate, 321));
        a
    };
    assert_eq!(orphan.1, 320);
    assert_ne!(orphan.0, intermediate);

    let discard_code = fork();
    if discard_code == 0 {
        exit(345);
    }
    assert_eq!(syscall(SYS_WAIT, 0), discard_code);
    assert_eq!(syscall(SYS_WAIT, 0), -1);
}

#[unsafe(link_section = ".text.entry")]
#[unsafe(no_mangle)]
pub extern "C" fn _start() -> ! {
    assert_eq!(pid(), 1);
    assert_eq!(print_str(b"proczero: hello world!\0"), 0);
    assert_eq!(syscall(SYS_PRINT_INT, (-17i32) as usize), 0);
    assert_eq!(syscall(SYS_PRINT_STR, 1), -1);
    assert_eq!(syscall(SYS_EXIT, 0), -1);

    let initial = syscall(SYS_BRK, 0);
    assert!(initial > 0);
    let heap_top = initial as usize + PAGE_SIZE;
    assert_eq!(syscall(SYS_BRK, heap_top), heap_top as isize);
    let heap = ((initial as usize + PAGE_SIZE - 1) & !(PAGE_SIZE - 1)) as *mut u8;
    let address = call(SYS_MMAP, 0, PAGE_SIZE);
    assert!(address > 0);
    let mapped = address as *mut u8;
    let second_region = address as usize + 2 * PAGE_SIZE;
    assert_eq!(
        call(SYS_MMAP, second_region, PAGE_SIZE),
        second_region as isize
    );
    let mut stack_value = 0x34u8;
    let stack = &mut stack_value as *mut u8;

    unsafe {
        heap.write_volatile(0x12);
        mapped.write_volatile(0x56);
    }
    assert_eq!(diagnostic(b"baseline\0"), 0);
    // 内核仅留一个空闲节点。复制第二个区间时 fork 必须失败并回滚。
    assert_eq!(diagnostic(b"fork rollback\0"), 0);

    // 父、子各执行第二次 fork，共四个实际执行流。
    let first = fork();
    let before_second = pid();
    assert_eq!(before_second == 1, first > 0);
    let second = fork();
    let current = pid();
    if second == 0 {
        assert_ne!(current, before_second);
    } else {
        assert_eq!(current, before_second);
        assert_ne!(second, current);
    }

    unsafe {
        assert_eq!(stack.read_volatile(), 0x34);
        assert_eq!(heap.read_volatile(), 0x12);
        assert_eq!(mapped.read_volatile(), 0x56);
    }

    assert_eq!(diagnostic(b"lock probe\0"), 0);
    preemption_probe();
    if current != 1 {
        unsafe {
            stack.write_volatile(0xa1);
            heap.write_volatile(0xb2);
            mapped.write_volatile(0xc3);
            assert_eq!(stack.read_volatile(), 0xa1);
            assert_eq!(heap.read_volatile(), 0xb2);
            assert_eq!(mapped.read_volatile(), 0xc3);
        }
        if second > 0 {
            assert_eq!(wait(), (second, 1234));
        }
        exit(1234);
    }

    // 坏地址不得回收已退出的孩子，换成合法地址后仍能成功等待。
    assert_eq!(syscall(SYS_WAIT, 1), -1);
    check_reaped_pair((first, 1234), (second, 1234));
    unsafe {
        assert_eq!(stack.read_volatile(), 0x34);
        assert_eq!(heap.read_volatile(), 0x12);
        assert_eq!(mapped.read_volatile(), 0x56);
    }

    assert_eq!(
        print_str(b"proczero: fork returns and memory isolation verified\0"),
        0
    );
    test_parallel_sleep();
    assert_eq!(
        print_str(b"proczero: 30-tick and 12-tick sleepers completed\0"),
        0
    );
    test_reparent();
    assert_eq!(print_str(b"proczero: orphan adopted and reaped\0"), 0);
    assert_eq!(diagnostic(b"complete\0"), 0);
    disk_tests::run();
    assert_eq!(syscall(SYS_LAB8_TEST, 0), 0);
    loop {
        core::hint::spin_loop();
    }
}

#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    let _ = print_str(b"lab-6 user assertions: FAIL\0");
    if let Some(location) = info.location() {
        let _ = syscall(SYS_PRINT_INT, location.line() as usize);
    }
    loop {
        core::hint::spin_loop();
    }
}
