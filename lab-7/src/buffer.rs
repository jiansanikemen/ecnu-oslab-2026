use crate::block::{BlockDevice, DiskError};
use crate::layout::BLOCK_SIZE;

pub const N_BUFFER: usize = 8;
pub type BufferHandle = usize;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BufferError {
    Disk(DiskError),
    AllBusy,
    BadHandle,
    Exhausted,
}

impl From<DiskError> for BufferError {
    fn from(error: DiskError) -> Self {
        Self::Disk(error)
    }
}

#[derive(Clone, Copy)]
struct Slot {
    block: u32,
    // 0 表示空槽。每次载入新块分配新句柄，旧句柄不能引用复用后的槽。
    handle: BufferHandle,
    refs: usize,
    last_put: usize,
    data: [u8; BLOCK_SIZE],
}

impl Slot {
    const EMPTY: Self = Self {
        block: 0,
        handle: 0,
        refs: 0,
        last_put: 0,
        data: [0; BLOCK_SIZE],
    };
}

pub struct BufferCache<D: BlockDevice> {
    device: D,
    slots: [Slot; N_BUFFER],
    next_handle: BufferHandle,
    clock: usize,
}

impl<D: BlockDevice> BufferCache<D> {
    pub const fn new(device: D) -> Self {
        Self {
            device,
            slots: [Slot::EMPTY; N_BUFFER],
            next_handle: 1,
            clock: 0,
        }
    }

    pub fn block_count(&self) -> u64 {
        self.device.block_count()
    }

    fn oldest_idle(&self) -> Option<usize> {
        self.slots
            .iter()
            .enumerate()
            .filter(|(_, slot)| slot.handle != 0 && slot.refs == 0)
            .max_by_key(|(_, slot)| self.clock.wrapping_sub(slot.last_put))
            .map(|(index, _)| index)
    }

    pub fn get(&mut self, block: u32) -> Result<BufferHandle, BufferError> {
        if u64::from(block) >= self.block_count() {
            return Err(DiskError::OutOfRange.into());
        }
        if let Some(slot) = self
            .slots
            .iter_mut()
            .find(|slot| slot.handle != 0 && slot.block == block)
        {
            slot.refs = slot.refs.checked_add(1).ok_or(BufferError::Exhausted)?;
            return Ok(slot.handle);
        }

        let index = self
            .slots
            .iter()
            .position(|slot| slot.handle == 0)
            .or_else(|| self.oldest_idle())
            .ok_or(BufferError::AllBusy)?;
        let handle = self.next_handle;
        if handle > isize::MAX as usize {
            return Err(BufferError::Exhausted);
        }

        // 读盘成功后才替换旧值，失败不会破坏此前有效的缓存。
        let mut data = [0; BLOCK_SIZE];
        self.device.read_block(block, &mut data)?;
        self.slots[index] = Slot {
            block,
            handle,
            refs: 1,
            last_put: 0,
            data,
        };
        self.next_handle += 1;
        Ok(handle)
    }

    fn active_index(&self, handle: BufferHandle) -> Result<usize, BufferError> {
        self.slots
            .iter()
            .position(|slot| slot.handle == handle && slot.refs != 0)
            .ok_or(BufferError::BadHandle)
    }

    pub fn put(&mut self, handle: BufferHandle) -> Result<(), BufferError> {
        let index = self.active_index(handle)?;
        let slot = &mut self.slots[index];
        slot.refs -= 1;
        if slot.refs == 0 {
            self.clock = self.clock.wrapping_add(1);
            slot.last_put = self.clock;
        }
        Ok(())
    }

    pub fn block(&self, handle: BufferHandle) -> Result<u32, BufferError> {
        Ok(self.slots[self.active_index(handle)?].block)
    }

    pub fn data(&self, handle: BufferHandle) -> Result<&[u8; BLOCK_SIZE], BufferError> {
        Ok(&self.slots[self.active_index(handle)?].data)
    }

    pub fn write(
        &mut self,
        handle: BufferHandle,
        data: &[u8; BLOCK_SIZE],
    ) -> Result<(), BufferError> {
        let index = self.active_index(handle)?;
        let slot = &mut self.slots[index];
        self.device.write_block(slot.block, data)?;
        slot.data.copy_from_slice(data);
        Ok(())
    }

    pub fn is_active(&self, block: u32) -> bool {
        self.slots
            .iter()
            .any(|slot| slot.refs != 0 && slot.block == block)
    }

    pub fn counts(&self) -> (usize, usize) {
        let active = self.slots.iter().filter(|slot| slot.refs != 0).count();
        let present = self.slots.iter().filter(|slot| slot.handle != 0).count();
        (active, present - active)
    }

    pub fn evict_idle(&mut self, limit: usize) -> usize {
        let mut evicted = 0;
        while evicted < limit {
            let Some(index) = self.oldest_idle() else {
                break;
            };
            self.slots[index].handle = 0;
            evicted += 1;
        }
        evicted
    }

    #[cfg(test)]
    pub(crate) fn into_device(self) -> D {
        self.device
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_disk::TestDisk;

    #[test]
    fn duplicate_get_pins_the_same_buffer_and_idle_slots_are_reused_in_order() {
        let mut cache = BufferCache::new(TestDisk::new(32));
        let pinned = cache.get(0).unwrap();
        assert_eq!(cache.get(0), Ok(pinned));
        assert_eq!(cache.counts(), (1, 0));

        let handles = core::array::from_fn::<_, { N_BUFFER - 1 }, _>(|index| {
            cache.get(index as u32 + 1).unwrap()
        });
        assert_eq!(cache.get(9), Err(BufferError::AllBusy));
        cache.put(pinned).unwrap();
        assert_eq!(cache.evict_idle(8), 0);
        for handle in handles {
            cache.put(handle).unwrap();
        }
        let replacement = cache.get(9).unwrap();
        assert_ne!(replacement, handles[0]);
        assert_ne!(cache.get(1).unwrap(), handles[0]);
        assert_eq!(cache.get(0), Ok(pinned));
        assert_eq!(cache.data(handles[0]), Err(BufferError::BadHandle));
        assert_eq!(cache.into_device().reads, 10);
    }

    #[test]
    fn write_through_survives_eviction_and_failed_write_keeps_cached_data() {
        let mut disk = TestDisk::new(4);
        disk.fail_writes_to = Some(2);
        let mut cache = BufferCache::new(disk);
        let handle = cache.get(1).unwrap();
        cache.write(handle, &[0x5a; BLOCK_SIZE]).unwrap();
        cache.put(handle).unwrap();
        assert_eq!(cache.evict_idle(1), 1);
        let loaded = cache.get(1).unwrap();
        assert_eq!(cache.data(loaded).unwrap(), &[0x5a; BLOCK_SIZE]);
        let failed = cache.get(2).unwrap();
        assert_eq!(
            cache.write(failed, &[0xff; BLOCK_SIZE]),
            Err(DiskError::Io.into())
        );
        assert_eq!(cache.data(failed).unwrap(), &[0; BLOCK_SIZE]);
    }
}
