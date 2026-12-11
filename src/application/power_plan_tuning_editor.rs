use std::{borrow::Cow, collections::BTreeMap};

use rust_i18n::t;

use super::{
    AdvancedPowerPlanTuningApplyError, AdvancedPowerPlanTuningError,
    AdvancedPowerPlanTuningService, SettingsEditor,
};
use crate::config::AdvancedPowerPlanTuningPreset;
use crate::power::{
    AdvancedPowerPlanTuningReadback, AdvancedPowerPlanTuningSourceValues,
    AdvancedPowerPlanTuningValues, EditableTuningValues, EnergyPerformancePreference, PowerPlan,
    PowerPlanPersonality, PowerSettingReadback, ProcessorBoostMode, ProcessorPowerApplyError,
    ProcessorPowerPreset, ProcessorPowerValues, ProcessorSchedulingPolicy,
};

pub(crate) const ENERGY_PREFERENCE_LABEL: &str = "processor_power.energy_performance_preference";

pub(crate) fn tuning_plans(plans: &[PowerPlan]) -> impl Iterator<Item = &PowerPlan> {
    plans.iter().filter(|plan| !plan.managed_adaptive)
}

#[derive(Default)]
pub(crate) struct Editor {
    service: AdvancedPowerPlanTuningService,
    pub(crate) target: Option<String>,
    pub(crate) readback: Option<AdvancedPowerPlanTuningReadback>,
    pub(crate) values: Option<AdvancedPowerPlanTuningSourceValues>,
    pub(crate) invalid_percentages: [InvalidPercentages; 2],
    pub(crate) personality: Option<PowerPlanPersonality>,
    pub(crate) dirty: bool,
    status: Feedback,
    pub(crate) preset: Option<PresetEditor>,
    pub(crate) review: Option<ApplyReview>,
    unverified_apply: Option<UnverifiedApply>,
    pending_activation: Option<ApplyReview>,
    restore_points: BTreeMap<String, RestorePoint>,
    selected_presets: [Option<PresetChoice>; 2],
}
#[derive(Default)]
enum Feedback {
    #[default]
    None,
    Failure(String),
    ReadbackRequired(String),
    NoChanges,
    Applied(String),
    Restored(String),
}

impl From<String> for Feedback {
    fn from(error: String) -> Self {
        Self::Failure(error)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Source {
    #[default]
    Ac,
    Battery,
}

impl Source {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Ac => "power_source.plugged_in",
            Self::Battery => "power_source.on_battery",
        }
    }
}
#[derive(Debug, Clone, Copy)]
pub(crate) enum Field {
    Parking,
    Minimum,
    Maximum,
    Boost,
    EnergyPreference,
}

#[derive(Clone, Default)]
pub(crate) struct InvalidPercentages([Option<String>; 5]);

impl InvalidPercentages {
    fn edit(&mut self, field: Field, raw: String) -> Option<u32> {
        let value = raw.parse::<u32>().ok().filter(|value| *value <= 100);
        self.0[field as usize] = value.is_none().then_some(raw);
        value
    }

    pub(crate) fn draft(&self, field: Field) -> Option<&str> {
        self.0[field as usize].as_deref()
    }

    fn any(&self) -> bool {
        self.0.iter().any(Option::is_some)
    }
}

pub(crate) fn processor_range_error(minimum: u32) -> String {
    t!("processor_power.invalid_processor_range", minimum = minimum).into_owned()
}
#[derive(Debug, Clone, Copy)]
pub(crate) enum SchedulingField {
    LongRunning,
    ShortRunning,
}
#[derive(Debug, Clone, Copy)]
pub(crate) enum PresetTarget {
    BuiltIn(ProcessorPowerPreset),
    CustomPreview(usize),
    Custom(Option<usize>),
}
#[derive(Clone)]
pub(crate) struct PresetEditor {
    pub(crate) target: PresetTarget,
    pub(crate) name: String,
    pub(crate) values: AdvancedPowerPlanTuningValues,
    pub(crate) invalid_percentages: InvalidPercentages,
}

impl PresetEditor {
    pub(crate) fn invalid_processor_settings(&self) -> bool {
        self.invalid_percentages.any()
            || self.values.processor.performance_max < self.values.processor.performance_min
    }

    pub(crate) fn can_save(
        &self,
        presets: &[AdvancedPowerPlanTuningPreset],
        index: Option<usize>,
    ) -> bool {
        valid_name(presets, index, &self.name) && !self.invalid_processor_settings()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ApplyOrigin {
    Save,
    Restore,
}

#[derive(Clone, Copy)]
struct RestorePoint {
    previous: AdvancedPowerPlanTuningReadback,
    applied: AdvancedPowerPlanTuningReadback,
}

impl RestorePoint {
    fn capture(
        previous: AdvancedPowerPlanTuningReadback,
        applied: AdvancedPowerPlanTuningReadback,
    ) -> Option<Self> {
        let values = previous.writable();
        fn can_restore<T: Copy + Eq>(
            before: PowerSettingReadback<T>,
            after: PowerSettingReadback<T>,
        ) -> bool {
            before == after || (before.known().is_some() && after.known().is_some())
        }
        (values == values.normalized()
            && [
                (previous.ac, applied.ac),
                (previous.battery, applied.battery),
            ]
            .into_iter()
            .all(|(before, after)| {
                can_restore(before.processor.boost_mode, after.processor.boost_mode)
                    && can_restore(
                        before.energy_performance_preference,
                        after.energy_performance_preference,
                    )
                    && can_restore(before.scheduling_policy, after.scheduling_policy)
                    && can_restore(
                        before.short_scheduling_policy,
                        after.short_scheduling_policy,
                    )
            }))
        .then_some(Self { previous, applied })
    }
}

#[derive(Clone)]
pub(crate) struct ApplyReview {
    pub(crate) guid: String,
    pub(crate) name: String,
    current: AdvancedPowerPlanTuningReadback,
    requested: AdvancedPowerPlanTuningSourceValues,
    pub(crate) origin: ApplyOrigin,
}

struct UnverifiedApply {
    review: ApplyReview,
    recovery: ReadbackRecovery,
}

enum ReadbackRecovery {
    Draft,
    RetryActivation,
    VerifyWrite,
}

impl ApplyReview {
    fn request(
        current: AdvancedPowerPlanTuningReadback,
        draft: AdvancedPowerPlanTuningSourceValues,
    ) -> AdvancedPowerPlanTuningSourceValues {
        let current = current.writable();
        AdvancedPowerPlanTuningSourceValues {
            ac: with_supported_settings(draft.ac, current.ac),
            battery: with_supported_settings(draft.battery, current.battery),
        }
        .normalized()
    }

    fn recover_draft(
        &self,
        observed: AdvancedPowerPlanTuningReadback,
    ) -> AdvancedPowerPlanTuningSourceValues {
        let original = self.current.writable();
        let current = observed.writable();
        AdvancedPowerPlanTuningSourceValues {
            ac: recover_tuning_edits(original.ac, self.requested.ac, current.ac),
            battery: recover_tuning_edits(
                original.battery,
                self.requested.battery,
                current.battery,
            ),
        }
    }

    pub(crate) fn changes(
        &self,
        source: Source,
    ) -> impl Iterator<Item = (&'static str, String, String)> {
        readback_changes(self.current, self.expected_readback(), source)
    }

    fn expected_readback(&self) -> AdvancedPowerPlanTuningReadback {
        self.current.with_requested(self.requested)
    }
}

#[derive(Debug, Clone)]
pub(crate) enum Message {
    Plan(String),
    ReviewRestore,
    ValueText(Source, Field, String),
    Boost(Source, ProcessorBoostMode),
    Scheduling(Source, SchedulingField, ProcessorSchedulingPolicy),
    Load(Source, PresetChoice),
    OpenPreset(Source, PresetTarget),
    PresetName(String),
    PresetValueText(Field, String),
    PresetBoost(ProcessorBoostMode),
    PresetScheduling(SchedulingField, Option<ProcessorSchedulingPolicy>),
    SavePreset,
    ClosePreset,
    Remove(usize),
}
impl Editor {
    #[cfg(test)]
    pub(crate) fn with_service(service: AdvancedPowerPlanTuningService) -> Self {
        Self {
            service,
            ..Self::default()
        }
    }

    pub(crate) fn selected_preset(
        &self,
        source: Source,
        values: EditableTuningValues,
        options: &[PresetChoice],
    ) -> Option<PresetChoice> {
        self.selected_presets[source as usize]
            .as_ref()
            .filter(|choice| preset_matches(choice.1, values) && options.contains(choice))
            .or_else(|| {
                options
                    .iter()
                    .rev()
                    .find(|choice| preset_matches(choice.1, values))
            })
            .cloned()
    }

    pub(crate) fn preset_open(&self) -> bool {
        self.preset.is_some()
    }

    pub(crate) fn has_pending_editor(&self) -> bool {
        self.review.is_some()
            || self
                .preset
                .as_ref()
                .is_some_and(|p| matches!(p.target, PresetTarget::Custom(_)))
    }
    pub(crate) fn discard_editor(&mut self) {
        self.preset = None;
        self.cancel_apply_review();
        self.invalid_percentages = Default::default();
    }

    pub(crate) fn status(&self) -> Cow<'_, str> {
        match &self.status {
            Feedback::None => Cow::Borrowed(""),
            Feedback::Failure(error) => Cow::Borrowed(error),
            Feedback::ReadbackRequired(error) => t!(
                "processor_power.refresh_unverified_apply",
                error = error.as_str()
            ),
            Feedback::NoChanges => t!("processor_power.no_changes"),
            Feedback::Applied(plan) => t!("processor_power.applied_custom", plan = plan.as_str()),
            Feedback::Restored(plan) => {
                t!("processor_power.restored_previous", plan = plan.as_str())
            }
        }
    }

    pub(crate) fn status_for_plan(&self, plan: Option<&PowerPlan>) -> Cow<'_, str> {
        if self.target.is_none() || plan.is_some() {
            return self.status();
        }
        let unavailable = t!("common.selected_plan_unavailable");
        if self.unverified_apply.is_some() {
            t!(
                "processor_power.refresh_unverified_apply",
                error = unavailable
            )
        } else {
            unavailable
        }
    }

    pub(crate) fn status_is_error(&self, plan: Option<&PowerPlan>) -> bool {
        (self.target.is_some() && plan.is_none())
            || matches!(
                self.status,
                Feedback::Failure(_) | Feedback::ReadbackRequired(_)
            )
    }

    pub(crate) fn can_refresh_values(&self) -> bool {
        !self.has_pending_editor()
            && (self.unverified_apply.is_some() || !self.dirty && !self.has_invalid_inputs())
    }

    pub(crate) fn write_verified(&self) -> bool {
        matches!(self.status, Feedback::Applied(_) | Feedback::Restored(_))
    }

    pub(crate) fn has_invalid_inputs(&self) -> bool {
        self.invalid_percentages.iter().any(InvalidPercentages::any)
    }

    pub(crate) fn invalid_profile(&self, source: Source) -> bool {
        self.invalid_percentages[source as usize].any()
            || self.invalid_processor_minimum(source).is_some()
    }

    fn invalid_processor_minimum(&self, source: Source) -> Option<u32> {
        let values = self.values?;
        let processor = match source {
            Source::Ac => values.ac.processor,
            Source::Battery => values.battery.processor,
        };
        (processor.performance_min > processor.performance_max).then_some(processor.performance_min)
    }

    fn validation_error(&self) -> Option<String> {
        if self.has_invalid_inputs() {
            Some(t!("processor_power.invalid_percentage").into_owned())
        } else {
            [Source::Ac, Source::Battery]
                .into_iter()
                .find_map(|source| self.invalid_processor_minimum(source))
                .map(processor_range_error)
        }
    }

    pub(crate) fn ensure_plan(&mut self, plans: &[PowerPlan]) {
        if self.dirty || self.has_invalid_inputs() {
            return;
        }
        let selected = self.selected_plan(plans);
        if selected.is_none() {
            let plan = tuning_plans(plans)
                .find(|p| p.active)
                .or_else(|| tuning_plans(plans).next());
            self.select_plan(plan);
        } else if self.values.is_none() {
            self.read_selected_plan(selected, false);
        }
    }

    pub(crate) fn selected_plan<'a>(&self, plans: &'a [PowerPlan]) -> Option<&'a PowerPlan> {
        let guid = self.target.as_deref()?;
        tuning_plans(plans).find(|plan| plan.guid.eq_ignore_ascii_case(guid))
    }

    fn select_plan(&mut self, plan: Option<&PowerPlan>) {
        self.target = plan.map(|plan| plan.guid.clone());
        self.personality = None;
        self.selected_presets = [None, None];
        self.read_selected_plan(plan, false);
    }

    pub(crate) fn discard_values(&mut self, plans: &[PowerPlan]) {
        self.unverified_apply = None;
        self.pending_activation = None;
        self.dirty = false;
        self.set_readback(None);
        self.ensure_plan(plans);
    }

    pub(crate) fn refresh(&mut self, plans: &[PowerPlan]) {
        let selected = self.selected_plan(plans);
        let has_pending_values = self.dirty
            || self.has_invalid_inputs()
            || self.review.is_some()
            || self.unverified_apply.is_some();
        if selected.is_some() {
            self.read_selected_plan(selected, has_pending_values);
        } else if self.unverified_apply.is_some()
            || self.pending_activation.is_some()
            || (has_pending_values
                && self.target.as_deref().is_some_and(|guid| {
                    !plans
                        .iter()
                        .any(|plan| plan.guid.eq_ignore_ascii_case(guid))
                }))
        {
            self.set_failure(t!("common.selected_plan_unavailable").into_owned());
        } else {
            self.dirty = false;
            self.invalid_percentages = Default::default();
            self.ensure_plan(plans);
        }
    }

    fn read_selected_plan(&mut self, plan: Option<&PowerPlan>, retain_draft_on_error: bool) {
        let Some(plan) = plan else {
            self.cancel_apply_review();
            self.set_readback(None);
            self.status = t!("processor_power.no_active_plan").to_string().into();
            return;
        };
        let guid = &plan.guid;
        let personality = self.service.read_personality(guid).ok();
        let readback = self.service.read_values(guid);
        if let (true, Err(error)) = (retain_draft_on_error, &readback) {
            self.set_failure(tuning_error_message(error));
            return;
        }

        self.cancel_apply_review();
        self.personality = personality;
        match readback {
            Ok(v) => {
                self.status = Feedback::None;
                if self
                    .pending_activation
                    .as_ref()
                    .is_some_and(|pending| pending.expected_readback() != v)
                {
                    self.pending_activation = None;
                }
                self.set_readback(Some(v));
                if let Some(UnverifiedApply { review, recovery }) = self.unverified_apply.take() {
                    match (recovery, review.expected_readback() == v) {
                        (ReadbackRecovery::RetryActivation, true) => {
                            self.pending_activation = Some(review);
                        }
                        (ReadbackRecovery::VerifyWrite, true) => {
                            let completed = self.pending_activation.take().unwrap_or(review);
                            if self.remember_verified_write(&completed, v) {
                                self.status = if completed.origin == ApplyOrigin::Restore {
                                    Feedback::Restored(completed.name)
                                } else {
                                    Feedback::Applied(completed.name)
                                };
                            }
                        }
                        _ if review.origin != ApplyOrigin::Restore => {
                            self.values = Some(review.recover_draft(v));
                        }
                        _ => {}
                    }
                }
            }
            Err(error) => {
                self.set_readback(None);
                self.set_failure(tuning_error_message(&error));
            }
        }
        self.update_dirty();
    }

    fn set_failure(&mut self, error: String) {
        self.status = if self.unverified_apply.is_some() {
            Feedback::ReadbackRequired(error)
        } else {
            error.into()
        };
    }

    fn set_readback(&mut self, readback: Option<AdvancedPowerPlanTuningReadback>) {
        self.invalid_percentages = Default::default();
        self.readback = readback;
        self.values = readback.map(AdvancedPowerPlanTuningReadback::writable);
    }

    fn update_dirty(&mut self) {
        self.dirty = self.unverified_apply.is_some()
            || self.pending_activation.is_some()
            || self.values != self.readback.map(AdvancedPowerPlanTuningReadback::writable);
    }

    pub(crate) fn review_apply(
        &mut self,
        plans: &[PowerPlan],
        origin: ApplyOrigin,
    ) -> Result<(), String> {
        if let Some(error) = self.validation_error() {
            return Err(error);
        }
        if self.unverified_apply.is_some() {
            return Err(self.status().into_owned());
        }
        if self.review.is_some() || !self.dirty {
            return Ok(());
        }
        let (Some(guid), Some(values)) = (&self.target, self.values) else {
            return Err(t!("processor_power.no_active_plan").to_string());
        };
        let plan = self
            .selected_plan(plans)
            .ok_or_else(|| t!("common.selected_plan_unavailable").to_string())?;
        let current = self
            .service
            .read_values(guid)
            .map_err(|error| tuning_error_message(&error))?;
        self.begin_apply_review(ApplyReview {
            guid: guid.clone(),
            name: plan.name.clone(),
            current,
            requested: ApplyReview::request(current, values),
            origin,
        })
    }

    fn begin_apply_review(&mut self, review: ApplyReview) -> Result<(), String> {
        if self.readback != Some(review.current) {
            self.rebase_draft(review.current);
            return Err(t!("processor_power.review_refresh_required").to_string());
        }
        if review.requested == review.current.writable() && !self.is_activation_retry(&review) {
            self.set_readback(Some(review.current));
            self.update_dirty();
            self.status = Feedback::NoChanges;
            return Ok(());
        }
        self.review = Some(review);
        Ok(())
    }

    fn rebase_draft(&mut self, current: AdvancedPowerPlanTuningReadback) {
        let draft = self.readback.zip(self.values).map(|(before, draft)| {
            let before = before.writable();
            let observed = current.writable();
            AdvancedPowerPlanTuningSourceValues {
                ac: recover_tuning_edits(before.ac, draft.ac, observed.ac),
                battery: recover_tuning_edits(before.battery, draft.battery, observed.battery),
            }
        });
        self.set_readback(Some(current));
        if let Some(draft) = draft {
            self.values = Some(draft);
        }
        self.pending_activation = None;
        self.update_dirty();
    }

    fn refresh_after_conflict(&mut self, guid: &str) {
        self.status = match self.service.read_values(guid) {
            Ok(current) => {
                self.rebase_draft(current);
                t!("processor_power.review_refresh_required").into_owned()
            }
            Err(error) => tuning_error_message(&error),
        }
        .into();
    }

    pub(crate) fn is_activation_retry(&self, review: &ApplyReview) -> bool {
        review.requested == review.current.writable()
            && self.pending_activation.as_ref().is_some_and(|pending| {
                pending.guid == review.guid && pending.expected_readback() == review.current
            })
    }

    pub(crate) fn review_origin(&self) -> Option<ApplyOrigin> {
        self.review.as_ref().map(|review| review.origin)
    }

    pub(crate) fn cancel_apply_review(&mut self) {
        self.review = None;
    }

    pub(crate) fn can_restore(&self, plans: &[PowerPlan]) -> bool {
        self.restore_point_for(plans).is_some()
    }

    fn restore_point_for<'a>(
        &self,
        plans: &'a [PowerPlan],
    ) -> Option<(&'a PowerPlan, RestorePoint)> {
        if self.dirty || self.has_invalid_inputs() || self.review.is_some() {
            return None;
        }
        let plan = self.selected_plan(plans)?;
        let point = *self.restore_points.get(&plan.guid)?;
        (self.readback == Some(point.applied)).then_some((plan, point))
    }

    fn review_restore(&mut self, plans: &[PowerPlan]) -> Result<(), String> {
        let Some((plan, point)) = self.restore_point_for(plans) else {
            return Ok(());
        };
        let current = self
            .service
            .read_values(&plan.guid)
            .map_err(|error| tuning_error_message(&error))?;
        if current != point.applied {
            self.set_readback(Some(current));
            return Err(t!("processor_power.restore_values_changed").to_string());
        }
        self.review = Some(ApplyReview {
            guid: plan.guid.clone(),
            name: plan.name.clone(),
            current,
            requested: point.previous.writable(),
            origin: ApplyOrigin::Restore,
        });
        Ok(())
    }

    fn remember_verified_write(
        &mut self,
        review: &ApplyReview,
        actual: AdvancedPowerPlanTuningReadback,
    ) -> bool {
        if review.origin == ApplyOrigin::Restore {
            if !self
                .restore_points
                .get(&review.guid)
                .is_some_and(|point| actual == point.previous)
            {
                return false;
            }
            self.restore_points.remove(&review.guid);
        } else if actual != review.current {
            match RestorePoint::capture(review.current, actual) {
                Some(point) => {
                    self.restore_points.insert(review.guid.clone(), point);
                }
                None => {
                    self.restore_points.remove(&review.guid);
                }
            }
        }
        true
    }

    fn take_applicable_review(&mut self, plans: &[PowerPlan]) -> Option<ApplyReview> {
        if let Some(error) = self.validation_error() {
            self.cancel_apply_review();
            self.status = error.into();
            return None;
        }
        let review = self.review.take()?;
        let restoring = review.origin == ApplyOrigin::Restore;
        let draft_matches = if restoring {
            !self.dirty
                && self.readback == Some(review.current)
                && self.restore_points.get(&review.guid).is_some_and(|point| {
                    point.applied == review.current && point.previous.writable() == review.requested
                })
        } else {
            self.values.is_some_and(|draft| {
                ApplyReview::request(review.current, draft) == review.requested
            })
        };
        if self.target.as_ref() != Some(&review.guid) || !draft_matches {
            self.status = t!("processor_power.review_stale").to_string().into();
            return None;
        }
        if self.selected_plan(plans).is_none() {
            self.status = t!("common.selected_plan_unavailable").to_string().into();
            return None;
        }
        Some(review)
    }

    pub(crate) fn preflight_save(&mut self, plans: &[PowerPlan]) -> bool {
        let Some(review) = self.take_applicable_review(plans) else {
            return false;
        };
        match self
            .service
            .validate_reviewed_values(&review.guid, review.current, review.requested)
        {
            Ok(()) => {
                self.review = Some(review);
                true
            }
            Err(AdvancedPowerPlanTuningError::ValuesChanged) => {
                self.refresh_after_conflict(&review.guid);
                false
            }
            Err(error) => {
                self.status = tuning_error_message(&error).into();
                false
            }
        }
    }

    pub(crate) fn confirm_apply(&mut self, plans: &[PowerPlan]) -> bool {
        let Some(review) = self.take_applicable_review(plans) else {
            return false;
        };
        let retry = self.is_activation_retry(&review);
        let restoring = review.origin == ApplyOrigin::Restore;
        let outcome =
            match self
                .service
                .apply_reviewed_values(&review.guid, review.current, review.requested)
            {
                Ok(outcome) => outcome,
                Err(AdvancedPowerPlanTuningError::ValuesChanged) => {
                    if restoring {
                        self.set_readback(self.service.read_values(&review.guid).ok());
                        self.status = t!("processor_power.restore_values_changed")
                            .to_string()
                            .into();
                    } else {
                        self.refresh_after_conflict(&review.guid);
                    }
                    return false;
                }
                Err(error) => {
                    self.status = tuning_error_message(&error).into();
                    return false;
                }
            };
        // A failed native apply may leave the earlier stored values awaiting activation.
        let pending = self.pending_activation.take().filter(|_| {
            retry
                || matches!(
                    outcome.error.as_ref(),
                    Some(
                        AdvancedPowerPlanTuningApplyError::Apply(_)
                            | AdvancedPowerPlanTuningApplyError::ApplyAndReadback { .. }
                    )
                )
        });
        let original = pending.as_ref().filter(|_| retry).unwrap_or(&review);
        let restoring = original.origin == ApplyOrigin::Restore;
        let activation_failed = outcome
            .error
            .as_ref()
            .is_some_and(AdvancedPowerPlanTuningApplyError::failed_to_refresh_active_plan);
        let write_completed = matches!(
            outcome.error,
            Some(AdvancedPowerPlanTuningApplyError::Readback(_))
        );
        self.set_readback(outcome.actual_values);
        if !restoring && !outcome.applied {
            self.values = self.readback.map(|actual| review.recover_draft(actual));
        }
        let mismatch_summary = if restoring {
            "processor_power.restore_not_verified"
        } else {
            "processor_power.apply_not_verified"
        };
        let error = match (outcome.error, self.readback) {
            (Some(error), _) => Some(tuning_apply_error_message(&error, mismatch_summary)),
            (None, Some(actual))
                if (!retry || actual == original.expected_readback())
                    && self.remember_verified_write(original, actual) =>
            {
                None
            }
            (None, _) => Some(t!(mismatch_summary).to_string()),
        };
        if let Some(mut message) = error {
            let expected = if restoring {
                self.restore_points
                    .get(&original.guid)
                    .map(|point| point.previous)
            } else if retry {
                Some(original.expected_readback())
            } else {
                self.readback
                    .map(|actual| actual.with_requested(review.requested))
            };
            if let Some((expected, actual)) = expected.zip(self.readback) {
                append_readback_differences(&mut message, expected, actual);
            }
            if self.readback.is_none()
                && (!restoring || retry || activation_failed || write_completed)
            {
                self.pending_activation = pending;
                let recovery = if write_completed {
                    ReadbackRecovery::VerifyWrite
                } else if activation_failed && !retry {
                    ReadbackRecovery::RetryActivation
                } else {
                    ReadbackRecovery::Draft
                };
                self.unverified_apply = Some(UnverifiedApply { review, recovery });
            } else if (activation_failed || retry)
                && self.readback == Some(original.expected_readback())
            {
                self.pending_activation = if retry { pending } else { Some(review) };
            } else {
                self.pending_activation =
                    pending.filter(|previous| self.readback == Some(previous.expected_readback()));
            }
            self.update_dirty();
            self.set_failure(message);
            return false;
        }
        self.update_dirty();
        self.status = if restoring {
            Feedback::Restored(review.name)
        } else {
            Feedback::Applied(review.name)
        };
        true
    }
    pub(crate) fn update(
        &mut self,
        settings: &mut SettingsEditor,
        plans: &[PowerPlan],
        message: Message,
    ) {
        match message {
            Message::Plan(guid) => {
                if self
                    .target
                    .as_ref()
                    .is_some_and(|target| target.eq_ignore_ascii_case(&guid))
                {
                    return;
                }
                if self.dirty || self.has_invalid_inputs() {
                    self.set_failure(t!("processor_power.save_before_changing_plan").into_owned());
                } else if let Some(plan) =
                    tuning_plans(plans).find(|plan| plan.guid.eq_ignore_ascii_case(&guid))
                {
                    self.select_plan(Some(plan));
                }
            }
            Message::ReviewRestore => {
                if let Err(error) = self.review_restore(plans) {
                    self.status = error.into();
                }
            }
            Message::ValueText(source, field, raw) => {
                let Some(values) = self.values.as_mut() else {
                    return;
                };
                let values = source_values(values, source);
                if matches!(field, Field::EnergyPreference)
                    && values.energy_performance_preference.is_none()
                {
                    return;
                }
                let Some(value) = self.invalid_percentages[source as usize].edit(field, raw) else {
                    return;
                };
                set_field(values, field, value);
                self.update_dirty();
            }
            Message::Boost(source, value) => {
                if let Some(values) = self.values.as_mut() {
                    if let Some(current) =
                        source_values(values, source).processor.boost_mode.as_mut()
                    {
                        *current = value;
                        self.update_dirty();
                    }
                }
            }
            Message::Load(source, choice) => {
                if let Some(values) = self.values.as_mut() {
                    self.invalid_percentages[source as usize] = Default::default();
                    let current = source_values(values, source);
                    *current = preset_values(choice.1, *current);
                    self.selected_presets[source as usize] = Some(choice);
                    self.update_dirty();
                }
            }
            Message::Scheduling(source, field, value) => {
                if let Some(values) = self.values.as_mut() {
                    if let Some(current) =
                        scheduling_field(source_values(values, source), field).as_mut()
                    {
                        *current = value;
                        self.update_dirty();
                    }
                }
            }
            Message::OpenPreset(source, target) => {
                let (name, values) = match target {
                    PresetTarget::BuiltIn(p) => (
                        preset_label(p),
                        AdvancedPowerPlanTuningValues::for_preset(p),
                    ),
                    PresetTarget::CustomPreview(i) | PresetTarget::Custom(Some(i)) => {
                        let Some(p) = settings.global().advanced_power_plan_tuning_presets.get(i)
                        else {
                            return;
                        };
                        (p.name.clone(), p.values.normalized())
                    }
                    PresetTarget::Custom(None) => {
                        let balanced = AdvancedPowerPlanTuningValues::for_preset(
                            ProcessorPowerPreset::Balanced,
                        );
                        let values = self.values.map_or(balanced, |values| {
                            let values = match source {
                                Source::Ac => values.ac,
                                Source::Battery => values.battery,
                            };
                            values.with_boost_mode(
                                values
                                    .processor
                                    .boost_mode
                                    .unwrap_or(balanced.processor.boost_mode),
                            )
                        });
                        (String::new(), values)
                    }
                };
                self.preset = Some(PresetEditor {
                    target,
                    name,
                    values,
                    invalid_percentages: Default::default(),
                });
            }
            Message::PresetName(v) => {
                if let Some(p) = self
                    .preset
                    .as_mut()
                    .filter(|p| matches!(p.target, PresetTarget::Custom(_)))
                {
                    p.name = v;
                }
            }
            Message::PresetValueText(field, raw) => {
                if let Some(p) = self
                    .preset
                    .as_mut()
                    .filter(|p| matches!(p.target, PresetTarget::Custom(_)))
                {
                    if matches!(field, Field::EnergyPreference) && raw.is_empty() {
                        p.invalid_percentages.0[field as usize] = None;
                        p.values.energy_performance_preference = None;
                    } else if let Some(value) = p.invalid_percentages.edit(field, raw) {
                        set_field(&mut p.values, field, value);
                    }
                }
            }
            Message::PresetBoost(v) => {
                if let Some(p) = self
                    .preset
                    .as_mut()
                    .filter(|p| matches!(p.target, PresetTarget::Custom(_)))
                {
                    p.values.processor.boost_mode = v;
                }
            }
            Message::PresetScheduling(field, value) => {
                if let Some(preset) = self
                    .preset
                    .as_mut()
                    .filter(|p| matches!(p.target, PresetTarget::Custom(_)))
                {
                    *scheduling_field(&mut preset.values, field) = value;
                }
            }
            Message::SavePreset => {
                let Some(p) = &self.preset else {
                    return;
                };
                let PresetTarget::Custom(index) = p.target else {
                    return;
                };
                let presets = &settings.global().advanced_power_plan_tuning_presets;
                if !p.can_save(presets, index) || index.is_some_and(|i| i >= presets.len()) {
                    return;
                }
                let value = AdvancedPowerPlanTuningPreset {
                    name: p.name.trim().to_string(),
                    values: p.values.normalized(),
                };
                settings.edit_global(|settings| {
                    let presets = &mut settings.advanced_power_plan_tuning_presets;
                    match index {
                        Some(i) => presets[i] = value,
                        None => presets.push(value),
                    }
                });
                self.preset = None;
            }
            Message::ClosePreset => self.preset = None,
            Message::Remove(i) => {
                if i < settings.global().advanced_power_plan_tuning_presets.len() {
                    settings.edit_global(|settings| {
                        settings.advanced_power_plan_tuning_presets.remove(i);
                    });
                    self.preset = None;
                }
            }
        }
    }
}

pub(crate) const BUILT_INS: [ProcessorPowerPreset; 3] = [
    ProcessorPowerPreset::Performance,
    ProcessorPowerPreset::Balanced,
    ProcessorPowerPreset::Saver,
];
fn tuning_error_message(error: &AdvancedPowerPlanTuningError) -> String {
    let (key, detail) = match error {
        AdvancedPowerPlanTuningError::ReadValues(detail) => {
            ("processor_power.read_values_failed", detail)
        }
        AdvancedPowerPlanTuningError::ReadPersonality(detail) => {
            ("processor_power.read_personality_failed", detail)
        }
        AdvancedPowerPlanTuningError::ValuesChanged => {
            return t!("processor_power.review_refresh_required").into_owned();
        }
        AdvancedPowerPlanTuningError::SettingUnavailable => {
            return t!("processor_power.requested_setting_unavailable").into_owned();
        }
    };
    t!(key, detail = detail).into_owned()
}

fn tuning_apply_error_message(
    error: &AdvancedPowerPlanTuningApplyError,
    mismatch_summary: &'static str,
) -> String {
    match error {
        AdvancedPowerPlanTuningApplyError::Apply(error) => tuning_stage_error_message(error),
        AdvancedPowerPlanTuningApplyError::Readback(error) => t!(
            "processor_power.write_readback_failed",
            detail = tuning_error_message(error)
        )
        .into_owned(),
        AdvancedPowerPlanTuningApplyError::Verification => t!(mismatch_summary).into_owned(),
        AdvancedPowerPlanTuningApplyError::ApplyAndReadback { apply, readback } => format!(
            "{}\n{}",
            tuning_stage_error_message(apply),
            tuning_error_message(readback)
        ),
    }
}

fn tuning_stage_error_message(error: &ProcessorPowerApplyError) -> String {
    use crate::power::powercfg::ProcessorPowerApplyStage::*;

    let ProcessorPowerApplyError::Stage { stage, detail } = error else {
        return t!("common.selected_plan_unavailable").into_owned();
    };
    let (source, setting) = match stage {
        ValidatePlan => {
            return t!("processor_power.validate_plan_failed", detail = detail).into_owned();
        }
        QueryActivePlan => {
            return t!("processor_power.query_active_plan_failed", detail = detail).into_owned();
        }
        ReactivatePlan => {
            return t!("processor_power.reactivate_plan_failed", detail = detail).into_owned();
        }
        AcCoreParkingMinimum => (Source::Ac, "processor_power.core_parking_min"),
        BatteryCoreParkingMinimum => (Source::Battery, "processor_power.core_parking_min"),
        AcPerformanceMinimum => (Source::Ac, "processor_power.processor_min"),
        BatteryPerformanceMinimum => (Source::Battery, "processor_power.processor_min"),
        AcPerformanceMaximum => (Source::Ac, "processor_power.processor_max"),
        BatteryPerformanceMaximum => (Source::Battery, "processor_power.processor_max"),
        AcEnergyPerformancePreference => (Source::Ac, ENERGY_PREFERENCE_LABEL),
        BatteryEnergyPerformancePreference => (Source::Battery, ENERGY_PREFERENCE_LABEL),
        AcBoostPolicy => (Source::Ac, "processor_power.boost_policy"),
        BatteryBoostPolicy => (Source::Battery, "processor_power.boost_policy"),
        AcBoostMode => (Source::Ac, "processor_power.boost_mode"),
        BatteryBoostMode => (Source::Battery, "processor_power.boost_mode"),
        AcSchedulingPolicy => (Source::Ac, "processor_power.scheduling_policy"),
        BatterySchedulingPolicy => (Source::Battery, "processor_power.scheduling_policy"),
        AcShortSchedulingPolicy => (Source::Ac, "processor_power.short_scheduling_policy"),
        BatteryShortSchedulingPolicy => {
            (Source::Battery, "processor_power.short_scheduling_policy")
        }
    };
    t!(
        "processor_power.write_setting_failed",
        source = t!(source.label()),
        setting = t!(setting),
        detail = detail
    )
    .into_owned()
}

fn source_values(
    values: &mut AdvancedPowerPlanTuningSourceValues,
    source: Source,
) -> &mut EditableTuningValues {
    match source {
        Source::Ac => &mut values.ac,
        Source::Battery => &mut values.battery,
    }
}
fn preset_matches(preset: AdvancedPowerPlanTuningValues, actual: EditableTuningValues) -> bool {
    preset_values(preset, actual) == actual
}

fn preset_values(
    preset: AdvancedPowerPlanTuningValues,
    current: EditableTuningValues,
) -> EditableTuningValues {
    let preset = preset.normalized();
    with_supported_settings(
        preset.with_boost_mode(Some(preset.processor.boost_mode)),
        current,
    )
}

fn with_supported_settings(
    mut draft: EditableTuningValues,
    current: EditableTuningValues,
) -> EditableTuningValues {
    draft.processor.boost_mode = current
        .processor
        .boost_mode
        .map(|mode| draft.processor.boost_mode.unwrap_or(mode));
    draft.energy_performance_preference = current
        .energy_performance_preference
        .map(|value| draft.energy_performance_preference.unwrap_or(value));
    draft.scheduling_policy = current
        .scheduling_policy
        .map(|value| draft.scheduling_policy.unwrap_or(value));
    draft.short_scheduling_policy = current
        .short_scheduling_policy
        .map(|value| draft.short_scheduling_policy.unwrap_or(value));
    draft
}

fn recover_tuning_edits(
    original: EditableTuningValues,
    requested: EditableTuningValues,
    current: EditableTuningValues,
) -> EditableTuningValues {
    fn retain_edit<T: Eq>(before: T, after: T, actual: T) -> T {
        if before == after {
            actual
        } else {
            after
        }
    }

    let mut draft = current;
    for ((field, _, before), (_, _, after)) in fields(original.processor)
        .into_iter()
        .zip(fields(requested.processor))
    {
        if before != after {
            set_field(&mut draft, field, after);
        }
    }
    draft.processor.boost_mode = retain_edit(
        original.processor.boost_mode,
        requested.processor.boost_mode,
        current.processor.boost_mode,
    );
    draft.energy_performance_preference = retain_edit(
        original.energy_performance_preference,
        requested.energy_performance_preference,
        current.energy_performance_preference,
    );
    draft.scheduling_policy = retain_edit(
        original.scheduling_policy,
        requested.scheduling_policy,
        current.scheduling_policy,
    );
    draft.short_scheduling_policy = retain_edit(
        original.short_scheduling_policy,
        requested.short_scheduling_policy,
        current.short_scheduling_policy,
    );
    with_supported_settings(draft, current)
}

pub(crate) fn scheduling_fields<B>(
    values: AdvancedPowerPlanTuningValues<B>,
) -> [(
    SchedulingField,
    &'static str,
    Option<ProcessorSchedulingPolicy>,
); 2] {
    [
        (
            SchedulingField::LongRunning,
            "processor_power.scheduling_policy",
            values.scheduling_policy,
        ),
        (
            SchedulingField::ShortRunning,
            "processor_power.short_scheduling_policy",
            values.short_scheduling_policy,
        ),
    ]
}

fn scheduling_field<B>(
    values: &mut AdvancedPowerPlanTuningValues<B>,
    field: SchedulingField,
) -> &mut Option<ProcessorSchedulingPolicy> {
    match field {
        SchedulingField::LongRunning => &mut values.scheduling_policy,
        SchedulingField::ShortRunning => &mut values.short_scheduling_policy,
    }
}

pub(crate) fn show_setting_readback<T, R>(
    readback: PowerSettingReadback<T>,
    known: impl FnOnce(T) -> R,
    unavailable: impl FnOnce(String) -> R,
) -> R {
    let status = match readback {
        PowerSettingReadback::Known(value) => return known(value),
        PowerSettingReadback::Missing => t!("processor_power.setting_missing"),
        PowerSettingReadback::Unreadable => t!("processor_power.setting_unreadable"),
        PowerSettingReadback::Unknown(value) => {
            t!("processor_power.setting_unknown", value = value)
        }
    };
    unavailable(status.to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SchedulingChoice(pub(crate) Option<ProcessorSchedulingPolicy>);
impl std::fmt::Display for SchedulingChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&t!(match self.0 {
            None => "processor_power.keep_scheduling_policy",
            Some(ProcessorSchedulingPolicy::AllProcessors) => "processor_power.schedule_all",
            Some(ProcessorSchedulingPolicy::PerformanceProcessors) =>
                "processor_power.schedule_performance",
            Some(ProcessorSchedulingPolicy::PreferPerformanceProcessors) =>
                "processor_power.schedule_prefer_performance",
            Some(ProcessorSchedulingPolicy::EfficiencyProcessors) =>
                "processor_power.schedule_efficiency",
            Some(ProcessorSchedulingPolicy::PreferEfficiencyProcessors) =>
                "processor_power.schedule_prefer_efficiency",
            Some(ProcessorSchedulingPolicy::Automatic) => "processor_power.schedule_automatic",
        }))
    }
}

pub(crate) fn fields<B>(v: ProcessorPowerValues<B>) -> [(Field, &'static str, u32); 4] {
    [
        (
            Field::Parking,
            "processor_power.core_parking_min",
            v.core_parking_min,
        ),
        (
            Field::Minimum,
            "processor_power.processor_min",
            v.performance_min,
        ),
        (
            Field::Maximum,
            "processor_power.processor_max",
            v.performance_max,
        ),
        (Field::Boost, "processor_power.boost_policy", v.boost_policy),
    ]
}

fn readback_changes(
    before: AdvancedPowerPlanTuningReadback,
    after: AdvancedPowerPlanTuningReadback,
    source: Source,
) -> impl Iterator<Item = (&'static str, String, String)> {
    let (before, after) = match source {
        Source::Ac => (before.ac, after.ac),
        Source::Battery => (before.battery, after.battery),
    };
    let percentages = fields(before.processor)
        .into_iter()
        .zip(fields(after.processor))
        .filter(|((_, _, before), (_, _, after))| before != after)
        .map(|((_, label, before), (_, _, after))| {
            (label, format!("{before}%"), format!("{after}%"))
        });
    let scheduling_label = |policy| SchedulingChoice(Some(policy)).to_string();
    percentages.chain(
        [
            readback_setting_change(
                ENERGY_PREFERENCE_LABEL,
                before.energy_performance_preference,
                after.energy_performance_preference,
                |value| format!("{}%", u32::from(value)),
            ),
            readback_setting_change(
                "processor_power.boost_mode",
                before.processor.boost_mode,
                after.processor.boost_mode,
                |mode| BoostChoice(mode).to_string(),
            ),
            readback_setting_change(
                "processor_power.scheduling_policy",
                before.scheduling_policy,
                after.scheduling_policy,
                scheduling_label,
            ),
            readback_setting_change(
                "processor_power.short_scheduling_policy",
                before.short_scheduling_policy,
                after.short_scheduling_policy,
                scheduling_label,
            ),
        ]
        .into_iter()
        .flatten(),
    )
}

fn readback_setting_change<T: Eq>(
    label: &'static str,
    before: PowerSettingReadback<T>,
    after: PowerSettingReadback<T>,
    known: impl Fn(T) -> String,
) -> Option<(&'static str, String, String)> {
    (before != after).then(|| {
        let value = |status| show_setting_readback(status, &known, std::convert::identity);
        (label, value(before), value(after))
    })
}

fn append_readback_differences(
    message: &mut String,
    expected: AdvancedPowerPlanTuningReadback,
    actual: AdvancedPowerPlanTuningReadback,
) {
    for source in [Source::Ac, Source::Battery] {
        for (setting, requested, actual) in readback_changes(expected, actual, source) {
            message.push('\n');
            message.push_str(&t!(
                "processor_power.readback_difference",
                source = t!(source.label()),
                setting = t!(setting),
                requested = requested,
                actual = actual
            ));
        }
    }
}
fn set_field<B>(values: &mut AdvancedPowerPlanTuningValues<B>, field: Field, value: u32) {
    let value = value.min(100);
    match field {
        Field::Parking => values.processor.core_parking_min = value,
        Field::Minimum => values.processor.performance_min = value,
        Field::Maximum => values.processor.performance_max = value,
        Field::Boost => values.processor.boost_policy = value,
        Field::EnergyPreference => {
            values.energy_performance_preference =
                EnergyPerformancePreference::try_from(value).ok();
        }
    }
}
pub(crate) fn valid_name(
    presets: &[AdvancedPowerPlanTuningPreset],
    index: Option<usize>,
    name: &str,
) -> bool {
    !name.trim().is_empty()
        && !presets
            .iter()
            .enumerate()
            .any(|(i, p)| Some(i) != index && p.name.trim().eq_ignore_ascii_case(name.trim()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PresetChoice(pub(crate) String, pub(crate) AdvancedPowerPlanTuningValues);
impl std::fmt::Display for PresetChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BoostChoice(pub(crate) ProcessorBoostMode);
impl std::fmt::Display for BoostChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&processor_boost_mode_label(self.0))
    }
}
pub(crate) fn preset_label(p: ProcessorPowerPreset) -> String {
    t!(match p {
        ProcessorPowerPreset::Performance => "processor_power.performance",
        ProcessorPowerPreset::Balanced => "processor_power.balanced",
        ProcessorPowerPreset::Saver => "processor_power.saver",
    })
    .to_string()
}

fn processor_boost_mode_label(mode: ProcessorBoostMode) -> Cow<'static, str> {
    rust_i18n::t!(match mode {
        ProcessorBoostMode::Disabled => "processor_power.boost_disabled",
        ProcessorBoostMode::Enabled => "processor_power.boost_enabled",
        ProcessorBoostMode::Aggressive => "processor_power.boost_aggressive",
        ProcessorBoostMode::EfficientEnabled => "processor_power.boost_efficient_enabled",
        ProcessorBoostMode::EfficientAggressive => "processor_power.boost_efficient_aggressive",
        ProcessorBoostMode::AggressiveAtGuaranteed =>
            "processor_power.boost_aggressive_at_guaranteed",
        ProcessorBoostMode::EfficientAggressiveAtGuaranteed => {
            "processor_power.boost_efficient_aggressive_at_guaranteed"
        }
    })
}

#[cfg(test)]
mod tests;
