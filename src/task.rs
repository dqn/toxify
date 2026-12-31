use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, Builder, ScopedJoinHandle, available_parallelism};

use crate::errors::{Error, Result};
use crate::queue::Queue;

/// A value that another thread is about to give, which any number of threads can wait for.
pub struct Task<T>(Arc<(Mutex<Option<Result<T>>>, Condvar)>);

impl<T> Clone for Task<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T: Clone> Task<T> {
    pub fn pending() -> Self {
        Self(Arc::new((Mutex::new(None), Condvar::new())))
    }

    pub fn ready(value: T) -> Self {
        Self(Arc::new((Mutex::new(Some(Ok(value))), Condvar::new())))
    }

    /// Give it what `work` returns, also when that panics, so that nobody waits for ever.
    pub fn fill(&self, work: impl FnOnce() -> Result<T>) {
        let outcome = catch_unwind(AssertUnwindSafe(work));
        let (result, panicked) = match outcome {
            Ok(result) => (result, None),
            Err(panic) => (Err(Error::exit("a thread of karaburi panicked")), Some(panic)),
        };
        *self.0.0.lock().unwrap() = Some(result);
        self.0.1.notify_all();
        if let Some(panic) = panicked {
            resume_unwind(panic);
        }
    }

    pub fn wait(&self) -> Result<T> {
        let mut value = self.0.0.lock().unwrap();
        loop {
            match &*value {
                Some(result) => return result.clone(),
                None => value = self.0.1.wait(value).unwrap(),
            }
        }
    }
}

impl<T: Clone + Send + 'static> Task<T> {
    pub fn spawn(work: impl FnOnce() -> Result<T> + Send + 'static) -> Self {
        let task = Self::pending();
        let filled = task.clone();
        thread::spawn(move || filled.fill(work));
        task
    }
}

/// How many threads can run at the same time.
pub fn cores() -> usize {
    available_parallelism().map_or(1, |cores| cores.get())
}

/// What each of the threads returns, once all have ended. A panic in one goes on in this one.
pub fn join_all<R>(threads: Vec<ScopedJoinHandle<R>>) -> Vec<R> {
    threads.into_iter().map(|thread| thread.join().unwrap_or_else(|panic| resume_unwind(panic))).collect()
}

/// Do something with each item at once, and give all of the results once each has ended, or the first error.
pub fn at_once<T: Sync, R: Send>(items: &[T], work: impl Fn(&T) -> Result<R> + Sync) -> Result<Vec<R>> {
    if let [one] = items {
        return Ok(vec![work(one)?]);
    }
    let work = &work;
    thread::scope(|scope| {
        let threads = items.iter().map(|item| scope.spawn(move || work(item))).collect();
        join_all(threads).into_iter().collect()
    })
}

/// The stack of a thread that can have to parse deeply nested code, which is as much as the main thread has.
const DEEP: usize = 8 << 20;

/// Do something with every item, in as many threads as `workers`.
pub fn spread<T: Sync, R: Send>(items: &[T], workers: usize, work: impl Fn(&T) -> R + Sync) -> Vec<R> {
    spread_with(items, workers, || (), |(), item| work(item))
}

/// The same, where each thread has a state of its own.
pub fn spread_with<T: Sync, R: Send, S>(
    items: &[T],
    workers: usize,
    state: impl Fn() -> S + Sync,
    work: impl Fn(&mut S, &T) -> R + Sync,
) -> Vec<R> {
    let next = AtomicUsize::new(0);
    let take = || {
        let mut own = state();
        let mut found = Vec::new();
        while let Some((index, item)) = Some(next.fetch_add(1, Ordering::Relaxed)).and_then(|index| Some((index, items.get(index)?))) {
            found.push((index, work(&mut own, item)));
        }
        found
    };
    let mut found = if workers.min(items.len()) < 2 {
        take()
    } else {
        thread::scope(|scope| {
            let start = |_| Builder::new().stack_size(DEEP).spawn_scoped(scope, take).expect("a thread starts");
            join_all((0..workers.min(items.len())).map(start).collect()).into_iter().flatten().collect()
        })
    };
    found.sort_unstable_by_key(|(index, _)| *index);
    found.into_iter().map(|(_, result)| result).collect()
}

/// Do something that can give more to do, starting with `first`, in as many threads as `workers`. It
/// returns what `visit` adds to its second argument, in any order.
pub fn walk<T: Send, R: Send>(
    first: impl IntoIterator<Item = T>,
    workers: usize,
    visit: impl Fn(T, &mut Vec<R>) -> io::Result<Vec<T>> + Sync,
) -> io::Result<Vec<R>> {
    let queue = Queue::new(first);
    let work = || {
        let mut found = Vec::new();
        while let Some(item) = queue.take() {
            match visit(item, &mut found) {
                Ok(more) => queue.done(more),
                Err(error) => {
                    queue.stop();
                    return Err(error);
                }
            }
        }
        Ok(found)
    };
    thread::scope(|scope| {
        let found: io::Result<Vec<Vec<R>>> = join_all((0..workers).map(|_| scope.spawn(work)).collect()).into_iter().collect();
        Ok(found?.into_iter().flatten().collect())
    })
}
