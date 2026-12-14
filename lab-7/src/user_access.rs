use crate::mm::{self, PteFlags};

fn checked_user_end(user_addr: usize, len: usize) -> Result<usize, &'static str> {
    let end = user_addr
        .checked_add(len)
        .ok_or("user address range overflow")?;

    // 空范围不访问内存。
    if len == 0 {
        return Ok(end);
    }

    if user_addr < mm::PAGE_SIZE || end > crate::process::TRAP_CONTEXT {
        return Err("user address range is out of bounds");
    }

    Ok(end)
}

fn user_physical_address(user_addr: usize, permission: PteFlags) -> Result<usize, &'static str> {
    let pte = crate::process::current_user_pte(user_addr).ok_or("user page is not mapped")?;

    let required = PteFlags::V | PteFlags::U | permission;

    if !pte.flags().contains(required) {
        return Err("user page permission denied");
    }

    let offset = user_addr % mm::PAGE_SIZE;

    Ok(pte.ppn().addr().0 + offset)
}

fn validate_user_range(
    user_addr: usize,
    len: usize,
    permission: PteFlags,
) -> Result<(), &'static str> {
    let end = checked_user_end(user_addr, len)?;
    let mut current = user_addr;

    while current < end {
        user_physical_address(current, permission)?;

        let page_remaining = mm::PAGE_SIZE - current % mm::PAGE_SIZE;
        let chunk = page_remaining.min(end - current);

        current += chunk;
    }

    Ok(())
}

pub fn copy_from_user(user_addr: usize, dst: &mut [u8]) -> Result<(), &'static str> {
    // 所有页面合法后，才修改内核目标缓冲区。
    validate_user_range(user_addr, dst.len(), PteFlags::R)?;

    let mut copied = 0;

    while copied < dst.len() {
        let current = user_addr + copied;
        let physical = user_physical_address(current, PteFlags::R)?;

        let page_remaining = mm::PAGE_SIZE - current % mm::PAGE_SIZE;
        let chunk = page_remaining.min(dst.len() - copied);

        unsafe {
            core::ptr::copy_nonoverlapping(
                physical as *const u8,
                dst.as_mut_ptr().add(copied),
                chunk,
            );
        }

        copied += chunk;
    }

    Ok(())
}

pub fn copy_to_user(user_addr: usize, src: &[u8]) -> Result<(), &'static str> {
    // 所有页面可写后，才修改用户内存。
    validate_user_range(user_addr, src.len(), PteFlags::W)?;

    let mut copied = 0;

    while copied < src.len() {
        let current = user_addr + copied;
        let physical = user_physical_address(current, PteFlags::W)?;

        let page_remaining = mm::PAGE_SIZE - current % mm::PAGE_SIZE;
        let chunk = page_remaining.min(src.len() - copied);

        unsafe {
            core::ptr::copy_nonoverlapping(src.as_ptr().add(copied), physical as *mut u8, chunk);
        }

        copied += chunk;
    }

    Ok(())
}

pub fn copy_string_from_user(user_addr: usize, dst: &mut [u8]) -> Result<usize, &'static str> {
    if dst.is_empty() {
        return Err("string buffer is empty");
    }

    // 检查最大扫描长度的地址计算是否溢出。
    user_addr
        .checked_add(dst.len())
        .ok_or("user string address overflow")?;

    // 第一遍只查找 NUL，不修改 dst。
    for index in 0..dst.len() {
        let current = user_addr + index;
        let physical = user_physical_address(current, PteFlags::R)?;

        let byte = unsafe { core::ptr::read(physical as *const u8) };

        if byte == 0 {
            // 第二遍复制字符串，包含结尾 NUL。
            copy_from_user(user_addr, &mut dst[..index + 1])?;

            // 返回字符串正文长度，不包含 NUL。
            return Ok(index);
        }
    }

    Err("user string is not NUL terminated")
}
