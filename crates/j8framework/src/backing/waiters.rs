use alloc::collections::{BTreeMap, VecDeque};
use alloc::sync::{Arc, Weak};
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;
use std::sync::{Condvar, Mutex};
use std::time::Instant;

use super::wait_async::{AsyncEntry, AsyncRegistration, Inbox, Notification, WaitKey};
use crate::{Error, Termination};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitResult {
    NotEqual,
    TimedOut,
    Ok,
}

#[derive(Debug, Default)]
struct Waiter {
    notified: AtomicBool,
    ready: Condvar,
}

enum Entry {
    Blocking(Arc<Waiter>),
    Async(AsyncEntry),
}

#[derive(Default)]
pub(super) struct WaitQueues(Mutex<BTreeMap<usize, VecDeque<Entry>>>);

impl core::fmt::Debug for WaitQueues {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("WaitQueues")
    }
}

#[derive(Clone, Debug)]
pub(crate) struct BlockedWait {
    queues: Weak<WaitQueues>,
    waiter: Weak<Waiter>,
}

impl BlockedWait {
    pub(crate) fn wake(&self) {
        if let (Some(queues), Some(waiter)) = (self.queues.upgrade(), self.waiter.upgrade()) {
            // Pair with Condvar::wait releasing this mutex, including cancellation before sleep.
            let _locked = queues.0.lock().expect("waiter queues are unpoisoned");
            waiter.ready.notify_one();
        }
    }
}

impl WaitQueues {
    pub(super) fn wait(
        self: &Arc<Self>,
        at: usize,
        matches: impl FnOnce() -> bool,
        timeout: Option<Duration>,
        stop: &Termination,
    ) -> Result<WaitResult, Error> {
        let mut queues = self.0.lock().expect("waiter queues are unpoisoned");
        if !matches() {
            return Ok(WaitResult::NotEqual);
        }
        if timeout == Some(Duration::ZERO) {
            return Ok(WaitResult::TimedOut);
        }

        let waiter = Arc::new(Waiter::default());
        let _blocked = stop.blocked_wait(BlockedWait {
            queues: Arc::downgrade(self),
            waiter: Arc::downgrade(&waiter),
        });
        queues.entry(at).or_default().push_back(Entry::Blocking(Arc::clone(&waiter)));
        let start = Instant::now();
        let result = loop {
            if stop.observe() {
                break Err(Error::Terminated);
            }
            if waiter.notified.load(Ordering::Relaxed) {
                return Ok(WaitResult::Ok);
            }
            queues = if let Some(timeout) = timeout {
                let remaining = timeout.saturating_sub(start.elapsed());
                if remaining.is_zero() {
                    break Ok(WaitResult::TimedOut);
                }
                waiter
                    .ready
                    .wait_timeout(queues, remaining)
                    .expect("waiter queues are unpoisoned")
                    .0
            } else {
                waiter
                    .ready
                    .wait(queues)
                    .expect("waiter queues are unpoisoned")
            };
        };

        if let alloc::collections::btree_map::Entry::Occupied(mut entry) = queues.entry(at) {
            entry.get_mut().retain(|w| !matches!(w, Entry::Blocking(w) if Arc::ptr_eq(w, &waiter)));
            if entry.get().is_empty() {
                entry.remove();
            }
        }
        result
    }

    pub(super) fn register_async(
        self: &Arc<Self>,
        at: usize,
        matches: impl FnOnce() -> bool,
        timeout: Option<Duration>,
        key: WaitKey,
    ) -> Result<AsyncRegistration, WaitResult> {
        let mut queues = self.0.lock().expect("waiter queues are unpoisoned");
        if !matches() {
            return Err(WaitResult::NotEqual);
        }
        if timeout == Some(Duration::ZERO) {
            return Err(WaitResult::TimedOut);
        }
        let (entry, registration) = AsyncRegistration::new(self, at, key);
        queues.entry(at).or_default().push_back(Entry::Async(entry));
        Ok(registration)
    }

    pub(super) fn remove_async(&self, at: usize, key: &WaitKey) -> Option<AsyncEntry> {
        let mut queues = self.0.lock().expect("waiter queues are unpoisoned");
        let alloc::collections::btree_map::Entry::Occupied(mut entry) = queues.entry(at) else { return None };
        let position = entry.get().iter().position(|waiter| matches!(waiter, Entry::Async(waiter) if waiter.key.same(key)))?;
        let Some(Entry::Async(waiter)) = entry.get_mut().remove(position) else { unreachable!("matched an async waiter") };
        if entry.get().is_empty() {
            entry.remove();
        }
        Some(waiter)
    }

    pub(super) fn notify(&self, at: usize, limit: usize, local: Option<&Arc<Inbox>>) -> Notification {
        let mut notification = Notification::default();
        let mut queues = self.0.lock().expect("waiter queues are unpoisoned");
        let alloc::collections::btree_map::Entry::Occupied(mut entry) = queues.entry(at) else {
            return notification;
        };
        notification.count = entry.get().len().min(limit);
        for waiter in entry.get_mut().drain(..notification.count) {
            match waiter {
                Entry::Blocking(waiter) => {
                    waiter.notified.store(true, Ordering::Relaxed);
                    waiter.ready.notify_one();
                }
                Entry::Async(waiter) => {
                    if local.is_some_and(|local| Arc::ptr_eq(local, &waiter.key.inbox)) {
                        notification.local.push(waiter.key.id);
                    } else {
                        // Publish in dequeue order; wake the destination after releasing the queue.
                        waiter.key.post(WaitResult::Ok);
                    }
                    notification.wakes.push(waiter.ready);
                }
            }
        }
        if entry.get().is_empty() {
            entry.remove();
        }
        notification
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SharedMemory;
    use std::sync::mpsc;
    use std::thread;

    fn await_entry(mem: &SharedMemory, expected: usize) {
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            if mem.waiters.get().is_some_and(|queues| {
                queues
                    .0
                    .lock()
                    .unwrap()
                    .get(&0)
                    .is_some_and(|waiters| waiters.len() == expected)
            }) {
                return;
            }
            assert!(Instant::now() < until, "waiters did not register");
            thread::yield_now();
        }
    }

    #[test]
    fn notify_selects_waiters_in_registration_order() {
        let memory = SharedMemory::new(8, None).unwrap();
        let timeout = Some(Duration::from_secs(5));
        thread::scope(|scope| {
            let (send, results) = mpsc::channel();
            for index in 0..3 {
                let send = send.clone();
                let memory = &memory;
                scope.spawn(move || {
                    let result = memory.wait(0, 4, 0, timeout, &Termination::default());
                    send.send((index, result.unwrap())).unwrap();
                });
                await_entry(memory, index + 1);
            }

            assert_eq!(memory.notify(4, usize::MAX), 0);
            for index in 0..3 {
                assert_eq!(memory.notify(0, 1), 1);
                assert_eq!(
                    results.recv_timeout(Duration::from_secs(1)).unwrap(),
                    (index, WaitResult::Ok)
                );
            }
            assert_eq!(memory.notify(0, usize::MAX), 0);
            assert!(memory.waiters.get().unwrap().0.lock().unwrap().is_empty());
        });
    }

    #[test]
    fn timeout_and_notify_claim_a_waiter_only_once() {
        let memory = SharedMemory::new(8, None).unwrap();
        for i in 0..48 {
            let start = std::sync::Barrier::new(2);
            thread::scope(|scope| {
                let shared = &memory;
                let start = &start;
                // A thread joining after the notifier is legal. A notification that removes
                // an actual waiter must be paired with exactly one successful wait.
                let join = scope.spawn(move || {
                    start.wait();
                    shared
                        .wait(
                            0,
                            4,
                            0,
                            Some(Duration::from_millis(2)),
                            &Termination::default(),
                        )
                        .unwrap()
                });
                start.wait();
                if i % 2 == 0 {
                    thread::sleep(Duration::from_millis(2));
                } else {
                    thread::yield_now();
                }
                let count = memory.notify(0, 1);
                let outcome = join.join().unwrap();
                assert_eq!(
                    outcome,
                    if count == 0 {
                        WaitResult::TimedOut
                    } else {
                        WaitResult::Ok
                    }
                );
                assert_eq!(memory.notify(0, 1), 0);
            });
        }
    }

    #[test]
    fn termination_removes_an_indefinite_waiter() {
        let memory = SharedMemory::new(8, None).unwrap();
        let stop = Arc::new(Termination::default());
        let (send, result) = mpsc::channel();
        let (shared, termination) = (Arc::clone(&memory), Arc::clone(&stop));
        let job =
            thread::spawn(move || send.send(shared.wait(0, 8, 0, None, &termination)).unwrap());
        await_entry(&memory, 1);
        stop.request();
        assert!(matches!(
            result.recv_timeout(Duration::from_secs(1)),
            Ok(Err(Error::Terminated))
        ));
        job.join().unwrap();
        assert_eq!(memory.notify(0, usize::MAX), 0);
    }
}
