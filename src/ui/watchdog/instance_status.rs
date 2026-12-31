use std::time::Duration;

use cpui::Ui;
use rust_i18n::t;

use crate::{
    process_values::instance_limits::{
        Incident, Installation, InstanceLimitsStatus, Notification, Preview, PreviewOutcome,
        PreviewRequest, SampleCount, MAX_PREVIEW_SECONDS, MAX_SAMPLE_AGE,
    },
    ui::widgets::table_settings_dialog,
};

pub(super) const DIALOG: &str = "instance-limits-status";

pub(super) struct PreviewEditor {
    fields: super::NumberFields,
    seconds: u64,
    pub(super) rejected: bool,
}

impl Default for PreviewEditor {
    fn default() -> Self {
        Self {
            fields: Default::default(),
            seconds: 10,
            rejected: false,
        }
    }
}

pub(super) fn dialog(
    ui: &mut Ui<'_>,
    status: Option<&InstanceLimitsStatus>,
    editor: &mut PreviewEditor,
) -> Option<PreviewRequest> {
    let mut request = None;
    table_settings_dialog(ui, DIALOG, t!("instance_limits.status"), |ui| {
        ui.text(t!("instance_limits.scope")).w_fill().muted();
        let Some(status) = status else {
            ui.text(t!("instance_limits.waiting"));
            return;
        };
        if !status.monitoring {
            ui.text(t!("instance_limits.inactive")).w_fill();
            return;
        }
        if !status.watcher_active {
            ui.text(t!("instance_limits.watcher_lost")).w_fill();
            return;
        }
        let Some(sampled_at) = status.sampled_at else {
            ui.text(t!("instance_limits.watcher_waiting")).w_fill();
            return;
        };
        let age = sampled_at.elapsed();
        if age > MAX_SAMPLE_AGE {
            ui.text(t!("instance_limits.stale", age = age.as_secs()))
                .w_fill();
        } else {
            ui.text(t!("instance_limits.sample", age = age.as_millis()))
                .w_fill();
            // Expire this sample once if the worker stalls, without polling for data.
            ui.request_repaint_after(MAX_SAMPLE_AGE - age + Duration::from_millis(1));
        }
        let allow_start =
            status.preview.is_none() && age <= MAX_SAMPLE_AGE && status.rows.iter().any(can_select);
        if let Some(active) = &status.preview {
            if age <= MAX_SAMPLE_AGE {
                progress(ui, active);
            }
            if ui
                .button(t!("instance_limits.stop_preview"))
                .outline()
                .clicked()
            {
                request = Some(PreviewRequest::Stop);
            }
        } else if allow_start {
            editor.fields.uint(
                ui,
                ("instance_limits.preview_grace", None),
                &mut editor.seconds,
                1..=MAX_PREVIEW_SECONDS,
                "s",
            );
        }
        if editor.rejected {
            ui.text(t!("instance_limits.preview_rejected")).w_fill();
        }
        let height = (if allow_start { 154.0 } else { 118.0 }) * ui.theme().text_scale.max(1.0);
        let viewport = (ui.window_size().1 - 285.0).clamp(130.0, 360.0);
        ui.list(status.rows.len())
            .row_height(height)
            .h((height * status.rows.len() as f32).min(viewport))
            .scrollbar_gutter()
            .bordered()
            .rounded_md()
            .show(|ui, index| {
                let item = &status.rows[index];
                ui.column().w_fill().px(8).gap(2).children(|ui| {
                    row(ui, item);
                    if allow_start && can_select(item) {
                        ui.key(("preview", &item.rule, &item.path, item.maximum), |ui| {
                            let label = t!(
                                "instance_limits.preview_path",
                                path = item.path.as_deref().unwrap_or_default()
                            );
                            if ui
                                .button(t!("instance_limits.start_preview"))
                                .small()
                                .outline()
                                .aria_label(&label)
                                .disabled(!editor.fields.0.is_empty())
                                .clicked()
                            {
                                request = Some(PreviewRequest::Start {
                                    row: index,
                                    grace_seconds: editor.seconds,
                                });
                            }
                        });
                    }
                });
            });
        if status.omitted > 0 {
            ui.text(t!("instance_limits.omitted", count = status.omitted))
                .w_fill();
        }
        ui.text(t!("instance_limits.cadence"))
            .w_fill()
            .muted()
            .text_sm();
        ui.text(t!("instance_limits.preview_help"))
            .w_fill()
            .muted()
            .text_sm();
    });
    request
}

fn can_select(row: &Installation) -> bool {
    row.path.is_some() && matches!(row.count, SampleCount::Exact(1..))
}

fn progress(ui: &mut Ui<'_>, preview: &Preview) {
    let target = &preview.target;
    let selected = t!(
        "instance_limits.preview_target",
        rule = target.rule,
        path = target.path,
        seconds = target.grace_seconds
    );
    ui.text(&selected).truncate().tooltip(&selected);
    let text = match preview.outcome {
        PreviewOutcome::Waiting => t!("instance_limits.watcher_waiting"),
        PreviewOutcome::Within => t!("instance_limits.preview_within"),
        PreviewOutcome::Incomplete => t!("instance_limits.preview_incomplete"),
        PreviewOutcome::Ambiguous => t!("instance_limits.preview_ambiguous"),
        PreviewOutcome::Owner => t!("instance_limits.preview_owner"),
        PreviewOutcome::ForegroundUnavailable => t!("instance_limits.preview_unknown_focus"),
        PreviewOutcome::Foreground => t!("instance_limits.preview_focus"),
        PreviewOutcome::Grace { elapsed_seconds } => t!(
            "instance_limits.preview_elapsed",
            elapsed = elapsed_seconds,
            seconds = target.grace_seconds
        ),
        PreviewOutcome::Consider { pid } => t!("instance_limits.preview_pid", pid = pid),
    };
    ui.text(text).w_fill();
}

fn row(ui: &mut Ui<'_>, value: &Installation) {
    let count = match value.count {
        SampleCount::Exact(n) => n.to_string(),
        SampleCount::AtLeast(n) => format!("≥{n}"),
        SampleCount::Unavailable => t!("common.unavailable").into_owned(),
        SampleCount::Conflict => t!("instance_limits.conflict").into_owned(),
    };
    let incident = match value.incident {
        Incident::Within => "instance_limits.within",
        Incident::Unknown => "instance_limits.unknown",
        Incident::Qualifying => "instance_limits.qualifying",
        Incident::Excess => "instance_limits.excess",
        Incident::Unresolved => "instance_limits.unresolved",
        Incident::Recovering => "instance_limits.recovering",
        Incident::Recovered => "instance_limits.recovered",
    };
    let notification = match value.notification {
        Notification::Off => "instance_limits.notify_off",
        Notification::None => "instance_limits.notify_none",
        Notification::Qualifying => "instance_limits.notify_qualifying",
        Notification::Attempted => "instance_limits.notify_attempted",
        Notification::Accepted => "instance_limits.notification_accepted",
        Notification::Failed => "instance_limits.notify_failed",
    };
    let rule = t!("instance_limits.rule", rule = value.rule);
    ui.text(&rule).font_medium().truncate().tooltip(&rule);
    let installation = if let Some(path) = &value.path {
        let key = if matches!(
            value.count,
            SampleCount::Exact(1..) | SampleCount::AtLeast(1..)
        ) {
            "instance_limits.installation"
        } else {
            "instance_limits.last_installation"
        };
        t!(key, path = path)
    } else {
        t!("instance_limits.no_installation")
    };
    ui.text(&installation)
        .text_sm()
        .muted()
        .truncate()
        .tooltip(&installation);
    ui.text(t!(
        "instance_limits.count",
        count = count,
        maximum = value.maximum
    ));
    ui.text(t!(incident)).truncate().tooltip(t!(incident));
    ui.text(t!(notification))
        .text_sm()
        .muted()
        .truncate()
        .tooltip(t!(notification));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{application::SettingsEditor, config::Settings, ui::watchdog::Editor};
    use cpui::{App, Theme};
    use cpui_test::{Harness, Role, Setup};
    use std::time::Instant;

    struct Fixture(Editor, SettingsEditor, InstanceLimitsStatus);

    impl App for Fixture {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            ui.column().w_fill().h_fill().children(|ui| {
                self.0.instance_limits(ui, &mut self.1, None, Some(&self.2));
            });
        }
    }

    #[test]
    fn instance_limits_status_is_read_only_and_loses_stale_rows_in_both_languages() {
        crate::ui::test_both_languages(|language| {
            let path = r"C:\Games\遊戲.exe";
            let status = InstanceLimitsStatus {
                monitoring: true,
                watcher_active: true,
                sampled_at: Some(Instant::now()),
                rows: vec![Installation {
                    rule: "*.exe".into(),
                    path: Some(path.into()),
                    maximum: 2,
                    count: SampleCount::AtLeast(3),
                    incident: Incident::Excess,
                    notification: Notification::Failed,
                }],
                ..Default::default()
            };
            let mut theme = Theme::dark();
            theme.motion = 0.0;
            let mut test = Harness::with(
                Setup::new()
                    .size(870, 660)
                    .theme(theme)
                    .fonts(cpui::FontSet::default()),
                Fixture(
                    Editor::default(),
                    SettingsEditor::with_memory_storage(Settings::default()),
                    status,
                ),
            );
            test.ctx.set_locale(crate::ui::locale(language));
            test.frame();
            test.click(Role::Button, &t!("common.status"));
            test.frame();
            let count = t!("instance_limits.count", count = "≥3", maximum = 2);
            test.get(Role::Label, &count);
            test.get(
                Role::Label,
                &t!("instance_limits.installation", path = path),
            );
            test.get(Role::Label, &t!("instance_limits.excess"));
            test.get(Role::Label, &t!("instance_limits.notify_failed"));
            let select = t!("instance_limits.preview_path", path = path);
            assert!(test.find(Role::Button, &select).is_none());
            test.app.2.rows[0].count = SampleCount::Exact(3);
            test.app.2.sampled_at = Some(Instant::now());
            test.frame();
            test.get(Role::Button, &select);
            let result = t!("instance_limits.preview_pid", pid = 45);
            test.app.2.preview = Some(std::sync::Arc::new(Preview {
                target: std::sync::Arc::new(
                    crate::process_values::instance_limits::PreviewTarget {
                        rule: "*.exe".into(),
                        path: path.into(),
                        maximum: 2,
                        grace_seconds: 10,
                    },
                ),
                history: None,
                outcome: PreviewOutcome::Consider { pid: 45 },
            }));
            test.frame();
            test.get(Role::Label, &result);
            test.get(Role::Button, &t!("instance_limits.stop_preview"));
            test.app.2.sampled_at = Some(Instant::now() - Duration::from_secs(4));
            test.frame();
            assert!(test.find(Role::Label, &result).is_none());
            test.app.2.watcher_active = false;
            test.frame();
            test.get(Role::Label, &t!("instance_limits.watcher_lost"));
            assert!(test.find(Role::Label, &count).is_none());
            test.click(Role::Button, &t!("common.close"));
            test.frame();
            assert!(!test.app.0.viewing_limits);
            assert!(!test.app.1.has_unsaved_changes());
        });
    }
}
