use std::time::{Duration, Instant};

use strum_macros::Display;

use crate::common::gst::bus::CoreEvent;
use crate::linux::DaemonCore;

const RECOVERY_TIMEOUT: Duration = Duration::from_secs(30);
const RECOVERY_COOLDOWN: Duration = Duration::from_secs(1);

/// Why a recovery was requested
#[derive(Debug, Clone, PartialEq, Eq, Display)]
#[allow(missing_docs)]
pub enum Problem {
    #[strum(serialize = "Video stalled")]
    Stalled,
    #[strum(serialize = "Guard dropped every frame")]
    Failed,
    #[strum(serialize = "Unexpected EOS")]
    Eos,
    #[strum(to_string = "{0}")]
    Pipeline(String),
    #[strum(to_string = "Previous recovery failed: {0}")]
    RecoveryFailed(String),
}

impl Problem {
    /// Transforms a CoreEvent struct into a Problem struct, allowing us to handle it with grace
    pub fn from_event(event: CoreEvent) -> Self {
        match event {
            CoreEvent::PipelineEos => Self::Eos,
            CoreEvent::PipelineError(msg) => Self::Pipeline(msg),
        }
    }
}

/// A struct which holds the recovery information, timestamp and problem itself, with methods to
/// schedule and take recoveries.
#[derive(Default)]
pub struct Recovery {
    due: Option<(Instant, Problem)>,
}

impl Recovery {
    /// Checks if there is a pending recovery (e.g. if it was scheduled, but not yet done)
    pub fn pending(&self) -> bool {
        self.due.is_some()
    }

    /// Schedule a new recovery. If one exists, this is a no-op.
    pub fn schedule(&mut self, problem: Problem) {
        if self.due.is_some() {
            return;
        }

        log::warn!("Scheduled recovery for {problem}");
        // the instant is current time + a cooldown
        self.due = Some((Instant::now() + RECOVERY_COOLDOWN, problem));
    }

    fn take_due(&mut self) -> Option<Problem> {
        let (_, problem) = self.due.take_if(|(due, _)| Instant::now() >= *due)?;
        Some(problem)
    }
}

impl DaemonCore {
    /// A method which runs the recovery that is pending (due)
    /// If no recovery is present, this is a no-op
    pub async fn run_pending_recovery(&mut self) {
        // exit if not pending
        let Some(problem) = self.recovery.take_due() else {
            return;
        };

        log::debug!("Running recovery for {problem}");

        // clone settings and event channel sender
        let settings = self.current_session.user_settings.clone();
        let sender = self.event_channel.0.clone();

        // call the recover method with a timeout
        let res =
            tokio::time::timeout(RECOVERY_TIMEOUT, self.engine.recover(&settings, sender)).await;

        // handle the various outcomes from a recovery (provided by tokio):
        // - successful
        // - fail
        // - timeout
        // for fail and timeout, we schedule a new recovery with appropriate Problem struct
        match res {
            Ok(Ok(())) => {
                while self.event_channel.1.try_recv().is_ok() {}
                log::debug!("Recovery successful");
            }
            Ok(Err(e)) => {
                let err = e.to_string();
                log::error!("Recovery failed: {err}");
                self.recovery.schedule(Problem::RecoveryFailed(err));
            }
            Err(_) => {
                let err = format!("timed out after {}s", RECOVERY_TIMEOUT.as_secs());
                log::error!("Recovery failed: {err}");
                self.recovery.schedule(Problem::RecoveryFailed(err));
            }
        }
    }
}
