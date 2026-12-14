use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::mm::{free_frame_count, PAGE_SIZE};
use crate::process::{self, UserProcess};
use crate::sync::SpinLock;
use crate::user_vm::{MMAP_BEGIN, MMAP_END};

pub const N_MMAP: usize = 256;

#[derive(Copy, Clone)]
pub struct MmapRegion {
    pub start: usize,
    pub pages: usize,
    pub next: Option<usize>,
}

#[derive(Copy, Clone)]
struct Node {
    region: MmapRegion,
    in_use: bool,
}

const EMPTY_REGION: MmapRegion = MmapRegion {
    start: 0,
    pages: 0,
    next: None,
};

const EMPTY_NODE: Node = Node {
    region: EMPTY_REGION,
    in_use: false,
};

struct Pool {
    nodes: [Node; N_MMAP],
    free_head: Option<usize>,
}

struct LockedPool {
    lock: SpinLock,
    inner: UnsafeCell<Pool>,
}

// SAFETY: 只通过 with_pool 访问 inner，且引用不会离开锁的作用域。
unsafe impl Sync for LockedPool {}

static POOL: LockedPool = LockedPool {
    lock: SpinLock::new(),
    inner: UnsafeCell::new(Pool {
        nodes: [EMPTY_NODE; N_MMAP],
        free_head: None,
    }),
};

fn with_pool<R>(f: impl FnOnce(&mut Pool) -> R) -> R {
    let _guard = POOL.lock.lock();
    f(unsafe { &mut *POOL.inner.get() })
}

// 由 hart 0 在发布 STARTED 前调用一次。
pub fn init() {
    with_pool(|pool| {
        for (index, node) in pool.nodes.iter_mut().enumerate() {
            *node = EMPTY_NODE;
            node.region.next = (index + 1 < N_MMAP).then_some(index + 1);
        }

        pool.free_head = Some(0);
    });
}

fn alloc_node() -> Option<usize> {
    with_pool(|pool| {
        let index = pool.free_head?;
        let node = pool.nodes.get_mut(index)?;

        if node.in_use {
            return None;
        }

        pool.free_head = node.region.next;
        node.region = EMPTY_REGION;
        node.in_use = true;

        Some(index)
    })
}

fn free_node(index: usize) -> Result<(), &'static str> {
    with_pool(|pool| {
        let node = pool.nodes.get_mut(index).ok_or("invalid mmap node index")?;

        if !node.in_use {
            return Err("mmap node is already free");
        }

        node.region = EMPTY_REGION;
        node.region.next = pool.free_head;
        node.in_use = false;
        pool.free_head = Some(index);

        Ok(())
    })
}

pub(crate) fn free_node_count() -> Option<usize> {
    with_pool(|pool| {
        let mut count = 0;
        let mut current = pool.free_head;

        while let Some(index) = current {
            let node = pool.nodes.get(index)?;

            if node.in_use || count == N_MMAP {
                return None;
            }

            count += 1;
            current = node.region.next;
        }

        Some(count)
    })
}

static ALLOC_DONE: AtomicUsize = AtomicUsize::new(0);
static FREE_DONE: AtomicUsize = AtomicUsize::new(0);
static TEST_FAILED: AtomicBool = AtomicBool::new(false);
static SEEN: [AtomicBool; N_MMAP] = [const { AtomicBool::new(false) }; N_MMAP];

fn wait_for_both(arrived: &AtomicUsize) {
    arrived.fetch_add(1, Ordering::AcqRel);
    while arrived.load(Ordering::Acquire) < 2 {
        core::hint::spin_loop();
    }
}

// 每个 hart 启动时各调用一次。
pub fn pool_self_test() -> bool {
    let mut held = [None; N_MMAP / 2];

    for slot in &mut held {
        if let Some(index) = alloc_node() {
            if SEEN[index].swap(true, Ordering::AcqRel) {
                TEST_FAILED.store(true, Ordering::Release);
            }
            *slot = Some(index);
        } else {
            TEST_FAILED.store(true, Ordering::Release);
        }
    }

    // 等两个 hart 同时持有各自申请的节点，再开始归还。
    wait_for_both(&ALLOC_DONE);

    for index in held.into_iter().flatten() {
        if free_node(index).is_err() {
            TEST_FAILED.store(true, Ordering::Release);
        }
    }

    wait_for_both(&FREE_DONE);

    if crate::arch::hart_id() != 0 {
        return true;
    }

    let all_seen = SEEN.iter().all(|seen| seen.load(Ordering::Acquire));
    let reclaimed = free_node_count() == Some(N_MMAP);
    let rejects_double_free = free_node(0).is_err();
    let rejects_bad_index = free_node(N_MMAP).is_err();
    let ok = !TEST_FAILED.load(Ordering::Acquire)
        && all_seen
        && reclaimed
        && rejects_double_free
        && rejects_bad_index;

    if ok {
        println!("lab-5 mmap-pool test: PASS");
    } else {
        println!("lab-5 mmap-pool test: FAIL");
    }

    ok
}

impl MmapRegion {
    fn end(self) -> usize {
        self.start + self.pages * PAGE_SIZE
    }
}

pub(crate) struct RegionList {
    head: Option<usize>,
}

impl RegionList {
    pub(crate) const fn new() -> Self {
        Self { head: None }
    }

    pub(crate) fn try_copy(&self) -> Result<Self, &'static str> {
        let mut copy = Self::new();
        let mut previous = None;
        let mut current = self.head;

        while let Some(index) = current {
            let region = read_region(index);
            let new = alloc_node().ok_or("mmap node pool is full")?;
            write_region(
                new,
                MmapRegion {
                    next: None,
                    ..region
                },
            );
            copy.link_after(previous, Some(new));
            previous = Some(new);
            current = region.next;
        }

        Ok(copy)
    }

    pub(crate) fn check_copy(&self, copy: &Self) -> bool {
        let (mut original, mut duplicate) = (self.head, copy.head);
        while let (Some(left), Some(right)) = (original, duplicate) {
            let (a, b) = (read_region(left), read_region(right));
            if left == right || a.start != b.start || a.pages != b.pages {
                return false;
            }
            original = a.next;
            duplicate = b.next;
        }
        original.is_none() && duplicate.is_none()
    }

    fn link_after(&mut self, previous: Option<usize>, next: Option<usize>) {
        if let Some(index) = previous {
            let mut region = read_region(index);
            region.next = next;
            write_region(index, region);
        } else {
            self.head = next;
        }
    }
}

impl Drop for RegionList {
    fn drop(&mut self) {
        while let Some(index) = self.head {
            self.head = read_region(index).next;
            release_node(index);
        }
    }
}

fn read_region(index: usize) -> MmapRegion {
    with_pool(|pool| {
        let node = &pool.nodes[index];
        assert!(node.in_use);
        node.region
    })
}

fn write_region(index: usize, region: MmapRegion) {
    with_pool(|pool| {
        let node = &mut pool.nodes[index];
        assert!(node.in_use);
        node.region = region;
    });
}

fn release_node(index: usize) {
    free_node(index).expect("invalid allocated mmap node");
}

// 仅由无子进程的根进程自检调用，临时限制 fork 能使用的节点数。
pub(crate) fn with_one_free_node<R>(f: impl FnOnce() -> R) -> Result<R, &'static str> {
    let free = free_node_count().ok_or("invalid mmap pool")?;
    if free == 0 {
        return Err("no free mmap nodes for rollback test");
    }

    let mut reserved = RegionList::new();
    for _ in 1..free {
        let index = alloc_node().ok_or("cannot reserve mmap test node")?;
        write_region(
            index,
            MmapRegion {
                next: reserved.head,
                ..EMPTY_REGION
            },
        );
        reserved.head = Some(index);
    }
    let result = f();
    if free_node_count() != Some(1) {
        return Err("fork did not return the partially copied mmap node");
    }
    Ok(result)
}

fn rounded_size(len: usize) -> Result<usize, &'static str> {
    if len == 0 {
        return Err("empty mmap range");
    }

    let bytes = len
        .checked_next_multiple_of(PAGE_SIZE)
        .ok_or("mmap length overflow")?;
    if bytes > MMAP_END - MMAP_BEGIN {
        return Err("mmap range exceeds address window");
    }
    Ok(bytes)
}

fn range_end(begin: usize, bytes: usize) -> Result<usize, &'static str> {
    let end = begin.checked_add(bytes).ok_or("mmap address overflow")?;
    if begin < MMAP_BEGIN || begin % PAGE_SIZE != 0 || end > MMAP_END {
        return Err("mmap address out of range or unaligned");
    }
    Ok(end)
}

pub fn map(begin: usize, len: usize) -> Result<usize, &'static str> {
    // 从用户系统调用进入，当前进程由 hart 0 独占。
    unsafe { process::with_current_process_mut(|proc| map_in(proc, begin, len)) }
}

fn map_in(proc: &mut UserProcess, begin: usize, len: usize) -> Result<usize, &'static str> {
    let bytes = rounded_size(len)?;
    let automatic = begin == 0;
    let mut start = if automatic { MMAP_BEGIN } else { begin };
    if !automatic {
        range_end(start, bytes)?;
    }

    let mut previous = None;
    let mut next = proc.mmap_regions.head;
    while let Some(index) = next {
        let region = read_region(index);
        if range_end(start, bytes)? <= region.start {
            break;
        }
        if start < region.end() {
            if !automatic {
                return Err("mmap range overlaps existing region");
            }
            start = region.end();
        }
        previous = Some(index);
        next = region.next;
    }
    let end = range_end(start, bytes)?;

    if (start..end)
        .step_by(PAGE_SIZE)
        .any(|address| proc.user_pte(address).is_some())
    {
        return Err("mmap range overlaps existing page");
    }

    let index = alloc_node().ok_or("mmap node pool is full")?;
    for address in (start..end).step_by(PAGE_SIZE) {
        if let Err(error) = proc.map_user_page(address) {
            for mapped in (start..address).step_by(PAGE_SIZE).rev() {
                proc.unmap_user_page(mapped)
                    .expect("cannot roll back mmap page");
            }
            release_node(index);
            return Err(error);
        }
    }

    let mut merged = MmapRegion {
        start,
        pages: bytes / PAGE_SIZE,
        next,
    };
    // 优先复用相邻的前驱节点，归还合并后多余的节点。
    if let Some(right) = next {
        let region = read_region(right);
        if end == region.start {
            merged.pages += region.pages;
            merged.next = region.next;
        }
    }

    if let Some(left) = previous {
        let mut region = read_region(left);
        if region.end() == start {
            region.pages += merged.pages;
            region.next = merged.next;
            write_region(left, region);
            release_node(index);
        } else {
            write_region(index, merged);
            proc.mmap_regions.link_after(previous, Some(index));
        }
    } else {
        write_region(index, merged);
        proc.mmap_regions.link_after(None, Some(index));
    }
    if next != merged.next {
        release_node(next.expect("missing merged mmap successor"));
    }

    Ok(start)
}

pub fn unmap(begin: usize, len: usize) -> Result<(), &'static str> {
    // 从用户系统调用进入，当前进程由 hart 0 独占。
    unsafe { process::with_current_process_mut(|proc| unmap_in(proc, begin, len)) }
}

fn unmap_in(proc: &mut UserProcess, begin: usize, len: usize) -> Result<(), &'static str> {
    let bytes = rounded_size(len)?;
    let end = range_end(begin, bytes)?;
    let mut previous = None;
    let mut current = proc.mmap_regions.head;

    while let Some(index) = current {
        let region = read_region(index);
        if begin < region.start {
            break;
        }
        if begin >= region.end() {
            previous = Some(index);
            current = region.next;
            continue;
        }
        if end > region.end() {
            break;
        }

        if !(begin..end)
            .step_by(PAGE_SIZE)
            .all(|address| proc.owns_writable_user_page(address))
        {
            return Err("mmap page mapping and ownership disagree");
        }

        let left_pages = (begin - region.start) / PAGE_SIZE;
        let right_pages = (region.end() - end) / PAGE_SIZE;
        let split = if left_pages != 0 && right_pages != 0 {
            Some(alloc_node().ok_or("mmap node pool is full")?)
        } else {
            None
        };

        for address in (begin..end).step_by(PAGE_SIZE) {
            proc.unmap_user_page(address)
                .expect("validated mmap page could not be unmapped");
        }

        match (left_pages, right_pages, split) {
            (0, 0, _) => {
                proc.mmap_regions.link_after(previous, region.next);
                release_node(index);
            }
            (0, _, _) => write_region(
                index,
                MmapRegion {
                    start: end,
                    pages: right_pages,
                    next: region.next,
                },
            ),
            (_, 0, _) => write_region(
                index,
                MmapRegion {
                    pages: left_pages,
                    ..region
                },
            ),
            (_, _, Some(right)) => {
                write_region(
                    right,
                    MmapRegion {
                        start: end,
                        pages: right_pages,
                        next: region.next,
                    },
                );
                write_region(
                    index,
                    MmapRegion {
                        pages: left_pages,
                        next: Some(right),
                        ..region
                    },
                );
            }
            _ => unreachable!("mmap split requires a reserved node"),
        }
        return Ok(());
    }

    Err("munmap range is not fully mapped")
}

pub(crate) fn reclaim_self_test(proc: &mut UserProcess) -> Result<(), &'static str> {
    let frames_before = free_frame_count();
    let nodes_before = free_node_count();

    // 跨越两个末级页表，检查拆分后只释放目标数据帧，
    // 再检查完整解除后页表帧与节点数也恢复。
    let start = MMAP_BEGIN + 512 * PAGE_SIZE - 2 * PAGE_SIZE;
    map_in(proc, start, 4 * PAGE_SIZE)?;
    let frames_mapped = free_frame_count();
    unmap_in(proc, start + PAGE_SIZE, 2 * PAGE_SIZE)?;

    if free_frame_count() != frames_mapped + 2
        || proc.user_pte(start + PAGE_SIZE).is_some()
        || proc.user_pte(start + 2 * PAGE_SIZE).is_some()
        || !proc.owns_writable_user_page(start)
        || !proc.owns_writable_user_page(start + 3 * PAGE_SIZE)
    {
        return Err("mmap split did not release exactly the requested pages");
    }

    unmap_in(proc, start, PAGE_SIZE)?;
    unmap_in(proc, start + 3 * PAGE_SIZE, PAGE_SIZE)?;
    if free_frame_count() != frames_before || free_node_count() != nodes_before {
        return Err("mmap resources were not fully reclaimed");
    }
    Ok(())
}
