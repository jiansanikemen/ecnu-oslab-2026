use core::cell::UnsafeCell;

use crate::{process_table, scheduler, sleep_lock::SleepLock, user_access, virtio::VirtioBlock};
use lab7_disk::buffer::{BufferHandle, N_BUFFER};
use lab7_disk::file::FileLayer;
use lab7_disk::fs::FileSystem;
use lab7_disk::layout::BLOCK_SIZE;

pub const SYS_ALLOC_BLOCK: usize = 14;
const SYS_FREE_BLOCK: usize = 15;
const SYS_ALLOC_INODE: usize = 16;
const SYS_FREE_INODE: usize = 17;
const SYS_SHOW_BITMAP: usize = 18;
const SYS_GET_BLOCK: usize = 19;
const SYS_READ_BLOCK: usize = 20;
const SYS_WRITE_BLOCK: usize = 21;
const SYS_PUT_BLOCK: usize = 22;
const SYS_SHOW_BUFFER: usize = 23;
pub const SYS_FLUSH_BUFFER: usize = 24;

#[derive(Clone, Copy)]
struct UserRef {
    handle: BufferHandle,
    refs: usize,
}

impl UserRef {
    const EMPTY: Self = Self { handle: 0, refs: 0 };
}

struct DiskState {
    files: FileLayer<VirtioBlock>,
    refs: [[UserRef; N_BUFFER]; process_table::NPROC],
}

struct GlobalDisk(UnsafeCell<Option<DiskState>>);

// 根进程启动前只有 hart 0 写入，随后访问由磁盘睡眠锁串行化。
unsafe impl Sync for GlobalDisk {}
static DISK: GlobalDisk = GlobalDisk(UnsafeCell::new(None));
static DISK_LOCK: SleepLock = SleepLock::new();

#[inline(never)]
pub fn init(device: VirtioBlock) {
    let mut fs = FileSystem::open(device).expect("invalid Lab 7 superblock");
    let sb = fs.superblock();
    println!(
        "lab-7 layout: magic={:#010x} blocks={} inodes={} data_start={}",
        sb.magic_num, sb.total_blocks, sb.total_inodes, sb.data_firstblock,
    );

    boot_fs_test(&mut fs);
    unsafe {
        let slot = &mut *DISK.0.get();
        assert!(slot.is_none());
        *slot = Some(DiskState {
            files: FileLayer::new(fs),
            refs: [[UserRef::EMPTY; N_BUFFER]; process_table::NPROC],
        });
    }
}

#[inline(never)]
fn boot_fs_test(fs: &mut FileSystem<VirtioBlock>) {
    let inodes_before = fs.count_allocated(false).expect("cannot read inode bitmap");
    let blocks_before = fs.count_allocated(true).expect("cannot read data bitmap");
    let inode = fs.alloc_inode().expect("cannot allocate test inode");
    let block = fs.alloc_block().expect("cannot allocate test block");
    fs.evict_idle(N_BUFFER);
    assert_eq!(fs.count_allocated(false), Ok(inodes_before + 1));
    assert_eq!(fs.count_allocated(true), Ok(blocks_before + 1));

    let handle = fs.get_block(block).expect("cannot get test block");
    let original = *fs
        .block_data(handle)
        .expect("cannot read cached test block");
    let mut changed = original;
    for byte in &mut changed {
        *byte ^= 0x5a;
    }
    fs.write_block(handle, &changed)
        .expect("cannot write cached test block");
    fs.put_block(handle).expect("cannot release test buffer");
    assert!(fs.evict_idle(N_BUFFER) > 0);
    let reread = fs
        .get_block(block)
        .expect("cannot reload test block from device");
    let matches = fs.block_data(reread) == Ok(&changed);
    fs.write_block(reread, &original)
        .expect("cannot restore cached test block");
    fs.put_block(reread)
        .expect("cannot release restorable test buffer");
    assert!(matches, "written block did not survive cache eviction");
    println!("lab-7 buffer read-write test: PASS");

    fs.free_inode(inode).expect("cannot free test inode");
    fs.free_block(block).expect("cannot free test block");
    fs.evict_idle(N_BUFFER);
    assert_eq!(fs.count_allocated(false), Ok(inodes_before));
    assert_eq!(fs.count_allocated(true), Ok(blocks_before));
    println!("lab-7 bitmap test: PASS");
}

fn with_disk<R>(f: impl FnOnce(&mut DiskState) -> R) -> R {
    DISK_LOCK.acquire();
    let result = f(unsafe { (&mut *DISK.0.get()).as_mut().expect("disk not initialized") });
    DISK_LOCK.release();
    result
}

pub fn release_current_handles() {
    let slot = scheduler::current_slot().expect("disk cleanup without a process");
    with_disk(|disk| {
        for entry in &mut disk.refs[slot] {
            while entry.refs != 0 {
                disk.files
                    .blocks()
                    .put_block(entry.handle)
                    .expect("invalid process buffer reference");
                entry.refs -= 1;
            }
            *entry = UserRef::EMPTY;
        }
    });
}

pub fn dispatch(number: usize, a0: usize, a1: usize) -> isize {
    let slot = scheduler::current_slot().expect("disk syscall without a process");
    let result =
        with_disk(|disk| dispatch_inner(disk.files.blocks(), &mut disk.refs[slot], number, a0, a1));
    result.map_or(-1, |value| value as isize)
}

pub fn test_files() -> isize {
    if process_table::current_pid() != 1 {
        return -1;
    }
    with_disk(|disk| match crate::lab8_test::run(&mut disk.files) {
        Ok(()) => 0,
        Err(error) => {
            println!("lab-8 test: FAIL in {}: {:?}", error.0, error.1);
            -1
        }
    })
}

fn owned_handle(refs: &[UserRef], raw: usize) -> Result<usize, ()> {
    refs.iter()
        .position(|entry| entry.handle == raw && entry.refs != 0)
        .ok_or(())
}

fn dispatch_inner(
    fs: &mut FileSystem<VirtioBlock>,
    refs: &mut [UserRef; N_BUFFER],
    number: usize,
    a0: usize,
    a1: usize,
) -> Result<usize, ()> {
    let id = || u32::try_from(a0).map_err(|_| ());
    match number {
        SYS_ALLOC_BLOCK => fs.alloc_block().map(|block| block as usize).map_err(|_| ()),
        SYS_FREE_BLOCK => fs.free_block(id()?).map(|()| 0).map_err(|_| ()),
        SYS_ALLOC_INODE => fs.alloc_inode().map(|inode| inode as usize).map_err(|_| ()),
        SYS_FREE_INODE => fs.free_inode(id()?).map(|()| 0).map_err(|_| ()),
        SYS_SHOW_BITMAP if a0 <= 1 => fs
            .count_allocated(a0 == 0)
            .map(|count| count as usize)
            .map_err(|_| ()),
        SYS_GET_BLOCK => {
            let handle = fs.get_block(id()?).map_err(|_| ())?;
            let index = owned_handle(refs, handle)
                .ok()
                .or_else(|| refs.iter().position(|entry| entry.refs == 0));
            if let Some(index) = index {
                if let Some(count) = refs[index].refs.checked_add(1) {
                    refs[index] = UserRef {
                        handle,
                        refs: count,
                    };
                    return Ok(handle);
                }
            }
            fs.put_block(handle)
                .expect("cannot rollback buffer reference");
            Err(())
        }
        SYS_READ_BLOCK => {
            owned_handle(refs, a0)?;
            user_access::copy_to_user(a1, fs.block_data(a0).map_err(|_| ())?).map_err(|_| ())?;
            Ok(0)
        }
        SYS_WRITE_BLOCK => {
            owned_handle(refs, a0)?;
            let mut data = [0; BLOCK_SIZE];
            user_access::copy_from_user(a1, &mut data).map_err(|_| ())?;
            fs.write_block(a0, &data).map_err(|_| ())?;
            Ok(0)
        }
        SYS_PUT_BLOCK => {
            let index = owned_handle(refs, a0)?;
            fs.put_block(a0).map_err(|_| ())?;
            refs[index].refs -= 1;
            if refs[index].refs == 0 {
                refs[index] = UserRef::EMPTY;
            }
            Ok(0)
        }
        SYS_SHOW_BUFFER => {
            let (active, inactive) = fs.buffer_counts();
            Ok((active << 16) | inactive)
        }
        SYS_FLUSH_BUFFER => Ok(fs.evict_idle(a0)),
        _ => Err(()),
    }
}
