use cpui::{Align, TableColumn, Ui};
use rust_i18n::t;

use crate::{
    application::{process_rules::instance_balancing_status, SettingsEditor},
    config::{ExecutableSelector, InstanceBalancingRule},
    control::instance_limits::validate_path,
    runtime::automation::InstanceBalancingSnapshot,
};

use super::super::{
    rule_picker::PathField,
    table::{
        app_rule_table, rule_actions, rule_enabled, rule_toolbar, table_fill_width, TableSortKey,
    },
    widgets::{settings_heading, stateful_dialog, toggle_card},
};
use super::{modal_open, status_badge, Editor};

pub(super) const INSTANCE_EDIT: &str = "cpui-instance-balancing-rule";

impl Editor {
    pub(super) fn instance_balancing(
        &mut self,
        ui: &mut Ui<'_>,
        settings: &mut SettingsEditor,
        status: &InstanceBalancingSnapshot,
    ) {
        let master_enabled =
            settings.persisted().general.enabled && settings.persisted().instance_balancing.enabled;
        let mut enabled = settings.global().instance_balancing.enabled;
        toggle_card(
            ui,
            &mut enabled,
            &t!("instance_balancing.enable"),
            Some(&t!("instance_balancing.enable_help")),
        );
        if enabled != settings.global().instance_balancing.enabled {
            settings.edit_global(|settings| settings.instance_balancing.enabled = enabled);
        }
        let mut rules = settings.global().instance_balancing.rules.clone();
        settings_heading(ui, &t!("common.rules"));
        let (rows, add_rule) = rule_toolbar(ui, &rules, |query, rule| {
            query.matches(rule.selector.value())
        });
        let mut remove = None;
        let mut edit_rule = None;
        let [enable, state, app, actions] = [
            "common.enable",
            "common.status",
            "process_list.app_name",
            "common.actions",
        ]
        .map(|key| t!(key));
        let columns = [
            TableColumn::new(&enable)
                .sortable()
                .w(64)
                .align(Align::Center),
            TableColumn::new(&state).sortable().w(104),
            TableColumn::new(&app)
                .sortable()
                .w(table_fill_width(ui, 430.0, 114.0)),
            TableColumn::new(&actions).w(86).align(Align::Center),
        ];
        let rows = rows.sorted(ui, |index, column| {
            let rule = &rules[index];
            match column {
                0 => TableSortKey::number(rule.enabled),
                1 => TableSortKey::text(t!(instance_balancing_status(
                    master_enabled && rule.enabled,
                    status.rule_result(rule)
                ))),
                2 => TableSortKey::target(&rule.selector),
                _ => TableSortKey::Empty,
            }
        });
        app_rule_table(ui, &columns, rows, 50, |row, index, icons| {
            let rule = &mut rules[index];
            let result = status.rule_result(rule);
            let enabled = master_enabled && rule.enabled;
            let key = instance_balancing_status(enabled, result);
            let detail = result
                .filter(|_| enabled)
                .map_or_else(String::new, |(_, detail)| detail.message(&[]));
            row.cell(|ui| rule_enabled(ui, &mut rule.enabled));
            row.cell(|ui| status_badge(ui, key, &detail));
            row.cell(|ui| icons.target(ui, &rule.selector));
            let (edit, delete) = row.cell(rule_actions);
            if edit {
                let mut field = PathField::default();
                field.set_target(&rule.selector);
                edit_rule = Some((index, field));
            }
            if delete {
                remove = Some(index);
            }
        });
        if let Some(rule) = edit_rule {
            self.instance_edit = Some(rule);
            ui.open_dialog(INSTANCE_EDIT);
        }
        if let Some(index) = remove {
            rules.remove(index);
            self.instance_edit = None;
        }
        let guard = &settings.global().advanced.process_guard;
        if let Some(selector) = self
            .path
            .add_rule_dialog(ui, add_rule, false, guard, |target| {
                valid_balancing_target(&rules, target, None)
            })
        {
            rules.push(InstanceBalancingRule {
                enabled: true,
                selector,
            });
        }
        if let Some((index, input)) = &mut self.instance_edit {
            let (selector, finished) =
                stateful_dialog(ui, INSTANCE_EDIT, t!("common.edit_rule"), |ui, open| {
                    input.target_editor(ui, INSTANCE_EDIT, open, "common.save", guard, |target| {
                        valid_balancing_target(&rules, target, Some(*index))
                    })
                });
            if let (Some(rule), Some(Some(selector))) = (rules.get_mut(*index), selector) {
                rule.selector = selector;
            }
            if finished {
                self.instance_edit = None;
            }
        }
        self.editor_open = modal_open(ui);
        if rules != settings.global().instance_balancing.rules {
            settings.edit_global(|settings| settings.instance_balancing.rules = rules);
        }
    }
}

fn valid_balancing_target(
    rules: &[InstanceBalancingRule],
    target: &ExecutableSelector,
    editing: Option<usize>,
) -> bool {
    target
        .exact_path()
        .is_none_or(|path| validate_path(path).is_ok())
        && target.is_configured()
        && rules.iter().enumerate().all(|(index, rule)| {
            Some(index) == editing || matches!(rule.same_target(target), Ok(false))
        })
}
