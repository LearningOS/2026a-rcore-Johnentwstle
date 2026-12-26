//! Deadlock detection based on resource allocation.

use crate::task::{current_process, current_task, TaskControlBlock};
use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec::Vec;

/// A resource which can be waited on by tasks.
#[derive(Clone, Copy)]
pub(crate) enum Resource {
    /// A mutex identified by its address.
    Mutex(usize),
    /// A semaphore identified by its address.
    Semaphore(usize),
}

impl PartialEq for Resource {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Resource::Mutex(a), Resource::Mutex(b)) => a == b,
            (Resource::Semaphore(a), Resource::Semaphore(b)) => a == b,
            _ => false,
        }
    }
}

impl Eq for Resource {}

/// Get the unique id of a task.
pub(crate) fn task_id(task: &Arc<TaskControlBlock>) -> usize {
    Arc::as_ptr(task) as usize
}

/// Whether deadlock detection is enabled for the current process.
pub(crate) fn is_enabled() -> bool {
    let task = match current_task() {
        Some(task) => task,
        None => return false,
    };
    let process = match task.process.upgrade() {
        Some(process) => process,
        None => return false,
    };
    let enabled = process.inner_exclusive_access().deadlock_detect_enabled;
    enabled
}

struct ResourceInfo {
    key: Resource,
    free: usize,
    holders: Vec<(usize, usize)>,
    waiters: Vec<usize>,
}

/// Check whether blocking `task` on `pending` would lead to a deadlock.
pub(crate) fn would_deadlock(pending: Resource, task: usize) -> bool {
    let process = current_process();
    let inner = process.inner_exclusive_access();
    let mut infos: Vec<ResourceInfo> = Vec::new();
    for mutex in inner.mutex_list.iter().flatten() {
        let (locked, owner, waiters) = mutex.deadlock_state();
        let key = Resource::Mutex(mutex.deadlock_id());
        let free = if locked { 0 } else { 1 };
        let mut holders: Vec<(usize, usize)> = Vec::new();
        if let Some(owner) = owner {
            holders.push((owner, 1));
        }
        infos.push(ResourceInfo {
            key,
            free,
            holders,
            waiters,
        });
    }
    for sem in inner.semaphore_list.iter().flatten() {
        let (count, holders, waiters) = sem.deadlock_state();
        let key = Resource::Semaphore(Arc::as_ptr(sem) as usize);
        let free = if count > 0 { count as usize } else { 0 };
        infos.push(ResourceInfo {
            key,
            free,
            holders,
            waiters,
        });
    }
    let mut existing_tasks: Vec<usize> = Vec::new();
    for task in inner.tasks.iter().flatten() {
        existing_tasks.push(Arc::as_ptr(task) as usize);
    }
    let mut requests: BTreeMap<usize, Resource> = BTreeMap::new();
    for info in infos.iter() {
        for waiter in info.waiters.iter() {
            requests.entry(*waiter).or_insert(info.key);
        }
    }
    requests.insert(task, pending);
    let mut work: Vec<usize> = infos.iter().map(|info| info.free).collect();
    let mut finished: Vec<usize> = Vec::new();
    for existing in existing_tasks.iter() {
        if !requests.contains_key(existing) {
            finished.push(*existing);
        }
    }
    for idx in 0..infos.len() {
        for (holder, count) in infos[idx].holders.iter() {
            if finished.contains(holder) {
                work[idx] += *count;
            }
        }
    }
    loop {
        let mut progressed = false;
        let mut waiting_tasks: Vec<(usize, Resource)> = Vec::new();
        for (waiting_task, resource) in requests.iter() {
            if !finished.contains(waiting_task) {
                waiting_tasks.push((*waiting_task, *resource));
            }
        }
        for (waiting_task, resource) in waiting_tasks {
            if let Some(info_idx) = infos.iter().position(|info| info.key == resource) {
                if work[info_idx] > 0 {
                    finished.push(waiting_task);
                    for idx in 0..infos.len() {
                        for (holder, count) in infos[idx].holders.iter() {
                            if *holder == waiting_task {
                                work[idx] += *count;
                            }
                        }
                    }
                    progressed = true;
                }
            }
        }
        if !progressed {
            break;
        }
    }
    !finished.contains(&task)
}
