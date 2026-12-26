# 实验报告 Lab2：地址空间 —— 页表感知的系统调用与 `mmap`/`munmap`

## 一、实验目标

第四章为每个应用引入了独立的地址空间（`MemorySet` + SV39 页表）。内核不能再用裸指针直接读写用户内存，
本章要完成：

1. 用页表翻译重写 `sys_get_time`（`TimeVal` 可能被两个页拆开）；
2. 实现页表感知的 `sys_trace`（读/写用户内存 1 字节、查询系统调用计数），
   对未映射地址、无权限地址必须返回 `-1` 而不是崩溃；
3. 实现 `sys_mmap` 与 `sys_munmap`，支持匿名内存映射的创建、权限控制与按区间解除映射。

## 二、设计思路

### 1. `sys_get_time`：跨页写入

`translated_byte_buffer(token, ptr, len)` 把用户地址区间按页切开，返回若干可写的物理页切片。
把 `TimeVal { sec, usec }` 按小端字节序拼成 16 字节后，依次拷贝进各个切片：

```rust
let us = get_time_us();
let sec = us / 1_000_000;
let usec = us % 1_000_000;
let mut all = [0u8; core::mem::size_of::<TimeVal>()];
all[..8].copy_from_slice(&sec.to_le_bytes());
all[8..].copy_from_slice(&usec.to_le_bytes());
let buffers = translated_byte_buffer(current_user_token(), ts as *const u8, all.len());
let mut written = 0usize;
for buffer in buffers {
    let n = buffer.len();
    buffer.copy_from_slice(&all[written..written + n]);
    written += n;
}
0
```

这样无论 `ts` 是否跨页都能正确写入。

### 2. `sys_trace`：按页面权限读写

核心是 `MemorySet::translate(vpn)` 查当前任务的用户页表，得到 PTE 后：

- `!pte.is_valid()` → 返回 -1；
- 读请求要求 PTE 含 `R` 位，写请求要求含 `W` 位（映射权限由 `mmap` 的 port 位控制，只读页写入必须失败）；
- 通过 `ppn << 12 | page_offset` 计算物理地址并读写 1 字节。

```rust
fn trace_current(&self, addr: usize, write: bool, data: u8) -> isize {
    let inner = self.inner.exclusive_access();
    let task = &inner.tasks[inner.current_task];
    let va = VirtAddr::from(addr);
    match task.memory_set.translate(va.floor()) {
        Some(pte) => {
            if !pte.is_valid() { return -1; }
            let flags = pte.flags();
            if write {
                if !flags.contains(PTEFlags::W) { return -1; }
            } else if !flags.contains(PTEFlags::R) {
                return -1;
            }
            let byte_ptr = (pte.ppn().0 << 12 | va.page_offset()) as *mut u8;
            unsafe {
                if write { byte_ptr.write_volatile(data); 0 }
                else { byte_ptr.read_volatile() as isize }
            }
        }
        None => -1,
    }
}
```

内核地址（如 `0x80200000`）不在用户页表里，`translate` 返回 `None`，因此返回 -1——这正好满足
`ch4_trace1` 的 `trace_read(0x80200000) == None` 断言。另外，用户态地址必须是 SV39 低半区规范地址
（小于 `2^38`）：对于 `isize::MAX` 这类非规范高地址，软件页表遍历的 VPN 索引会回绕命中 trampoline 页表项，
所以入口处先判断 `addr >= (1 << 38)` 直接返回 -1。系统调用计数机制沿用 Lab1（在分发入口计数）。

### 3. `sys_mmap`

规则（由 `ch4_mmap0/1/2/3` 与 `ch4_unmap*` 测试归纳）：

- `len == 0` → -1；
- `port` 只允许低 3 位（bit0=R、bit1=W、bit2=X），为 0 或带高位 → -1；
- `start != 0` 时必须页对齐；映射区间 `[start, start + ceil_page(len))` 不得与已有任何映射重叠，否则 -1；
- `start == 0` 时由内核扫描一段空闲区间；
- 给定 `start` 成功返回 0；`start == 0` 时返回分配的起始地址；
- 用 `MapArea(MapType::Framed, MapPermission::U | 按 port 位)` 插入 `MemorySet`，
  `insert_framed_area` 会逐页分配物理帧并写页表。

`MemorySet` 新增两个方法：

```rust
pub fn has_overlap(&self, start_vpn: VirtPageNum, end_vpn: VirtPageNum) -> bool {
    self.areas.iter().any(|area| {
        let a_start = area.vpn_range.get_start();
        let a_end = area.vpn_range.get_end();
        a_start < end_vpn && start_vpn < a_end
    })
}

pub fn remove_framed_area(&mut self, start_va: VirtAddr, end_va: VirtAddr) -> Option<()> {
    let start_vpn = start_va.floor();
    let end_vpn = end_va.ceil();
    let idx = self.areas.iter().position(|area| {
        area.vpn_range.get_start() == start_vpn && area.vpn_range.get_end() == end_vpn
    })?;
    let mut area = self.areas.remove(idx);
    area.unmap(&mut self.page_table);
    Some(())
}
```

权限映射关系：`port & 1` → `R`，`port & 2` → `W`，`port & 4` → `X`，并始终加 `U`。
因此 `prot = 2`（只写）会生成 RISC-V 非法的“W 而无 R”PTE，`ch4_mmap2` 读该页时触发缺页/访存异常被杀死；
`prot = 1`（只读）写该页时同样异常——这正是 `mmap1/mmap2` 期望的结果。

### 4. `sys_munmap`

- `len == 0` 或 `start` 非页对齐 → -1；
- 只有与某个已映射 `MapArea` 的页区间**完全一致**时才移除该区域并 `unmap` 回收物理帧，返回 0；
- 否则返回 -1（`ch4_unmap2` 的 `munmap(start, len+1)` 与 `munmap(start+1, len-1)` 都必须失败）。

## 三、测试与验证

官方检查器 `check/ch4.py` 的期望：

| 测试程序 | 期望输出 / 行为 |
| --- | --- |
| `ch4_mmap0` | `Test 04_1 OK!`（映射后可读写） |
| `ch4_mmap3` | `Test 04_4 test OK!`（4 种非法参数都返回 -1） |
| `ch4_unmap` | `Test 04_5 ummap OK!`（解除映射后可重新映射相邻区间，并整体读写一致） |
| `ch4_unmap2` | `Test 04_6 ummap2 OK!`（非精确区间返回 -1） |
| `ch4_trace1` | `Test trace_1 OK!`（用户栈读写成功；内核地址/未映射地址返回 -1；只读映射写失败、读成功；munmap 后再访问返回 -1） |
| `ch4b_sbrk` | 不得出现 `Test sbrk failed!` |

外加 ch3 的 `ch3_sleep`、`ch3_sleep1`、`ch3_trace` 期望输出继续保留。

## 四、小结与思考

- 引入地址空间后，**内核所有访问用户内存的路径都必须经过页表翻译**；`translated_byte_buffer` 解决了跨页问题，
  而 `trace` 这种需要区分“映射/未映射/权限”的场景必须自行查 PTE，不能直接 unwrap。
- `mmap` 的返回值约定（给定 `start` 时返回 0）与校验顺序（数量、权限位、对齐、重叠）是测试驱动出来的，实现中逐条落实。
- `munmap` 按整块区域回收是最简策略：不处理部分解除/拆分。如果要支持 POSIX 语义（任意对齐区间），
  需要把 `MapArea` 拆成两段并维护 `data_frames`，工作量会显著增大，留作后续改进方向。
