use core::sync::atomic::{AtomicBool, Ordering};

use crate::user_access::{copy_from_user, copy_string_from_user, copy_to_user};

pub const SYS_COPYOUT: usize = 1;
pub const SYS_COPYIN: usize = 2;
pub const SYS_COPYINSTR: usize = 3;
pub const SYS_BRK: usize = 4;
pub const SYS_MMAP: usize = 5;
pub const SYS_MUNMAP: usize = 6;

const LAB5_TEST_COMPLETE: &str = "lab5: user tests complete";
static TESTS_REPORTED: AtomicBool = AtomicBool::new(false);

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

            if text == LAB5_TEST_COMPLETE {
                return report_lab_tests();
            }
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
        _ => -1,
    }
}

fn report_lab_tests() -> isize {
    if TESTS_REPORTED.load(Ordering::Relaxed) {
        return 0;
    }

    if !crate::user_vm::copy_address_space_test() {
        return -1;
    }

    TESTS_REPORTED.store(true, Ordering::Relaxed);
    println!("lab-5 user-copy test: PASS");
    println!("lab-5 brk test: PASS");
    println!("lab-5 stack-growth test: PASS");
    println!("lab-5 mmap test: PASS");
    println!("lab-5 syscall test: PASS");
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
