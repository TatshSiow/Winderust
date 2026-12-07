use super::widgets::{
    action_button, icon_button, pick_list, power_plan_label, preset_select, text_input,
};
use super::{design, power_plan_control, widgets};
use crate::application::power_plan_tuning_editor::{
    fields, preset_label, processor_range_error, scheduling_fields, show_setting_readback,
    tuning_plans, valid_name, BoostChoice, Field, InvalidPercentages, PresetChoice, PresetTarget,
    SchedulingChoice, SchedulingField, Source, BUILT_INS, ENERGY_PREFERENCE_LABEL,
};
pub(super) use crate::application::power_plan_tuning_editor::{ApplyOrigin, Editor, Message};
use crate::config::AdvancedPowerPlanTuningPreset;
use crate::control::power_plan::PowerPlanStatus;
use crate::power::{
    AdvancedPowerPlanTuningValues, EffectivePowerMode, PowerPlan, PowerPlanPersonality,
    PowerSettingReadback, ProcessorBoostMode, ProcessorPowerValues, ProcessorSchedulingPolicy,
    ADAPTIVE_PLAN_NAME,
};
use crate::ui::scrolling::scrollable;
use iced::widget::{column, row, text};
use iced::{Element, Fill, Padding};
use rust_i18n::t;
use std::rc::Rc;

pub(super) const CONTENT_ID: &str = "advanced-power-plan-tuning-settings";
pub(super) const PRESET_CONTENT_ID: &str = "power-tuning-preset-settings";

impl InvalidPercentages {
    fn feedback(&self, field: Field) -> Option<iced::widget::Text<'static>> {
        self.draft(field)
            .map(|_| text(t!("processor_power.invalid_percentage").to_string()).style(text::danger))
    }

    fn processor_range_feedback(
        &self,
        minimum: u32,
        maximum: u32,
    ) -> Option<iced::widget::Text<'static>> {
        (maximum < minimum
            && self.draft(Field::Minimum).is_none()
            && self.draft(Field::Maximum).is_none())
        .then(|| text(processor_range_error(minimum)).style(text::danger))
    }
}

impl Editor {
    pub(super) fn view<'a>(
        &'a self,
        presets: &'a [AdvancedPowerPlanTuningPreset],
        plans: &[PowerPlan],
        status: &PowerPlanStatus,
        bottom_clearance: f32,
    ) -> Element<'a, Message> {
        let target_plan = self.selected_plan(plans);
        let choices = tuning_plans(plans)
            .map(|p| PlanChoice(p.guid.clone(), power_plan_label(p)))
            .collect::<Vec<_>>();
        let selected =
            target_plan.map(|plan| PlanChoice(plan.guid.clone(), power_plan_label(plan)));
        let mut target = vec![widgets::setting_row(
            "processor_power.target_plan",
            pick_list(choices, selected, |p| Message::Plan(p.0)),
        )
        .into()];
        if target_plan.is_some_and(|plan| !plan.active) {
            let active = plans
                .iter()
                .find(|p| p.active)
                .map(power_plan_label)
                .or_else(|| {
                    (status.active_plan_read_error.is_none()
                        && power_plan_control::managed_by_adaptive_processor_power(status, plans))
                    .then(|| ADAPTIVE_PLAN_NAME.to_owned())
                });
            let message = match active {
                Some(plan) => t!("processor_power.target_plan_inactive", plan = plan),
                None => t!("processor_power.active_plan_unavailable"),
            };
            target.push(
                text(message.into_owned())
                    .wrapping(text::Wrapping::WordOrGlyph)
                    .into(),
            );
        }
        let feedback = self.status_for_plan(target_plan);
        if !feedback.is_empty() {
            target.push(text(feedback).wrapping(text::Wrapping::WordOrGlyph).into());
        }
        let mut body = column![widgets::settings_section(
            "common.power_plan",
            widgets::settings_card(widgets::settings_rows(target)),
        )]
        .spacing(widgets::CARD_GAP);
        if let (Some(values), Some(readback)) = (self.values, self.readback) {
            let options: Rc<[_]> = BUILT_INS
                .into_iter()
                .map(|p| {
                    PresetChoice(
                        preset_label(p),
                        AdvancedPowerPlanTuningValues::for_preset(p),
                    )
                })
                .chain(
                    presets
                        .iter()
                        .map(|p| PresetChoice(p.name.clone(), p.values.normalized())),
                )
                .collect();
            let source_settings = |source: Source| {
                let (preset_label, values, readback) = match source {
                    Source::Ac => ("processor_power.ac_preset", values.ac, readback.ac),
                    Source::Battery => (
                        "processor_power.battery_preset",
                        values.battery,
                        readback.battery,
                    ),
                };
                let selected = self.selected_preset(source, values, &options);
                let action = preset_select(Rc::clone(&options), selected, move |p| {
                    Message::Load(source, p)
                });
                let invalid = &self.invalid_percentages[source as usize];
                let slider = |field: Field, label: &'static str, value| {
                    widgets::slider_setting(label, "%", move || {
                        widgets::slider_stepper(
                            u64::from(value),
                            invalid.draft(field),
                            0..=100,
                            1,
                            move |value| Message::ValueText(source, field, value),
                        )
                    })
                };
                let mut controls =
                    Vec::from(processor_percentage_rows(values.processor, invalid, slider));
                if let Some(value) = values.energy_performance_preference {
                    controls.push(with_percentage_feedback(
                        slider(
                            Field::EnergyPreference,
                            ENERGY_PREFERENCE_LABEL,
                            u32::from(value),
                        ),
                        invalid.feedback(Field::EnergyPreference),
                    ));
                } else {
                    let status = show_setting_readback(
                        readback.energy_performance_preference,
                        |value| format!("{}%", u32::from(value)),
                        std::convert::identity,
                    );
                    controls.push(
                        super::widgets::setting_row(
                            ENERGY_PREFERENCE_LABEL,
                            text(status).style(text::secondary),
                        )
                        .into(),
                    );
                }
                let boost = tuning_choice(
                    readback.processor.boost_mode,
                    values.processor.boost_mode,
                    |mode| {
                        pick_list(
                            ProcessorBoostMode::ALL.map(BoostChoice),
                            Some(BoostChoice(mode)),
                            move |v| Message::Boost(source, v.0),
                        )
                        .width(280)
                        .into()
                    },
                );
                controls
                    .push(super::widgets::setting_row("processor_power.boost_mode", boost).into());
                let scheduling =
                    scheduling_fields(values)
                        .into_iter()
                        .map(|(field, label, policy)| {
                            let status = match field {
                                SchedulingField::LongRunning => readback.scheduling_policy,
                                SchedulingField::ShortRunning => readback.short_scheduling_policy,
                            };
                            let control = tuning_choice(status, policy, |policy| {
                                pick_list(
                                    ProcessorSchedulingPolicy::ALL
                                        .map(|v| SchedulingChoice(Some(v))),
                                    Some(SchedulingChoice(Some(policy))),
                                    move |v| {
                                        Message::Scheduling(
                                            source,
                                            field,
                                            v.0.expect(
                                                "available scheduling choices contain a policy",
                                            ),
                                        )
                                    },
                                )
                                .width(280)
                                .into()
                            });
                            widgets::setting_row(label, control).into()
                        });
                widgets::settings_section(
                    source.label(),
                    column![
                        widgets::settings_card(widgets::setting_row(preset_label, action)),
                        widgets::settings_section(
                            "processor_power.processor_settings",
                            widgets::settings_card(widgets::settings_rows(controls)),
                        ),
                        widgets::settings_section(
                            "processor_power.scheduling_section",
                            widgets::settings_card(widgets::settings_rows(scheduling)),
                        ),
                    ]
                    .spacing(widgets::CARD_GAP),
                )
            };
            body = body.extend([Source::Ac, Source::Battery].map(source_settings));
        }
        scrollable(body.padding(Padding::ZERO.bottom(bottom_clearance)))
            .id(CONTENT_ID)
            .height(Fill)
            .width(Fill)
            .into()
    }
    pub(super) fn apply_review_modal(
        &self,
        plans: &[PowerPlan],
        status: &PowerPlanStatus,
        mode: EffectivePowerMode,
    ) -> Option<Element<'_, Message>> {
        let review = self.review.as_ref()?;
        let review_row = |label: &str, value: String| {
            row![
                widgets::heading(t!(label).to_string(), design::typography::BODY).width(Fill),
                text(value)
                    .width(iced::Length::FillPortion(2))
                    .align_x(iced::Right)
                    .wrapping(text::Wrapping::WordOrGlyph)
            ]
            .spacing(design::space::MEDIUM)
            .align_y(iced::Center)
        };
        let mut target = column![review_row(
            "processor_power.target_plan",
            review.name.clone()
        )]
        .spacing(design::space::SMALL);
        let target_available = self
            .selected_plan(plans)
            .is_some_and(|plan| plan.guid.eq_ignore_ascii_case(&review.guid));
        if !target_available {
            target = target
                .push(text(t!("common.selected_plan_unavailable").to_string()).style(text::danger));
        }
        let active = power_plan_control::current_plan_guid(status, plans)
            .filter(|_| status.active_plan_read_error.is_none());
        if let Some(guid) = active {
            if !guid.eq_ignore_ascii_case(&review.guid) {
                let plan = if power_plan_control::managed_by_adaptive_processor_power(status, plans)
                {
                    ADAPTIVE_PLAN_NAME.to_owned()
                } else {
                    power_plan_control::plan_name(plans, guid)
                };
                target = target.push(review_row("common.current_power_plan", plan));
            } else if target_available
                && self.personality == Some(PowerPlanPersonality::Balanced)
                && !matches!(
                    mode,
                    EffectivePowerMode::Unknown | EffectivePowerMode::Balanced
                )
            {
                target = target.push(widgets::help_text("processor_power.overlay_warning"));
            }
        }
        let mut body = column![widgets::settings_card(target)].spacing(widgets::CARD_GAP);
        let mut has_changes = false;
        for source in [Source::Ac, Source::Battery] {
            let rows = review
                .changes(source)
                .map(|(label, before, after)| {
                    review_row(label, format!("{before} → {after}")).into()
                })
                .collect::<Vec<Element<'_, Message>>>();
            if !rows.is_empty() {
                has_changes = true;
                body = body
                    .push(widgets::heading(
                        t!(source.label()).to_string(),
                        design::typography::BODY,
                    ))
                    .push(widgets::settings_card(widgets::settings_rows(rows)));
            }
        }
        if !has_changes {
            let note = if self.is_activation_retry(review) {
                "processor_power.retry_activation_help"
            } else {
                "processor_power.no_changes"
            };
            body = body.push(text(t!(note).to_string()).style(text::secondary));
        }
        let (title, action) = if review.origin == ApplyOrigin::Restore {
            (
                t!("processor_power.restore_previous"),
                t!("processor_power.restore"),
            )
        } else {
            (t!("processor_power.review_changes"), t!("settings.apply"))
        };
        Some(widgets::modal_frame(
            row![
                widgets::heading(title.to_string(), design::typography::DIALOG_TITLE).width(Fill),
                icon_button("icons/x.svg").on_press(Message::CancelApply)
            ]
            .align_y(iced::Center),
            scrollable(body).height(Fill),
            row![
                action_button(t!("common.cancel").to_string())
                    .style(widgets::tertiary_button)
                    .on_press(Message::CancelApply),
                action_button(action.to_string())
                    .style(widgets::primary_button)
                    .on_press_maybe(target_available.then_some(Message::ConfirmApply))
            ]
            .spacing(design::space::SMALL),
            (720, 620),
        ))
    }

    pub(super) fn preset_modal<'a>(
        &'a self,
        presets: &'a [AdvancedPowerPlanTuningPreset],
    ) -> Option<Element<'a, Message>> {
        let p = self.preset.as_ref()?;
        let editable = matches!(p.target, PresetTarget::Custom(_));
        let title = match p.target {
            PresetTarget::BuiltIn(_) | PresetTarget::CustomPreview(_) => p.name.clone(),
            PresetTarget::Custom(None) => t!("common.add_preset").to_string(),
            PresetTarget::Custom(Some(_)) => t!("common.edit_preset").to_string(),
        };
        let header = row![
            text(title).width(Fill),
            icon_button("icons/x.svg").on_press(Message::ClosePreset)
        ]
        .align_y(iced::Center);
        let mut form = column![
            widgets::heading(
                t!("common.preset_details").to_string(),
                design::typography::BODY
            ),
            widgets::settings_card(
                column![
                    text(t!("processor_power.preset_name").to_string()),
                    text_input(&t!("processor_power.preset_name_placeholder"), &p.name)
                        .on_input_maybe(editable.then_some(Message::PresetName)),
                    text(t!("processor_power.preset_name_help").to_string()).style(text::secondary)
                ]
                .spacing(design::space::SMALL)
            )
        ]
        .spacing(widgets::CARD_GAP);
        let mut values = Vec::from(processor_percentage_rows(
            p.values.processor,
            &p.invalid_percentages,
            |field, label, value| {
                if editable {
                    widgets::slider_setting(label, "%", move || {
                        widgets::slider_stepper(
                            u64::from(value),
                            p.invalid_percentages.draft(field),
                            0..=100,
                            1,
                            move |v| Message::PresetValueText(field, v),
                        )
                    })
                } else {
                    widgets::setting_row(label, text(format!("{value}%"))).into()
                }
            },
        ));
        let field = Field::EnergyPreference;
        let preference = p.values.energy_performance_preference.map(u32::from);
        let draft = p.invalid_percentages.draft(field);
        let input = if editable {
            widgets::slider_setting_with_help(
                ENERGY_PREFERENCE_LABEL,
                "%",
                "processor_power.blank_keeps_plan_value",
                move || {
                    widgets::slider_stepper_with_input(
                        u64::from(preference.unwrap_or_default()),
                        draft,
                        0..=100,
                        1,
                        move |raw| Message::PresetValueText(field, raw),
                        |raw| {
                            let input = if preference.is_none() && draft.is_none() {
                                ""
                            } else {
                                raw
                            };
                            widgets::numeric_input("—", input)
                        },
                    )
                },
            )
        } else {
            let display = preference.map_or_else(
                || t!("processor_power.keep_plan_value").into_owned(),
                |value| format!("{value}%"),
            );
            widgets::setting_row(ENERGY_PREFERENCE_LABEL, text(display)).into()
        };
        values.push(with_percentage_feedback(
            input,
            p.invalid_percentages.feedback(field),
        ));
        let boost: Element<'_, Message> = if editable {
            pick_list(
                ProcessorBoostMode::ALL.map(BoostChoice),
                Some(BoostChoice(p.values.processor.boost_mode)),
                |v| Message::PresetBoost(v.0),
            )
            .width(design::SELECT_WIDTH)
            .into()
        } else {
            text(BoostChoice(p.values.processor.boost_mode).to_string()).into()
        };
        values.push(widgets::setting_row("processor_power.boost_mode", boost).into());
        for (field, label, policy) in scheduling_fields(p.values) {
            let control: Element<'_, Message> = if editable {
                let options = std::iter::once(SchedulingChoice(None))
                    .chain(ProcessorSchedulingPolicy::ALL.map(|v| SchedulingChoice(Some(v))))
                    .collect::<Vec<_>>();
                pick_list(options, Some(SchedulingChoice(policy)), move |v| {
                    Message::PresetScheduling(field, v.0)
                })
                .width(design::SELECT_WIDTH)
                .into()
            } else {
                text(SchedulingChoice(policy).to_string()).into()
            };
            values.push(widgets::setting_row(label, control).into());
        }
        form = form
            .push(widgets::heading(
                t!("processor_power.processor_settings").to_string(),
                design::typography::BODY,
            ))
            .push(widgets::settings_card(widgets::settings_rows(values)));
        let mut footer = row![
            iced::widget::Space::new().width(Fill),
            action_button(
                t!(if editable {
                    "common.cancel"
                } else {
                    "common.close"
                })
                .to_string(),
            )
            .style(widgets::tertiary_button)
            .on_press(Message::ClosePreset)
        ]
        .spacing(design::space::SMALL);
        if let PresetTarget::Custom(index) = p.target {
            if !p.name.trim().is_empty() && !valid_name(presets, index, &p.name) {
                form = form.push(
                    text(t!("processor_power.duplicate_preset_name").to_string())
                        .style(text::danger),
                );
            }
            footer = footer.push(
                action_button(t!("common.save").to_string())
                    .style(widgets::primary_button)
                    .on_press_maybe(p.can_save(presets, index).then_some(Message::SavePreset)),
            );
        }
        let frame = widgets::modal_frame(
            header,
            scrollable(form).id(PRESET_CONTENT_ID).height(Fill),
            footer,
            (800, 680),
        );
        Some(if editable {
            super::modal::dismiss_on_escape(frame, Message::ClosePreset)
        } else {
            frame
        })
    }
    pub(super) fn presets_panel<'a>(
        &'a self,
        presets: &'a [AdvancedPowerPlanTuningPreset],
        plans: &[PowerPlan],
    ) -> Element<'a, Message> {
        let mut rail = widgets::preset_list().push(
            action_button(t!("processor_power.refresh_values").to_string())
                .width(Fill)
                .on_press_maybe(self.target.as_ref().map(|_| Message::Refresh)),
        );
        if self.can_restore(plans) {
            rail = rail.push(
                action_button(t!("processor_power.restore_previous").to_string())
                    .width(Fill)
                    .on_press(Message::ReviewRestore),
            );
        }
        rail = rail.push(widgets::heading(
            t!("common.built_in_presets").to_string(),
            design::typography::SECONDARY,
        ));
        for p in BUILT_INS {
            rail = rail.push(widgets::preset_row(
                preset_label(p),
                Message::OpenPreset(PresetTarget::BuiltIn(p)),
                None,
            ));
        }
        rail = rail.push(widgets::heading(
            t!("common.custom_presets").to_string(),
            design::typography::SECONDARY,
        ));
        if presets.is_empty() {
            rail =
                rail.push(text(t!("common.no_custom_presets").to_string()).style(text::secondary));
        }
        for (i, p) in presets.iter().enumerate() {
            rail = rail.push(widgets::preset_row(
                p.name.as_str(),
                Message::OpenPreset(PresetTarget::CustomPreview(i)),
                Some((
                    Message::OpenPreset(PresetTarget::Custom(Some(i))),
                    Message::Remove(i),
                )),
            ));
        }
        widgets::preset_panel(
            rail,
            t!("common.add_preset").to_string(),
            Message::OpenPreset(PresetTarget::Custom(None)),
        )
    }
}

fn tuning_choice<'a, T>(
    readback: PowerSettingReadback<T>,
    draft: Option<T>,
    pick: impl FnOnce(T) -> Element<'a, Message>,
) -> Element<'a, Message> {
    show_setting_readback(
        readback,
        |value| pick(draft.unwrap_or(value)),
        |status| text(status).style(text::secondary).into(),
    )
}

fn processor_percentage_rows<'a, B>(
    values: ProcessorPowerValues<B>,
    invalid: &InvalidPercentages,
    control: impl Fn(Field, &'static str, u32) -> Element<'a, Message>,
) -> [Element<'a, Message>; 4] {
    let range_error =
        invalid.processor_range_feedback(values.performance_min, values.performance_max);
    let [parking, minimum, (max_field, max_label, max_value), boost] = fields(values);
    let row = |(field, label, value)| {
        with_percentage_feedback(control(field, label, value), invalid.feedback(field))
    };
    [
        row(parking),
        row(minimum),
        with_percentage_feedback(
            control(max_field, max_label, max_value),
            invalid.feedback(max_field).or(range_error),
        ),
        row(boost),
    ]
}

fn with_percentage_feedback<'a>(
    control: Element<'a, Message>,
    feedback: Option<iced::widget::Text<'static>>,
) -> Element<'a, Message> {
    column![control]
        .spacing(design::space::SMALL)
        .extend(feedback.map(Element::from))
        .into()
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PlanChoice(String, String);
impl std::fmt::Display for PlanChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.1)
    }
}
