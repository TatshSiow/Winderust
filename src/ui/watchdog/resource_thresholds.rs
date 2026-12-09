use cpui::{Align, Sizing, TableColumn, Ui};
use rust_i18n::t;

use crate::{
    application::SettingsEditor,
    config::{
        ResourceThresholdsAction as Action, ResourceThresholdsMemoryUnit, ResourceThresholdsMetric,
        ResourceThresholdsResource as Resource, ResourceThresholdsRule,
        ResourceThresholdsSelector as Selector, ResourceThresholdsSettings,
        RESOURCE_THRESHOLDS_DURATION_RANGE,
    },
    ui::{
        inputs::{restrict_unsigned, slider_stepper},
        rule_picker::{MatchPreview, PathField},
        table::{
            app_rule_table, rule_actions, rule_enabled, rule_notify, rule_target, rule_toolbar,
            table_fill_width, TableSortKey,
        },
        widgets::{
            editor_tabs_with_errors, rule_editor_buttons, setting_row, settings_card,
            settings_section, stateful_dialog, toggle_card,
        },
    },
};

use super::{commit_rule, enable_card, remove_rule, NumberFields, Tab};

const DIALOG: &str = "cpui-resource-thresholds-rule";

pub(super) fn modal_open(ui: &Ui<'_>) -> bool {
    ui.is_dialog_open(DIALOG)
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
    memory_unit: ResourceThresholdsMemoryUnit,
    alternate_memory: ThresholdFields,
    preview: MatchPreview,
}

#[derive(Clone, Default)]
struct ThresholdFields {
    warning: String,
    critical: String,
}

impl ThresholdFields {
    fn new((warning, critical): (u64, u64)) -> Self {
        Self {
            warning: warning.to_string(),
            critical: critical.to_string(),
        }
    }

    fn pair(&self, metric: ResourceThresholdsMetric) -> Option<(u64, u64)> {
        let warning = self.warning.parse().ok()?;
        let critical = self.critical.parse().ok()?;
        metric
            .thresholds_valid(warning, critical)
            .then_some((warning, critical))
    }
}

#[derive(Default)]
pub(super) struct Editor {
    path: PathField,
    numbers: NumberFields,
    draft: Option<RuleDraft>,
    threshold_generation: u64,
}

impl Editor {
    pub(super) fn reset_drafts(&mut self) {
        self.path = PathField::default();
        self.numbers.0.clear();
        self.draft = None;
        self.threshold_generation = self.threshold_generation.wrapping_add(1);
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
            Some("resource_thresholds.enable_help"),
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
            });
        });
    }

    fn rules(&mut self, ui: &mut Ui<'_>, draft: &mut ResourceThresholdsSettings) {
        let (rows, add) = rule_toolbar(ui, &draft.rules, |query, rule| {
            query.matches(rule.selector.value())
        });
        let mut remove = None;
        let app = t!("process_list.app_name");
        let enable = t!("common.enable");
        let notify = t!("common.notify");
        let cpu = t!("resource_thresholds.cpu_tab");
        let memory = t!("resource_thresholds.memory_tab");
        let actions = t!("common.actions");
        let columns = [
            TableColumn::new(&enable)
                .sortable()
                .w(64)
                .align(Align::Center),
            TableColumn::new(&notify)
                .sortable()
                .w(64)
                .align(Align::Center),
            TableColumn::new(&app)
                .sortable()
                .w(table_fill_width(ui, 680.0, 130.0)),
            TableColumn::new(&cpu).sortable().w(100),
            TableColumn::new(&memory).sortable().w(148),
            TableColumn::new(&actions).w(88).align(Align::Center),
        ];
        let editing_details = add || modal_open(ui) || PathField::add_rule_dialog_open(ui);
        let mut edit_rule = None;
        let rows = rows.sorted(ui, |index, column| {
            let rule = &draft.rules[index];
            match column {
                0 => TableSortKey::number(rule.enabled),
                1 => TableSortKey::number(rule.notify),
                2 => TableSortKey::target(&rule.selector),
                3 | 4 => {
                    let resource = Resource::ALL[column - 3];
                    let monitor = rule.monitor(resource);
                    if monitor.enabled {
                        TableSortKey::Numbers(
                            rule.metric(resource) as u64,
                            monitor.warning.threshold,
                            monitor.critical.threshold,
                        )
                    } else {
                        TableSortKey::Empty
                    }
                }
                _ => TableSortKey::Empty,
            }
        });
        app_rule_table(ui, &columns, rows, 50, |row, index, icons| {
            let rule = &mut draft.rules[index];
            row.cell(|ui| rule_enabled(ui, &mut rule.enabled));
            row.cell(|ui| rule_notify(ui, &mut rule.notify));
            row.cell(|ui| icons.target(ui, &rule.selector));
            for resource in Resource::ALL {
                let monitor = rule.monitor(resource);
                let pair = (monitor.warning.threshold, monitor.critical.threshold);
                let metric = rule.metric(resource);
                let reading = if monitor.enabled {
                    threshold_summary(metric, pair)
                } else {
                    t!("common.off").into_owned()
                };
                let resource_name = match resource {
                    Resource::Cpu => &cpu,
                    Resource::Memory => &memory,
                };
                let label = format!("{resource_name} · {} · {reading}", rule.selector.value());
                let edited = row.cell(|ui| {
                    ui.key(
                        (&rule.selector, resource as usize, self.threshold_generation),
                        |ui| {
                            let trigger = ui
                                .button(&reading)
                                .small()
                                .ghost()
                                .w_fill()
                                .aria_label(&label)
                                .response();
                            if monitor.enabled {
                                ui.tooltip(&trigger, &reading);
                            }
                            if editing_details {
                                return None;
                            }
                            if monitor.enabled {
                                threshold_popover(ui, &trigger, resource, metric, pair)
                            } else {
                                if trigger.clicked() {
                                    edit_rule = Some((index, Some(resource)));
                                }
                                None
                            }
                        },
                    )
                });
                if let Some((warning, critical)) = edited {
                    let monitor = rule.monitor_mut(resource);
                    monitor.warning.threshold = warning;
                    monitor.critical.threshold = critical;
                }
            }
            let (edit, deleted) = row.cell(rule_actions);
            if edit {
                edit_rule = Some((index, None));
            }
            if deleted {
                remove = Some(index);
            }
        });
        if let Some((index, resource)) = edit_rule {
            let mut rule = RuleDraft::new(Some(index), draft.rules[index].clone());
            if let Some(resource) = resource {
                rule.tab = RuleTab::Monitor(resource);
            }
            self.draft = Some(rule);
            ui.open_dialog(DIALOG);
        }
        remove_rule(&mut draft.rules, remove);

        let new_rule = self
            .path
            .add_rule_dialog(ui, add, true, None, |selector| {
                !match selector {
                    Selector::ExactName { executable_name } => {
                        executable_name.eq_ignore_ascii_case("winderust.exe")
                    }
                    Selector::ExactPath { executable_path } => {
                        super::file_name(executable_path).eq_ignore_ascii_case("winderust.exe")
                    }
                    Selector::NamePattern { .. } => false,
                } && !draft
                    .rules
                    .iter()
                    .any(|rule| rule.selector.same_target(selector))
            })
            .map(ResourceThresholdsRule::with_selector);
        if let Some(rule) = new_rule {
            self.draft = Some(RuleDraft::new(None, rule));
            ui.open_dialog(DIALOG);
        }

        if let Some(editor) = &mut self.draft {
            let (rule, finished) = editor.view(ui);
            if let Some(rule) = rule {
                commit_rule(&mut draft.rules, editor.index, rule);
            }
            if finished {
                self.draft = None;
            }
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
                ThresholdFields::new((monitor.warning.threshold, monitor.critical.threshold))
            }),
            memory_unit: rule.memory_unit,
            alternate_memory: ThresholdFields::default(),
            rule,
            preview: MatchPreview::default(),
        }
    }

    fn validated(&self) -> Option<ResourceThresholdsRule> {
        let mut rule = self.rule.clone();
        rule.memory_unit = self.memory_unit;
        for (resource, fields) in Resource::ALL.into_iter().zip(&self.fields) {
            let metric = rule.metric(resource);
            let monitor = rule.monitor_mut(resource);
            if let Some((warning, critical)) = fields.pair(metric) {
                monitor.warning.threshold = warning;
                monitor.critical.threshold = critical;
            } else if self.requires_values(resource) {
                return None;
            }
        }
        rule.validate().ok()?;
        Some(rule)
    }

    fn requires_values(&self, resource: Resource) -> bool {
        self.rule.monitor(resource).enabled
            || (resource == Resource::Memory && self.memory_unit != self.rule.memory_unit)
    }

    fn metric(&self, resource: Resource) -> ResourceThresholdsMetric {
        match resource {
            Resource::Cpu => self.rule.metric(resource),
            Resource::Memory => self.memory_unit.metric(),
        }
    }

    fn monitor_invalid(&self, resource: Resource) -> bool {
        self.requires_values(resource)
            && self.fields[resource as usize]
                .pair(self.metric(resource))
                .is_none()
    }

    fn view(&mut self, ui: &mut Ui<'_>) -> (Option<ResourceThresholdsRule>, bool) {
        let editing = self.index.is_some();
        let title = t!(if editing {
            "common.edit_rule"
        } else {
            "common.add_rule"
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
        let tabs = if editing { &tabs[..] } else { &tabs[..2] };
        // Leave room for the title, target, tabs, and footer at the minimum window height.
        let body_height = (ui.window_size().1 - 248.0).clamp(100.0, 400.0);
        let (saved, finished) = stateful_dialog(ui, DIALOG, title, |ui, open| {
            rule_target(ui, &self.rule.selector);
            let invalid = Resource::ALL.map(|resource| self.monitor_invalid(resource));
            editor_tabs_with_errors(
                ui,
                &mut self.tab,
                tabs,
                false,
                |tab| matches!(tab, RuleTab::Monitor(resource) if invalid[*resource as usize]),
            );
            ui.column().w_fill().h(body_height).gap(8).children(|ui| {
                let tab_key = match self.tab {
                    RuleTab::Monitor(resource) => Some(resource as usize),
                    RuleTab::Preview => None,
                };
                ui.key(tab_key, |ui| {
                    ui.scroll()
                        .w_fill()
                        .h(Sizing::FILL)
                        .gap(8)
                        .scrollbar_gutter()
                        .children(|ui| match self.tab {
                            RuleTab::Monitor(resource) => {
                                if open {
                                    self.preview = MatchPreview::default();
                                }
                                self.monitor(ui, resource);
                            }
                            RuleTab::Preview => {
                                self.preview.view(ui, open, &self.rule.selector, 200.0);
                            }
                        });
                });
                if !self.rule.cpu.enabled && !self.rule.memory.enabled {
                    ui.alert(t!("resource_thresholds.monitor_required"))
                        .danger();
                }
            });
            if open && Resource::ALL.map(|resource| self.monitor_invalid(resource)) != invalid {
                ui.request_repaint();
            }
            let validated = self.validated();
            if rule_editor_buttons(ui, DIALOG, validated.is_some(), editing) {
                validated
            } else {
                None
            }
        });
        (saved.flatten(), finished)
    }

    fn monitor(&mut self, ui: &mut Ui<'_>, resource: Resource) {
        let label = match resource {
            Resource::Cpu => "resource_thresholds.monitor_cpu",
            Resource::Memory => "resource_thresholds.monitor_memory",
        };
        toggle_card(
            ui,
            &mut self.rule.monitor_mut(resource).enabled,
            &t!(label),
            None,
        );
        let (warning, critical) = threshold_labels(resource);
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
        if resource == Resource::Memory {
            let units =
                ResourceThresholdsMemoryUnit::ALL.map(|unit| (unit, t!(unit.metric().label_key())));
            let label = t!("resource_thresholds.memory_unit");
            let changed = settings_card(ui).children(|ui| {
                setting_row(ui, &label, None, |ui| {
                    ui.select(&mut self.memory_unit, &units)
                        .w(148)
                        .aria_label(&label)
                        .changed()
                })
            });
            if changed {
                std::mem::swap(
                    &mut self.fields[resource as usize],
                    &mut self.alternate_memory,
                );
            }
        }
        let metric = self.metric(resource);
        let requires_values = self.requires_values(resource);
        let monitor = self.rule.monitor_mut(resource);
        let unit = metric.unit();
        let range = 1..=metric.maximum();
        let fields = &mut self.fields[resource as usize];
        let mut warning_value = None;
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
            let field = t!(threshold);
            let label = format!("{field} ({unit})");
            settings_card(ui).gap(4).children(|ui| {
                setting_row(ui, &label, None, |ui| {
                    if metric == ResourceThresholdsMetric::MemoryMb {
                        restrict_unsigned(ui, text, &range, |ui, text| {
                            ui.text_input(text).w(90).aria_label(&label).response()
                        });
                    } else {
                        let previous = if metric == current_metric {
                            response.threshold
                        } else {
                            1
                        };
                        slider_stepper(ui, text, previous, &range, &label);
                    }
                });
                if requires_values {
                    warning_value = threshold_notice(
                        ui,
                        metric,
                        &field,
                        text,
                        warning_value.map(|n| (warning, n)),
                    );
                }
                ui.separator();
                let label = t!(action);
                setting_row(ui, &label, None, |ui| {
                    ui.select(&mut response.action, &options)
                        .w(148)
                        .aria_label(&label);
                });
            });
        }
    }
}

fn threshold_labels(resource: Resource) -> (&'static str, &'static str) {
    match resource {
        Resource::Cpu => (
            "resource_thresholds.cpu_warning",
            "resource_thresholds.cpu_critical",
        ),
        Resource::Memory => (
            "resource_thresholds.memory_warning",
            "resource_thresholds.memory_critical",
        ),
    }
}

fn threshold_notice(
    ui: &mut Ui<'_>,
    metric: ResourceThresholdsMetric,
    field: &str,
    text: &str,
    warning: Option<(&str, u64)>,
) -> Option<u64> {
    let maximum = metric.maximum();
    let value = text.parse().ok().filter(|n| (1..=maximum).contains(n));
    let problem = match (warning, value) {
        (_, None) => Some(t!(
            "resource_thresholds.threshold_range",
            field = field,
            maximum = maximum,
        )),
        (Some((label, warning)), Some(critical)) if !metric.thresholds_valid(warning, critical) => {
            Some(t!(
                "resource_thresholds.critical_above_warning",
                critical = field,
                warning = t!(label),
            ))
        }
        _ => None,
    };
    if let Some(problem) = problem {
        ui.alert(problem).danger();
    }
    value
}

fn threshold_summary(metric: ResourceThresholdsMetric, (warning, critical): (u64, u64)) -> String {
    let unit = metric.unit();
    if metric == ResourceThresholdsMetric::MemoryMb {
        format!("{warning} / {critical} {unit}")
    } else {
        format!("{warning}{unit} / {critical}{unit}")
    }
}

fn threshold_popover(
    ui: &mut Ui<'_>,
    trigger: &cpui::Response,
    resource: Resource,
    metric: ResourceThresholdsMetric,
    pair: (u64, u64),
) -> Option<(u64, u64)> {
    ui.popover(trigger)
        .align(Align::End)
        .w(300)
        .children(|ui| {
            let mut fields = ui.local("thresholds", || ThresholdFields::new(pair));
            let (warning, critical) = threshold_labels(resource);
            let range = 1..=metric.maximum();
            let unit = metric.unit();
            let mut warning_value = None;
            for (key, text) in [
                (warning, &mut fields.warning),
                (critical, &mut fields.critical),
            ] {
                let field = t!(key);
                let label = format!("{field} ({unit})");
                setting_row(ui, &label, None, |ui| {
                    restrict_unsigned(ui, text, &range, |ui, text| {
                        ui.text_input(text).w(90).aria_label(&label).response()
                    });
                });
                warning_value = threshold_notice(
                    ui,
                    metric,
                    &field,
                    text,
                    warning_value.map(|n| (warning, n)),
                );
            }
            let valid = fields.pair(metric);
            ui.local_mut("thresholds", ThresholdFields::default, |stored| {
                *stored = fields
            });
            let (cancel, done) = ui.row().w_fill().gap(8).justify_end().children(|ui| {
                let cancel = ui.button(t!("common.cancel")).clicked();
                let done = ui
                    .button(t!("common.done"))
                    .primary()
                    .disabled(valid.is_none())
                    .clicked();
                (cancel, done)
            });
            if cancel || done {
                ui.close_popover();
            }
            if done {
                valid
            } else {
                None
            }
        })
        .flatten()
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

#[cfg(test)]
mod tests {
    use cpui::{
        accesskit::{Action as AccessibleAction, ActionData, ActionRequest, Role, TreeId},
        App, Context, Key, Offscreen, Theme,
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
    fn threshold_cells_stage_valid_pairs_and_discard_unconfirmed_edits() {
        struct RulesPage(Editor, SettingsEditor);

        impl App for RulesPage {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                self.0.view(ui, Tab::Rules, &mut self.1);
            }
        }

        let other_path = r"C:\Apps\other.exe";
        let selected_path = r"C:\Apps\selected.exe";
        let mut selected = ResourceThresholdsRule::new(selected_path.into());
        selected.memory.enabled = true;
        selected.memory_unit = ResourceThresholdsMemoryUnit::Megabytes;
        selected.memory.warning.threshold = 1_000;
        selected.memory.critical.threshold = 2_000;
        selected.memory.warning.action = Action::TrimMemory;
        let mut settings = crate::config::Settings::default();
        settings.resource_thresholds.rules = vec![
            ResourceThresholdsRule::new(other_path.into()),
            selected.clone(),
        ];
        let mut page = RulesPage(Editor::default(), SettingsEditor::with_settings(settings));
        let mut theme = Theme::dark();
        theme.motion = 0.0;
        let mut context = Context::new(theme);
        let mut surface = Offscreen::new(800.0, 700.0, 1.0).expect("rules page surface");
        let done = t!("common.done");
        let cancel = t!("common.cancel");
        let search = t!("common.search_rules");
        let cpu = t!("resource_thresholds.cpu_tab");
        let memory = t!("resource_thresholds.memory_tab");
        let warning = t!("resource_thresholds.cpu_warning");
        let critical = t!("resource_thresholds.cpu_critical");
        let warning_cpu = format!("{warning} (%)");
        let critical_cpu = format!("{critical} (%)");
        let warning_memory = format!("{} (MB)", t!("resource_thresholds.memory_warning"));
        let critical_memory = format!("{} (MB)", t!("resource_thresholds.memory_critical"));
        let cpu_cell = format!("{cpu} · {selected_path} · 70% / 90%");
        let memory_cell = format!("{memory} · {selected_path} · 1000 / 2000 MB");
        let memory_off = format!("{memory} · {other_path} · {}", t!("common.off"));
        let has_node = |context: &Context, role, label: &str| {
            context
                .accessibility()
                .nodes
                .iter()
                .any(|(_, node)| node.role() == role && node.label() == Some(label))
        };
        let check_value = |context: &Context, label: &str, value: &str| {
            assert!(context.accessibility().nodes.iter().any(|(_, node)| {
                node.role() == Role::TextInput
                    && node.label() == Some(label)
                    && node.value() == Some(value)
            }));
        };
        context.frame(&mut surface, &mut page);
        invoke(&mut context, Role::TextInput, &search, Some("selected"));
        context.frame(&mut surface, &mut page);
        invoke(&mut context, Role::Button, &cpu_cell, None);
        context.frame(&mut surface, &mut page);
        check_value(&context, &warning_cpu, "70");
        check_value(&context, &critical_cpu, "90");
        invoke(&mut context, Role::TextInput, &warning_cpu, Some("95"));
        context.frame(&mut surface, &mut page);
        assert!(context.accessibility().nodes.iter().any(|(_, node)| {
            node.role() == Role::Button && node.label() == Some(&done) && node.is_disabled()
        }));
        assert!(!page.1.has_unsaved_changes());

        invoke(&mut context, Role::TextInput, &warning_cpu, Some("60"));
        context.frame(&mut surface, &mut page);
        invoke(&mut context, Role::Button, &done, None);
        context.frame(&mut surface, &mut page);
        assert!(page.1.has_unsaved_changes());
        assert_eq!(
            page.1.global().resource_thresholds.rules[0]
                .cpu
                .warning
                .threshold,
            70
        );
        assert_eq!(
            page.1.global().resource_thresholds.rules[1]
                .cpu
                .warning
                .threshold,
            60
        );
        assert_eq!(page.1.persisted().resource_thresholds.rules[1], selected);
        assert!(!has_node(&context, Role::TextInput, &warning_cpu));

        invoke(&mut context, Role::Button, &memory_cell, None);
        context.frame(&mut surface, &mut page);
        check_value(&context, &warning_memory, "1000");
        check_value(&context, &critical_memory, "2000");
        invoke(
            &mut context,
            Role::TextInput,
            &critical_memory,
            Some("3000"),
        );
        context.frame(&mut surface, &mut page);
        check_value(&context, &critical_memory, "3000");
        context.input.push_key(Key::Escape);
        context.frame(&mut surface, &mut page);
        assert!(!has_node(&context, Role::TextInput, &critical_memory));
        assert_eq!(
            page.1.global().resource_thresholds.rules[1].memory,
            selected.memory
        );

        invoke(&mut context, Role::Button, &memory_cell, None);
        context.frame(&mut surface, &mut page);
        check_value(&context, &critical_memory, "2000");
        invoke(&mut context, Role::Button, &cancel, None);
        context.frame(&mut surface, &mut page);
        assert!(!has_node(&context, Role::TextInput, &critical_memory));

        invoke(&mut context, Role::Button, &memory_cell, None);
        context.frame(&mut surface, &mut page);
        invoke(
            &mut context,
            Role::TextInput,
            &critical_memory,
            Some("2500"),
        );
        context.frame(&mut surface, &mut page);
        page.1.cancel();
        page.0.reset_drafts();
        context.frame(&mut surface, &mut page);
        assert!(!has_node(&context, Role::TextInput, &critical_memory));
        assert!(!page.1.has_unsaved_changes());

        invoke(&mut context, Role::Button, &memory_cell, None);
        context.frame(&mut surface, &mut page);
        check_value(&context, &critical_memory, "2000");
        invoke(&mut context, Role::Button, &t!("common.edit"), None);
        context.frame(&mut surface, &mut page);
        context.frame(&mut surface, &mut page);
        assert!(page.0.draft.is_some());
        assert!(!has_node(&context, Role::TextInput, &critical_memory));
        invoke(&mut context, Role::Button, &cancel, None);
        context.frame(&mut surface, &mut page);
        context.frame(&mut surface, &mut page);
        assert!(!has_node(&context, Role::TextInput, &critical_memory));

        invoke(&mut context, Role::TextInput, &search, Some(""));
        context.frame(&mut surface, &mut page);
        invoke(&mut context, Role::Button, &memory_off, None);
        context.frame(&mut surface, &mut page);
        let rule = page.0.draft.as_ref().expect("full rule editor opens");
        assert!(rule.tab == RuleTab::Monitor(Resource::Memory));
        assert!(!rule.rule.memory.enabled);
    }

    #[test]
    fn adding_a_rule_stages_it_only_after_confirming_monitor_details() {
        #[derive(Default)]
        struct RulesPage {
            editor: Editor,
            settings: ResourceThresholdsSettings,
        }

        impl App for RulesPage {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                self.editor.rules(ui, &mut self.settings);
            }
        }

        let mut app = RulesPage::default();
        let mut theme = Theme::dark();
        theme.motion = 0.0;
        let mut context = Context::new(theme);
        let mut surface = Offscreen::new(800.0, 700.0, 1.0).expect("rules page surface");
        let path = r"C:\Apps\sample.exe";
        let assert_rules_view = |context: &Context, empty: bool| {
            let tree = context.accessibility();
            assert!(tree.nodes.iter().any(|(_, node)| {
                node.role() == Role::ColumnHeader
                    && node.label() == Some(&*t!("resource_thresholds.cpu_tab"))
            }));
            assert!(tree.nodes.iter().any(|(_, node)| {
                node.role() == Role::TextInput
                    && node.label() == Some(&*t!("common.search_rules"))
                    && node.is_disabled() == empty
            }));
        };
        let has_control = |context: &Context, role, title: &str| {
            context
                .accessibility()
                .nodes
                .iter()
                .any(|(_, node)| node.role() == role && node.label() == Some(title))
        };
        let add = t!("common.add_rule");
        let preview = t!("common.preview_matches");
        context.frame(&mut surface, &mut app);
        assert_rules_view(&context, true);

        for (action, staged) in [("common.cancel", false), ("common.add_rule", true)] {
            invoke(&mut context, Role::Button, &add, None);
            context.frame(&mut surface, &mut app);
            assert!(has_control(&context, Role::Dialog, &add));
            invoke(
                &mut context,
                Role::TextInput,
                &t!("common.search_running_apps"),
                Some(path),
            );
            context.frame(&mut surface, &mut app);
            invoke(&mut context, Role::Button, &t!("common.continue"), None);
            context.frame(&mut surface, &mut app);

            assert!(app.settings.rules.is_empty());
            assert!(has_control(&context, Role::Dialog, &add));
            assert!(has_control(
                &context,
                Role::Tab,
                &t!("resource_thresholds.cpu_tab")
            ));
            assert!(has_control(
                &context,
                Role::Tab,
                &t!("resource_thresholds.memory_tab")
            ));
            assert!(!has_control(&context, Role::Tab, &preview));
            assert_eq!(
                app.editor
                    .draft
                    .as_ref()
                    .and_then(|draft| draft.rule.selector.exact_path()),
                Some(path)
            );

            invoke(&mut context, Role::Button, &t!(action), None);
            context.frame(&mut surface, &mut app);
            context.frame(&mut surface, &mut app);
            assert!(app.editor.draft.is_none());
            assert_eq!(app.settings.rules.len(), usize::from(staged));
            assert_rules_view(&context, app.settings.rules.is_empty());
        }

        invoke(&mut context, Role::Button, &t!("common.edit"), None);
        context.frame(&mut surface, &mut app);
        assert!(has_control(&context, Role::Dialog, &t!("common.edit_rule")));
        assert!(has_control(&context, Role::Tab, &preview));
        invoke(&mut context, Role::Button, &t!("common.save"), None);
        context.frame(&mut surface, &mut app);
        assert!(app.editor.draft.is_none());
        assert_eq!(app.settings.rules.len(), 1);
    }

    #[test]
    fn switching_rule_tabs_keeps_the_dialog_and_footer_in_place() {
        const CHILD: &str = "WINDERUST_TEST_THRESHOLD_TILES_ZH";
        let traditional_chinese = std::env::var_os(CHILD).is_some();
        if traditional_chinese {
            rust_i18n::set_locale("zh-TW");
        }
        let bounds = |context: &Context, role, label| {
            context
                .accessibility()
                .nodes
                .into_iter()
                .find(|(_, node)| node.role() == role && node.label() == Some(label))
                .and_then(|(_, node)| node.bounds())
                .expect("visible rule dialog control")
        };
        let title = t!("common.edit_rule");
        let save = t!("common.save");
        let cpu = t!("resource_thresholds.cpu_tab");
        let memory = t!("resource_thresholds.memory_tab");
        let preview = t!("common.preview_matches");
        let critical_action = t!("resource_thresholds.critical_action");
        for (width, height, mut theme) in [
            (560.0, 470.0, Theme::light()),
            (800.0, 700.0, Theme::dark()),
        ] {
            theme.motion = 0.0;
            let mut surface = Offscreen::new(width, height, 1.0).expect("rule dialog surface");
            let mut context = Context::new(theme);
            if traditional_chinese {
                context.set_locale(cpui::Locale::zh_tw());
            }
            let rule = ResourceThresholdsRule::new(r"C:\Apps\sample.exe".into());
            let mut fixture = RuleDialog(RuleDraft::new(Some(0), rule));
            context.frame(&mut surface, &mut fixture);

            let dialog = bounds(&context, Role::Dialog, &title);
            let footer = bounds(&context, Role::Button, &save);
            assert!(dialog.y0 >= 16.0 && footer.y1 <= f64::from(height) - 16.0);
            for (tab, expected) in [
                (&memory, RuleTab::Monitor(Resource::Memory)),
                (&preview, RuleTab::Preview),
                (&cpu, RuleTab::Monitor(Resource::Cpu)),
            ] {
                invoke(&mut context, Role::Tab, tab, None);
                context.frame(&mut surface, &mut fixture);
                assert!(fixture.0.tab == expected);
                assert_eq!(bounds(&context, Role::Dialog, &title), dialog, "{tab}");
                assert_eq!(bounds(&context, Role::Button, &save), footer, "{tab}");
                if expected == RuleTab::Monitor(Resource::Memory) {
                    context.input.pointer =
                        Some((dialog.x0 as f32 + 40.0, footer.y0 as f32 - 48.0));
                    context.input.scroll = 500.0;
                    context.frame(&mut surface, &mut fixture);
                    let action = bounds(&context, Role::ComboBox, &critical_action);
                    assert!(action.y0 >= dialog.y0 && action.y1 < footer.y0);
                    assert_eq!(bounds(&context, Role::Button, &save), footer);
                }
            }
        }
        if !traditional_chinese {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "ui::watchdog::resource_thresholds::tests::switching_rule_tabs_keeps_the_dialog_and_footer_in_place",
                ])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }

    #[test]
    fn rule_validation_reports_only_the_affected_thresholds() {
        let mut rule = ResourceThresholdsRule::new(r"C:\Apps\sample.exe".into());
        rule.memory.enabled = true;
        let mut fixture = RuleDialog(RuleDraft::new(Some(0), rule));
        let mut theme = Theme::dark();
        theme.motion = 0.0;
        let mut context = Context::new(theme);
        let mut surface = Offscreen::new(800.0, 700.0, 1.0).expect("rule dialog surface");
        let warning = t!("resource_thresholds.memory_warning");
        let critical = t!("resource_thresholds.memory_critical");
        let memory = t!("resource_thresholds.memory_tab");
        let memory_needs_attention = crate::ui::widgets::tab_label(&memory, true);
        let save = t!("common.save");
        let check = |context: &Context, expected: Option<&str>, disabled| {
            let tree = context.accessibility();
            let alerts: Vec<_> = tree
                .nodes
                .iter()
                .filter(|(_, node)| node.role() == Role::Alert)
                .filter_map(|(_, node)| node.value())
                .collect();
            assert_eq!(alerts, expected.into_iter().collect::<Vec<_>>());
            assert!(tree.nodes.iter().any(|(_, node)| {
                node.role() == Role::Button
                    && node.label() == Some(&save)
                    && node.is_disabled() == disabled
            }));
        };
        context.frame(&mut surface, &mut fixture);
        invoke(&mut context, Role::Tab, &memory, None);
        context.frame(&mut surface, &mut fixture);

        let warning_label = format!("{warning} (%)");
        invoke(&mut context, Role::TextInput, &warning_label, Some("95"));
        context.frame(&mut surface, &mut fixture);
        let order_error = t!(
            "resource_thresholds.critical_above_warning",
            critical = critical,
            warning = warning,
        );
        check(&context, Some(&order_error), true);

        invoke(
            &mut context,
            Role::Tab,
            &t!("resource_thresholds.cpu_tab"),
            None,
        );
        context.frame(&mut surface, &mut fixture);
        check(&context, None, true);
        let tab_bounds = context
            .accessibility()
            .nodes
            .into_iter()
            .find(|(_, node)| {
                node.role() == Role::Tab && node.label() == Some(&memory_needs_attention)
            })
            .and_then(|(_, node)| node.bounds())
            .expect("invalid Memory tab");
        let snapshot = surface.snapshot();
        assert!(
            (tab_bounds.y0.ceil() as usize..tab_bounds.y1.floor() as usize).any(|y| {
                (tab_bounds.x0.ceil() as usize..tab_bounds.x1.floor() as usize).any(|x| {
                    let pixel = snapshot.pixels[y * snapshot.width as usize + x];
                    let (red, green, blue) = ((pixel >> 16) & 255, (pixel >> 8) & 255, pixel & 255);
                    red > green + 50 && red > blue + 50
                })
            })
        );

        invoke(&mut context, Role::Tab, &memory_needs_attention, None);
        context.frame(&mut surface, &mut fixture);
        check(&context, Some(&order_error), true);

        invoke(&mut context, Role::TextInput, &warning_label, Some("101"));
        context.frame(&mut surface, &mut fixture);
        assert_eq!(fixture.0.fields[1].warning, "100");
        check(&context, Some(&order_error), true);

        invoke(&mut context, Role::TextInput, &warning_label, Some("0"));
        context.frame(&mut surface, &mut fixture);
        assert_eq!(fixture.0.validated().unwrap().memory.warning.threshold, 1);
        check(&context, None, false);

        invoke(&mut context, Role::TextInput, &warning_label, Some(""));
        context.frame(&mut surface, &mut fixture);
        check(
            &context,
            Some(&t!(
                "resource_thresholds.threshold_range",
                field = warning,
                maximum = 100
            )),
            true,
        );

        invoke(&mut context, Role::TextInput, &warning_label, Some("80"));
        context.frame(&mut surface, &mut fixture);
        check(&context, None, false);
        assert_eq!(fixture.0.validated().unwrap().memory.warning.threshold, 80);

        fixture.0.memory_unit = ResourceThresholdsMemoryUnit::Megabytes;
        fixture.0.fields[1].warning = "1000".into();
        fixture.0.fields[1].critical = "2000".into();
        context.frame(&mut surface, &mut fixture);
        let critical_label = format!("{critical} (MB)");
        invoke(
            &mut context,
            Role::TextInput,
            &critical_label,
            Some("3000MB"),
        );
        context.frame(&mut surface, &mut fixture);
        assert_eq!(fixture.0.fields[1].critical, "2000");
        check(&context, None, false);
        invoke(
            &mut context,
            Role::TextInput,
            &critical_label,
            Some("1000001"),
        );
        context.frame(&mut surface, &mut fixture);
        assert_eq!(
            fixture.0.validated().unwrap().memory.critical.threshold,
            1_000_000
        );
        check(&context, None, false);

        fixture.0.memory_unit = ResourceThresholdsMemoryUnit::Percent;
        fixture.0.rule.cpu.enabled = false;
        fixture.0.rule.memory.enabled = false;
        context.frame(&mut surface, &mut fixture);
        check(
            &context,
            Some(&t!("resource_thresholds.monitor_required")),
            true,
        );
    }

    #[test]
    fn disabled_monitor_tiles_preserve_raw_drafts_and_require_a_valid_enabled_pair() {
        let rule = ResourceThresholdsRule::new("C:/Apps/sample.exe".into());
        let mut fixture = RuleDialog(RuleDraft::new(None, rule));
        fixture.0.tab = RuleTab::Monitor(Resource::Memory);
        assert!(!fixture.0.rule.memory.enabled);
        let mut surface = Offscreen::new(560.0, 650.0, 1.0).expect("rule dialog surface");
        let mut theme = Theme::dark();
        theme.motion = 0.0;
        let mut context = Context::new(theme);
        context.frame(&mut surface, &mut fixture);

        let monitor = t!("resource_thresholds.monitor_memory");
        let warning = format!("{} (%)", t!("resource_thresholds.memory_warning"));
        for field in [
            &warning,
            &format!("{} (%)", t!("resource_thresholds.memory_critical")),
        ] {
            assert!(context.accessibility().nodes.iter().any(|(_, node)| {
                node.role() == Role::TextInput && node.label() == Some(field) && !node.is_disabled()
            }));
        }

        invoke(&mut context, Role::TextInput, &warning, Some(""));
        context.frame(&mut surface, &mut fixture);
        assert!(fixture.0.validated().is_some());
        invoke(&mut context, Role::Switch, &monitor, None);
        context.frame(&mut surface, &mut fixture);
        assert!(fixture.0.rule.memory.enabled);
        assert!(fixture.0.fields[1].warning.is_empty());
        assert!(fixture.0.validated().is_none());

        invoke(&mut context, Role::TextInput, &warning, Some("35"));
        context.frame(&mut surface, &mut fixture);
        assert_eq!(fixture.0.validated().unwrap().memory.warning.threshold, 35);
    }
}
