use std::collections::BTreeMap;

use crate::block::{BlockDevice, DiskError};
use crate::layout::BLOCK_SIZE;

pub(crate) struct TestDisk {
    capacity: u64,
    blocks: BTreeMap<u32, [u8; BLOCK_SIZE]>,
    pub reads: usize,
    pub fail_writes_to: Option<u32>,
}

impl TestDisk {
    pub fn new(capacity: u64) -> Self {
        Self {
            capacity,
            blocks: BTreeMap::new(),
            reads: 0,
            fail_writes_to: None,
        }
    }
}

impl BlockDevice for TestDisk {
    fn block_count(&self) -> u64 {
        self.capacity
    }

    fn read_block(&mut self, block: u32, data: &mut [u8; BLOCK_SIZE]) -> Result<(), DiskError> {
        if u64::from(block) >= self.capacity {
            return Err(DiskError::OutOfRange);
        }
        self.reads += 1;
        if let Some(source) = self.blocks.get(&block) {
            data.copy_from_slice(source);
        } else {
            data.fill(0);
        }
        Ok(())
    }

    fn write_block(&mut self, block: u32, data: &[u8; BLOCK_SIZE]) -> Result<(), DiskError> {
        if u64::from(block) >= self.capacity {
            return Err(DiskError::OutOfRange);
        }
        if self.fail_writes_to == Some(block) {
            return Err(DiskError::Io);
        }
        self.blocks.insert(block, *data);
        Ok(())
    }
}
