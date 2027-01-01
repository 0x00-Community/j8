use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::{self, Thread};

use std::sync::Arc;

use j8lockfree::{Chain, Fifo, OnceVec, PushList, Roster, SegVec};

#[cfg(not(miri))]
const N: usize = 20_000;
#[cfg(miri)]
const N: usize = 40;

const THREADS: usize = 4;

fn tag(producer: usize, i: usize) -> usize {
    producer * N + i
}

/// Lets `left` threads go together: they sleep until the last of them is here.
struct Start {
    left: AtomicUsize,
    here: Chain<Thread>,
}

impl Start {
    fn new(threads: usize) -> Self {
        Self { left: AtomicUsize::new(threads), here: Chain::default() }
    }

    fn wait(&self) {
        self.here.push(thread::current());
        if self.left.fetch_sub(1, Ordering::AcqRel) == 1 {
            for thread in self.here.iter() {
                thread.unpark();
            }
        }
        while self.left.load(Ordering::Acquire) != 0 {
            thread::park();
        }
    }
}

fn exactly_once(seen: &[AtomicUsize]) {
    for (v, c) in seen.iter().enumerate() {
        assert_eq!(c.load(Ordering::Relaxed), 1, "element {v} appeared {} times", c.load(Ordering::Relaxed));
    }
}

fn counters(n: usize) -> Vec<AtomicUsize> {
    (0..n).map(|_| AtomicUsize::new(0)).collect()
}

#[test]
fn fifo_mpmc() {
    let q = Fifo::default();
    let seen = counters(THREADS * N);
    let taken = AtomicUsize::new(0);
    thread::scope(|s| {
        for p in 0..THREADS {
            let q = &q;
            s.spawn(move || (0..N).for_each(|i| q.push(tag(p, i))));
        }
        for _ in 0..THREADS {
            s.spawn(|| {
                let mut last = [None; THREADS];
                while taken.load(Ordering::Acquire) < THREADS * N {
                    if let Some(v) = q.pop() {
                        taken.fetch_add(1, Ordering::AcqRel);
                        seen[v].fetch_add(1, Ordering::Relaxed);
                        let (p, i) = (v / N, v % N);
                        assert!(last[p].is_none_or(|l| l < i), "producer {p}'s elements out of order");
                        last[p] = Some(i);
                    }
                }
            });
        }
    });
    exactly_once(&seen);
    assert!(q.is_empty());
}

/// More takers than there is to take, so that they keep running into pushes under way and skip their slots.
#[test]
fn fifo_takers_that_overtake_a_push_lose_nothing() {
    let q = Fifo::default();
    let seen = counters(2 * N);
    let taken = AtomicUsize::new(0);
    let kept = Arc::new(());
    thread::scope(|s| {
        for p in 0..2 {
            let (q, kept) = (&q, &kept);
            s.spawn(move || {
                for i in 0..N {
                    q.push((tag(p, i), Arc::clone(kept)));
                    if i % 8 == 0 {
                        thread::yield_now();
                    }
                }
            });
        }
        for _ in 0..THREADS * 2 {
            s.spawn(|| {
                let mut last = [None; 2];
                while taken.load(Ordering::Acquire) < 2 * N {
                    let Some((v, _kept)) = q.pop() else { continue };
                    taken.fetch_add(1, Ordering::AcqRel);
                    seen[v].fetch_add(1, Ordering::Relaxed);
                    let (p, i) = (v / N, v % N);
                    assert!(last[p].is_none_or(|l| l < i), "producer {p}'s elements out of order");
                    last[p] = Some(i);
                }
            });
        }
    });
    exactly_once(&seen);
    assert!(q.is_empty() && q.pop().is_none());
    assert_eq!(Arc::strong_count(&kept), 1, "every value was dropped, once");
}

/// A push that has returned is there for the only taker, whatever other pushes are still under way.
#[test]
fn fifo_never_hides_a_finished_push() {
    let q = Fifo::default();
    let done = AtomicBool::new(false);
    thread::scope(|s| {
        s.spawn(|| {
            while !done.load(Ordering::Acquire) {
                q.push(usize::MAX);
                thread::yield_now();
            }
        });
        for i in 0..N {
            q.push(i);
            loop {
                match q.pop() {
                    Some(usize::MAX) => {}
                    got => {
                        assert_eq!(got, Some(i));
                        break;
                    }
                }
            }
        }
        done.store(true, Ordering::Release);
    });
}

#[test]
fn oncevec_keeps_the_first_value_of_a_place() {
    const PLACES: usize = 200;
    let v = OnceVec::default();
    let won = AtomicUsize::new(0);
    assert!(v.get(PLACES).is_none(), "nothing is there before it is put there");
    thread::scope(|s| {
        for t in 0..THREADS {
            let (v, won) = (&v, &won);
            s.spawn(move || {
                for i in 0..PLACES {
                    let i = if t % 2 == 0 { i } else { PLACES - 1 - i };
                    let there = *v.get_or_init(i, || t);
                    won.fetch_add(usize::from(there == t), Ordering::Relaxed);
                    assert_eq!(v.get(i), Some(&there), "it never changes");
                }
            });
        }
    });
    assert_eq!(won.load(Ordering::Relaxed), PLACES, "one of them put each value there");
    assert!(v.get(PLACES).is_none());
}

#[test]
fn fifo_compact_keeps_order() {
    let mut q = Fifo::default();
    (0..N).for_each(|i| q.push(i));
    let half = N / 2;
    (0..half).for_each(|i| assert_eq!(q.pop(), Some(i)));
    q.compact();
    q.push(N);
    assert_eq!(core::iter::from_fn(|| q.pop()).collect::<Vec<_>>(), (half..=N).collect::<Vec<_>>());
}

#[test]
fn segvec_concurrent_push() {
    let mut v = SegVec::default();
    thread::scope(|s| {
        for p in 0..THREADS {
            let v = &v;
            s.spawn(move || {
                for i in 0..N {
                    let at = v.push(tag(p, i));
                    assert_eq!(v.get(at), Some(&tag(p, i)));
                }
            });
        }
    });
    assert_eq!(v.len(), THREADS * N);
    let len = THREADS * N;
    let seen = counters(len);
    v.iter_mut().for_each(|x| *x += len);
    for x in v.take() {
        let original = x.checked_sub(len).expect("iter_mut reached this element");
        seen[original].fetch_add(1, Ordering::Relaxed);
    }
    exactly_once(&seen);
    assert!(v.is_empty());
}

#[test]
fn pushlist_push_and_take() {
    let list = PushList::default();
    let seen = counters(THREADS * N);
    let done = AtomicUsize::new(0);
    thread::scope(|s| {
        for p in 0..THREADS {
            let (list, done) = (&list, &done);
            s.spawn(move || {
                (0..N).for_each(|i| list.push(tag(p, i)).unwrap());
                done.fetch_add(1, Ordering::Release);
            });
        }
        s.spawn(|| {
            loop {
                let finished = done.load(Ordering::Acquire) == THREADS;
                list.take().for_each(|v| {
                    seen[v].fetch_add(1, Ordering::Relaxed);
                });
                if finished {
                    break;
                }
            }
        });
    });
    exactly_once(&seen);
}

#[test]
fn pushlist_seal() {
    let list = PushList::default();
    let seen = counters(THREADS * N);
    let start = Start::new(THREADS + 1);
    let sealed = AtomicBool::new(false);
    thread::scope(|s| {
        for p in 0..THREADS {
            let (list, seen, start) = (&list, &seen, &start);
            s.spawn(move || {
                start.wait();
                for i in 0..N {
                    if let Err(v) = list.push(tag(p, i)) {
                        seen[v].fetch_add(1, Ordering::Relaxed);
                    }
                }
            });
        }
        start.wait();
        list.seal().for_each(|v| {
            seen[v].fetch_add(1, Ordering::Relaxed);
        });
        sealed.store(true, Ordering::Release);
    });
    assert!(sealed.load(Ordering::Acquire) && list.is_sealed());
    exactly_once(&seen);
}

#[test]
fn chain_concurrent_push() {
    let c = Chain::default();
    thread::scope(|s| {
        for p in 0..THREADS {
            let c = &c;
            s.spawn(move || {
                for i in 0..N {
                    assert_eq!(*c.push(tag(p, i)), tag(p, i));
                }
            });
        }
    });
    let seen = counters(THREADS * N);
    for &v in c.iter() {
        seen[v].fetch_add(1, Ordering::Relaxed);
    }
    exactly_once(&seen);
}

struct Guest {
    tag: usize,
    over: AtomicBool,
}

impl Guest {
    fn new(tag: usize) -> Arc<Self> {
        Arc::new(Self { tag, over: AtomicBool::new(false) })
    }

    fn leave(&self) -> bool {
        !self.over.swap(true, Ordering::SeqCst)
    }

    fn is_over(&self) -> bool {
        self.over.load(Ordering::SeqCst)
    }
}

fn present(r: &Roster<Guest>) -> Vec<usize> {
    let mut tags = Vec::new();
    r.walk(|g| {
        if !g.is_over() {
            tags.push(g.tag);
        }
        std::ops::ControlFlow::Continue(())
    });
    tags
}

#[test]
fn roster_keeps_the_order_and_prunes_only_what_is_over() {
    let r = Roster::default();
    let guests: Vec<_> = (0..6).map(Guest::new).collect();
    for g in &guests {
        r.push(Arc::clone(g));
    }
    r.prune(true, Guest::is_over);
    assert_eq!((present(&r), r.len()), (vec![0, 1, 2, 3, 4, 5], 6), "nobody is over");
    for i in [0, 3] {
        guests[i].leave();
    }
    r.prune(false, Guest::is_over);
    assert_eq!((present(&r), r.len()), (vec![1, 2, 4, 5], 5), "the front goes, the middle stays linked");
    r.prune(true, Guest::is_over);
    assert_eq!((present(&r), r.len()), (vec![1, 2, 4, 5], 4));
    assert_eq!(Arc::strong_count(&guests[3]), 1, "what is out is freed once nobody is inside");
    assert_eq!(Arc::strong_count(&guests[1]), 2, "what is in is not");
    for g in &guests {
        g.leave();
    }
    r.prune(true, Guest::is_over);
    assert_eq!((present(&r), r.len()), (vec![], 1), "the last node stays, as pushes hang on it");
    r.push(Guest::new(9));
    r.prune(true, Guest::is_over);
    assert_eq!((present(&r), r.len()), (vec![9], 1));
}

#[test]
fn roster_guests_leave_exactly_once_under_pushes_walks_and_prunes() {
    let r = Roster::default();
    let seen = counters(N * THREADS);
    let start = Start::new(THREADS * 2);
    let pushing = AtomicUsize::new(THREADS);
    thread::scope(|s| {
        for p in 0..THREADS {
            let (r, seen, start, pushing) = (&r, &seen, &start, &pushing);
            s.spawn(move || {
                start.wait();
                for i in 0..N {
                    let g = Guest::new(tag(p, i));
                    r.push(Arc::clone(&g));
                    if i % 3 == 0 {
                        if g.leave() {
                            seen[g.tag].fetch_add(1, Ordering::Relaxed);
                        }
                        r.prune(i % 2 == 0, Guest::is_over);
                    }
                }
                pushing.fetch_sub(1, Ordering::SeqCst);
            });
            s.spawn(move || {
                start.wait();
                loop {
                    let done = pushing.load(Ordering::SeqCst) == 0;
                    let (mut last, mut found) = ([None; THREADS], 0);
                    r.walk(|g| {
                        let (by, i) = (g.tag / N, g.tag % N);
                        assert!(last[by].is_none_or(|l| l < i), "one thread's pushes are walked in order");
                        last[by] = Some(i);
                        if g.leave() {
                            seen[g.tag].fetch_add(1, Ordering::Relaxed);
                            found += 1;
                        }
                        if found == 8 { std::ops::ControlFlow::Break(()) } else { std::ops::ControlFlow::Continue(()) }
                    });
                    r.prune(false, Guest::is_over);
                    if done && found == 0 {
                        break;
                    }
                }
            });
        }
    });
    exactly_once(&seen);
    r.prune(true, Guest::is_over);
    assert!(r.len() <= 1, "{} left", r.len());
}
