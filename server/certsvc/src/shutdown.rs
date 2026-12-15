//! Graceful shutdown (production gate CR-008; SOC 2 CC7.4, ISO 27001
//! A.8.14).  Before this gate SIGTERM ended the process with approvals and
//! revocations still running in their detached tasks (`portal::detached`):
//! a revocation cut after OpenBao revoked ended like a process death, with
//! only its `certificate_revocation_started` row as the trace.
//!
//! `Shutdown` is the drain state shared by the listeners, the scheduler and
//! the portal: once `begin` is called, new work is refused (`is_draining`),
//! the listeners stop accepting (`draining`), and `wait` gives the tasks
//! registered on the `TaskTracker` up to the grace
//! (`CERTSVC_SHUTDOWN_GRACE_SECONDS`) to finish, returning how many did not.
//! Those end exactly like a process death; the caller exits non-zero.

use std::{future::Future, sync::Arc, time::Duration};

use tokio::sync::watch;
use tokio_util::task::TaskTracker;

#[derive(Clone)]
pub struct Shutdown {
    draining: Arc<watch::Sender<bool>>,
    tracker: TaskTracker,
}

impl Shutdown {
    #[must_use]
    pub fn new() -> Self {
        let (draining, _) = watch::channel(false);
        Self {
            draining: Arc::new(draining),
            tracker: TaskTracker::new(),
        }
    }

    /// Starts the drain.  Idempotent.
    pub fn begin(&self) {
        // send_replace: stores the value even with no receiver subscribed.
        self.draining.send_replace(true);
    }

    #[must_use]
    pub fn is_draining(&self) -> bool {
        *self.draining.borrow()
    }

    /// Resolves once `begin` was called (at once if it already was).  Owns
    /// its receiver, so it can be handed to `with_graceful_shutdown`.
    pub fn draining(&self) -> impl Future<Output = ()> + Send + 'static {
        let mut receiver = self.draining.subscribe();
        async move {
            if receiver.wait_for(|draining| *draining).await.is_err() {
                // Every sender is gone, so nobody can begin a drain any more.
                std::future::pending::<()>().await;
            }
        }
    }

    /// The tasks a drain waits for: detached issuance/approval/revocation
    /// tasks, board connections and the scheduler.
    #[must_use]
    pub fn tracker(&self) -> &TaskTracker {
        &self.tracker
    }

    /// Closes the tracker and waits up to `grace` for its tasks.  Returns the
    /// number still running afterwards (0: everything drained).  A task
    /// spawned after the close is still waited for; the portal refuses new
    /// work once draining, so only work already admitted gets here.
    pub async fn wait(&self, grace: Duration) -> usize {
        self.tracker.close();
        let _ = tokio::time::timeout(grace, self.tracker.wait()).await;
        self.tracker.len()
    }
}

impl Default for Shutdown {
    fn default() -> Self {
        Self::new()
    }
}

/// Resolves on SIGTERM or SIGINT (one `Signals` for one delivery).
pub async fn signal() {
    Signals::new().recv().await;
}

/// SIGTERM + SIGINT listeners registered when this is CREATED, not when it
/// is first awaited (review round 1): main.rs keeps the same `Signals` for
/// the second signal, so one that arrives between the first and `begin()`
/// is queued in the stream instead of falling into a registration gap.
/// A handler that cannot be installed is logged and that signal is not
/// awaited (the other still is); with none installable `recv` never
/// resolves and the process ends as before the gate.
pub struct Signals {
    #[cfg(unix)]
    terminate: Option<tokio::signal::unix::Signal>,
    #[cfg(unix)]
    interrupt: Option<tokio::signal::unix::Signal>,
}

impl Signals {
    /// Registers the listeners; must run inside the tokio runtime.
    #[must_use]
    pub fn new() -> Self {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{signal, SignalKind};

            let register = |name: &str, kind: SignalKind| match signal(kind) {
                Ok(stream) => Some(stream),
                Err(error) => {
                    eprintln!("event=signal_handler_failed signal={name} error={error}");
                    None
                }
            };
            Self {
                terminate: register("SIGTERM", SignalKind::terminate()),
                interrupt: register("SIGINT", SignalKind::interrupt()),
            }
        }
        #[cfg(not(unix))]
        {
            Self {}
        }
    }

    /// The next SIGTERM or SIGINT delivered since `new` (or the last `recv`).
    pub async fn recv(&mut self) {
        #[cfg(unix)]
        {
            tokio::select! {
                () = received(self.terminate.as_mut()) => {}
                () = received(self.interrupt.as_mut()) => {}
            }
        }
        #[cfg(not(unix))]
        {
            if tokio::signal::ctrl_c().await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    }
}

impl Default for Signals {
    fn default() -> Self {
        Self::new()
    }
}

/// One delivery of `stream`; never resolves for a missing handler or a
/// stream that ended.
#[cfg(unix)]
async fn received(stream: Option<&mut tokio::signal::unix::Signal>) {
    if let Some(stream) = stream {
        if stream.recv().await.is_some() {
            return;
        }
    }
    std::future::pending::<()>().await;
}
