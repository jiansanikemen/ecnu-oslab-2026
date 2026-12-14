# Lab 7：文件系统磁盘管理

本实验在 Lab 6 的双 hart 内核上接入 VirtIO 块设备、块缓冲、超级块和 inode／数据块位图。磁盘块为 4 KiB，对应 8 个 VirtIO sector。

- `tools/mkfs.rs`、`src/layout.rs`：生成镜像并定义五段磁盘布局。
- `src/virtio.rs`、`src/plic.rs`：提交块读写请求并确认磁盘中断。
- `src/buffer.rs`：管理 8 个缓存槽，保护仍被引用的块，同步写盘并按最近使用顺序回收空闲槽。
- `src/fs.rs`、`src/disk_syscall.rs`：校验超级块和设备容量，持久化位图修改，处理 14–24 号系统调用和每个进程的缓冲引用。
- `user/src/main.rs`、`user/src/disk_tests.rs`：运行 Lab 6 回归和 Lab 7 磁盘测试。

在本目录执行：

```sh
cargo fmt --check
(cd user && cargo fmt --check)
cargo test --lib --target "$(rustc -vV | sed -n 's/^host: //p')"
make clean && make check
```

`make check` 检查双 hart QEMU 输出、镜像中的用户写入和两张位图。成功时输出 `lab-7 check: PASS`。`make qemu` 可交互观察同一份用户测试，按 `Ctrl+A` 后松开，再按 `X` 退出。

`make disk`、`make qemu` 和 `make check` 都会重新生成本地的 `disk.img`。如果要保留某次测试后的镜像，请先保存副本。
