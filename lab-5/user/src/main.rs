#![no_std]
#![no_main]

use core::{arch::asm, panic::PanicInfo};

const SYS_COPYOUT: usize = 1;
const SYS_COPYIN: usize = 2;
const SYS_COPYINSTR: usize = 3;
const SYS_BRK: usize = 4;
const SYS_MMAP: usize = 5;
const SYS_MUNMAP: usize = 6;
static mut COPY_DATA_PROBE: u8 = 0x31;

#[inline(never)]
fn syscall(number: usize, arg0: usize, arg1: usize) -> isize {
    let mut result = arg0;
    unsafe {
        asm!("ecall", inlateout("a0") result, in("a1") arg1, in("a7") number);
    }
    result as isize
}

#[unsafe(link_section = ".text.entry")]
#[unsafe(no_mangle)]
pub extern "C" fn _start() -> ! {
    let mut words = [0u32; 5];
    let address = words.as_mut_ptr() as usize;

    assert_eq!(syscall(SYS_COPYOUT, address, 0), 0);
    assert_eq!(words, [1, 2, 3, 4, 5]);
    assert_eq!(syscall(SYS_COPYIN, address, words.len()), 0);

    // 检查空地址、不可写的代码页和未知编号。
    assert_eq!(syscall(SYS_COPYOUT, 0, 0), -1);
    assert_eq!(syscall(SYS_COPYOUT, _start as *const () as usize, 0), -1);
    assert_eq!(syscall(usize::MAX, 0, 0), -1);

    let unterminated = [b'x'; 64];
    assert_eq!(
        syscall(SYS_COPYINSTR, unterminated.as_ptr() as usize, 0),
        -1,
    );

    // 放在最后。看到 hello, world 表示前面的断言都已执行完。
    let message = b"hello, world\0";
    assert_eq!(syscall(SYS_COPYINSTR, message.as_ptr() as usize, 0), 0);

    test_brk();

    test_stack_growth();

    test_mmap();

    // 保留一个 mmap 区间和可写 ELF 数据，供内核检查副本隔离。
    let retained = syscall(SYS_MMAP, 0, 4096);
    assert!(retained > 0);
    unsafe {
        let mapped = retained as *mut u8;
        mapped.write_volatile(0x6d);
        assert_eq!(mapped.read_volatile(), 0x6d);
        let data = core::ptr::addr_of_mut!(COPY_DATA_PROBE);
        data.write_volatile(0x72);
        assert_eq!(data.read_volatile(), 0x72);
    }
    let done = b"lab5: user tests complete\0";
    assert_eq!(syscall(SYS_COPYINSTR, done.as_ptr() as usize, 0), 0);

    loop {
        core::hint::spin_loop();
    }
}

fn test_brk() {
    const PAGE_SIZE: usize = 4096;
    const MMAP_BEGIN: usize = 0x1000_0000;

    let initial = syscall(SYS_BRK, 0, 0);
    assert!(initial > 0);
    let base = initial as usize;
    let first_page = (base + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);

    // 增长 9 页，并实际写入第 9 页。
    let grown = base + 9 * PAGE_SIZE;
    assert_eq!(syscall(SYS_BRK, grown, 0), grown as isize);
    let ninth = first_page + 8 * PAGE_SIZE;
    let byte = ninth as *mut u8;
    unsafe {
        assert_eq!(byte.read_volatile(), 0);
        byte.write_volatile(0x5a);
    }

    // 重复设置同一堆顶，原数据应保留。
    assert_eq!(syscall(SYS_BRK, grown, 0), grown as isize);
    assert_eq!(unsafe { byte.read_volatile() }, 0x5a);

    // 20 字节数组的前 8 字节在第一页，后 12 字节在第二页。
    let cross = first_page + PAGE_SIZE - 8;
    assert_eq!(syscall(SYS_COPYOUT, cross, 0), 0);
    for (index, expected) in [1u32, 2, 3, 4, 5].into_iter().enumerate() {
        let word = (cross + index * 4) as *const u32;
        assert_eq!(unsafe { word.read_volatile() }, expected);
    }
    assert_eq!(syscall(SYS_COPYIN, cross, 5), 0);

    // 缩掉 5 页，通过 copyin 验证第 9 页已不可访问。
    let shrunk = base + 4 * PAGE_SIZE;
    assert_eq!(syscall(SYS_BRK, shrunk, 0), shrunk as isize);
    assert_eq!(syscall(SYS_COPYIN, ninth, 1), -1);

    // 目标跨入已解除映射的页，copyout 失败时必须保留前一页的字节。
    let last_byte = (first_page + 4 * PAGE_SIZE - 1) as *mut u8;
    unsafe { last_byte.write_volatile(0xa5) };
    assert_eq!(syscall(SYS_COPYOUT, last_byte as usize, 0), -1);
    assert_eq!(unsafe { last_byte.read_volatile() }, 0xa5);

    // 两次越界请求都应失败，查询仍返回缩小后的堆顶。
    assert_eq!(syscall(SYS_BRK, base - 1, 0), -1);
    assert_eq!(syscall(SYS_BRK, MMAP_BEGIN + 1, 0), -1);
    assert_eq!(syscall(SYS_BRK, 0, 0), shrunk as isize);

    let done = b"brk and cross-page copy checks completed\0";
    assert_eq!(syscall(SYS_COPYINSTR, done.as_ptr() as usize, 0), 0);
}

#[inline(never)]
fn test_stack_growth() {
    const PAGE_SIZE: usize = 4096;

    let sp: usize;
    unsafe {
        asm!("mv {}, sp", out(reg) sp);
    }

    let probe = sp - 4 * PAGE_SIZE;

    // 先确认这个地址尚未映射。内核的 copyin 失败会返回 -1。
    assert_eq!(syscall(SYS_COPYIN, probe, 1), -1);

    // sb 触发真实的 store page fault；修复后重试，再由 lbu 读回。
    let read_back: usize;
    unsafe {
        asm!(
            "sb {value}, 0({address})",
            "lbu {result}, 0({address})",
            address = in(reg) probe,
            value = in(reg) 0x5ausize,
            result = lateout(reg) read_back,
        );
    }
    assert_eq!(read_back, 0x5a);

    // 检查中间的一页也已经建立映射。
    assert_eq!(syscall(SYS_COPYOUT, probe + 2 * PAGE_SIZE, 0), 0);

    let done = b"stack fault retried and value verified\0";
    assert_eq!(syscall(SYS_COPYINSTR, done.as_ptr() as usize, 0), 0);
}

fn test_mmap() {
    const PAGE_SIZE: usize = 4096;
    const MMAP_BEGIN: usize = 0x1000_0000;
    const MMAP_END: usize = 0x2000_0000;

    assert_eq!(syscall(SYS_MMAP, 0, 0), -1);
    assert_eq!(syscall(SYS_MMAP, 0, usize::MAX), -1);
    assert_eq!(syscall(SYS_MMAP, MMAP_BEGIN + 1, PAGE_SIZE), -1);
    assert_eq!(syscall(SYS_MMAP, MMAP_END - PAGE_SIZE, PAGE_SIZE + 1), -1);

    // 向上取整后，第二页应能读写。munmap 使用相同的长度规则。
    let base = syscall(SYS_MMAP, 0, PAGE_SIZE + 1);
    assert_eq!(base, MMAP_BEGIN as isize);
    let base = base as usize;
    let middle = base + PAGE_SIZE;
    let tail = base + 2 * PAGE_SIZE;
    let second = middle as *mut u8;
    unsafe {
        assert_eq!(second.read_volatile(), 0);
        second.write_volatile(0x5a);
        assert_eq!(second.read_volatile(), 0x5a);
    }
    assert_eq!(syscall(SYS_MUNMAP, base, PAGE_SIZE + 1), 0);
    assert_eq!(syscall(SYS_COPYIN, middle, 1), -1);

    // 拆分区间后，两端数据应保留，横跨空洞的解除请求应失败。
    assert_eq!(syscall(SYS_MMAP, 0, 3 * PAGE_SIZE), base as isize);
    let first_byte = base as *mut u8;
    let last_byte = tail as *mut u8;
    unsafe {
        first_byte.write_volatile(0x12);
        last_byte.write_volatile(0x34);
    }
    assert_eq!(syscall(SYS_MMAP, middle, PAGE_SIZE), -1);
    assert_eq!(syscall(SYS_MUNMAP, middle, PAGE_SIZE), 0);
    assert_eq!(syscall(SYS_MUNMAP, middle, PAGE_SIZE), -1);
    assert_eq!(syscall(SYS_MUNMAP, base, 3 * PAGE_SIZE), -1);
    assert_eq!(syscall(SYS_COPYIN, middle, 1), -1);
    unsafe {
        assert_eq!(first_byte.read_volatile(), 0x12);
        assert_eq!(last_byte.read_volatile(), 0x34);
    }
    assert_eq!(syscall(SYS_MUNMAP, base, PAGE_SIZE), 0);
    assert_eq!(syscall(SYS_MUNMAP, tail, PAGE_SIZE), 0);

    // 先固定映射两端，再由自动选址填中间，合并前驱和后继。
    assert_eq!(syscall(SYS_MMAP, tail, PAGE_SIZE), tail as isize);
    assert_eq!(syscall(SYS_MMAP, base, PAGE_SIZE), base as isize);
    assert_eq!(syscall(SYS_MMAP, 0, PAGE_SIZE), middle as isize);
    assert_eq!(syscall(SYS_MUNMAP, base, 3 * PAGE_SIZE), 0);

    // 同一节点依次删除前缀、后缀与剩余部分。
    assert_eq!(syscall(SYS_MMAP, base, 3 * PAGE_SIZE), base as isize);
    assert_eq!(syscall(SYS_MUNMAP, base, PAGE_SIZE), 0);
    assert_eq!(syscall(SYS_MUNMAP, tail, PAGE_SIZE), 0);
    assert_eq!(syscall(SYS_COPYOUT, middle, 0), 0);
    assert_eq!(syscall(SYS_COPYIN, base, 1), -1);
    assert_eq!(syscall(SYS_COPYIN, tail, 1), -1);
    assert_eq!(syscall(SYS_MUNMAP, middle, PAGE_SIZE), 0);

    // 让相邻虚拟页的分配中间隔着另一块映射，再验证跨页复制。
    let other = base + 16 * PAGE_SIZE;
    assert_eq!(syscall(SYS_MMAP, base, PAGE_SIZE), base as isize);
    assert_eq!(syscall(SYS_MMAP, other, PAGE_SIZE), other as isize);
    assert_eq!(syscall(SYS_MMAP, middle, PAGE_SIZE), middle as isize);
    let cross = middle - 8;
    assert_eq!(syscall(SYS_COPYOUT, cross, 0), 0);
    for (index, expected) in [1u32, 2, 3, 4, 5].into_iter().enumerate() {
        let word = (cross + index * 4) as *const u32;
        assert_eq!(unsafe { word.read_volatile() }, expected);
    }
    assert_eq!(syscall(SYS_COPYIN, cross, 5), 0);
    assert_eq!(syscall(SYS_MUNMAP, base, 2 * PAGE_SIZE), 0);
    assert_eq!(syscall(SYS_MUNMAP, other, PAGE_SIZE), 0);
}

#[panic_handler]
fn panic(_info: &PanicInfo<'_>) -> ! {
    loop {
        core::hint::spin_loop();
    }
}
