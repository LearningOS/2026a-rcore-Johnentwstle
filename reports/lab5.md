# 实验报告 Lab5：并发与同步 —— 死锁检测与完整进程/文件能力补齐

## 一、实验目标

第八章引入线程、互斥量、信号量、条件变量等同步原语后，结束前需要完成：

1. `sys_enable_deadlock_detect(enabled)`：为当前进程开启/关闭死锁检测；
2. 在互斥量加锁、信号量 down 的阻塞路径上做死锁检测：检测到死锁时系统调用返回 `-0xdead`，
   而不是永远阻塞；
3. 补齐前几章遗留的存根：`sys_get_time`、`sys_mmap`、`sys_munmap`、`sys_spawn`、`sys_set_priority`、
   `sys_fstat`、`sys_linkat`、`sys_unlinkat`，以及 `sys_sbrk` 的堆区支持，
   使 ch2–ch8 的全部用户程序（多线程、哲学家就餐、race-adder、条件变量、管道、文件、fork 等）在本章内核上通过。

## 二、设计思路

### 1. 死锁检测模型（`os/src/sync/deadlock.rs`）

采用资源分配图/可完成性迭代的判定：检测时收集

- 当前进程 `mutex_list` 中每个互斥锁的 `(free, holders, waiters)`；
- `semaphore_list` 中每个信号量的 `(free_count, holders, waiters)`；
- 任务表中各任务的运行状态。

把**当前任务即将阻塞的请求**作为一条待满足的边加入图，然后从“不等待任何资源的任务可以执行完成并释放其持有的
全部资源”出发做不动点迭代：每轮把所有已释放资源能满足其请求的任务标记为可完成，并把它持有的资源标记为可释放，
直到没有新任务可以完成。若最终当前任务仍不可完成，说明它依赖的环无法被打破，判定为死锁。

相比单纯 wait-for 环检测，这个模型对**多实例信号量**更准确：`ch8_deadlock_sem1` 中确实形成环会返回 `-0xdead`；
而 `ch8_deadlock_sem2` 中仍有 runnable 线程最终会释放另一个实例，迭代能判定“可完成”，不会误报。
资源与任务身份用对象地址（`Arc::as_ptr` / `self as *const _ as usize`）作为键。

对外接口：

```rust
pub fn is_enabled() -> bool;
pub fn would_deadlock(pending: PendingRequest, requester: TaskId) -> bool;
```

### 2. 互斥量与信号量的持有者跟踪

- `Mutex` trait 的 `lock()` 改为返回 `bool`（`false` 表示检测到死锁）；新增 `deadlock_id()` / `deadlock_state()`；
- `MutexSpin` 与 `MutexBlocking` 增加 owner/waiters 跟踪；`MutexBlocking::unlock` 唤醒等待者时把 owner 立即转移给被唤醒任务；
  `MutexSpin::lock` 在进入自旋前登记 waiter、获得锁后清除；
- `SemaphoreInner` 增加每任务持有计数 `holders`：`down() -> bool` 在 `count <= 0` 时若检测开启则先问 `would_deadlock`，
  死锁则**不扣减计数、不入队**直接返回 `false`；`up()` 在唤醒等待者时同步转移持有记录，否则释放当前任务的持有计数。

### 3. 系统调用层

- `sys_mutex_lock` / `sys_semaphore_down`：`lock()/down()` 返回 `false` 时返回 `-0xdead`；
- `sys_enable_deadlock_detect(enabled)`：写当前进程 PCB 的 `deadlock_detect_enabled`，返回 0；
- `sys_sbrk`：在 PCB 中维护 `heap_bottom` / `program_brk`，通过 `MemorySet::shrink_to/append_to` 扩缩堆；
  `from_elf` 在用户空间加入从 `USER_HEAP_BASE`（0x3000_0000）开始的零长度 R|W|U 堆区，避开 mmap 测试地址与用户栈；
- `sys_get_time` / `sys_mmap` / `sys_munmap`：页表感知实现，语义与 Lab2 相同；
- `sys_spawn`：读 ELF 后 `ProcessControlBlock::spawn` 创建子进程（默认 fd 0/1/2），挂入父子关系，返回 pid；
- `sys_set_priority`：`prio < 2` 返回 -1，否则记录并返回 `prio`；
- `sys_fstat` / `sys_linkat` / `sys_unlinkat`：与 Lab4 相同的文件状态/硬链接实现；
  ch8 的 `easy-fs` 中 `DiskInode` 同样增加了 `nlink` 字段，并新增 `Inode::link/unlink` 与 `EasyFileSystem::dealloc_inode`。

### 4. PCB 与地址空间辅助

- `ProcessControlBlockInner` 增加 `heap_bottom`、`program_brk`、`deadlock_detect_enabled`、`priority`；
  `exec` 重置堆/brk，`fork` 继承堆/brk/priority 且新进程关闭死锁检测；
- `MemorySet` 增加 `has_overlap`、`remove_framed_area`（精确匹配区间，unmap 并 `sfence.vma`）；
- `File` trait 增加默认 `stat()`，`OSInode` 根据 inode 号、`nlink`、是否目录填充 `Stat`。

## 三、测试与验证

官方检查器 `check/ch8.py` 的期望（ch8 会运行 ch2–ch8 全部用户程序）：

| 测试程序 | 期望输出 |
| --- | --- |
| `ch8b_threads` / `ch8b_threads_arg` | `threads test passed!` / `threads with arg test passed!` |
| `ch8b_mpsc_sem` | `mpsc_sem passed!` |
| `ch8b_phil_din_mutex` | `philosopher dining problem with mutex test passed!` |
| `ch8b_race_adder_mutex_spin` | `race adder using spin mutex test passed!` |
| `ch8b_sync_sem` / `ch8b_test_condvar` | `sync_sem passed!` / `test_condvar passed!` |
| `ch7b_pipetest` | `pipetest passed!` |
| `ch8_deadlock_mutex1` | `deadlock test mutex 1 OK!` |
| `ch8_deadlock_sem1` / `ch8_deadlock_sem2` | `deadlock test semaphore 1/2 OK!` |
| ch6b/ch5b/ch4b/ch3b/ch2b | 文件、fork、sbrk、yield、power 等期望全部保留 |

且不得出现 `FAIL: T.T`、`Test sbrk failed!`、`Should cause error, Test 04_2/04_3 fail!`。

## 四、小结与思考

- 死锁检测的关键在于“哪些任务一定能完成”：把不等待资源的任务及其持有的资源视为可释放，做不动点迭代，
  能正确处理多实例信号量（sem2 不应误报）；如果只找 wait-for 环，会把“环上还有别的可运行线程来释放资源”的情况误判。
- 检测到死锁时必须在真正阻塞/扣减资源**之前**返回错误，否则锁状态或信号量计数会被破坏。
- 本章的 `nlink` 使用 `u32`，`DiskInode` 大小变为 132 字节，因此 `fs.img` 必须用修改后的 easy-fs 重新打包；
  CI 评测流程会在 `easy-fs-fuse` 中重新生成镜像，天然满足这一点。
