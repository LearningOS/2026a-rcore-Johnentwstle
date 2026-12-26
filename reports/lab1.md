# 实验报告 Lab1：多道程序与分时多任务 —— 实现 `sys_trace` 系统调用

## 一、实验目标

在第三章「多道程序与分时多任务」内核的基础上，实现 `sys_trace`（系统调用号 410），支持用户程序通过一次系统调用：

1. **TraceRequest::Read（请求 0）**：读取给定用户地址处的 1 个字节并返回；
2. **TraceRequest::Write（请求 1）**：向给定用户地址写入 1 个字节；
3. **TraceRequest::Syscall（请求 2）**：查询当前任务对某个系统调用号的调用次数。

官方测试程序 `ch3_trace.rs` 的约束（摘录）：

```rust
assert!(3 <= count_syscall(SYSCALL_GETTIMEOFDAY));
assert_eq!(2, count_syscall(SYSCALL_TRACE));   // 注意这次 sys_trace 调用本身也计入
assert_eq!(0, count_syscall(SYSCALL_WRITE));
assert!(0 < count_syscall(SYSCALL_YIELD));
assert_eq!(0, count_syscall(SYSCALL_EXIT));
...
assert_eq!(Some(111), trace_read(&var as *const u8));
write_const(&var, (t1 ^ t2 ^ t3 ^ t4 ^ t5) as u8);
assert_eq!(..., unsafe { core::ptr::read_volatile(&var) });
assert!(None != trace_read(main as *const _));
```

从测试可以反推出几个关键语义：

- 计数是**按任务（进程）隔离**的，并且**包含本次 `sys_trace` 调用自身**；
- `sys_trace` 读/写的是用户地址空间里的地址（`var` 在用户栈上，`main` 在用户代码段）；
- `trace_read` 约定：内核返回 `-1` 表示失败（用户库将其映射为 `None`），否则返回读到的字节值。

## 二、设计思路

### 1. 每个任务维护一张系统调用计数表

在 `config.rs` 中增加常量：

```rust
/// the max syscall id that can be traced
pub const MAX_SYSCALL_NUM: usize = 500;
```

在任务控制块 `TaskControlBlock` 中增加字段：

```rust
#[derive(Copy, Clone)]
pub struct TaskControlBlock {
    pub task_status: TaskStatus,
    pub task_cx: TaskContext,
    /// The syscall count of the task, indexed by syscall id
    pub syscall_count: [u32; MAX_SYSCALL_NUM],
}
```

`TaskManager` 初始化时把每个任务的计数表清零。因为 ch3 中 TCB 是 `Copy` 的数组元素，`[u32; 500]` 也是 `Copy`，不需要额外堆分配。

### 2. 在系统调用分发入口统一计数

`syscall/mod.rs` 的 `syscall()` 是所有系统调用的唯一入口，在 `match` 之前先给当前任务的对应计数加一：

```rust
pub fn syscall(syscall_id: usize, args: [usize; 3]) -> isize {
    increment_syscall_count(syscall_id);
    match syscall_id {
        SYSCALL_WRITE => sys_write(args[0], args[1] as *const u8, args[2]),
        SYSCALL_EXIT => sys_exit(args[0] as i32),
        SYSCALL_YIELD => sys_yield(),
        SYSCALL_GET_TIME => sys_get_time(args[0] as *mut TimeVal, args[1]),
        SYSCALL_TRACE => sys_trace(args[0], args[1], args[2]),
        _ => panic!("Unsupported syscall_id: {}", syscall_id),
    }
}
```

由于计数发生在分发之前，`sys_trace` 自身也会被计入，这与测试程序中
“`count_syscall(SYSCALL_TRACE) == 2`（第一次查询 gettimeofday + 这一次查询自身）”的断言一致。

`TaskManager` 上的两个内部方法通过 `self.inner.exclusive_access()` 访问当前任务：

```rust
fn increment_syscall_count(&self, syscall_id: usize) {
    let mut inner = self.inner.exclusive_access();
    let current = inner.current_task;
    if syscall_id < MAX_SYSCALL_NUM {
        inner.tasks[current].syscall_count[syscall_id] += 1;
    }
}

fn get_current_syscall_count(&self, syscall_id: usize) -> u32 {
    let inner = self.inner.exclusive_access();
    let current = inner.current_task;
    if syscall_id < MAX_SYSCALL_NUM {
        inner.tasks[current].syscall_count[syscall_id]
    } else {
        0
    }
}
```

越界的 `syscall_id` 直接忽略计数、查询返回 0，避免数组越界。

### 3. `sys_trace` 本体

第三章还没有每个应用的独立地址空间（所有任务共享内核地址空间、应用被静态装入），因此用户地址可以直接解引用。实现如下：

```rust
pub fn sys_trace(trace_request: usize, id: usize, data: usize) -> isize {
    match trace_request {
        0 => unsafe { (id as *const u8).read_volatile() as isize },
        1 => {
            unsafe { (id as *mut u8).write_volatile(data as u8) };
            0
        }
        2 => get_current_syscall_count(id) as isize,
        _ => -1,
    }
}
```

- 请求 0：`read_volatile` 读取 1 字节，返回 0..=255，与用户库 `trace_read` 的 `-1 => None` 约定兼容；
- 请求 1：`write_volatile` 写入低 8 位，返回 0；
- 请求 2：返回查询到的计数（包含本次调用）；
- 其他请求号：返回 -1。

这里使用 `read_volatile / write_volatile` 是为了防止编译器把对用户内存的访问优化掉或与用户侧代码做不恰当的重排。

## 三、测试与验证

官方检查器（rCore-Tutorial-Checker，`check/ch3.py`）对 ch3 的期望输出为：

| 测试程序 | 期望输出 |
| --- | --- |
| `ch3_sleep` | `get_time OK! <n>`、`Test sleep OK!` |
| `ch3_sleep1` | `current time_msec = <n>`、`time_msec = <n> after sleeping <n> ticks, delta = <n>ms!`、`Test sleep1 passed!` |
| `ch3_trace` | `string from task trace test`、`Test trace OK!` |

其中 `ch3_sleep` / `ch3_sleep1` 依赖 `sys_get_time` 与 `sys_yield`（第三章模板自带），
`ch3_trace` 即本实验实现的 `sys_trace`。按检查器流程提交到 `ch3` 分支后由 Actions 自动评测。

## 四、小结与思考

- `sys_trace` 把“系统调用”本身变成了可观测对象：计数放在任务控制块里、在分发入口统一累加，是最自然的实现位置，也保证了“本次调用自身计入”的语义。
- 第三章没有独立地址空间，用户指针可以直接访问；但这也意味着内核无法区分“用户地址”和“内核地址”。这个问题在第四章引入地址空间后，通过页表翻译与权限检查得到了正确解决（见 Lab2 的 `sys_trace` 重写）。
- 计数表固定为 500 项，占用每个 TCB 约 2 KiB，对 ch3 的 16 个任务完全可接受；如果系统调用号更大，应改用 `BTreeMap` 等稀疏结构。
