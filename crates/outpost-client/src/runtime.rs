//! Scheduling for the shared client. Phones and desktop use Tokio directly.
//! The browser drives the same tasks and deadlines on its JS event loop.
#[cfg(not(target_family = "wasm"))]
pub use tokio::{
    spawn,
    task::AbortHandle,
    time::{Instant, sleep, sleep_until, timeout},
};

#[cfg(not(target_family = "wasm"))]
pub(crate) fn spawn_abortable(job: impl Future<Output = ()> + Send + 'static) -> AbortHandle {
    spawn(job).abort_handle()
}

#[cfg(target_family = "wasm")]
pub use web::*;

#[cfg(target_family = "wasm")]
mod web {
    pub use futures_util::future::AbortHandle;
    use std::time::Duration;
    use tokio::sync::oneshot;
    use wasm_bindgen_futures::spawn_local;
    pub use web_time::Instant;

    pub fn spawn<T: 'static>(job: impl Future<Output = T> + 'static) -> oneshot::Receiver<T> {
        let (tx, rx) = oneshot::channel();
        spawn_local(async move {
            let _ = tx.send(job.await);
        });
        rx
    }

    pub(crate) fn spawn_abortable(job: impl Future<Output = ()> + 'static) -> AbortHandle {
        let (job, handle) = futures_util::future::abortable(job);
        spawn_local(async move {
            let _ = job.await;
        });
        handle
    }

    // Browser timers take signed 32-bit milliseconds. A login can last
    // longer than that, so recheck the remaining time after each interval.
    pub async fn sleep(delay: Duration) {
        sleep_until(Instant::now() + delay).await
    }

    pub async fn sleep_until(deadline: Instant) {
        let limit = Duration::from_millis(i32::MAX as u64);
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return;
            }
            futures_timer::Delay::new(remaining.min(limit).max(Duration::from_millis(1))).await;
        }
    }

    pub(crate) async fn timeout<F: Future>(limit: Duration, job: F) -> Result<F::Output, std::io::ErrorKind> {
        tokio::select! {
            result = job => Ok(result),
            _ = sleep(limit) => Err(std::io::ErrorKind::TimedOut),
        }
    }
}
