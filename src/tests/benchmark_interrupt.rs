use crate::{
    application::interrupt_timing::export_report,
    backend::interrupt_timing::InterruptTimingCapture,
    metric_values::interrupt_timing::{CaptureUpdate, InterruptTimingError, InterruptTimingReport},
    runtime::benchmark::finish_interrupt_capture,
};
use std::{fs, path::Path};

#[test]
fn unfinished_interrupt_capture_reports_an_error_after_cleanup() {
    let path = Path::new("interrupt-timing.json");
    assert!(finish_interrupt_capture(path, None, false, export_report).is_ok());
    let error = "Benchmark ended before Interrupt Timing completed";
    assert_eq!(
        finish_interrupt_capture(path, None, true, export_report),
        Err(error.to_owned())
    );

    let (capture, outcome) = InterruptTimingCapture::expired_for_test();
    outcome.send(Err(InterruptTimingError::Cancelled)).unwrap();
    assert_eq!(
        finish_interrupt_capture(path, Some(capture), true, export_report),
        Err(error.to_owned())
    );

    let (capture, outcome) = InterruptTimingCapture::expired_for_test();
    outcome
        .send(Err(InterruptTimingError::Cleanup(
            "trace still active".into(),
        )))
        .unwrap();
    assert_eq!(
        finish_interrupt_capture(path, Some(capture), true, export_report),
        Err("Interrupt Timing cleanup failed: trace still active".into())
    );
}

#[test]
fn benchmark_stop_exports_a_report_that_arrives_during_cleanup() {
    let path = std::env::temp_dir().join(format!(
        "winderust-benchmark-interrupt-timing-{}.json",
        std::process::id()
    ));
    let report = InterruptTimingReport {
        capture_start: None,
        events_lost: 1,
        buffers_lost: 0,
        invalid_intervals: 0,
        incomplete_intervals: 0,
        invalid_image_records: 0,
        unresolved_attribution: 0,
        modules: Vec::new(),
        per_cpu: None,
        timeline: std::array::from_fn(|_| Default::default()),
    };
    let (capture, outcome) = InterruptTimingCapture::expired_for_test();
    outcome.send(Ok(report.clone())).unwrap();
    finish_interrupt_capture(&path, Some(capture), true, export_report).unwrap();
    let exported: InterruptTimingReport =
        serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(report, exported);
    fs::remove_file(&path).unwrap();

    let (mut capture, outcome) = InterruptTimingCapture::expired_for_test();
    assert!(matches!(
        capture.poll(),
        Some(CaptureUpdate::CleanupPending(_))
    ));
    outcome.send(Ok(report)).unwrap();
    finish_interrupt_capture(&path, Some(capture), false, export_report).unwrap();
    assert!(!path.exists());
}
