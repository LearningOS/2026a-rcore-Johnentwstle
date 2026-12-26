# 实验报告 Lab4：文件系统与 I/O —— `fstat`、硬链接 `linkat` 与 `unlinkat`

## 一、实验目标

第六章把 easy-fs 接入内核，进程通过文件描述符表访问文件。本实验在原框架上完成：

1. `sys_fstat(fd, st)`：把文件状态写入用户态的 `Stat` 结构；
2. `sys_linkat(old, new)`：在同一目录下为已有文件创建硬链接（`nlink` 加一）；
3. `sys_unlinkat(name)`：删除目录项（`nlink` 减一，归零时回收数据块与 inode）；
4. 补齐前几章遗留在本章模板中的 `sys_get_time` / `sys_mmap` / `sys_munmap` / `sys_spawn` / `sys_set_priority`，
   使 ch2–ch6 的全部用户程序（fork、exec、spawn、mmap、文件读写、硬链接）在本章内核上都能通过。

## 二、设计思路

### 1. DiskInode 增加硬链接计数

easy-fs 的 `DiskInode` 原本没有链接计数。在 `easy-fs/src/layout.rs` 中利用结构体末尾的填充空间增加 `nlink`：

```rust
pub struct DiskInode {
    pub size: u32,
    pub direct: [u32; INODE_DIRECT_COUNT],
    pub indirect1: u32,
    pub indirect2: u32,
    pub nlink: u16,          // 新增：硬链接计数
    type_: DiskInodeType,
}
```

`nlink` 位于原来的 3 字节填充区内，`size_of::<DiskInode>()` 仍为 128 字节，
`direct/indirect` 的偏移不变，磁盘镜像由 `easy-fs-fuse` 每次重新打包，布局自洽。
`DiskInode::initialize` 把新 inode 的 `nlink` 置为 1。

`EasyFileSystem` 增加两个辅助方法：

- `get_inode_id(block_id, block_offset) -> u32`：由 inode 所在位置反推 inode 号（目录项里存的是 inode 号）；
- `dealloc_inode(inode_id)`：清除 inode bitmap 中对应位，供 `nlink == 0` 时回收 inode。

### 2. `Inode::link` / `Inode::unlink`

`easy-fs/src/vfs.rs` 中 `find_inode_id` 被拆成 `find_inode_id_index`（同时返回目录项下标和 inode 号），
原 `find_inode_id` 复用它。`Inode` 记录自身的 `inode_id`，并新增：

```rust
pub fn link(&self, old_name: &str, new_name: &str) -> bool
pub fn unlink(&self, name: &str) -> bool
```

**link**：要求 `new_name` 不存在、`old_name` 存在；目标 inode 的 `nlink += 1`；
在当前目录末尾追加一个 `DirEntry::new(new_name, old_inode_id)` 的目录项（必要时 `increase_size` 扩容）。

**unlink**：找到目录项下标 `idx`；若它不是最后一个目录项，则把最后一项拷到 `idx` 处并向前收缩目录 `size`；
目标 inode 的 `nlink -= 1`；当 `nlink == 0` 时调用 `clear_size` 回收全部数据/间接块并 `dealloc_inode` 释放 inode。
最后 `block_cache_sync_all()` 写回。

### 3. `fstat`

- `File` trait 增加带默认实现的 `fstat(&self) -> Option<Stat>`（标准输入/输出返回 `None`）；
- `OSInode` 实现该方法：`ino` 取 `Inode::get_inode_id()`，`mode` 按 `is_dir()` 置目录位或文件位，
  `nlink` 取硬链接计数，其余字段补零；
- `sys_fstat(fd, st)`：按 fd 取出 `Arc<dyn File>`，调用 `fstat()`；通过 `translated_byte_buffer`
  把按 `#[repr(C)]` 字节布局的 `Stat` 写入用户地址（可能跨页，所以逐段拷贝，不直接解引用指针）。
  无效 fd 或非常规文件返回 -1。

### 4. `linkat` / `unlinkat` 与跨章存根

- `sys_linkat` / `sys_unlinkat`：用 `translated_str` 从用户空间取路径字符串，调用
  `link_file` / `unlink_file`（`ROOT_INODE.link/unlink` 的包装），成功返回 0，失败 -1。
- `sys_get_time` / `sys_mmap` / `sys_munmap`：沿用 Lab2 的页表感知实现（`TimeVal` 跨页拷贝、
  `port` 仅允许低 3 位、页对齐与重叠检查、精确区间 `munmap`），本章模板的 `MemorySet` 增加
  `has_overlap` 与 `remove_framed_area`；
- `sys_spawn`：读 ELF 数据创建新 `TaskControlBlock`，设置父子关系并加入任务表，返回子进程 pid；
- `sys_set_priority`：`prio < 2` 返回 -1，否则记录到当前任务并返回 `prio`。

## 三、测试与验证

官方检查器 `check/ch6.py` 的期望包括：

| 测试程序 | 期望输出 |
| --- | --- |
| `ch6_file0` | `Test file0 OK!`（创建/写/读/关闭） |
| `ch6_file1` | `Test fstat OK!` |
| `ch6_file2` | `Test link OK!`（硬链接共享 inode 与数据） |
| `ch6_file3` | `Test mass open/unlink OK!`（反复 open/unlink 后资源正确回收） |
| `ch6b_filetest_simple` | `file_test passed!` |
| ch5/ch4/ch3/ch2 相关 | spawn/wait/waitpid、mmap/unmap、sbrk、fork/exec、sleep、trace 等期望全部保留 |

并且输出中**不得出现** `FAIL: T.T`、`Test sbrk failed!`、`Should cause error, Test 04_2/04_3 fail!`。

## 四、小结与思考

- 文件系统的“硬链接”本质是目录项指向同一 inode：在目录项层面增加/删除记录，并用 `nlink`
  维持引用计数，就能保证数据块只在最后一个链接被删时释放。
- `fstat` 要把内核结构写回用户内存，仍然必须走页表翻译；用字节级拷贝可以避免跨页指针解引用问题。
- 回收 inode 时需要同时释放数据块和 inode bitmap 位，否则 `mass open/unlink` 这类循环测试很快会耗尽资源。
