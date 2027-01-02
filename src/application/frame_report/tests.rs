use super::*;
use std::fmt::Write;

const HEADER: &str = "Application,ProcessID,SwapChainAddress,TimeInMs,MsBetweenPresents";

fn read(data: &str) -> Result<FrameReport, ImportError> {
    parse(data.as_bytes(), &AtomicBool::new(false))
}

#[test]
fn a_pin_selects_one_span_and_never_combines_different_cadences_or_frame_populations() {
    let rows = format!(
        "{HEADER},PresentRuntime,MsBetweenDisplayChange,FrameType\n\
        g,42,1,0,NA,DXGI,10,Application\ng,42,1,10,10,DXGI,10,Application\n\
        g,42,1,0,NA,DXGI,20,Application\ng,42,1,20,20,DXGI,20,Application\n"
    );
    let report = read(&rows).unwrap();
    let first = Selection {
        import: 1,
        stream: 0,
        display: false,
        span: 0,
    };
    let second = Selection { span: 1, ..first };
    let summary = second.summary(&report, 1).unwrap();
    assert_eq!(summary["span"], 2);
    assert_eq!(summary["mean_fps"], 50.0);
    let pin = Baseline::pin("same.csv", &report, second).unwrap();
    assert_eq!(pin.span.fps, 50.0);
    assert_eq!(pin.comparison(&report, second), None);
    assert_eq!(
        pin.comparison(&report, first),
        Some(Comparison::Application)
    );
    assert_eq!(
        pin.comparison(
            &report,
            Selection {
                display: true,
                ..first
            }
        ),
        Some(Comparison::DifferentCadence)
    );
    assert!(Baseline::pin("same.csv", &report, Selection { span: 2, ..first }).is_none());

    let next = Selection {
        import: 2,
        ..second
    };
    let another = read(&rows.replace(",42,1,", ",43,2,")).unwrap();
    assert_eq!(
        pin.comparison(&another, next),
        Some(Comparison::Application)
    );
    for different in [rows.replace("g,", "h,"), rows.replace("DXGI", "D3D9")] {
        assert_eq!(
            pin.comparison(&read(&different).unwrap(), next),
            Some(Comparison::DifferentTarget)
        );
    }
    let mixed = read(&rows.replace(",FrameType", "").replace(",Application", "")).unwrap();
    assert_eq!(pin.comparison(&mixed, next), Some(Comparison::ValuesOnly));
    let mixed_pin = Baseline::pin("same.csv", &mixed, second).unwrap();
    assert_eq!(mixed_pin.comparison(&mixed, next), Some(Comparison::Mixed));
    assert_eq!(
        mixed_pin.comparison(&report, next),
        Some(Comparison::ValuesOnly)
    );
    let unknown = read(&rows.replace("DXGI", "NA")).unwrap();
    assert_eq!(pin.comparison(&unknown, next), Some(Comparison::ValuesOnly));
}

#[test]
fn a_single_hitch_changes_elapsed_fps_and_low_without_moving_p99() {
    let mut rows = format!("\u{feff}{HEADER}\r\ngame.exe,42,0x10,0,NA\r\n");
    for i in 1..100 {
        writeln!(rows, "game.exe,42,16,{},10", i * 10).unwrap();
    }
    let short = read(&rows).unwrap();
    assert!(!short.labeled && !short.display_tracked);
    assert!(short.streams[0].present.spans[0].low_1.is_none());
    for (last, total, low, long) in [(10, 1000, 100.0, 0), (50, 1040, 20.0, 1)] {
        let report = read(&format!("{rows}game.exe,42,16,{total},{last}")).unwrap();
        let span = &report.streams[0].present.spans[0];
        assert_eq!((span.count, span.over_budget[1]), (100, long));
        assert_eq!(span.fps, 100_000.0 / total as f64);
        assert_eq!((span.p50_ms, span.p95_ms, span.p99_ms), (10.0, 10.0, 10.0));
        assert_eq!((span.low_1, span.low_01), (Some(low), None));
        let source = Selection {
            import: 2,
            stream: 0,
            display: false,
            span: 0,
        };
        let summary = source.summary(&report, 1).unwrap();
        assert_eq!(summary["frame_types"], "mixed");
        assert_eq!(summary["mean_fps"], span.fps);
        assert_eq!(summary["low_1_percent_fps"], low);
        assert_eq!(summary["over_budget"], long);
        assert_eq!(summary["over_budget_percent"], long as f64);
        for key in [
            "stream_missing_display",
            "stream_generated",
            "low_0_1_percent_fps",
        ] {
            assert_eq!(summary.get(key), Some(&serde_json::Value::Null));
        }
        assert!(source.summary(&report, BUDGET_FPS.len()).is_none());
    }
}

#[test]
fn chronological_peaks_keep_interior_hitches_and_the_partial_last_group() {
    use crate::metric_values::frame_report::TIMELINE_BARS;

    let mut rows = format!("{HEADER}\ng,7,16,0,NA\n");
    let mut stamp = 0;
    for i in 0..2 * TIMELINE_BARS - 1 {
        let duration = match i {
            1 => 40,
            2 => 50,
            _ => 10,
        };
        stamp += duration;
        writeln!(rows, "g,7,16,{stamp},{duration}").unwrap();
    }
    let report = read(&rows).unwrap();
    let span = &report.streams[0].present.spans[0];
    assert_eq!(span.peaks_ms.len(), TIMELINE_BARS);
    assert_eq!(&span.peaks_ms[..3], &[40.0, 50.0, 10.0]);
    assert_eq!(span.peaks_ms.last(), Some(&10.0));
    assert_eq!(
        (span.count, span.over_budget[1]),
        (2 * TIMELINE_BARS - 1, 2)
    );
    assert_eq!(span.p99_ms, 10.0);
}

#[test]
fn alternate_frames_use_nearest_rank_exact_budget_and_a_thousand_sample_low() {
    let mut rows = format!("{HEADER}\ng,7,16,0,NA\n");
    for i in 0..500 {
        writeln!(rows, "g,7,16,{},10\ng,7,16,{},20", i * 30 + 10, i * 30 + 30).unwrap();
    }
    let report = read(&rows).unwrap();
    let span = &report.streams[0].present.spans[0];
    assert_eq!(
        (span.elapsed_ms, span.p50_ms, span.p99_ms),
        (15_000.0, 10.0, 20.0)
    );
    assert_eq!(span.low_01, Some(50.0));
    assert_eq!(span.over_budget, [0, 500, 500, 1000, 1000, 1000]);
}

#[test]
fn stream_identity_and_display_gaps_never_mix_cadences() {
    let rows = format!(
        "{HEADER},MsBetweenDisplayChange,PresentRuntime\n\
        \"遊戲,甲\",42,16,0,NA,20,DXGI\n\
        g,42,0x11,0,NA,NA,DXGI\n\
        g,43,16,0,NA,NA,DXGI\n\
        g,42,0,0,NA,NA,DXGI\n\
        \"遊戲,甲\",42,16,10,10,20,DXGI\n\
        \"遊戲,甲\",42,16,20,10,NA,DXGI\n\
        \"遊戲,甲\",42,16,30,10,20,DXGI\n\
        \"遊戲,甲\",42,16,40,10,20,DXGI\n\
        \"遊戲,甲\",42,16,60,10,20,DXGI\n\
        \"遊戲,甲\",42,16,70,10,20,DXGI\n"
    );
    let report = read(&rows).unwrap();
    assert_eq!((report.streams.len(), report.unidentified), (3, 1));
    let s = &report.streams[0];
    assert_eq!((s.application.as_str(), s.missing_display), ("遊戲,甲", 1));
    assert_eq!((s.present.invalid, s.display.invalid), (1, 2));
    for (display, invalid) in [(false, 1), (true, 2)] {
        let source = Selection {
            import: 1,
            stream: 0,
            display,
            span: 0,
        };
        let pin = Baseline::pin("a.csv", &report, source).unwrap();
        let summary = source.summary(&report, 1).unwrap();
        assert_eq!(
            summary["cadence"],
            if display { "display" } else { "present" }
        );
        assert_eq!(summary["cadence_invalid_intervals"], invalid);
        assert_eq!(summary["stream_missing_display"], 1);
        assert_eq!(summary["capture_unidentified_rows"], 1);
        assert_eq!(
            (pin.unidentified, pin.missing_display, pin.invalid),
            (1, 1, invalid)
        );
    }
    let durations = |series: &crate::metric_values::frame_report::Series| {
        series
            .spans
            .iter()
            .map(|span| span.elapsed_ms)
            .collect::<Vec<_>>()
    };
    assert_eq!(durations(&s.present), [40.0, 10.0]);
    assert_eq!(durations(&s.display), [20.0, 20.0, 20.0]);
    assert_eq!(&*s.present.spans[0].peaks_ms, &[10.0; 4]);
    assert!(s.display.spans.iter().all(|span| *span.peaks_ms == [20.0]));
    assert_eq!(
        read(&rows.replacen("DXGI", "D3D9", 1)).unwrap_err(),
        ImportError::Ambiguous
    );
}

#[test]
fn a_missing_name_breaks_both_timelines_for_only_its_chain() {
    let rows = format!(
        "{HEADER},MsBetweenDisplayChange\n\
         g,1,2,0,NA,10\ng,1,2,10,10,10\n\
         g,1,3,0,NA,10\n,1,2,0,NA,NA\ng,1,3,10,10,10\n\
         g,1,2,20,10,10\ng,1,2,30,10,10\n"
    );
    let report = read(&rows).unwrap();
    assert_eq!(report.unidentified, 1);
    let [affected, sibling] = report.streams.as_slice() else {
        panic!("expected two swap chains");
    };
    for series in [&affected.present, &affected.display] {
        assert_eq!(series.spans.len(), 2);
        assert!(series.spans.iter().all(|span| span.count == 1));
    }
    assert_eq!(sibling.present.spans[0].count, 1);
    assert_eq!(sibling.display.spans[0].count, 1);
}

#[test]
fn clock_and_type_breaks_need_fresh_anchors() {
    let mut rows = format!("{HEADER},FrameType\n");
    for (stamp, interval, kind) in [
        ("0", "0", "Application"),
        ("10", "10", "Application"),
        ("20", "10", "Intel XeSS-FG"),
        ("30", "10", "Application"),
        ("40", "10", "Unknown"),
        ("50", "10", "Application"),
        ("60", "10", "Application"),
        ("0", "10", "Application"),
        ("10", "10", "Application"),
        ("20", "NaN", "Application"),
        ("30", "10", "Application"),
        ("NA", "10", "Application"),
        ("40", "10", "Application"),
        ("50", "10", "Application"),
    ] {
        writeln!(rows, "g,1,2,{stamp},{interval},{kind}").unwrap();
    }
    let report = read(&rows).unwrap();
    let s = &report.streams[0];
    assert_eq!(
        (s.generated, s.unknown, s.present.resets, s.present.invalid),
        (1, 1, 1, 2)
    );
    assert_eq!(s.present.spans.len(), 5);
    let source = Selection {
        import: 1,
        stream: 0,
        display: false,
        span: 0,
    };
    let pin = Baseline::pin("a.csv", &report, source).unwrap();
    assert_eq!(
        (pin.generated, pin.unknown, pin.resets, pin.spans),
        (1, 1, 1, 5)
    );
    assert!(s.present.spans.iter().all(|span| span.count == 1));
}

#[test]
fn malformed_oversized_and_cancelled_imports_do_not_publish_prefixes() {
    let quoted = read(&format!(
        "{HEADER}\r\n\"a,\"\"b\"\"\",1,2,0,NA\r\n\"a,\"\"b\"\"\",1,2,\"10\",\"10\"\r\n"
    ))
    .unwrap();
    assert_eq!(quoted.streams[0].application, "a,\"b\"");
    assert_eq!(quoted.streams[0].present.spans[0].elapsed_ms, 10.0);
    for header in [
        HEADER.replace("TimeInMs", "TimeInSeconds"),
        format!("{HEADER},TimeInQPC"),
        format!("{HEADER},Application"),
        HEADER.replace("MsBetweenPresents", "FrameTime"),
    ] {
        assert_eq!(read(&header).unwrap_err(), ImportError::Header);
    }
    let rows = format!("{HEADER}\na,1,2,0,NA\na,1,2,10,10\n");
    for bad in [
        "too,few",
        "a,1,2,20,\"1\"0",
        "a,1,2,20,1\"0\"",
        "a,1,2,20,\"10",
    ] {
        assert_eq!(
            read(&format!("{rows}{bad}")).unwrap_err(),
            ImportError::Record(4),
            "{bad}"
        );
    }
    assert_eq!(
        read(&format!("{rows}\"{}", "x".repeat(MAX_LINE as usize))).unwrap_err(),
        ImportError::Limit
    );
    assert_eq!(
        read(&format!("{HEADER}\ng,1,2,0,NA\ng,1,2,1,0")).unwrap_err(),
        ImportError::Empty
    );
    assert_eq!(
        parse(rows.as_bytes(), &AtomicBool::new(true)).unwrap_err(),
        ImportError::Cancelled
    );
}
