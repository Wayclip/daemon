use std::time::{Duration, Instant};

use strum_macros::Display;

use crate::{common::gst::bus::CoreEvent, linux::DaemonCore};

const RECOVERY_TIMEOUT: Duration = Duration::from_secs(30);
const RECOVERY_COOLDOWN: Duration = Duration::from_secs(1);

/// Why a recovery was requested
#[derive(Debug, Clone, PartialEq, Eq, Display)]
pub enum Problem {
    #[strum(serialize = "video stalled")]
    Stalled,
    #[strum(serialize = "guard dropped every frame")]
    Failed,
    #[strum(serialize = "unexpected EOS")]
    Eos,
    #[strum(to_string = "{0}")]
    Pipeline(String),
    #[strum(to_string = "previous recovery failed: {0}")]
    RecoveryFailed(String),
}

impl Problem {
    pub fn from_event(event: CoreEvent) -> Self {
        match event {
            CoreEvent::PipelineEos => Self::Eos,
            CoreEvent::PipelineError(msg) => Self::Pipeline(msg),
        }
    }
}

#[derive(Default)]
pub struct Recovery {
    due: Option<(Instant, Problem)>,
}

impl Recovery {
    pub fn pending(&self) -> bool {
        self.due.is_some()
    }

    pub fn schedule(&mut self, problem: Problem) {
        if self.due.is_some() {
            return;
        }

        log::warn!("pipeline problem {problem} scheduling recovery");
        self.due = Some((Instant::now() + RECOVERY_COOLDOWN, problem));
    }

    fn take_due(&mut self) -> Option<Problem> {
        let (_, problem) = self.due.take_if(|(due, _)| Instant::now() >= *due)?;
        Some(problem)
    }
}

impl DaemonCore {
    pub async fn run_due_recovery(&mut self) {
        let Some(problem) = self.recovery.take_due() else {
            return;
        };

        log::warn!("running recovery {problem}");

        let settings = self.current_session.user_settings.clone();
        let sender = self.event_channel.0.clone();

        let res =
            tokio::time::timeout(RECOVERY_TIMEOUT, self.engine.recover(&settings, sender)).await;

        match res {
            Ok(Ok(())) => {
                while self.event_channel.1.try_recv().is_ok() {}
                log::info!("recovery successful");
            }
            Ok(Err(e)) => {
                let err = e.to_string();
                log::error!("recovery failed: {err}");
                self.recovery.schedule(Problem::RecoveryFailed(err));
            }
            Err(_) => {
                let err = format!("timed out after {}s", RECOVERY_TIMEOUT.as_secs());
                log::error!("recovery failed: {err}");
                self.recovery.schedule(Problem::RecoveryFailed(err));
            }
        }
    }
}
