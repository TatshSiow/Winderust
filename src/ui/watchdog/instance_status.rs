use std::time::Duration;

use cpui::Ui;
use rust_i18n::t;

use crate::{
    process_values::instance_limits::{
        Incident, Installation, InstanceLimitsStatus, Notification, Preview, PreviewOutcome,
        PreviewRequest, SampleCount, DEFAULT_PREVIEW_SECONDS, MAX_PREVIEW_MEMBERS,
        MAX_PREVIEW_SECONDS, MAX_SAMPLE_AGE,
    },
    ui::widgets::table_settings_dialog,
};

pub(super) const DIALOG: &str = "instance-limits-status";

pub(super) struct PreviewEditor {
    fields: super::NumberFields,
    override_grace: bool,
    seconds: u64,
    pub(super) rejected: bool,
}

impl Default for PreviewEditor {
    fn default() -> Self {
        Self {
            fields: Default::default(),
            override_grace: false,
            seconds: DEFAULT_PREVIEW_SECONDS,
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
            ui.checkbox(
                &mut editor.override_grace,
                t!("instance_limits.preview_override"),
            );
            if editor.override_grace {
                editor.fields.uint(
                    ui,
                    ("instance_limits.preview_grace", None),
                    &mut editor.seconds,
                    1..=MAX_PREVIEW_SECONDS,
                    "s",
                );
            }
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
                        if let Some(grace_seconds) = preview_button(ui, item, editor) {
                            request = Some(PreviewRequest::Start {
                                row: index,
                                grace_seconds,
                            });
                        }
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

fn preview_button(ui: &mut Ui<'_>, item: &Installation, editor: &PreviewEditor) -> Option<u64> {
    let seconds = if editor.override_grace {
        editor.fields.0.is_empty().then_some(editor.seconds)
    } else {
        Some(item.preview_grace_seconds)
    }
    .filter(|value| (1..=MAX_PREVIEW_SECONDS).contains(value));
    let grace = match seconds {
        Some(value) if editor.override_grace => {
            t!("instance_limits.preview_custom_grace", seconds = value)
        }
        Some(value) => t!("instance_limits.preview_rule_grace", seconds = value),
        None => t!("instance_limits.preview_invalid_grace"),
    };
    let identity = ("preview", &item.rule, &item.path, item.maximum, seconds);
    ui.key(identity, |ui| {
        ui.row().w_fill().items_center().gap(8).children(|ui| {
            let clicked = ui
                .button(t!("instance_limits.start_preview"))
                .small()
                .outline()
                .aria_label(t!(
                    "instance_limits.preview_path",
                    path = item.path.as_deref().unwrap_or_default()
                ))
                .aria_description(&grace)
                .disabled(seconds.is_none())
                .clicked();
            ui.text(&grace).text_sm().muted().truncate().tooltip(&grace);
            seconds.filter(|_| clicked)
        })
    })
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
        PreviewOutcome::OverCapacity { count } => t!(
            "instance_limits.preview_capacity",
            count = count,
            limit = MAX_PREVIEW_MEMBERS
        ),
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
    fn preview_uses_each_published_grace_unless_temporarily_overridden() {
        use cpui::accesskit::{Action, ActionRequest, TreeId};

        struct Dialog(PreviewEditor, InstanceLimitsStatus, Option<PreviewRequest>);
        impl App for Dialog {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                ui.open_dialog(DIALOG);
                self.1.sampled_at = Some(Instant::now());
                if let Some(request) = dialog(ui, Some(&self.1), &mut self.0) {
                    assert!(self.2.replace(request).is_none());
                }
            }
        }

        crate::ui::test_both_languages(|language| {
            let installation = |path: &str, preview_grace_seconds| Installation {
                rule: path.into(),
                path: Some(path.into()),
                maximum: 1,
                preview_grace_seconds,
                count: SampleCount::Exact(2),
                incident: Incident::Excess,
                notification: Notification::Off,
            };
            let a = r"C:\Games\遊戲.exe";
            let b = r"C:\Tools\worker.exe";
            let status = InstanceLimitsStatus {
                monitoring: true,
                watcher_active: true,
                rows: vec![
                    installation(a, 25),
                    installation(b, DEFAULT_PREVIEW_SECONDS),
                ],
                ..Default::default()
            };
            let mut test = Harness::with(
                Setup::new().size(870, 800).fonts(cpui::FontSet::default()),
                Dialog(PreviewEditor::default(), status, None),
            );
            test.ctx.set_locale(crate::ui::locale(language));
            test.frame();
            let select = |path: &str| t!("instance_limits.preview_path", path = path).into_owned();
            let (first, second) = (select(a), select(b));
            let queue = |test: &mut Harness<Dialog>, label: &str| {
                let target_node = test.get(Role::Button, label).id;
                assert!(test.ctx.accessibility_action(ActionRequest {
                    action: Action::Click,
                    target_tree: TreeId::ROOT,
                    target_node,
                    data: None,
                }));
            };
            let start = |row, grace_seconds| Some(PreviewRequest::Start { row, grace_seconds });
            for (row, label, seconds) in [(0, &first, 25), (1, &second, DEFAULT_PREVIEW_SECONDS)] {
                let saved = t!("instance_limits.preview_rule_grace", seconds = seconds);
                assert_eq!(
                    test.get(Role::Button, label).node.description(),
                    Some(saved.as_ref())
                );
                queue(&mut test, label);
                test.frame();
                assert_eq!(test.app.2.take(), start(row, seconds));
            }

            queue(&mut test, &first);
            test.app.1.rows[0].preview_grace_seconds = 42;
            test.frame();
            assert_eq!(test.app.2, None, "queued action had a different grace");
            let toggle = t!("instance_limits.preview_override");
            test.click(Role::CheckBox, &toggle);
            let field = format!("{} (s)", t!("instance_limits.preview_grace"));
            test.click(Role::SpinButton, &field);
            test.shortcut(cpui::Shortcut::command('a'));
            test.type_text("7");
            let custom = t!("instance_limits.preview_custom_grace", seconds = 7);
            assert_eq!(
                test.get(Role::Button, &second).node.description(),
                Some(custom.as_ref())
            );
            queue(&mut test, &first);
            test.frame();
            assert_eq!(test.app.2.take(), start(0, 7));
            test.click(Role::SpinButton, &field);
            test.shortcut(cpui::Shortcut::command('a'));
            test.key(cpui::Key::Backspace);
            assert!(test.get(Role::Button, &first).node.is_disabled());
            test.click(Role::CheckBox, &toggle);
            queue(&mut test, &first);
            test.frame();
            assert_eq!(test.app.2.take(), start(0, 42));
        });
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
                    preview_grace_seconds: DEFAULT_PREVIEW_SECONDS,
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
            test.click(Role::CheckBox, &t!("instance_limits.preview_override"));
            assert!(test.app.0.limits_preview.override_grace);
            let result = t!("instance_limits.preview_pid", pid = 45);
            test.app.2.preview = Some(std::sync::Arc::new(Preview {
                target: std::sync::Arc::new(
                    crate::process_values::instance_limits::PreviewTarget {
                        rule: "*.exe".into(),
                        path: path.into(),
                        maximum: 2,
                        grace_seconds: DEFAULT_PREVIEW_SECONDS,
                    },
                ),
                history: None,
                outcome: PreviewOutcome::Consider { pid: 45 },
            }));
            test.frame();
            test.get(Role::Label, &result);
            test.get(Role::Button, &t!("instance_limits.stop_preview"));
            let count_above_cap = MAX_PREVIEW_MEMBERS as u32 + 1;
            test.app.2.rows[0].count = SampleCount::Exact(count_above_cap);
            let preview = std::sync::Arc::get_mut(test.app.2.preview.as_mut().unwrap()).unwrap();
            preview.outcome = PreviewOutcome::OverCapacity {
                count: count_above_cap,
            };
            let capacity = t!(
                "instance_limits.preview_capacity",
                count = count_above_cap,
                limit = MAX_PREVIEW_MEMBERS
            );
            test.frame();
            test.get(Role::Label, &capacity);
            assert!(test.find(Role::Label, &result).is_none());
            test.get(Role::Label, &t!("instance_limits.excess"));
            test.get(Role::Label, &t!("instance_limits.notify_failed"));
            test.app.2.sampled_at = Some(Instant::now() - Duration::from_secs(4));
            test.frame();
            assert!(test.find(Role::Label, &capacity).is_none());
            assert!(test.find(Role::Label, &result).is_none());
            test.app.2.watcher_active = false;
            test.frame();
            test.get(Role::Label, &t!("instance_limits.watcher_lost"));
            assert!(test.find(Role::Label, &count).is_none());
            test.click(Role::Button, &t!("common.close"));
            test.frame();
            assert!(!test.app.0.viewing_limits);
            assert!(!test.app.0.limits_preview.override_grace);
            assert!(!test.app.1.has_unsaved_changes());
        });
    }
}
