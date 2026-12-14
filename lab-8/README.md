# Lab 8：inode、目录与绝对路径

在 Lab 7 的真实 VirtIO 磁盘和块缓冲上实现文件 inode、目录项与绝对路径。用户程序在 Lab 6／7 回归完成后，通过 25 号实验调用触发文件层自检。该调用不接收用户地址。

- `src/ondisk.rs`、`tools/mkfs.rs`：定义磁盘格式并创建根目录与两个示例文件。
- `src/file.rs`：管理 inode 缓存、引用和链接。用直接、一级间接和二级间接索引支持跨块读写、稀疏文件和块回收。单块目录支持名称查找、插入、删除和绝对路径解析。
- `src/disk_syscall.rs`、`src/lab8_test.rs`：在 Lab 7 的全局磁盘睡眠锁下接入并验证文件层。
- `scripts/check.sh`：先验收首次启动，再用同一个镜像启动第二次，从磁盘读回首次写入的文件。

在仓库根目录运行 `openspec validate --all --strict --no-interactive`。在本目录运行：

```sh
cargo fmt --check
(cd user && cargo fmt --check)
cargo test --lib --target "$(rustc -vV | sed -n 's/^host: //p')"
make clean && make check
```

预期看到 `lab-8 flush readback test: PASS`、`lab-8 reboot persistence test: PASS` 和最终的 `lab-8 check: PASS`。

`make qemu` 会重新生成镜像，适合观察首次启动。手工验证重启时，在第二轮直接复用现有镜像：

```sh
qemu-system-riscv64 -machine virt -bios none -kernel kernel-qemu.elf -m 128M -smp 2 \
  -nographic -global virtio-mmio.force-legacy=true \
  -drive file=disk.img,if=none,format=raw,id=x0 \
  -device virtio-blk-device,drive=x0,bus=virtio-mmio-bus.0
```

按 `Ctrl+A`，松开后按 `X` 退出。两轮之间保留原镜像。
