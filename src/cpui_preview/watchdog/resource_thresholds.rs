use cpui::{Align, CursorIcon, IconName, Sizing, TableColumn, Ui};
use rust_i18n::t;

use crate::{
    application::SettingsEditor,
    config::{
        ResourceThresholdsAction as Action, ResourceThresholdsMemoryUnit, ResourceThresholdsMetric,
        ResourceThresholdsResource as Resource, ResourceThresholdsRule,
        ResourceThresholdsSelector as Selector, ResourceThresholdsSettings,
        RESOURCE_THRESHOLDS_DURATION_RANGE,
    },
    cpui_preview::{editor_tabs_with_errors, inputs::restrict_unsigned, table::rule_target},
};

use super::{
    commit_rule, enable_card, path_field::MatchPreview, remove_rule, rule_actions,
    rule_editor_buttons, rule_enabled, rule_notify, rule_table, rule_toolbar, setting_row,
    settings_card, settings_section, slider_stepper, NumberFields, PathField, Tab,
};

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
    expanded: [bool; 2],
    memory_unit: ResourceThresholdsMemoryUnit,
    alternate_memory: ThresholdFields,
    preview: MatchPreview,
}

#[derive(Default)]
struct ThresholdFields {
    warning: String,
    critical: String,
}

impl ThresholdFields {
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
}

impl Editor {
    pub(super) fn reset_drafts(&mut self) {
        self.path = PathField::default();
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
            TableColumn::new(&enable).w(64).align(Align::Center),
            TableColumn::new(&notify).w(64).align(Align::Center),
            TableColumn::new(&app),
            TableColumn::new(&cpu).w(90),
            TableColumn::new(&memory).w(120),
            TableColumn::new(&actions).w(88).align(Align::Center),
        ];
        let mut edit_rule = None;
        rule_table(ui, &columns, rows, 680, 50, |row, index| {
            let rule = &mut draft.rules[index];
            row.cell(|ui| rule_enabled(ui, &mut rule.enabled));
            row.cell(|ui| rule_notify(ui, &mut rule.notify));
            row.cell(|ui| rule_target(ui, &rule.selector));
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
        remove_rule(&mut draft.rules, remove);

        let new_rule = self
            .path
            .add_rule_dialog(
                ui,
                add,
                Some("resource_thresholds.add_rule"),
                None,
                |selector| {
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
                },
            )
            .map(ResourceThresholdsRule::with_selector);
        if let Some(rule) = new_rule {
            self.draft = Some(RuleDraft::new(None, rule));
            ui.open_dialog(DIALOG);
        }

        if let Some(editor) = &mut self.draft {
            if let Some(rule) = editor.view(ui) {
                commit_rule(&mut draft.rules, editor.index, rule);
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

    fn view(&mut self, ui: &mut Ui<'_>) -> Option<ResourceThresholdsRule> {
        let editing = self.index.is_some();
        let title = t!(if editing {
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
        let tabs = if editing { &tabs[..] } else { &tabs[..2] };
        // Leave room for the title, target, tabs, and footer at the minimum window height.
        let body_height = (ui.window_size().1 - 248.0).clamp(100.0, 400.0);
        let mut saved = None;
        ui.dialog(DIALOG).title(title).children(|ui| {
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
                        .children(|ui| match self.tab {
                            RuleTab::Monitor(resource) => {
                                self.preview = MatchPreview::default();
                                self.monitor(ui, resource);
                            }
                            RuleTab::Preview => self.preview.view(ui, &self.rule.selector, 200.0),
                        });
                });
                if !self.rule.cpu.enabled && !self.rule.memory.enabled {
                    ui.alert(t!("resource_thresholds.monitor_required"))
                        .danger();
                }
            });
            if Resource::ALL.map(|resource| self.monitor_invalid(resource)) != invalid {
                ui.request_repaint();
            }
            let validated = self.validated();
            if rule_editor_buttons(ui, DIALOG, validated.is_some(), editing) {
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
                ui.separator();
                let field = t!(threshold);
                let label = format!("{field} ({unit})");
                ui.column().w_fill().gap(4).children(|ui| {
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
                    if !requires_values {
                        return;
                    }
                    let value = text.parse().ok().filter(|n| range.contains(n));
                    let problem = match (warning_value, value) {
                        (_, None) => Some(t!(
                            "resource_thresholds.threshold_range",
                            field = field,
                            maximum = range.end(),
                        )),
                        (Some(warning_value), Some(critical_value))
                            if !metric.thresholds_valid(warning_value, critical_value) =>
                        {
                            Some(t!(
                                "resource_thresholds.critical_above_warning",
                                critical = field,
                                warning = t!(warning),
                            ))
                        }
                        _ => None,
                    };
                    if threshold == warning {
                        warning_value = value;
                    }
                    if let Some(problem) = problem {
                        ui.alert(problem).danger();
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
                node.role() == Role::Label
                    && node.value() == Some(&*t!("resource_thresholds.cpu_tab"))
            }));
            assert!(tree.nodes.iter().any(|(_, node)| {
                node.role() == Role::TextInput
                    && node.label() == Some(&*t!("common.search_rules"))
                    && node.is_disabled() == empty
            }));
        };
        let has_tab = |context: &Context, title: &str| {
            context
                .accessibility()
                .nodes
                .iter()
                .any(|(_, node)| node.role() == Role::Tab && node.label() == Some(title))
        };
        let preview = t!("common.preview_matches");
        context.frame(&mut surface, &mut app);
        assert_rules_view(&context, true);

        for (action, staged) in [("common.cancel", false), ("common.add_rule", true)] {
            invoke(&mut context, Role::Button, &t!("common.add_rule"), None);
            context.frame(&mut surface, &mut app);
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
            assert!(has_tab(&context, &t!("resource_thresholds.cpu_tab")));
            assert!(has_tab(&context, &t!("resource_thresholds.memory_tab")));
            assert!(!has_tab(&context, &preview));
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
        assert!(has_tab(&context, &preview));
        invoke(&mut context, Role::Button, &t!("common.save"), None);
        context.frame(&mut surface, &mut app);
        assert!(app.editor.draft.is_none());
        assert_eq!(app.settings.rules.len(), 1);
    }

    #[test]
    fn switching_rule_tabs_keeps_the_dialog_and_footer_in_place() {
        let bounds = |context: &Context, role, label| {
            context
                .accessibility()
                .nodes
                .into_iter()
                .find(|(_, node)| node.role() == role && node.label() == Some(label))
                .and_then(|(_, node)| node.bounds())
                .expect("visible rule dialog control")
        };
        let title = t!("resource_thresholds.edit_rule");
        let save = t!("common.save");
        let cpu = t!("resource_thresholds.cpu_tab");
        let memory = t!("resource_thresholds.memory_tab");
        let preview = t!("common.preview_matches");
        for (width, height, mut theme) in [
            (560.0, 470.0, Theme::light()),
            (800.0, 700.0, Theme::dark()),
        ] {
            theme.motion = 0.0;
            let mut surface = Offscreen::new(width, height, 1.0).expect("rule dialog surface");
            let mut context = Context::new(theme);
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
            }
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
        let memory_needs_attention = crate::cpui_preview::tab_label(&memory, true);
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

        invoke(&mut context, Role::TextInput, &warning, Some(""));
        context.frame(&mut surface, &mut fixture);
        invoke(&mut context, Role::Button, &monitor, None);
        context.frame(&mut surface, &mut fixture);
        assert!(!fixture.0.expanded[1]);
        invoke(&mut context, Role::Switch, &monitor, None);
        context.frame(&mut surface, &mut fixture);
        assert!(fixture.0.expanded[1] && fixture.0.rule.memory.enabled);
        assert!(fixture.0.fields[1].warning.is_empty());
        assert!(fixture.0.validated().is_none());

        invoke(&mut context, Role::TextInput, &warning, Some("35"));
        context.frame(&mut surface, &mut fixture);
        assert_eq!(fixture.0.validated().unwrap().memory.warning.threshold, 35);
    }
}
