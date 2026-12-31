use std::collections::VecDeque;
use std::sync::{Condvar, Mutex};

struct State<T> {
    items: VecDeque<T>,
    /// What to do once there is nothing else.
    later: VecDeque<T>,
    /// How many were taken and are not done.
    open: usize,
    is_stopped: bool,
}

/// Things to do, where doing one can add others.
pub struct Queue<T> {
    state: Mutex<State<T>>,
    changed: Condvar,
}

impl<T> Queue<T> {
    pub fn new(items: impl IntoIterator<Item = T>) -> Self {
        Self::with_later(items, [])
    }

    pub fn with_later(items: impl IntoIterator<Item = T>, later: impl IntoIterator<Item = T>) -> Self {
        let state = State { items: items.into_iter().collect(), later: later.into_iter().collect(), open: 0, is_stopped: false };
        Self { state: Mutex::new(state), changed: Condvar::new() }
    }

    /// The next one, or None when all are done. It waits while one that is not done can add others.
    pub fn take(&self) -> Option<T> {
        let waits = |state: &mut State<T>| !state.is_stopped && state.items.is_empty() && state.later.is_empty() && state.open > 0;
        let mut state = self.changed.wait_while(self.state.lock().unwrap(), waits).unwrap();
        if state.is_stopped {
            return None;
        }
        let item = state.items.pop_front().or_else(|| state.later.pop_front())?;
        state.open += 1;
        Some(item)
    }

    pub fn done(&self, more: impl IntoIterator<Item = T>) {
        self.done_with_later(more, []);
    }

    pub fn done_with_later(&self, more: impl IntoIterator<Item = T>, later: impl IntoIterator<Item = T>) {
        let mut state = self.state.lock().unwrap();
        state.items.extend(more);
        state.later.extend(later);
        state.open -= 1;
        self.changed.notify_all();
    }

    /// Give out nothing more, although some are not done.
    pub fn stop(&self) {
        self.state.lock().unwrap().is_stopped = true;
        self.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use std::thread;

    use super::*;

    #[test]
    fn waits_for_what_one_that_is_not_done_can_add() {
        let queue = Queue::new(["a"]);
        assert_eq!(queue.take(), Some("a"));
        thread::scope(|scope| {
            let waiting = [scope.spawn(|| queue.take()), scope.spawn(|| queue.take())];
            queue.done(["b"]);
            while !waiting.iter().any(|one| one.is_finished()) {
                thread::yield_now();
            }
            assert_eq!(waiting.iter().filter(|one| one.is_finished()).count(), 1);
            queue.done([]);
            let mut taken = waiting.map(|one| one.join().unwrap());
            taken.sort_unstable();
            assert_eq!(taken, [None, Some("b")]);
        });
    }

    #[test]
    fn leaves_what_is_for_later_to_the_end() {
        let queue = Queue::with_later(["a"], ["later"]);
        assert_eq!(queue.take(), Some("a"));
        queue.done_with_later(["b"], ["last"]);
        assert_eq!([queue.take(), queue.take(), queue.take()], [Some("b"), Some("later"), Some("last")]);
    }

    #[test]
    fn gives_out_nothing_more_once_it_is_stopped() {
        let queue = Queue::new(["a", "b"]);
        assert_eq!((queue.take(), queue.take()), (Some("a"), Some("b")));
        thread::scope(|scope| {
            let waiting = scope.spawn(|| queue.take());
            queue.stop();
            assert_eq!(waiting.join().unwrap(), None);
        });
        queue.done(["c"]);
        assert_eq!(queue.take(), None);
    }
}
