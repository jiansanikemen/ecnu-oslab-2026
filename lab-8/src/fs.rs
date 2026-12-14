use crate::block::BlockDevice;
use crate::buffer::{BufferCache, BufferError, BufferHandle};
use crate::layout::{SuperBlock, BITS_PER_BLOCK, BLOCK_SIZE};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FsError {
    Buffer(BufferError),
    InvalidSuperBlock,
    NoSpace,
    OutOfRange,
    AlreadyFree,
    Busy,
}

impl From<BufferError> for FsError {
    fn from(value: BufferError) -> Self {
        Self::Buffer(value)
    }
}

#[derive(Clone, Copy)]
struct Bitmap {
    start: u32,
    blocks: u32,
    entries: u32,
    base: u32,
}

impl Bitmap {
    fn valid_bits(self, offset: u32) -> u32 {
        (self.entries - offset * BITS_PER_BLOCK).min(BITS_PER_BLOCK)
    }
}

pub struct FileSystem<D: BlockDevice> {
    superblock: SuperBlock,
    cache: BufferCache<D>,
}

impl<D: BlockDevice> FileSystem<D> {
    pub fn open(device: D) -> Result<Self, FsError> {
        let mut cache = BufferCache::new(device);
        let handle = cache.get(0)?;
        let superblock = SuperBlock::decode(cache.data(handle)?);
        cache.put(handle)?;
        if !superblock.validate() || u64::from(superblock.total_blocks) != cache.block_count() {
            return Err(FsError::InvalidSuperBlock);
        }
        Ok(Self { superblock, cache })
    }

    pub fn superblock(&self) -> SuperBlock {
        self.superblock
    }

    fn bitmap(&self, data: bool) -> Bitmap {
        let sb = self.superblock;
        if data {
            Bitmap {
                start: sb.data_bitmap_firstblock,
                blocks: sb.data_bitmap_blocks,
                entries: sb.data_blocks,
                base: sb.data_firstblock,
            }
        } else {
            Bitmap {
                start: sb.inode_bitmap_firstblock,
                blocks: sb.inode_bitmap_blocks,
                entries: sb.total_inodes,
                base: 0,
            }
        }
    }

    fn block_is_data(&self, block: u32) -> bool {
        (self.superblock.data_firstblock..self.superblock.total_blocks).contains(&block)
    }

    pub fn alloc_block(&mut self) -> Result<u32, FsError> {
        self.alloc_bit(self.bitmap(true))
    }

    pub fn alloc_inode(&mut self) -> Result<u32, FsError> {
        self.alloc_bit(self.bitmap(false))
    }

    pub fn free_block(&mut self, block: u32) -> Result<(), FsError> {
        if self.cache.is_active(block) {
            return Err(FsError::Busy);
        }
        self.free_bit(self.bitmap(true), block)
    }

    pub fn free_inode(&mut self, inode: u32) -> Result<(), FsError> {
        self.free_bit(self.bitmap(false), inode)
    }

    fn alloc_bit(&mut self, bitmap: Bitmap) -> Result<u32, FsError> {
        for offset in 0..bitmap.blocks {
            let handle = self.cache.get(bitmap.start + offset)?;
            let mut data = *self.cache.data(handle)?;
            let bit = (0..bitmap.valid_bits(offset)).find(|&bit| !bit_is_set(&data, bit));
            if let Some(bit) = bit {
                data[(bit / 8) as usize] |= 1 << (bit % 8);
                let written = self.cache.write(handle, &data);
                self.cache.put(handle)?;
                written?;
                return Ok(bitmap.base + offset * BITS_PER_BLOCK + bit);
            }
            self.cache.put(handle)?;
        }
        Err(FsError::NoSpace)
    }

    fn free_bit(&mut self, bitmap: Bitmap, resource: u32) -> Result<(), FsError> {
        let bit = resource
            .checked_sub(bitmap.base)
            .filter(|&bit| bit < bitmap.entries)
            .ok_or(FsError::OutOfRange)?;
        let handle = self.cache.get(bitmap.start + bit / BITS_PER_BLOCK)?;
        let mut data = *self.cache.data(handle)?;
        let local = bit % BITS_PER_BLOCK;
        if !bit_is_set(&data, local) {
            self.cache.put(handle)?;
            return Err(FsError::AlreadyFree);
        }
        data[(local / 8) as usize] &= !(1 << (local % 8));
        let written = self.cache.write(handle, &data);
        self.cache.put(handle)?;
        written?;
        Ok(())
    }

    pub fn count_allocated(&mut self, data: bool) -> Result<u32, FsError> {
        let bitmap = self.bitmap(data);
        let mut count = 0;
        for offset in 0..bitmap.blocks {
            let handle = self.cache.get(bitmap.start + offset)?;
            let bytes = self.cache.data(handle)?;
            for bit in 0..bitmap.valid_bits(offset) {
                count += u32::from(bit_is_set(bytes, bit));
            }
            self.cache.put(handle)?;
        }
        Ok(count)
    }

    pub fn get_block(&mut self, block: u32) -> Result<BufferHandle, FsError> {
        Ok(self.cache.get(block)?)
    }

    pub fn put_block(&mut self, handle: BufferHandle) -> Result<(), FsError> {
        Ok(self.cache.put(handle)?)
    }

    pub fn block_data(&self, handle: BufferHandle) -> Result<&[u8; BLOCK_SIZE], FsError> {
        Ok(self.cache.data(handle)?)
    }

    pub fn write_block(
        &mut self,
        handle: BufferHandle,
        data: &[u8; BLOCK_SIZE],
    ) -> Result<(), FsError> {
        // 用户可检查原始元数据，原始写入仅允许数据区。
        if !self.block_is_data(self.cache.block(handle)?) {
            return Err(FsError::OutOfRange);
        }
        Ok(self.cache.write(handle, data)?)
    }

    pub(crate) fn write_inode_table_block(
        &mut self,
        handle: BufferHandle,
        data: &[u8; BLOCK_SIZE],
    ) -> Result<(), FsError> {
        let block = self.cache.block(handle)?;
        if !(self.superblock.inode_firstblock..self.superblock.data_bitmap_firstblock)
            .contains(&block)
        {
            return Err(FsError::OutOfRange);
        }
        Ok(self.cache.write(handle, data)?)
    }

    pub fn buffer_counts(&self) -> (usize, usize) {
        self.cache.counts()
    }

    pub fn evict_idle(&mut self, count: usize) -> usize {
        self.cache.evict_idle(count)
    }
}

fn bit_is_set(data: &[u8; BLOCK_SIZE], bit: u32) -> bool {
    data[(bit / 8) as usize] & (1 << (bit % 8)) != 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{block::DiskError, test_disk::TestDisk};

    fn image(sb: SuperBlock, capacity: u64) -> TestDisk {
        let mut disk = TestDisk::new(capacity);
        let mut header = [0; BLOCK_SIZE];
        sb.encode(&mut header);
        disk.write_block(0, &header).unwrap();
        disk
    }

    #[test]
    fn rejects_truncated_and_overflowing_superblocks() {
        let sb = SuperBlock::default();
        assert!(matches!(
            FileSystem::open(image(sb, u64::from(sb.total_blocks) - 1)),
            Err(FsError::InvalidSuperBlock)
        ));
        let invalid = SuperBlock {
            total_inodes: u32::MAX,
            ..sb
        };
        assert!(matches!(
            FileSystem::open(image(invalid, u64::from(sb.total_blocks))),
            Err(FsError::InvalidSuperBlock)
        ));
    }

    #[test]
    fn bitmap_crosses_blocks_and_preserves_tail_limits_and_persistence() {
        let sb = SuperBlock::new(BITS_PER_BLOCK + 2, 3);
        let mut device = image(sb, u64::from(sb.total_blocks));
        device
            .write_block(sb.inode_bitmap_firstblock, &[0xff; BLOCK_SIZE])
            .unwrap();
        let mut fs = FileSystem::open(device).unwrap();
        assert_eq!(fs.alloc_inode(), Ok(BITS_PER_BLOCK));
        assert_eq!(fs.alloc_inode(), Ok(BITS_PER_BLOCK + 1));
        assert_eq!(fs.alloc_inode(), Err(FsError::NoSpace));
        assert_eq!(fs.count_allocated(false), Ok(sb.total_inodes));
        assert_eq!(fs.free_inode(sb.total_inodes), Err(FsError::OutOfRange));
        fs.free_inode(BITS_PER_BLOCK).unwrap();

        let a = fs.alloc_block().unwrap();
        assert_eq!(a, sb.data_firstblock);
        let handle = fs.get_block(a).unwrap();
        assert_eq!(fs.free_block(a), Err(FsError::Busy));
        fs.put_block(handle).unwrap();
        fs.free_block(a).unwrap();
        assert_eq!(fs.free_block(a), Err(FsError::AlreadyFree));
        assert_eq!(
            fs.free_block(sb.data_firstblock - 1),
            Err(FsError::OutOfRange)
        );
        assert_eq!(fs.alloc_block(), Ok(a));

        let mut reopened = FileSystem::open(fs.cache.into_device()).unwrap();
        assert_eq!(reopened.count_allocated(true), Ok(1));
        assert_eq!(reopened.count_allocated(false), Ok(sb.total_inodes - 1));
        assert_eq!(reopened.alloc_inode(), Ok(BITS_PER_BLOCK));
    }

    #[test]
    fn bitmap_io_error_releases_reference_without_changing_cached_bits() {
        let sb = SuperBlock::new(2, 2);
        let mut device = image(sb, u64::from(sb.total_blocks));
        device.fail_writes_to = Some(sb.data_bitmap_firstblock);
        let mut fs = FileSystem::open(device).unwrap();
        assert_eq!(
            fs.alloc_block(),
            Err(FsError::Buffer(BufferError::Disk(DiskError::Io)))
        );
        assert_eq!(fs.buffer_counts().0, 0);
        assert_eq!(fs.count_allocated(true), Ok(0));
    }
}
