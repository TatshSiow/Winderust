use cpui::Ui;
use rust_i18n::t;

use crate::{
    application::{
        priority_control::Tier,
        process_rules::{
            can_add_exact_process_candidate, new_by_focus_rule, new_by_running_app_rule,
            new_cpu_limiter_rule, selector_path_matches,
        },
        SettingsEditor,
    },
    config::{CpuAllocationRule, CpuAllocationSettings, PowerSourceProfile, Settings},
    cpu_allocation,
    cpu_topology::CpuTopology,
    foreground::process_list::normalize_path_slashes,
    power::{list_plans, PowerPlan},
};

use super::super::{
    cpu_pages::{all_processors, limiter_rule, processor_picker},
    job::Job,
    notifications,
    widgets::settings_heading,
};

#[derive(Default)]
pub(super) struct Controls {
    topology: Option<Result<CpuTopology, String>>,
    plans: Option<Result<Vec<PowerPlan>, String>>,
    plan_request: Job<Vec<PowerPlan>>,
}

impl Controls {
    pub(super) fn view(
        &mut self,
        ui: &mut Ui<'_>,
        settings: &mut SettingsEditor,
        path: &str,
        open: bool,
    ) {
        self.power(ui, settings, path, open);
        if open && self.topology.is_none() {
            let topology = cpu_allocation::processor_topology();
            if let Err(error) = &topology {
                notifications::error(ui, t!("cpu_allocation.topology_unavailable", error = error));
            }
            self.topology = Some(topology);
        }
        let topology = self
            .topology
            .as_ref()
            .and_then(|result| result.as_ref().ok());
        settings_heading(ui, &t!("nav.cpu_control"));
        for hard in [false, true] {
            ui.key(hard, |ui| {
                allocation_rule(ui, settings, path, hard, topology)
            });
        }
        cpu_time_rule(ui, settings, path, topology);
    }

    fn power(&mut self, ui: &mut Ui<'_>, settings: &mut SettingsEditor, path: &str, open: bool) {
        if let Some(result) = open.then(|| self.plan_request.take()).flatten() {
            if let Err(error) = &result {
                notifications::error(ui, error);
            }
            self.plans = Some(result);
        }
        settings_heading(ui, &t!("process_list.details_power"));
        let refresh = ui
            .button(t!("settings.refresh"))
            .disabled(self.plan_request.pending())
            .clicked();
        if open && (refresh || (self.plans.is_none() && !self.plan_request.pending())) {
            if let Err(error) = self.plan_request.start(ui, list_plans) {
                notifications::error(ui, &error);
                self.plans = Some(Err(error));
            }
        }
        let plans = match &self.plans {
            None => {
                ui.text(t!("common.loading")).muted();
                return;
            }
            Some(Err(_)) => {
                ui.text(t!("common.unavailable")).muted();
                return;
            }
            Some(Ok(plans)) => plans,
        };
        let choices: Vec<_> = std::iter::once((None, t!("common.none").into_owned()))
            .chain(
                plans
                    .iter()
                    .filter(|plan| !plan.managed_adaptive)
                    .map(|plan| (Some(plan.guid.clone()), plan.name.clone())),
            )
            .collect();
        ui.card().children(|ui| {
            macro_rules! plan_row {
                ($key:literal, $field:ident, $make:path, $can_set:expr) => {{
                    let index = settings
                        .$field
                        .rules
                        .iter()
                        .position(|rule| selector_path_matches(&rule.selector, path));
                    let mut value = index.and_then(|index| {
                        let rule = &settings.$field.rules[index];
                        rule.enabled.then(|| rule.power_plan_guid.clone()).flatten()
                    });
                    let label = t!($key);
                    ui.text(&label);
                    if ui
                        .select(&mut value, &choices)
                        .aria_label(&label)
                        .disabled(index.is_none() && !$can_set)
                        .changed()
                    {
                        let rules = &mut settings.$field.rules;
                        match (index, value) {
                            (Some(index), Some(guid)) => {
                                rules[index].enabled = true;
                                rules[index].power_plan_guid = Some(guid);
                            }
                            (None, Some(guid)) => rules.push($make(path, Some(guid))),
                            (Some(_), None) => {
                                rules.retain(|rule| !selector_path_matches(&rule.selector, path))
                            }
                            (None, None) => {}
                        }
                    }
                }};
            }
            let allowed = can_add_exact_process_candidate(
                path,
                |_| false,
                |name| settings.global().advanced.process_guard.excludes(name),
            );
            plan_row!("nav.by_focus", by_focus, new_by_focus_rule, allowed);
            plan_row!(
                "nav.by_running_app",
                by_running_app,
                new_by_running_app_rule,
                allowed
            );
        });
    }
}

pub(super) fn select_profile(ui: &mut Ui<'_>, settings: &mut SettingsEditor) {
    let choices = [
        (PowerSourceProfile::PluggedIn, t!("power_source.plugged_in")),
        (PowerSourceProfile::OnBattery, t!("power_source.on_battery")),
    ];
    let label = t!("power_source.editing_profile");
    let mut profile = settings.selected_power_source();
    ui.row().gap(8).items_center().children(|ui| {
        ui.text(&label);
        if ui
            .select(&mut profile, &choices)
            .aria_label(&label)
            .changed()
        {
            settings.select_power_source(profile);
        }
    });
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
    let matching = |rule: &CpuAllocationRule| selector_path_matches(&rule.selector, path);
    let index = allocation(settings, hard).rules.iter().position(matching);
    let blocked = allocation(settings, !hard).contains_rule_for(path)
        || settings.global().advanced.process_guard.excludes(path);
    let label = t!(if hard {
        "nav.processor_affinity_hard"
    } else {
        "nav.cpu_sets_soft"
    });
    ui.card().children(|ui| {
        let mut present = index.is_some();
        if ui
            .switch(&mut present, label)
            .disabled(index.is_none() && (blocked || topology.is_none()))
            .changed()
        {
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
                allocation_mut(settings, hard)
                    .rules
                    .retain(|rule| !matching(rule));
            }
            return;
        }
        let Some(index) = index else { return };
        let mut draft = allocation(settings, hard).rules[index].clone();
        ui.switch(&mut draft.enabled, t!("common.enabled"));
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
    let matching =
        |rule: &crate::config::CpuLimiterRule| selector_path_matches(&rule.selector, path);
    let index = settings.cpu_limiter.rules.iter().position(matching);
    ui.card().children(|ui| {
        let mut present = index.is_some();
        if ui
            .switch(&mut present, t!("nav.cpu_limiter"))
            .disabled(index.is_none() && settings.global().advanced.process_guard.excludes(path))
            .changed()
        {
            if present {
                settings.cpu_limiter.rules.push(new_cpu_limiter_rule(
                    normalize_path_slashes(path).into_owned().into(),
                ));
            } else {
                settings.cpu_limiter.rules.retain(|rule| !matching(rule));
            }
            return;
        }
        let Some(index) = index else { return };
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
