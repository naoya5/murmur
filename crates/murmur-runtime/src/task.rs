//! The executor ports. The runtime asks the shell for threads and never builds a runtime of its
//! own, so the Tauri shell keeps using its async runtime and the Rune shell its own.
//!
//! `spawn_blocking` returns `Result<R, String>` where the shell's handle would return a
//! `JoinError`: the error only says the job could not finish, and every caller already words it
//! for its own layer.

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

use tokio::runtime::Handle;
use tokio::sync::oneshot;

/// Runs `future` in the background. Dropping the future's handle detaches it, as before.
pub fn spawn<F>(future: F)
where
    F: Future<Output = ()> + Send + 'static,
{
    match Handle::try_current() {
        Ok(handle) => {
            handle.spawn(future);
        }
        // The main thread before the shell's runtime starts: a thread of its own keeps the task
        // running instead of dropping it.
        Err(_) => on_new_thread(future),
    }
}

/// A blocking job's result. One type whatever ran it, so call sites do not care where it ran.
pub struct BlockingJoin<R> {
    rx: oneshot::Receiver<Result<R, String>>,
}

impl<R> Future for BlockingJoin<R> {
    type Output = Result<R, String>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        match Pin::new(&mut this.rx).poll(cx) {
            Poll::Ready(Ok(result)) => Poll::Ready(result),
            Poll::Ready(Err(_)) => Poll::Ready(Err("the background job did not finish".to_owned())),
            Poll::Pending => Poll::Pending,
        }
    }
}

/// Runs `job` on the shell's blocking pool. Dropping the result detaches the job (it still runs).
pub fn spawn_blocking<F, R>(job: F) -> BlockingJoin<R>
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    let (tx, rx) = oneshot::channel();
    match Handle::try_current() {
        Ok(handle) => {
            handle.spawn_blocking(move || {
                let _ = tx.send(Ok(job()));
            });
        }
        Err(_) => {
            let spawned = std::thread::Builder::new()
                .name("murmur-blocking".to_owned())
                .spawn(move || {
                    let _ = tx.send(Ok(job()));
                });
            if let Err(error) = spawned {
                tracing::error!(%error, "blocking thread not started");
            }
        }
    }
    BlockingJoin { rx }
}

/// Runs `future` on a thread of its own with a runtime for it alone.
fn on_new_thread<F>(future: F)
where
    F: Future<Output = ()> + Send + 'static,
{
    let spawned = std::thread::Builder::new()
        .name("murmur-task".to_owned())
        .spawn(move || {
            match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime.block_on(future),
                Err(error) => tracing::error!(%error, "no runtime for a background task"),
            }
        });
    if let Err(error) = spawned {
        tracing::error!(%error, "task thread not started");
    }
}
