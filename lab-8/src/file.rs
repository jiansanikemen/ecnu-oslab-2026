use crate::block::BlockDevice;
use crate::fs::{FileSystem, FsError};
use crate::layout::BLOCK_SIZE;
use crate::ondisk::{
    DirEntry, DiskInode, DIR_ENTRY_BYTES, INDEX_ENTRIES, INODE_BYTES, KIND_DIR, KIND_FILE,
    N_DIRECT, N_INDIRECT1,
};

const N_INODE_CACHE: usize = 32;
const FIRST_DOUBLE: usize = N_DIRECT + N_INDIRECT1 * INDEX_ENTRIES;
const MAX_FILE_BLOCKS: usize = FIRST_DOUBLE + INDEX_ENTRIES * INDEX_ENTRIES;
const MAX_FILE_SIZE: usize = u32::MAX as usize;
const N_DIR_ENTRIES: usize = BLOCK_SIZE / DIR_ENTRY_BYTES;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FileError {
    Fs(FsError),
    BadHandle,
    CacheFull,
    NotFound,
    NotDirectory,
    NotEmpty,
    DuplicateName,
    DirectoryFull,
    InvalidName,
    InvalidPath,
    InvalidInode,
    TooLarge,
}

impl From<FsError> for FileError {
    fn from(error: FsError) -> Self {
        Self::Fs(error)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InodeHandle(usize);

#[derive(Clone, Copy)]
struct CachedInode {
    valid: bool,
    inum: u32,
    token: usize,
    refs: u32,
    disk: DiskInode,
}

impl CachedInode {
    const EMPTY: Self = Self {
        valid: false,
        inum: 0,
        token: 0,
        refs: 0,
        disk: DiskInode::new(0, 0),
    };
}

#[derive(Clone, Copy)]
enum RootPointer {
    Direct(usize),
    Single(usize),
    Double,
}

impl RootPointer {
    fn get(self, inode: &DiskInode) -> u32 {
        match self {
            Self::Direct(i) => inode.direct[i],
            Self::Single(i) => inode.indirect1[i],
            Self::Double => inode.indirect2,
        }
    }

    fn set(self, inode: &mut DiskInode, value: u32) {
        match self {
            Self::Direct(i) => inode.direct[i] = value,
            Self::Single(i) => inode.indirect1[i] = value,
            Self::Double => inode.indirect2 = value,
        }
    }
}

#[derive(Clone, Copy)]
enum Link {
    Inode(RootPointer),
    Index { block: u32, entry: usize },
}

struct DataLocation {
    block: u32,
    link: Link,
    // 仍需建立的索引层，按从根到叶顺序排列。
    remaining: [usize; 2],
    depth: usize,
}

pub struct FileLayer<D: BlockDevice> {
    fs: FileSystem<D>,
    inodes: [CachedInode; N_INODE_CACHE],
    next_token: usize,
}

impl<D: BlockDevice> FileLayer<D> {
    pub fn new(fs: FileSystem<D>) -> Self {
        Self {
            fs,
            inodes: [CachedInode::EMPTY; N_INODE_CACHE],
            next_token: 1,
        }
    }

    pub fn blocks(&mut self) -> &mut FileSystem<D> {
        &mut self.fs
    }

    fn slot(&self, handle: InodeHandle) -> Result<usize, FileError> {
        self.inodes
            .iter()
            .position(|slot| slot.valid && slot.refs != 0 && slot.token == handle.0)
            .ok_or(FileError::BadHandle)
    }

    fn vacant(&self) -> Result<usize, FileError> {
        self.inodes
            .iter()
            .position(|slot| !slot.valid)
            .or_else(|| self.inodes.iter().position(|slot| slot.refs == 0))
            .ok_or(FileError::CacheFull)
    }

    fn token(&mut self) -> Result<InodeHandle, FileError> {
        let token = self.next_token;
        self.next_token = token.checked_add(1).ok_or(FileError::CacheFull)?;
        Ok(InodeHandle(token))
    }

    fn inode_position(&self, inum: u32) -> Result<(u32, usize), FileError> {
        let sb = self.fs.superblock();
        if inum >= sb.total_inodes {
            return Err(FileError::InvalidInode);
        }
        let per_block = (BLOCK_SIZE / INODE_BYTES) as u32;
        Ok((
            sb.inode_firstblock + inum / per_block,
            (inum % per_block) as usize * INODE_BYTES,
        ))
    }

    fn load_inode(&mut self, inum: u32) -> Result<DiskInode, FileError> {
        let (block, offset) = self.inode_position(inum)?;
        let handle = self.fs.get_block(block)?;
        let inode = DiskInode::decode(&self.fs.block_data(handle)?[offset..offset + INODE_BYTES]);
        self.fs.put_block(handle)?;
        if inode.kind != KIND_FILE && inode.kind != KIND_DIR {
            return Err(FileError::NotFound);
        }
        if inode.size as usize > MAX_FILE_SIZE
            || (inode.kind == KIND_DIR
                && (inode.size as usize > BLOCK_SIZE || inode.size as usize % DIR_ENTRY_BYTES != 0))
        {
            return Err(FileError::InvalidInode);
        }
        Ok(inode)
    }

    fn write_inode(&mut self, inum: u32, inode: DiskInode) -> Result<(), FileError> {
        let (block, offset) = self.inode_position(inum)?;
        let handle = self.fs.get_block(block)?;
        let mut data = *self.fs.block_data(handle)?;
        inode.encode(&mut data[offset..offset + INODE_BYTES]);
        let written = self.fs.write_inode_table_block(handle, &data);
        self.fs.put_block(handle)?;
        written?;
        Ok(())
    }

    fn save(&mut self, slot: usize, inode: DiskInode) -> Result<(), FileError> {
        self.write_inode(self.inodes[slot].inum, inode)?;
        self.inodes[slot].disk = inode;
        Ok(())
    }

    pub fn inode_get(&mut self, inum: u32) -> Result<InodeHandle, FileError> {
        if let Some(index) = self
            .inodes
            .iter()
            .position(|slot| slot.valid && slot.inum == inum)
        {
            let entry = self.inodes[index];
            if entry.refs != 0 {
                return self.inode_dup(InodeHandle(entry.token));
            }
            let handle = self.token()?;
            self.inodes[index].token = handle.0;
            self.inodes[index].refs = 1;
            return Ok(handle);
        }
        let index = self.vacant()?;
        let disk = self.load_inode(inum)?;
        let handle = self.token()?;
        self.inodes[index] = CachedInode {
            valid: true,
            inum,
            token: handle.0,
            refs: 1,
            disk,
        };
        Ok(handle)
    }

    pub fn inode_create(&mut self, kind: u16) -> Result<InodeHandle, FileError> {
        if kind != KIND_FILE && kind != KIND_DIR {
            return Err(FileError::InvalidInode);
        }
        let index = self.vacant()?;
        let handle = self.token()?;
        let inum = self.fs.alloc_inode()?;
        let disk = DiskInode::new(kind, 0);
        if let Err(error) = self.write_inode(inum, disk) {
            self.fs.free_inode(inum)?;
            return Err(error);
        }
        self.inodes[index] = CachedInode {
            valid: true,
            inum,
            token: handle.0,
            refs: 1,
            disk,
        };
        Ok(handle)
    }

    pub fn inode_dup(&mut self, handle: InodeHandle) -> Result<InodeHandle, FileError> {
        let index = self.slot(handle)?;
        let refs = &mut self.inodes[index].refs;
        *refs = refs.checked_add(1).ok_or(FileError::CacheFull)?;
        Ok(handle)
    }

    pub fn inode_info(&self, handle: InodeHandle) -> Result<(u32, DiskInode, u32), FileError> {
        let entry = self.inodes[self.slot(handle)?];
        Ok((entry.inum, entry.disk, entry.refs))
    }

    pub fn inode_put(&mut self, handle: InodeHandle) -> Result<(), FileError> {
        let index = self.slot(handle)?;
        let entry = self.inodes[index];
        if entry.refs > 1 || entry.disk.nlink != 0 {
            self.inodes[index].refs -= 1;
            return Ok(());
        }

        self.free_inode_blocks(entry.disk)?;
        self.write_inode(entry.inum, DiskInode::new(0, 0))?;
        self.fs.free_inode(entry.inum)?;
        self.inodes[index] = CachedInode::EMPTY;
        Ok(())
    }

    fn valid_data_block(&self, block: u32) -> Result<(), FileError> {
        let sb = self.fs.superblock();
        if !(sb.data_firstblock..sb.total_blocks).contains(&block) {
            return Err(FileError::InvalidInode);
        }
        Ok(())
    }

    fn read_block(&mut self, block: u32, data: &mut [u8; BLOCK_SIZE]) -> Result<(), FileError> {
        self.valid_data_block(block)?;
        let handle = self.fs.get_block(block)?;
        data.copy_from_slice(self.fs.block_data(handle)?);
        self.fs.put_block(handle)?;
        Ok(())
    }

    fn write_block(&mut self, block: u32, data: &[u8; BLOCK_SIZE]) -> Result<(), FileError> {
        self.valid_data_block(block)?;
        let handle = self.fs.get_block(block)?;
        let result = self.fs.write_block(handle, data);
        self.fs.put_block(handle)?;
        result?;
        Ok(())
    }

    fn index_entry(&mut self, block: u32, entry: usize) -> Result<u32, FileError> {
        self.valid_data_block(block)?;
        let handle = self.fs.get_block(block)?;
        let value = read_index(self.fs.block_data(handle)?, entry);
        self.fs.put_block(handle)?;
        Ok(value)
    }

    fn set_index_entry(&mut self, block: u32, entry: usize, value: u32) -> Result<(), FileError> {
        let mut data = [0; BLOCK_SIZE];
        self.read_block(block, &mut data)?;
        write_index(&mut data, entry, value);
        self.write_block(block, &data)
    }

    fn locate(&mut self, inode: &DiskInode, logical: usize) -> Result<DataLocation, FileError> {
        let (root, indexes, depth) = if logical < N_DIRECT {
            (RootPointer::Direct(logical), [0, 0], 0)
        } else if logical < FIRST_DOUBLE {
            let offset = logical - N_DIRECT;
            (
                RootPointer::Single(offset / INDEX_ENTRIES),
                [offset % INDEX_ENTRIES, 0],
                1,
            )
        } else if logical < MAX_FILE_BLOCKS {
            let offset = logical - FIRST_DOUBLE;
            (
                RootPointer::Double,
                [offset / INDEX_ENTRIES, offset % INDEX_ENTRIES],
                2,
            )
        } else {
            return Err(FileError::TooLarge);
        };

        let mut link = Link::Inode(root);
        let mut block = root.get(inode);
        let mut level = 0;
        while block != 0 && level < depth {
            let entry = indexes[level];
            link = Link::Index { block, entry };
            block = self.index_entry(block, entry)?;
            level += 1;
        }
        let mut remaining = [0; 2];
        remaining[..depth - level].copy_from_slice(&indexes[level..depth]);
        Ok(DataLocation {
            block,
            link,
            remaining,
            depth: depth - level,
        })
    }

    pub fn inode_read(
        &mut self,
        handle: InodeHandle,
        offset: usize,
        dst: &mut [u8],
    ) -> Result<usize, FileError> {
        let inode = self.inodes[self.slot(handle)?].disk;
        let size = dst.len().min((inode.size as usize).saturating_sub(offset));
        let mut copied = 0;
        let mut data = [0; BLOCK_SIZE];
        while copied < size {
            let position = offset + copied;
            let within = position % BLOCK_SIZE;
            let count = (size - copied).min(BLOCK_SIZE - within);
            let loc = self.locate(&inode, position / BLOCK_SIZE)?;
            let output = &mut dst[copied..copied + count];
            if loc.block == 0 {
                output.fill(0);
            } else {
                self.read_block(loc.block, &mut data)?;
                output.copy_from_slice(&data[within..within + count]);
            }
            copied += count;
        }
        Ok(copied)
    }

    pub fn inode_write(
        &mut self,
        handle: InodeHandle,
        offset: usize,
        src: &[u8],
    ) -> Result<usize, FileError> {
        let slot = self.slot(handle)?;
        let limit = if self.inodes[slot].disk.kind == KIND_DIR {
            BLOCK_SIZE
        } else {
            MAX_FILE_SIZE
        };
        offset
            .checked_add(src.len())
            .filter(|&end| end <= limit)
            .ok_or(FileError::TooLarge)?;
        let mut copied = 0;
        while copied < src.len() {
            let position = offset + copied;
            let within = position % BLOCK_SIZE;
            let count = (src.len() - copied).min(BLOCK_SIZE - within);
            let mut inode = self.inodes[slot].disk;
            let loc = self.locate(&inode, position / BLOCK_SIZE)?;
            let mut data = [0; BLOCK_SIZE];
            if loc.block != 0 {
                self.read_block(loc.block, &mut data)?;
            }
            data[within..within + count].copy_from_slice(&src[copied..copied + count]);
            let end = (position + count) as u32;
            let extends = inode.size < end;
            inode.size = inode.size.max(end);
            if loc.block != 0 {
                self.write_block(loc.block, &data)?;
                if extends {
                    self.save(slot, inode)?;
                }
            } else {
                self.install_new_data(slot, inode, loc, &data, extends)?;
            }
            copied += count;
        }
        Ok(copied)
    }

    fn install_new_data(
        &mut self,
        slot: usize,
        mut inode: DiskInode,
        loc: DataLocation,
        data: &[u8; BLOCK_SIZE],
        extends: bool,
    ) -> Result<(), FileError> {
        let mut allocated = [0; 3];
        let mut linked = false;
        let result = (|| {
            let block = self.fs.alloc_block()?;
            allocated[0] = block;
            self.write_block(block, data)?;
            let mut child = block;
            let mut zeros = [0; BLOCK_SIZE];
            for (level, &entry) in loc.remaining[..loc.depth].iter().rev().enumerate() {
                let parent = self.fs.alloc_block()?;
                allocated[level + 1] = parent;
                write_index(&mut zeros, entry, child);
                self.write_block(parent, &zeros)?;
                write_index(&mut zeros, entry, 0);
                child = parent;
            }
            match loc.link {
                Link::Inode(root) => {
                    root.set(&mut inode, child);
                    self.save(slot, inode)?;
                }
                Link::Index { block, entry } => {
                    self.set_index_entry(block, entry, child)?;
                    linked = true;
                    if extends {
                        self.save(slot, inode)?;
                    }
                }
            }
            Ok(())
        })();
        if result.is_err() {
            if let Link::Index { block, entry } = loc.link {
                if linked {
                    // 若撤销写盘失败，保留仍可达的块，避免把活块再次分配。
                    self.set_index_entry(block, entry, 0)?;
                }
            }
            for block in allocated.into_iter().rev().filter(|&block| block != 0) {
                self.fs.free_block(block)?;
            }
        }
        result
    }

    fn free_inode_blocks(&mut self, inode: DiskInode) -> Result<(), FileError> {
        for block in inode.direct.into_iter().filter(|&block| block != 0) {
            self.valid_data_block(block)?;
            self.fs.free_block(block)?;
        }
        for block in inode.indirect1 {
            self.free_index_tree(block, 1)?;
        }
        self.free_index_tree(inode.indirect2, 2)
    }

    fn free_index_tree(&mut self, block: u32, depth: u8) -> Result<(), FileError> {
        if block == 0 {
            return Ok(());
        }
        self.valid_data_block(block)?;
        if depth != 0 {
            let mut data = [0; BLOCK_SIZE];
            self.read_block(block, &mut data)?;
            for entry in 0..INDEX_ENTRIES {
                self.free_index_tree(read_index(&data, entry), depth - 1)?;
            }
        }
        self.fs.free_block(block)?;
        Ok(())
    }

    fn dir_entries(&self, dir: InodeHandle) -> Result<usize, FileError> {
        let inode = self.inodes[self.slot(dir)?].disk;
        if inode.kind != KIND_DIR {
            return Err(FileError::NotDirectory);
        }
        let bytes = inode.size as usize;
        if bytes > BLOCK_SIZE || bytes % DIR_ENTRY_BYTES != 0 {
            return Err(FileError::InvalidInode);
        }
        Ok(bytes / DIR_ENTRY_BYTES)
    }

    fn read_dir_entry(&mut self, dir: InodeHandle, index: usize) -> Result<DirEntry, FileError> {
        let mut bytes = [0; DIR_ENTRY_BYTES];
        if self.inode_read(dir, index * DIR_ENTRY_BYTES, &mut bytes)? != DIR_ENTRY_BYTES {
            return Err(FileError::InvalidInode);
        }
        Ok(DirEntry::decode(&bytes))
    }

    fn write_dir_entry(
        &mut self,
        dir: InodeHandle,
        index: usize,
        entry: DirEntry,
    ) -> Result<(), FileError> {
        let mut bytes = [0; DIR_ENTRY_BYTES];
        entry.encode(&mut bytes);
        self.inode_write(dir, index * DIR_ENTRY_BYTES, &bytes)?;
        Ok(())
    }

    pub fn dir_search(&mut self, dir: InodeHandle, name: &str) -> Result<Option<u32>, FileError> {
        if DirEntry::named(name, 0).is_none() {
            return Err(FileError::InvalidName);
        }
        for index in 0..self.dir_entries(dir)? {
            let entry = self.read_dir_entry(dir, index)?;
            if entry.matches(name) {
                return Ok(Some(entry.inum));
            }
        }
        Ok(None)
    }

    pub fn init_directory(&mut self, dir: InodeHandle, parent: u32) -> Result<(), FileError> {
        let (inum, inode, _) = self.inode_info(dir)?;
        if self.dir_entries(dir)? != 0 || inode.nlink != 0 {
            return Err(FileError::InvalidInode);
        }
        self.inode_position(parent)?;
        let mut entries = [0; 2 * DIR_ENTRY_BYTES];
        DirEntry::named(".", inum)
            .unwrap()
            .encode(&mut entries[..DIR_ENTRY_BYTES]);
        DirEntry::named("..", parent)
            .unwrap()
            .encode(&mut entries[DIR_ENTRY_BYTES..]);
        self.inode_write(dir, 0, &entries)?;
        Ok(())
    }

    pub fn dir_create(
        &mut self,
        dir: InodeHandle,
        name: &str,
        target: InodeHandle,
    ) -> Result<(), FileError> {
        if matches!(name, "." | "..") {
            return Err(FileError::InvalidName);
        }
        let target_slot = self.slot(target)?;
        let (inum, original, _) = self.inode_info(target)?;
        if original.kind == KIND_DIR && (dir == target || original.nlink != 0 || original.size == 0)
        {
            return Err(FileError::InvalidInode);
        }
        let entry = DirEntry::named(name, inum).ok_or(FileError::InvalidName)?;
        let end = self.dir_entries(dir)?;
        let mut vacant = None;
        for index in 0..end {
            let existing = self.read_dir_entry(dir, index)?;
            if existing.matches(name) {
                return Err(FileError::DuplicateName);
            }
            if existing.name[0] == 0 && vacant.is_none() {
                vacant = Some(index);
            }
        }
        let index = vacant.unwrap_or(end);
        if index >= N_DIR_ENTRIES {
            return Err(FileError::DirectoryFull);
        }
        let mut updated = original;
        updated.nlink = updated
            .nlink
            .checked_add(1)
            .ok_or(FileError::InvalidInode)?;
        self.save(target_slot, updated)?;
        if let Err(error) = self.write_dir_entry(dir, index, entry) {
            self.save(target_slot, original)?;
            return Err(error);
        }
        Ok(())
    }

    pub fn dir_remove(&mut self, dir: InodeHandle, name: &str) -> Result<u32, FileError> {
        if matches!(name, "." | "..") || DirEntry::named(name, 0).is_none() {
            return Err(FileError::InvalidName);
        }
        for index in 0..self.dir_entries(dir)? {
            let entry = self.read_dir_entry(dir, index)?;
            if !entry.matches(name) {
                continue;
            }
            let target = self.inode_get(entry.inum)?;
            let result = self.unlink_entry(dir, index, entry, target);
            self.inode_put(target)?;
            result?;
            return Ok(entry.inum);
        }
        Err(FileError::NotFound)
    }

    fn unlink_entry(
        &mut self,
        dir: InodeHandle,
        index: usize,
        entry: DirEntry,
        target: InodeHandle,
    ) -> Result<(), FileError> {
        let target_slot = self.slot(target)?;
        let mut inode = self.inodes[target_slot].disk;
        if inode.kind == KIND_DIR {
            for child in 0..self.dir_entries(target)? {
                let child = self.read_dir_entry(target, child)?;
                if child.name[0] != 0 && !child.matches(".") && !child.matches("..") {
                    return Err(FileError::NotEmpty);
                }
            }
        }
        inode.nlink = inode.nlink.checked_sub(1).ok_or(FileError::InvalidInode)?;
        self.write_dir_entry(dir, index, DirEntry::EMPTY)?;
        if let Err(error) = self.save(target_slot, inode) {
            self.write_dir_entry(dir, index, entry)?;
            return Err(error);
        }
        Ok(())
    }

    pub fn path_lookup(&mut self, path: &str) -> Result<InodeHandle, FileError> {
        if !path.starts_with('/') {
            return Err(FileError::InvalidPath);
        }
        let mut current = self.inode_get(0)?;
        for name in path.split('/').filter(|name| !name.is_empty()) {
            let next = self
                .dir_search(current, name)
                .and_then(|inum| self.inode_get(inum.ok_or(FileError::NotFound)?));
            self.inode_put(current)?;
            current = next?;
        }
        Ok(current)
    }

    pub fn path_parent<'a>(&mut self, path: &'a str) -> Result<(InodeHandle, &'a str), FileError> {
        if !path.starts_with('/') {
            return Err(FileError::InvalidPath);
        }
        let (parent, name) = path
            .trim_end_matches('/')
            .rsplit_once('/')
            .ok_or(FileError::InvalidPath)?;
        if matches!(name, "." | "..") || DirEntry::named(name, 0).is_none() {
            return Err(FileError::InvalidName);
        }
        let parent = self.path_lookup(if parent.is_empty() { "/" } else { parent })?;
        if let Err(error) = self.dir_entries(parent) {
            self.inode_put(parent)?;
            return Err(error);
        }
        Ok((parent, name))
    }

    // 丢弃无引用 inode 和块缓存，以便从设备重新读取。
    pub fn evict_idle(&mut self) -> usize {
        for entry in &mut self.inodes {
            if entry.refs == 0 {
                *entry = CachedInode::EMPTY;
            }
        }
        self.fs.evict_idle(usize::MAX)
    }
}

fn read_index(data: &[u8; BLOCK_SIZE], entry: usize) -> u32 {
    let offset = entry * 4;
    u32::from_le_bytes(data[offset..offset + 4].try_into().unwrap())
}

fn write_index(data: &mut [u8; BLOCK_SIZE], entry: usize, block: u32) {
    let offset = entry * 4;
    data[offset..offset + 4].copy_from_slice(&block.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{block::BlockDevice, layout::SuperBlock, test_disk::TestDisk};

    fn image(data_blocks: u32) -> FileLayer<TestDisk> {
        let sb = SuperBlock::new(32, data_blocks);
        let mut device = TestDisk::new(u64::from(sb.total_blocks));
        let mut bytes = [0; BLOCK_SIZE];
        sb.encode(&mut bytes);
        device.write_block(0, &bytes).unwrap();
        FileLayer::new(FileSystem::open(device).unwrap())
    }

    #[test]
    fn no_space_during_double_indirect_allocation_frees_partial_tree() {
        let mut files = image(2);
        let inode = files.inode_create(KIND_FILE).unwrap();
        assert_eq!(
            files.inode_write(inode, FIRST_DOUBLE * BLOCK_SIZE, b"X"),
            Err(FileError::Fs(FsError::NoSpace)),
        );
        let (_, disk, _) = files.inode_info(inode).unwrap();
        assert_eq!(disk, DiskInode::new(KIND_FILE, 0));
        assert_eq!(files.blocks().count_allocated(true), Ok(0));
        assert_eq!(
            files.inode_write(inode, u32::MAX as usize, b"Y"),
            Err(FileError::TooLarge)
        );
        assert_eq!(files.inode_write(inode, 0, b"Z"), Ok(1));
        files.inode_put(inode).unwrap();
        assert_eq!(files.blocks().count_allocated(true), Ok(0));
        assert_eq!(files.blocks().count_allocated(false), Ok(0));
    }

    #[test]
    fn unlink_reuses_directory_slot_and_hardlink_keeps_inode_alive() {
        let mut files = image(8);
        let root = files.inode_create(KIND_DIR).unwrap();
        files.init_directory(root, 0).unwrap();
        let target = files.inode_create(KIND_FILE).unwrap();
        files.inode_write(target, 0, b"kept").unwrap();
        files.dir_create(root, "a", target).unwrap();
        files.dir_create(root, "b", target).unwrap();
        let size = files.inode_info(root).unwrap().1.size;
        files.dir_remove(root, "a").unwrap();
        assert_eq!(files.inode_info(target).unwrap().1.nlink, 1);

        files.dir_create(root, "c", target).unwrap();
        assert_eq!(files.inode_info(root).unwrap().1.size, size);
        files.inode_put(target).unwrap();
        let alias = files.path_lookup("/b").unwrap();
        let mut bytes = [0; 4];
        assert_eq!(files.inode_read(alias, 0, &mut bytes), Ok(4));
        assert_eq!(&bytes, b"kept");

        files.dir_remove(root, "b").unwrap();
        files.dir_remove(root, "c").unwrap();
        assert_eq!(files.blocks().count_allocated(false), Ok(2));
        files.inode_put(alias).unwrap();
        assert_eq!(files.blocks().count_allocated(false), Ok(1));
        assert_eq!(files.blocks().count_allocated(true), Ok(1));
    }
}
