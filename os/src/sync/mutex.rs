//! Mutex (spin-like and blocking(sleep))

use super::deadlock::{self, Resource};
use super::UPSafeCell;
use crate::task::TaskControlBlock;
use crate::task::{block_current_and_run_next, suspend_current_and_run_next};
use crate::task::{current_task, wakeup_task};
use alloc::{collections::VecDeque, sync::Arc, vec::Vec};

/// Mutex trait
pub trait Mutex: Sync + Send {
    /// Lock the mutex
    ///
    /// Returns false if a deadlock is detected, true otherwise.
    fn lock(&self) -> bool;
    /// Unlock the mutex
    fn unlock(&self);
    /// Return the unique address of this mutex for deadlock detection
    fn deadlock_id(&self) -> usize;
    /// Return (locked, owner task id, waiting task ids)
    fn deadlock_state(&self) -> (bool, Option<usize>, Vec<usize>);
}

struct MutexSpinInner {
    locked: bool,
    owner: Option<usize>,
    waiters: Vec<usize>,
}

/// Spinlock Mutex struct
pub struct MutexSpin {
    inner: UPSafeCell<MutexSpinInner>,
}

impl MutexSpin {
    /// Create a new spinlock mutex
    pub fn new() -> Self {
        Self {
            inner: unsafe {
                UPSafeCell::new(MutexSpinInner {
                    locked: false,
                    owner: None,
                    waiters: Vec::new(),
                })
            },
        }
    }
}

impl Mutex for MutexSpin {
    /// Lock the spinlock mutex
    fn lock(&self) -> bool {
        trace!("kernel: MutexSpin::lock");
        let me = current_task()
            .map(|task| deadlock::task_id(&task))
            .unwrap_or(0);
        loop {
            {
                let mut inner = self.inner.exclusive_access();
                if !inner.locked {
                    inner.locked = true;
                    inner.owner = Some(me);
                    inner.waiters.retain(|&id| id != me);
                    return true;
                }
                if !inner.waiters.contains(&me) {
                    inner.waiters.push(me);
                }
            }
            if deadlock::is_enabled() {
                let key = Resource::Mutex(self.deadlock_id());
                if deadlock::would_deadlock(key, me) {
                    self.inner.exclusive_access().waiters.retain(|&id| id != me);
                    return false;
                }
            }
            suspend_current_and_run_next();
        }
    }

    fn unlock(&self) {
        trace!("kernel: MutexSpin::unlock");
        let mut inner = self.inner.exclusive_access();
        inner.locked = false;
        inner.owner = None;
    }

    fn deadlock_id(&self) -> usize {
        self as *const MutexSpin as usize
    }

    fn deadlock_state(&self) -> (bool, Option<usize>, Vec<usize>) {
        let inner = self.inner.exclusive_access();
        (inner.locked, inner.owner, inner.waiters.clone())
    }
}

/// Blocking Mutex struct
pub struct MutexBlocking {
    inner: UPSafeCell<MutexBlockingInner>,
}

struct MutexBlockingInner {
    locked: bool,
    owner: Option<usize>,
    wait_queue: VecDeque<Arc<TaskControlBlock>>,
}

impl MutexBlocking {
    /// Create a new blocking mutex
    pub fn new() -> Self {
        trace!("kernel: MutexBlocking::new");
        Self {
            inner: unsafe {
                UPSafeCell::new(MutexBlockingInner {
                    locked: false,
                    owner: None,
                    wait_queue: VecDeque::new(),
                })
            },
        }
    }
}

impl Mutex for MutexBlocking {
    /// lock the blocking mutex
    fn lock(&self) -> bool {
        trace!("kernel: MutexBlocking::lock");
        let me = current_task()
            .map(|task| deadlock::task_id(&task))
            .unwrap_or(0);
        let locked = self.inner.exclusive_access().locked;
        if locked && deadlock::is_enabled() {
            let key = Resource::Mutex(self.deadlock_id());
            if deadlock::would_deadlock(key, me) {
                return false;
            }
        }
        let mut mutex_inner = self.inner.exclusive_access();
        if mutex_inner.locked {
            mutex_inner.wait_queue.push_back(current_task().unwrap());
            drop(mutex_inner);
            block_current_and_run_next();
        } else {
            mutex_inner.locked = true;
            mutex_inner.owner = Some(me);
        }
        true
    }

    /// unlock the blocking mutex
    fn unlock(&self) {
        trace!("kernel: MutexBlocking::unlock");
        let mut mutex_inner = self.inner.exclusive_access();
        assert!(mutex_inner.locked);
        if let Some(waking_task) = mutex_inner.wait_queue.pop_front() {
            mutex_inner.owner = Some(deadlock::task_id(&waking_task));
            wakeup_task(waking_task);
        } else {
            mutex_inner.locked = false;
            mutex_inner.owner = None;
        }
    }

    fn deadlock_id(&self) -> usize {
        self as *const MutexBlocking as usize
    }

    fn deadlock_state(&self) -> (bool, Option<usize>, Vec<usize>) {
        let inner = self.inner.exclusive_access();
        let waiters = inner.wait_queue.iter().map(deadlock::task_id).collect();
        (inner.locked, inner.owner, waiters)
    }
}
