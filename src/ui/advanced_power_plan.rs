use std::time::Duration;

use cpui::{Tone, Ui};
use rust_i18n::t;

use crate::{
    application::{
        feature_status::power_plan::PlanQuery,
        power_plan_tuning_editor::{
            self as tuning, fields, preset_label, scheduling_fields, show_setting_readback,
            tuning_plans, valid_name, ApplyOrigin, BoostChoice, Field, InvalidPercentages,
            PresetChoice, PresetTarget, SchedulingChoice, SchedulingField, Source, BUILT_INS,
            ENERGY_PREFERENCE_LABEL,
        },
        SettingsEditor,
    },
    config::PowerSourceProfile,
    power::{
        self, powercfg::EffectivePowerModeMonitor, AdvancedPowerPlanTuningValues,
        EffectivePowerMode, PowerPlan, PowerPlanPersonality, ProcessorBoostMode,
        ProcessorSchedulingPolicy,
    },
    runtime::automation::RuntimeStatusSnapshot,
};

use super::{
    inputs::{percentage_input, slider_stepper},
    job::{refresh_due, Job},
    notifications,
    table::{preset_table, PresetAction},
    widgets::{
        dialog_footer, preset_select, rule_editor_body_height, rule_editor_tabs, setting_row,
        settings_card, settings_heading, settings_section, stateful_dialog, TabLayout,
    },
};

const REVIEW: &str = "advanced-power-plan-review";
const PRESET: &str = "advanced-power-plan-preset";
const REFRESH_INTERVAL: Duration = Duration::from_secs(5);

pub(super) fn modal_open(ui: &Ui<'_>) -> bool {
    review_open(ui) || ui.is_dialog_open(PRESET)
}

pub(super) fn review_open(ui: &Ui<'_>) -> bool {
    ui.is_dialog_open(REVIEW)
}

struct ClosingReview {
    review: tuning::ApplyReview,
    activation_retry: bool,
}

struct ClosingPreset {
    preset: tuning::PresetEditor,
    duplicate_name: bool,
    can_save: bool,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Tab {
    #[default]
    Setup,
    Presets,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum PresetTab {
    #[default]
    Processor,
    Scheduling,
}

pub(super) struct Editor {
    report_unregister_error: fn(u32),
    pub(super) profile: PowerSourceProfile,
    tab: Tab,
    preset_tab: PresetTab,
    model: tuning::Editor,
    plans: Vec<PowerPlan>,
    pending_refresh: Job<(Vec<PowerPlan>, Option<tuning::PlanRefresh>)>,
    next_refresh: Option<Duration>,
    read_error: notifications::Observed,
    mode: Option<EffectivePowerModeMonitor>,
    closing_review: Option<ClosingReview>,
    closing_preset: Option<ClosingPreset>,
}

#[cfg(test)]
impl Default for Editor {
    fn default() -> Self {
        Self::new(|_| {})
    }
}

impl Editor {
    pub(super) fn new(report_unregister_error: fn(u32)) -> Self {
        Self {
            report_unregister_error,
            profile: PowerSourceProfile::default(),
            tab: Tab::default(),
            preset_tab: PresetTab::default(),
            model: tuning::Editor::default(),
            plans: Vec::new(),
            pending_refresh: Job::default(),
            next_refresh: None,
            read_error: notifications::Observed::default(),
            mode: None,
            closing_review: None,
            closing_preset: None,
        }
    }

    #[cfg(test)]
    pub(super) fn with_pending_fixture() -> Self {
        use crate::{
            application::AdvancedPowerPlanTuningService,
            power::{AdvancedPowerPlanTuningSourceValues, ProcessorPowerPreset},
        };

        let baseline = AdvancedPowerPlanTuningSourceValues::same(
            AdvancedPowerPlanTuningValues::for_preset(ProcessorPowerPreset::Balanced),
        );
        let (service, _) = AdvancedPowerPlanTuningService::fake(baseline.into());
        let mut model = tuning::Editor::with_service(service);
        let plans = vec![PowerPlan {
            guid: "saved-plan".into(),
            name: "Fixture plan".into(),
            active: true,
            managed_adaptive: false,
        }];
        model.refresh(&plans);
        model.edit_percentage(Source::Ac, Field::Maximum, "80".into());
        assert!(model.dirty);
        Self {
            model,
            plans,
            next_refresh: Some(REFRESH_INTERVAL),
            ..Self::default()
        }
    }

    pub(super) fn tabs(&mut self, ui: &mut Ui<'_>, layout: TabLayout) {
        super::widgets::editor_tabs(
            ui,
            &mut self.tab,
            &[
                (Tab::Setup, t!("common.setup")),
                (Tab::Presets, t!("common.presets")),
            ],
            layout,
        );
    }

    pub(super) fn presets_selected(&self) -> bool {
        self.tab == Tab::Presets
    }

    pub(super) fn view(&mut self, ui: &mut Ui<'_>, settings: &mut SettingsEditor) {
        let invalid = self.invalid_profiles();
        self.refresh(ui);
        if self.presets_selected() {
            self.presets(ui, settings);
        } else {
            self.setup(ui, settings);
        }
        if self.invalid_profiles() != invalid {
            ui.request_repaint();
        }
    }

    pub(super) fn invalid_profiles(&self) -> [bool; 2] {
        [Source::Ac, Source::Battery].map(|source| self.model.invalid_profile(source))
    }

    fn show_result(&mut self, ui: &mut Ui<'_>) {
        if self.model.review.is_some() {
            self.closing_review = None;
            ui.open_dialog(REVIEW);
        } else if self.model.preset.is_some() {
            self.preset_tab = PresetTab::default();
            self.closing_preset = None;
            ui.open_dialog(PRESET);
        } else {
            self.report_model_error(ui);
        }
    }

    pub(super) fn has_pending_changes(&self) -> bool {
        self.model.dirty || self.blocks_save()
    }

    pub(super) fn blocks_save(&self) -> bool {
        self.model.has_invalid_inputs() || self.model.has_pending_editor()
    }

    pub(super) fn review_save(&mut self, ui: &mut Ui<'_>) -> Result<bool, String> {
        if self.model.dirty {
            self.cancel_refresh();
        }
        self.model.review_apply(&self.plans, ApplyOrigin::Save)?;
        if self.model.review_origin() == Some(ApplyOrigin::Save) {
            self.closing_review = None;
            ui.open_dialog(REVIEW);
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub(super) fn preflight_save(&mut self) -> Result<(), String> {
        self.model
            .preflight_save(&self.plans)
            .then_some(())
            .ok_or_else(|| self.model.status().into_owned())
    }

    pub(super) fn apply_review(&mut self) -> Result<(), String> {
        self.cancel_refresh();
        self.model
            .confirm_apply(&self.plans)
            .then_some(())
            .ok_or_else(|| self.model.status().into_owned())
    }

    pub(super) fn cancel_review(&mut self, ui: &mut Ui<'_>) {
        if review_open(ui) {
            self.retain_review(ui);
            ui.close_dialog(REVIEW);
        }
        self.model.cancel_apply_review();
    }

    fn retain_review(&mut self, ui: &Ui<'_>) {
        if ui.theme().motion > 0.0 {
            if let Some(review) = &self.model.review {
                self.closing_review = Some(ClosingReview {
                    review: review.clone(),
                    activation_retry: self.model.is_activation_retry(review),
                });
            }
        }
    }

    pub(super) fn discard(&mut self, ui: &mut Ui<'_>) {
        if !self.has_pending_changes() {
            return;
        }
        self.cancel_refresh();
        self.model.discard_values(&self.plans);
        self.report_model_error(ui);
    }

    pub(super) fn cancel_refresh(&mut self) {
        // An older read can be stale even when Apply or Discard kept the same plan.
        if self.pending_refresh.pending() {
            self.pending_refresh = Job::default();
            self.next_refresh = Some(Duration::ZERO);
        }
    }

    fn refresh(&mut self, ui: &mut Ui<'_>) {
        // Keep the first read queued while an existing preset is open.
        if self.model.values.is_none() && self.model.preset_open() {
            return;
        }
        if let Some(result) = self.pending_refresh.take() {
            self.record_refresh(ui, result);
        }
        let deadline = *self.next_refresh.get_or_insert_with(|| {
            self.mode = EffectivePowerModeMonitor::new(self.report_unregister_error).ok();
            Duration::ZERO
        });
        if !refresh_due(ui, deadline) || self.pending_refresh.pending() {
            return;
        }
        let read = self
            .model
            .can_refresh_values()
            .then(|| self.model.plan_reader());
        if let Err(error) = self.pending_refresh.start(ui, move || {
            let plans = PlanQuery::All.read()?;
            let values = read.map(|read| read(&plans));
            Ok((plans, values))
        }) {
            self.record_refresh(ui, Err(error));
        }
        self.next_refresh = Some(ui.elapsed() + REFRESH_INTERVAL);
        ui.request_repaint_after(REFRESH_INTERVAL);
    }

    fn record_refresh(
        &mut self,
        ui: &mut Ui<'_>,
        result: Result<(Vec<PowerPlan>, Option<tuning::PlanRefresh>), String>,
    ) {
        let error = match result {
            Ok((plans, values)) => {
                self.plans = plans;
                if let Some(values) = values.filter(|_| self.model.can_refresh_values()) {
                    self.model.accept_refresh(values);
                    if self.model.write_verified() {
                        notifications::report(ui, &self.model.status(), Tone::Success);
                    }
                }
                let target = self.model.selected_plan(&self.plans);
                self.model
                    .status_is_error(target)
                    .then(|| self.model.status_for_plan(target).into_owned())
            }
            Err(error) => Some(error),
        };
        self.read_error
            .update(ui, "power-plan-tuning-read", error.as_deref(), Tone::Danger);
    }

    fn report_model_error(&self, ui: &mut Ui<'_>) {
        let target = self.model.selected_plan(&self.plans);
        if self.model.status_is_error(target) {
            notifications::error(ui, self.model.status_for_plan(target));
        }
    }

    fn target_plan(&self, ui: &mut Ui<'_>) -> (Option<String>, bool) {
        settings_section(ui, &t!("common.power_plan"), |ui| {
            settings_card(ui).children(|ui| {
                let target = self.model.selected_plan(&self.plans);
                let choices: Vec<_> = tuning_plans(&self.plans)
                    .map(|plan| (plan.guid.clone(), plan_label(plan)))
                    .collect();
                let mut guid = target.map_or_else(String::new, |plan| plan.guid.clone());
                let label = t!("processor_power.target_plan");
                let selection = setting_row(ui, &label, None, |ui| {
                    ui.select(&mut guid, &choices)
                        .w(216)
                        .aria_label(&label)
                        .disabled(self.has_pending_changes() || choices.is_empty())
                        .changed()
                        .then_some(guid)
                });
                let restore = self.model.can_restore(&self.plans)
                    && ui.row().w_fill().justify_end().children(|ui| {
                        ui.button(t!("processor_power.restore_previous"))
                            .outline()
                            .clicked()
                    });
                (selection, restore)
            })
        })
    }

    fn setup(&mut self, ui: &mut Ui<'_>, settings: &SettingsEditor) {
        if self.plans.is_empty() && self.pending_refresh.pending() {
            ui.text(t!("common.loading")).muted();
            return;
        }
        let (selection, restore) = self.target_plan(ui);
        if let (Some(values), Some(readback)) = (self.model.values, self.model.readback) {
            let options: Vec<_> = BUILT_INS
                .into_iter()
                .map(|preset| {
                    PresetChoice(
                        preset_label(preset),
                        AdvancedPowerPlanTuningValues::for_preset(preset),
                    )
                })
                .chain(
                    settings
                        .global()
                        .advanced_power_plan_tuning_presets
                        .iter()
                        .map(|preset| {
                            PresetChoice(preset.name.clone(), preset.values.normalized())
                        }),
                )
                .collect();
            let (source, values, readback, choice_label) = match self.profile {
                PowerSourceProfile::PluggedIn => (
                    Source::Ac,
                    values.ac,
                    readback.ac,
                    "processor_power.ac_preset",
                ),
                PowerSourceProfile::OnBattery => (
                    Source::Battery,
                    values.battery,
                    readback.battery,
                    "processor_power.battery_preset",
                ),
            };
            let mut percentage = None;
            let mut boost = None;
            let mut scheduling = None;
            let preset = ui.key(source.label(), |ui| {
                let preset = settings_card(ui).children(|ui| {
                    let selected = self.model.selected_preset(source, values, &options);
                    let choices: Vec<_> = options
                        .iter()
                        .map(|preset| (Some(preset.clone()), preset.0.as_str()))
                        .collect();
                    let label = t!(choice_label);
                    setting_row(ui, &label, None, |ui| {
                        preset_select(ui, &label, &t!("common.custom"), 216, selected, &choices)
                    })
                });
                settings_section(ui, &t!("processor_power.processor_settings"), |ui| {
                    settings_card(ui).children(|ui| {
                        let invalid = &self.model.invalid_percentages[source as usize];
                        percentage = percentages(ui, values, invalid, true);
                        if values.energy_performance_preference.is_none() {
                            ui.separator();
                            setting_row(ui, &t!(ENERGY_PREFERENCE_LABEL), None, |ui| {
                                readback_label(ui, readback.energy_performance_preference);
                            });
                        }
                        ui.separator();
                        let label = t!("processor_power.boost_mode");
                        setting_row(ui, &label, None, |ui| {
                            if let Some(mut mode) = values.processor.boost_mode {
                                if ui
                                    .select(&mut mode, &boost_choices())
                                    .w(216)
                                    .aria_label(&label)
                                    .changed()
                                {
                                    boost = Some(mode);
                                }
                            } else {
                                readback_label(ui, readback.processor.boost_mode);
                            }
                        });
                    })
                });
                settings_section(ui, &t!("processor_power.scheduling_section"), |ui| {
                    settings_card(ui).children(|ui| {
                        for (index, (field, key, value)) in
                            scheduling_fields(values).into_iter().enumerate()
                        {
                            if index > 0 {
                                ui.separator();
                            }
                            let label = t!(key);
                            setting_row(ui, &label, None, |ui| {
                                if let Some(mut value) = value {
                                    if ui
                                        .select(&mut value, &scheduling_choices())
                                        .w(216)
                                        .aria_label(&label)
                                        .changed()
                                    {
                                        scheduling = Some((field, value));
                                    }
                                } else {
                                    let policy = match field {
                                        SchedulingField::LongRunning => readback.scheduling_policy,
                                        SchedulingField::ShortRunning => {
                                            readback.short_scheduling_policy
                                        }
                                    };
                                    readback_label(ui, policy);
                                }
                            });
                        }
                    })
                });
                preset
            });
            // Never carry a field edit into a different plan or a restore review.
            if selection.is_none() && !restore {
                if let Some((field, policy)) = scheduling {
                    self.model.set_scheduling(source, field, policy);
                } else if let Some(mode) = boost {
                    self.model.set_boost(source, mode);
                } else if let Some((field, raw)) = percentage {
                    self.model.edit_percentage(source, field, raw);
                } else if let Some(preset) = preset {
                    self.model.load_preset(source, preset);
                }
                return;
            }
        }
        if let Some(guid) = selection {
            self.cancel_refresh();
            self.model.change_plan(&self.plans, &guid);
        } else if restore {
            self.cancel_refresh();
            self.model.request_restore(&self.plans);
        } else {
            return;
        }
        self.show_result(ui);
    }

    fn presets(&mut self, ui: &mut Ui<'_>, settings: &mut SettingsEditor) {
        let names = BUILT_INS.map(preset_label);
        let built_in = names.each_ref().map(|name| (name.as_str(), None));
        let custom: Vec<_> = settings
            .global()
            .advanced_power_plan_tuning_presets
            .iter()
            .map(|preset| preset.name.as_str())
            .collect();
        let can_add = self.model.values.is_some() || !self.pending_refresh.pending();
        let Some(action) = preset_table(ui, &built_in, &custom, can_add) else {
            return;
        };
        let target = match action {
            PresetAction::Add => PresetTarget::Custom(None),
            PresetAction::PreviewBuiltIn(index) => PresetTarget::BuiltIn(BUILT_INS[index]),
            PresetAction::PreviewCustom(index) => PresetTarget::CustomPreview(index),
            PresetAction::Edit(index) => PresetTarget::Custom(Some(index)),
            PresetAction::Remove(index) => {
                self.model.remove_preset(settings, index);
                self.show_result(ui);
                return;
            }
        };
        let source = match self.profile {
            PowerSourceProfile::PluggedIn => Source::Ac,
            PowerSourceProfile::OnBattery => Source::Battery,
        };
        self.model.open_preset(settings, source, target);
        self.show_result(ui);
    }

    pub(super) fn review_dialog(
        &mut self,
        ui: &mut Ui<'_>,
        status: &RuntimeStatusSnapshot,
    ) -> bool {
        let (review, activation_retry) = match (&self.model.review, &self.closing_review) {
            (Some(review), _) => (review, self.model.is_activation_retry(review)),
            (None, Some(closing)) => (&closing.review, closing.activation_retry),
            (None, None) => return false,
        };
        let restoring = review.origin == ApplyOrigin::Restore;
        let title = if restoring {
            "processor_power.restore_previous"
        } else {
            "processor_power.review_changes"
        };
        let target = self.model.selected_plan(&self.plans);
        let target_available =
            target.is_some_and(|plan| plan.guid.eq_ignore_ascii_case(&review.guid));
        let body_height = (ui.window_size().1 - 152.0).clamp(100.0, 300.0);
        let (confirm, finished) = stateful_dialog(ui, REVIEW, t!(title), |ui, open| {
            ui.scroll().w_fill().h(body_height).gap(8).children(|ui| {
                ui.field(t!("processor_power.target_plan")).children(|ui| {
                    ui.text(&review.name);
                });
                if !target_available {
                    ui.alert(t!("common.selected_plan_unavailable")).danger();
                }
                if let Some(note) = target_status(target, &self.plans, status) {
                    ui.text(note).muted();
                } else if self.model.personality == Some(PowerPlanPersonality::Balanced)
                    && self.mode.as_ref().is_some_and(|mode| {
                        !matches!(
                            mode.snapshot(),
                            EffectivePowerMode::Unknown | EffectivePowerMode::Balanced
                        )
                    })
                {
                    ui.alert(t!("processor_power.overlay_warning")).warning();
                }
                let mut has_changes = false;
                for source in [Source::Ac, Source::Battery] {
                    let mut changes = review.changes(source).peekable();
                    if changes.peek().is_some() {
                        has_changes = true;
                        settings_heading(ui, &t!(source.label()));
                        for (label, before, after) in changes {
                            ui.field(t!(label)).children(|ui| {
                                ui.text(format!("{before} → {after}"));
                            });
                        }
                    }
                }
                if !has_changes {
                    let label = if activation_retry {
                        "processor_power.retry_activation_help"
                    } else {
                        "processor_power.no_changes"
                    };
                    ui.text(t!(label)).muted();
                }
            });
            dialog_footer(ui, |ui| {
                if ui.button(t!("common.cancel")).outline().clicked() && open {
                    ui.close_dialog(REVIEW);
                }
                ui.button(t!(if restoring {
                    "processor_power.restore"
                } else {
                    "settings.apply"
                }))
                .primary()
                .disabled(!target_available)
                .clicked()
            })
        });
        if confirm == Some(true) {
            self.retain_review(ui);
            ui.close_dialog(REVIEW);
            if !restoring {
                return true;
            }
            if self.apply_review().is_ok() {
                notifications::report(ui, &self.model.status(), Tone::Success);
            } else {
                self.report_model_error(ui);
            }
        } else if !review_open(ui) {
            if !finished && self.closing_review.is_none() {
                self.retain_review(ui);
            }
            self.model.cancel_apply_review();
        }
        if finished {
            self.closing_review = None;
        }
        false
    }

    pub(super) fn preset_dialog(&mut self, ui: &mut Ui<'_>, settings: &mut SettingsEditor) {
        let (preset, closing) = match (&self.model.preset, &self.closing_preset) {
            (Some(preset), _) => (preset, None),
            (None, Some(closing)) => (&closing.preset, Some(closing)),
            (None, None) => return,
        };
        let index = match preset.target {
            PresetTarget::Custom(index) => index,
            _ => None,
        };
        let editable = matches!(preset.target, PresetTarget::Custom(_));
        let title = if editable {
            if index.is_some() {
                t!("common.edit_preset")
            } else {
                t!("common.add_preset")
            }
        } else {
            t!("common.preset_details")
        };
        let (duplicate_name, can_save) = closing.map_or_else(
            || {
                let presets = &settings.global().advanced_power_plan_tuning_presets;
                (
                    editable
                        && !preset.name.trim().is_empty()
                        && !valid_name(presets, index, &preset.name),
                    editable && preset.can_save(presets, index),
                )
            },
            |closing| (closing.duplicate_name, closing.can_save),
        );
        let body_height = rule_editor_body_height(ui).min(360.0);
        let mut new_name = None;
        let mut percentage = None;
        let mut boost = None;
        let mut scheduling = None;
        let (buttons, finished) = stateful_dialog(ui, PRESET, title, |ui, _| {
            if editable {
                let mut name = preset.name.clone();
                let label = t!("processor_power.preset_name");
                let field = ui.field(&label).required().when(duplicate_name, |field| {
                    field.error(t!("processor_power.duplicate_preset_name"))
                });
                field.children(|ui| {
                    if ui.text_input(&mut name).autofocus().changed() {
                        new_name = Some(name);
                    }
                });
            } else {
                settings_heading(ui, &preset.name);
            }
            let tabs = [
                (
                    PresetTab::Processor,
                    t!("processor_power.processor_settings"),
                ),
                (
                    PresetTab::Scheduling,
                    t!("processor_power.scheduling_section"),
                ),
            ];
            rule_editor_tabs(
                ui,
                &mut self.preset_tab,
                &tabs,
                body_height,
                |tab| *tab == PresetTab::Processor && preset.invalid_processor_settings(),
                |ui, tab| match tab {
                    PresetTab::Processor => {
                        percentage = preset_processor(ui, preset, editable, &mut boost);
                    }
                    PresetTab::Scheduling => {
                        scheduling = preset_scheduling(ui, preset.values, editable);
                    }
                },
            );
            dialog_footer(ui, |ui| {
                let cancel = ui
                    .button(t!(if editable {
                        "common.cancel"
                    } else {
                        "common.close"
                    }))
                    .outline()
                    .clicked();
                let remove = index.filter(|_| ui.button(t!("common.remove")).danger().clicked());
                let save = editable
                    && ui
                        .button(t!("common.save"))
                        .primary()
                        .disabled(!can_save)
                        .clicked();
                (cancel, remove, save)
            })
        });
        let (cancel, remove, save) = buttons.unwrap_or_default();
        if save || remove.is_some() || cancel || ui.dialog_dismissed(PRESET) {
            let closing = (!finished && ui.theme().motion > 0.0).then(|| ClosingPreset {
                preset: preset.clone(),
                duplicate_name,
                can_save,
            });
            if save {
                self.model.save_preset(settings);
            } else if let Some(index) = remove {
                self.model.remove_preset(settings, index);
            } else {
                self.model.close_preset();
            }
            if !self.model.preset_open() {
                self.closing_preset = closing;
                if ui.is_dialog_open(PRESET) {
                    ui.close_dialog(PRESET);
                }
            }
        } else if let Some(name) = new_name {
            self.model.set_preset_name(name);
        } else if let Some((field, policy)) = scheduling {
            self.model.set_preset_scheduling(field, policy);
        } else if let Some(mode) = boost {
            self.model.set_preset_boost(mode);
        } else if let Some((field, raw)) = percentage {
            self.model.edit_preset_percentage(field, raw);
        }
        if finished {
            self.closing_preset = None;
        }
    }
}

fn preset_processor(
    ui: &mut Ui<'_>,
    preset: &tuning::PresetEditor,
    editable: bool,
    boost: &mut Option<ProcessorBoostMode>,
) -> Option<(Field, String)> {
    let values = preset.values;
    let mut percentage = percentages(ui, values, &preset.invalid_percentages, editable);
    if values.energy_performance_preference.is_none() {
        ui.separator();
        let label = t!(ENERGY_PREFERENCE_LABEL);
        let help = t!("processor_power.blank_keeps_plan_value");
        setting_row(ui, &label, editable.then_some(help.as_ref()), |ui| {
            if editable {
                let mut value = preset
                    .invalid_percentages
                    .draft(Field::EnergyPreference)
                    .unwrap_or_default()
                    .to_owned();
                if percentage_input(ui, &mut value, &label, 120, 100) {
                    percentage = Some((Field::EnergyPreference, value));
                }
            } else {
                ui.text(t!("processor_power.keep_plan_value"));
            }
        });
    }
    ui.separator();
    let label = t!("processor_power.boost_mode");
    setting_row(ui, &label, None, |ui| {
        let mut mode = values.processor.boost_mode;
        if editable {
            if ui
                .select(&mut mode, &boost_choices())
                .w(216)
                .aria_label(&label)
                .changed()
            {
                *boost = Some(mode);
            }
        } else {
            ui.text(BoostChoice(mode));
        }
    });
    percentage
}

fn preset_scheduling(
    ui: &mut Ui<'_>,
    values: AdvancedPowerPlanTuningValues,
    editable: bool,
) -> Option<(SchedulingField, Option<ProcessorSchedulingPolicy>)> {
    let mut changed = None;
    let choices: Vec<_> = std::iter::once((None, SchedulingChoice(None)))
        .chain(
            ProcessorSchedulingPolicy::ALL
                .map(|policy| (Some(policy), SchedulingChoice(Some(policy)))),
        )
        .collect();
    for (index, (field, key, mut policy)) in scheduling_fields(values).into_iter().enumerate() {
        if index > 0 {
            ui.separator();
        }
        let label = t!(key);
        setting_row(ui, &label, None, |ui| {
            if editable {
                if ui
                    .select(&mut policy, &choices)
                    .w(216)
                    .aria_label(&label)
                    .changed()
                {
                    changed = Some((field, policy));
                }
            } else {
                ui.text(SchedulingChoice(policy));
            }
        });
    }
    changed
}

fn plan_label(plan: &PowerPlan) -> String {
    if plan.active {
        t!("common.active_plan_name", name = &plan.name).into_owned()
    } else {
        plan.name.clone()
    }
}

fn target_status(
    target: Option<&PowerPlan>,
    plans: &[PowerPlan],
    status: &RuntimeStatusSnapshot,
) -> Option<String> {
    let target = target?;
    let current = &status.power_plan_status;
    let active = current
        .current_guid
        .as_deref()
        .and_then(|guid| plans.iter().find(|p| p.guid.eq_ignore_ascii_case(guid)))
        .or_else(|| plans.iter().find(|plan| plan.active));
    if current.active_plan_read_error.is_some() {
        return Some(t!("processor_power.active_plan_unavailable").into_owned());
    }
    match active {
        Some(plan) if plan.guid.eq_ignore_ascii_case(&target.guid) => None,
        Some(plan) => {
            Some(t!("processor_power.target_plan_inactive", plan = &plan.name).into_owned())
        }
        None => Some(t!("processor_power.active_plan_unavailable").into_owned()),
    }
}

fn boost_choices() -> [(ProcessorBoostMode, BoostChoice); ProcessorBoostMode::ALL.len()] {
    ProcessorBoostMode::ALL.map(|mode| (mode, BoostChoice(mode)))
}

fn scheduling_choices(
) -> [(ProcessorSchedulingPolicy, SchedulingChoice); ProcessorSchedulingPolicy::ALL.len()] {
    ProcessorSchedulingPolicy::ALL.map(|policy| (policy, SchedulingChoice(Some(policy))))
}

fn readback_label<T>(ui: &mut Ui<'_>, readback: power::PowerSettingReadback<T>) {
    if let Some(message) = show_setting_readback(readback, |_| None, Some) {
        ui.text(message).muted();
    }
}

fn percentages<B>(
    ui: &mut Ui<'_>,
    values: AdvancedPowerPlanTuningValues<B>,
    invalid: &InvalidPercentages,
    editable: bool,
) -> Option<(Field, String)> {
    let processor_minimum = values.processor.performance_min;
    let processor_maximum = values.processor.performance_max;
    let preference = values.energy_performance_preference;
    let rows = fields(values.processor)
        .into_iter()
        .chain(preference.map(|value| {
            (
                Field::EnergyPreference,
                ENERGY_PREFERENCE_LABEL,
                u32::from(value),
            )
        }));
    let mut changed = None;
    for (index, (field, key, value)) in rows.enumerate() {
        if index > 0 {
            ui.separator();
        }
        let draft = invalid.draft(field);
        let error = if draft.is_some() {
            Some(t!("processor_power.invalid_percentage").into_owned())
        } else if matches!(field, Field::Maximum) && processor_maximum < processor_minimum {
            Some(tuning::processor_range_error(processor_minimum))
        } else {
            None
        };
        let label = format!("{} (%)", t!(key));
        setting_row(ui, &label, None, |ui| {
            if editable {
                let mut raw = draft.map_or_else(|| value.to_string(), str::to_owned);
                if slider_stepper(ui, &mut raw, u64::from(value), &(0..=100), &label) {
                    changed = Some((field, raw));
                }
            } else {
                ui.text(format!("{value}%"));
            }
        });
        if let Some(error) = error {
            ui.alert(error).danger();
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_tuning_dialogs_clears_pending_edits_before_the_fade_finishes() {
        use std::time::{Duration, Instant};

        struct Fixture {
            editor: Editor,
            settings: SettingsEditor,
            review: bool,
            first: bool,
        }

        impl cpui::App for Fixture {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                if std::mem::take(&mut self.first) {
                    if self.review {
                        assert!(self.editor.review_save(ui).expect("tuning review"));
                    } else {
                        self.editor.model.open_preset(
                            &self.settings,
                            Source::Ac,
                            PresetTarget::Custom(None),
                        );
                        ui.open_dialog(PRESET);
                    }
                }
                assert!(!self
                    .editor
                    .review_dialog(ui, &RuntimeStatusSnapshot::default()));
                self.editor.preset_dialog(ui, &mut self.settings);
            }
        }

        for (review, click_backdrop) in [(false, false), (false, true), (true, false)] {
            let settings = SettingsEditor::with_settings(crate::config::Settings::default());
            let editor = Editor::with_pending_fixture();
            let mut fixture = Fixture {
                editor,
                settings,
                review,
                first: true,
            };
            let mut theme = cpui::Theme::dark();
            theme.motion = 0.1;
            let mut context = cpui::Context::new(theme);
            let mut surface = cpui::Offscreen::new(640.0, 600.0, 1.0).expect("tuning surface");
            let start = Instant::now();
            for ms in (0..=432).step_by(16) {
                match (ms, click_backdrop) {
                    (208, true) => {
                        context.input.pointer = Some((4.0, 4.0));
                        (context.input.pressed, context.input.down) = (true, true);
                    }
                    (224, true) => {
                        (context.input.released, context.input.down) = (true, false);
                    }
                    (224, false) => context.input.push_key(cpui::Key::Escape),
                    _ => {}
                }
                context.input.time = Some(start + Duration::from_millis(ms));
                surface.invalidate();
                context.frame(&mut surface, &mut fixture);
                let editor = &fixture.editor;
                assert_eq!(editor.model.has_pending_editor(), ms < 224);
                let fading = if review {
                    editor.closing_review.is_some()
                } else {
                    editor.closing_preset.is_some()
                };
                if ms == 224 || ms == 240 {
                    assert!(fading, "dialog should continue its close fade at {ms} ms");
                } else if ms == 432 {
                    assert!(!fading, "closed dialog snapshot should be released");
                }
            }
        }
    }

    #[test]
    fn refresh_enables_preset_creation_then_preserves_new_edits() {
        struct Fixture(Editor, SettingsEditor);
        impl cpui::App for Fixture {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                self.0.view(ui, &mut self.1);
            }
        }

        let mut editor = Editor::with_pending_fixture();
        let mut plans = std::mem::take(&mut editor.plans);
        editor.model.discard_values(&[]);
        editor.tab = Tab::Presets;
        let (send, receive) = std::sync::mpsc::channel();
        editor.pending_refresh = Job::from_receiver(receive);
        let settings = SettingsEditor::with_settings(crate::config::Settings::default());
        let mut test = cpui_test::Harness::new(Fixture(editor, settings));
        let add = t!("common.add_preset");
        assert!(test
            .get(cpui::accesskit::Role::Button, &add)
            .node
            .is_disabled());
        let initial = test.app.0.model.plan_reader()(&plans);
        assert!(send.send(Ok((plans.clone(), Some(initial)))).is_ok());
        test.frame();
        assert!(!test
            .get(cpui::accesskit::Role::Button, &add)
            .node
            .is_disabled());

        let read = test.app.0.model.plan_reader();
        plans[0].name = "Renamed".into();
        let (send, receive) = std::sync::mpsc::channel();
        test.app.0.pending_refresh = Job::from_receiver(receive);
        test.app
            .0
            .model
            .edit_percentage(Source::Ac, Field::Maximum, "70".into());
        let draft = test.app.0.model.values;
        let values = read(&plans);
        assert!(send.send(Ok((plans, Some(values)))).is_ok());
        test.frame();
        assert_eq!(test.app.0.plans[0].name, "Renamed");
        assert_eq!(test.app.0.model.values, draft);
        assert!(test.app.0.model.dirty);
        assert!(!test.app.0.pending_refresh.pending());
    }

    #[test]
    fn review_keeps_apply_in_place_when_target_becomes_unavailable() {
        struct Fixture(Editor, bool);

        impl cpui::App for Fixture {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                if !self.1 {
                    self.1 = true;
                    assert!(self.0.review_save(ui).expect("open tuning review"));
                }
                self.0.refresh(ui);
                self.0.review_dialog(ui, &RuntimeStatusSnapshot::default());
            }
        }

        let mut fixture = Fixture(Editor::with_pending_fixture(), false);
        let mut surface = cpui::Offscreen::new(560.0, 470.0, 1.0).expect("tuning review surface");
        let mut theme = cpui::Theme::dark();
        theme.motion = 0.0;
        let mut context = cpui::Context::new(theme);
        let apply = |context: &cpui::Context| {
            context
                .accessibility()
                .nodes
                .into_iter()
                .find(|(_, node)| {
                    node.role() == cpui::accesskit::Role::Button
                        && node.label() == Some(&t!("settings.apply"))
                })
                .map(|(_, node)| {
                    (
                        node.bounds().expect("visible Apply button"),
                        node.is_disabled(),
                    )
                })
                .expect("Apply button")
        };

        context.frame(&mut surface, &mut fixture);
        let (bounds, disabled) = apply(&context);
        assert!(!disabled && bounds.y1 <= 454.0);
        let (send, receive) = std::sync::mpsc::channel();
        fixture.0.pending_refresh = Job::from_receiver(receive);
        assert!(send.send(Ok((Vec::new(), None))).is_ok());
        surface.invalidate();
        context.frame(&mut surface, &mut fixture);
        assert_eq!(apply(&context), (bounds, true));
    }

    #[test]
    fn selected_power_source_renders_its_own_settings() {
        use cpui::accesskit::{Action, ActionData, ActionRequest, Role, TreeId};

        struct Fixture(Editor, SettingsEditor);

        impl cpui::App for Fixture {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                self.0.view(ui, &mut self.1);
                self.0.preset_dialog(ui, &mut self.1);
            }
        }

        let settings = SettingsEditor::with_settings(crate::config::Settings::default());
        let editor = Editor::with_pending_fixture();
        let mut fixture = Fixture(editor, settings);
        let mut surface = cpui::Offscreen::new(640.0, 1800.0, 1.0).expect("tuning layout surface");
        let mut theme = cpui::Theme::dark();
        theme.motion = 0.0;
        let mut context = cpui::Context::new(theme);
        let assert_profile = |context: &cpui::Context, active, inactive, maximum| {
            let tree = context.accessibility();
            let has_preset = |key| {
                let label = t!(key);
                tree.nodes.iter().any(|(_, node)| {
                    node.role() == cpui::accesskit::Role::ComboBox && node.label() == Some(&label)
                })
            };
            assert!(has_preset(active));
            assert!(!has_preset(inactive));

            let label = format!("{} (%)", t!("processor_power.processor_max"));
            let maximum_slider = tree
                .nodes
                .iter()
                .find(|(_, node)| {
                    node.role() == cpui::accesskit::Role::Slider
                        && node.label() == Some(label.as_str())
                })
                .expect("maximum processor slider");
            assert_eq!(maximum_slider.1.numeric_value(), Some(maximum));
        };
        let ac = "processor_power.ac_preset";
        let battery = "processor_power.battery_preset";
        let selected_plan = plan_label(&fixture.0.plans[0]);
        let target_label = t!("processor_power.target_plan");
        let target_combo = |node: &cpui::accesskit::Node| {
            node.role() == Role::ComboBox && node.label() == Some(&target_label)
        };
        let control = |context: &cpui::Context, role, label: &str| {
            context
                .accessibility()
                .nodes
                .into_iter()
                .find(|(_, node)| node.role() == role && node.label() == Some(label))
                .unwrap_or_else(|| panic!("missing {role:?} {label}"))
        };
        let invoke = |context: &mut cpui::Context, role, label: &str, value: Option<&str>| {
            assert!(context.accessibility_action(ActionRequest {
                action: if value.is_some() {
                    Action::SetValue
                } else {
                    Action::Click
                },
                target_tree: TreeId::ROOT,
                target_node: control(context, role, label).0,
                data: value.map(|value| ActionData::Value(value.into())),
            }));
        };

        context.frame(&mut surface, &mut fixture);
        assert_profile(&context, ac, battery, 80.0);
        assert!(context.accessibility().nodes.iter().any(|(_, node)| {
            target_combo(node) && node.value() == Some(&selected_plan) && node.is_disabled()
        }));

        fixture.0.profile = PowerSourceProfile::OnBattery;
        context.frame(&mut surface, &mut fixture);
        assert_profile(&context, battery, ac, 100.0);

        fixture.0.tab = Tab::Presets;
        context.frame(&mut surface, &mut fixture);
        let tree = context.accessibility();
        assert!(!tree.nodes.iter().any(|(_, node)| target_combo(node)));
        assert!(tree
            .nodes
            .iter()
            .any(|(_, node)| node.role() == Role::Table));
        let add_label = t!("common.add_preset");
        invoke(&mut context, Role::Button, &add_label, None);
        context.frame(&mut surface, &mut fixture);
        let preset = fixture.0.model.preset.as_ref().expect("new preset");
        assert_eq!(preset.values.processor.performance_max, 100);
        let scheduling_label = t!(scheduling_fields(preset.values)[0].1);
        let save = t!("common.save");
        let save_button = control(&context, Role::Button, &save).1;
        assert!(save_button.is_disabled());
        let processor = t!("processor_power.processor_settings");
        let scheduling = t!("processor_power.scheduling_section");
        assert_eq!(
            control(&context, Role::Tab, &processor).1.is_selected(),
            Some(true)
        );
        invoke(&mut context, Role::Tab, &scheduling, None);
        context.frame(&mut surface, &mut fixture);
        assert_eq!(
            control(&context, Role::Tab, &scheduling).1.is_selected(),
            Some(true)
        );
        assert_eq!(
            control(&context, Role::Button, &save).1.bounds(),
            save_button.bounds()
        );
        assert!(!control(&context, Role::ComboBox, &scheduling_label)
            .1
            .is_disabled());
        context.input.push_key(cpui::Key::Escape);
        context.frame(&mut surface, &mut fixture);
        assert!(fixture.0.model.preset.is_none());

        invoke(&mut context, Role::Button, &add_label, None);
        context.frame(&mut surface, &mut fixture);
        assert_eq!(
            control(&context, Role::Tab, &processor).1.is_selected(),
            Some(true)
        );
        invoke(
            &mut context,
            Role::TextInput,
            &t!("processor_power.preset_name"),
            Some("Travel"),
        );
        context.frame(&mut surface, &mut fixture);
        context.frame(&mut surface, &mut fixture);
        invoke(&mut context, Role::Button, &save, None);
        context.frame(&mut surface, &mut fixture);
        let [preset] = fixture
            .1
            .global()
            .advanced_power_plan_tuning_presets
            .as_slice()
        else {
            panic!("expected one staged preset");
        };
        assert_eq!(preset.name, "Travel");
        assert_eq!(preset.values.processor.performance_max, 100);

        fixture.0.tab = Tab::Setup;
        context.frame(&mut surface, &mut fixture);
        assert_profile(&context, battery, ac, 100.0);

        fixture.0.profile = PowerSourceProfile::PluggedIn;
        context.frame(&mut surface, &mut fixture);
        assert_profile(&context, ac, battery, 80.0);
    }

    #[test]
    fn built_in_preset_preview_displays_preserved_energy_preference() {
        struct Fixture(Editor, SettingsEditor, bool);
        impl cpui::App for Fixture {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                if !self.2 {
                    self.2 = true;
                    self.0.model.open_preset(
                        &self.1,
                        Source::Ac,
                        PresetTarget::BuiltIn(BUILT_INS[0]),
                    );
                    ui.open_dialog(PRESET);
                }
                self.0.preset_dialog(ui, &mut self.1);
            }
        }

        let mut fixture = Fixture(
            Editor::default(),
            SettingsEditor::with_settings(crate::config::Settings::default()),
            false,
        );
        let mut surface = cpui::Offscreen::new(640.0, 600.0, 1.0).expect("preset surface");
        let mut theme = cpui::Theme::dark();
        theme.motion = 0.0;
        let mut context = cpui::Context::new(theme);
        context.frame(&mut surface, &mut fixture);
        let tree = context.accessibility();
        for key in [ENERGY_PREFERENCE_LABEL, "processor_power.keep_plan_value"] {
            let text = t!(key);
            assert!(
                tree.nodes
                    .iter()
                    .any(|(_, node)| node.label() == Some(&text) || node.value() == Some(&text)),
                "missing {key}"
            );
        }
    }
}
