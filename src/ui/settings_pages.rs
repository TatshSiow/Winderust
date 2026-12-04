use super::design;
use super::widgets::{self, Choice};
use super::widgets::{action_button, button, pick_list, text_input};
use crate::rules::execution_failure::{
    MAX_EXECUTION_FAILURE_SUPPRESSION_THRESHOLD, MIN_EXECUTION_FAILURE_SUPPRESSION_THRESHOLD,
};
use crate::ui::scrolling::scrollable;
use crate::{config::*, ui::Page};
use iced::widget::{column, row, text};
use iced::{Color, Element, Fill, Padding, Theme};
use rust_i18n::t;
use std::sync::Arc;

#[derive(Default)]
pub(super) struct Editor {
    pub(super) hotkey_capture: Option<ShortcutSlot>,
    pub(super) show_shortcut_capture_error: Option<&'static str>,
    color: Option<String>,
    failure_threshold: Option<String>,
    accent_expanded: bool,
    process_guard_expanded: bool,
    picker: Option<super::pickers::ColorDraft>,
    editing_color: Option<u32>,
    active_check: Option<Arc<UpdateCheck>>,
    pub(super) latest: Option<String>,
    pub(super) download: Option<String>,
    update_failed: bool,
    pub(super) show_update: bool,
    pub(super) replace_settings_open: bool,
}

#[derive(Debug)]
pub(super) struct UpdateCheck {
    channel: UpdateChannel,
    notify: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SearchHotkeySlot {
    Primary,
    Secondary,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ShortcutSlot {
    Search(SearchHotkeySlot),
    ShowWinderust,
}
impl SearchHotkeySlot {
    fn binding(self, settings: &SearchHotkeys) -> &KeyboardShortcut {
        match self {
            Self::Primary => &settings.primary,
            Self::Secondary => &settings.secondary,
        }
    }
    fn binding_mut(self, settings: &mut SearchHotkeys) -> &mut KeyboardShortcut {
        match self {
            Self::Primary => &mut settings.primary,
            Self::Secondary => &mut settings.secondary,
        }
    }
}
#[derive(Debug, Clone, Copy)]
pub(super) enum Flag {
    Enabled,
    Startup,
    Minimized,
    Tray,
    CrossSession,
    FeatureCounts,
    CardStatus,
    AdvancedValues,
    AdvancedControls,
    UpdateCheck,
}
#[derive(Debug, Clone)]
pub(super) enum Message {
    Flag(Flag, bool),
    RecordShortcut(ShortcutSlot),
    CancelShortcut,
    SetSearchHotkey(SearchHotkeySlot, Option<KeyboardShortcut>),
    ResetSearchHotkeys,
    ToggleProcessGuard,
    SetProcessGuardEnabled(&'static str, bool),
    ResetProcessGuard,
    SetShowWinderustShortcut(Option<ShowWinderustShortcut>),
    Language(AppLanguage),
    Animation(AnimationMode),
    Theme(AppThemeMode),
    AccentSource(AccentColorSource),
    AccentHex(String),
    ToggleAccent,
    OpenColorPicker(u32),
    PickerHue(u16),
    PickerSv(f32, f32),
    PickerPercent(super::pickers::ColorPercent, String),
    PickerHex(String),
    CancelColorPicker,
    ColorPicked(Color),
    EditColor(u32),
    ReplaceColor(u32, u32),
    Accent(u32),
    AddColor,
    RemoveColor(usize),
    FailureThreshold(String),
    Channel(UpdateChannel),
    Check,
    CheckStartup,
    Checked(Arc<UpdateCheck>, Result<(String, Option<String>), ()>),
    Open(String),
    OpenUpdate(String),
    Export,
    Import,
    ReplaceSettingsPrompt(bool),
    ConfirmReplaceSettings,
    DismissUpdate,
}

fn parse_failure_threshold(value: &str) -> Option<u8> {
    let threshold = value.parse().ok()?;
    (crate::rules::normalize_execution_failure_suppression_threshold(threshold) == threshold)
        .then_some(threshold)
}

impl Editor {
    pub(super) fn has_invalid_failure_threshold(&self) -> bool {
        self.failure_threshold
            .as_deref()
            .is_some_and(|value| parse_failure_threshold(value).is_none())
    }

    pub(super) fn has_invalid_inputs(&self) -> bool {
        self.has_invalid_failure_threshold() || self.has_invalid_accent()
    }

    pub(super) fn has_invalid_accent(&self) -> bool {
        self.color
            .as_deref()
            .is_some_and(|value| parse_color(value).is_none())
    }

    pub(super) fn reset_drafts(&mut self) {
        self.dismiss_picker();
        self.cancel_shortcut_capture();
        self.color = None;
        self.failure_threshold = None;
        self.replace_settings_open = false;
    }

    pub(super) fn cancel_shortcut_capture(&mut self) {
        self.hotkey_capture = None;
        self.show_shortcut_capture_error = None;
    }

    pub(super) fn reset_update_check(&mut self) {
        self.active_check = None;
        self.latest = None;
        self.download = None;
        self.update_failed = false;
        self.show_update = false;
    }

    pub(super) fn begin_check(
        &mut self,
        channel: UpdateChannel,
        notify: bool,
    ) -> Option<Arc<UpdateCheck>> {
        if self.active_check.is_some() {
            return None;
        }
        let check = Arc::new(UpdateCheck { channel, notify });
        self.active_check = Some(Arc::clone(&check));
        self.update_failed = false;
        Some(check)
    }

    fn update_status(&self) -> std::borrow::Cow<'_, str> {
        if self.active_check.is_some() {
            t!("about.checking")
        } else if self.update_failed {
            t!("about.update_check_failed")
        } else if self.download.is_some() {
            t!("about.update_available")
        } else if self.latest.is_some() {
            t!("about.up_to_date")
        } else {
            t!("about.not_checked")
        }
    }

    pub(super) fn update_ui(&mut self, current_channel: UpdateChannel, message: Message) {
        match message {
            Message::OpenColorPicker(color) => {
                self.editing_color = None;
                self.picker = Some(super::pickers::ColorDraft::new(color));
            }
            Message::EditColor(color) => {
                self.editing_color = Some(color);
                self.picker = Some(super::pickers::ColorDraft::new(color));
            }
            Message::PickerHue(hue) => {
                if let Some(picker) = &mut self.picker {
                    picker.set_hue(hue);
                }
            }
            Message::PickerSv(s, v) => {
                if let Some(picker) = &mut self.picker {
                    picker.set_sv(s, v);
                }
            }
            Message::PickerPercent(field, input) => {
                if let Some(picker) = &mut self.picker {
                    picker.set_percent(field, input);
                }
            }
            Message::PickerHex(hex) => {
                if let Some(picker) = &mut self.picker {
                    picker.set_hex(hex);
                }
            }
            Message::CancelColorPicker => self.dismiss_picker(),
            Message::RecordShortcut(slot) => {
                self.hotkey_capture = Some(slot);
                self.show_shortcut_capture_error = None;
            }
            Message::CancelShortcut => self.cancel_shortcut_capture(),
            Message::ToggleAccent => self.accent_expanded = !self.accent_expanded,
            Message::ToggleProcessGuard => {
                self.process_guard_expanded = !self.process_guard_expanded
            }
            Message::DismissUpdate => self.show_update = false,
            Message::Checked(check, result) => {
                let Some(check) = self
                    .active_check
                    .take_if(|active| Arc::ptr_eq(active, &check))
                else {
                    return;
                };
                if check.channel != current_channel {
                    return;
                }
                match result {
                    Ok((version, url)) => {
                        self.latest = Some(version);
                        self.show_update = check.notify && url.is_some();
                        self.download = url;
                        self.update_failed = false;
                    }
                    Err(()) => self.update_failed = true,
                }
            }
            _ => unreachable!("Only UI preference messages belong in update_ui"),
        }
    }

    pub(super) fn update(&mut self, s: &mut Settings, m: Message) {
        match m {
            Message::ColorPicked(color) => {
                if self.picker.is_none() {
                    return;
                }
                let [r, g, b, _] = color.into_rgba8();
                let color = (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b);
                let message = self
                    .editing_color
                    .map_or(Message::Accent(color), |original| {
                        Message::ReplaceColor(original, color)
                    });
                self.dismiss_picker();
                self.update(s, message);
            }
            Message::SetSearchHotkey(slot, shortcut) => {
                let binding = slot.binding_mut(&mut s.general.search_hotkeys);
                if let Some(shortcut) = shortcut {
                    *binding = shortcut;
                } else {
                    binding.enabled = false;
                }
                self.cancel_shortcut_capture();
            }
            Message::ResetSearchHotkeys => {
                s.general.search_hotkeys = SearchHotkeys::default();
                self.cancel_shortcut_capture();
            }
            Message::SetProcessGuardEnabled(name, enabled) => {
                s.advanced.process_guard.set_enabled(name, enabled);
            }
            Message::ResetProcessGuard => s.advanced.process_guard = Default::default(),
            Message::SetShowWinderustShortcut(shortcut) => {
                s.general.show_winderust_shortcut = shortcut;
                self.cancel_shortcut_capture();
            }
            Message::RecordShortcut(_)
            | Message::CancelShortcut
            | Message::OpenColorPicker(_)
            | Message::PickerHue(_)
            | Message::PickerSv(..)
            | Message::PickerPercent(..)
            | Message::PickerHex(_)
            | Message::EditColor(_)
            | Message::CancelColorPicker => self.update_ui(s.general.update_channel, m),
            Message::Flag(flag, value) => match flag {
                Flag::Enabled => s.general.enabled = value,
                Flag::Startup => s.general.startup_with_windows = value,
                Flag::Minimized => s.general.start_minimized = value,
                Flag::Tray => s.general.hide_to_tray = value,
                Flag::CrossSession => s.general.allow_cross_session_process_control = value,
                Flag::FeatureCounts => s.general.show_enabled_feature_counts = value,
                Flag::CardStatus => s.general.show_feature_status_on_cards = value,
                Flag::AdvancedControls => s.advanced.show_advanced_controls = value,
                Flag::AdvancedValues => {
                    s.advanced.expose_all_priority_values = value;
                    if !value {
                        sanitize_advanced(s);
                    }
                }
                Flag::UpdateCheck => s.general.check_for_updates = value,
            },
            Message::Language(value) => {
                s.general.language = value;
                rust_i18n::set_locale(value.locale());
            }
            Message::Animation(value) => s.general.animation_mode = value,
            Message::Theme(value) => s.general.theme_mode = value,
            Message::AccentSource(value) => {
                s.general.accent.source = value;
                self.accent_expanded = value != AccentColorSource::Windows;
                if !self.accent_expanded {
                    self.color = None;
                }
            }
            Message::AccentHex(value) => {
                if let Some(color) = parse_color(&value) {
                    s.general.accent.custom_color = color;
                    s.general.accent.source = AccentColorSource::Custom;
                }
                self.color = Some(value);
            }
            Message::Accent(value) => {
                s.general.accent.custom_color = value;
                s.general.accent.source = AccentColorSource::Custom;
                self.color = None;
            }
            Message::AddColor => {
                let color = s.general.accent.custom_color;
                if !self.has_invalid_accent() {
                    s.general
                        .accent
                        .custom_colors
                        .retain(|stored| *stored != color);
                    s.general.accent.custom_colors.push(color);
                }
            }
            Message::ReplaceColor(original, color) => {
                if let Some(slot) = s
                    .general
                    .accent
                    .custom_colors
                    .iter_mut()
                    .find(|v| **v == original)
                {
                    *slot = color;
                    let mut seen = std::collections::HashSet::new();
                    s.general
                        .accent
                        .custom_colors
                        .retain(|value| seen.insert(*value));
                    if s.general.accent.source == AccentColorSource::Custom
                        && s.general.accent.custom_color == original
                    {
                        self.update(s, Message::Accent(color));
                    }
                }
            }
            Message::RemoveColor(index) => {
                if index < s.general.accent.custom_colors.len() {
                    s.general.accent.custom_colors.remove(index);
                }
            }
            Message::FailureThreshold(value) => {
                if let Some(threshold) = parse_failure_threshold(&value) {
                    s.advanced.execution_failure_suppression_threshold = threshold;
                }
                self.failure_threshold = Some(value);
            }
            Message::Channel(value) => {
                if s.general.update_channel != value {
                    s.general.update_channel = value;
                    self.reset_update_check();
                }
            }
            Message::Check | Message::CheckStartup => {}
            Message::Checked(..)
            | Message::DismissUpdate
            | Message::ToggleAccent
            | Message::ToggleProcessGuard => self.update_ui(s.general.update_channel, m),
            Message::Open(_)
            | Message::OpenUpdate(_)
            | Message::Export
            | Message::Import
            | Message::ReplaceSettingsPrompt(_)
            | Message::ConfirmReplaceSettings => {}
        }
    }
    fn search_hotkey_row<'a>(
        &self,
        s: &'a Settings,
        slot: SearchHotkeySlot,
        label: &str,
    ) -> Element<'a, Message> {
        let binding = slot.binding(&s.general.search_hotkeys);
        self.shortcut_row(
            label,
            ShortcutSlot::Search(slot),
            binding.enabled.then(|| binding.to_string()),
            Message::SetSearchHotkey(slot, None),
        )
    }

    fn shortcut_row<'a>(
        &self,
        label: &str,
        slot: ShortcutSlot,
        binding: Option<String>,
        clear: Message,
    ) -> Element<'a, Message> {
        let value = if self.hotkey_capture == Some(slot) {
            t!("settings.shortcut_record_prompt").to_string()
        } else {
            binding.unwrap_or_else(|| t!("common.disabled").into_owned())
        };
        widgets::setting_row(
            label,
            row![
                action_button(value).on_press(Message::RecordShortcut(slot)),
                action_button(t!("settings.clear_shortcut").to_string())
                    .style(widgets::tertiary_button)
                    .on_press(clear),
            ]
            .spacing(design::space::SMALL)
            .align_y(iced::Center),
        )
        .into()
    }

    pub(super) fn replace_settings_modal(&self) -> Element<'_, Message> {
        iced::widget::container(
            column![
                widgets::heading(
                    t!("settings.replace_settings_title").to_string(),
                    design::typography::DIALOG_TITLE,
                ),
                text(t!("settings.replace_settings_message").to_string())
                    .wrapping(text::Wrapping::WordOrGlyph),
                row![
                    iced::widget::Space::new().width(Fill),
                    action_button(t!("common.cancel").to_string())
                        .style(widgets::tertiary_button)
                        .on_press(Message::ReplaceSettingsPrompt(false)),
                    action_button(t!("settings.replace_settings_confirm").to_string())
                        .style(widgets::danger_button)
                        .on_press(Message::ConfirmReplaceSettings),
                ]
                .spacing(design::space::SMALL),
            ]
            .spacing(design::space::LARGE),
        )
        .padding(design::space::LARGE as u16)
        .width(Fill)
        .max_width(460)
        .style(widgets::surface)
        .into()
    }

    fn process_guard(&self, settings: &ProcessGuardSettings) -> Element<'static, Message> {
        let rows = iced::widget::Column::with_children(
            crate::foreground::BUILT_IN_PROCESS_EXCLUSIONS
                .iter()
                .map(|&name| {
                    widgets::setting_row_with_title(
                        column![text(name).wrapping(text::Wrapping::WordOrGlyph)].width(Fill),
                        widgets::switch(
                            settings.is_enabled(name),
                            Some(move |enabled| Message::SetProcessGuardEnabled(name, enabled)),
                        ),
                    )
                    .into()
                }),
        );
        widgets::setting_group(
            "settings.process_guard".to_owned(),
            self.process_guard_expanded,
            Message::ToggleProcessGuard,
            action_button(t!("settings.process_guard_reset").into_owned())
                .style(widgets::tertiary_button)
                .on_press_maybe(
                    (*settings != ProcessGuardSettings::default())
                        .then_some(Message::ResetProcessGuard),
                ),
            rows,
        )
    }

    pub(super) fn view<'a>(
        &'a self,
        page: Page,
        s: &'a Settings,
        can_replace_settings: bool,
        show_shortcut_error: Option<crate::backend::tray::ShortcutError>,
        scroll_clearance: f32,
    ) -> Element<'a, Message> {
        let flag_row = |key: &str, value, flag| {
            widgets::setting_row(
                key,
                widgets::switch(value, Some(move |value| Message::Flag(flag, value))),
            )
        };
        let flag = |key: &str, value, flag| {
            widgets::toggle_card(key, value, Some(move |value| Message::Flag(flag, value)))
        };
        let file_actions = || {
            let mut actions = vec![
                widgets::setting_row(
                    "settings.export_settings",
                    action_button(t!("settings.export_settings_open").to_string())
                        .on_press(Message::Export),
                )
                .into(),
                widgets::setting_row(
                    "settings.import_settings",
                    action_button(t!("settings.import_settings_open").to_string())
                        .on_press(Message::Import),
                )
                .into(),
            ];
            if can_replace_settings {
                actions.push(
                    action_button(t!("settings.replace_settings_open").to_string())
                        .on_press(Message::ReplaceSettingsPrompt(true))
                        .into(),
                );
            }
            widgets::settings_rows(actions)
        };
        let body = match page {
            Page::WinderustBehaviour => column![
                widgets::heading(
                    t!("settings.functionality").to_string(),
                    design::typography::BODY
                ),
                flag("settings.master_switch", s.general.enabled, Flag::Enabled),
                widgets::heading(
                    t!("settings.launch_settings").to_string(),
                    design::typography::BODY
                ),
                widgets::settings_card(widgets::settings_rows([
                    flag_row(
                        "settings.startup_windows",
                        s.general.startup_with_windows,
                        Flag::Startup
                    )
                    .into(),
                    flag_row(
                        "settings.start_minimized",
                        s.general.start_minimized,
                        Flag::Minimized
                    )
                    .into(),
                    flag_row("settings.hide_to_tray", s.general.hide_to_tray, Flag::Tray).into(),
                ])),
                widgets::heading(
                    t!("settings.advanced").to_string(),
                    design::typography::BODY
                ),
                widgets::settings_card(widgets::settings_rows([
                    flag_row(
                        "settings.allow_cross_session_process_control",
                        s.general.allow_cross_session_process_control,
                        Flag::CrossSession
                    )
                    .into(),
                    widgets::numeric_setting(
                        "settings.failure_suppression_threshold",
                        "",
                        move || {
                            widgets::stepper(
                                self.failure_threshold.as_deref().unwrap_or(
                                    &s.advanced
                                        .execution_failure_suppression_threshold
                                        .to_string(),
                                ),
                                u64::from(MIN_EXECUTION_FAILURE_SUPPRESSION_THRESHOLD)
                                    ..=u64::from(MAX_EXECUTION_FAILURE_SUPPRESSION_THRESHOLD),
                                1,
                                Some(Message::FailureThreshold),
                            )
                        },
                    ),
                ])),
                widgets::heading(
                    t!("settings.keyboard_shortcuts").to_string(),
                    design::typography::BODY
                ),
                widgets::settings_card(
                    column![
                        text(t!("settings.shortcut_help").to_string())
                            .size(design::typography::SECONDARY)
                            .style(text::secondary),
                        widgets::settings_rows([
                            self.search_hotkey_row(
                                s,
                                SearchHotkeySlot::Primary,
                                "settings.search_shortcut"
                            ),
                            self.search_hotkey_row(
                                s,
                                SearchHotkeySlot::Secondary,
                                "settings.search_alternate_shortcut"
                            ),
                            row![action_button(t!("settings.reset_shortcuts").to_string())
                                .on_press(Message::ResetSearchHotkeys)]
                            .into(),
                        ]),
                    ]
                    .spacing(design::space::MEDIUM),
                ),
                widgets::settings_card(
                    column![self.shortcut_row(
                        "settings.show_winderust_shortcut",
                        ShortcutSlot::ShowWinderust,
                        s.general.show_winderust_shortcut.map(|key| key.to_string()),
                        Message::SetShowWinderustShortcut(None),
                    )]
                    .extend(
                        self.show_shortcut_capture_error
                            .map(|key| t!(key).into_owned())
                            .or_else(|| show_shortcut_error.map(|error| error.localized()))
                            .map(|error| text(error)
                                .size(design::typography::CAPTION)
                                .style(text::danger)
                                .wrapping(text::Wrapping::WordOrGlyph)
                                .into())
                    )
                    .spacing(design::space::SMALL),
                ),
                widgets::heading(
                    t!("settings.settings_files").to_string(),
                    design::typography::BODY
                ),
                widgets::settings_card(file_actions()),
            ]
            .spacing(super::widgets::CARD_GAP),
            Page::LanguageAndAppearance => {
                let colors = iced_aw::Wrap::with_elements(
                    ACCENT_PALETTE
                        .iter()
                        .map(|color| {
                            color_button(
                                *color,
                                s.general.accent.source == AccentColorSource::Custom
                                    && s.general.accent.custom_color == *color,
                            )
                            .into()
                        })
                        .collect(),
                )
                .spacing(design::space::CONTROL)
                .line_spacing(design::space::CONTROL);
                let saved = iced_aw::Wrap::with_elements(
                    s.general
                        .accent
                        .custom_colors
                        .iter()
                        .enumerate()
                        .map(|(i, color)| {
                            let swatch = super::popover::context_menu(
                                u64::from(*color),
                                color_button(
                                    *color,
                                    s.general.accent.source == AccentColorSource::Custom
                                        && s.general.accent.custom_color == *color,
                                )
                                .into(),
                                move || {
                                    iced::widget::container(
                                        column![
                                            action_button(t!("common.edit").to_string())
                                                .width(Fill)
                                                .style(widgets::quiet)
                                                .on_press(Message::EditColor(*color)),
                                            action_button(t!("common.remove").to_string())
                                                .width(Fill)
                                                .style(widgets::danger_button)
                                                .on_press(Message::RemoveColor(i)),
                                        ]
                                        .spacing(design::space::TINY),
                                    )
                                    .width(140)
                                    .padding(design::space::SMALL as u16)
                                    .style(widgets::tooltip_surface)
                                    .into()
                                },
                            );
                            row![
                                swatch,
                                widgets::tooltip(
                                    widgets::icon_button("icons/pencil.svg")
                                        .on_press(Message::EditColor(*color)),
                                    text(t!("common.edit").to_string()),
                                    iced::widget::tooltip::Position::Top,
                                ),
                                widgets::rule_delete_button(Some(Message::RemoveColor(i))),
                            ]
                            .spacing(design::space::TINY)
                            .align_y(iced::Center)
                            .into()
                        })
                        .collect(),
                )
                .spacing(design::space::MEDIUM)
                .line_spacing(design::space::CONTROL);
                let picker = color_button(s.general.accent.custom_color, false)
                    .on_press(Message::OpenColorPicker(s.general.accent.custom_color));
                let custom = column![
                    text(t!("accent.color_palette").to_string()),
                    colors,
                    widgets::settings_divider(),
                    text(t!("accent.custom_colors").to_string()),
                    row![
                        picker,
                        text_input(
                            "#RRGGBB",
                            &self.color.clone().unwrap_or_else(|| format!(
                                "#{:06X}",
                                s.general.accent.custom_color
                            ))
                        )
                        .on_input(Message::AccentHex)
                        .width(130),
                        action_button(t!("accent.add_color").to_string())
                            .style(widgets::secondary_button)
                            .on_press_maybe(
                                (!self.has_invalid_accent()).then_some(Message::AddColor)
                            )
                    ]
                    .spacing(design::space::SMALL)
                    .align_y(iced::Center),
                    saved
                ]
                .spacing(design::space::COMPACT);
                column![
                    widgets::heading(
                        t!("settings.interface").to_string(),
                        design::typography::BODY
                    ),
                    widgets::settings_card(widgets::settings_rows([
                        widgets::setting_row(
                            "common.language",
                            pick_list(
                                AppLanguage::ALL
                                    .into_iter()
                                    .map(|v| Choice(v, v.native_label().to_owned()))
                                    .collect::<Vec<_>>(),
                                Some(Choice(
                                    s.general.language,
                                    s.general.language.native_label().to_owned()
                                )),
                                |v| Message::Language(v.0)
                            )
                            .width(design::SELECT_WIDTH)
                        )
                        .into(),
                        widgets::setting_row(
                            "common.theme",
                            pick_list(
                                AppThemeMode::ALL
                                    .into_iter()
                                    .map(|v| Choice(v, theme_label(v)))
                                    .collect::<Vec<_>>(),
                                Some(Choice(
                                    s.general.theme_mode,
                                    theme_label(s.general.theme_mode)
                                )),
                                |v| Message::Theme(v.0)
                            )
                            .width(design::SELECT_WIDTH)
                        )
                        .into(),
                        widgets::setting_row(
                            "settings.animation_mode",
                            pick_list(
                                AnimationMode::ALL
                                    .map(|v| Choice(v, animation_label(v)))
                                    .to_vec(),
                                Some(Choice(
                                    s.general.animation_mode,
                                    animation_label(s.general.animation_mode)
                                )),
                                |v| Message::Animation(v.0),
                            )
                            .width(design::SELECT_WIDTH),
                        )
                        .into(),
                    ])),
                    super::widgets::setting_group(
                        "accent.source".to_string(),
                        self.accent_expanded,
                        Message::ToggleAccent,
                        pick_list(
                            vec![
                                Choice(
                                    AccentColorSource::Windows,
                                    t!("accent.windows").to_string()
                                ),
                                Choice(AccentColorSource::Custom, t!("accent.custom").to_string())
                            ],
                            Some(Choice(
                                s.general.accent.source,
                                if s.general.accent.source == AccentColorSource::Windows {
                                    t!("accent.windows").to_string()
                                } else {
                                    t!("accent.custom").to_string()
                                }
                            )),
                            |v| Message::AccentSource(v.0)
                        )
                        .width(design::SELECT_WIDTH),
                        custom
                    ),
                    widgets::heading(
                        t!("settings.navigation_display").to_string(),
                        design::typography::BODY
                    ),
                    widgets::settings_card(widgets::settings_rows([
                        flag_row(
                            "settings.show_enabled_feature_counts",
                            s.general.show_enabled_feature_counts,
                            Flag::FeatureCounts
                        )
                        .into(),
                        flag_row(
                            "settings.show_feature_status_on_cards",
                            s.general.show_feature_status_on_cards,
                            Flag::CardStatus
                        )
                        .into(),
                    ])),
                ]
                .spacing(widgets::CARD_GAP)
            }
            Page::ExperimentalFeatures => column![
                widgets::heading(
                    t!("settings.control_visibility").to_string(),
                    design::typography::BODY
                ),
                widgets::settings_card(widgets::settings_rows([
                    flag_row(
                        "settings.expose_all_priority_values",
                        s.advanced.expose_all_priority_values,
                        Flag::AdvancedValues
                    )
                    .into(),
                    flag_row(
                        "settings.show_advanced_controls",
                        s.advanced.show_advanced_controls,
                        Flag::AdvancedControls
                    )
                    .into(),
                ])),
                self.process_guard(&s.advanced.process_guard),
            ]
            .spacing(widgets::CARD_GAP),
            Page::About => {
                let mut links = row![].spacing(design::space::SMALL);
                for (key, icon, url) in [
                    (
                        "about.github",
                        "icons/github.svg",
                        "https://github.com/TatshSiow/Winderust",
                    ),
                    (
                        "about.discord",
                        "icons/discord.svg",
                        "https://discord.gg/M7nctFZUxX",
                    ),
                    (
                        "about.documentation",
                        "icons/book-open.svg",
                        "https://github.com/TatshSiow/Winderust#readme",
                    ),
                    (
                        "about.license",
                        "icons/scale.svg",
                        "https://github.com/TatshSiow/Winderust/blob/main/LICENSE",
                    ),
                ] {
                    links = links.push(
                        button(
                            row![
                                super::navigation::glyph(icon),
                                text(t!(key).to_string()).size(design::typography::BODY),
                            ]
                            .spacing(design::space::SMALL)
                            .height(Fill)
                            .align_y(iced::Center),
                        )
                        .height(design::BUTTON_HEIGHT)
                        .padding([0, design::space::MEDIUM as u16])
                        .on_press(Message::Open(url.into())),
                    );
                }
                let identity = widgets::settings_card(
                    column![
                        row![
                            iced::widget::image(super::assets::logo())
                                .width(52)
                                .height(52),
                            column![
                                widgets::heading(
                                    t!("app.name").to_string(),
                                    design::typography::BODY
                                ),
                                text(t!("app.description").to_string())
                            ]
                            .spacing(design::space::SMALL)
                        ]
                        .spacing(design::space::LARGE)
                        .align_y(iced::Center),
                        text("Tatsh Siow"),
                        links
                    ]
                    .spacing(design::space::LARGE),
                );
                let updates = widgets::settings_card(super::widgets::settings_rows([
                    widgets::setting_row(
                        "about.update_channel",
                        row![
                            pick_list(
                                UpdateChannel::ALL
                                    .into_iter()
                                    .map(|v| Choice(v, channel_label(v)))
                                    .collect::<Vec<_>>(),
                                Some(Choice(
                                    s.general.update_channel,
                                    channel_label(s.general.update_channel)
                                )),
                                |v| Message::Channel(v.0)
                            )
                            .width(design::SELECT_WIDTH),
                            action_button(t!("about.check_for_updates").to_string())
                                .on_press_maybe(
                                    self.active_check.is_none().then_some(Message::Check)
                                )
                        ]
                        .spacing(design::space::MEDIUM),
                    )
                    .into(),
                    widgets::setting_row("about.update_status", text(self.update_status())).into(),
                    widgets::setting_row(
                        "about.latest_version",
                        text(self.latest.as_deref().unwrap_or("-")),
                    )
                    .into(),
                    widgets::setting_row("about.current_version", text(env!("CARGO_PKG_VERSION")))
                        .into(),
                    widgets::setting_row(
                        "about.automatic_check_for_updates_on_startup",
                        widgets::switch(
                            s.general.check_for_updates,
                            Some(|v| Message::Flag(Flag::UpdateCheck, v)),
                        ),
                    )
                    .into(),
                ]));
                let mut body = column![
                    widgets::heading(t!("nav.about").to_string(), design::typography::BODY),
                    identity,
                    widgets::heading(t!("about.updates").to_string(), design::typography::BODY),
                    updates
                ]
                .spacing(super::widgets::CARD_GAP);
                if let Some(url) = &self.download {
                    body = body.push(
                        action_button(t!("about.open_release_page").to_string())
                            .style(widgets::primary_button)
                            .on_press(Message::Open(url.clone())),
                    );
                }
                body
            }
            _ => column![],
        };
        let body = scrollable(body.padding(Padding::ZERO.bottom(scroll_clearance)))
            .id("settings-content")
            .height(Fill)
            .into();
        if page != Page::LanguageAndAppearance {
            return body;
        }
        let popup = self
            .picker
            .as_ref()
            .map(super::pickers::color)
            .unwrap_or_else(|| iced::widget::Space::new().into());
        iced_aw::DropDown::new(body, popup, self.picker.is_some())
            .width(336)
            .alignment(iced_aw::drop_down::Alignment::End)
            .offset(0.0)
            .on_dismiss(Message::CancelColorPicker)
            .into()
    }

    pub(super) fn picker_open(&self) -> bool {
        self.picker.is_some()
    }

    pub(super) fn dismiss_picker(&mut self) {
        self.picker = None;
        self.editing_color = None;
    }
}
fn color_button(color: u32, selected: bool) -> super::animated_controls::Button<'static, Message> {
    button(iced::widget::Space::new())
        .width(42)
        .height(42)
        .on_press(Message::Accent(color))
        .style(move |theme, status| {
            let mut style = widgets::quiet(theme, status);
            style.background = Some(rgb(color).into());
            if selected {
                style.border.width = 2.0;
                style.border.color = theme.palette().text;
            }
            style
        })
}
pub(super) fn rgb(color: u32) -> Color {
    Color::from_rgb8((color >> 16) as u8, (color >> 8) as u8, color as u8)
}
fn animation_label(value: AnimationMode) -> String {
    t!(match value {
        AnimationMode::On => "common.on",
        AnimationMode::Off => "common.off",
        AnimationMode::System => "theme.system",
    })
    .to_string()
}
fn theme_label(v: AppThemeMode) -> String {
    match v {
        AppThemeMode::System => t!("theme.system"),
        AppThemeMode::Light => t!("theme.light"),
        AppThemeMode::Dark => t!("theme.dark"),
        AppThemeMode::Amoled => t!("theme.amoled"),
    }
    .to_string()
}

fn channel_label(v: UpdateChannel) -> String {
    match v {
        UpdateChannel::Stable => t!("update_channel.stable"),
        UpdateChannel::PreRelease => t!("update_channel.pre_release"),
    }
    .to_string()
}
pub(super) fn theme(s: &GeneralSettings) -> Theme {
    use crate::platform::windows::appearance;
    let system = match appearance::read() {
        Ok(appearance) => Some(appearance),
        Err(error) => {
            eprintln!("Unable to read Windows appearance: {error}");
            None
        }
    };
    super::motion::set_enabled(
        s.animation_mode.enabled(
            system
                .as_ref()
                .is_some_and(|appearance| appearance.animations),
        ),
    );
    let contrast = if s.theme_mode == AppThemeMode::System {
        appearance::contrast_colors()
    } else {
        None
    };
    theme_from_appearance(s, system.as_ref(), contrast)
}

pub(super) fn theme_from_appearance(
    s: &GeneralSettings,
    system: Option<&crate::platform::windows::appearance::Appearance>,
    contrast: Option<crate::platform::windows::appearance::ContrastColors>,
) -> Theme {
    let light = match s.theme_mode {
        AppThemeMode::Light => true,
        AppThemeMode::Dark | AppThemeMode::Amoled => false,
        AppThemeMode::System => {
            if let Some(colors) = contrast {
                return design::contrast_theme(colors);
            }
            system.is_none_or(|appearance| appearance.light)
        }
    };
    let accent = if s.accent.source == AccentColorSource::Custom {
        Some(rgb(s.accent.custom_color))
    } else {
        system.map(|appearance| rgb(appearance.accent))
    };
    if s.theme_mode == AppThemeMode::Amoled {
        return design::amoled_theme(accent);
    }
    let palette = design::palette(light, accent);
    Theme::custom_with_fn("Winderust", palette, design::extended_palette)
}

fn sanitize_advanced(settings: &mut Settings) {
    if let Some(battery) = &mut settings.on_battery {
        sanitize_advanced(battery);
    }
    sanitize_visible_window_priority_values(settings);
    settings.process_priority.background_priority = settings
        .process_priority
        .background_priority
        .safe_when_advanced_disabled();
    settings.process_priority.foreground_priority = settings
        .process_priority
        .foreground_priority
        .safe_when_advanced_disabled();
    settings.thread_priority.background_priority = settings
        .thread_priority
        .background_priority
        .safe_when_advanced_disabled();
    settings.thread_priority.foreground_priority = settings
        .thread_priority
        .foreground_priority
        .safe_when_advanced_disabled();
    settings.io_priority.background_priority = settings
        .io_priority
        .background_priority
        .safe_when_advanced_disabled();
    settings.io_priority.foreground_priority = settings
        .io_priority
        .foreground_priority
        .safe_when_advanced_disabled();
    settings.gpu_priority.background_priority = settings
        .gpu_priority
        .background_priority
        .safe_when_advanced_disabled();
    settings.gpu_priority.foreground_priority = settings
        .gpu_priority
        .foreground_priority
        .safe_when_advanced_disabled();
    settings
        .adaptive_engine_process
        .io_priority
        .background_priority = settings
        .adaptive_engine_process
        .io_priority
        .background_priority
        .safe_when_advanced_disabled();
    settings.adaptive_engine_process.background_priority = settings
        .adaptive_engine_process
        .background_priority
        .safe_when_advanced_disabled();
    settings.adaptive_engine_process.focus_process_priority = settings
        .adaptive_engine_process
        .focus_process_priority
        .safe_when_advanced_disabled();
    settings
        .adaptive_engine_process
        .io_priority
        .foreground_priority = settings
        .adaptive_engine_process
        .io_priority
        .foreground_priority
        .safe_when_advanced_disabled();
    settings
        .adaptive_engine_process
        .thread_priority
        .background_priority = settings
        .adaptive_engine_process
        .thread_priority
        .background_priority
        .safe_when_advanced_disabled();
    settings
        .adaptive_engine_process
        .thread_priority
        .foreground_priority = settings
        .adaptive_engine_process
        .thread_priority
        .foreground_priority
        .safe_when_advanced_disabled();
    settings
        .adaptive_engine_process
        .gpu_priority
        .background_priority = settings
        .adaptive_engine_process
        .gpu_priority
        .background_priority
        .safe_when_advanced_disabled();
    settings
        .adaptive_engine_process
        .gpu_priority
        .foreground_priority = settings
        .adaptive_engine_process
        .gpu_priority
        .foreground_priority
        .safe_when_advanced_disabled();
    for rule in &mut settings.process_priority.exclusions {
        let foreground = rule
            .process_priority_override(true, false)
            .safe_when_advanced_disabled();
        let visible_window = rule
            .process_priority_override(false, true)
            .safe_when_advanced_disabled();
        let background = rule
            .process_priority_override(false, false)
            .safe_when_advanced_disabled();
        rule.set_process_priority_override(true, false, foreground);
        rule.set_process_priority_override(false, true, visible_window);
        rule.set_process_priority_override(false, false, background);
    }
    for rule in &mut settings.thread_priority.exclusions {
        let foreground = rule
            .thread_priority_override(true, false)
            .safe_when_advanced_disabled();
        let visible_window = rule
            .thread_priority_override(false, true)
            .safe_when_advanced_disabled();
        let background = rule
            .thread_priority_override(false, false)
            .safe_when_advanced_disabled();
        rule.set_thread_priority_override(true, false, foreground);
        rule.set_thread_priority_override(false, true, visible_window);
        rule.set_thread_priority_override(false, false, background);
    }
    for rule in &mut settings.io_priority.exclusions {
        let foreground = rule
            .io_priority_override(true, false)
            .safe_when_advanced_disabled();
        let visible_window = rule
            .io_priority_override(false, true)
            .safe_when_advanced_disabled();
        let background = rule
            .io_priority_override(false, false)
            .safe_when_advanced_disabled();
        rule.set_io_priority_override(true, false, foreground);
        rule.set_io_priority_override(false, true, visible_window);
        rule.set_io_priority_override(false, false, background);
    }
    for rule in &mut settings.gpu_priority.exclusions {
        let foreground = rule
            .gpu_priority_override(true, false)
            .safe_when_advanced_disabled();
        let visible_window = rule
            .gpu_priority_override(false, true)
            .safe_when_advanced_disabled();
        let background = rule
            .gpu_priority_override(false, false)
            .safe_when_advanced_disabled();
        rule.set_gpu_priority_override(true, false, foreground);
        rule.set_gpu_priority_override(false, true, visible_window);
        rule.set_gpu_priority_override(false, false, background);
    }
}
fn sanitize_visible_window_priority_values(settings: &mut Settings) {
    settings.process_priority.visible_window_priority = settings
        .process_priority
        .visible_window_priority
        .safe_when_advanced_disabled();
    settings.thread_priority.visible_window_priority = settings
        .thread_priority
        .visible_window_priority
        .safe_when_advanced_disabled();
    settings.io_priority.visible_window_priority = settings
        .io_priority
        .visible_window_priority
        .safe_when_advanced_disabled();
    settings.gpu_priority.visible_window_priority = settings
        .gpu_priority
        .visible_window_priority
        .safe_when_advanced_disabled();
    settings
        .adaptive_engine_process
        .io_priority
        .visible_window_priority = settings
        .adaptive_engine_process
        .io_priority
        .visible_window_priority
        .safe_when_advanced_disabled();
    settings.adaptive_engine_process.visible_window_priority = settings
        .adaptive_engine_process
        .visible_window_priority
        .safe_when_advanced_disabled();
    settings
        .adaptive_engine_process
        .thread_priority
        .visible_window_priority = settings
        .adaptive_engine_process
        .thread_priority
        .visible_window_priority
        .safe_when_advanced_disabled();
    settings
        .adaptive_engine_process
        .gpu_priority
        .visible_window_priority = settings
        .adaptive_engine_process
        .gpu_priority
        .visible_window_priority
        .safe_when_advanced_disabled();
}

const ACCENT_PALETTE: [u32; 48] = [
    0xa7e957, 0xc7f36d, 0x8fd14f, 0x65b741, 0x3f8f34, 0x2f6f34, 0xd8c75b, 0xffc857, 0xe0a93a,
    0xb9802f, 0x8d6128, 0xff8f5a, 0xe46845, 0xbb4c38, 0x8d382f, 0x6a2f2a, 0x4fc3a5, 0x2aa889,
    0x167c68, 0x0f5f54, 0x76d0b2, 0xa8d6a1, 0xd1e3a4, 0xf2e5a0, 0xe8d7b2, 0xc7b58f, 0xa8946d,
    0x786a50, 0x9bbf74, 0x7fa15d, 0x5d8048, 0x3f6038, 0xd9a441, 0xbf8033, 0xa45f31, 0x7d452e,
    0xd96f6a, 0xb85b58, 0x8d4645, 0x633839, 0x8aa49a, 0x6f877d, 0x53665f, 0x3d4d47, 0xc1b897,
    0xa8a07d, 0x837c61, 0x625d48,
];
pub(super) fn parse_color(value: &str) -> Option<u32> {
    let value = value.trim().strip_prefix('#').unwrap_or(value.trim());
    (value.len() == 6)
        .then(|| u32::from_str_radix(value, 16).ok())
        .flatten()
}
#[cfg(test)]
mod tests {
    #[test]
    fn about_links_center_their_contents_and_open_the_matching_destination() {
        use iced::advanced::{layout, widget::Tree, Layout, Shell};
        use iced::{mouse, Event, Rectangle, Size};

        fn links(layout: Layout<'_>) -> Option<Layout<'_>> {
            if layout.children().count() == 4
                && layout
                    .children()
                    .all(|child| child.bounds().height == design::BUTTON_HEIGHT as f32)
            {
                Some(layout)
            } else {
                layout.children().find_map(links)
            }
        }

        let editor = Editor::default();
        let settings = Settings::default();
        let renderer = iced::Renderer::new(design::typography::FONT, iced::Pixels(14.0));
        for width in [780.0, 1200.0] {
            let mut view = editor.view(Page::About, &settings, false, None, 0.0);
            let mut tree = Tree::new(&view);
            let bounds = Rectangle::with_size(Size::new(width, 540.0));
            let node = view.as_widget_mut().layout(
                &mut tree,
                &renderer,
                &layout::Limits::new(Size::ZERO, bounds.size()),
            );
            let links = links(Layout::new(&node)).expect("About link buttons");
            for (button, url) in links.children().zip([
                "https://github.com/TatshSiow/Winderust",
                "https://discord.gg/M7nctFZUxX",
                "https://github.com/TatshSiow/Winderust#readme",
                "https://github.com/TatshSiow/Winderust/blob/main/LICENSE",
            ]) {
                let center = button.bounds().center();
                let mut content = button;
                while content.children().count() == 1 {
                    content = content.children().next().unwrap();
                }
                assert_eq!(content.children().count(), 2, "icon and label");
                for child in content.children() {
                    assert!((child.bounds().center_y() - center.y).abs() < 0.01);
                }
                let mut messages = Vec::new();
                for event in [
                    mouse::Event::ButtonPressed(mouse::Button::Left),
                    mouse::Event::ButtonReleased(mouse::Button::Left),
                ] {
                    view.as_widget_mut().update(
                        &mut tree,
                        &Event::Mouse(event),
                        Layout::new(&node),
                        mouse::Cursor::Available(center),
                        &renderer,
                        &mut iced::advanced::clipboard::Null,
                        &mut Shell::new(&mut messages),
                        &bounds,
                    );
                }
                assert!(matches!(messages.as_slice(), [Message::Open(actual)] if actual == url));
            }
        }
    }

    #[test]
    fn process_guard_preferences_stage_each_entry_and_reset() {
        let mut editor = Editor::default();
        let mut settings = Settings::default();
        let audiodg = "audiodg.exe";
        let wudfhost = "wudfhost.exe";

        let guard = |settings: &Settings, name| settings.advanced.process_guard.is_enabled(name);
        assert!(guard(&settings, audiodg));
        assert!(guard(&settings, wudfhost));

        editor.update(
            &mut settings,
            Message::SetProcessGuardEnabled(audiodg, false),
        );
        assert!(!guard(&settings, audiodg));
        assert!(guard(&settings, wudfhost));
        editor.update(
            &mut settings,
            Message::SetProcessGuardEnabled(wudfhost, false),
        );
        assert!(!guard(&settings, audiodg));
        assert!(!guard(&settings, wudfhost));
        editor.update(
            &mut settings,
            Message::SetProcessGuardEnabled(audiodg, true),
        );
        assert!(guard(&settings, audiodg));
        assert!(!guard(&settings, wudfhost));

        editor.update(&mut settings, Message::ResetProcessGuard);
        assert!(crate::foreground::BUILT_IN_PROCESS_EXCLUSIONS
            .iter()
            .all(|name| guard(&settings, name)));
    }

    #[test]
    fn search_hotkey_record_clear_and_reset_keep_slots_independent() {
        let mut editor = Editor::default();
        let mut settings = Settings::default();
        let original = settings.general.search_hotkeys.clone();
        editor.update_ui(
            settings.general.update_channel,
            Message::RecordShortcut(ShortcutSlot::Search(SearchHotkeySlot::Primary)),
        );
        assert_eq!(
            editor.hotkey_capture,
            Some(ShortcutSlot::Search(SearchHotkeySlot::Primary))
        );
        assert_eq!(settings.general.search_hotkeys, original);
        let shortcut = super::super::hotkeys::capture(
            &iced::keyboard::Key::Character("j".into()),
            iced::keyboard::Modifiers::CTRL,
        )
        .unwrap();
        editor.update(
            &mut settings,
            Message::SetSearchHotkey(SearchHotkeySlot::Primary, Some(shortcut.clone())),
        );
        assert_eq!(settings.general.search_hotkeys.primary, shortcut);
        assert_eq!(
            settings.general.search_hotkeys.secondary,
            original.secondary
        );
        assert!(editor.hotkey_capture.is_none());
        editor.update(
            &mut settings,
            Message::SetSearchHotkey(SearchHotkeySlot::Secondary, None),
        );
        assert!(!settings.general.search_hotkeys.secondary.enabled);
        editor.update(&mut settings, Message::ResetSearchHotkeys);
        assert_eq!(settings.general.search_hotkeys, original);
    }

    #[test]
    fn ui_only_preferences_need_no_mutable_settings() {
        let settings = Settings::default();
        let channel = settings.general.update_channel;
        let mut editor = Editor::default();
        assert_eq!(editor.update_status(), t!("about.not_checked"));
        editor.update_ui(channel, Message::ToggleAccent);
        assert!(editor.accent_expanded);
        let check = editor.begin_check(channel, true).unwrap();
        assert_eq!(editor.update_status(), t!("about.checking"));
        editor.update_ui(
            channel,
            Message::Checked(check, Ok(("next".into(), Some("url".into())))),
        );
        assert!(editor.active_check.is_none());
        assert!(editor.show_update);
        assert_eq!(editor.update_status(), t!("about.update_available"));
        editor.update_ui(channel, Message::DismissUpdate);
        assert!(!editor.show_update);
        let check = editor.begin_check(channel, false).unwrap();
        assert_eq!(editor.update_status(), t!("about.checking"));
        editor.update_ui(channel, Message::Checked(check, Err(())));
        assert_eq!(editor.update_status(), t!("about.update_check_failed"));
        assert!(editor.download.is_some());
        let check = editor.begin_check(channel, false).unwrap();
        assert_eq!(editor.update_status(), t!("about.checking"));
        editor.update_ui(
            channel,
            Message::Checked(check, Ok(("current".into(), None))),
        );
        assert_eq!(editor.update_status(), t!("about.up_to_date"));
    }

    #[test]
    fn replacing_with_an_existing_color_keeps_the_palette_unique() {
        let mut editor = Editor::default();
        let mut settings = Settings::default();
        settings.general.accent.custom_colors = vec![0x123456, 0xabcdef];
        editor.update(&mut settings, Message::Accent(0x123456));
        editor.update(&mut settings, Message::ReplaceColor(0x123456, 0xabcdef));
        assert_eq!(settings.general.accent.custom_colors, vec![0xabcdef]);
        assert_eq!(settings.general.accent.custom_color, 0xabcdef);
        editor.update(&mut settings, Message::ReplaceColor(0xabcdef, 0x112233));
        assert_eq!(settings.general.accent.custom_colors, vec![0x112233]);
        assert_eq!(settings.general.accent.custom_color, 0x112233);
    }

    #[test]
    fn color_picker_cancel_submit_and_saved_color_edits_preserve_drafts() {
        let mut editor = Editor::default();
        let mut settings = Settings::default();
        let original = settings.general.accent.custom_color;
        editor.update(&mut settings, Message::OpenColorPicker(original));
        assert!(editor.picker.is_some());
        editor.update(&mut settings, Message::CancelColorPicker);
        editor.update(&mut settings, Message::ColorPicked(rgb(0x123456)));
        assert_eq!(settings.general.accent.custom_color, original);

        editor.update(&mut settings, Message::OpenColorPicker(original));
        editor.update(&mut settings, Message::ColorPicked(rgb(0x123456)));
        assert_eq!(settings.general.accent.custom_color, 0x123456);
        assert!(settings.general.accent.custom_colors.is_empty());
        assert!(editor.picker.is_none());
        editor.update(&mut settings, Message::AddColor);
        editor.update(&mut settings, Message::EditColor(0x123456));
        editor.update(&mut settings, Message::ColorPicked(rgb(0xabcdef)));
        assert_eq!(settings.general.accent.custom_color, 0xabcdef);
        assert_eq!(settings.general.accent.custom_colors, vec![0xabcdef]);
        editor.update(&mut settings, Message::EditColor(0xabcdef));
        editor.dismiss_picker();
        editor.update(&mut settings, Message::ColorPicked(rgb(0)));
        assert_eq!(settings.general.accent.custom_colors, vec![0xabcdef]);
    }

    #[test]
    fn editing_saved_colors_updates_only_the_matching_swatch_and_active_accent() {
        let mut editor = Editor::default();
        let mut settings = Settings::default();
        settings.general.accent.custom_colors = vec![0x123456, 0xabcdef];
        editor.update(&mut settings, Message::Accent(0x123456));
        editor.update(&mut settings, Message::ReplaceColor(0xabcdef, 0x112233));
        assert_eq!(settings.general.accent.custom_color, 0x123456);
        editor.update(&mut settings, Message::ReplaceColor(0x123456, 0x445566));
        assert_eq!(settings.general.accent.custom_color, 0x445566);
        assert_eq!(
            settings.general.accent.custom_colors,
            vec![0x445566, 0x112233]
        );
        editor.update(&mut settings, Message::RemoveColor(0));
        assert_eq!(settings.general.accent.custom_colors, vec![0x112233]);
        editor.update(&mut settings, Message::ReplaceColor(0x445566, 0));
        assert_eq!(settings.general.accent.custom_colors, vec![0x112233]);
    }

    #[test]
    fn global_preference_messages_ignore_the_selected_feature_profile() {
        for existing_battery in [false, true] {
            let mut initial = Settings::default();
            initial.general.enabled = true;
            if existing_battery {
                initial.battery_profile_mut().cpu_limiter.enabled = true;
            }
            let mut settings = crate::application::SettingsEditor::with_settings(initial.clone());
            settings.select_power_source(PowerSourceProfile::OnBattery);
            let mut editor = Editor::default();
            for message in [
                Message::Flag(Flag::Enabled, false),
                Message::Flag(Flag::Startup, true),
                Message::FailureThreshold("12".into()),
            ] {
                settings.edit_global(|root| editor.update(root, message));
            }
            assert!(!settings.global().general.enabled);
            assert!(!settings.general.enabled);
            assert!(settings.global().general.startup_with_windows);
            assert_eq!(
                settings
                    .global()
                    .advanced
                    .execution_failure_suppression_threshold,
                12
            );
            assert_eq!(settings.cpu_limiter.enabled, existing_battery);
            settings.cancel();
            assert_eq!(settings.global(), &initial);
        }
    }

    #[test]
    fn animation_modes_override_or_follow_system() {
        let mut settings = crate::config::Settings::default();
        let mut editor = super::Editor::default();
        assert_eq!(settings.general.animation_mode, AnimationMode::System);
        for mode in AnimationMode::ALL {
            editor.update(&mut settings, super::Message::Animation(mode));
            assert_eq!(settings.general.animation_mode, mode);
            for system in [false, true] {
                assert_eq!(
                    mode.enabled(system),
                    match mode {
                        AnimationMode::On => true,
                        AnimationMode::Off => false,
                        AnimationMode::System => system,
                    }
                );
            }
        }
    }

    use super::*;
    #[test]
    fn failure_threshold_retains_drafts_without_publishing_invalid_values() {
        let mut editor = Editor::default();
        let mut settings = Settings::default();
        editor.update(&mut settings, Message::FailureThreshold("12".into()));
        for draft in ["", "0", "101", "256", "invalid"] {
            editor.update(&mut settings, Message::FailureThreshold(draft.into()));
            assert_eq!(editor.failure_threshold.as_deref(), Some(draft));
            assert!(editor.has_invalid_inputs());
            assert_eq!(
                settings.advanced.execution_failure_suppression_threshold,
                12
            );
        }
        for threshold in [1, 100] {
            editor.update(
                &mut settings,
                Message::FailureThreshold(threshold.to_string()),
            );
            assert!(!editor.has_invalid_inputs());
            assert_eq!(
                settings.advanced.execution_failure_suppression_threshold,
                threshold
            );
        }
        editor.reset_drafts();
        assert!(editor.failure_threshold.is_none());
        assert!(!editor.has_invalid_inputs());
        editor.update(&mut settings, Message::AccentHex("invalid".into()));
        assert!(editor.has_invalid_inputs());
        editor.update(&mut settings, Message::AccentHex("#123456".into()));
        assert!(!editor.has_invalid_inputs());
    }
    #[test]
    fn resetting_drafts_preserves_update_check_state() {
        let check = Arc::new(UpdateCheck {
            channel: UpdateChannel::Stable,
            notify: true,
        });
        let mut e = Editor {
            color: Some("#123456".into()),
            active_check: Some(Arc::clone(&check)),
            latest: Some("1.0.0".into()),
            download: Some("https://example.com".into()),
            update_failed: true,
            show_update: true,
            ..Editor::default()
        };
        e.reset_drafts();
        assert!(Arc::ptr_eq(e.active_check.as_ref().unwrap(), &check));
        assert!(e.color.is_none());
        assert_eq!(e.latest.as_deref(), Some("1.0.0"));
        assert_eq!(e.download.as_deref(), Some("https://example.com"));
        assert!(e.update_failed);
        assert!(e.show_update);
    }

    #[test]
    fn windows_contrast_applies_only_to_system_and_preserves_saved_accent() {
        use crate::platform::windows::appearance::{Appearance, ContrastColors};
        let contrast = Some(ContrastColors {
            window: 0x000000,
            window_text: 0xffffff,
            highlight: 0xfaf080,
            highlight_text: 0x000000,
        });
        let mut settings = Settings::default().general;
        settings.theme_mode = AppThemeMode::System;
        settings.accent.source = AccentColorSource::Custom;
        settings.accent.custom_color = 0x3366aa;
        let windows = Appearance {
            light: false,
            accent: 0xabcdef,
            animations: false,
        };
        let theme = theme_from_appearance(&settings, None, contrast);
        assert!(design::is_contrast(&theme));
        assert_eq!(theme.palette().primary, rgb(0xfaf080));
        let theme = theme_from_appearance(&settings, Some(&windows), None);
        assert!(!design::is_contrast(&theme));
        assert!(theme.extended_palette().is_dark);
        assert_eq!(theme.palette().primary, rgb(0x3366aa));
        for mode in [
            AppThemeMode::Light,
            AppThemeMode::Dark,
            AppThemeMode::Amoled,
        ] {
            settings.theme_mode = mode;
            let theme = theme_from_appearance(&settings, Some(&windows), contrast);
            assert!(!design::is_contrast(&theme));
            assert_eq!(
                theme.extended_palette().is_dark,
                mode != AppThemeMode::Light
            );
            assert_eq!(theme.palette().primary, rgb(0x3366aa));
        }
    }

    #[test]
    fn appearance_edits_validate_colors_and_advanced_mode_restores_safe_values() {
        let mut e = Editor::default();
        let mut s = Settings::default();
        assert_eq!(parse_color("#A7e957"), Some(0xa7e957));
        assert_eq!(parse_color("##A7e957"), None);
        let before = s.general.accent.custom_color;
        e.update(&mut s, Message::AccentHex("#xyzxyz".into()));
        assert_eq!(s.general.accent.custom_color, before);
        e.update(&mut s, Message::AddColor);
        assert!(s.general.accent.custom_colors.is_empty());
        e.update(&mut s, Message::AccentHex("#123456".into()));
        e.update(&mut s, Message::AccentHex(String::new()));
        assert!(e.has_invalid_accent());
        e.update(&mut s, Message::AccentSource(AccentColorSource::Windows));
        assert!(e.color.is_none() && !e.accent_expanded);
        assert!(!e.has_invalid_inputs());
        assert_eq!(s.general.accent.custom_color, 0x123456);
        e.update(&mut s, Message::AccentSource(AccentColorSource::Custom));
        assert_eq!(s.general.accent.custom_color, 0x123456);
        e.update(&mut s, Message::AddColor);
        e.update(&mut s, Message::AddColor);
        assert_eq!(s.general.accent.custom_colors, vec![0x123456]);
        s.process_priority.visible_window_priority = ProcessPrioritySetting::Realtime;
        s.thread_priority.visible_window_priority = ProcessThreadPrioritySetting::TimeCritical;
        s.adaptive_engine_process.gpu_priority.background_priority =
            ProcessGpuPrioritySetting::Realtime;
        e.update(&mut s, Message::Flag(Flag::AdvancedValues, false));
        assert_eq!(
            s.process_priority.visible_window_priority,
            ProcessPrioritySetting::AboveNormal
        );
        assert_eq!(
            s.thread_priority.visible_window_priority,
            ProcessThreadPrioritySetting::Highest
        );
        assert_eq!(
            s.adaptive_engine_process.gpu_priority.background_priority,
            ProcessGpuPrioritySetting::AboveNormal
        );
        let once = s.clone();
        e.update(&mut s, Message::Flag(Flag::AdvancedValues, false));
        assert_eq!(s, once);
        assert_eq!(ACCENT_PALETTE.len(), 48);
    }
    #[test]
    fn only_the_current_update_check_can_publish_and_notify() {
        let mut e = Editor::default();
        let mut s = Settings::default();
        let channel = s.general.update_channel;
        let manual = e.begin_check(channel, false).unwrap();
        assert!(e.begin_check(channel, true).is_none());
        e.update(
            &mut s,
            Message::Checked(
                manual,
                Ok(("1.0".into(), Some("https://example.com".into()))),
            ),
        );
        assert!(!e.show_update);
        let automatic = e.begin_check(channel, true).unwrap();
        e.update(
            &mut s,
            Message::Checked(
                automatic,
                Ok(("1.0".into(), Some("https://example.com".into()))),
            ),
        );
        assert!(e.show_update);
        e.update(&mut s, Message::Channel(channel));
        assert_eq!(e.latest.as_deref(), Some("1.0"));
        assert!(e.show_update);
        let abandoned = e.begin_check(channel, true).unwrap();
        let other = if channel == UpdateChannel::Stable {
            UpdateChannel::PreRelease
        } else {
            UpdateChannel::Stable
        };
        e.update(&mut s, Message::Channel(other));
        assert_eq!(e.update_status(), t!("about.not_checked"));
        let other_check = e.begin_check(other, false).unwrap();
        e.update(&mut s, Message::Channel(channel));
        let current = e.begin_check(channel, false).unwrap();
        e.update(
            &mut s,
            Message::Checked(abandoned, Ok(("stale".into(), Some("url".into())))),
        );
        e.update(&mut s, Message::Checked(other_check, Err(())));
        assert!(e.latest.is_none());
        assert!(!e.show_update);
        assert_eq!(e.update_status(), t!("about.checking"));
        e.update(
            &mut s,
            Message::Checked(current, Ok(("current".into(), None))),
        );
        assert_eq!(e.latest.as_deref(), Some("current"));
        assert_eq!(e.update_status(), t!("about.up_to_date"));
    }
}
