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
    Message(String),
    ReadbackRequired(String),
    Loaded(String),
    NoChanges,
    Applied(String),
    Restored(String),
}

impl From<String> for Feedback {
    fn from(message: String) -> Self {
        Self::Message(message)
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

#[derive(Default)]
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
pub(crate) struct PresetEditor {
    pub(crate) target: PresetTarget,
    pub(crate) name: String,
    pub(crate) values: AdvancedPowerPlanTuningValues,
    pub(crate) invalid_percentages: InvalidPercentages,
}

impl PresetEditor {
    fn has_inverted_range(&self) -> bool {
        self.values.processor.performance_max < self.values.processor.performance_min
    }

    pub(crate) fn can_save(
        &self,
        presets: &[AdvancedPowerPlanTuningPreset],
        index: Option<usize>,
    ) -> bool {
        valid_name(presets, index, &self.name)
            && !self.invalid_percentages.any()
            && !self.has_inverted_range()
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
    Refresh,
    ReviewRestore,
    #[cfg(feature = "iced-ui")]
    ConfirmApply,
    #[cfg(any(test, feature = "iced-ui"))]
    CancelApply,
    ValueText(Source, Field, String),
    Boost(Source, ProcessorBoostMode),
    Scheduling(Source, SchedulingField, ProcessorSchedulingPolicy),
    Load(Source, PresetChoice),
    OpenPreset(PresetTarget),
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
            Feedback::Message(message) => Cow::Borrowed(message),
            Feedback::ReadbackRequired(error) => t!(
                "processor_power.refresh_unverified_apply",
                error = error.as_str()
            ),
            Feedback::Loaded(plan) => t!("processor_power.loaded_values", plan = plan.as_str()),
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

    pub(crate) fn has_invalid_inputs(&self) -> bool {
        self.invalid_percentages.iter().any(InvalidPercentages::any)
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
                self.status = Feedback::Loaded(plan.name.clone());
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
                self.status = t!("processor_power.review_refresh_required")
                    .to_string()
                    .into();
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
                    self.status = if restoring {
                        self.set_readback(self.service.read_values(&review.guid).ok());
                        t!("processor_power.restore_values_changed").to_string()
                    } else {
                        t!("processor_power.review_refresh_required").to_string()
                    }
                    .into();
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
            Message::Refresh => self.refresh(plans),
            Message::ReviewRestore => {
                if let Err(error) = self.review_restore(plans) {
                    self.status = error.into();
                }
            }
            #[cfg(feature = "iced-ui")]
            Message::ConfirmApply => {
                self.confirm_apply(plans);
            }
            #[cfg(any(test, feature = "iced-ui"))]
            Message::CancelApply => self.cancel_apply_review(),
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
            Message::OpenPreset(target) => {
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
                            values.ac.with_boost_mode(
                                values
                                    .ac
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
mod tests {
    use super::*;

    fn test_settings() -> SettingsEditor {
        SettingsEditor::with_settings(crate::config::Settings::default())
    }

    fn saved_presets(settings: &SettingsEditor) -> &[AdvancedPowerPlanTuningPreset] {
        &settings.global().advanced_power_plan_tuning_presets
    }

    #[test]
    fn energy_preference_is_reviewed_per_source_and_preset_can_keep_current() {
        let preset = AdvancedPowerPlanTuningValues::for_preset(ProcessorPowerPreset::Balanced);
        let mut readback = AdvancedPowerPlanTuningReadback::from(
            AdvancedPowerPlanTuningSourceValues::same(preset),
        );
        let initial = 45.try_into().unwrap();
        readback.ac.energy_performance_preference = PowerSettingReadback::Known(initial);
        readback.battery.energy_performance_preference = PowerSettingReadback::Missing;
        let mut editor = Editor::default();
        editor.set_readback(Some(readback));
        let mut settings = test_settings();

        editor.update(
            &mut settings,
            &[],
            Message::ValueText(Source::Battery, Field::EnergyPreference, "65".into()),
        );
        assert_eq!(editor.values, Some(readback.writable()));
        editor.update(
            &mut settings,
            &[],
            Message::ValueText(Source::Ac, Field::EnergyPreference, "65".into()),
        );
        assert!(editor.dirty);
        let staged = editor.values.unwrap().ac;
        assert_eq!(preset_values(preset, staged), staged);
        let requested = ApplyReview::request(readback, editor.values.unwrap());
        let actual = readback.with_requested(requested);
        assert_eq!(
            readback_changes(readback, actual, Source::Ac).collect::<Vec<_>>(),
            [(ENERGY_PREFERENCE_LABEL, "45%".into(), "65%".into())]
        );
        assert_eq!(actual.battery, readback.battery);
        assert!(RestorePoint::capture(readback, actual).is_some());

        editor.update(
            &mut settings,
            &[],
            Message::OpenPreset(PresetTarget::Custom(None)),
        );
        editor.update(
            &mut settings,
            &[],
            Message::PresetValueText(Field::EnergyPreference, String::new()),
        );
        assert!(editor
            .preset
            .as_ref()
            .unwrap()
            .values
            .energy_performance_preference
            .is_none());
    }

    #[test]
    fn inverted_processor_ranges_block_review_until_corrected() {
        for source in [Source::Ac, Source::Battery] {
            let plans = [tuning_retry_plan()];
            let (service, store) = AdvancedPowerPlanTuningService::fake(tuning_retry_baseline());
            let mut editor = Editor {
                service,
                ..Default::default()
            };
            editor.ensure_plan(&plans);
            let mut settings = test_settings();
            for (field, value) in [(Field::Minimum, "90"), (Field::Maximum, "10")] {
                editor.update(
                    &mut settings,
                    &plans,
                    Message::ValueText(source, field, value.into()),
                );
            }
            assert_eq!(
                editor.review_apply(&plans, ApplyOrigin::Save),
                Err(processor_range_error(90))
            );
            assert!(editor.review.is_none());
            editor.update(
                &mut settings,
                &plans,
                Message::ValueText(source, Field::Maximum, "90".into()),
            );
            assert!(editor.review_apply(&plans, ApplyOrigin::Save).is_ok());
            assert!(store.requests().is_empty());
        }
    }

    #[test]
    fn power_source_controls_preserve_independent_drafts() {
        let mut editor = Editor::default();
        editor.set_readback(Some(tuning_retry_baseline()));
        let mut settings = test_settings();
        for message in [
            Message::ValueText(Source::Ac, Field::Parking, "43".into()),
            Message::ValueText(Source::Battery, Field::Boost, "101".into()),
        ] {
            editor.update(&mut settings, &[], message);
        }
        assert_eq!(editor.values.unwrap().ac.processor.core_parking_min, 43);
        assert_eq!(
            editor.invalid_percentages[Source::Battery as usize].draft(Field::Boost),
            Some("101")
        );
        assert!(!editor.invalid_percentages[Source::Ac as usize].any());
        assert!(editor.validation_error().is_some());
    }

    #[test]
    fn invalid_percentages_block_review_and_confirmation_until_resolved_or_reset() {
        let values = AdvancedPowerPlanTuningValues::for_preset(ProcessorPowerPreset::Balanced);
        let current: AdvancedPowerPlanTuningReadback =
            AdvancedPowerPlanTuningSourceValues::same(values).into();
        let mut editor = Editor {
            target: Some("missing-plan".into()),
            readback: Some(current),
            values: Some(current.writable()),
            ..Default::default()
        };
        let mut settings = test_settings();
        editor.update(
            &mut settings,
            &[],
            Message::ValueText(Source::Ac, Field::Parking, "".into()),
        );
        editor.update(
            &mut settings,
            &[],
            Message::ValueText(Source::Battery, Field::Boost, "101".into()),
        );
        editor.ensure_plan(&[]);
        assert!(
            editor.has_invalid_inputs(),
            "navigation must preserve the draft"
        );
        assert!(!editor.dirty);
        assert_eq!(editor.values, Some(current.writable()));
        assert_eq!(
            editor.invalid_percentages[0].draft(Field::Parking),
            Some("")
        );
        let error = t!("processor_power.invalid_percentage").to_string();
        assert_eq!(
            editor.review_apply(&[], ApplyOrigin::Save),
            Err(error.clone())
        );
        editor.review = Some(ApplyReview {
            guid: "missing-plan".into(),
            name: "Fixture".into(),
            current,
            requested: current.writable(),
            origin: ApplyOrigin::Save,
        });
        assert!(!editor.confirm_apply(&[]));
        assert!(editor.review.is_none());
        assert_eq!(editor.status(), error);
        editor.update(
            &mut settings,
            &[],
            Message::ValueText(Source::Ac, Field::Parking, "0".into()),
        );
        assert!(!editor.invalid_percentages[0].any());
        assert!(editor.invalid_percentages[1].any());
        editor.update(
            &mut settings,
            &[],
            Message::Load(Source::Battery, PresetChoice("Balanced".into(), values)),
        );
        assert!(!editor.has_invalid_inputs());
        let invalidate = |editor: &mut Editor| {
            editor.update(
                &mut test_settings(),
                &[],
                Message::ValueText(Source::Ac, Field::Parking, "".into()),
            );
        };
        invalidate(&mut editor);
        editor.discard_editor();
        assert!(!editor.has_invalid_inputs());
        invalidate(&mut editor);
        editor.set_readback(Some(current));
        assert!(!editor.has_invalid_inputs());
        invalidate(&mut editor);
        editor.refresh(&[]);
        assert!(editor.has_invalid_inputs());
        assert_eq!(editor.target.as_deref(), Some("missing-plan"));
        assert_eq!(editor.readback, Some(current));
        assert_eq!(editor.values, Some(current.writable()));
        assert_eq!(editor.status(), t!("common.selected_plan_unavailable"));
        editor.discard_values(&[]);
        assert!(!editor.has_invalid_inputs());
        assert!(editor.values.is_none());
        assert!(editor.target.is_none());
    }

    #[test]
    fn invalid_preset_values_refuse_save_without_changing_the_page_draft() {
        let mut editor = Editor::default();
        let mut settings = test_settings();
        editor.update(
            &mut settings,
            &[],
            Message::OpenPreset(PresetTarget::Custom(None)),
        );
        editor.update(&mut settings, &[], Message::PresetName("Fixture".into()));
        editor.invalid_percentages[0].edit(Field::Parking, "".into());
        editor.update(
            &mut settings,
            &[],
            Message::PresetValueText(Field::Boost, "".into()),
        );
        editor.update(&mut settings, &[], Message::SavePreset);
        assert!(saved_presets(&settings).is_empty());
        assert!(editor.preset.is_some());
        for (field, value) in [
            (Field::Boost, "80"),
            (Field::Minimum, "25"),
            (Field::Maximum, "10"),
        ] {
            editor.update(
                &mut settings,
                &[],
                Message::PresetValueText(field, value.into()),
            );
        }
        editor.update(&mut settings, &[], Message::SavePreset);
        assert!(saved_presets(&settings).is_empty());
        assert_eq!(
            editor
                .preset
                .as_ref()
                .unwrap()
                .values
                .processor
                .performance_max,
            10
        );
        editor.update(
            &mut settings,
            &[],
            Message::PresetValueText(Field::Minimum, "10".into()),
        );
        editor.update(&mut settings, &[], Message::SavePreset);
        assert_eq!(
            saved_presets(&settings)[0].values.processor.boost_policy,
            80
        );
        assert_eq!(
            saved_presets(&settings)[0].values.processor.performance_min,
            10
        );
        assert_eq!(
            saved_presets(&settings)[0].values.processor.performance_max,
            10
        );
        assert!(
            editor.has_invalid_inputs(),
            "preset Save must leave the page draft alone"
        );
    }

    #[test]
    fn readback_details_include_requested_values_and_exact_restore_differences() {
        let values = AdvancedPowerPlanTuningSourceValues::same(
            AdvancedPowerPlanTuningValues::for_preset(ProcessorPowerPreset::Balanced),
        );
        let mut previous: AdvancedPowerPlanTuningReadback = values.into();
        previous.ac.scheduling_policy = PowerSettingReadback::Unknown(30);
        let mut actual = previous;
        actual.ac.scheduling_policy = PowerSettingReadback::Unknown(31);
        actual.battery.processor.boost_mode = PowerSettingReadback::Unreadable;

        let battery_difference = t!(
            "processor_power.readback_difference",
            source = t!("power_source.on_battery"),
            setting = t!("processor_power.boost_mode"),
            requested = BoostChoice(ProcessorBoostMode::Enabled).to_string(),
            actual = t!("processor_power.setting_unreadable"),
        );
        let mut apply = String::from("Write failed");
        append_readback_differences(&mut apply, actual.with_requested(values), actual);
        assert_eq!(apply, format!("Write failed\n{battery_difference}"));

        let ac_difference = t!(
            "processor_power.readback_difference",
            source = t!("power_source.plugged_in"),
            setting = t!("processor_power.scheduling_policy"),
            requested = t!("processor_power.setting_unknown", value = 30),
            actual = t!("processor_power.setting_unknown", value = 31),
        );
        let mut restore = t!("processor_power.restore_not_verified").to_string();
        append_readback_differences(&mut restore, previous, actual);
        assert_eq!(
            restore,
            format!(
                "{}\n{ac_difference}\n{battery_difference}",
                t!("processor_power.restore_not_verified")
            ),
        );
    }

    #[test]
    fn review_shows_only_normalized_changes_for_each_power_source() {
        let mut current = AdvancedPowerPlanTuningSourceValues::same(
            AdvancedPowerPlanTuningValues::for_preset(ProcessorPowerPreset::Balanced),
        );
        current.ac.processor.performance_max = 70;
        current.battery.short_scheduling_policy = Some(ProcessorSchedulingPolicy::Automatic);
        let mut draft = current;
        draft.ac.processor.performance_min = 80;
        draft.ac.scheduling_policy = Some(ProcessorSchedulingPolicy::Automatic);
        draft.battery.processor.boost_policy = 35;
        draft.battery.processor.boost_mode = Some(ProcessorBoostMode::Disabled);
        draft.battery.short_scheduling_policy = Some(ProcessorSchedulingPolicy::AllProcessors);
        let mut current: AdvancedPowerPlanTuningReadback = current.into();
        current.ac.scheduling_policy = PowerSettingReadback::Unknown(10);
        current.ac.processor.boost_mode = PowerSettingReadback::Unreadable;
        let review = ApplyReview {
            guid: "plan".into(),
            name: "Balanced".into(),
            current,
            requested: ApplyReview::request(current, draft),
            origin: ApplyOrigin::Save,
        };
        assert_eq!(
            review.changes(Source::Ac).collect::<Vec<_>>(),
            vec![
                ("processor_power.processor_min", "5%".into(), "80%".into()),
                ("processor_power.processor_max", "70%".into(), "80%".into())
            ]
        );
        assert_eq!(
            review
                .changes(Source::Battery)
                .map(|(label, _, _)| label)
                .collect::<Vec<_>>(),
            vec![
                "processor_power.boost_policy",
                "processor_power.boost_mode",
                "processor_power.short_scheduling_policy"
            ]
        );
    }

    #[test]
    fn recovering_reviewed_edits_keeps_concurrent_changes_to_untouched_values() {
        let current = AdvancedPowerPlanTuningSourceValues::same(
            AdvancedPowerPlanTuningValues::for_preset(ProcessorPowerPreset::Balanced),
        );
        let mut requested = current;
        requested.ac.processor.performance_min = 25;
        requested.ac.processor.boost_mode = Some(ProcessorBoostMode::Disabled);
        let review = ApplyReview {
            guid: "plan".into(),
            name: "Balanced".into(),
            current: current.into(),
            requested,
            origin: ApplyOrigin::Save,
        };
        let mut actual = current;
        actual.ac.processor.performance_min = 25;
        actual.battery.processor.performance_min = 30;

        let draft = review.recover_draft(actual.into());
        assert_eq!(draft.ac, requested.ac);
        assert_eq!(draft.battery, actual.battery);
    }

    #[test]
    fn reverted_tuning_inputs_clear_the_draft_without_review() {
        let balanced = AdvancedPowerPlanTuningValues::for_preset(ProcessorPowerPreset::Balanced);
        let mut editor = Editor::default();
        let current = AdvancedPowerPlanTuningSourceValues::same(balanced);
        editor.set_readback(Some(current.into()));
        let mut settings = test_settings();

        for (value, dirty) in [(99, true), (100, false)] {
            editor.update(
                &mut settings,
                &[],
                Message::ValueText(Source::Ac, Field::Maximum, value.to_string()),
            );
            assert_eq!(editor.dirty, dirty);
        }
        assert_eq!(editor.values, Some(current));
        assert!(editor.review_apply(&[], ApplyOrigin::Save).is_ok());
        assert!(editor.review.is_none());
    }

    #[test]
    fn stale_plan_readback_blocks_review_and_preserves_the_battery_draft() {
        let mut baseline: AdvancedPowerPlanTuningReadback =
            AdvancedPowerPlanTuningSourceValues::same(AdvancedPowerPlanTuningValues::for_preset(
                ProcessorPowerPreset::Balanced,
            ))
            .into();
        baseline.ac.scheduling_policy = PowerSettingReadback::Unknown(10);
        let mut draft = baseline.writable();
        draft.battery.processor.boost_policy = 35;
        let mut editor = Editor {
            target: Some("plan".into()),
            readback: Some(baseline),
            values: Some(draft),
            dirty: true,
            ..Default::default()
        };
        let review = |current| ApplyReview {
            guid: "plan".into(),
            name: "Balanced".into(),
            current,
            requested: ApplyReview::request(current, draft),
            origin: ApplyOrigin::Save,
        };
        let mut changed_percentage = baseline;
        changed_percentage.ac.processor.core_parking_min = 75;
        let mut changed_unknown_policy = baseline;
        changed_unknown_policy.ac.scheduling_policy = PowerSettingReadback::Unknown(11);
        assert_eq!(baseline.writable(), changed_unknown_policy.writable());
        for current in [changed_percentage, changed_unknown_policy] {
            assert_eq!(
                editor.begin_apply_review(review(current)).unwrap_err(),
                t!("processor_power.review_refresh_required")
            );
            assert!(editor.review.is_none());
            assert!(editor.dirty);
            assert_eq!(editor.readback, Some(baseline));
            assert_eq!(editor.values, Some(draft));
            assert_eq!(editor.target.as_deref(), Some("plan"));
        }

        editor.begin_apply_review(review(baseline)).unwrap();
        let review = editor.review.unwrap();
        assert_eq!(review.origin, ApplyOrigin::Save);
        assert!(review.changes(Source::Ac).next().is_none());
        assert_eq!(
            review
                .changes(Source::Battery)
                .map(|(label, _, _)| label)
                .collect::<Vec<_>>(),
            ["processor_power.boost_policy"]
        );
    }

    #[test]
    fn apply_requires_current_review_and_cancel_keeps_draft() {
        let current = AdvancedPowerPlanTuningSourceValues::same(
            AdvancedPowerPlanTuningValues::for_preset(ProcessorPowerPreset::Balanced),
        );
        let mut draft = current;
        draft.ac.processor.performance_min = 35;
        let mut editor = Editor {
            target: Some("first-plan".into()),
            values: Some(draft),
            dirty: true,
            ..Default::default()
        };
        assert!(!editor.confirm_apply(&[]));
        let review = || ApplyReview {
            guid: "first-plan".into(),
            name: "Balanced".into(),
            current: current.into(),
            requested: draft,
            origin: ApplyOrigin::Save,
        };

        editor.review = Some(review());
        editor.update(&mut test_settings(), &[], Message::CancelApply);
        assert!(!editor.confirm_apply(&[]));
        assert_eq!(editor.values, Some(draft));
        assert!(editor.dirty);

        editor.review = Some(review());
        editor.target = Some("second-plan".into());
        assert!(!editor.confirm_apply(&[]));
        assert_eq!(editor.status(), t!("processor_power.review_stale"));
        assert_eq!(editor.values, Some(draft));
        assert!(editor.dirty);

        editor.review = Some(review());
        editor.target = Some("first-plan".into());
        editor.values = Some(current);
        assert!(!editor.confirm_apply(&[]));
        assert_eq!(editor.status(), t!("processor_power.review_stale"));
        assert_eq!(editor.values, Some(current));
    }

    #[test]
    fn temporary_adaptive_plan_is_unavailable_for_tuning_even_after_review() {
        let mut plans = [
            PowerPlan {
                guid: "adaptive".into(),
                name: "Winderust Adaptive".into(),
                active: true,
                managed_adaptive: true,
            },
            PowerPlan {
                guid: "saved-plan".into(),
                name: "Saved plan".into(),
                active: false,
                managed_adaptive: false,
            },
        ];
        let mut editor = Editor::default();
        editor.ensure_plan(&plans);
        assert_eq!(editor.selected_plan(&plans), Some(&plans[1]));
        editor.update(
            &mut test_settings(),
            &plans,
            Message::Plan(plans[0].guid.clone()),
        );
        assert_eq!(editor.selected_plan(&plans), Some(&plans[1]));

        let current = AdvancedPowerPlanTuningSourceValues::same(
            AdvancedPowerPlanTuningValues::for_preset(ProcessorPowerPreset::Balanced),
        );
        let mut draft = current;
        draft.ac.processor.core_parking_min = 25;
        let review = ApplyReview {
            guid: plans[1].guid.clone(),
            name: plans[1].name.clone(),
            current: current.into(),
            requested: draft,
            origin: ApplyOrigin::Save,
        };
        editor.dirty = true;
        editor.values = Some(draft);
        editor.review = Some(review);
        plans[1].managed_adaptive = true;
        editor.ensure_plan(&plans);
        assert!(!editor.confirm_apply(&plans));
        assert_eq!(editor.status(), t!("common.selected_plan_unavailable"));
        assert!(editor.review.is_none());
        assert_eq!(editor.values, Some(draft));
        assert!(editor.dirty);

        editor.refresh(&plans);
        assert!(editor.target.is_none() && editor.values.is_none() && !editor.dirty);
    }

    #[test]
    fn late_apply_and_restore_failures_can_be_reviewed_and_retried_without_value_writes() {
        for initial_readback_available in [true, false] {
            retry_late_apply_and_restore_failures(initial_readback_available);
        }
    }

    fn retry_late_apply_and_restore_failures(initial_readback_available: bool) {
        use crate::power::ProcessorPowerApplyStage;

        let readback = |values| {
            if initial_readback_available {
                Ok(values)
            } else {
                Err(AdvancedPowerPlanTuningError::ReadValues(
                    "test failure".into(),
                ))
            }
        };
        let mut before = tuning_retry_baseline();
        before.ac.scheduling_policy = PowerSettingReadback::Unknown(10);
        let mut after = before;
        after.battery.processor.performance_max = 80;
        let plans = [tuning_retry_plan()];
        let (service, store) = AdvancedPowerPlanTuningService::fake(before);
        let mut editor = Editor {
            service,
            ..Default::default()
        };
        editor.ensure_plan(&plans);
        editor.values = Some(after.writable());
        editor.update_dirty();
        store.set_apply_result(
            Some(ProcessorPowerApplyStage::QueryActivePlan),
            readback(after),
        );
        editor.review_apply(&plans, ApplyOrigin::Save).unwrap();
        assert!(!editor.confirm_apply(&plans));
        assert!(editor.dirty);
        assert_eq!(editor.readback, initial_readback_available.then_some(after));
        assert!(editor.restore_point_for(&plans).is_none());
        if !initial_readback_available {
            assert!(editor.review_apply(&plans, ApplyOrigin::Save).is_err());
            store.set_values(after);
        }

        editor.refresh(&plans);
        editor.review_apply(&plans, ApplyOrigin::Save).unwrap();
        assert_eq!(editor.review_origin(), Some(ApplyOrigin::Save));
        assert!(editor.is_activation_retry(editor.review.as_ref().unwrap()));
        editor.cancel_apply_review();
        assert!(!editor.confirm_apply(&plans));
        assert_eq!(store.requests(), [(before.writable(), after.writable())]);
        assert!(editor.dirty);

        editor.review_apply(&plans, ApplyOrigin::Save).unwrap();
        assert!(editor.preflight_save(&plans));
        store.set_apply_result(None, Ok(after));
        assert!(editor.confirm_apply(&plans));
        assert!(!editor.dirty);
        let (_, point) = editor.restore_point_for(&plans).unwrap();
        assert_eq!(point.previous, before);
        assert_eq!(point.applied, after);

        store.set_apply_result(
            Some(ProcessorPowerApplyStage::ReactivatePlan),
            readback(before),
        );
        editor.review_restore(&plans).unwrap();
        assert_eq!(editor.review_origin(), Some(ApplyOrigin::Restore));
        assert!(!editor.confirm_apply(&plans));
        assert!(editor.dirty);
        assert_eq!(
            editor.readback,
            initial_readback_available.then_some(before)
        );
        assert_eq!(editor.restore_points.len(), 1);
        if !initial_readback_available {
            assert!(editor.review_apply(&plans, ApplyOrigin::Save).is_err());
            store.set_values(before);
            editor.refresh(&plans);
        }

        editor.review_apply(&plans, ApplyOrigin::Save).unwrap();
        assert!(editor.is_activation_retry(editor.review.as_ref().unwrap()));
        store.set_apply_result(None, Ok(before));
        assert!(editor.confirm_apply(&plans));
        assert_eq!(
            editor.status(),
            t!("processor_power.restored_previous", plan = "Balanced")
        );
        assert!(!editor.dirty);
        assert!(editor.restore_points.is_empty());
        assert_eq!(
            store.requests(),
            [
                (before.writable(), after.writable()),
                (after.writable(), after.writable()),
                (after.writable(), before.writable()),
                (before.writable(), before.writable()),
            ]
        );
    }

    #[test]
    fn failed_newer_write_preserves_an_earlier_activation_retry() {
        use crate::power::ProcessorPowerApplyStage::{BatteryPerformanceMaximum, ReactivatePlan};

        let before = tuning_retry_baseline();
        let mut stored = before;
        stored.ac.processor.performance_max = 80;
        let plans = [tuning_retry_plan()];
        let (service, store) = AdvancedPowerPlanTuningService::fake(before);
        let mut editor = Editor {
            service,
            ..Default::default()
        };
        editor.ensure_plan(&plans);
        editor.values = Some(stored.writable());
        editor.update_dirty();
        editor.review_apply(&plans, ApplyOrigin::Save).unwrap();
        store.set_apply_result(Some(ReactivatePlan), Ok(stored));
        assert!(!editor.confirm_apply(&plans));

        let mut newer = stored.writable();
        newer.battery.processor.performance_max = 85;
        editor.values = Some(newer);
        editor.update_dirty();
        editor.review_apply(&plans, ApplyOrigin::Save).unwrap();
        store.set_apply_result(Some(BatteryPerformanceMaximum), Ok(stored));
        assert!(!editor.confirm_apply(&plans));
        assert_eq!(editor.values, Some(newer));

        editor.values = Some(stored.writable());
        editor.update_dirty();
        assert!(editor.dirty);
        editor.review_apply(&plans, ApplyOrigin::Save).unwrap();
        assert!(editor.is_activation_retry(editor.review.as_ref().unwrap()));
        store.set_apply_result(None, Ok(stored));
        assert!(editor.confirm_apply(&plans));
        let (_, point) = editor.restore_point_for(&plans).unwrap();
        assert_eq!(point.previous, before);
        assert_eq!(point.applied, stored);
    }

    #[test]
    fn activation_retry_stays_scoped_to_the_reviewed_plan_and_exact_raw_values() {
        use crate::power::ProcessorPowerApplyStage;

        let before = tuning_retry_baseline();
        let mut after = before;
        after.ac.processor.performance_max = 80;
        let mut plans = [tuning_retry_plan()];
        let (service, store) = AdvancedPowerPlanTuningService::fake(before);
        let mut editor = Editor {
            service,
            ..Default::default()
        };
        editor.ensure_plan(&plans);
        editor.values = Some(after.writable());
        editor.update_dirty();
        store.set_apply_result(Some(ProcessorPowerApplyStage::ReactivatePlan), Ok(after));
        editor.review_apply(&plans, ApplyOrigin::Save).unwrap();
        assert!(!editor.confirm_apply(&plans));

        editor.review_apply(&plans, ApplyOrigin::Save).unwrap();
        plans[0].managed_adaptive = true;
        editor.ensure_plan(&plans);
        assert!(!editor.confirm_apply(&plans));
        assert_eq!(editor.status(), t!("common.selected_plan_unavailable"));
        assert!(editor.dirty);
        assert!(editor.selected_plan(&plans).is_none());
        plans[0].managed_adaptive = false;

        editor.review_apply(&plans, ApplyOrigin::Save).unwrap();
        let mut external = after;
        external.ac.short_scheduling_policy = PowerSettingReadback::Unknown(19);
        assert_eq!(external.writable(), after.writable());
        store.set_values(external);
        assert!(!editor.confirm_apply(&plans));
        assert_eq!(
            editor.status(),
            t!("processor_power.review_refresh_required")
        );
        assert!(editor.dirty);
        assert_eq!(
            editor.review_apply(&plans, ApplyOrigin::Save),
            Err(t!("processor_power.review_refresh_required").into_owned())
        );
        assert_eq!(store.requests().len(), 1);
        editor.refresh(&plans);
        assert_eq!(editor.readback, Some(external));
        assert!(!editor.dirty);
        assert!(editor.pending_activation.is_none());
        assert!(editor.restore_points.is_empty());
    }

    fn tuning_retry_baseline() -> AdvancedPowerPlanTuningReadback {
        AdvancedPowerPlanTuningSourceValues::same(AdvancedPowerPlanTuningValues::for_preset(
            ProcessorPowerPreset::Balanced,
        ))
        .into()
    }

    fn tuning_retry_plan() -> PowerPlan {
        PowerPlan {
            guid: "saved-plan".into(),
            name: "Balanced".into(),
            active: true,
            managed_adaptive: false,
        }
    }

    #[test]
    fn exact_refresh_verifies_completed_apply_and_restore_after_failed_readback() {
        let previous = tuning_retry_baseline();
        let (service, store) = AdvancedPowerPlanTuningService::fake(previous);
        let plan = tuning_retry_plan();
        let plans = [plan.clone()];
        let mut editor = Editor {
            service,
            ..Default::default()
        };
        editor.ensure_plan(&plans);
        let mut requested = previous.writable();
        requested.ac.processor.performance_max = 85;
        editor.values = Some(requested);
        editor.update_dirty();
        editor.review_apply(&plans, ApplyOrigin::Save).unwrap();

        let unavailable = || AdvancedPowerPlanTuningError::ReadValues("test failure".into());
        store.set_apply_result(None, Err(unavailable()));
        assert!(!editor.confirm_apply(&plans));
        assert!(editor.dirty);
        editor.refresh(&plans);
        assert!(editor.dirty);
        assert!(editor.restore_point_for(&plans).is_none());
        assert_eq!(store.requests().len(), 1);

        let applied = previous.with_requested(requested);
        store.set_values(applied);
        editor.refresh(&plans);
        assert!(!editor.dirty);
        let (_, point) = editor.restore_point_for(&plans).unwrap();
        assert_eq!(point.previous, previous);
        assert_eq!(point.applied, applied);
        assert!(matches!(editor.status, Feedback::Applied(ref name) if name == &plan.name));

        editor.review_restore(&plans).unwrap();
        store.set_apply_result(None, Err(unavailable()));
        assert!(!editor.confirm_apply(&plans));
        assert!(editor.dirty);
        store.set_values(previous);
        editor.refresh(&plans);
        assert!(!editor.dirty);
        assert!(editor.restore_points.is_empty());
        assert!(matches!(editor.status, Feedback::Restored(ref name) if name == &plan.name));
        assert_eq!(
            store.requests(),
            [
                (previous.writable(), requested),
                (requested, previous.writable())
            ]
        );
    }

    #[test]
    fn restore_requires_the_selected_plan_and_exact_values() {
        let mut previous: AdvancedPowerPlanTuningReadback =
            AdvancedPowerPlanTuningSourceValues::same(AdvancedPowerPlanTuningValues::for_preset(
                ProcessorPowerPreset::Balanced,
            ))
            .into();
        previous.ac.short_scheduling_policy = PowerSettingReadback::Unknown(12);
        previous.ac.processor.boost_mode = PowerSettingReadback::Unknown(13);
        let mut applied = previous;
        applied.battery.processor.boost_mode =
            PowerSettingReadback::Known(ProcessorBoostMode::Disabled);
        let mut plans = ["first-plan", "second-plan"].map(|guid| PowerPlan {
            guid: guid.into(),
            name: guid.into(),
            active: false,
            managed_adaptive: false,
        });
        let mut editor = Editor {
            target: Some(plans[0].guid.clone()),
            ..Default::default()
        };
        editor.set_readback(Some(applied));
        let mut review = ApplyReview {
            guid: plans[0].guid.clone(),
            name: plans[0].name.clone(),
            current: previous,
            requested: applied.writable(),
            origin: ApplyOrigin::Save,
        };
        assert!(editor.remember_verified_write(&review, applied));

        // A no-op Apply and a canceled Restore both keep the last changed values.
        review.current = applied;
        assert!(editor.remember_verified_write(&review, applied));
        review.requested = previous.writable();
        review.origin = ApplyOrigin::Restore;
        editor.review = Some(review);
        assert!(editor.restore_point_for(&plans).is_none());
        editor.discard_editor();
        let (_, restore_point) = editor.restore_point_for(&plans).unwrap();
        assert_eq!(restore_point.previous, previous);

        editor.dirty = true;
        assert!(editor.restore_point_for(&plans).is_none());
        editor.dirty = false;
        editor.target = Some(plans[1].guid.clone());
        assert!(editor.restore_point_for(&plans).is_none());
        editor.target = Some(plans[0].guid.clone());
        assert!(editor.restore_point_for(&plans[1..]).is_none());
        plans[0].managed_adaptive = true;
        assert!(editor.restore_point_for(&plans).is_none());
        plans[0].managed_adaptive = false;

        let review = ApplyReview {
            guid: plans[0].guid.clone(),
            name: plans[0].name.clone(),
            current: applied,
            requested: previous.writable(),
            origin: ApplyOrigin::Restore,
        };
        let mut partial = previous;
        partial.ac.processor.boost_mode = PowerSettingReadback::Unknown(14);
        assert!(!editor.remember_verified_write(&review, partial));
        editor.set_readback(Some(partial));
        assert!(editor.restore_point_for(&plans).is_none());
        editor.set_readback(Some(applied));
        assert!(editor.restore_point_for(&plans).is_some());

        assert!(editor.remember_verified_write(&review, previous));
        assert!(editor.restore_points.is_empty());
    }

    #[test]
    fn restore_refuses_previous_values_the_writer_cannot_round_trip() {
        let mut previous = AdvancedPowerPlanTuningSourceValues::same(
            AdvancedPowerPlanTuningValues::for_preset(ProcessorPowerPreset::Balanced),
        );
        let mut applied = previous;
        applied.battery.scheduling_policy = Some(ProcessorSchedulingPolicy::Automatic);
        assert!(RestorePoint::capture(previous.into(), applied.into()).is_none());

        previous.ac.processor.performance_min = 75;
        previous.ac.processor.performance_max = 50;
        assert!(RestorePoint::capture(previous.into(), previous.normalized().into()).is_none());
    }

    #[test]
    fn preset_matching_does_not_normalize_actual_readback() {
        let mut preset = AdvancedPowerPlanTuningValues::for_preset(ProcessorPowerPreset::Balanced);
        preset.processor.performance_min = 75;
        preset.processor.performance_max = 75;
        let editable = preset.with_boost_mode(Some(preset.processor.boost_mode));
        let mut actual = editable;
        actual.processor.performance_max = 50;
        assert!(!preset_matches(preset, actual));
        assert!(preset_matches(preset, editable));
        assert!(preset_matches(preset, editable.with_boost_mode(None)));
    }

    #[test]
    fn scheduling_edits_and_presets_preserve_power_source_and_availability() {
        let mut values = AdvancedPowerPlanTuningValues::for_preset(ProcessorPowerPreset::Balanced);
        values.scheduling_policy = Some(ProcessorSchedulingPolicy::Automatic);
        values.short_scheduling_policy = Some(ProcessorSchedulingPolicy::AllProcessors);
        let mut loaded = AdvancedPowerPlanTuningSourceValues::same(values);
        loaded.ac.processor.boost_mode = None;
        let mut editor = Editor {
            values: Some(loaded),
            ..Default::default()
        };
        editor.update(
            &mut test_settings(),
            &[],
            Message::Boost(Source::Ac, ProcessorBoostMode::Disabled),
        );
        assert!(!editor.dirty);
        editor.update(
            &mut test_settings(),
            &[],
            Message::Scheduling(
                Source::Ac,
                SchedulingField::LongRunning,
                ProcessorSchedulingPolicy::PerformanceProcessors,
            ),
        );
        assert_eq!(editor.values.unwrap().battery, loaded.battery);
        assert_eq!(
            editor.values.unwrap().ac.scheduling_policy,
            Some(ProcessorSchedulingPolicy::PerformanceProcessors)
        );
        editor.update(
            &mut test_settings(),
            &[],
            Message::Load(
                Source::Ac,
                PresetChoice(
                    "Saver".into(),
                    AdvancedPowerPlanTuningValues::for_preset(ProcessorPowerPreset::Saver),
                ),
            ),
        );
        assert_eq!(
            editor.values.unwrap().ac.scheduling_policy,
            Some(ProcessorSchedulingPolicy::PerformanceProcessors)
        );
        assert_eq!(
            editor.values.unwrap().ac.short_scheduling_policy,
            values.short_scheduling_policy
        );
        assert_eq!(editor.values.unwrap().ac.processor.boost_mode, None);
        let mut settings = test_settings();
        editor.update(
            &mut settings,
            &[],
            Message::OpenPreset(PresetTarget::Custom(None)),
        );
        editor.update(&mut settings, &[], Message::PresetName("Scheduling".into()));
        editor.update(
            &mut settings,
            &[],
            Message::PresetScheduling(
                SchedulingField::ShortRunning,
                Some(ProcessorSchedulingPolicy::PreferEfficiencyProcessors),
            ),
        );
        editor.update(&mut settings, &[], Message::SavePreset);
        assert_eq!(
            saved_presets(&settings)[0].values.short_scheduling_policy,
            Some(ProcessorSchedulingPolicy::PreferEfficiencyProcessors)
        );
        let choice = PresetChoice("Scheduling".into(), saved_presets(&settings)[0].values);
        editor.update(
            &mut settings,
            &[],
            Message::Load(Source::Battery, choice.clone()),
        );
        assert_eq!(
            editor.values.unwrap().battery.short_scheduling_policy,
            saved_presets(&settings)[0].values.short_scheduling_policy
        );
        editor.values.as_mut().unwrap().battery.scheduling_policy = None;
        editor.dirty = false;
        editor.update(
            &mut settings,
            &[],
            Message::Scheduling(
                Source::Battery,
                SchedulingField::LongRunning,
                ProcessorSchedulingPolicy::Automatic,
            ),
        );
        assert!(!editor.dirty);
        editor.update(
            &mut settings,
            &[],
            Message::Load(Source::Battery, choice.clone()),
        );
        let battery = editor.values.unwrap().battery;
        let choices = std::slice::from_ref(&choice);
        assert_eq!(battery.scheduling_policy, None);
        assert_eq!(
            editor.selected_preset(Source::Battery, battery, choices),
            Some(choice.clone())
        );
        editor.update(
            &mut settings,
            &[],
            Message::Scheduling(
                Source::Battery,
                SchedulingField::ShortRunning,
                ProcessorSchedulingPolicy::Automatic,
            ),
        );
        assert!(editor
            .selected_preset(Source::Battery, editor.values.unwrap().battery, choices)
            .is_none());
        editor.update(
            &mut settings,
            &[],
            Message::OpenPreset(PresetTarget::BuiltIn(ProcessorPowerPreset::Balanced)),
        );
        editor.update(
            &mut settings,
            &[],
            Message::PresetScheduling(
                SchedulingField::LongRunning,
                Some(ProcessorSchedulingPolicy::EfficiencyProcessors),
            ),
        );
        assert_eq!(
            editor.preset.as_ref().unwrap().values.scheduling_policy,
            None
        );
    }

    #[test]
    fn failed_refresh_keeps_same_plan_edits_until_discarded() {
        let plan = PowerPlan {
            guid: "invalid-refresh-guid".into(),
            name: "Selected Plan".into(),
            active: true,
            managed_adaptive: false,
        };
        let plans = [plan.clone()];
        let current: AdvancedPowerPlanTuningReadback = AdvancedPowerPlanTuningSourceValues::same(
            AdvancedPowerPlanTuningValues::for_preset(ProcessorPowerPreset::Balanced),
        )
        .into();
        let mut editor = Editor {
            target: Some(plan.guid.clone()),
            ..Default::default()
        };
        editor.set_readback(Some(current));
        let mut settings = test_settings();
        editor.update(
            &mut settings,
            &plans,
            Message::ValueText(Source::Ac, Field::Minimum, "33".into()),
        );
        editor.update(
            &mut settings,
            &plans,
            Message::ValueText(Source::Battery, Field::Maximum, String::new()),
        );
        let draft = editor.values.unwrap();
        editor.review = Some(ApplyReview {
            guid: plan.guid,
            name: plan.name,
            current,
            requested: draft,
            origin: ApplyOrigin::Save,
        });

        editor.update(&mut settings, &plans, Message::Refresh);

        assert_eq!(editor.readback, Some(current));
        assert_eq!(editor.values, Some(draft));
        assert!(editor.dirty);
        assert_eq!(
            editor.invalid_percentages[Source::Battery as usize].0[Field::Maximum as usize]
                .as_deref(),
            Some("")
        );
        assert_eq!(editor.review_origin(), Some(ApplyOrigin::Save));
        assert_eq!(
            editor.status(),
            t!(
                "processor_power.read_values_failed",
                detail = "Invalid power plan GUID."
            )
        );

        editor.discard_values(&plans);
        assert!(editor.readback.is_none() && editor.values.is_none());
        assert!(!editor.dirty && !editor.has_invalid_inputs() && editor.review.is_none());
    }

    #[test]
    fn refresh_preserves_pending_edits_when_the_target_plan_is_missing() {
        let plans = [PowerPlan {
            guid: "invalid-replacement-guid".into(),
            name: "Replacement".into(),
            active: true,
            managed_adaptive: false,
        }];
        let current = AdvancedPowerPlanTuningSourceValues::same(
            AdvancedPowerPlanTuningValues::for_preset(ProcessorPowerPreset::Balanced),
        )
        .into();
        let mut settings = test_settings();
        for (dirty, invalid) in [(true, false), (false, true), (false, false)] {
            let mut editor = Editor {
                target: Some("missing-plan".into()),
                ..Default::default()
            };
            editor.set_readback(Some(current));
            if dirty {
                editor.update(
                    &mut settings,
                    &plans,
                    Message::ValueText(Source::Ac, Field::Minimum, "33".into()),
                );
            }
            if invalid {
                editor.update(
                    &mut settings,
                    &plans,
                    Message::ValueText(Source::Battery, Field::Maximum, String::new()),
                );
            }
            let draft = editor.values;

            let returning_plan = [PowerPlan {
                guid: "MISSING-PLAN".into(),
                name: "Original plan".into(),
                ..plans[0].clone()
            }];
            assert_eq!(
                editor.status_for_plan(editor.selected_plan(&plans)),
                t!("common.selected_plan_unavailable")
            );
            assert!(editor.selected_plan(&returning_plan).is_some());
            assert_eq!(
                editor.status_for_plan(editor.selected_plan(&returning_plan)),
                editor.status()
            );

            editor.update(&mut settings, &plans, Message::Refresh);

            if dirty || invalid {
                assert_eq!(editor.target.as_deref(), Some("missing-plan"));
                assert_eq!(editor.readback, Some(current));
                assert_eq!(editor.values, draft);
                assert_eq!(editor.dirty, dirty);
                assert_eq!(editor.has_invalid_inputs(), invalid);
                assert_eq!(editor.status(), t!("common.selected_plan_unavailable"));
                editor.discard_values(&plans);
            }
            assert_eq!(editor.target.as_deref(), Some(plans[0].guid.as_str()));
            assert!(!editor.dirty && !editor.has_invalid_inputs());
            assert!(editor.readback.is_none() && editor.values.is_none());
        }
    }

    #[test]
    fn retarget_read_failure_cannot_reuse_previous_plan_values() {
        let values = AdvancedPowerPlanTuningValues::for_preset(ProcessorPowerPreset::Performance);
        let replacement = PowerPlan {
            guid: "invalid-replacement-guid".into(),
            name: "Replacement".into(),
            active: true,
            managed_adaptive: false,
        };
        for automatic in [true, false] {
            let mut editor = Editor {
                target: Some("previous-plan".into()),
                values: Some(AdvancedPowerPlanTuningSourceValues::same(values)),
                personality: Some(PowerPlanPersonality::HighPerformance),
                selected_presets: [Some(PresetChoice("Old selection".into(), values)), None],
                ..Default::default()
            };
            let plans = [replacement.clone()];
            if automatic {
                editor.ensure_plan(&plans);
            } else {
                editor.update(
                    &mut test_settings(),
                    &plans,
                    Message::Plan(replacement.guid.clone()),
                );
            }
            assert_eq!(editor.target.as_deref(), Some(replacement.guid.as_str()));
            assert!(editor.values.is_none());
            assert!(editor.personality.is_none());
            assert_eq!(editor.selected_presets, [None, None]);
            editor.update(
                &mut test_settings(),
                &plans,
                Message::ValueText(Source::Ac, Field::Minimum, "25".into()),
            );
            assert!(!editor.dirty);
            assert!(!editor.confirm_apply(&plans));
        }
    }

    #[test]
    fn identical_presets_keep_explicit_selection_for_each_source() {
        let mut editor = Editor::default();
        let values = AdvancedPowerPlanTuningValues::for_preset(ProcessorPowerPreset::Balanced);
        let loaded = AdvancedPowerPlanTuningSourceValues::same(values);
        editor.values = Some(loaded);
        let options = vec![
            PresetChoice("Balanced".into(), values),
            PresetChoice("Mine".into(), values),
        ];
        editor.update(
            &mut test_settings(),
            &[],
            Message::Load(Source::Ac, options[0].clone()),
        );
        editor.update(
            &mut test_settings(),
            &[],
            Message::Load(Source::Battery, options[1].clone()),
        );
        assert_eq!(
            editor.selected_preset(Source::Ac, loaded.ac, &options),
            Some(options[0].clone())
        );
        assert_eq!(
            editor.selected_preset(Source::Battery, loaded.battery, &options),
            Some(options[1].clone())
        );
        editor.update(
            &mut test_settings(),
            &[],
            Message::Load(Source::Ac, options[1].clone()),
        );
        editor.discard_editor();
        assert_eq!(
            editor.selected_preset(Source::Ac, loaded.ac, &options),
            Some(options[1].clone())
        );
        assert_eq!(
            editor.selected_preset(Source::Ac, loaded.ac, &options[..1]),
            Some(options[0].clone())
        );
        let changed = AdvancedPowerPlanTuningValues::for_preset(ProcessorPowerPreset::Saver);
        assert_eq!(
            editor.selected_preset(
                Source::Ac,
                changed.with_boost_mode(Some(changed.processor.boost_mode)),
                &options
            ),
            None
        );
    }

    #[test]
    fn presets_are_unique_readonly_and_change_only_requested_source() {
        let mut e = Editor::default();
        let mut settings = test_settings();
        settings.select_power_source(crate::config::PowerSourceProfile::OnBattery);
        let balanced = AdvancedPowerPlanTuningValues::for_preset(ProcessorPowerPreset::Balanced);
        let loaded = AdvancedPowerPlanTuningSourceValues::same(balanced);
        e.values = Some(loaded);
        e.update(
            &mut settings,
            &[],
            Message::Load(
                Source::Ac,
                PresetChoice(
                    "Saver".into(),
                    AdvancedPowerPlanTuningValues::for_preset(ProcessorPowerPreset::Saver),
                ),
            ),
        );
        assert_eq!(e.values.unwrap().battery, loaded.battery);
        e.update(
            &mut settings,
            &[],
            Message::OpenPreset(PresetTarget::Custom(None)),
        );
        e.update(&mut settings, &[], Message::PresetName(" Custom ".into()));
        e.update(&mut settings, &[], Message::SavePreset);
        assert_eq!(saved_presets(&settings)[0].name, "Custom");
        assert!(settings.global().on_battery.is_none());
        assert!(!valid_name(saved_presets(&settings), None, "CUSTOM"));
        e.update(
            &mut settings,
            &[],
            Message::OpenPreset(PresetTarget::BuiltIn(ProcessorPowerPreset::Balanced)),
        );
        e.update(
            &mut settings,
            &[],
            Message::PresetValueText(Field::Parking, "99".into()),
        );
        assert_eq!(e.preset.as_ref().unwrap().values, balanced);
        let saved = saved_presets(&settings)[0].clone();
        e.update(
            &mut settings,
            &[],
            Message::OpenPreset(PresetTarget::CustomPreview(0)),
        );
        e.update(&mut settings, &[], Message::PresetName("Changed".into()));
        e.update(&mut settings, &[], Message::SavePreset);
        let preview = e.preset.as_ref().unwrap();
        assert_eq!(preview.name, saved.name);
        assert_eq!(preview.values, saved.values);
        assert!(!e.has_pending_editor());
        assert_eq!(saved_presets(&settings), &[saved]);
    }
}
