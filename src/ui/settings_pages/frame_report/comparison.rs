use cpui::{Align, TableColumn, Ui};
use rust_i18n::t;

use super::{Loaded, Selection, Span};
use crate::{
    application::frame_report::{Baseline, Comparison},
    ui::table::{fitted_table, table_fill_width, TableRows},
};

#[derive(Default)]
pub(super) struct Editor {
    pinned: Option<Box<Baseline>>,
    compared: Option<(Selection, Comparison)>,
}

impl Editor {
    pub(super) fn baseline(&mut self, ui: &mut Ui<'_>, selected: Option<Selection>) {
        let Some(pin) = self.pinned.as_deref() else {
            return;
        };
        if ui.key(("clear", pin.source), |ui| {
            ui.row().w_fill().items_center().children(|ui| {
                ui.text(t!("frame_report.baseline")).font_semibold();
                ui.spacer();
                ui.button(t!("frame_report.clear")).outline().clicked()
            })
        }) {
            *self = Self::default();
            return;
        }
        if selected == Some(pin.source) {
            return;
        }
        ui.text(format_args!("#{} · {}", pin.source.import, pin.file))
            .truncate()
            .tooltip(&pin.file);
        ui.text(&pin.target).truncate().tooltip(&pin.target);
        let cadence = t!(if pin.source.display {
            "frame_report.display"
        } else {
            "frame_report.present"
        });
        ui.text(format_args!(
            "{} · {} {}",
            cadence,
            t!("frame_report.span"),
            pin.source.span + 1
        ));
        super::window(ui, &pin.span);
        if pin.unidentified != 0 {
            ui.text(t!("frame_report.unidentified", count = pin.unidentified))
                .text_sm()
                .w_fill()
                .muted();
        }
        if pin.spans > 1 || pin.invalid != 0 || pin.resets != 0 {
            ui.text(t!(
                "frame_report.continuity",
                spans = pin.spans,
                invalid = pin.invalid,
                resets = pin.resets
            ))
            .text_sm()
            .w_fill()
            .muted();
        }
        if pin.missing_display != 0 {
            ui.text(t!(
                "frame_report.missing_display",
                count = pin.missing_display
            ))
            .text_sm()
            .w_fill()
            .muted();
        }
        if !pin.labeled {
            ui.text(t!("frame_report.mixed")).text_sm().w_fill().muted();
        } else if pin.generated != 0 || pin.unknown != 0 {
            ui.text(t!(
                "frame_report.types",
                generated = pin.generated,
                unknown = pin.unknown
            ))
            .text_sm()
            .w_fill()
            .muted();
        }
        ui.separator();
    }

    pub(super) fn controls(&mut self, ui: &mut Ui<'_>, loaded: &Loaded, selection: Selection) {
        if self
            .compared
            .as_ref()
            .is_some_and(|(selected, _)| *selected != selection)
        {
            self.compared = None;
        }
        let Some(pin) = self.pinned.as_deref() else {
            if ui.key(("pin", selection), |ui| {
                ui.button(t!("frame_report.pin")).outline().clicked()
            }) {
                self.pinned = Baseline::pin(&loaded.file, &loaded.report, selection).map(Box::new);
            }
            return;
        };
        let scope = pin.comparison(&loaded.report, selection);
        let message = match scope {
            None => "frame_report.choose_second",
            Some(Comparison::DifferentCadence) => "frame_report.different_cadence",
            Some(Comparison::DifferentTarget) => "frame_report.different_target",
            Some(Comparison::ValuesOnly) => "frame_report.values_only",
            Some(Comparison::Mixed) => "frame_report.compare_mixed",
            Some(Comparison::Application) => "frame_report.compare_scope",
        };
        ui.text(t!(message)).w_fill().muted();
        let Some(scope @ (Comparison::Application | Comparison::Mixed | Comparison::ValuesOnly)) =
            scope
        else {
            return;
        };
        if self.compared.is_none()
            && ui.key(("compare", pin.source, selection), |ui| {
                ui.button(t!("frame_report.compare")).outline().clicked()
            })
        {
            self.compared = Some((selection, scope));
        }
    }

    pub(super) fn table(
        &self,
        ui: &mut Ui<'_>,
        selection: Selection,
        current: &Span,
        budget: usize,
    ) -> bool {
        let (Some(pin), Some((key, scope))) = (&self.pinned, &self.compared) else {
            return false;
        };
        if *key != selection {
            return false;
        }
        let show_change = matches!(scope, Comparison::Application | Comparison::Mixed);
        let (before, baseline_over) = values(&pin.span, budget);
        let (after, selected_over) = values(current, budget);
        if let (Some(baseline), Some(selected)) = (baseline_over, selected_over) {
            ui.text(t!(
                "frame_report.over_counts",
                baseline = baseline,
                baseline_total = pin.span.count,
                selected = selected,
                selected_total = current.count
            ))
            .w_fill();
        }
        ui.text(t!("frame_report.difference"))
            .text_sm()
            .w_fill()
            .muted();
        let [metric, baseline, selected, difference, percent] = [
            "frame_report.measure",
            "frame_report.baseline",
            "frame_report.selected",
            "frame_report.absolute",
            "frame_report.relative",
        ]
        .map(|key| t!(key));
        let width = table_fill_width(ui, 500.0, 90.0);
        let columns = [
            TableColumn::new(&metric).w(121),
            TableColumn::new(&baseline).w(width).align(Align::End),
            TableColumn::new(&selected).w(width).align(Align::End),
            TableColumn::new(&difference).w(width).align(Align::End),
            TableColumn::new(&percent).w(width).align(Align::End),
        ];
        let labels = [
            t!("frame_report.fps"),
            "P50 (ms)".into(),
            "P95 (ms)".into(),
            "P99 (ms)".into(),
            t!("frame_report.low_label", percent = "1"),
            t!("frame_report.low_label", percent = "0.1"),
            t!("frame_report.over"),
        ];
        fitted_table(ui, &columns, TableRows::all(labels.len()), 30, |row, i| {
            row.text(&labels[i]);
            for value in [before[i], after[i]] {
                row.text(value.map_or_else(|| "—".to_string(), |v| format!("{v:.2}")));
            }
            let (delta, percent) = if show_change {
                changes(before[i], after[i])
            } else {
                (None, None)
            };
            for value in [delta, percent] {
                row.text(value.map_or_else(
                    || "—".to_string(),
                    |v| {
                        if v.abs() < 0.005 {
                            "0.00".to_string()
                        } else {
                            format!("{v:+.2}")
                        }
                    },
                ));
            }
        });
        true
    }
}

fn values(span: &Span, budget: usize) -> ([Option<f64>; 7], Option<usize>) {
    if span.count == 0 || !span.elapsed_ms.is_finite() || span.elapsed_ms <= 0.0 {
        return ([None; 7], None);
    }
    let valid = |value: &f64| value.is_finite() && *value > 0.0;
    let over = span
        .over_budget
        .get(budget)
        .copied()
        .filter(|&n| n <= span.count);
    let metrics = [
        Some(span.fps).filter(valid),
        Some(span.p50_ms).filter(valid),
        Some(span.p95_ms).filter(valid),
        Some(span.p99_ms).filter(valid),
        span.low_1.filter(valid),
        span.low_01.filter(valid),
        over.map(|n| 100.0 * n as f64 / span.count as f64),
    ];
    (metrics, over)
}

fn changes(before: Option<f64>, after: Option<f64>) -> (Option<f64>, Option<f64>) {
    let Some((a, b)) = before.zip(after) else {
        return (None, None);
    };
    let delta = b - a;
    let percentage = before
        .filter(|&value| value > 0.0)
        .map(|value| delta / value * 100.0)
        .filter(|v| v.is_finite());
    (delta.is_finite().then_some(delta), percentage)
}

#[test]
fn missing_lows_and_zero_baselines_do_not_create_spurious_percentages() {
    assert_eq!(changes(Some(20.0), Some(25.0)), (Some(5.0), Some(25.0)));
    assert_eq!(changes(Some(25.0), Some(20.0)), (Some(-5.0), Some(-20.0)));
    assert_eq!(changes(Some(0.0), Some(1.0)), (Some(1.0), None));
    for invalid in [None, Some(f64::INFINITY), Some(f64::NAN)] {
        assert_eq!(changes(invalid, Some(100.0)), (None, None));
        assert_eq!(changes(Some(100.0), invalid), (None, None));
    }
}
