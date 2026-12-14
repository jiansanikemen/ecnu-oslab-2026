use crate::virtio::VirtioBlock;
use lab7_disk::file::{FileError, FileLayer, InodeHandle};
use lab7_disk::layout::BLOCK_SIZE;
use lab7_disk::ondisk::{INDEX_ENTRIES, KIND_DIR, KIND_FILE, N_DIRECT, N_INDIRECT1};

type Files = FileLayer<VirtioBlock>;
type TestError = (&'static str, Option<FileError>);
type TestResult<T> = Result<T, TestError>;

const DIRECT_EDGE: usize = N_DIRECT * BLOCK_SIZE - 2;
const DOUBLE_EDGE: usize = (N_DIRECT + N_INDIRECT1 * INDEX_ENTRIES) * BLOCK_SIZE - 2;

trait At<T> {
    fn at(self, step: &'static str) -> TestResult<T>;
}

impl<T> At<T> for Result<T, FileError> {
    fn at(self, step: &'static str) -> TestResult<T> {
        self.map_err(|error| (step, Some(error)))
    }
}

fn require(ok: bool, step: &'static str) -> TestResult<()> {
    if ok {
        Ok(())
    } else {
        Err((step, None))
    }
}

fn verify_bytes(
    fs: &mut Files,
    inode: InodeHandle,
    offset: usize,
    expected: &[u8],
) -> TestResult<()> {
    let mut bytes = [0; 32];
    let n = fs
        .inode_read(inode, offset, &mut bytes[..expected.len()])
        .at("read file bytes")?;
    require(
        n == expected.len() && &bytes[..n] == expected,
        "unexpected file bytes",
    )
}

fn verify_path(fs: &mut Files, name: &str, offset: usize, expected: &[u8]) -> TestResult<()> {
    let inode = fs.path_lookup(name).at("look up file")?;
    let result = verify_bytes(fs, inode, offset, expected);
    fs.inode_put(inode).at("put looked-up file")?;
    result
}

fn counts(fs: &mut Files) -> TestResult<(u32, u32)> {
    let inode = fs
        .blocks()
        .count_allocated(false)
        .map_err(FileError::from)
        .at("count inodes")?;
    let data = fs
        .blocks()
        .count_allocated(true)
        .map_err(FileError::from)
        .at("count blocks")?;
    Ok((inode, data))
}

fn check_root(fs: &mut Files) -> TestResult<InodeHandle> {
    let root = fs.inode_get(0).at("get root")?;
    let (_, inode, _) = fs.inode_info(root).at("root info")?;
    require(
        inode.kind == KIND_DIR && inode.nlink == 2,
        "root kind or link count",
    )?;
    for (name, inum) in [(".", 0), ("..", 0), ("ABCD.txt", 1), ("abcd.txt", 2)] {
        require(
            fs.dir_search(root, name).at("find seeded entry")? == Some(inum),
            "seeded entry mismatched",
        )?;
    }
    verify_path(fs, "/ABCD.txt", 0, b"This is ABCD.txt from Lab 8.\n")?;
    verify_path(fs, "/abcd.txt", 0, b"This is abcd.txt from Lab 8.\n")?;
    println!("lab-8 mkfs root test: PASS");
    Ok(root)
}

fn check_reclaim(fs: &mut Files) -> TestResult<()> {
    let before = counts(fs)?;
    let one = fs
        .inode_create(KIND_FILE)
        .at("create first temporary inode")?;
    let two = fs
        .inode_create(KIND_FILE)
        .at("create second temporary inode")?;
    let dup = fs.inode_dup(one).at("duplicate inode handle")?;
    require(one == dup, "duplicated handle must name the same slot")?;
    fs.inode_put(one).at("drop first reference")?;
    require(
        counts(fs)? == (before.0 + 2, before.1),
        "first put reclaimed a live inode",
    )?;
    fs.inode_put(dup).at("drop last duplicate reference")?;
    fs.inode_put(two).at("drop second temporary inode")?;
    require(counts(fs)? == before, "last put did not reclaim inode bits")?;
    println!("lab-8 inode lifecycle test: PASS");

    let sparse = fs.inode_create(KIND_FILE).at("create sparse inode")?;
    write_edges(fs, sparse)?;
    verify_bytes(fs, sparse, 0, &[0; 8])?;
    require(
        counts(fs)? == (before.0 + 1, before.1 + 8),
        "unexpected sparse data/index allocation count",
    )?;
    fs.inode_put(sparse).at("reclaim sparse inode")?;
    require(counts(fs)? == before, "data or index blocks were not freed")?;
    println!("lab-8 block reclaim test: PASS");
    Ok(())
}

fn write_edges(fs: &mut Files, inode: InodeHandle) -> TestResult<()> {
    require(
        fs.inode_write(inode, DIRECT_EDGE, b"DIRE")
            .at("write direct/indirect boundary")?
            == 4,
        "short direct write",
    )?;
    require(
        fs.inode_write(inode, DOUBLE_EDGE, b"DOUB")
            .at("write indirect/double boundary")?
            == 4,
        "short double write",
    )?;
    verify_bytes(fs, inode, DIRECT_EDGE, b"DIRE")?;
    verify_bytes(fs, inode, DOUBLE_EDGE, b"DOUB")
}

fn check_files(fs: &mut Files, root: InodeHandle) -> TestResult<()> {
    let small = fs.inode_create(KIND_FILE).at("create small file")?;
    require(
        fs.inode_write(small, BLOCK_SIZE - 2, b"EDGE")
            .at("write simple block boundary")?
            == 4,
        "short simple write",
    )?;
    verify_bytes(fs, small, BLOCK_SIZE - 2, b"EDGE")?;
    fs.dir_create(root, "small.txt", small)
        .at("link small file")?;
    fs.inode_put(small).at("put small file")?;

    let large = fs.inode_create(KIND_FILE).at("create indexed file")?;
    write_edges(fs, large)?;
    fs.dir_create(root, "large.bin", large)
        .at("link indexed file")?;
    fs.inode_put(large).at("put indexed file")?;
    println!("lab-8 direct-indirect test: PASS");
    Ok(())
}

fn check_directory(fs: &mut Files, root: InodeHandle) -> TestResult<()> {
    let before = counts(fs)?;
    let temp = fs
        .inode_create(KIND_FILE)
        .at("create temp directory target")?;
    let (inum, _, _) = fs.inode_info(temp).at("temp inode info")?;
    fs.dir_create(root, "temp.txt", temp)
        .at("insert temp directory entry")?;
    require(
        fs.dir_search(root, "temp.txt").at("lookup temp entry")? == Some(inum),
        "temp entry missing",
    )?;
    require(
        fs.dir_create(root, "temp.txt", temp) == Err(FileError::DuplicateName),
        "duplicate name accepted",
    )?;
    require(
        fs.dir_remove(root, ".") == Err(FileError::InvalidName),
        "removed special entry",
    )?;
    require(
        fs.dir_remove(root, "temp.txt").at("unlink temp")? == inum,
        "unlinked wrong inode",
    )?;
    require(
        fs.dir_search(root, "temp.txt")
            .at("look up removed entry")?
            .is_none(),
        "entry survived unlink",
    )?;
    require(
        counts(fs)? == (before.0 + 1, before.1),
        "unlink freed an inode with a live handle",
    )?;
    fs.inode_put(temp).at("put unlinked file")?;
    require(
        counts(fs)? == before,
        "unlinked inode did not get reclaimed",
    )?;
    println!("lab-8 directory test: PASS");
    Ok(())
}

fn check_path(fs: &mut Files, root: InodeHandle) -> TestResult<()> {
    let dir = fs.inode_create(KIND_DIR).at("create nested directory")?;
    fs.init_directory(dir, 0)
        .at("initialize directory entries")?;
    fs.dir_create(root, "AAA", dir)
        .at("link nested directory")?;
    let file = fs.inode_create(KIND_FILE).at("create nested file")?;
    require(
        fs.inode_write(file, 0, b"nested").at("write nested file")? == 6,
        "short nested write",
    )?;
    fs.dir_create(dir, "BBB", file).at("link nested file")?;
    fs.inode_put(file).at("put nested file")?;
    fs.inode_put(dir).at("put nested directory")?;
    require(
        fs.dir_remove(root, "AAA") == Err(FileError::NotEmpty),
        "removed nonempty directory",
    )?;
    verify_path(fs, "/AAA/BBB", 0, b"nested")?;
    verify_path(fs, "////ABCD.txt", 0, b"This is ABCD.txt from Lab 8.\n")?;
    let refs = fs.inode_info(root).at("root refs before invalid paths")?.2;
    for _ in 0..40 {
        require(
            fs.path_lookup("/missing") == Err(FileError::NotFound),
            "missing path accepted",
        )?;
        require(
            fs.path_lookup("/ABCD.txt/child") == Err(FileError::NotDirectory),
            "ordinary file used as directory",
        )?;
    }
    require(
        fs.path_lookup("AAA/BBB") == Err(FileError::InvalidPath),
        "relative path accepted",
    )?;
    require(
        fs.inode_info(root).at("root refs after invalid paths")?.2 == refs,
        "invalid path leaked a root reference",
    )?;
    let (parent, name) = fs.path_parent("/AAA/BBB").at("split parent path")?;
    require(
        name == "BBB" && fs.dir_search(parent, name).at("search parent")?.is_some(),
        "wrong path parent",
    )?;
    fs.inode_put(parent).at("put parent")?;
    println!("lab-8 absolute path test: PASS");
    Ok(())
}

fn verify_persisted(fs: &mut Files) -> TestResult<()> {
    verify_path(fs, "/small.txt", BLOCK_SIZE - 2, b"EDGE")?;
    verify_path(fs, "/large.bin", DIRECT_EDGE, b"DIRE")?;
    verify_path(fs, "/large.bin", DOUBLE_EDGE, b"DOUB")?;
    verify_path(fs, "/AAA/BBB", 0, b"nested")
}

pub fn run(fs: &mut Files) -> TestResult<()> {
    let root = check_root(fs)?;
    match fs.dir_search(root, "large.bin").at("identify test phase")? {
        Some(_) => {
            fs.inode_put(root).at("put root on reboot")?;
            verify_persisted(fs)?;
            println!("lab-8 reboot persistence test: PASS");
        }
        None => {
            require(counts(fs)? == (3, 3), "fresh image bitmaps are wrong")?;
            check_reclaim(fs)?;
            check_files(fs, root)?;
            check_directory(fs, root)?;
            check_path(fs, root)?;
            fs.inode_put(root).at("put root before clearing caches")?;
            require(fs.evict_idle() > 0, "test did not evict cached disk bytes")?;
            verify_persisted(fs)?;
            println!("lab-8 flush readback test: PASS");
        }
    }
    Ok(())
}
