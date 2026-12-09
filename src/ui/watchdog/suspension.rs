use std::{collections::BTreeMap, path::Path};

use cpui::{Align, IconName, TableColumn, Tone, Ui};
use rust_i18n::t;

use crate::{
    app_suspension::{self, AppSuspensionSnapshot},
    application::SettingsEditor,
    config::{AppSuspensionSettings, ExecutableSelector, NetworkThresholdUnit},
    foreground::is_builtin_process_excluded,
    runtime::automation::{RuntimeFeatureStatus, RuntimeHandle},
    ui::{
        inputs::{restrict, InputFormat},
        notifications,
        table::app_rule_table,
    },
};

use super::super::{
    job::Job,
    rule_picker::PathField,
    table::{rule_enabled, rule_remove, rule_toolbar, table_fill_width, TableSortKey},
    widgets::{settings_card, settings_section, toggle},
};

use super::{enable_card, process_rules, remove_rule, NumberFields, Tab};

const RULES_WIDTH: i32 = 1120;

#[derive(Default)]
pub(super) struct Editor {
    path: PathField,
    delays: NumberFields,
    traffic: BTreeMap<String, [TrafficInput; 2]>,
    action: Job<AppSuspensionSnapshot>,
    action_suspends: bool,
}

impl Editor {
    pub(super) fn reset_drafts(&mut self) {
        self.path = PathField::default();
        self.delays.0.clear();
        self.traffic.clear();
    }

    pub(super) fn has_invalid_inputs(&self) -> bool {
        self.invalid_tabs().into_iter().any(|invalid| invalid)
    }

    pub(super) fn invalid_tabs(&self) -> [bool; 2] {
        [
            !self.delays.0.is_empty(),
            self.traffic.values().flatten().any(|field| field.invalid),
        ]
    }

    pub(super) fn poll_action(&mut self, ui: &mut Ui<'_>) {
        if let Some(result) = self.action.take() {
            let error = match result {
                Ok(snapshot) => snapshot.last_error,
                Err(error) => Some(error),
            };
            match error {
                Some(error) => notifications::error(ui, error),
                None => notifications::report(
                    ui,
                    &t!(if self.action_suspends {
                        "app_suspension.suspend_completed"
                    } else {
                        "app_suspension.resume_completed"
                    }),
                    Tone::Success,
                ),
            }
        }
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
        if tab == Tab::Setup {
            enable_card(ui, "app_suspension.enable", None, &mut draft.enabled);
        }
        if status.unsupported {
            ui.alert(t!("app_suspension.status.unsupported"))
                .tone(Tone::Warning);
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
        settings_section(ui, &t!("nav.settings"), |ui| {
            settings_card(ui).children(|ui| {
                self.delays.uint(
                    ui,
                    ("app_suspension.background_delay", None),
                    &mut draft.background_delay_seconds,
                    1..=AppSuspensionSettings::MAX_DELAY_SECONDS,
                    "s",
                );
                ui.separator();
                toggle(
                    ui,
                    &mut draft.auto_resume_when_focused,
                    "app_suspension.auto_resume_when_focused",
                    None,
                );
            });
        });
        settings_section(ui, &t!("app_suspension.tcp_detection_section"), |ui| {
            settings_card(ui).children(|ui| {
                toggle(
                    ui,
                    &mut draft.network_wake_enabled,
                    "app_suspension.network_detection",
                    Some("app_suspension.tcp_thresholds_help"),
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
                    None,
                );
                ui.separator();
                self.delays.uint(
                    ui,
                    ("app_suspension.suspend_after_audio", None),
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
                    None,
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
        let (rows, add) = rule_toolbar(ui, &draft.suspendable_apps, |query, rule| {
            query.matches(rule.selector.value())
        });

        let mut remove = None;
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
            TableColumn::new(&enable)
                .sortable()
                .w(62)
                .align(Align::Center),
            TableColumn::new(&state).sortable().w(146),
            TableColumn::new(&app)
                .sortable()
                .w(table_fill_width(ui, RULES_WIDTH as f32, 258.0)),
            TableColumn::new(&audio)
                .sortable()
                .w(60)
                .align(Align::Center),
            TableColumn::new(&tcp).sortable().w(60).align(Align::Center),
            TableColumn::new(&download).sortable().w(168),
            TableColumn::new(&upload).sortable().w(168),
            TableColumn::new(&actions).w(88).align(Align::Center),
        ];
        let path_field = &self.path;
        let state = |selector: &ExecutableSelector, enabled| {
            let exact_path = selector.exact_path();
            let frozen = selector_matches_paths(selector, &status.suspended_apps);
            let guarded = exact_path.is_some_and(is_builtin_process_excluded);
            let blocked = exact_path.is_some_and(|path| {
                app_suspension::contains_process(&status.auto_excluded_processes, path)
                    || path_field.unavailable(path)
            });
            let saved_enabled = status.enabled
                && saved.general.enabled
                && saved.app_suspension.enabled
                && saved
                    .app_suspension
                    .suspendable_apps
                    .iter()
                    .any(|rule| rule.enabled && rule.selector.same_target(selector));
            let can_suspend = enabled
                && !status.unsupported
                && !guarded
                && !blocked
                && exact_path.is_some_and(|path| Path::new(path).is_absolute())
                && saved_enabled;
            let key = if guarded {
                "app_suspension.indicator.protected"
            } else {
                rule_state(status, selector, enabled, frozen, blocked, saved_enabled)
            };
            (key, frozen, can_suspend)
        };
        let rows = rows.sorted(ui, |index, column| {
            let rule = &draft.suspendable_apps[index];
            match column {
                0 => TableSortKey::number(rule.enabled),
                1 => TableSortKey::text(t!(state(&rule.selector, rule.enabled).0)),
                2 => TableSortKey::target(&rule.selector),
                3 => TableSortKey::number(rule.audio_wake_enabled),
                4 => TableSortKey::number(rule.network_wake_enabled),
                5 => TableSortKey::number(rule.network_download_threshold_bytes),
                6 => TableSortKey::number(rule.network_upload_threshold_bytes),
                _ => TableSortKey::Empty,
            }
        });
        app_rule_table(ui, &columns, rows, 50, |row, index, icons| {
            let rule = &mut draft.suspendable_apps[index];
            let selector = &rule.selector;
            let target = selector.value();
            let exact_path = selector.exact_path();
            row.cell(|ui| ui.key(target, |ui| rule_enabled(ui, &mut rule.enabled)));
            let (key, frozen, can_suspend) = state(selector, rule.enabled);
            let state = t!(key);
            row.text(&state).truncate().tooltip(&state);
            row.cell(|ui| icons.target(ui, selector));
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
                        .icon_only()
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
                            if let Err(error) = runtime
                                .request_app_suspension_path_action(path, !frozen)
                                .map_err(|error| error.to_string())
                                .and_then(|receiver| self.action.wait(ui, receiver))
                            {
                                notifications::error(ui, error);
                            } else {
                                self.action_suspends = !frozen;
                            }
                        }
                    }
                    if rule_remove(ui) {
                        remove = Some(index);
                    }
                });
            });
        });
        if let Some(index) = remove {
            self.traffic
                .remove(draft.suspendable_apps[index].selector.value());
        }
        remove_rule(&mut draft.suspendable_apps, remove);

        let added = self
            .path
            .add_rule_dialog(ui, add, false, Some(guard), |selector| {
                process_rules::can_add_process_target(
                    selector,
                    draft.suspendable_apps.iter().map(|rule| &rule.selector),
                    |target| guard.excludes(target),
                ) && selector.exact_path().is_none_or(|path| {
                    !guard.is_enabled(path)
                        || !app_suspension::contains_process(&status.auto_excluded_processes, path)
                })
            });
        if let Some(selector) = added {
            draft
                .suspendable_apps
                .push(process_rules::new_app_suspension_rule(selector));
        }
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
        let (_, edited) = restrict(ui, &mut text, InputFormat::Decimal, |ui, text| {
            ui.text_input(text).aria_label(label).w(60).response()
        });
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
            let parsed = unit.parse_threshold(&text).or_else(|| {
                let number = text.parse::<f64>().ok()?;
                let boundary = if number.is_sign_negative() {
                    0
                } else {
                    i64::MAX as u64
                };
                text = unit.format_threshold(boundary);
                ui.request_repaint();
                Some(boundary)
            });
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
        tab: Tab,
        status: RuntimeFeatureStatus,
    }

    impl App for Rules {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            self.editor
                .view(ui, self.tab, &mut self.settings, None, &self.status);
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
                tab: Tab::Rules,
                status: RuntimeFeatureStatus::default(),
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
            for (key, disabled) in [("app_suspension.suspend", true), ("common.remove", false)] {
                let label = t!(key);
                let (_, button) = tree
                    .nodes
                    .iter()
                    .find(|(_, node)| node.role() == Role::Button && node.label() == Some(&label))
                    .expect("rule action");
                assert_eq!(button.is_disabled(), disabled);
                let bounds = button.bounds().expect("rule action bounds");
                assert!(bounds.x0 >= 0.0 && bounds.x1 <= f64::from(width));
                assert_eq!(bounds.x1 - bounds.x0, bounds.y1 - bounds.y0);
            }

            let unit = rule.network_upload_threshold_unit;
            let label = t!("app_suspension.upload");
            for (raw, wanted, displayed) in [
                ("", None, String::new()),
                ("-1", Some(0), unit.format_threshold(0)),
                (
                    "1e1000",
                    Some(i64::MAX as u64),
                    unit.format_threshold(i64::MAX as u64),
                ),
                ("28.5", unit.parse_threshold("28.5"), "28.5".into()),
            ] {
                invoke(
                    &mut context,
                    Role::TextInput,
                    "app_suspension.upload",
                    Some(raw),
                );
                context.frame(&mut surface, &mut rules);
                if displayed != raw {
                    context.frame(&mut surface, &mut rules);
                }
                assert!(context.accessibility().nodes.iter().any(|(_, node)| {
                    node.role() == Role::TextInput
                        && node.label() == Some(&label)
                        && node.value().unwrap_or_default() == displayed
                }));
                assert_eq!(rules.editor.has_invalid_inputs(), wanted.is_none());
                assert_eq!(rules.editor.invalid_tabs(), [false, wanted.is_none()]);
                let staged = &rules.settings.global().app_suspension.suspendable_apps[0];
                assert_eq!(
                    staged.network_upload_threshold_bytes,
                    wanted.unwrap_or(rule.network_upload_threshold_bytes)
                );
            }
            assert_eq!(
                rules.settings.persisted().app_suspension.suspendable_apps,
                [rule]
            );
        }
    }

    #[test]
    fn unsupported_suspension_is_explained_on_both_tabs() {
        let mut fixture = Rules {
            editor: Editor::default(),
            settings: SettingsEditor::with_settings(crate::config::Settings::default()),
            tab: Tab::Setup,
            status: RuntimeFeatureStatus::default(),
        };
        let mut surface = Offscreen::new(560.0, 470.0, 1.0).expect("suspension settings surface");
        let mut context = Context::new(Theme::dark());
        let warning = t!("app_suspension.status.unsupported");
        let enable = t!("app_suspension.enable");
        for tab in [Tab::Setup, Tab::Rules] {
            fixture.tab = tab;
            for unsupported in [true, false] {
                fixture.status.app_suspension.unsupported = unsupported;
                surface.invalidate();
                context.frame(&mut surface, &mut fixture);
                let tree = context.accessibility();
                let mut notices = tree.nodes.iter().filter(|(_, node)| {
                    node.role() == Role::Alert && node.value() == Some(&*warning)
                });
                let first = notices.next();
                assert_eq!(first.is_some(), unsupported);
                assert!(notices.next().is_none());
                if let Some((_, first)) = first.filter(|_| tab == Tab::Setup) {
                    let switch = tree
                        .nodes
                        .iter()
                        .find(|(_, node)| node.label() == Some(&*enable));
                    let switch = switch.and_then(|(_, node)| node.bounds()).unwrap();
                    assert!(switch.y1 <= first.bounds().unwrap().y0);
                }
            }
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
