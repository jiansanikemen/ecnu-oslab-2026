// 根进程完成 Lab 6 回归后，在真实磁盘上运行这些测试。
use super::{call, print_str, syscall};

const SYS_ALLOC_BLOCK: usize = 14;
const SYS_FREE_BLOCK: usize = 15;
const SYS_ALLOC_INODE: usize = 16;
const SYS_FREE_INODE: usize = 17;
const SYS_SHOW_BITMAP: usize = 18;
const SYS_GET_BLOCK: usize = 19;
const SYS_READ_BLOCK: usize = 20;
const SYS_WRITE_BLOCK: usize = 21;
const SYS_PUT_BLOCK: usize = 22;
const SYS_SHOW_BUFFER: usize = 23;
const SYS_FLUSH_BUFFER: usize = 24;
const SYS_FORK: usize = 10;
const SYS_WAIT: usize = 11;
const SYS_EXIT: usize = 12;

#[track_caller]
fn check(condition: bool) {
    assert!(condition);
}

#[inline(never)]
pub(super) fn run() {
    let blocks_before = syscall(SYS_SHOW_BITMAP, 0);
    let inodes_before = syscall(SYS_SHOW_BITMAP, 1);
    check(blocks_before >= 3 && inodes_before >= 3);
    check(syscall(SYS_GET_BLOCK, usize::MAX) == -1);
    check(syscall(SYS_SHOW_BITMAP, 2) == -1);
    let block = syscall(SYS_ALLOC_BLOCK, 0);
    let inode = syscall(SYS_ALLOC_INODE, 0);
    check(block > 0 && inode >= 0);
    check(syscall(SYS_SHOW_BITMAP, 0) == blocks_before + 1);
    check(syscall(SYS_SHOW_BITMAP, 1) == inodes_before + 1);
    assert_eq!(print_str(b"lab-7 bitmap allocation test: PASS\0"), 0);

    let handle = syscall(SYS_GET_BLOCK, block as usize);
    check(handle > 0);
    check(call(SYS_READ_BLOCK, handle as usize, 0) == -1);
    check(call(SYS_WRITE_BLOCK, handle as usize, 0) == -1);
    let mut written = [0u8; 4096];
    written[0..8].copy_from_slice(b"LAB7DATA");
    check(call(SYS_WRITE_BLOCK, handle as usize, written.as_ptr() as usize) == 0);
    check(syscall(SYS_PUT_BLOCK, handle as usize) == 0);
    check(syscall(SYS_FLUSH_BUFFER, 8) > 0);
    let handle = syscall(SYS_GET_BLOCK, block as usize);
    check(handle > 0);
    let mut read = [0u8; 4096];
    check(call(SYS_READ_BLOCK, handle as usize, read.as_mut_ptr() as usize) == 0);
    check(read == written);
    check(syscall(SYS_PUT_BLOCK, handle as usize) == 0);
    assert_eq!(print_str(b"lab-7 persistent read-write test: PASS\0"), 0);

    let h1 = syscall(SYS_GET_BLOCK, block as usize);
    let h2 = syscall(SYS_GET_BLOCK, block as usize);
    check(h1 > 0 && h1 == h2);
    let counts = syscall(SYS_SHOW_BUFFER, 0) as usize;
    check((counts >> 16) >= 1);
    check(syscall(SYS_PUT_BLOCK, h1 as usize) == 0);
    check(syscall(SYS_PUT_BLOCK, h2 as usize) == 0);
    assert_eq!(print_str(b"lab-7 buffer cache test: PASS\0"), 0);

    check(syscall(SYS_FREE_INODE, inode as usize) == 0);
    check(syscall(SYS_FREE_BLOCK, block as usize) == 0);
    check(syscall(SYS_FREE_INODE, inode as usize) == -1);
    check(syscall(SYS_FREE_BLOCK, block as usize) == -1);
    check(syscall(SYS_SHOW_BITMAP, 0) == blocks_before);
    check(syscall(SYS_SHOW_BITMAP, 1) == inodes_before);
    test_shared_cache(blocks_before);
    assert_eq!(print_str(b"lab-7 user syscall test: PASS\0"), 0);
}

fn test_shared_cache(blocks_before: isize) {
    let original = syscall(SYS_GET_BLOCK, 0);
    check(original > 0);
    let child = syscall(SYS_FORK, 0);
    check(child >= 0);
    let mut superblock = [0_u8; 4096];
    if child == 0 {
        // fork 复制地址空间，但不继承正在使用的磁盘缓冲引用。
        check(
            call(
                SYS_READ_BLOCK,
                original as usize,
                superblock.as_mut_ptr() as usize,
            ) == -1,
        );
        let borrowed = syscall(SYS_GET_BLOCK, 0);
        check(borrowed == original);
        check(
            call(
                SYS_READ_BLOCK,
                borrowed as usize,
                superblock.as_mut_ptr() as usize,
            ) == 0,
        );
        assert_eq!(&superblock[..4], &0x1234_1234_u32.to_le_bytes());
        let block = syscall(SYS_ALLOC_BLOCK, 0);
        check(block > 0);
        check(syscall(SYS_GET_BLOCK, block as usize) > 0);
        // 留下两份引用，验证进程退出时自动归还。
        let _ = syscall(SYS_EXIT, block as usize);
        panic!("disk test child exit returned");
    }

    let own_block = syscall(SYS_ALLOC_BLOCK, 0);
    check(own_block > 0);
    let mut child_block = 0_i32;
    check(syscall(SYS_WAIT, (&mut child_block as *mut i32) as usize) == child);
    check(child_block > 0 && child_block as isize != own_block);
    check(syscall(SYS_SHOW_BUFFER, 0) >> 16 == 1);
    check(
        call(
            SYS_READ_BLOCK,
            original as usize,
            superblock.as_mut_ptr() as usize,
        ) == 0,
    );
    assert_eq!(&superblock[..4], &0x1234_1234_u32.to_le_bytes());
    check(
        call(
            SYS_WRITE_BLOCK,
            original as usize,
            superblock.as_ptr() as usize,
        ) == -1,
    );
    check(syscall(SYS_PUT_BLOCK, original as usize) == 0);
    check(syscall(SYS_PUT_BLOCK, original as usize) == -1);
    check(syscall(SYS_FREE_BLOCK, own_block as usize) == 0);
    check(syscall(SYS_FREE_BLOCK, child_block as usize) == 0);
    check(syscall(SYS_SHOW_BITMAP, 0) == blocks_before);
    assert_eq!(print_str(b"lab-7 shared cache test: PASS\0"), 0);
}
