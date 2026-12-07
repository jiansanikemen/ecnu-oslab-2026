# Lab 6：进程调度与生命周期

## 一、实验目的

在 Lab 5 的用户地址空间和系统调用基础上，将单用户进程扩展为可在双 hart 上运行的多进程系统。实现固定进程表、循环扫描调度、用户态时钟抢占、`fork/exit/wait`、定时睡眠和睡眠锁，验证进程切换、父子地址空间隔离及进程资源回收。

## 二、实验环境

- Ubuntu 24.04.4 LTS
- Rust 1.98.1，目标：`riscv64gc-unknown-none-elf`
- QEMU 8.2.2，`virt` 平台，双 hart、128 MiB 内存
- Node.js 22.23.2，OpenSpec 1.11.0

## 三、主要实现内容

1. **进程表与内核栈。** 在 `process_table.rs` 中设置 32 个固定槽位，用自旋锁保护 PID 分配、父子关系和状态转换。每槽配有独立、按页对齐的 128 KiB 内核栈。申请时先将槽位置为 `Embryo`，待地址空间和上下文初始化完成后再发布为 `Runnable`。
2. **循环扫描与时钟抢占。** 在 `scheduler.rs` 中为每个 hart 保存当前进程号、扫描位置和调度器上下文。偶数槽由 hart 0 运行，奇数槽由 hart 1 运行。主动让出、睡眠和退出先进入过渡状态，切回调度器后再发布最终状态，避免尚在使用的内核栈被重新调度或回收。用户态时钟中断先清除待处理的中断，再让出 CPU。
3. **用户态切换与 `fork`。** 在 `trap_user.rs` 和 `trap_user.S` 中增加 `kernel_tp` 的保存与恢复，确保用户态陷入后 Rust 内核读取到当前 hart 的编号。复用 Lab 5 的地址空间深复制，为子进程构造独立页表、私有数据帧和 mmap 节点。父进程得到子 PID，子进程得到 0，两者从同一条 `ecall` 之后继续执行。
4. **退出、等待与再父化。** 非根进程退出时保留退出码，切回调度器后成为 `Zombie`。父进程成功接收退出码后回收进程槽位和内存资源。退出码地址无效时保留该子进程，允许父进程重试。父进程先退出时，将其子进程交给根进程。
5. **睡眠、唤醒与睡眠锁。** 登记睡眠时先取得进程表锁，再放开保护等待条件的锁。如果唤醒先于实际切换到达，以 `wake_pending` 保留这次唤醒。定时睡眠以 tick 计数器为等待通道，醒来后重新检查截止时间。睡眠锁在竞争时挂起等待者，释放时校验持有者并唤醒同一通道的进程。
6. **系统调用。** 在 `syscall.rs` 中接入字符串打印、整数打印、`getpid`、`fork`、`wait`、`exit` 和 `sleep`。字符串打印先校验并复制用户缓冲区，再获取睡眠锁。独立用户 ELF 中的断言通过后，内核检查调度、回收和锁竞争计数，再输出验收结果。

## 四、实验过程与结果

首先验证了 Lab 5 的继承基线。Lab 6 启动时，两个 hart 各申请 16 个进程槽位，确认 PID 唯一、第 33 次申请失败，全部归还后槽位可以重新使用。用户程序进入后，根进程确认 PID 为 1，并输出 `proczero: hello world!`。

父进程和第一次 fork 的子进程各再调用一次 fork，共产生四个执行流。用户程序验证了父子返回值、栈／堆／mmap 的初始内容以及子进程写入后的隔离。另将 mmap 仓库临时限制为仅剩一个空闲节点，使第二个区间复制失败，确认部分复制的节点、物理帧和子槽位均已回收。

生命周期测试验证了退出码 1234、无效退出码指针下的重试、30 和 12 tick 的定时睡眠，以及孤儿进程由根进程接收并回收。双 hart 实测均发生过调度、主动让出和时钟抢占，最终回收 8 个子进程，其中 1 个经过再父化。空闲物理帧恢复到 31287，空闲 mmap 节点恢复到 254。睡眠锁测试的 4 次访问均完成，且确实发生了竞争睡眠。

内核和用户工程均通过格式检查。用户 ELF 为 64 位 RISC-V，入口为 `0x1000`，反汇编检查确认了 `__switch`、用户 trap 入口、恢复入口、`sfence.vma` 和 `sret`。OpenSpec 严格校验 7 项全部通过。执行 `make clean && make check` 后，关键输出如下：

```text
lab-6 process-table test: PASS
lab-6 fork rollback test: PASS
lab-6 harts: ran=0b11 yielded=0b11 preempted=0b11
lab-6 lifecycle: reaped=8 adopted=1, free frames 31287 -> 31287, mmap nodes 254 -> 254
lab-6 scheduler test: PASS
lab-6 preemption test: PASS
lab-6 fork test: PASS
lab-6 wait-exit test: PASS
lab-6 sleep-wakeup test: PASS
lab-6 sleeplock test: PASS
lab-6 syscall test: PASS
lab-6 check: PASS
```

## 五、实验截图

![Lab 6 双 hart QEMU 运行、父子隔离与进程资源回收](assets/lab6-qemu.png)

![Lab 6 干净构建与自动验收通过](assets/lab6-check.png)

## 六、实验总结

本实验完成了进程从创建、调度、阻塞到退出和回收的完整流程。调度状态的发布时机决定了内核栈何时可安全使用或回收。睡眠条件的检查、通道登记和锁交接需要保持原子性，才能在两个 hart 并发执行时避免丢失唤醒。父子内存内容、失败回滚和回收前后的资源计数分别验证了地址空间隔离与资源所有权的正确性。
