use std::{collections::BTreeMap, path::Path};

use cpui::{Align, IconName, TableColumn, Ui};
use rust_i18n::t;

use crate::{
    app_suspension::{self, AppSuspensionSnapshot},
    application::SettingsEditor,
    backend::automation::{RuntimeFeatureStatus, RuntimeHandle},
    config::{AppSuspensionSettings, ExecutableSelector, NetworkThresholdUnit},
    cpui_preview::table::rule_target,
    foreground::is_builtin_process_excluded,
};

use super::{
    enable_card, process_rules, remove_rule, rule_enabled, rule_remove, rule_search, rule_table,
    settings_card, settings_section, toggle, Job, NumberFields, PathField, Tab,
};

const RULES_WIDTH: i32 = 1120;

#[derive(Default)]
pub(super) struct Editor {
    path: PathField,
    delays: NumberFields,
    traffic: BTreeMap<String, [TrafficInput; 2]>,
    action: Job<AppSuspensionSnapshot>,
    last_error: Option<String>,
}

impl Editor {
    pub(super) fn reset_drafts(&mut self) {
        self.path = PathField::default();
        self.delays.0.clear();
        self.traffic.clear();
    }

    pub(super) fn has_invalid_inputs(&self) -> bool {
        !self.delays.0.is_empty() || self.traffic.values().flatten().any(|field| field.invalid)
    }

    pub(super) fn view(
        &mut self,
        ui: &mut Ui<'_>,
        tab: Tab,
        settings: &mut SettingsEditor,
        runtime: Option<&RuntimeHandle>,
        status: &RuntimeFeatureStatus,
    ) {
        let mut draft = settings.global().app_suspension.clone();
        let status = &status.app_suspension;
        if let Some(result) = self.action.take() {
            self.last_error = match result {
                Ok(snapshot) => snapshot.last_error,
                Err(error) => Some(error),
            };
        }
        if let Some(error) = &self.last_error {
            ui.alert(error).danger();
        }
        if tab == Tab::Setup {
            self.setup(ui, &mut draft);
        } else {
            self.rules(ui, &mut draft, runtime, status, settings);
        }
        if draft != settings.global().app_suspension {
            settings.edit_global(|settings| settings.app_suspension = draft);
        }
    }

    fn setup(&mut self, ui: &mut Ui<'_>, draft: &mut AppSuspensionSettings) {
        enable_card(
            ui,
            "app_suspension.enable",
            "app_suspension.enable_help",
            &mut draft.enabled,
        );
        settings_section(ui, &t!("nav.settings"), |ui| {
            settings_card(ui).children(|ui| {
                self.delays.uint(
                    ui,
                    (
                        "app_suspension.background_delay",
                        Some("app_suspension.background_delay_help"),
                    ),
                    &mut draft.background_delay_seconds,
                    1..=AppSuspensionSettings::MAX_DELAY_SECONDS,
                    "s",
                );
                ui.separator();
                toggle(
                    ui,
                    &mut draft.auto_resume_when_focused,
                    "app_suspension.auto_resume_when_focused",
                );
            });
        });
        settings_section(ui, &t!("app_suspension.tcp_detection_section"), |ui| {
            settings_card(ui).children(|ui| {
                toggle(
                    ui,
                    &mut draft.network_wake_enabled,
                    "app_suspension.network_detection",
                );
                ui.separator();
                self.delays.uint(
                    ui,
                    (
                        "app_suspension.network_suspension_delay",
                        Some("app_suspension.network_suspension_delay_help"),
                    ),
                    &mut draft.network_wake_duration_seconds,
                    1..=AppSuspensionSettings::MAX_WAKE_DURATION_SECONDS,
                    "s",
                );
            });
        });
        settings_section(ui, &t!("app_suspension.audio_detection_section"), |ui| {
            settings_card(ui).children(|ui| {
                toggle(
                    ui,
                    &mut draft.audio_wake_enabled,
                    "app_suspension.audio_detection",
                );
                ui.separator();
                self.delays.uint(
                    ui,
                    (
                        "app_suspension.suspend_after_audio",
                        Some("app_suspension.suspend_after_audio_help"),
                    ),
                    &mut draft.audio_wake_duration_seconds,
                    1..=AppSuspensionSettings::MAX_WAKE_DURATION_SECONDS,
                    "s",
                );
            });
        });
        settings_section(ui, &t!("app_suspension.temporary_resume_section"), |ui| {
            settings_card(ui).children(|ui| {
                toggle(
                    ui,
                    &mut draft.temporary_thaw_enabled,
                    "app_suspension.temporary_resume",
                );
                ui.separator();
                self.delays.uint(
                    ui,
                    ("app_suspension.resume_every", None),
                    &mut draft.temporary_thaw_interval_seconds,
                    1..=AppSuspensionSettings::MAX_DELAY_SECONDS,
                    "s",
                );
                ui.separator();
                self.delays.uint(
                    ui,
                    ("app_suspension.resume_duration", None),
                    &mut draft.temporary_thaw_duration_seconds,
                    1..=AppSuspensionSettings::MAX_WAKE_DURATION_SECONDS,
                    "s",
                );
            });
        });
    }

    fn rules(
        &mut self,
        ui: &mut Ui<'_>,
        draft: &mut AppSuspensionSettings,
        runtime: Option<&RuntimeHandle>,
        status: &AppSuspensionSnapshot,
        settings: &SettingsEditor,
    ) {
        self.path.suspendable_only = true;
        let guard = &settings.global().advanced.process_guard;
        let added = settings_card(ui).children(|ui| {
            ui.text(t!("app_suspension.suspendable_help")).muted();
            let selector = self
                .path
                .add_target(ui, "common.add_rule", Some(guard), |selector| {
                    process_rules::can_add_process_target(
                        selector,
                        draft.suspendable_apps.iter().map(|rule| &rule.selector),
                        |target| guard.excludes(target),
                    ) && selector.exact_path().is_none_or(|path| {
                        !guard.is_enabled(path)
                            || !app_suspension::contains_process(
                                &status.auto_excluded_processes,
                                path,
                            )
                    })
                });
            ui.text(t!("app_suspension.tcp_thresholds_help")).muted();
            selector
        });
        if let Some(selector) = added {
            draft
                .suspendable_apps
                .push(process_rules::new_app_suspension_rule(selector));
        }

        let mut remove = None;
        if !draft.suspendable_apps.is_empty() {
            let saved = settings.persisted();
            let [enable, state, app, audio, tcp, download, upload, actions] = [
                "common.enable",
                "common.status",
                "process_list.app_name",
                "app_suspension.audio",
                "app_suspension.network",
                "app_suspension.download",
                "app_suspension.upload",
                "common.actions",
            ]
            .map(|label| t!(label));
            let columns = [
                TableColumn::new(&enable).w(62).align(Align::Center),
                TableColumn::new(&state).w(146),
                TableColumn::new(&app),
                TableColumn::new(&audio).w(60).align(Align::Center),
                TableColumn::new(&tcp).w(60).align(Align::Center),
                TableColumn::new(&download).w(168),
                TableColumn::new(&upload).w(168),
                TableColumn::new(&actions).w(88).align(Align::Center),
            ];
            let rows = rule_search(ui, &draft.suspendable_apps, |query, rule| {
                query.matches(rule.selector.value())
            });
            rule_table(ui, &columns, rows, RULES_WIDTH, 50, |row, index| {
                let rule = &mut draft.suspendable_apps[index];
                let selector = &rule.selector;
                let target = selector.value();
                let exact_path = selector.exact_path();
                let frozen = selector_matches_paths(selector, &status.suspended_apps);
                let guarded = exact_path.is_some_and(is_builtin_process_excluded);
                let blocked = exact_path.is_some_and(|path| {
                    app_suspension::contains_process(&status.auto_excluded_processes, path)
                        || self.path.unavailable(path)
                });
                let saved_enabled = status.enabled
                    && saved.general.enabled
                    && saved.app_suspension.enabled
                    && saved
                        .app_suspension
                        .suspendable_apps
                        .iter()
                        .any(|rule| rule.enabled && rule.selector.same_target(selector));
                row.cell(|ui| ui.key(target, |ui| rule_enabled(ui, &mut rule.enabled)));
                let can_suspend = rule.enabled
                    && !status.unsupported
                    && !guarded
                    && !blocked
                    && exact_path.is_some_and(|path| Path::new(path).is_absolute())
                    && saved_enabled;
                let state = t!(if guarded {
                    "app_suspension.indicator.protected"
                } else {
                    rule_state(
                        status,
                        selector,
                        rule.enabled,
                        frozen,
                        blocked,
                        saved_enabled,
                    )
                });
                row.text(&state).truncate().tooltip(&state);
                row.cell(|ui| rule_target(ui, selector));
                row.cell(|ui| {
                    ui.checkbox(&mut rule.audio_wake_enabled, "")
                        .aria_label(&audio)
                        .tooltip(&audio);
                });
                row.cell(|ui| {
                    ui.checkbox(&mut rule.network_wake_enabled, "")
                        .aria_label(&tcp)
                        .tooltip(&tcp);
                });
                let fields = self.traffic.entry(target.to_owned()).or_default();
                for (index, (label, bytes, unit)) in [
                    (
                        &download,
                        &mut rule.network_download_threshold_bytes,
                        &mut rule.network_download_threshold_unit,
                    ),
                    (
                        &upload,
                        &mut rule.network_upload_threshold_bytes,
                        &mut rule.network_upload_threshold_unit,
                    ),
                ]
                .into_iter()
                .enumerate()
                {
                    row.cell(|ui| traffic_field(ui, label, &mut fields[index], bytes, unit));
                }
                row.cell(|ui| {
                    let (label, icon) = if frozen {
                        ("app_suspension.resume_temporarily", IconName::Play)
                    } else {
                        ("app_suspension.suspend", IconName::Pause)
                    };
                    let label = t!(label);
                    ui.row().gap(4).items_center().children(|ui| {
                        if ui
                            .button("")
                            .icon(icon)
                            .ghost()
                            .small()
                            .aria_label(&label)
                            .tooltip(&label)
                            .disabled(
                                runtime.is_none()
                                    || self.action.pending()
                                    || exact_path.is_none()
                                    || !(frozen || can_suspend),
                            )
                            .clicked()
                        {
                            if let (Some(runtime), Some(path)) = (runtime, exact_path) {
                                self.last_error = runtime
                                    .request_app_suspension_path_action(path, !frozen)
                                    .map_err(|error| error.to_string())
                                    .and_then(|receiver| self.action.wait(ui, receiver))
                                    .err();
                            }
                        }
                        if rule_remove(ui) {
                            remove = Some(index);
                        }
                    });
                });
            });
        }
        if let Some(index) = remove {
            self.traffic
                .remove(draft.suspendable_apps[index].selector.value());
        }
        remove_rule(&mut draft.suspendable_apps, remove, ui);
        if self.traffic.values().flatten().any(|field| field.invalid) {
            ui.alert(t!("app_suspension.invalid_network_threshold"))
                .danger();
        }
    }
}

#[derive(Default)]
struct TrafficInput {
    text: Option<String>,
    invalid: bool,
}

fn traffic_field(
    ui: &mut Ui<'_>,
    label: &str,
    draft: &mut TrafficInput,
    bytes: &mut u64,
    unit: &mut NetworkThresholdUnit,
) {
    let options = NetworkThresholdUnit::ALL.map(|unit| (unit, unit.label()));
    let mut text = draft
        .text
        .clone()
        .unwrap_or_else(|| unit.format_threshold(*bytes));
    ui.row().w_fill().gap(4).items_center().children(|ui| {
        let edited = ui.text_input(&mut text).aria_label(label).w(60).changed();
        if ui
            .select(unit, &options)
            .w_fill()
            .aria_label(label)
            .changed()
            && !draft.invalid
            && !edited
        {
            *draft = TrafficInput::default();
        } else if edited || draft.invalid {
            let parsed = unit.parse_threshold(&text);
            if let Some(value) = parsed {
                *bytes = value;
            }
            draft.text = Some(text);
            draft.invalid = parsed.is_none();
        }
    });
}

fn selector_matches_paths(selector: &ExecutableSelector, paths: &[String]) -> bool {
    paths
        .iter()
        .any(|path| selector.matches_path(Path::new(path)))
}

fn rule_state(
    s: &AppSuspensionSnapshot,
    selector: &ExecutableSelector,
    enabled: bool,
    frozen: bool,
    blocked: bool,
    saved_enabled: bool,
) -> &'static str {
    if blocked {
        "app_suspension.indicator.unavailable"
    } else if selector_matches_paths(selector, &s.network_wake_apps) {
        "app_suspension.indicator.network"
    } else if selector_matches_paths(selector, &s.audio_wake_apps) {
        "app_suspension.indicator.audio"
    } else if frozen {
        "app_suspension.indicator.suspended"
    } else if selector_matches_paths(selector, &s.temporary_thawed_apps) {
        "app_suspension.indicator.temporarily_resumed"
    } else if s.enabled
        && enabled
        && selector_matches_paths(selector, &s.wake_detection_unavailable_apps)
    {
        "app_suspension.indicator.wake_detection_unavailable"
    } else if selector_matches_paths(selector, &s.background_grace_apps) {
        "app_suspension.indicator.waiting"
    } else if !enabled {
        "app_suspension.indicator.off"
    } else if s.status_unknown {
        "app_suspension.indicator.unknown"
    } else if selector_matches_paths(selector, &s.running_apps) {
        "app_suspension.indicator.running"
    } else if !s.enabled {
        "app_suspension.indicator.off"
    } else if saved_enabled
        && s.observed_rule_paths
            .as_deref()
            .is_some_and(|paths| paths.iter().any(|target| target == selector.value()))
    {
        "app_suspension.indicator.not_running"
    } else {
        "app_suspension.indicator.unknown"
    }
}

#[cfg(test)]
mod tests {
    use cpui::{
        accesskit::{Action, ActionData, ActionRequest, Role, TreeId},
        App, Context, Offscreen, Theme,
    };

    use super::*;

    struct Rules {
        editor: Editor,
        settings: SettingsEditor,
    }

    impl App for Rules {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            self.editor.view(
                ui,
                Tab::Rules,
                &mut self.settings,
                None,
                &RuntimeFeatureStatus::default(),
            );
        }
    }

    fn invoke(context: &mut Context, role: Role, key: &str, value: Option<&str>) {
        let label = t!(key);
        let tree = context.accessibility();
        let (id, _) = tree
            .nodes
            .iter()
            .find(|(_, node)| node.role() == role && node.label() == Some(&*label))
            .unwrap_or_else(|| panic!("{label} is available"));
        assert!(context.accessibility_action(ActionRequest {
            action: if value.is_some() {
                Action::SetValue
            } else {
                Action::Click
            },
            target_tree: TreeId::ROOT,
            target_node: *id,
            data: value.map(|raw| ActionData::Value(raw.into())),
        }));
    }

    #[test]
    fn suspension_rule_controls_stay_reachable_and_stage_only_valid_inline_edits() {
        for width in [560.0, 1180.0] {
            let mut settings = crate::config::Settings::default();
            let rule = process_rules::new_app_suspension_rule("C:/Apps/sample.exe".into());
            settings.app_suspension.suspendable_apps.push(rule.clone());
            let mut rules = Rules {
                editor: Editor::default(),
                settings: SettingsEditor::with_settings(settings),
            };
            let mut surface = Offscreen::new(width, 470.0, 1.0).expect("create rules surface");
            let mut context = Context::new(Theme::dark());
            assert!(context.frame(&mut surface, &mut rules).drawn);
            invoke(&mut context, Role::CheckBox, "app_suspension.audio", None);
            context.frame(&mut surface, &mut rules);
            assert_eq!(
                rules.settings.global().app_suspension.suspendable_apps[0].audio_wake_enabled,
                !rule.audio_wake_enabled
            );
            if width < RULES_WIDTH as f32 {
                let tree = context.accessibility();
                let table = tree
                    .nodes
                    .iter()
                    .find(|(_, node)| node.role() == Role::Table)
                    .and_then(|(_, node)| node.bounds())
                    .expect("suspension table bounds");
                context.input.pointer = Some((width / 2.0, ((table.y0 + table.y1) / 2.0) as f32));
                context.input.scroll_x = RULES_WIDTH as f32;
                context.frame(&mut surface, &mut rules);
            }
            let tree = context.accessibility();
            let upload = t!("app_suspension.upload");
            assert!(tree.nodes.iter().any(|(_, node)| {
                node.role() == Role::TextInput
                    && node.label() == Some(&upload)
                    && node
                        .bounds()
                        .is_some_and(|bounds| bounds.x0 >= 0.0 && bounds.x1 <= f64::from(width))
            }));
            assert!(tree.nodes.iter().any(|(_, node)| {
                node.label() == Some(&*t!("app_suspension.suspend")) && node.is_disabled()
            }));

            for (raw, valid) in [("bad", false), ("28.5", true)] {
                invoke(
                    &mut context,
                    Role::TextInput,
                    "app_suspension.upload",
                    Some(raw),
                );
                context.frame(&mut surface, &mut rules);
                assert_eq!(rules.editor.has_invalid_inputs(), !valid);
                let staged = &rules.settings.global().app_suspension.suspendable_apps[0];
                let wanted = if valid {
                    staged
                        .network_upload_threshold_unit
                        .parse_threshold(raw)
                        .unwrap()
                } else {
                    rule.network_upload_threshold_bytes
                };
                assert_eq!(staged.network_upload_threshold_bytes, wanted);
            }
            assert_eq!(
                rules.settings.persisted().app_suspension.suspendable_apps,
                [rule]
            );
        }
    }

    #[test]
    fn absent_process_status_requires_an_enabled_saved_rule() {
        let path = "C:/Apps/sample.exe";
        let status = AppSuspensionSnapshot {
            enabled: true,
            observed_rule_paths: Some([path.into()].into()),
            ..Default::default()
        };
        assert_eq!(
            rule_state(&status, &path.into(), true, false, false, false),
            "app_suspension.indicator.unknown"
        );
        assert_eq!(
            rule_state(&status, &path.into(), true, false, false, true),
            "app_suspension.indicator.not_running"
        );
    }
}
