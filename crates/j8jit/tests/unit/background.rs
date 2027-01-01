use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use super::{Answer, Background, Compilers, Machine, Worker};

const LIMIT: Duration = Duration::from_secs(20);

/// The answer, or a failure when it does not come: a job nobody was woken for.
fn wait<T>(mut answer: Answer<T>) -> Option<T> {
    let until = Instant::now() + LIMIT;
    loop {
        if let Some(a) = answer.try_take() {
            return a;
        }
        assert!(Instant::now() < until, "a job was never run");
        std::thread::sleep(Duration::from_micros(20));
    }
}

#[test]
fn every_job_is_answered_once_also_after_the_threads_went_to_sleep() {
    const ROUNDS: usize = 300;
    const SENDERS: usize = 4;
    let background = Background::start(Machine::default()).expect("threads");
    let ran = Arc::new(AtomicUsize::new(0));
    std::thread::scope(|s| {
        for t in 0..SENDERS {
            let (background, ran) = (&background, &ran);
            s.spawn(move || {
                for i in 0..ROUNDS {
                    let ran = Arc::clone(ran);
                    // One at a time, so that the threads go to sleep between jobs again and again.
                    let answer = background.submit(move |_| {
                        ran.fetch_add(1, Ordering::Relaxed);
                        t * ROUNDS + i
                    });
                    assert_eq!(wait(answer.expect("the threads are there")), Some(t * ROUNDS + i));
                }
            });
        }
    });
    assert_eq!(ran.load(Ordering::Relaxed), SENDERS * ROUNDS);
}

#[test]
fn a_panic_is_answered_with_nothing_and_the_thread_goes_on() {
    let background = Background::start(Machine::default()).expect("threads");
    let answers: Vec<_> = (0..32).map(|i| background.submit(move |_| if i % 2 == 0 { panic!("a job panics") } else { i }).expect("the threads are there")).collect();
    for (i, a) in answers.into_iter().enumerate() {
        assert_eq!(wait(a), (i % 2 == 1).then_some(i));
    }
}

#[test]
fn dropping_it_ends_the_threads_after_the_jobs() {
    for _ in 0..50 {
        let background = Background::start(Machine::default()).expect("threads");
        let desk = Arc::downgrade(&background.0);
        let answers: Vec<_> = (0..16).map(|i| background.submit(move |_| i).expect("the threads are there")).collect();
        drop(background);
        for (i, a) in answers.into_iter().enumerate() {
            assert_eq!(wait(a), Some(i));
        }
        let until = Instant::now() + LIMIT;
        while desk.strong_count() > 0 {
            assert!(Instant::now() < until, "a thread was not woken to end");
            std::thread::sleep(Duration::from_micros(20));
        }
    }
}

#[test]
fn nothing_is_taken_when_the_threads_are_gone() {
    let background = Background(Arc::default());
    assert!(background.submit(|_| ()).is_none());
}

#[test]
fn those_with_one_machine_put_it_together_once() {
    let known = |machine: &Machine| machine.0.iter().count();
    let compile = |c: &Compilers| _ = c.backend();
    let (shared, other) = (Machine::default(), Machine::default());
    let (first, second) = (Background::start(shared.clone()).expect("threads"), Background::start(shared.clone()).expect("threads"));
    // The second starts when the first knows it
    wait(first.submit(compile).expect("the threads are there")).expect("a backend");
    let after_first = known(&shared);
    drop(first);
    wait(second.submit(compile).expect("the threads are there")).expect("a backend");
    Worker::from(shared.clone()).run(compile).expect("a backend");
    assert!((1..=2).contains(&after_first) && known(&shared) <= 2, "{after_first}, then {}", known(&shared));
    assert_eq!(known(&other), 0);

    // One after the other it is once
    for _ in 0..3 {
        Worker::from(other.clone()).run(compile).expect("a backend");
    }
    assert_eq!(known(&other), 1);

    // The tables go with the last that has them
    let tables = Arc::downgrade(&other.0);
    let mut last = Worker::from(other);
    last.run(|_| panic!("the compiler is made anew")).unwrap_or(());
    last.run(compile).expect("a backend");
    assert_eq!(known(last.machine()), 1);
    drop(last);
    assert!(tables.upgrade().is_none());
}
