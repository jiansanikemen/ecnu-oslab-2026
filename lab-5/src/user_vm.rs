use crate::{mm, process};

pub const MMAP_BEGIN: usize = 0x1000_0000;
pub const MMAP_END: usize = 0x2000_0000;
pub const MAX_STACK_PAGES: usize = 16;

pub fn set_brk(new_top: usize) -> Result<usize, &'static str> {
    // 系统调用处理期间，此闭包独占当前进程。
    unsafe {
        process::with_current_process_mut(|proc| {
            let old_top = proc.heap_top;

            if new_top == 0 {
                return Ok(old_top);
            }
            if new_top < proc.heap_base || new_top > MMAP_BEGIN {
                return Err("heap top is out of bounds");
            }

            // 堆顶已限制在 MMAP_BEGIN 以内，可以安全向上取整。
            let old_end = mm::VirtAddr(old_top).ceil().addr().0;
            let new_end = mm::VirtAddr(new_top).ceil().addr().0;

            if new_end > old_end {
                let mut address = old_end;

                while address < new_end {
                    if let Err(error) = proc.map_user_page(address) {
                        // address 是失败页，只撤销这次成功映射的页面。
                        while address > old_end {
                            address -= mm::PAGE_SIZE;
                            proc.unmap_user_page(address)
                                .expect("cannot roll back newly mapped heap page");
                        }
                        return Err(error);
                    }
                    address += mm::PAGE_SIZE;
                }
            } else if new_end < old_end {
                let pages = (new_end..old_end).step_by(mm::PAGE_SIZE);

                for address in pages.clone() {
                    if !proc.owns_writable_user_page(address) {
                        return Err("heap page mapping and ownership disagree");
                    }
                }

                for address in pages {
                    proc.unmap_user_page(address)
                        .expect("validated heap page could not be unmapped");
                }
            }

            // 两个堆顶处于同一页时，只需要更新字节边界。
            proc.heap_top = new_top;
            Ok(new_top)
        })
    }
}

pub fn grow_stack(fault_addr: usize) -> Result<(), &'static str> {
    // 用户 trap 处理期间，由 hart 0 独占当前进程。
    unsafe { process::with_current_process_mut(|proc| proc.grow_user_stack(fault_addr)) }
}

pub fn copy_address_space_test() -> bool {
    // 在用户测试结束时运行。用户地址空间当前未激活。
    let result =
        unsafe { process::with_current_process_mut(|proc| proc.test_address_space_copy()) };
    match result {
        Ok(()) => {
            println!("lab-5 page-table-copy test: PASS");
            true
        }
        Err(error) => {
            println!("lab-5 page-table-copy test: FAIL ({})", error);
            false
        }
    }
}
