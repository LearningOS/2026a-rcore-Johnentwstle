//! Semaphore

use super::deadlock::{self, Resource};
use crate::sync::UPSafeCell;
use crate::task::{block_current_and_run_next, current_task, wakeup_task, TaskControlBlock};
use alloc::{collections::VecDeque, sync::Arc, vec::Vec};

/// semaphore structure
pub struct Semaphore {
    /// semaphore inner
    pub inner: UPSafeCell<SemaphoreInner>,
}

/// semaphore inner structure
pub struct SemaphoreInner {
    /// available resource count
    pub count: isize,
    /// waiting queue
    pub wait_queue: VecDeque<Arc<TaskControlBlock>>,
    holders: Vec<(usize, usize)>,
}

impl SemaphoreInner {
    fn add_holder(&mut self, tid: usize, count: usize) {
        if let Some(entry) = self.holders.iter_mut().find(|(task, _)| *task == tid) {
            entry.1 += count;
        } else {
            self.holders.push((tid, count));
        }
    }
    fn remove_holder(&mut self, tid: usize, count: usize) {
        if let Some(idx) = self.holders.iter().position(|(task, _)| *task == tid) {
            if self.holders[idx].1 > count {
                self.holders[idx].1 -= count;
            } else {
                self.holders.remove(idx);
            }
        }
    }
}

impl Semaphore {
    /// Create a new semaphore
    pub fn new(res_count: usize) -> Self {
        trace!("kernel: Semaphore::new");
        Self {
            inner: unsafe {
                UPSafeCell::new(SemaphoreInner {
                    count: res_count as isize,
                    wait_queue: VecDeque::new(),
                    holders: Vec::new(),
                })
            },
        }
    }

    /// up operation of semaphore
    pub fn up(&self) {
        trace!("kernel: Semaphore::up");
        let me = current_task()
            .map(|task| deadlock::task_id(&task))
            .unwrap_or(0);
        let mut inner = self.inner.exclusive_access();
        inner.count += 1;
        if inner.count <= 0 {
            if let Some(task) = inner.wait_queue.pop_front() {
                let waiter = deadlock::task_id(&task);
                inner.remove_holder(me, 1);
                inner.add_holder(waiter, 1);
                wakeup_task(task);
                return;
            }
        }
        inner.remove_holder(me, 1);
    }

    /// down operation of semaphore
    ///
    /// Returns false if a deadlock is detected, true otherwise.
    pub fn down(&self) -> bool {
        trace!("kernel: Semaphore::down");
        let me = current_task()
            .map(|task| deadlock::task_id(&task))
            .unwrap_or(0);
        let count = self.inner.exclusive_access().count;
        if count <= 0 {
            if deadlock::is_enabled() {
                let key = Resource::Semaphore(self as *const Semaphore as usize);
                if deadlock::would_deadlock(key, me) {
                    return false;
                }
            }
            let mut inner = self.inner.exclusive_access();
            inner.count -= 1;
            inner.wait_queue.push_back(current_task().unwrap());
            drop(inner);
            block_current_and_run_next();
            true
        } else {
            let mut inner = self.inner.exclusive_access();
            inner.count -= 1;
            inner.add_holder(me, 1);
            true
        }
    }

    /// Return (count, holders, waiting task ids) for deadlock detection
    pub fn deadlock_state(&self) -> (isize, Vec<(usize, usize)>, Vec<usize>) {
        let inner = self.inner.exclusive_access();
        let waiters = inner.wait_queue.iter().map(deadlock::task_id).collect();
        (inner.count, inner.holders.clone(), waiters)
    }
}
