//! Task management implementation
//!
//! Everything about task management, like starting and switching tasks is
//! implemented here.
//!
//! A single global instance of [`TaskManager`] called `TASK_MANAGER` controls
//! all the tasks in the operating system.
//!
//! Be careful when you see `__switch` ASM function in `switch.S`. Control flow around this function
//! might not be what you expect.

mod context;
mod switch;
#[allow(clippy::module_inception)]
mod task;

use crate::config::{MAX_SYSCALL_NUM, PAGE_SIZE};
use crate::loader::{get_app_data, get_num_app};
use crate::mm::{MapPermission, PTEFlags, VirtAddr, VirtPageNum};
use crate::sync::UPSafeCell;
use crate::trap::TrapContext;
use alloc::vec::Vec;
use lazy_static::*;
use switch::__switch;
pub use task::{TaskControlBlock, TaskStatus};

pub use context::TaskContext;

/// The task manager, where all the tasks are managed.
///
/// Functions implemented on `TaskManager` deals with all task state transitions
/// and task context switching. For convenience, you can find wrappers around it
/// in the module level.
///
/// Most of `TaskManager` are hidden behind the field `inner`, to defer
/// borrowing checks to runtime. You can see examples on how to use `inner` in
/// existing functions on `TaskManager`.
pub struct TaskManager {
    /// total number of tasks
    num_app: usize,
    /// use inner value to get mutable access
    inner: UPSafeCell<TaskManagerInner>,
}

/// The task manager inner in 'UPSafeCell'
struct TaskManagerInner {
    /// task list
    tasks: Vec<TaskControlBlock>,
    /// id of current `Running` task
    current_task: usize,
}

lazy_static! {
    /// a `TaskManager` global instance through lazy_static!
    pub static ref TASK_MANAGER: TaskManager = {
        println!("init TASK_MANAGER");
        let num_app = get_num_app();
        println!("num_app = {}", num_app);
        let mut tasks: Vec<TaskControlBlock> = Vec::new();
        for i in 0..num_app {
            tasks.push(TaskControlBlock::new(get_app_data(i), i));
        }
        TaskManager {
            num_app,
            inner: unsafe {
                UPSafeCell::new(TaskManagerInner {
                    tasks,
                    current_task: 0,
                })
            },
        }
    };
}

impl TaskManager {
    /// Run the first task in task list.
    ///
    /// Generally, the first task in task list is an idle task (we call it zero process later).
    /// But in ch4, we load apps statically, so the first task is a real app.
    fn run_first_task(&self) -> ! {
        let mut inner = self.inner.exclusive_access();
        let next_task = &mut inner.tasks[0];
        next_task.task_status = TaskStatus::Running;
        let next_task_cx_ptr = &next_task.task_cx as *const TaskContext;
        drop(inner);
        let mut _unused = TaskContext::zero_init();
        // before this, we should drop local variables that must be dropped manually
        unsafe {
            __switch(&mut _unused as *mut _, next_task_cx_ptr);
        }
        panic!("unreachable in run_first_task!");
    }

    /// Change the status of current `Running` task into `Ready`.
    fn mark_current_suspended(&self) {
        let mut inner = self.inner.exclusive_access();
        let cur = inner.current_task;
        inner.tasks[cur].task_status = TaskStatus::Ready;
    }

    /// Change the status of current `Running` task into `Exited`.
    fn mark_current_exited(&self) {
        let mut inner = self.inner.exclusive_access();
        let cur = inner.current_task;
        inner.tasks[cur].task_status = TaskStatus::Exited;
    }

    /// Find next task to run and return task id.
    ///
    /// In this case, we only return the first `Ready` task in task list.
    fn find_next_task(&self) -> Option<usize> {
        let inner = self.inner.exclusive_access();
        let current = inner.current_task;
        (current + 1..current + self.num_app + 1)
            .map(|id| id % self.num_app)
            .find(|id| inner.tasks[*id].task_status == TaskStatus::Ready)
    }

    /// Get the current 'Running' task's token.
    fn get_current_token(&self) -> usize {
        let inner = self.inner.exclusive_access();
        inner.tasks[inner.current_task].get_user_token()
    }

    /// Get the current 'Running' task's trap contexts.
    fn get_current_trap_cx(&self) -> &'static mut TrapContext {
        let inner = self.inner.exclusive_access();
        inner.tasks[inner.current_task].get_trap_cx()
    }

    /// Change the current 'Running' task's program break
    pub fn change_current_program_brk(&self, size: i32) -> Option<usize> {
        let mut inner = self.inner.exclusive_access();
        let cur = inner.current_task;
        inner.tasks[cur].change_program_brk(size)
    }

    /// Increase the syscall count of the current 'Running' task.
    fn increment_syscall_count(&self, syscall_id: usize) {
        let mut inner = self.inner.exclusive_access();
        let cur = inner.current_task;
        if syscall_id < MAX_SYSCALL_NUM {
            inner.tasks[cur].syscall_count[syscall_id] += 1;
        }
    }

    /// Get the syscall count of the current 'Running' task.
    fn get_current_syscall_count(&self, syscall_id: usize) -> u32 {
        let inner = self.inner.exclusive_access();
        let cur = inner.current_task;
        if syscall_id < MAX_SYSCALL_NUM {
            inner.tasks[cur].syscall_count[syscall_id]
        } else {
            0
        }
    }

    /// Map a new framed area for the current 'Running' task (mmap).
    fn mmap_current(&self, start: usize, len: usize, port: usize) -> isize {
        if len == 0 {
            return -1;
        }
        if port == 0 || (port & !0x7) != 0 {
            return -1;
        }
        let mut map_perm = MapPermission::U;
        if port & 0x1 != 0 {
            map_perm |= MapPermission::R;
        }
        if port & 0x2 != 0 {
            map_perm |= MapPermission::W;
        }
        if port & 0x4 != 0 {
            map_perm |= MapPermission::X;
        }
        let mut inner = self.inner.exclusive_access();
        let cur = inner.current_task;
        let task = &mut inner.tasks[cur];
        let memory_set = &mut task.memory_set;
        let (start_vpn, end_vpn) = if start == 0 {
            // choose a free page range for the caller
            let pages = (len + PAGE_SIZE - 1) / PAGE_SIZE;
            let mut cand = VirtAddr::from(0x1_0000_0000usize).floor();
            loop {
                let end = VirtPageNum(cand.0 + pages);
                if !memory_set.has_overlap(cand, end) {
                    break (cand, end);
                }
                cand = VirtPageNum(cand.0 + 1);
            }
        } else {
            let start_va = VirtAddr::from(start);
            if start_va.page_offset() != 0 {
                return -1;
            }
            (start_va.floor(), VirtAddr::from(start + len).ceil())
        };
        if memory_set.has_overlap(start_vpn, end_vpn) {
            return -1;
        }
        memory_set.insert_framed_area(start_vpn.into(), end_vpn.into(), map_perm);
        if start == 0 {
            (start_vpn.0 << 12) as isize
        } else {
            0
        }
    }

    /// Unmap the framed area of the current 'Running' task with exactly the given range.
    fn munmap_current(&self, start: usize, len: usize) -> isize {
        if len == 0 {
            return -1;
        }
        let start_va = VirtAddr::from(start);
        if start_va.page_offset() != 0 {
            return -1;
        }
        let end_va = VirtAddr::from(start + len);
        let mut inner = self.inner.exclusive_access();
        let cur = inner.current_task;
        let task = &mut inner.tasks[cur];
        match task.memory_set.remove_framed_area(start_va, end_va) {
            Some(()) => 0,
            None => -1,
        }
    }

    /// Read/write one byte of the current task's user memory through the page table (trace).
    /// Returns the byte value on read, 0 on successful write, -1 if the address
    /// is unmapped or lacks the required permission.
    fn trace_current(&self, addr: usize, write: bool, data: u8) -> isize {
        // SV39 低半区规范地址：用户态地址必须小于 2^38，否则软件页表遍历会高位回绕
        if addr >= (1usize << 38) {
            return -1;
        }
        let inner = self.inner.exclusive_access();
        let task = &inner.tasks[inner.current_task];
        let memory_set = &task.memory_set;
        let va = VirtAddr::from(addr);
        let vpn = va.floor();
        match memory_set.translate(vpn) {
            Some(pte) => {
                if !pte.is_valid() {
                    return -1;
                }
                let flags = pte.flags();
                if write {
                    if !flags.contains(PTEFlags::W) {
                        return -1;
                    }
                } else if !flags.contains(PTEFlags::R) {
                    return -1;
                }
                let byte_ptr = (pte.ppn().0 << 12 | va.page_offset()) as *mut u8;
                unsafe {
                    if write {
                        byte_ptr.write_volatile(data);
                        0
                    } else {
                        byte_ptr.read_volatile() as isize
                    }
                }
            }
            None => -1,
        }
    }

    /// Switch current `Running` task to the task we have found,
    /// or there is no `Ready` task and we can exit with all applications completed
    fn run_next_task(&self) {
        if let Some(next) = self.find_next_task() {
            let mut inner = self.inner.exclusive_access();
            let current = inner.current_task;
            inner.tasks[next].task_status = TaskStatus::Running;
            inner.current_task = next;
            let current_task_cx_ptr = &mut inner.tasks[current].task_cx as *mut TaskContext;
            let next_task_cx_ptr = &inner.tasks[next].task_cx as *const TaskContext;
            drop(inner);
            // before this, we should drop local variables that must be dropped manually
            unsafe {
                __switch(current_task_cx_ptr, next_task_cx_ptr);
            }
            // go back to user mode
        } else {
            panic!("All applications completed!");
        }
    }
}

/// Run the first task in task list.
pub fn run_first_task() {
    TASK_MANAGER.run_first_task();
}

/// Switch current `Running` task to the task we have found,
/// or there is no `Ready` task and we can exit with all applications completed
fn run_next_task() {
    TASK_MANAGER.run_next_task();
}

/// Change the status of current `Running` task into `Ready`.
fn mark_current_suspended() {
    TASK_MANAGER.mark_current_suspended();
}

/// Change the status of current `Running` task into `Exited`.
fn mark_current_exited() {
    TASK_MANAGER.mark_current_exited();
}

/// Suspend the current 'Running' task and run the next task in task list.
pub fn suspend_current_and_run_next() {
    mark_current_suspended();
    run_next_task();
}

/// Exit the current 'Running' task and run the next task in task list.
pub fn exit_current_and_run_next() {
    mark_current_exited();
    run_next_task();
}

/// Get the current 'Running' task's token.
pub fn current_user_token() -> usize {
    TASK_MANAGER.get_current_token()
}

/// Get the current 'Running' task's trap contexts.
pub fn current_trap_cx() -> &'static mut TrapContext {
    TASK_MANAGER.get_current_trap_cx()
}

/// Change the current 'Running' task's program break
pub fn change_program_brk(size: i32) -> Option<usize> {
    TASK_MANAGER.change_current_program_brk(size)
}

/// Map a new framed area for the current 'Running' task (mmap).
pub fn mmap_current(start: usize, len: usize, port: usize) -> isize {
    TASK_MANAGER.mmap_current(start, len, port)
}

/// Unmap the framed area of the current 'Running' task with exactly the given range.
pub fn munmap_current(start: usize, len: usize) -> isize {
    TASK_MANAGER.munmap_current(start, len)
}

/// Read/write one byte of the current task's user memory through the page table (trace).
pub fn trace_current(addr: usize, write: bool, data: u8) -> isize {
    TASK_MANAGER.trace_current(addr, write, data)
}

/// Increase the syscall count of the current 'Running' task.
pub fn increment_syscall_count(syscall_id: usize) {
    TASK_MANAGER.increment_syscall_count(syscall_id)
}

/// Get the syscall count of the current 'Running' task.
pub fn get_current_syscall_count(syscall_id: usize) -> u32 {
    TASK_MANAGER.get_current_syscall_count(syscall_id)
}
