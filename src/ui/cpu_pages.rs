mod adaptive_engine;
mod cpu_allocation;
mod cpu_limiter;
mod instance_balancing;
mod processor_grid;

use std::{
    collections::{BTreeMap, HashMap},
    ops::{Add, RangeInclusive, Sub},
    str::FromStr,
};

use cpui::{Tone, Ui};
use rust_i18n::t;

use crate::{
    application::{
        cpu_placement_presets::{core_presets, saved_selection_error, selection_text},
        navigation::Page,
        SettingsEditor,
    },
    config::{AdaptiveEnginePreset, CpuAllocationPreset, PowerSourceProfile},
    cpu_topology::{CpuSelection, CpuTopology, SavedSelectionError},
    runtime::automation::RuntimeStatusSnapshot,
};

use super::{
    inputs::{bounded_number_input, percentage_number_input, restrict_unsigned, step_button},
    notifications::{self, Observed},
    rule_picker::PathField,
    widgets::setting_row,
};

use self::cpu_allocation::{
    allocation_presets, AllocationEdit, AllocationPresetDialog, ALLOCATION_EDIT, ALLOCATION_PRESET,
};
pub(super) use self::cpu_limiter::limiter_rule;
use self::cpu_limiter::{LimiterEdit, LIMITER_EDIT};
use self::instance_balancing::INSTANCE_EDIT;

pub(super) fn modal_open(ui: &Ui<'_>) -> bool {
    adaptive_engine::modal_open(ui)
        || [
            INSTANCE_EDIT,
            LIMITER_EDIT,
            ALLOCATION_EDIT,
            ALLOCATION_PRESET,
        ]
        .into_iter()
        .any(|key| ui.is_dialog_open(key))
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
pub(super) enum Tab {
    #[default]
    Setup,
    Presets,
    Rules,
    Status,
}

type LimitDrafts = BTreeMap<&'static str, InvalidNumber>;

struct InvalidNumber {
    text: String,
    message: String,
}

#[derive(Default)]
pub(super) struct Editor {
    page: Option<Page>,
    tabs: HashMap<Page, Tab>,
    path: PathField,
    topology: Option<Result<CpuTopology, String>>,
    allocation_preset: Option<AllocationPresetDialog>,
    allocation_edit: Option<AllocationEdit>,
    adaptive_expanded: [[bool; 4]; 2],
    adaptive_numbers: [LimitDrafts; 2],
    adaptive_preset_numbers: LimitDrafts,
    adaptive_preset: Option<(Option<usize>, AdaptiveEnginePreset)>,
    adaptive_preview: Option<(PowerSourceProfile, AdaptiveEnginePreset)>,
    instance_edit: Option<(usize, PathField)>,
    limiter_edit: Option<LimiterEdit>,
    // Drafts stay available for the closing animation after input returns to the page.
    editor_open: bool,
    limiter_numbers: [LimitDrafts; 2],
    adaptive_error: Observed,
    limiter_error: Observed,
    instance_error: Observed,
}

impl Editor {
    pub(super) fn reset(&mut self) {
        let tabs = std::mem::take(&mut self.tabs);
        *self = Self {
            tabs,
            adaptive_error: std::mem::take(&mut self.adaptive_error),
            limiter_error: std::mem::take(&mut self.limiter_error),
            instance_error: std::mem::take(&mut self.instance_error),
            ..Self::default()
        };
    }

    pub(super) fn editor_open(&self) -> bool {
        self.editor_open
    }

    pub(super) fn has_invalid_inputs(&self) -> bool {
        self.adaptive_numbers
            .iter()
            .chain(&self.limiter_numbers)
            .any(|drafts| !drafts.is_empty())
    }

    pub(super) fn invalid_profiles(&self, page: Page) -> [bool; 2] {
        let drafts = match page {
            Page::AdaptiveEngine => &self.adaptive_numbers,
            Page::CpuLimiter => &self.limiter_numbers,
            _ => return [false; 2],
        };
        drafts.each_ref().map(|drafts| !drafts.is_empty())
    }

    pub(super) fn tabs(&mut self, ui: &mut Ui<'_>, page: Page, compact: bool) {
        let tabs = match page {
            Page::AdaptiveEngine => &[
                (Tab::Setup, t!("common.setup")),
                (Tab::Presets, t!("common.presets")),
                (Tab::Rules, t!("common.exclusions")),
                (Tab::Status, t!("common.status")),
            ][..],
            Page::CpuSetsSoft | Page::ProcessorAffinityHard => &[
                (Tab::Setup, t!("common.setup")),
                (Tab::Presets, t!("common.presets")),
                (Tab::Status, t!("common.status")),
            ],
            Page::CpuLimiter => &[
                (Tab::Setup, t!("common.setup")),
                (Tab::Rules, t!("common.rules")),
                (Tab::Status, t!("common.status")),
            ],
            Page::InstanceBalancing => &[
                (Tab::Setup, t!("common.setup")),
                (Tab::Status, t!("common.status")),
            ],
            _ => return,
        };
        let setup_invalid = self
            .invalid_profiles(page)
            .into_iter()
            .any(|invalid| invalid);
        super::widgets::editor_tabs_with_errors(
            ui,
            self.tabs.entry(page).or_default(),
            tabs,
            compact,
            |tab| *tab == Tab::Setup && setup_invalid,
        );
    }

    pub(super) fn tab(&self, page: Page) -> Tab {
        self.tabs.get(&page).copied().unwrap_or_default()
    }

    pub(super) fn prepare_page(&mut self, page: Page) {
        if self.page == Some(page) {
            return;
        }
        let adaptive_numbers = std::mem::take(&mut self.adaptive_numbers);
        let limiter_numbers = std::mem::take(&mut self.limiter_numbers);
        self.reset();
        self.page = Some(page);
        self.adaptive_numbers = adaptive_numbers;
        self.limiter_numbers = limiter_numbers;
    }

    pub(super) fn view(
        &mut self,
        ui: &mut Ui<'_>,
        page: Page,
        settings: &mut SettingsEditor,
        status: &RuntimeStatusSnapshot,
    ) {
        let features = &status.feature_status;
        let invalid = self.invalid_profiles(page);
        match page {
            Page::AdaptiveEngine => self.adaptive(ui, settings),
            Page::CpuLimiter => self.limiter(ui, settings, &features.cpu_limiter),
            Page::CpuSetsSoft | Page::ProcessorAffinityHard => {
                let hard = page == Page::ProcessorAffinityHard;
                let status = if hard {
                    &features.processor_affinity_hard
                } else {
                    &features.cpu_sets_soft
                };
                self.allocation(ui, settings, hard, status);
            }
            Page::InstanceBalancing => {
                self.instance_balancing(ui, settings, &features.instance_balancing);
            }
            _ => {}
        }
        if self.invalid_profiles(page) != invalid {
            ui.request_repaint();
        }
    }

    pub(super) fn observe_runtime(
        &mut self,
        ui: &mut Ui<'_>,
        page: Page,
        status: &RuntimeStatusSnapshot,
    ) {
        let features = &status.feature_status;
        let (observer, key, error) = match page {
            Page::AdaptiveEngine => (
                &mut self.adaptive_error,
                "adaptive-engine-runtime",
                &features.adaptive_engine_process.last_error,
            ),
            Page::CpuLimiter => (
                &mut self.limiter_error,
                "cpu-limiter-runtime",
                &features.cpu_limiter.last_error,
            ),
            Page::InstanceBalancing => (
                &mut self.instance_error,
                "instance-balancing-runtime",
                &features.instance_balancing.last_error,
            ),
            _ => return,
        };
        observer.update(ui, key, error.as_deref(), Tone::Danger);
    }

    fn load_topology(&mut self, ui: &mut Ui<'_>) {
        self.topology
            .get_or_insert_with(|| read_topology(ui, "cpu_allocation.topology_unavailable"));
    }

    pub(super) fn presets(&mut self, ui: &mut Ui<'_>, page: Page, settings: &mut SettingsEditor) {
        if page == Page::AdaptiveEngine {
            let invalid = self.invalid_profiles(page);
            self.adaptive_preset_panel(ui, settings);
            if self.invalid_profiles(page) != invalid {
                ui.request_repaint();
            }
        } else {
            let topology = self
                .topology
                .get_or_insert_with(|| read_topology(ui, "cpu_allocation.topology_unavailable"));
            allocation_presets(
                ui,
                &mut self.allocation_preset,
                settings,
                topology,
                page == Page::ProcessorAffinityHard,
            );
            self.editor_open = modal_open(ui);
        }
    }
}

fn status_badge(ui: &mut Ui<'_>, key: &str, detail: &str) {
    ui.badge(t!(key))
        .tone(match key {
            "common.applied" => Tone::Success,
            "common.waiting" => Tone::Warning,
            "common.error" => Tone::Danger,
            _ => Tone::Neutral,
        })
        .when(!detail.is_empty(), |badge| badge.tooltip(detail));
}

fn cpu_dialog_body_height(ui: &Ui<'_>) -> f32 {
    // Reserve room for the dialog title, app identity, and footer on a compact window.
    (ui.window_size().1 - 208.0).clamp(100.0, 350.0)
}

fn read_topology(ui: &mut Ui<'_>, message: &'static str) -> Result<CpuTopology, String> {
    crate::cpu_allocation::processor_topology().inspect_err(|error| {
        notifications::warning(ui, t!(message, error = error));
    })
}

pub(super) fn all_processors(topology: &CpuTopology, hard: bool) -> Option<CpuSelection> {
    CpuSelection::bind(
        topology,
        topology
            .processors()
            .iter()
            .map(|entry| entry.id)
            .filter(|id| !hard || id.group == 0)
            .collect(),
    )
    .ok()
}

fn valid_selection(selection: &CpuSelection, topology: &CpuTopology, hard: bool) -> bool {
    verify_selection(selection, topology, hard).is_ok()
}

fn verify_selection(
    selection: &CpuSelection,
    topology: &CpuTopology,
    hard: bool,
) -> Result<(), SavedSelectionError> {
    if hard {
        selection.resolve_group_zero(topology).map(|_| ())
    } else {
        selection.resolve_processors(topology).map(|_| ())
    }
}

pub(super) fn processor_picker(
    ui: &mut Ui<'_>,
    selection: &mut CpuSelection,
    topology: Option<&CpuTopology>,
    hard: bool,
    presets: &[CpuAllocationPreset],
) -> bool {
    processor_picker_with_open(ui, selection, topology, hard, presets, false)
}

fn processor_picker_with_open(
    ui: &mut Ui<'_>,
    selection: &mut CpuSelection,
    topology: Option<&CpuTopology>,
    hard: bool,
    presets: &[CpuAllocationPreset],
    initially_open: bool,
) -> bool {
    processor_picker_view(
        ui,
        selection,
        topology,
        hard,
        presets,
        ProcessorPickerLayout::Collapsible { initially_open },
    )
}

enum ProcessorPickerLayout {
    Collapsible { initially_open: bool },
    Preset,
}

fn processor_picker_view(
    ui: &mut Ui<'_>,
    selection: &mut CpuSelection,
    topology: Option<&CpuTopology>,
    hard: bool,
    presets: &[CpuAllocationPreset],
    layout: ProcessorPickerLayout,
) -> bool {
    let Some(topology) = topology else {
        ui.text(t!(
            "cpu_allocation.topology_unavailable",
            error = t!("cpu_allocation.selection_unavailable")
        ));
        return false;
    };
    let preset_editor = matches!(layout, ProcessorPickerLayout::Preset);
    let validation = verify_selection(selection, topology, hard);
    if !preset_editor || validation.is_err() {
        ui.text(selection_text(selection)).muted();
    }
    let mut changed = false;
    if let Err(error) = validation {
        ui.text(saved_selection_error(error)).w_fill().muted();
        if let Some(reviewed) = selection
            .rebind(topology)
            .ok()
            .filter(|reviewed| valid_selection(reviewed, topology, hard))
        {
            if ui
                .button(t!("cpu_allocation.use_this_selection"))
                .outline()
                .clicked()
            {
                *selection = reviewed;
                changed = true;
            }
        }
    }
    let mut choices_and_grid = |ui: &mut Ui<'_>| {
        let visible = crate::cpu_allocation::logical_processors_for_topology(topology)
            .into_iter()
            .filter(|(id, _)| !hard || id.group == 0)
            .collect::<Vec<_>>();
        let mut choices = match core_presets(topology, &visible) {
            Ok(choices) => choices,
            Err(error) => {
                ui.text(t!("cpu_allocation.topology_unavailable", error = error));
                Vec::new()
            }
        };
        for preset in presets {
            match verify_selection(&preset.selection, topology, hard) {
                Ok(()) => choices.push((preset.selection.clone(), preset.name.clone())),
                Err(error) => {
                    ui.text(format!(
                        "{} · {}",
                        preset.name,
                        saved_selection_error(error)
                    ))
                    .w_fill()
                    .muted();
                }
            }
        }
        if preset_editor {
            let title = t!("cpu_allocation.core_presets");
            let selected = choices
                .iter()
                .find(|(candidate, _)| candidate == selection)
                .map(|(candidate, _)| candidate.clone());
            let choices = choices
                .into_iter()
                .map(|(candidate, name)| (Some(candidate), name))
                .collect::<Vec<_>>();
            if let Some(picked) = ui.field(&title).children(|ui| {
                super::widgets::preset_select(
                    ui,
                    &title,
                    &t!("common.custom"),
                    cpui::Sizing::FILL,
                    selected,
                    &choices,
                )
            }) {
                *selection = picked;
                changed = true;
            }
        } else {
            changed |= select(ui, "cpu_allocation.core_presets", selection, &choices);
        }
        let valid = valid_selection(selection, topology, hard);
        let mut members = selection.processors().to_vec();
        if preset_editor && valid {
            ui.text(t!(
                "cpu_allocation.preset_selected_count",
                count = members.len(),
                total = visible.len()
            ))
            .muted();
        }
        let frequencies = if let [group] = topology.groups() {
            ui.local_mut(
                ("processor-max-frequencies", group.number, group.active_mask),
                || crate::cpu::processor_max_frequencies(topology),
                |frequencies| *frequencies,
            )
        } else {
            None
        };
        if processor_grid::processor_grid(
            ui,
            topology,
            frequencies.as_ref(),
            &visible,
            &mut members,
            valid,
        ) {
            if let Ok(bound) = CpuSelection::bind(topology, members) {
                *selection = bound;
                changed = true;
            }
        }
    };
    match layout {
        ProcessorPickerLayout::Collapsible { initially_open } => {
            ui.collapsible(t!("cpu_limiter.choose_processors"))
                .default_open(initially_open)
                .children(choices_and_grid);
        }
        ProcessorPickerLayout::Preset => {
            choices_and_grid(ui);
            if changed {
                ui.request_repaint();
            }
        }
    }
    changed
}

fn switch(ui: &mut Ui<'_>, key: &str, value: &mut bool) -> bool {
    ui.switch(value, t!(key)).changed()
}

fn profile_index(settings: &SettingsEditor) -> usize {
    usize::from(settings.selected_power_source() == PowerSourceProfile::OnBattery)
}

fn percentage_setting(
    ui: &mut Ui<'_>,
    key: &'static str,
    label: &str,
    value: &mut u8,
    range: RangeInclusive<u8>,
    numbers: Option<&mut LimitDrafts>,
) -> bool {
    let label = format!("{label} (%)");
    setting_row(ui, &label, None, |ui| {
        ui.row()
            .w_fill()
            .max_w(320)
            .gap(8)
            .items_center()
            .children(|ui| {
                let slider = ui.slider(value, range.clone()).aria_label(&label).changed();
                let entry = if let Some(numbers) = numbers {
                    if slider {
                        numbers.remove(key);
                    }
                    limit_number(ui, key, &label, value, range, numbers)
                } else {
                    let mut changed = u32::from(*value);
                    let range = u32::from(*range.start())..=u32::from(*range.end());
                    let edited = percentage_number_input(ui, &mut changed, &range, &label);
                    *value = changed as u8;
                    edited
                };
                slider || entry
            })
    })
}

fn numeric_setting<
    N: cpui::Num + Ord + From<u8> + FromStr + ToString + Add<Output = N> + Sub<Output = N>,
>(
    ui: &mut Ui<'_>,
    key: &'static str,
    value: &mut N,
    range: RangeInclusive<N>,
    numbers: Option<&mut LimitDrafts>,
) -> bool {
    let Some(numbers) = numbers else {
        return number(ui, key, value, range);
    };
    let label = t!(key);
    setting_row(ui, &label, None, |ui| {
        limit_number(ui, key, &label, value, range, numbers)
    })
}

fn limit_number<
    N: Copy + Ord + From<u8> + FromStr + ToString + Add<Output = N> + Sub<Output = N>,
>(
    ui: &mut Ui<'_>,
    key: &'static str,
    label: &str,
    value: &mut N,
    range: RangeInclusive<N>,
    numbers: &mut LimitDrafts,
) -> bool {
    let original = *value;
    let mut raw = numbers
        .remove(key)
        .map_or_else(|| value.to_string(), |draft| draft.text);
    let (min, max) = (*range.start(), *range.end());
    ui.row().gap(4).items_center().children(|ui| {
        if step_button(ui, false, *value > min) {
            raw = (*value - N::from(1)).clamp(min, max).to_string();
        }
        restrict_unsigned(ui, &mut raw, &range, |ui, raw| {
            ui.text_input(raw).w(72).aria_label(label).response()
        });
        if step_button(ui, true, *value < max) {
            raw = (*value + N::from(1)).clamp(min, max).to_string();
        }
    });
    // A saved value can be valid for persistence even when its editor limits new input.
    if let Some(parsed) = raw
        .parse()
        .ok()
        .filter(|parsed| *parsed == original || range.contains(parsed))
    {
        *value = parsed;
    } else {
        let (min, max) = (min.to_string(), max.to_string());
        let message = format!("{label} · {min}–{max}");
        numbers.insert(key, InvalidNumber { text: raw, message });
    }
    *value != original
}

fn number<N: cpui::Num + Ord + FromStr + ToString>(
    ui: &mut Ui<'_>,
    key: &str,
    value: &mut N,
    range: RangeInclusive<N>,
) -> bool {
    let label = t!(key);
    setting_row(ui, &label, None, |ui| {
        bounded_number_input(ui, value, &range, &label, 144, false)
    })
}

fn select<V: Clone + PartialEq, T: std::fmt::Display>(
    ui: &mut Ui<'_>,
    key: &str,
    selected: &mut V,
    options: &[(V, T)],
) -> bool {
    let label = t!(key);
    setting_row(ui, &label, None, |ui| {
        ui.select(selected, options)
            .w(204)
            .aria_label(&label)
            .changed()
    })
}

#[cfg(test)]
mod tests {
    use cpui::{
        accesskit::{Action, ActionRequest, Rect, Role, TreeId},
        Context,
    };
    use rust_i18n::t;

    pub(super) fn invoke(context: &mut Context, role: Role, label: &str) {
        let tree = context.accessibility();
        let (id, _) = tree
            .nodes
            .iter()
            .find(|(_, node)| node.role() == role && node.label() == Some(label))
            .unwrap_or_else(|| panic!("missing {role:?} {label}"));
        assert!(context.accessibility_action(ActionRequest {
            action: Action::Click,
            target_tree: TreeId::ROOT,
            target_node: *id,
            data: None,
        }));
    }

    pub(super) fn compact_dialog_geometry(context: &Context) -> (Rect, Rect) {
        let tree = context.accessibility();
        let bounds = |role, label: Option<&str>| {
            tree.nodes
                .iter()
                .find(|(_, node)| {
                    node.role() == role && label.is_none_or(|l| node.label() == Some(l))
                })
                .and_then(|(_, node)| node.bounds())
                .unwrap_or_else(|| panic!("missing {role:?} bounds"))
        };
        let dialog = bounds(Role::Dialog, None);
        let save = bounds(Role::Button, Some(t!("common.save").as_ref()));
        assert!(dialog.y0 >= 16.0 && save.y1 <= 454.0);
        (dialog, save)
    }
}
