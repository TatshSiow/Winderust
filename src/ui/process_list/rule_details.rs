use crate::application::process_rules::executable_identity;
use std::path::Path;

use cpui::Ui;
use rust_i18n::t;

use crate::{
    application::{
        feature_status::power_plan::{PlanQuery, PowerProfileStatus},
        priority_control::{Kind, Tier},
        process_rules::{
            can_add_exact_process_candidate, new_by_focus_rule, new_by_running_app_rule,
            new_cpu_limiter_rule, new_process_exclusion_rule,
        },
        SettingsEditor,
    },
    config::{
        normalize_path_slashes, AdaptiveEngineExclusionRule, CpuAllocationRule,
        CpuAllocationSettings, EfficiencyModeRule, ExecutableIdentity, ExecutableSelector,
        ProcessRuleMode, Settings,
    },
    cpu_topology::CpuTopology,
    power::PowerPlan,
};

use super::{
    super::{
        cpu_pages::{all_processors, limiter_rule, processor_picker},
        job::Job,
        notifications,
        widgets::{
            dialog_footer, power_profile_control, setting_row, settings_card, settings_heading,
            table_settings_select_width, with_switch_theme,
        },
    },
    actions::{priority_label, PRIORITY_KINDS},
};

#[derive(Default)]
pub(super) struct Controls {
    priority_kind: Option<Kind>,
    topology: Option<Result<CpuTopology, String>>,
    plans: Option<Result<Vec<PowerPlan>, String>>,
    plan_request: Job<Vec<PowerPlan>>,
}

impl Controls {
    pub(super) fn priority(&mut self, ui: &mut Ui<'_>, settings: &mut SettingsEditor, path: &str) {
        let guarded = settings.global().advanced.process_guard.excludes(path);
        let choices = PRIORITY_KINDS.map(|kind| (kind, t!(priority_label(kind))));
        let mut kind = self.priority_kind.unwrap_or(Kind::Process);
        settings_card(ui).children(|ui| {
            let label = t!("process_list.priority_type");
            ui.column().w_fill().gap(4).children(|ui| {
                ui.text(&label).font_medium();
                ui.select(&mut kind, &choices).w_fill().aria_label(&label);
            });
            ui.separator();
            ui.key(kind as usize, |ui| {
                priority_rule(ui, settings, path, kind, guarded)
            });
        });
        self.priority_kind = Some(kind);
        efficiency_rule(ui, settings, path, guarded);
    }

    pub(super) fn cpu(
        &mut self,
        ui: &mut Ui<'_>,
        settings: &mut SettingsEditor,
        path: &str,
        open: bool,
    ) {
        adaptive_rule(ui, settings, path);
        if open && self.topology.is_none() {
            let topology = crate::application::cpu_placement_presets::processor_topology();
            if let Err(error) = &topology {
                notifications::error(ui, t!("cpu_allocation.topology_unavailable", error = error));
            }
            self.topology = Some(topology);
        }
        let topology = self
            .topology
            .as_ref()
            .and_then(|result| result.as_ref().ok());
        for hard in [false, true] {
            ui.key(hard, |ui| {
                allocation_rule(ui, settings, path, hard, topology)
            });
        }
        cpu_time_rule(ui, settings, path, topology);
    }

    pub(super) fn power(
        &mut self,
        ui: &mut Ui<'_>,
        settings: &mut SettingsEditor,
        path: &str,
        open: bool,
    ) {
        if let Some(result) = open.then(|| self.plan_request.take()).flatten() {
            if let Err(error) = &result {
                notifications::error(ui, error);
            }
            self.plans = Some(result);
        }
        let refresh = ui
            .row()
            .w_fill()
            .gap(8)
            .items_center()
            .justify_end()
            .children(|ui| {
                let status = match &self.plans {
                    None => Some("common.loading"),
                    _ if self.plan_request.pending() => Some("common.loading"),
                    Some(Err(_)) => Some("common.unavailable"),
                    _ => None,
                };
                if let Some(status) = status {
                    ui.text(t!(status)).w_fill().muted();
                }
                ui.button(t!("settings.refresh"))
                    .outline()
                    .disabled(self.plan_request.pending())
                    .clicked()
            });
        if open && (refresh || (self.plans.is_none() && !self.plan_request.pending())) {
            if let Err(error) = self
                .plan_request
                .start(ui, || PlanQuery::RuleChoices.read())
            {
                notifications::error(ui, &error);
                self.plans = Some(Err(error));
            }
        }
        let Some(Ok(plans)) = &self.plans else { return };
        let choices: Vec<_> = std::iter::once((None, t!("common.none").into_owned()))
            .chain(
                plans
                    .iter()
                    .map(|plan| (Some(plan.guid.clone()), plan.name.clone())),
            )
            .collect();
        settings_card(ui).children(|ui| {
            let mut first = true;
            edit_plan_rules(
                settings,
                path,
                &executable_identity(),
                |label, value, disabled| {
                    if !first {
                        ui.separator();
                    }
                    first = false;
                    ui.column().w_fill().gap(4).children(|ui| {
                        ui.text(label).font_medium();
                        ui.select(value, &choices)
                            .w_fill()
                            .aria_label(label)
                            .disabled(disabled)
                            .changed()
                    })
                },
            );
        });
    }
}

fn edit_plan_rules(
    settings: &mut SettingsEditor,
    path: &str,
    identity: &impl ExecutableIdentity,
    mut select: impl FnMut(&str, &mut Option<String>, bool) -> bool,
) {
    let can_add = can_add_exact_process_candidate(
        path,
        |_| false,
        |name| settings.global().advanced.process_guard.excludes(name),
    );
    macro_rules! plan_row {
        ($key:literal, $field:ident, $make:path) => {{
            let matches = ExecutableSelector::exact_indices(
                settings.$field.rules.iter().map(|rule| &rule.selector),
                Path::new(path),
                identity,
            );
            let indices = matches.as_deref().unwrap_or_default();
            let index = indices.first().copied();
            let mut value = index.and_then(|index| {
                let rule = &settings.$field.rules[index];
                rule.enabled.then(|| rule.power_plan_guid.clone()).flatten()
            });
            let disabled = matches.is_err() || (index.is_none() && !can_add);
            if select(&t!($key), &mut value, disabled) && !disabled {
                let rules = &mut settings.$field.rules;
                match (index, value) {
                    (Some(index), Some(guid)) => {
                        rules[index].enabled = true;
                        rules[index].power_plan_guid = Some(guid);
                    }
                    (None, Some(guid)) => rules.push($make(path, Some(guid))),
                    (Some(_), None) => remove_exact_rules(rules, indices),
                    (None, None) => {}
                }
            }
        }};
    }
    plan_row!("nav.by_focus", by_focus, new_by_focus_rule);
    plan_row!(
        "nav.by_running_app",
        by_running_app,
        new_by_running_app_rule
    );
}

pub(super) fn select_profile(ui: &mut Ui<'_>, settings: &mut SettingsEditor, disabled: bool) {
    let mut profile = settings.selected_power_source();
    setting_row(ui, &t!("power_source.editing_profile"), None, |ui| {
        ui.row().disabled(disabled).children(|ui| {
            power_profile_control(
                ui,
                &mut profile,
                true,
                [false; 2],
                PowerProfileStatus::read(),
            );
        });
    });
    if !disabled {
        settings.select_power_source(profile);
    }
}

fn remove_exact_rules<R>(rules: &mut Vec<R>, indices: &[usize]) {
    for &index in indices.iter().rev() {
        rules.remove(index);
    }
}

fn priority_rule(
    ui: &mut Ui<'_>,
    settings: &mut SettingsEditor,
    path: &str,
    kind: Kind,
    guarded: bool,
) {
    let matches = ExecutableSelector::exact_indices(
        kind.rules(settings).iter().map(|rule| &rule.selector),
        Path::new(path),
        &executable_identity(),
    );
    let indices = matches.as_deref().unwrap_or_default();
    let existing = indices.first().copied();
    let mut draft = existing.map_or_else(
        || new_process_exclusion_rule(path),
        |index| kind.rules(settings)[index].clone(),
    );
    let options: Vec<_> = kind
        .choices(settings.advanced.expose_all_priority_values)
        .into_iter()
        .map(|value| (value, value.to_string()))
        .collect();
    let mut changed = false;
    for tier in Tier::ALL {
        let mut value = kind.rule_value(&draft, tier);
        let label = t!(tier.label_key());
        if setting_row(ui, &label, None, |ui| {
            let width = table_settings_select_width(ui);
            ui.select(&mut value, &options)
                .w(width)
                .aria_label(&label)
                .disabled(matches.is_err() || (guarded && existing.is_none()))
                .changed()
        }) {
            value.set_rule(&mut draft, tier);
            changed = true;
        }
    }
    if changed {
        draft.enabled = true;
        let rules = kind.rules_mut(settings);
        if let Some(index) = existing {
            rules[index] = draft;
        } else {
            rules.push(draft);
        }
    }
    if dialog_footer(ui, |ui| {
        ui.button(t!("common.remove"))
            .outline()
            .disabled(existing.is_none())
            .clicked()
    }) {
        remove_exact_rules(kind.rules_mut(settings), indices);
    }
}

fn efficiency_rule(ui: &mut Ui<'_>, settings: &mut SettingsEditor, path: &str, guarded: bool) {
    let matches = ExecutableSelector::exact_indices(
        settings
            .efficiency_mode
            .custom_rules
            .iter()
            .map(|rule| &rule.selector),
        Path::new(path),
        &executable_identity(),
    );
    let indices = matches.as_deref().unwrap_or_default();
    let excludes = |rule: &EfficiencyModeRule| {
        [
            rule.focus_efficiency_mode,
            rule.visible_window_efficiency_mode,
            rule.background_efficiency_mode,
        ]
        .into_iter()
        .all(|mode| mode == ProcessRuleMode::Disabled)
    };
    let rules = &settings.efficiency_mode.custom_rules;
    let exact = indices
        .iter()
        .map(|&index| &rules[index])
        .find(|rule| rule.enabled);
    let inherited = || {
        ExecutableSelector::select_rule(rules, Path::new(path), &executable_identity(), |rule| {
            (rule.enabled && rule.selector.exact_path().is_none()).then_some(&rule.selector)
        })
    };
    let selection = exact.map_or_else(inherited, |rule| Ok(Some(rule)));
    let mut enabled = matches.is_ok() && selection.is_ok_and(|rule| !rule.is_some_and(excludes));
    let changed = settings_card(ui).children(|ui| {
        rule_switch(
            ui,
            &t!("nav.efficiency_mode"),
            &mut enabled,
            matches.is_err() || selection.is_err() || (guarded && indices.is_empty()),
        )
    });
    if changed {
        let covered_by_exclusion = if enabled {
            let Ok(remaining) = (if exact.is_some() {
                inherited()
            } else {
                selection
            }) else {
                return;
            };
            remaining.is_some_and(excludes)
        } else {
            false
        };
        let rules = &mut settings.efficiency_mode.custom_rules;
        remove_exact_rules(rules, indices);
        if !enabled || covered_by_exclusion {
            let mode = if enabled {
                ProcessRuleMode::Default
            } else {
                ProcessRuleMode::Disabled
            };
            rules.push(EfficiencyModeRule {
                selector: path.into(),
                enabled: true,
                focus_efficiency_mode: mode,
                visible_window_efficiency_mode: mode,
                background_efficiency_mode: mode,
            });
        }
    }
}

fn adaptive_rule(ui: &mut Ui<'_>, settings: &mut SettingsEditor, path: &str) {
    let excluded_by_name = Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            settings
                .adaptive_engine_process
                .excludes_executable_name(name, &executable_identity())
        });
    let matches = ExecutableSelector::exact_indices(
        settings
            .adaptive_engine_process
            .custom_rules
            .iter()
            .map(|rule| &rule.selector),
        Path::new(path),
        &executable_identity(),
    );
    let indices = matches.as_deref().unwrap_or_default();
    let mut enabled = matches.is_ok()
        && !excluded_by_name
        && !indices
            .iter()
            .any(|&index| settings.adaptive_engine_process.custom_rules[index].enabled);
    let changed = settings_card(ui).children(|ui| {
        rule_switch(
            ui,
            &t!("nav.adaptive_engine"),
            &mut enabled,
            matches.is_err() || excluded_by_name,
        )
    });
    if changed {
        let rules = &mut settings.adaptive_engine_process.custom_rules;
        remove_exact_rules(rules, indices);
        if !enabled {
            rules.push(AdaptiveEngineExclusionRule::exact_path(path));
        }
    }
}

fn rule_switch(ui: &mut Ui<'_>, label: &str, value: &mut bool, disabled: bool) -> bool {
    setting_row(ui, label, None, |ui| {
        with_switch_theme(ui, |ui| {
            ui.switch(value, "")
                .aria_label(label)
                .disabled(disabled)
                .changed()
        })
    })
}

fn allocation(settings: &Settings, hard: bool) -> &CpuAllocationSettings {
    if hard {
        &settings.processor_affinity_hard
    } else {
        &settings.cpu_sets_soft
    }
}

fn allocation_mut(settings: &mut Settings, hard: bool) -> &mut CpuAllocationSettings {
    if hard {
        &mut settings.processor_affinity_hard
    } else {
        &mut settings.cpu_sets_soft
    }
}

fn allocation_rule(
    ui: &mut Ui<'_>,
    settings: &mut SettingsEditor,
    path: &str,
    hard: bool,
    topology: Option<&CpuTopology>,
) {
    let matches = ExecutableSelector::exact_indices(
        allocation(settings, hard)
            .rules
            .iter()
            .map(|rule| &rule.selector),
        Path::new(path),
        &executable_identity(),
    );
    let indices = matches.as_deref().unwrap_or_default();
    let index = indices.first().copied();
    let blocked = allocation(settings, !hard).contains_rule_for(path, &executable_identity())
        || settings.global().advanced.process_guard.excludes(path);
    let label = t!(if hard {
        "nav.processor_affinity_hard"
    } else {
        "nav.cpu_sets_soft"
    });
    settings_card(ui).children(|ui| {
        let mut present = index.is_some();
        if rule_switch(
            ui,
            &label,
            &mut present,
            matches.is_err() || (index.is_none() && (blocked || topology.is_none())),
        ) {
            if present {
                if let Some(selection) =
                    topology.and_then(|topology| all_processors(topology, hard))
                {
                    allocation_mut(settings, hard)
                        .rules
                        .push(CpuAllocationRule {
                            enabled: true,
                            selector: normalize_path_slashes(path).into_owned().into(),
                            focus_selection: selection.clone(),
                            visible_window_selection: selection.clone(),
                            background_selection: selection,
                        });
                }
            } else {
                remove_exact_rules(&mut allocation_mut(settings, hard).rules, indices);
            }
            return;
        }
        let Some(index) = index else { return };
        let mut draft = allocation(settings, hard).rules[index].clone();
        ui.separator();
        rule_switch(ui, &t!("common.enabled"), &mut draft.enabled, false);
        for (tier, selection) in Tier::ALL.into_iter().zip([
            &mut draft.focus_selection,
            &mut draft.visible_window_selection,
            &mut draft.background_selection,
        ]) {
            ui.key(tier as usize, |ui| {
                settings_heading(ui, &t!(tier.label_key()));
                processor_picker(
                    ui,
                    selection,
                    topology,
                    hard,
                    &settings.global().cpu_allocation_presets,
                );
            });
        }
        if draft != allocation(settings, hard).rules[index] {
            allocation_mut(settings, hard).rules[index] = draft;
        }
    });
}

fn cpu_time_rule(
    ui: &mut Ui<'_>,
    settings: &mut SettingsEditor,
    path: &str,
    topology: Option<&CpuTopology>,
) {
    let matches = ExecutableSelector::exact_indices(
        settings.cpu_limiter.rules.iter().map(|rule| &rule.selector),
        Path::new(path),
        &executable_identity(),
    );
    let indices = matches.as_deref().unwrap_or_default();
    let index = indices.first().copied();
    settings_card(ui).children(|ui| {
        let mut present = index.is_some();
        let blocked = settings.global().advanced.process_guard.excludes(path);
        if rule_switch(
            ui,
            &t!("nav.cpu_limiter"),
            &mut present,
            matches.is_err() || (index.is_none() && blocked),
        ) {
            if present {
                settings.cpu_limiter.rules.push(new_cpu_limiter_rule(
                    normalize_path_slashes(path).into_owned().into(),
                ));
            } else {
                remove_exact_rules(&mut settings.cpu_limiter.rules, indices);
            }
            return;
        }
        let Some(index) = index else { return };
        ui.separator();
        let mut draft = settings.cpu_limiter.rules[index].clone();
        if limiter_rule(
            ui,
            &mut draft,
            topology,
            &settings.global().cpu_allocation_presets,
        ) {
            settings.cpu_limiter.rules[index] = draft;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::TestIdentity;

    #[test]
    fn uncertain_power_plan_edits_wait_for_all_exact_paths_including_disabled_rules() {
        const TARGET: &str = r"C:\Apps\worker.exe";
        const OTHER: &str = r"C:\Other\worker.exe";
        struct UnverifiedOther;
        impl ExecutableIdentity for UnverifiedOther {
            fn try_same_name(&self, _: &str, _: &str) -> Option<bool> {
                panic!("the editor only compares exact paths")
            }

            fn try_same_path(&self, left: &Path, right: &Path) -> Option<bool> {
                (left == right).then_some(true)
            }
        }

        let mut initial = Settings::default();
        initial.by_focus.rules = vec![
            new_by_focus_rule(TARGET, Some("original".into())),
            new_by_focus_rule(OTHER, None),
        ];
        initial.by_focus.rules[1].enabled = false;
        initial.by_running_app.rules = vec![new_by_running_app_rule(OTHER, None)];
        initial.by_running_app.rules[0].enabled = false;
        let mut editor = SettingsEditor::with_settings(initial.clone());

        // A pending UI event must not replace, append or remove a rule while comparison fails.
        for requested in [Some("replacement".to_owned()), None] {
            let mut rows = 0;
            edit_plan_rules(
                &mut editor,
                TARGET,
                &UnverifiedOther,
                |_, value, disabled| {
                    rows += 1;
                    assert!(disabled);
                    *value = requested.clone();
                    true
                },
            );
            assert_eq!(rows, 2);
            assert_eq!(editor.by_focus, initial.by_focus);
            assert_eq!(editor.by_running_app, initial.by_running_app);
        }

        edit_plan_rules(&mut editor, TARGET, &TestIdentity, |_, value, disabled| {
            assert!(!disabled);
            *value = Some("replacement".into());
            true
        });
        assert_eq!(editor.by_focus.rules.len(), 2);
        assert_eq!(editor.by_running_app.rules.len(), 2);
        assert_eq!(
            editor.by_focus.rules[0].configured_plan(),
            Some("replacement")
        );
        assert_eq!(
            editor.by_running_app.rules[1].configured_plan(),
            Some("replacement")
        );

        edit_plan_rules(&mut editor, TARGET, &TestIdentity, |_, value, disabled| {
            assert!(!disabled);
            *value = None;
            true
        });
        assert_eq!(editor.by_focus.rules, initial.by_focus.rules[1..]);
        assert_eq!(editor.by_running_app, initial.by_running_app);
    }
}
