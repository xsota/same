//! The Tokio runtime owned by [`super::SameAppView`], with a bounded teardown.
//!
//! The view is dropped on the UI thread when its window closes. A plain
//! [`tokio::runtime::Runtime`] drop waits, without limit, for every started
//! `spawn_blocking` task. On Windows Tokio reads child stdio on the blocking
//! pool, so one idle agent or MCP server (for example a `wsl.exe` that is
//! still running) keeps such a read pending forever. The UI thread then never
//! returns to the message loop: gpui cannot untrack the destroyed window, its
//! vsync thread logs `RedrawWindow` failures (`0x80070578`) every frame, and
//! the posted quit is never processed. This wrapper gives up on stuck blocking
//! work after [`RUNTIME_SHUTDOWN_TIMEOUT`] instead.

use std::future::Future;
use std::ops::Deref;
use std::time::Duration;

use tokio::runtime::{Handle, Runtime};

/// The longest the UI thread waits for blocking tasks when the runtime drops.
/// Tasks still running afterwards are abandoned and end with the process.
pub(crate) const RUNTIME_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(500);

pub(crate) struct AppRuntime {
    /// Always `Some` until dropped.
    rt: Option<Runtime>,
    shutdown_timeout: Duration,
}

impl AppRuntime {
    pub(crate) fn new() -> std::io::Result<Self> {
        Ok(Self::with_shutdown_timeout(
            Runtime::new()?,
            RUNTIME_SHUTDOWN_TIMEOUT,
        ))
    }

    fn with_shutdown_timeout(rt: Runtime, shutdown_timeout: Duration) -> Self {
        Self {
            rt: Some(rt),
            shutdown_timeout,
        }
    }
}

impl AppRuntime {
    /// Runs `cleanup` to completion where it can, for an owner about to drop
    /// this runtime:
    ///
    /// - outside any async context, blocks on it here;
    /// - inside another runtime (where blocking panics), spawns it there, since
    ///   a task spawned on this runtime would be cancelled by its teardown;
    /// - inside this runtime itself, nothing spawned survives, so `cleanup` is
    ///   dropped and `fallback` runs synchronously instead.
    pub(crate) fn run_before_drop<F>(&self, cleanup: F, fallback: impl FnOnce())
    where
        F: Future<Output = ()> + Send + 'static,
    {
        match Handle::try_current() {
            Ok(current) if current.id() != self.handle().id() => {
                current.spawn(cleanup);
            }
            Ok(_) => {
                drop(cleanup);
                fallback();
            }
            Err(_) => self.block_on(cleanup),
        }
    }
}

impl Deref for AppRuntime {
    type Target = Runtime;

    fn deref(&self) -> &Runtime {
        self.rt.as_ref().expect("runtime is present until dropped")
    }
}

impl Drop for AppRuntime {
    fn drop(&mut self) {
        let Some(rt) = self.rt.take() else {
            return;
        };
        // Blocking (as `shutdown_timeout` does) panics inside an async context;
        // there, only signal the shutdown.
        if Handle::try_current().is_ok() {
            rt.shutdown_background();
        } else {
            rt.shutdown_timeout(self.shutdown_timeout);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Instant;

    #[test]
    fn drop_does_not_wait_for_stuck_blocking_task() {
        let rt =
            AppRuntime::with_shutdown_timeout(Runtime::new().unwrap(), Duration::from_millis(100));
        let (started_tx, started_rx) = mpsc::channel();
        // Stands in for a blocking read on a child's stdout that never returns.
        let (_never_tx, never_rx) = mpsc::channel::<()>();
        rt.spawn_blocking(move || {
            started_tx.send(()).unwrap();
            let _ = never_rx.recv();
        });
        started_rx.recv().unwrap();

        let start = Instant::now();
        drop(rt);
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "runtime drop blocked for {:?}",
            start.elapsed()
        );
    }

    fn test_runtime() -> AppRuntime {
        AppRuntime::with_shutdown_timeout(Runtime::new().unwrap(), Duration::from_millis(100))
    }

    /// A cleanup that only finishes after a while, and reports when it did.
    fn slow_cleanup() -> (
        impl Future<Output = ()> + Send + 'static,
        mpsc::Receiver<()>,
    ) {
        let (done_tx, done_rx) = mpsc::channel();
        let cleanup = async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let _ = done_tx.send(());
        };
        (cleanup, done_rx)
    }

    #[test]
    fn run_before_drop_blocks_outside_async_context() {
        let rt = test_runtime();
        let (cleanup, done) = slow_cleanup();
        rt.run_before_drop(cleanup, || panic!("fallback must not run"));
        assert!(done.try_recv().is_ok());
    }

    #[test]
    fn run_before_drop_outlives_runtime_inside_other_runtime() {
        let rt = test_runtime();
        let outer = Runtime::new().unwrap();
        let (cleanup, done) = slow_cleanup();
        outer.block_on(async move {
            rt.run_before_drop(cleanup, || panic!("fallback must not run"));
            // The owner drops the runtime right after; the cleanup must
            // still finish.
            drop(rt);
        });
        assert!(done.recv_timeout(Duration::from_secs(5)).is_ok());
    }

    #[test]
    fn run_before_drop_falls_back_inside_own_runtime() {
        let rt = test_runtime();
        let (cleanup, _done) = slow_cleanup();
        let mut fell_back = false;
        rt.block_on(async {
            rt.run_before_drop(cleanup, || fell_back = true);
        });
        assert!(fell_back);
    }

    #[test]
    fn drop_inside_async_context_does_not_panic() {
        let inner =
            AppRuntime::with_shutdown_timeout(Runtime::new().unwrap(), Duration::from_millis(100));
        let outer = Runtime::new().unwrap();
        outer.block_on(async move { drop(inner) });
    }
}
