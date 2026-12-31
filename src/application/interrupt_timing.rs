use std::{
    path::Path,
    sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError},
    time::{Duration, Instant},
};

use crate::features::interrupt_timing::CaptureTotals;
use crate::metric_values::interrupt_timing::{
    worker_error, CaptureUpdate, InterruptTimingError, InterruptTimingReport, Outcome,
    TimingComparison, CANCEL_LIMIT, CLEANUP_GRACE,
};
use crate::platform::windows::local_clock::local_date_today;

pub(crate) type StartCapture = fn() -> Result<InterruptTimingCapture, InterruptTimingError>;

#[derive(Default)]
pub(crate) struct CompletedReports {
    latest: Option<InterruptTimingReport>,
    previous: Option<CaptureTotals>,
}

impl CompletedReports {
    pub(crate) fn record(&mut self, report: InterruptTimingReport) {
        self.previous = self
            .latest
            .replace(report)
            .as_ref()
            .map(CaptureTotals::from_report);
    }

    pub(crate) fn latest(&self) -> Option<&InterruptTimingReport> {
        self.latest.as_ref()
    }

    pub(crate) fn has_previous(&self) -> bool {
        self.previous.is_some()
    }

    pub(crate) fn comparison(&self) -> Option<TimingComparison> {
        Some(
            self.previous
                .as_ref()?
                .compare(&CaptureTotals::from_report(self.latest()?)),
        )
    }
}

#[derive(Debug)]
pub(crate) struct InterruptTimingCapture {
    cancel_signal: Option<Sender<()>>,
    outcome: Option<Receiver<Outcome>>,
    deadline: Instant,
    cleanup_pending: bool,
}

impl InterruptTimingCapture {
    pub(crate) fn start(
        launch: impl FnOnce(Receiver<()>, Sender<Outcome>) -> Result<Instant, InterruptTimingError>,
    ) -> Result<Self, InterruptTimingError> {
        let (cancel_signal, cancelled) = mpsc::channel();
        let (sender, outcome) = mpsc::channel();
        let deadline = launch(cancelled, sender)?;
        Ok(Self {
            cancel_signal: Some(cancel_signal),
            outcome: Some(outcome),
            deadline: deadline + CLEANUP_GRACE,
            cleanup_pending: false,
        })
    }

    pub(crate) fn cancel(&mut self) {
        if self.cancel_signal.take().is_some() {
            self.deadline = self
                .deadline
                .min(Instant::now() + CANCEL_LIMIT + CLEANUP_GRACE);
        }
    }

    pub(crate) fn poll(&mut self) -> Option<CaptureUpdate> {
        let result = match self.outcome.as_ref()?.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => {
                if self.cleanup_pending || Instant::now() < self.deadline {
                    return None;
                }
                self.cleanup_pending = true;
                self.cancel();
                return Some(CaptureUpdate::CleanupPending(pending_timeout()));
            }
            Err(error) => Err(worker_error(error)),
        };
        self.outcome.take();
        self.cancel();
        Some(CaptureUpdate::Finished(result))
    }

    pub(crate) fn finish(self) -> Result<(), InterruptTimingError> {
        self.finish_with_grace(Duration::ZERO).map(|_| ())
    }

    #[cfg(feature = "runtime-benchmark")]
    pub(crate) fn finish_with_report(
        self,
    ) -> Result<Option<InterruptTimingReport>, InterruptTimingError> {
        // Give the reaper a bounded chance to confirm cleanup after a capture timeout.
        self.finish_with_grace(CLEANUP_GRACE)
    }

    fn finish_with_grace(
        mut self,
        grace: Duration,
    ) -> Result<Option<InterruptTimingReport>, InterruptTimingError> {
        self.cancel();
        let Some(outcome) = self.outcome.take() else {
            return Ok(None);
        };
        let deadline = self.deadline + grace;
        match outcome.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(Ok(report)) => Ok(Some(report)),
            Ok(Err(InterruptTimingError::Cancelled)) => Ok(None),
            Ok(Err(error)) => Err(error),
            Err(RecvTimeoutError::Timeout) => Err(pending_timeout()),
            Err(error) => Err(worker_error(error)),
        }
    }

    #[cfg(test)]
    pub(crate) fn expired_for_test() -> (Self, Sender<Outcome>) {
        let (sender, outcome) = mpsc::channel();
        (
            Self {
                cancel_signal: None,
                outcome: Some(outcome),
                deadline: Instant::now(),
                cleanup_pending: false,
            },
            sender,
        )
    }
}

fn pending_timeout() -> InterruptTimingError {
    InterruptTimingError::TimedOut("Waiting for helper exit and capture cleanup.".into())
}

pub(crate) fn export_filename() -> String {
    format!("winderust_interrupt_timing_{}.json", local_date_today())
}

pub(crate) fn export_report(path: &Path, report: &InterruptTimingReport) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(report).map_err(|error| error.to_string())?;
    crate::config::storage::export_bytes(path, &bytes)
        .map_err(|error| format!("{}: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn cancellation_does_not_finish_a_capture_before_the_worker_replies() {
        let (tx, rx) = mpsc::channel();
        let mut capture = InterruptTimingCapture::start(|cancel, outcome| {
            tx.send((cancel, outcome)).unwrap();
            Ok(Instant::now() + Duration::from_secs(60))
        })
        .unwrap();
        let (cancel, outcome) = rx.recv().unwrap();
        capture.cancel();
        assert!(matches!(cancel.try_recv(), Err(TryRecvError::Disconnected)));
        let deadline = capture.deadline;
        capture.cancel();
        assert_eq!(deadline, capture.deadline);
        assert!(capture.poll().is_none());
        capture.deadline = Instant::now();
        assert!(matches!(
            capture.poll(),
            Some(CaptureUpdate::CleanupPending(_))
        ));
        assert!(capture.poll().is_none());
        outcome
            .send(Err(InterruptTimingError::Cleanup("unreleased".into())))
            .unwrap();
        assert!(matches!(
            capture.poll(),
            Some(CaptureUpdate::Finished(Err(InterruptTimingError::Cleanup(
                _
            ))))
        ));
        assert!(capture.poll().is_none());
    }

    #[test]
    fn a_disconnected_worker_is_not_confirmed_cleanup() {
        let capture = InterruptTimingCapture::start(|_, _| Ok(Instant::now())).unwrap();
        assert!(matches!(
            capture.finish(),
            Err(InterruptTimingError::Worker(_))
        ));
    }

    #[test]
    fn report_export_preserves_warnings_driver_rows_and_cpu_availability() {
        let path = std::env::temp_dir().join(format!(
            "winderust-interrupt-timing-export-{}.json",
            std::process::id()
        ));
        let mut fixture = serde_json::json!({
            "events_lost": 1,
            "buffers_lost": 2,
            "invalid_intervals": 3,
            "incomplete_intervals": 4,
            "invalid_image_records": 5,
            "unresolved_attribution": 6,
            "modules": [
                {"kind": "Threaded DPC", "module": "測試.sys", "count": 7,
                 "total_inclusive_ms": 2.5, "max_inclusive_ms": 0.75},
                {"kind": "ISR", "module": null, "count": 1,
                 "total_inclusive_ms": 0.25, "max_inclusive_ms": 0.25}
            ],
            "per_cpu": null,
            "timeline": [
                {"dpc_ms": 0.0, "isr_ms": 0.25, "threaded_dpc_ms": 0.0},
                {"dpc_ms": 0.0, "isr_ms": 0.0, "threaded_dpc_ms": 1.25},
                {"dpc_ms": 0.0, "isr_ms": 0.0, "threaded_dpc_ms": 1.25},
                {"dpc_ms": 0.0, "isr_ms": 0.0, "threaded_dpc_ms": 0.0},
                {"dpc_ms": 0.0, "isr_ms": 0.0, "threaded_dpc_ms": 0.0}
            ]
        });
        let initial: InterruptTimingReport = serde_json::from_value(fixture.clone()).unwrap();
        export_report(&path, &initial).unwrap();
        let saved =
            || serde_json::from_slice::<serde_json::Value>(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved(), fixture);

        fixture["capture_start"] = serde_json::json!({
            "utc_sample": "2026-11-24T04:15:30.123456700Z",
            "qpc_sample_span_ns": 700,
        });
        fixture["per_cpu"] = serde_json::json!([
            {"cpu": 0, "dpc_count": 0, "isr_count": 0, "dpc_ms": 0.0, "isr_ms": 0.0},
            {"cpu": 1, "dpc_count": 0, "isr_count": 1, "dpc_ms": 0.0, "isr_ms": 0.25}
        ]);
        let updated: InterruptTimingReport = serde_json::from_value(fixture.clone()).unwrap();
        export_report(&path, &updated).unwrap();
        assert_eq!(saved(), fixture);
        assert!(export_report(&path.join("report.json"), &initial).is_err());
        assert_eq!(saved(), fixture);
        fs::remove_file(path).unwrap();
    }
}
