//! Running and taking turns in `async` code, on a host with threads and on one without.
use std::future::Future;
use std::pin::pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::Thread;

struct Unpark(Thread);

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

/// Runs a future to its end on this thread. For a host whose web calls block.
pub fn block_on<F: Future>(work: F) -> F::Output {
    let mut work = pin!(work);
    let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
    let mut cx = Context::from_waker(&waker);
    loop {
        if let Poll::Ready(out) = work.as_mut().poll(&mut cx) {
            return out;
        }
        std::thread::park();
    }
}

/// One at a time, also across an `await` (a `Mutex` held there would lock up
/// a host with a single thread).
#[derive(Default)]
pub struct Turn(Mutex<Line>);

#[derive(Default)]
struct Line {
    taken: bool,
    waiting: Vec<Waker>,
}

pub struct Taken<'a>(&'a Turn);

impl Turn {
    fn line(&self) -> std::sync::MutexGuard<'_, Line> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Waits for the turn, which ends when the answer is dropped.
    pub async fn take(&self) -> Taken<'_> {
        std::future::poll_fn(|cx| {
            let mut line = self.line();
            if line.taken {
                line.waiting.push(cx.waker().clone());
                return Poll::Pending;
            }
            line.taken = true;
            Poll::Ready(())
        }).await;
        Taken(self)
    }
}

impl Drop for Taken<'_> {
    fn drop(&mut self) {
        let waiting = {
            let mut line = self.0.line();
            line.taken = false;
            std::mem::take(&mut line.waiting)
        };
        waiting.into_iter().for_each(Waker::wake);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn turns_never_overlap() {
        let (turn, inside, done) = (Turn::default(), AtomicUsize::new(0), AtomicUsize::new(0));
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| for _ in 0..50 {
                    block_on(async {
                        let _mine = turn.take().await;
                        assert_eq!(inside.fetch_add(1, Ordering::SeqCst), 0);
                        std::thread::yield_now();
                        inside.fetch_sub(1, Ordering::SeqCst);
                        done.fetch_add(1, Ordering::SeqCst);
                    });
                });
            }
        });
        assert_eq!(done.load(Ordering::SeqCst), 200);
    }

    #[test]
    fn waiting_ends_when_the_turn_does() {
        let turn = Turn::default();
        let mine = block_on(turn.take());
        let mut second = pin!(turn.take());
        let mut cx = Context::from_waker(Waker::noop());
        assert!(second.as_mut().poll(&mut cx).is_pending());
        drop(mine);
        assert!(second.as_mut().poll(&mut cx).is_ready());
    }
}
