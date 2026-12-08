use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

use cpui::{Align, Bitmap, CursorIcon, IconName, TableColumn, Ui};
use rust_i18n::t;

use crate::{
    application::SettingsEditor,
    config::{
        ExecutableNamePattern, ResourceThresholdsAction as Action, ResourceThresholdsMemoryUnit,
        ResourceThresholdsMetric, ResourceThresholdsResource as Resource, ResourceThresholdsRule,
        ResourceThresholdsSelector as Selector, ResourceThresholdsSettings,
        RESOURCE_THRESHOLDS_DURATION_RANGE,
    },
    cpui_preview::process_list::executable_icon,
    features::watchdog::resource_thresholds::{matching_path, selector_basename_matches},
    foreground::{process_list::same_executable_name, same_executable_path},
    runtime::observations::CycleObservations,
};

use super::{
    commit_rule, enable_card, file_name, remove_rule, rule_actions, rule_editor_buttons,
    rule_enabled, rule_identity, rule_notify, rule_search, rule_table, setting_row, settings_card,
    settings_section, slider_stepper, Job, NumberFields, PathField, Tab,
};

const DIALOG: &str = "cpui-resource-thresholds-rule";

pub(super) fn modal_open(ui: &Ui<'_>) -> bool {
    ui.is_dialog_open(DIALOG)
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum MatchBy {
    #[default]
    Path,
    Name,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RuleTab {
    Monitor(Resource),
    Preview,
}

struct RuleDraft {
    index: Option<usize>,
    rule: ResourceThresholdsRule,
    tab: RuleTab,
    fields: [ThresholdFields; 2],
    expanded: [bool; 2],
    memory_unit: ResourceThresholdsMemoryUnit,
    alternate_memory: ThresholdFields,
    preview: Preview,
}

#[derive(Default)]
struct ThresholdFields {
    warning: String,
    critical: String,
}

#[derive(Default)]
pub(super) struct Editor {
    path: PathField,
    name: String,
    match_by: MatchBy,
    numbers: NumberFields,
    draft: Option<RuleDraft>,
}

impl Editor {
    pub(super) fn reset_drafts(&mut self) {
        self.path = PathField::default();
        self.name.clear();
        self.numbers.0.clear();
        self.draft = None;
    }

    pub(super) fn has_invalid_inputs(&self) -> bool {
        !self.numbers.0.is_empty()
    }

    pub(super) fn view(&mut self, ui: &mut Ui<'_>, tab: Tab, settings: &mut SettingsEditor) {
        let mut draft = settings.global().resource_thresholds.clone();
        match tab {
            Tab::Setup => self.setup(ui, &mut draft),
            Tab::Rules => self.rules(ui, &mut draft),
        }
        if draft != settings.global().resource_thresholds {
            settings.edit_global(|settings| settings.resource_thresholds = draft);
        }
    }

    fn setup(&mut self, ui: &mut Ui<'_>, draft: &mut ResourceThresholdsSettings) {
        enable_card(
            ui,
            "resource_thresholds.enable",
            "resource_thresholds.enable_help",
            &mut draft.enabled,
        );
        settings_section(ui, &t!("nav.settings"), |ui| {
            settings_card(ui).children(|ui| {
                self.numbers.uint(
                    ui,
                    (
                        "resource_thresholds.duration",
                        Some("resource_thresholds.duration_help"),
                    ),
                    &mut draft.sustained_seconds,
                    RESOURCE_THRESHOLDS_DURATION_RANGE,
                    "s",
                );
                ui.separator();
                super::toggle(ui, &mut draft.notify, "resource_thresholds.notify");
            });
        });
    }

    fn rules(&mut self, ui: &mut Ui<'_>, draft: &mut ResourceThresholdsSettings) {
        settings_card(ui).children(|ui| {
            let modes = [
                (MatchBy::Path, t!("common.executable_path")),
                (MatchBy::Name, t!("common.executable_name")),
            ];
            ui.tabs(&mut self.match_by, &modes);
            let new_rule = match self.match_by {
                MatchBy::Path => self
                    .path
                    .add(ui, "resource_thresholds.add_rule", |path| {
                        Path::new(path).is_absolute()
                            && !is_self(file_name(path))
                            && !draft.rules.iter().any(|rule| {
                                rule.selector.exact_path().is_some_and(|existing| {
                                    same_executable_path(Path::new(existing), Path::new(path))
                                })
                            })
                    })
                    .map(ResourceThresholdsRule::new),
                MatchBy::Name => ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.text_input(&mut self.name)
                        .aria_label(t!("common.executable_name"))
                        .placeholder(t!("resource_thresholds.name_placeholder"))
                        .w_fill()
                        .clearable();
                    let selector = name_selector(self.name.trim(), &draft.rules);
                    if ui
                        .button(t!("resource_thresholds.add_rule"))
                        .primary()
                        .disabled(selector.is_none())
                        .clicked()
                    {
                        selector.map(ResourceThresholdsRule::with_selector)
                    } else {
                        None
                    }
                }),
            };
            if let Some(rule) = new_rule {
                self.draft = Some(RuleDraft::new(None, rule));
                ui.open_dialog(DIALOG);
            }
        });
        let mut remove = None;
        if !draft.rules.is_empty() {
            let app = t!("process_list.app_name");
            let enable = t!("common.enable");
            let notify = t!("common.notify");
            let cpu = t!("resource_thresholds.cpu_tab");
            let memory = t!("resource_thresholds.memory_tab");
            let actions = t!("common.actions");
            let columns = [
                TableColumn::new(&app),
                TableColumn::new(&enable).w(64).align(Align::Center),
                TableColumn::new(&notify).w(64).align(Align::Center),
                TableColumn::new(&cpu).w(90),
                TableColumn::new(&memory).w(120),
                TableColumn::new(&actions).w(88).align(Align::Center),
            ];
            let mut edit_rule = None;
            let rows = rule_search(ui, &draft.rules, |query, rule| {
                query.matches(rule.selector.value())
            });
            rule_table(ui, &columns, rows, 680, 50, |row, index| {
                let rule = &mut draft.rules[index];
                row.cell(|ui| rule_target(ui, &rule.selector));
                row.cell(|ui| rule_enabled(ui, &mut rule.enabled));
                row.cell(|ui| rule_notify(ui, &mut rule.notify));
                for resource in Resource::ALL {
                    let monitor = rule.monitor(resource);
                    if monitor.enabled {
                        let unit = rule.metric(resource).unit();
                        let gap = if unit == "%" { "" } else { " " };
                        let reading = format!(
                            "{}{gap}{unit} / {}{gap}{unit}",
                            monitor.warning.threshold, monitor.critical.threshold,
                        );
                        row.text(&reading).truncate().tooltip(&reading);
                    } else {
                        row.text(t!("common.off")).muted();
                    }
                }
                let (edit, deleted) = row.cell(rule_actions);
                if edit {
                    edit_rule = Some(index);
                }
                if deleted {
                    remove = Some(index);
                }
            });
            if let Some(index) = edit_rule {
                self.draft = Some(RuleDraft::new(Some(index), draft.rules[index].clone()));
                ui.open_dialog(DIALOG);
            }
        }
        remove_rule(&mut draft.rules, remove, ui);

        if let Some(editor) = &mut self.draft {
            if let Some(rule) = editor.view(ui) {
                commit_rule(&mut draft.rules, editor.index, rule);
                self.path.text.clear();
                self.name.clear();
            }
        }
        if !ui.is_dialog_open(DIALOG) {
            self.draft = None;
        }
    }
}

impl RuleDraft {
    fn new(index: Option<usize>, rule: ResourceThresholdsRule) -> Self {
        Self {
            index,
            tab: RuleTab::Monitor(if rule.cpu.enabled {
                Resource::Cpu
            } else {
                Resource::Memory
            }),
            fields: Resource::ALL.map(|resource| {
                let monitor = rule.monitor(resource);
                ThresholdFields {
                    warning: monitor.warning.threshold.to_string(),
                    critical: monitor.critical.threshold.to_string(),
                }
            }),
            expanded: [rule.cpu.enabled, rule.memory.enabled],
            memory_unit: rule.memory_unit,
            alternate_memory: ThresholdFields::default(),
            rule,
            preview: Preview::default(),
        }
    }

    fn validated(&self) -> Option<ResourceThresholdsRule> {
        let mut rule = self.rule.clone();
        rule.memory_unit = self.memory_unit;
        for (resource, fields) in Resource::ALL.into_iter().zip(&self.fields) {
            let metric = rule.metric(resource);
            let requires_values =
                resource == Resource::Memory && rule.memory_unit != self.rule.memory_unit;
            let monitor = rule.monitor_mut(resource);
            if let (Ok(warning), Ok(critical)) = (fields.warning.parse(), fields.critical.parse()) {
                let mut edited = monitor.clone();
                edited.warning.threshold = warning;
                edited.critical.threshold = critical;
                if edited.thresholds_valid(metric) {
                    *monitor = edited;
                    continue;
                }
            }
            if monitor.enabled || requires_values {
                return None;
            }
        }
        rule.validate().ok()?;
        Some(rule)
    }

    fn view(&mut self, ui: &mut Ui<'_>) -> Option<ResourceThresholdsRule> {
        let title = t!(if self.index.is_some() {
            "resource_thresholds.edit_rule"
        } else {
            "resource_thresholds.add_rule"
        });
        let tabs = [
            (
                RuleTab::Monitor(Resource::Cpu),
                t!("resource_thresholds.cpu_tab"),
            ),
            (
                RuleTab::Monitor(Resource::Memory),
                t!("resource_thresholds.memory_tab"),
            ),
            (RuleTab::Preview, t!("common.preview_matches")),
        ];
        let mut saved = None;
        ui.dialog(DIALOG).title(title).children(|ui| {
            rule_target(ui, &self.rule.selector);
            ui.tabs(&mut self.tab, &tabs);
            match self.tab {
                RuleTab::Monitor(resource) => {
                    self.preview = Preview::default();
                    ui.key(resource as usize, |ui| self.monitor(ui, resource));
                }
                RuleTab::Preview => self.preview.view(ui, &self.rule.selector),
            }
            let validated = self.validated();
            if validated.is_none() {
                ui.alert(t!("resource_thresholds.invalid")).danger();
            }
            if rule_editor_buttons(ui, DIALOG, validated.is_some()) {
                saved = validated;
            }
        });
        saved
    }

    fn monitor(&mut self, ui: &mut Ui<'_>, resource: Resource) {
        let (enabled, warning, critical) = match resource {
            Resource::Cpu => (
                "resource_thresholds.monitor_cpu",
                "resource_thresholds.cpu_warning",
                "resource_thresholds.cpu_critical",
            ),
            Resource::Memory => (
                "resource_thresholds.monitor_memory",
                "resource_thresholds.memory_warning",
                "resource_thresholds.memory_critical",
            ),
        };
        let options: Vec<_> = [
            Action::None,
            Action::Alert,
            Action::TrimMemory,
            Action::Restart,
            Action::Terminate,
        ]
        .into_iter()
        .filter(|&action| self.rule.allows_action(resource, action))
        .map(|action| (action, t!(action_label(action))))
        .collect();
        let current_metric = self.rule.metric(resource);
        settings_card(ui).children(|ui| {
            let monitor = self.rule.monitor_mut(resource);
            let expanded = &mut self.expanded[resource as usize];
            let label = t!(enabled);
            let ((enabled_now, reveal), header) =
                ui.column().w_fill().children_with_response(|ui| {
                    setting_row(ui, &label, None, |ui| {
                        ui.row().gap(8).items_center().children(|ui| {
                            let toggled = ui
                                .switch(&mut monitor.enabled, "")
                                .aria_label(&label)
                                .changed();
                            let reveal = ui
                                .button(&label)
                                .icon(if *expanded {
                                    IconName::ChevronUp
                                } else {
                                    IconName::ChevronDown
                                })
                                .icon_only()
                                .ghost()
                                .tooltip(&label)
                                .clicked();
                            (toggled && monitor.enabled, reveal)
                        })
                    })
                });
            if header.hovered() {
                ui.set_cursor(CursorIcon::Pointer);
            }
            if enabled_now {
                *expanded = true;
            } else if reveal || header.clicked() {
                *expanded = !*expanded;
            }
            if !*expanded {
                return;
            }
            if resource == Resource::Memory {
                let units = ResourceThresholdsMemoryUnit::ALL
                    .map(|unit| (unit, t!(unit.metric().label_key())));
                let label = t!("resource_thresholds.memory_unit");
                ui.separator();
                if setting_row(ui, &label, None, |ui| {
                    ui.select(&mut self.memory_unit, &units)
                        .w(148)
                        .aria_label(&label)
                        .changed()
                }) {
                    std::mem::swap(
                        &mut self.fields[resource as usize],
                        &mut self.alternate_memory,
                    );
                }
            }
            let metric = match resource {
                Resource::Cpu => current_metric,
                Resource::Memory => self.memory_unit.metric(),
            };
            let unit = metric.unit();
            let fields = &mut self.fields[resource as usize];
            for (threshold, text, action, response) in [
                (
                    warning,
                    &mut fields.warning,
                    "resource_thresholds.warning_action",
                    &mut monitor.warning,
                ),
                (
                    critical,
                    &mut fields.critical,
                    "resource_thresholds.critical_action",
                    &mut monitor.critical,
                ),
            ] {
                ui.separator();
                let label = format!("{} ({unit})", t!(threshold));
                setting_row(ui, &label, None, |ui| {
                    if metric == ResourceThresholdsMetric::MemoryMb {
                        ui.text_input(text).w(90).aria_label(&label);
                    } else {
                        let previous = if metric == current_metric {
                            response.threshold
                        } else {
                            1
                        };
                        slider_stepper(ui, text, previous, &(1..=metric.maximum()), &label);
                    }
                });
                ui.separator();
                let label = t!(action);
                setting_row(ui, &label, None, |ui| {
                    ui.select(&mut response.action, &options)
                        .w(148)
                        .aria_label(&label);
                });
            }
        });
    }
}

fn rule_target(ui: &mut Ui<'_>, selector: &Selector) {
    let match_type = match selector {
        Selector::ExactPath { .. } => None,
        Selector::ExactName { .. } => Some("common.executable_name"),
        Selector::NamePattern { .. } => Some("common.executable_name_pattern"),
    };
    ui.column().w_fill().gap(2).children(|ui| {
        rule_identity(ui, selector.value());
        if let Some(key) = match_type {
            let target = format!("{} · {}", t!(key), t!("common.any_path"));
            ui.text(&target)
                .text_sm()
                .muted()
                .truncate()
                .tooltip(&target);
        }
    });
}

fn action_label(action: Action) -> &'static str {
    match action {
        Action::None => "resource_thresholds.no_action",
        Action::Alert => "resource_thresholds.alert",
        Action::TrimMemory => "resource_thresholds.trim_memory",
        Action::Restart => "resource_thresholds.restart",
        Action::Terminate => "resource_thresholds.terminate",
    }
}

fn is_self(name: &str) -> bool {
    name.eq_ignore_ascii_case("winderust.exe")
}

fn name_selector(name: &str, rules: &[ResourceThresholdsRule]) -> Option<Selector> {
    if is_self(name)
        || rules.iter().any(|rule| {
            rule.selector.exact_path().is_none()
                && same_executable_name(rule.selector.value(), name)
        })
    {
        return None;
    }
    let selector = if name.contains(['*', '?']) {
        Selector::NamePattern {
            executable_name_pattern: ExecutableNamePattern::try_from(name.to_owned()).ok()?,
        }
    } else {
        Selector::ExactName {
            executable_name: name.into(),
        }
    };
    selector.validate().ok()?;
    Some(selector)
}

struct Match {
    pid: u32,
    name: String,
    path: PathBuf,
    icon: Option<Bitmap>,
}

#[derive(Default)]
struct Preview {
    job: Job<Vec<Match>>,
    result: Option<Result<Vec<Match>, String>>,
}

impl Preview {
    fn view(&mut self, ui: &mut Ui<'_>, selector: &Selector) {
        if let Some(result) = self.job.take() {
            self.result = Some(result);
        }
        if !self.job.pending() {
            let selector = selector.clone();
            let refreshing = self.result.is_some();
            let icons = self
                .result
                .as_ref()
                .and_then(|result| result.as_ref().ok())
                .map_or_else(HashMap::new, |rows| {
                    rows.iter()
                        .map(|row| (row.path.clone(), row.icon.clone()))
                        .collect()
                });
            if let Err(error) = self.job.start(ui, move || {
                if refreshing {
                    thread::sleep(Duration::from_secs(3));
                }
                load_matches(&selector, icons)
            }) {
                self.result = Some(Err(error));
            }
        }
        match &self.result {
            None => {
                ui.text(t!("resource_thresholds.preview_loading")).muted();
            }
            Some(Err(error)) => {
                ui.alert(t!("resource_thresholds.preview_failed", error = error))
                    .danger();
            }
            Some(Ok(matches)) if matches.is_empty() => {
                ui.text(t!("resource_thresholds.preview_no_matches"))
                    .muted();
            }
            Some(Ok(matches)) => {
                ui.scroll().h(200).children(|ui| {
                    for entry in matches {
                        ui.key(entry.pid, |ui| {
                            ui.row().items_center().gap(8).children(|ui| {
                                if let Some(icon) = &entry.icon {
                                    ui.image(icon).size(20, 20);
                                } else {
                                    ui.icon(IconName::FloatingWindow);
                                }
                                ui.text(t!("resource_thresholds.preview_pid", pid = entry.pid));
                                ui.text(&entry.name);
                            });
                            let path = entry.path.to_string_lossy();
                            ui.text(&path).muted().tooltip(&path);
                        });
                    }
                });
            }
        }
    }
}

fn load_matches(
    selector: &Selector,
    mut icons: HashMap<PathBuf, Option<Bitmap>>,
) -> Result<Vec<Match>, String> {
    let mut observations = CycleObservations::default();
    let processes = observations.processes_for_path_matching(|process| {
        selector_basename_matches(selector, &process.name)
    })?;
    let current_pid = std::process::id();
    let mut matches: Vec<_> = processes
        .iter()
        .filter_map(|process| {
            if process.id == current_pid
                || process.creation_time.is_none()
                || process.is_critical != Some(false)
            {
                return None;
            }
            let path = matching_path(selector, process)?.to_path_buf();
            let icon = icons
                .entry(path.clone())
                .or_insert_with(|| executable_icon(&path))
                .clone();
            Some(Match {
                pid: process.id,
                name: process.name.clone(),
                path,
                icon,
            })
        })
        .collect();
    matches.sort_unstable_by_key(|entry| entry.pid);
    Ok(matches)
}

#[cfg(test)]
mod tests {
    use cpui::{
        accesskit::{Action as AccessibleAction, ActionData, ActionRequest, Role, TreeId},
        App, Context, Offscreen, Theme,
    };

    use super::*;

    struct RuleDialog(RuleDraft);

    impl App for RuleDialog {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            ui.open_dialog(DIALOG);
            self.0.view(ui);
        }
    }

    fn invoke(context: &mut Context, role: Role, label: &str, value: Option<&str>) {
        let tree = context.accessibility();
        let (id, _) = tree
            .nodes
            .iter()
            .find(|(_, node)| node.role() == role && node.label() == Some(label))
            .unwrap_or_else(|| panic!("{role:?} {label} is available"));
        assert!(context.accessibility_action(ActionRequest {
            action: if value.is_some() {
                AccessibleAction::SetValue
            } else {
                AccessibleAction::Click
            },
            target_tree: TreeId::ROOT,
            target_node: *id,
            data: value.map(|raw| ActionData::Value(raw.into())),
        }));
    }

    #[test]
    fn disabled_monitor_disclosure_preserves_raw_drafts_and_requires_a_valid_enabled_pair() {
        let rule = ResourceThresholdsRule::new("C:/Apps/sample.exe".into());
        let mut fixture = RuleDialog(RuleDraft::new(None, rule));
        fixture.0.tab = RuleTab::Monitor(Resource::Memory);
        assert!(!fixture.0.rule.memory.enabled && !fixture.0.expanded[1]);
        let mut surface = Offscreen::new(560.0, 650.0, 1.0).expect("rule dialog surface");
        let mut theme = Theme::dark();
        theme.motion = 0.0;
        let mut context = Context::new(theme);
        context.frame(&mut surface, &mut fixture);

        let monitor = t!("resource_thresholds.monitor_memory");
        let warning = format!("{} (%)", t!("resource_thresholds.memory_warning"));
        invoke(&mut context, Role::Button, &monitor, None);
        context.frame(&mut surface, &mut fixture);
        assert!(fixture.0.expanded[1] && !fixture.0.rule.memory.enabled);
        assert!(context
            .accessibility()
            .nodes
            .iter()
            .any(|(_, node)| { node.role() == Role::Slider && node.label() == Some(&warning) }));

        invoke(&mut context, Role::TextInput, &warning, Some("101"));
        context.frame(&mut surface, &mut fixture);
        invoke(&mut context, Role::Button, &monitor, None);
        context.frame(&mut surface, &mut fixture);
        assert!(!fixture.0.expanded[1]);
        invoke(&mut context, Role::Switch, &monitor, None);
        context.frame(&mut surface, &mut fixture);
        assert!(fixture.0.expanded[1] && fixture.0.rule.memory.enabled);
        assert_eq!(fixture.0.fields[1].warning, "101");
        assert!(fixture.0.validated().is_none());

        invoke(&mut context, Role::TextInput, &warning, Some("35"));
        context.frame(&mut surface, &mut fixture);
        assert_eq!(fixture.0.validated().unwrap().memory.warning.threshold, 35);
    }
}
