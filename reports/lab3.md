# 实验报告 Lab3：进程管理 —— `spawn`、进程优先级与页表感知系统调用

## 一、实验目标

第五章把“任务”升级为带独立地址空间和父子关系的“进程”，并引入 `fork`/`exec`/`waitpid`。
本实验在模板基础上完成：

1. `sys_spawn(path)`：按名字创建新进程（新地址空间，不复制父进程内存），返回子进程 pid；
2. `sys_set_priority(prio)`：设置当前进程优先级并返回设置后的优先级；
3. 把第四章遗留的存根补齐为页表感知实现：`sys_get_time`、`sys_mmap`、`sys_munmap`。

## 二、设计思路

### 1. `sys_spawn`

与 `fork + exec` 不同，`spawn` 直接按名字从内核内置的 app 数据创建全新进程：

```rust
pub fn sys_spawn(path: *const u8) -> isize {
    let token = current_user_token();
    let path = translated_str(token, path);              // 经页表读用户态路径字符串
    if let Some(data) = get_app_data_by_name(path.as_str()) {
        let task = current_task().unwrap();
        let new_task = Arc::new(TaskControlBlock::new(data)); // 全新地址空间并加入调度
        let new_pid = new_task.pid.0;
        let mut parent_inner = task.inner_exclusive_access();
        parent_inner.children.push(new_task.clone());         // 建立父子关系
        drop(parent_inner);
        new_task.inner_exclusive_access().parent = Some(Arc::downgrade(&task));
        add_task(new_task);
        new_pid as isize
    } else {
        -1
    }
}
```

要点：父进程 `children` 持有子进程 `Arc`，子进程 `parent` 用 `Weak` 反向引用避免循环引用；
最后 `add_task` 把新进程加入 `TaskManager` 的等待队列，等待调度器按时间片调度。

### 2. `sys_set_priority`

`TaskControlBlockInner` 增加 `priority: isize` 字段（新建进程默认 10，`fork` 时子进程继承父进程优先级）：

```rust
pub fn sys_set_priority(prio: isize) -> isize {
    if prio < 2 { return -1; }          // 测试要求：< 2 的优先级非法
    let task = current_task().unwrap();
    task.inner_exclusive_access().priority = prio;
    prio
}
```

`ch5_setprio` 的断言是：对 `2..=isize::MAX` 的合法优先级返回设置后的值，对 `0/1/负数` 返回 -1。
本实现按此语义完成（模板中并未强制要求把调度器改成按优先级的 stride 调度，因此仅记录优先级字段）。

### 3. `sys_get_time` / `sys_mmap` / `sys_munmap`

与 Lab2 相同的语义，适配本章带 PID 的任务结构（通过 `current_task().unwrap().inner_exclusive_access()` 访问 PCB 的 `memory_set`）：

- `sys_get_time`：`get_time_us()` 拆分秒/微秒，拼成 16 字节后经 `translated_byte_buffer` 逐段写入（支持跨页）；
- `sys_mmap`：`len==0`、`port==0`、`port` 含高于 bit2 的位、`start` 非页对齐、区间（向上取整）与已有映射重叠
  均返回 -1；`port` 的 bit0/1/2 分别映射为 `R/W/X` 并始终带 `U`；给定 `start` 成功返回 0，`start==0`
  时从 `0x1_0000_0000` 起找空闲页区间并返回地址；
- `sys_munmap`：`len==0` 或 `start` 非页对齐返回 -1；与已有 `MapArea` 页区间完全一致时 unmap 并回收物理页返回 0，否则 -1。

`MemorySet` 为此新增两个辅助方法：`has_overlap`（区间重叠检查）与 `remove_framed_area`（精确区间移除并 unmap）。

## 三、测试与验证

官方检查器 `check/ch5.py` 的期望：

| 测试程序 | 期望输出 |
| --- | --- |
| `ch2b_hello_world` / `ch2b_power_3/5/7` | `Hello, world from user mode program!`、`Test power_3/5/7 OK!` |
| `ch3b_yield0/1/2` | `Test write A/B/C OK!` |
| `ch3_sleep` / `ch3_sleep1` | `get_time OK!`、`Test sleep OK!`、`Test sleep1 passed!` |
| `ch4_mmap0` / `ch4_mmap3` | `Test 04_1 OK!`、`Test 04_4 test OK!` |
| `ch4_unmap` / `ch4_unmap2` | `Test 04_5 ummap OK!`、`Test 04_6 ummap2 OK!` |
| `ch5_spawn0` | `Test spawn0 OK!` |
| `ch5_spawn1` | `Test wait OK!`、`Test waitpid OK!` |
| `ch5_setprio` | `Test set_priority OK!` |

不得出现 `FAIL: T.T`、`Test sbrk failed!`、`Should cause error, Test 04_2/04_3 fail!`。
（`ch4_mmap1/2` 期望触发访存异常被杀死，因此 `mmap` 的权限位必须真实写入页表。）

## 四、小结与思考

- `spawn` 与 `fork+exec` 的区别在于：前者直接从程序镜像构造新地址空间，不需要复制父进程；
  `children/parent` 的 `Arc/Weak` 组合是父进程能 `waitpid` 子进程退出码的关键。
- 本章任务结构从“全局数组中的裸 TCB”变为“`Arc<TaskControlBlock>` + `UPSafeCell`”，
  所以 mmap/trace 等操作需要走 `inner_exclusive_access()`，并在跨进程时正确释放锁。
- `ch5_usertest` 依次 `spawn` 多个测试程序并等待它们退出，`waitpid` 的阻塞-唤醒路径与前几章的
  时间片调度配合，是本章能全部跑通的基础。
