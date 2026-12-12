//! Per-package upload evidence shared by admission, execution, and replay.

use crate::types::{
    AttemptDetail, ErrorClass, EventType, PackageProgress, PackageState, ReconciliationOutcome,
};

#[derive(Clone, Copy, Default)]
pub(crate) enum UploadWitness {
    #[default]
    None,
    Attempted {
        number: u32,
        legacy: bool,
        output_recorded: bool,
    },
    Unconfirmed(Option<u32>),
    NotLaunched(u32),
    Uploaded,
    LegacyUploaded {
        number: u32,
        retry: LegacyRetry,
    },
    LegacyVisibilityFailed(u32),
    Terminal,
}

// In v0.4.0 another pass through the loop after a readiness timeout
// advanced the saved counter but never ran Cargo. Recognize only that
// writer's per-package sequence. A modern probe or a new invocation
// cannot advance the legacy counter.
#[derive(Clone, Copy)]
pub(crate) enum LegacyRetry {
    Idle,
    Timeout,
    Scheduled(u32),
    Waiting(u32),
    Backoff,
    Closed,
}

impl LegacyRetry {
    fn observe(self, number: u32, event: &EventType) -> (u32, Self) {
        let next = match (self, event) {
            (Self::Closed, _)
            | (_, EventType::PackageStarted { .. } | EventType::PackageAttempted { .. }) => {
                Self::Closed
            }
            (_, EventType::ReadinessTimeout { .. }) => Self::Timeout,
            (
                Self::Timeout,
                EventType::RetryScheduled {
                    attempt,
                    max_attempts,
                    reason: ErrorClass::Ambiguous,
                    ..
                },
            ) if *attempt == number && *attempt > 0 && attempt < max_attempts => {
                Self::Scheduled(*max_attempts)
            }
            (Self::Scheduled(limit), EventType::PublishWaiting { reason, .. })
                if reason == "retry backoff" =>
            {
                Self::Waiting(limit)
            }
            (
                Self::Waiting(limit),
                EventType::RetryBackoffStarted {
                    attempt,
                    max_attempts,
                    reason: ErrorClass::Ambiguous,
                    ..
                },
            ) if *attempt == number && *max_attempts == limit => Self::Backoff,
            (Self::Backoff, EventType::ReadinessStarted { .. }) => {
                // The matching schedule proved number < max_attempts.
                return (number + 1, Self::Idle);
            }
            _ => Self::Idle,
        };
        (number, next)
    }
}

impl UploadWitness {
    pub(crate) fn observe(self, event: &EventType) -> Self {
        match (self, event) {
            (
                _,
                EventType::PackagePublished { .. }
                | EventType::PackageSkipped { .. }
                | EventType::PublishReconciled {
                    outcome: ReconciliationOutcome::Published { .. },
                },
            ) => Self::Terminal,
            (Self::Terminal, _) => self,
            (_, EventType::PackageUploaded) => Self::Uploaded,
            (
                Self::LegacyUploaded { number, .. },
                EventType::PackageFailed {
                    class: ErrorClass::Ambiguous,
                    ..
                },
            ) => Self::LegacyVisibilityFailed(number),
            (Self::LegacyUploaded { number, retry }, event) => {
                let (number, retry) = retry.observe(number, event);
                Self::LegacyUploaded { number, retry }
            }
            (Self::Uploaded | Self::LegacyVisibilityFailed(_), _) => self,
            (
                _,
                EventType::PackageAttempted {
                    attempt,
                    max_attempts,
                    ..
                },
            ) => Self::Attempted {
                number: *attempt,
                legacy: *max_attempts == 0,
                output_recorded: false,
            },
            (Self::Attempted { number, legacy, .. }, EventType::PackageOutput { .. }) => {
                Self::Attempted {
                    number,
                    legacy,
                    output_recorded: true,
                }
            }
            (
                Self::Attempted {
                    number,
                    legacy: false,
                    output_recorded: false,
                },
                EventType::PackageNotLaunched { attempt, .. },
            ) if number == *attempt => Self::NotLaunched(number),
            // v0.4 saved Uploaded after writing Cargo output and emitted
            // readiness before polling. Modern readiness diagnostics alone
            // cannot establish that Cargo accepted an upload.
            (
                Self::Attempted {
                    number,
                    legacy: true,
                    output_recorded: true,
                },
                EventType::ReadinessStarted { .. },
            ) => Self::LegacyUploaded {
                number,
                retry: LegacyRetry::Idle,
            },
            (
                _,
                EventType::PackageUploadUnconfirmed { .. }
                | EventType::PackageFailed {
                    class: ErrorClass::Ambiguous,
                    ..
                }
                | EventType::PublishReconciled {
                    outcome: ReconciliationOutcome::StillUnknown { .. },
                },
            ) => Self::Unconfirmed(match self {
                Self::Attempted { number, .. } => Some(number),
                Self::Unconfirmed(attempt) => attempt,
                _ => None,
            }),
            (
                _,
                EventType::PackageFailed { .. }
                | EventType::PublishReconciled {
                    outcome: ReconciliationOutcome::NotPublished { .. },
                },
            ) => Self::None,
            _ => self,
        }
    }

    /// v0.4 could finish a successful Cargo attempt with a package-level
    /// ambiguous failure when readiness ran out. Only visibility can resolve
    /// that retained state. A negative probe cannot authorize another upload.
    pub(crate) fn requires_legacy_visibility_check(self, progress: &PackageProgress) -> bool {
        matches!(self, Self::LegacyVisibilityFailed(attempt) if attempt == progress.attempts)
            && matches!(
                progress.state,
                PackageState::Failed {
                    class: ErrorClass::Ambiguous,
                    ..
                }
            )
    }

    pub(crate) fn permits(
        self,
        progress: Option<&PackageProgress>,
        attempt_history: &[AttemptDetail],
    ) -> bool {
        if matches!(self, Self::None) {
            return true;
        }
        let Some(progress) = progress else {
            return false;
        };
        // Authentic old terminal snapshots already skip, including in
        // histories without a corresponding terminal event.
        if matches!(
            progress.state,
            PackageState::Published | PackageState::Skipped { .. }
        ) {
            return true;
        }
        match self {
            Self::Unconfirmed(attempt) => {
                attempt.is_none_or(|number| number == progress.attempts)
                    && matches!(
                        progress.state,
                        PackageState::Ambiguous { .. }
                            | PackageState::Failed {
                                class: ErrorClass::Ambiguous,
                                ..
                            }
                    )
            }
            Self::NotLaunched(attempt) => {
                let PackageState::Failed {
                    class: ErrorClass::Retryable,
                    message,
                } = &progress.state
                else {
                    return false;
                };
                attempt == progress.attempts
                    && attempt_history.iter().any(|detail| {
                        detail.package == progress.name
                            && detail.version == progress.version
                            && detail.attempt == attempt
                            && detail.error_class == Some(ErrorClass::Retryable)
                            && detail.next_attempt_at.is_none()
                            && detail.redacted_message.as_ref() == Some(message)
                    })
            }
            Self::Uploaded => progress.state == PackageState::Uploaded,
            Self::LegacyUploaded { number, .. } => {
                number == progress.attempts && progress.state == PackageState::Uploaded
            }
            Self::LegacyVisibilityFailed(_) => self.requires_legacy_visibility_check(progress),
            // An authentic v0.4 snapshot could commit immediately before
            // ReadinessStarted. It can still verify visibility safely.
            Self::Attempted {
                number,
                legacy: true,
                output_recorded: true,
            } => number == progress.attempts && progress.state == PackageState::Uploaded,
            _ => false,
        }
    }
}
