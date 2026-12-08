use std::{
    ops::RangeInclusive,
    str::FromStr,
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
};

use cpui::accesskit::Role;
use cpui::{
    Appearance, Bitmap, Color, Container, CursorIcon, IconName, Key, KeyCode, Locale, Shortcut,
    Theme, Ui,
};
use rust_i18n::t;

use super::icons::{about_brand_button, about_brand_icons, APP_LOGO};
use super::inputs::{restrict, restrict_unsigned, InputFormat};
use super::notifications;

use crate::{
    application::{
        advanced_priority_values::sanitize_advanced,
        appearance_values::{parse_color, ACCENT_PALETTE},
        navigation::Page,
        SettingsEditor,
    },
    backend::{
        diagnostics,
        update_checker::{self, ReleaseCheck, UpdateCheckError},
        win_util,
    },
    config::{
        AccentColorSource, AnimationMode, AppLanguage, AppThemeMode, GeneralSettings,
        KeyboardShortcut, SearchHotkeys, ShowWinderustShortcut, UpdateChannel,
    },
    platform::windows::appearance,
};

const REPLACE_DIALOG: &str = "replace_settings";
pub(super) const CARD_RADIUS: i32 = 10;

pub(super) fn modal_open(ui: &Ui<'_>) -> bool {
    ui.is_dialog_open(REPLACE_DIALOG)
}

pub(super) enum Action {
    Import,
    Export,
    ReplaceSettings,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ShortcutSlot {
    Search,
    AlternateSearch,
    ShowWinderust,
}

impl ShortcutSlot {
    fn label(self) -> &'static str {
        match self {
            Self::Search => "settings.search_shortcut",
            Self::AlternateSearch => "settings.search_alternate_shortcut",
            Self::ShowWinderust => "settings.show_winderust_shortcut",
        }
    }

    fn search_binding(self, search: &mut SearchHotkeys) -> Option<&mut KeyboardShortcut> {
        match self {
            Self::Search => Some(&mut search.primary),
            Self::AlternateSearch => Some(&mut search.secondary),
            Self::ShowWinderust => None,
        }
    }
}

struct PendingCheck {
    result: Receiver<Result<ReleaseCheck, UpdateCheckError>>,
    notify: bool,
}

#[derive(Default)]
pub(super) struct Editor {
    failure_threshold: Option<String>,
    shortcut_capture: Option<ShortcutSlot>,
    accent_expanded: Option<bool>,
    accent_hex: Option<String>,
    editing_color: Option<(u32, Color)>,
    appearance: Option<(AppLanguage, AppThemeMode, AnimationMode, Option<u32>)>,
    pub(super) contrast_theme_active: bool,
    about_icons: Option<(Color, [Bitmap; 2])>,
    channel: Option<UpdateChannel>,
    pending_check: Option<PendingCheck>,
    release: Option<ReleaseCheck>,
    update_failed: bool,
    startup_checked: bool,
    show_update_notice: bool,
}

impl Editor {
    pub(super) fn has_invalid_inputs(&self) -> bool {
        self.has_invalid_failure_threshold() || self.has_invalid_accent()
    }

    fn has_invalid_failure_threshold(&self) -> bool {
        self.failure_threshold
            .as_deref()
            .is_some_and(|value| parse_failure_threshold(value).is_none())
    }

    fn has_invalid_accent(&self) -> bool {
        self.accent_hex
            .as_deref()
            .is_some_and(|value| parse_color(value).is_none())
    }

    pub(super) fn reset_drafts(&mut self) {
        self.failure_threshold = None;
        self.cancel_shortcut_capture();
        self.editing_color = None;
        self.accent_hex = None;
    }

    pub(super) fn recording_shortcut(&self) -> bool {
        self.shortcut_capture.is_some()
    }

    pub(super) fn cancel_shortcut_capture(&mut self) {
        self.shortcut_capture = None;
    }

    pub(super) fn invalidate_appearance(&mut self) {
        self.appearance = None;
    }

    pub(super) fn startup_update_check(&mut self, ui: &mut Ui<'_>, settings: &SettingsEditor) {
        if std::mem::replace(&mut self.startup_checked, true) {
            return;
        }
        let saved = &settings.persisted().general;
        if saved.check_for_updates {
            self.begin_check(ui, saved.update_channel, true);
        }
    }

    pub(super) fn update(&mut self, ui: &mut Ui<'_>, settings: &mut SettingsEditor) {
        let general = &settings.global().general;
        self.sync_appearance(ui, general);
        self.set_channel(general.update_channel);
        if self.receive_check() {
            notifications::error(ui, t!("about.update_check_failed"));
        }
        self.capture_shortcut(ui, settings);
    }

    pub(super) fn has_update_notice(&self) -> bool {
        self.show_update_notice
    }

    pub(super) fn update_notice(&mut self, ui: &mut Ui<'_>) {
        let Some(release) = self.release.as_ref() else {
            return;
        };
        let Some(update) = release.available_update.as_ref() else {
            return;
        };
        ui.text(t!("about.update_available")).font_semibold();
        ui.text(format!(
            "{} {}",
            t!("about.latest_version"),
            release.latest_version
        ))
        .text_sm()
        .muted();
        ui.row().w_fill().gap(8).justify_end().children(|ui| {
            if ui.button(t!("about.ignore_update")).outline().clicked() {
                self.show_update_notice = false;
            }
            if ui.button(t!("about.update")).primary().clicked() {
                open_link(ui, &update.url);
                self.show_update_notice = false;
            }
        });
    }

    pub(super) fn view(
        &mut self,
        ui: &mut Ui<'_>,
        page: Page,
        settings: &mut SettingsEditor,
    ) -> Option<Action> {
        let mut action = None;
        ui.column().w_fill().gap(12).children(|ui| match page {
            Page::WinderustBehaviour => action = self.behaviour(ui, settings),
            Page::LanguageAndAppearance => self.language_and_appearance(ui, settings),
            Page::About => self.about(ui, settings),
            _ => unreachable!("Settings editor received a non-settings page"),
        });
        action
    }

    fn behaviour(&mut self, ui: &mut Ui<'_>, settings: &mut SettingsEditor) -> Option<Action> {
        let mut general = settings.global().general.clone();
        settings_section(ui, &t!("settings.functionality"), |ui| {
            toggle_card(
                ui,
                &mut general.enabled,
                &t!("settings.master_switch"),
                Some(&t!("settings.master_switch_help")),
            );
        });
        settings_heading(ui, &t!("settings.launch_settings"));
        settings_card(ui).children(|ui| {
            toggle(
                ui,
                &mut general.startup_with_windows,
                "settings.startup_windows",
                None,
            );
            ui.separator();
            toggle(
                ui,
                &mut general.start_minimized,
                "settings.start_minimized",
                None,
            );
            ui.separator();
            toggle(ui, &mut general.hide_to_tray, "settings.hide_to_tray", None);
        });

        let mut resource_thresholds_notifications = settings.global().resource_thresholds.notify;
        let mut instance_limits_notifications = settings.global().instance_limits.notify;
        settings_section(ui, &t!("settings.notifications"), |ui| {
            settings_card(ui).children(|ui| {
                toggle(
                    ui,
                    &mut general.windows_notifications,
                    "settings.windows_notifications",
                    Some("settings.windows_notifications_help"),
                );
                for (value, label) in [
                    (&mut general.keep_running_notifications, "nav.keep_running"),
                    (
                        &mut resource_thresholds_notifications,
                        "nav.resource_thresholds",
                    ),
                    (&mut instance_limits_notifications, "nav.instance_limits"),
                ] {
                    ui.separator();
                    toggle(ui, value, label, None);
                }
            });
        });

        settings_heading(ui, &t!("settings.advanced"));
        settings_card(ui).children(|ui| {
            toggle(
                ui,
                &mut general.allow_cross_session_process_control,
                "settings.allow_cross_session_process_control",
                Some("settings.allow_cross_session_process_control_help"),
            );
            ui.separator();
            let mut draft = self.failure_threshold.clone().unwrap_or_else(|| {
                settings
                    .global()
                    .advanced
                    .execution_failure_suppression_threshold
                    .to_string()
            });
            let label = t!("settings.failure_suppression_threshold");
            use crate::rules::execution_failure::{
                MAX_EXECUTION_FAILURE_SUPPRESSION_THRESHOLD,
                MIN_EXECUTION_FAILURE_SUPPRESSION_THRESHOLD,
            };
            let allowed = u64::from(MIN_EXECUTION_FAILURE_SUPPRESSION_THRESHOLD)
                ..=u64::from(MAX_EXECUTION_FAILURE_SUPPRESSION_THRESHOLD);
            setting_row(
                ui,
                &label,
                Some(&t!("settings.failure_suppression_threshold_help")),
                |ui| {
                    if super::watchdog::stepper(ui, &mut draft, &allowed, &label) {
                        if let Some(threshold) = parse_failure_threshold(&draft) {
                            if settings
                                .global()
                                .advanced
                                .execution_failure_suppression_threshold
                                != threshold
                            {
                                settings.edit_global(|s| {
                                    s.advanced.execution_failure_suppression_threshold = threshold;
                                });
                            }
                        }
                        self.failure_threshold = Some(draft);
                    }
                },
            );
            if self.has_invalid_failure_threshold() {
                ui.alert(t!("settings.invalid_failure_suppression_threshold"))
                    .danger();
            }
        });

        settings_heading(ui, &t!("settings.keyboard_shortcuts"));
        settings_card(ui).children(|ui| {
            ui.text(t!("settings.shortcut_help")).muted();
            for slot in [ShortcutSlot::Search, ShortcutSlot::AlternateSearch] {
                self.shortcut_row(ui, &mut general, slot);
                ui.separator();
            }
            if ui
                .button(t!("settings.reset_shortcuts"))
                .outline()
                .clicked()
            {
                general.search_hotkeys = SearchHotkeys::default();
                self.cancel_shortcut_capture();
            }
        });
        settings_card(ui).children(|ui| {
            self.shortcut_row(ui, &mut general, ShortcutSlot::ShowWinderust);
        });
        if general != settings.global().general
            || resource_thresholds_notifications != settings.global().resource_thresholds.notify
            || instance_limits_notifications != settings.global().instance_limits.notify
        {
            settings.edit_global(|draft| {
                draft.general = general;
                draft.resource_thresholds.notify = resource_thresholds_notifications;
                draft.instance_limits.notify = instance_limits_notifications;
            });
        }

        settings_heading(ui, &t!("settings.settings_files"));
        let ready = !self.has_invalid_inputs();
        let mut action = None;
        settings_card(ui).children(|ui| {
            if setting_row(
                ui,
                &t!("settings.export_settings"),
                Some(&t!("settings.export_settings_help")),
                |ui| {
                    ui.button(t!("settings.export_settings_open"))
                        .disabled(!ready)
                        .outline()
                        .clicked()
                },
            ) {
                action = Some(Action::Export);
            }
            ui.separator();
            if setting_row(
                ui,
                &t!("settings.import_settings"),
                Some(&t!("settings.import_settings_help")),
                |ui| {
                    ui.button(t!("settings.import_settings_open"))
                        .disabled(!ready || settings.has_unsaved_changes())
                        .outline()
                        .clicked()
                },
            ) {
                action = Some(Action::Import);
            }
            if !settings.has_unsaved_changes()
                && settings.load_error().is_some()
                && ui
                    .button(t!("settings.replace_settings_open"))
                    .danger()
                    .clicked()
            {
                ui.open_dialog(REPLACE_DIALOG);
            }
        });
        if ui
            .alert_dialog(REPLACE_DIALOG, t!("settings.replace_settings_title"))
            .description(t!("settings.replace_settings_message"))
            .cancel(t!("common.cancel"))
            .confirm(t!("settings.replace_settings_confirm"))
            .danger()
            .confirmed()
        {
            action = Some(Action::ReplaceSettings);
        }
        action
    }

    fn shortcut_row(&mut self, ui: &mut Ui<'_>, general: &mut GeneralSettings, slot: ShortcutSlot) {
        let (display, has_binding) = match slot.search_binding(&mut general.search_hotkeys) {
            Some(binding) => (binding.to_string(), binding.enabled),
            None => general
                .show_winderust_shortcut
                .map_or_else(|| (String::new(), false), |key| (key.to_string(), true)),
        };
        let button_label = if self.shortcut_capture == Some(slot) {
            t!("settings.shortcut_record_prompt")
        } else if has_binding {
            display.into()
        } else {
            t!("common.none")
        };
        let help = (slot == ShortcutSlot::ShowWinderust)
            .then(|| t!("settings.show_winderust_shortcut_help"));
        setting_row(ui, &t!(slot.label()), help.as_deref(), |ui| {
            ui.row().gap(8.0).children(|ui| {
                if ui.button(button_label).outline().clicked() {
                    self.shortcut_capture = Some(slot);
                }
                if ui
                    .button(t!("settings.clear_shortcut"))
                    .ghost()
                    .disabled(!has_binding)
                    .clicked()
                {
                    if let Some(binding) = slot.search_binding(&mut general.search_hotkeys) {
                        binding.enabled = false;
                    } else {
                        general.show_winderust_shortcut = None;
                    }
                    self.cancel_shortcut_capture();
                }
            });
        });
    }

    fn capture_shortcut(&mut self, ui: &mut Ui<'_>, settings: &mut SettingsEditor) {
        let Some(slot) = self.shortcut_capture else {
            return;
        };
        if ui.input().keys.contains(&Key::Escape) {
            self.cancel_shortcut_capture();
            return;
        }
        let Some(&shortcut) = ui.input().shortcuts.last() else {
            return;
        };
        let Some(binding) = shortcut_binding(shortcut) else {
            return;
        };
        self.cancel_shortcut_capture();
        let general = &settings.global().general;
        match slot {
            ShortcutSlot::ShowWinderust => {
                let Ok(binding) = ShowWinderustShortcut::try_from(binding) else {
                    notifications::error(ui, t!("settings.show_winderust_shortcut_invalid"));
                    return;
                };
                if binding.conflicts_with_search(&general.search_hotkeys) {
                    notifications::error(
                        ui,
                        t!("settings.show_winderust_shortcut_search_conflict"),
                    );
                } else if Some(binding) != general.show_winderust_shortcut {
                    settings
                        .edit_global(|draft| draft.general.show_winderust_shortcut = Some(binding));
                }
            }
            _ => {
                let mut search = general.search_hotkeys.clone();
                if let Some(current) = slot.search_binding(&mut search) {
                    *current = binding;
                }
                if general
                    .show_winderust_shortcut
                    .is_some_and(|key| key.conflicts_with_search(&search))
                {
                    notifications::error(
                        ui,
                        t!("settings.show_winderust_shortcut_search_conflict"),
                    );
                } else if general.search_hotkeys != search {
                    settings.edit_global(|draft| draft.general.search_hotkeys = search);
                }
            }
        }
    }

    fn language_and_appearance(&mut self, ui: &mut Ui<'_>, settings: &mut SettingsEditor) {
        let mut general = settings.global().general.clone();
        settings_section(ui, &t!("settings.interface"), |ui| {
            settings_card(ui).children(|ui| {
                setting_select(
                    ui,
                    "common.language",
                    &mut general.language,
                    &AppLanguage::ALL.map(|v| (v, v.native_label())),
                );
                ui.separator();
                setting_select(
                    ui,
                    "common.theme",
                    &mut general.theme_mode,
                    &AppThemeMode::ALL.map(|v| (v, theme_label(v))),
                );
                ui.separator();
                setting_select(
                    ui,
                    "settings.animation_mode",
                    &mut general.animation_mode,
                    &AnimationMode::ALL.map(|v| (v, animation_label(v))),
                );
            });
            self.accent_settings(ui, &mut general.accent);
        });
        settings_section(ui, &t!("settings.navigation_display"), |ui| {
            settings_card(ui).children(|ui| {
                toggle(
                    ui,
                    &mut general.show_enabled_feature_counts,
                    "settings.show_enabled_feature_counts",
                    None,
                );
                ui.separator();
                toggle(
                    ui,
                    &mut general.show_feature_status_on_cards,
                    "settings.show_feature_status_on_cards",
                    None,
                );
            });
        });
        if general != settings.global().general {
            settings.edit_global(|draft| draft.general = general);
            ui.request_repaint();
        }
    }

    fn accent_settings(&mut self, ui: &mut Ui<'_>, accent: &mut crate::config::AccentSettings) {
        let mut expanded = self
            .accent_expanded
            .unwrap_or(accent.source == AccentColorSource::Custom);
        let source = t!("accent.source");
        let palette = t!("accent.color_palette");
        let theme = ui.theme();
        settings_card(ui).p(0).gap(0).children(|ui| {
            let ((select, disclosure), header) = ui
                .row()
                .w_fill()
                .min_h(72)
                .p(16)
                .gap(8)
                .items_center()
                .rounded(CARD_RADIUS)
                .hover(|style| style.bg(theme.muted))
                .children_with_response(|ui| {
                    ui.text(&source).w_fill().font_medium();
                    let select = ui
                        .select(
                            &mut accent.source,
                            &[
                                (AccentColorSource::Windows, t!("accent.windows")),
                                (AccentColorSource::Custom, t!("accent.custom")),
                            ],
                        )
                        .aria_label(&source)
                        .w(216)
                        .response();
                    let disclosure = ui
                        .button(&palette)
                        .icon(if expanded {
                            IconName::ChevronUp
                        } else {
                            IconName::ChevronDown
                        })
                        .icon_only()
                        .tooltip(&palette)
                        .ghost()
                        .response();
                    (select, disclosure)
                });
            if header.hovered() && !select.hovered() && !disclosure.hovered() {
                ui.set_cursor(CursorIcon::Pointer);
            }
            if select.changed() {
                expanded = accent.source == AccentColorSource::Custom;
                self.editing_color = None;
                self.accent_hex = None;
            } else if header.clicked() || disclosure.clicked() {
                expanded = !expanded;
                if !expanded {
                    self.accent_hex = None;
                }
            }
            if expanded {
                ui.column().w_fill().px(16).pb(16).gap(12).children(|ui| {
                    ui.separator();
                    self.custom_accents(ui, accent);
                });
            }
        });
        self.accent_expanded = Some(expanded);
    }

    fn custom_accents(&mut self, ui: &mut Ui<'_>, accent: &mut crate::config::AccentSettings) {
        settings_heading(ui, &t!("accent.color_palette"));
        ui.flow().w_fill().gap(8).children(|ui| {
            for color in ACCENT_PALETTE {
                ui.key(("palette", color), |ui| {
                    if accent_swatch(ui, accent, color) {
                        self.select_accent(accent, color);
                    }
                });
            }
        });
        ui.separator();
        settings_heading(ui, &t!("accent.custom_colors"));
        ui.flow().w_fill().gap(8).items_center().children(|ui| {
            let mut color = Color::hex(accent.custom_color);
            if ui
                .color_picker(&mut color)
                .aria_label(t!("accent.choose_color"))
                .changed()
            {
                self.select_accent(accent, color_value(color));
            }
            let label = t!("accent.hex_color");
            let mut draft = self
                .accent_hex
                .clone()
                .unwrap_or_else(|| format!("#{:06X}", accent.custom_color));
            let (_, changed) = restrict(ui, &mut draft, InputFormat::HexColor, |ui, draft| {
                ui.text_input(draft)
                    .placeholder("#RRGGBB")
                    .aria_label(&label)
                    .w(112)
                    .response()
            });
            if changed {
                if let Some(value) = parse_color(&draft) {
                    self.select_accent(accent, value);
                }
                self.accent_hex = Some(draft);
            }
            if ui
                .button(t!("accent.add_color"))
                .outline()
                .disabled(
                    self.has_invalid_accent()
                        || accent.custom_colors.contains(&accent.custom_color),
                )
                .clicked()
            {
                accent.custom_colors.push(accent.custom_color);
            }
        });
        if self.has_invalid_accent() {
            ui.alert(t!("accent.invalid_hex")).danger();
        }
        ui.flow().w_fill().gap(12).children(|ui| {
            for original in accent.custom_colors.clone() {
                ui.key(("saved-accent", original), |ui| {
                    ui.row().gap(4).items_center().children(|ui| {
                        if accent_swatch(ui, accent, original) {
                            self.select_accent(accent, original);
                        }
                        if accent_action(ui, "common.edit", IconName::Edit, original) {
                            self.editing_color = Some((original, Color::hex(original)));
                        }
                        if accent_action(ui, "common.remove", IconName::Trash, original) {
                            accent.custom_colors.retain(|&color| color != original);
                            self.editing_color.take_if(|(entry, _)| *entry == original);
                        }
                    });
                });
            }
        });
        if let Some((original, color)) = &mut self.editing_color {
            let original = *original;
            let mut done = false;
            ui.row().gap(8.0).children(|ui| {
                ui.color_picker(color).aria_label(t!("accent.choose_color"));
                if ui.button(t!("common.cancel")).ghost().clicked() {
                    done = true;
                }
                if ui.button(t!("common.done")).primary().clicked() {
                    let replacement = color_value(*color);
                    if replacement != original {
                        if accent.custom_colors.contains(&replacement) {
                            accent.custom_colors.retain(|&color| color != original);
                        } else if let Some(entry) = accent
                            .custom_colors
                            .iter_mut()
                            .find(|color| **color == original)
                        {
                            *entry = replacement;
                        }
                        if accent.custom_color == original {
                            accent.custom_color = replacement;
                        }
                    }
                    done = true;
                }
            });
            if done {
                self.editing_color = None;
                self.accent_hex = None;
            }
        }
    }

    fn select_accent(&mut self, accent: &mut crate::config::AccentSettings, color: u32) {
        accent.custom_color = color;
        accent.source = AccentColorSource::Custom;
        self.accent_hex = None;
    }

    fn sync_appearance(&mut self, ui: &mut Ui<'_>, general: &GeneralSettings) {
        let custom_color = (general.accent.source == AccentColorSource::Custom)
            .then_some(general.accent.custom_color);
        let options = (
            general.language,
            general.theme_mode,
            general.animation_mode,
            custom_color,
        );
        if self.appearance == Some(options) {
            return;
        }
        self.appearance = Some(options);
        rust_i18n::set_locale(general.language.locale());
        ui.set_locale(match general.language {
            AppLanguage::English => Locale::en(),
            AppLanguage::ZhTw => Locale::zh_tw(),
        });
        let system = appearance::read().ok();
        let accent = custom_color.or_else(|| system.as_ref().map(|system| system.accent));
        let mut light = Theme::light();
        let mut dark = Theme::dark();
        if let Some(accent) = accent.map(Color::hex) {
            light = light.with_accent(accent);
            dark = dark.with_accent(accent);
        }
        if !general
            .animation_mode
            .enabled(system.is_some_and(|settings| settings.animations))
        {
            light.motion = 0.0;
            dark.motion = 0.0;
        }
        if general.theme_mode == AppThemeMode::Amoled {
            dark.background = Color::hex(0x000000);
        }
        let contrast = (general.theme_mode == AppThemeMode::System)
            .then(appearance::contrast_colors)
            .flatten();
        self.contrast_theme_active = contrast.is_some();
        if let Some(contrast) = contrast {
            light = contrast_theme(light, contrast);
            dark = contrast_theme(dark, contrast);
        }
        ui.set_themes(light, dark);
        ui.set_appearance(match general.theme_mode {
            AppThemeMode::System => Appearance::System,
            AppThemeMode::Light => Appearance::Light,
            AppThemeMode::Dark | AppThemeMode::Amoled => Appearance::Dark,
        });
    }

    fn about(&mut self, ui: &mut Ui<'_>, settings: &mut SettingsEditor) {
        let foreground = ui.theme().foreground;
        let (color, icons) = self
            .about_icons
            .get_or_insert_with(|| (foreground, about_brand_icons(foreground)));
        if *color != foreground {
            *color = foreground;
            *icons = about_brand_icons(foreground);
        }
        settings_card(ui).gap(16).children(|ui| {
            ui.row().items_center().gap(16).children(|ui| {
                if let Some(logo) = APP_LOGO.as_ref() {
                    ui.image(logo).size(52, 52);
                }
                ui.column().w_fill().gap(8).children(|ui| {
                    ui.text(t!("app.name")).font_semibold();
                    ui.text(t!("app.description"));
                });
            });
            ui.text("Tatsh Siow");
            ui.flow().gap(8).children(|ui| {
                for ((key, url), icon) in [
                    ("about.github", "https://github.com/TatshSiow/Winderust"),
                    ("about.discord", "https://discord.gg/M7nctFZUxX"),
                ]
                .into_iter()
                .zip(icons.iter())
                {
                    if about_brand_button(ui, &t!(key), icon) {
                        open_link(ui, url);
                    }
                }
                for (key, url, icon) in [
                    (
                        "about.documentation",
                        "https://github.com/TatshSiow/Winderust#readme",
                        IconName::FileText,
                    ),
                    (
                        "about.license",
                        "https://github.com/TatshSiow/Winderust/blob/main/LICENSE",
                        IconName::FileLicense,
                    ),
                ] {
                    if ui.button(t!(key)).outline().icon(icon).clicked() {
                        open_link(ui, url);
                    }
                }
            });
        });
        settings_heading(ui, &t!("about.updates"));
        settings_card(ui).children(|ui| {
            let mut channel = settings.global().general.update_channel;
            let previous = channel;
            let label = t!("about.update_channel");
            let choices = UpdateChannel::ALL.map(|v| (v, channel_label(v)));
            let check = setting_row(ui, &label, None, |ui| {
                ui.flow().gap(8).children(|ui| {
                    ui.select(&mut channel, &choices).aria_label(&label).w(216);
                    ui.button(t!("about.check_for_updates"))
                        .outline()
                        .disabled(self.pending_check.is_some())
                        .clicked()
                })
            });
            if channel != previous {
                settings.edit_global(|draft| draft.general.update_channel = channel);
                ui.request_repaint();
            }
            if check {
                self.begin_check(ui, channel, false);
            }
            let status = if self.pending_check.is_some() {
                t!("about.checking")
            } else if self.update_failed {
                t!("about.update_check_failed")
            } else if self
                .release
                .as_ref()
                .is_some_and(|check| check.available_update.is_some())
            {
                t!("about.update_available")
            } else if self.release.is_some() {
                t!("about.up_to_date")
            } else {
                t!("about.not_checked")
            };
            ui.separator();
            readout(ui, "about.update_status", status);
            ui.separator();
            readout(
                ui,
                "about.latest_version",
                self.release
                    .as_ref()
                    .map_or("-", |check| &check.latest_version),
            );
            ui.separator();
            readout(ui, "about.current_version", env!("CARGO_PKG_VERSION"));
            ui.separator();
            let mut startup = settings.global().general.check_for_updates;
            let startup_label = t!("about.automatic_check_for_updates_on_startup");
            if setting_row(ui, &startup_label, None, |ui| {
                ui.switch(&mut startup, "")
                    .aria_label(&startup_label)
                    .changed()
            }) {
                settings.edit_global(|draft| draft.general.check_for_updates = startup);
            }
        });
        if let Some(update) = self
            .release
            .as_ref()
            .and_then(|r| r.available_update.as_ref())
        {
            if ui
                .button(t!("about.open_release_page"))
                .icon(IconName::ExternalLink)
                .primary()
                .clicked()
            {
                open_link(ui, &update.url);
            }
        }
    }

    fn set_channel(&mut self, channel: UpdateChannel) {
        if self.channel != Some(channel) {
            self.channel = Some(channel);
            self.pending_check = None;
            self.release = None;
            self.update_failed = false;
            self.show_update_notice = false;
        }
    }

    fn begin_check(&mut self, ui: &mut Ui<'_>, channel: UpdateChannel, notify: bool) {
        self.set_channel(channel);
        let (send, result) = mpsc::channel();
        let wake = ui.waker();
        match thread::Builder::new()
            .name("winderust-update-check".into())
            .spawn(move || {
                if send.send(update_checker::check(channel)).is_ok() {
                    wake.wake();
                }
            }) {
            Ok(_) => self.pending_check = Some(PendingCheck { result, notify }),
            Err(error) => {
                diagnostics::error("settings.update_worker.start_failed", &error);
                self.update_failed = true;
                if !notify {
                    notifications::error(ui, t!("about.update_check_failed"));
                }
            }
        }
    }

    fn receive_check(&mut self) -> bool {
        let Some(pending) = &self.pending_check else {
            return false;
        };
        let manual = !pending.notify;
        match pending.result.try_recv() {
            Ok(Ok(release)) => {
                self.show_update_notice = (self.show_update_notice || pending.notify)
                    && release.available_update.is_some();
                self.release = Some(release);
                self.update_failed = false;
            }
            Ok(Err(error)) => {
                diagnostics::error("settings.update_check.failed", &error);
                self.update_failed = true;
            }
            Err(TryRecvError::Disconnected) => self.update_failed = true,
            Err(TryRecvError::Empty) => return false,
        }
        self.pending_check = None;
        manual && self.update_failed
    }
}

pub(super) fn experimental(
    ui: &mut Ui<'_>,
    settings: &mut SettingsEditor,
    interrupt_timing: &mut super::interrupt_timing::Editor,
) {
    settings_section(ui, &t!("settings.diagnostics"), |ui| {
        interrupt_timing.view(ui);
    });
    let mut values = settings.global().advanced.expose_all_priority_values;
    let mut visibility = settings.global().advanced.show_advanced_controls;
    settings_section(ui, &t!("settings.control_visibility"), |ui| {
        settings_card(ui).children(|ui| {
            toggle(
                ui,
                &mut values,
                "settings.expose_all_priority_values",
                Some("settings.expose_all_priority_values_help"),
            );
            ui.separator();
            toggle(ui, &mut visibility, "settings.show_advanced_controls", None);
        });
    });
    if values != settings.global().advanced.expose_all_priority_values
        || visibility != settings.global().advanced.show_advanced_controls
    {
        settings.edit_global(|draft| {
            if draft.advanced.expose_all_priority_values && !values {
                sanitize_advanced(draft);
            }
            draft.advanced.expose_all_priority_values = values;
            draft.advanced.show_advanced_controls = visibility;
        });
    }
    ui.accordion().children(|items| {
        items.item(t!("settings.process_guard")).children(|ui| {
            ui.text(t!("settings.process_guard_help")).muted();
            for &name in crate::foreground::BUILT_IN_PROCESS_EXCLUSIONS {
                let mut enabled = settings.global().advanced.process_guard.is_enabled(name);
                if ui.switch(&mut enabled, name).changed() {
                    settings.edit_global(|draft| {
                        draft.advanced.process_guard.set_enabled(name, enabled)
                    });
                }
            }
            if ui
                .button(t!("settings.process_guard_reset"))
                .outline()
                .disabled(settings.global().advanced.process_guard == Default::default())
                .clicked()
            {
                settings.edit_global(|draft| draft.advanced.process_guard = Default::default());
            }
        });
    });
}

pub(super) fn setting_row<'a, R>(
    ui: &mut Ui<'a>,
    label: &str,
    help: Option<&str>,
    control: impl FnOnce(&mut Ui<'a>) -> R,
) -> R {
    ui.row()
        .w_fill()
        .min_h(40)
        .gap(12)
        .items_center()
        .children(|ui| {
            ui.column().w_fill().gap(4).children(|ui| {
                ui.text(label).font_medium();
                if let Some(help) = help {
                    ui.text(help).text_size(13).muted();
                }
            });
            control(ui)
        })
}

pub(super) fn preset_select<V: Clone + PartialEq>(
    ui: &mut Ui<'_>,
    label: &str,
    fallback: &str,
    width: i32,
    mut selected: Option<V>,
    choices: &[(Option<V>, impl std::fmt::Display)],
) -> Option<V> {
    ui.stack().w(width).children(|ui| {
        let unmatched = selected.is_none();
        let changed = ui
            .select(&mut selected, choices)
            .w_fill()
            .aria_label(label)
            .when(unmatched, |select| select.aria_value(fallback))
            .changed();
        if selected.is_none() {
            // shortcut: CPUI Select has no placeholder, remove this label when it supports one.
            let theme = ui.theme();
            ui.row()
                .w_fill()
                .h(theme.control_height)
                .pl(theme.spacing * 1.5)
                .pr(theme.spacing * 1.5 + 18.0)
                .items_center()
                .children(|ui| {
                    ui.text(fallback).muted().truncate();
                });
        }
        if changed {
            ui.request_repaint();
            selected
        } else {
            None
        }
    })
}

pub(super) fn percentage_input(
    ui: &mut Ui<'_>,
    raw: &mut String,
    label: &str,
    width: i32,
    maximum: u64,
) -> bool {
    restrict_unsigned(ui, raw, &(0..=maximum), |ui, raw| {
        ui.text_input(raw).w(width).aria_label(label).response()
    })
    .1
}

pub(super) fn step_button(ui: &mut Ui<'_>, increase: bool, enabled: bool) -> bool {
    let locale = ui.locale();
    let (label, icon) = if increase {
        (locale.increase, IconName::Plus)
    } else {
        (locale.decrease, IconName::Minus)
    };
    ui.button(label)
        .icon(icon)
        .icon_only()
        .outline()
        .tooltip(label)
        .disabled(!enabled)
        .clicked()
}

pub(super) fn percentage_number_input(
    ui: &mut Ui<'_>,
    value: &mut u32,
    range: &RangeInclusive<u32>,
    label: &str,
) -> bool {
    bounded_number_input(ui, value, range, label, 112, true)
}

pub(super) fn bounded_number_input<N: cpui::Num + Ord + FromStr + ToString>(
    ui: &mut Ui<'_>,
    value: &mut N,
    range: &RangeInclusive<N>,
    label: &str,
    width: i32,
    around: bool,
) -> bool {
    let before = *value;
    let (min, max) = N::bounds(range);
    let range = min..=max;
    let step = N::from_f64(1.0);
    let mut raw = ui
        .local("numeric-input", || None::<String>)
        .unwrap_or_else(|| before.to_string());
    let response = ui.row().gap(4).items_center().children(|ui| {
        if around && step_button(ui, false, before > min) {
            *value = cpui::Num::clamp_to(before.offset(step, false), min, max);
            raw = value.to_string();
        }
        let (response, changed) = restrict_unsigned(ui, &mut raw, &range, |ui, raw| {
            ui.text_input(raw)
                .w(width)
                .aria_label(label)
                .aria_role(Role::SpinButton)
                .aria_range(value.to_f64(), min.to_f64(), max.to_f64())
                .response()
        });
        if changed {
            if let Ok(typed) = raw.parse::<N>() {
                if range.contains(&typed) {
                    *value = typed;
                }
            }
        }
        let decrease = !around && step_button(ui, false, *value > min);
        if step_button(ui, true, *value < max) || ui.key_pressed_on(&response, Key::Up) {
            *value = cpui::Num::clamp_to(value.offset(step, true), min, max);
            raw = value.to_string();
        } else if decrease || ui.key_pressed_on(&response, Key::Down) {
            *value = cpui::Num::clamp_to(value.offset(step, false), min, max);
            raw = value.to_string();
        }
        response
    });
    ui.local_mut(
        "numeric-input",
        || None::<String>,
        |draft| {
            *draft = response.focused().then_some(raw);
        },
    );
    if *value != before {
        ui.request_repaint();
    }
    *value != before
}

pub(super) fn settings_card<'u, 'a>(ui: &'u mut Ui<'a>) -> Container<'u, 'a> {
    ui.card()
        .p(16)
        .gap(12)
        .rounded(CARD_RADIUS)
        .shadow(0, 0, Color::hex(0).alpha(0.0))
}

pub(super) fn settings_section<'a, R>(
    ui: &mut Ui<'a>,
    label: &str,
    body: impl FnOnce(&mut Ui<'a>) -> R,
) -> R {
    ui.column().w_fill().gap(8).children(|ui| {
        settings_heading(ui, label);
        body(ui)
    })
}

pub(super) fn settings_heading(ui: &mut Ui<'_>, label: &str) {
    ui.text(label)
        .font_semibold()
        .aria_role(Role::Heading)
        .aria_label(label);
}

fn accent_swatch(ui: &mut Ui<'_>, accent: &crate::config::AccentSettings, color: u32) -> bool {
    let label = format!("#{color:06X}");
    let selected = accent.source == AccentColorSource::Custom && accent.custom_color == color;
    let theme = ui.theme();
    let (border, outline) = if selected {
        (2, theme.foreground)
    } else {
        (1, theme.border)
    };
    ui.stack()
        .rounded(6)
        .bg(Color::hex(color))
        .border(border, outline)
        .children(|ui| {
            let button = ui
                .button(" ")
                .small()
                .ghost()
                .w(theme.control_height_sm)
                .aria_label(&label)
                .tooltip(&label);
            if selected {
                button.icon(IconName::Check).icon_only().clicked()
            } else {
                button.clicked()
            }
        })
}

fn accent_action(ui: &mut Ui<'_>, action: &str, icon: IconName, color: u32) -> bool {
    let action = t!(action);
    let label = format!("{action} #{color:06X}");
    ui.button(&label)
        .small()
        .ghost()
        .icon(icon)
        .icon_only()
        .tooltip(&label)
        .clicked()
}

pub(super) fn toggle_card(ui: &mut Ui<'_>, value: &mut bool, label: &str, help: Option<&str>) {
    let theme = ui.theme();
    let (_, card) = settings_card(ui)
        .hover(|style| style.bg(theme.muted))
        .active(|style| style.bg(theme.muted.mix(theme.foreground, 0.06)))
        .children_with_response(|ui| {
            setting_row(ui, label, help, |ui| {
                ui.switch(value, "").aria_label(label);
            });
        });
    if card.hovered() {
        ui.set_cursor(CursorIcon::Pointer);
    }
    if card.clicked() {
        *value = !*value;
    }
}

pub(super) fn toggle(ui: &mut Ui<'_>, value: &mut bool, label: &str, help: Option<&str>) {
    let help = help.map(|key| t!(key));
    let title = t!(label);
    setting_row(ui, &title, help.as_deref(), |ui| {
        ui.switch(value, "").aria_label(&title);
    });
}

fn setting_select<T: Copy + PartialEq, L: std::fmt::Display>(
    ui: &mut Ui<'_>,
    label: &str,
    value: &mut T,
    choices: &[(T, L)],
) {
    let label = t!(label);
    setting_row(ui, &label, None, |ui| {
        ui.select(value, choices).aria_label(&label).w(216.0);
    });
}

fn readout(ui: &mut Ui<'_>, label: &str, value: impl std::fmt::Display) {
    setting_row(ui, &t!(label), None, |ui| {
        ui.text(value);
    });
}

fn parse_failure_threshold(value: &str) -> Option<u8> {
    let threshold = value.trim().parse().ok()?;
    (crate::rules::normalize_execution_failure_suppression_threshold(threshold) == threshold)
        .then_some(threshold)
}

fn shortcut_binding(shortcut: Shortcut) -> Option<KeyboardShortcut> {
    if shortcut.mods.cmd {
        return None;
    }
    let key = match shortcut.key {
        KeyCode::Char(key) if !key.is_whitespace() => key.to_lowercase().to_string(),
        KeyCode::Named(key) => {
            let label = format!("{key:?}").to_ascii_lowercase();
            label.strip_prefix('f')?.parse::<u8>().ok()?;
            label
        }
        _ => return None,
    };
    Some(KeyboardShortcut {
        key,
        enabled: true,
        ctrl: shortcut.mods.ctrl,
        alt: shortcut.mods.alt,
        shift: shortcut.mods.shift,
    })
}

fn theme_label(value: AppThemeMode) -> std::borrow::Cow<'static, str> {
    match value {
        AppThemeMode::System => t!("theme.system"),
        AppThemeMode::Light => t!("theme.light"),
        AppThemeMode::Dark => t!("theme.dark"),
        AppThemeMode::Amoled => t!("theme.amoled"),
    }
}

fn animation_label(value: AnimationMode) -> std::borrow::Cow<'static, str> {
    match value {
        AnimationMode::System => t!("theme.system"),
        AnimationMode::On => t!("common.on"),
        AnimationMode::Off => t!("common.off"),
    }
}

fn channel_label(value: UpdateChannel) -> std::borrow::Cow<'static, str> {
    match value {
        UpdateChannel::Stable => t!("update_channel.stable"),
        UpdateChannel::PreRelease => t!("update_channel.pre_release"),
    }
}

fn color_value(color: Color) -> u32 {
    let component = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u32;
    (component(color.r) << 16) | (component(color.g) << 8) | component(color.b)
}

fn contrast_theme(mut theme: Theme, contrast: appearance::ContrastColors) -> Theme {
    let background = Color::hex(contrast.window);
    let text = Color::hex(contrast.window_text);
    let highlight = Color::hex(contrast.highlight);
    let highlight_text = Color::hex(contrast.highlight_text);
    theme = theme.with_accent(highlight);
    theme.background = background;
    theme.surface = background;
    theme.muted = background.mix(text, 0.25);
    theme.secondary = background;
    theme.tooltip = background;
    theme.foreground = text;
    theme.muted_foreground = text;
    theme.secondary_foreground = text;
    theme.tooltip_foreground = text;
    theme.border = text;
    theme.border_strong = text;
    theme.accent_hover = highlight;
    theme.accent_active = highlight;
    theme.accent_foreground = highlight_text;
    theme.ring = highlight;
    theme
}

fn open_link(ui: &mut Ui<'_>, url: &str) {
    if let Err(error) = win_util::open_url(url) {
        diagnostics::error("ui.link.open_failed", &error);
        notifications::error(ui, format_args!("{}\n{error}", t!("common.error")));
    }
}

#[test]
fn contrast_theme_shows_ghost_button_hover() {
    struct GhostButton;

    impl cpui::App for GhostButton {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            ui.button("Close")
                .ghost()
                .large()
                .icon(IconName::Close)
                .icon_only()
                .tooltip("Close");
        }
    }

    let mut theme = contrast_theme(
        Theme::dark(),
        appearance::ContrastColors {
            window: 0x000000,
            window_text: 0xffffff,
            highlight: 0xffff00,
            highlight_text: 0x000000,
        },
    );
    theme.motion = 0.0;
    let mut context = cpui::Context::new(theme);
    let mut surface = cpui::Offscreen::new(80.0, 48.0, 1.0).expect("caption button surface");
    let sample = |surface: &cpui::Offscreen| surface.snapshot().pixels[20 * 80 + 8] & 0xffffff;
    context.frame(&mut surface, &mut GhostButton);
    assert_eq!(sample(&surface), 0);
    context.input.pointer = Some((8.0, 20.0));
    context.frame(&mut surface, &mut GhostButton);
    assert_eq!(sample(&surface), 0x404040);
}

#[test]
fn toggle_card_has_one_switch_and_accepts_clicks_on_its_surface() {
    struct Fixture(bool);

    impl cpui::App for Fixture {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            ui.column().p(8).children(|ui| {
                toggle_card(ui, &mut self.0, "Enable feature", None);
            });
        }
    }

    let mut theme = Theme::dark();
    theme.motion = 0.0;
    let mut fixture = Fixture(false);
    let mut surface = cpui::Offscreen::new(360.0, 120.0, 1.0).expect("toggle card surface");
    let mut context = cpui::Context::new(theme);
    context.frame(&mut surface, &mut fixture);
    let tree = context.accessibility();
    let mut switches = tree
        .nodes
        .iter()
        .filter(|(_, node)| node.role() == Role::Switch);
    let (_, switch) = switches.next().expect("card switch");
    assert_eq!(switch.label(), Some("Enable feature"));
    assert!(switches.next().is_none());
    let bounds = switch.bounds().expect("switch bounds");
    let center_y = ((bounds.y0 + bounds.y1) / 2.0) as f32;
    let center_x = ((bounds.x0 + bounds.x1) / 2.0) as f32;
    for (x, expected) in [(14.0, true), (center_x, false)] {
        context.input.pointer = Some((x, center_y));
        (context.input.pressed, context.input.down) = (true, true);
        context.frame(&mut surface, &mut fixture);
        (context.input.released, context.input.down) = (true, false);
        context.frame(&mut surface, &mut fixture);
        assert_eq!(fixture.0, expected);
    }
}

#[test]
fn notification_settings_stage_feature_choices_while_master_is_off() {
    use cpui::accesskit::{Action, ActionRequest, TreeId};

    struct Fixture(Editor, SettingsEditor);

    impl cpui::App for Fixture {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            let _ = self.0.view(ui, Page::WinderustBehaviour, &mut self.1);
        }
    }

    let mut fixture = Fixture(
        Editor::default(),
        SettingsEditor::with_settings(crate::config::Settings::default()),
    );
    let mut surface = cpui::Offscreen::new(560.0, 720.0, 1.0).expect("settings surface");
    let mut context = cpui::Context::new(Theme::dark());
    context.frame(&mut surface, &mut fixture);
    let mut click = |context: &mut cpui::Context, fixture: &mut Fixture, key: &str| {
        let label = t!(key);
        let switch = context
            .accessibility()
            .nodes
            .into_iter()
            .find_map(|(id, node)| {
                (node.role() == Role::Switch && node.label() == Some(&label)).then_some(id)
            })
            .expect(&label);
        assert!(context.accessibility_action(ActionRequest {
            action: Action::Click,
            target_tree: TreeId::ROOT,
            target_node: switch,
            data: None,
        }));
        context.frame(&mut surface, fixture);
    };

    click(&mut context, &mut fixture, "settings.windows_notifications");
    let draft = fixture.1.global();
    assert!(!draft.general.windows_notifications);
    assert!(draft.general.keep_running_notifications);
    assert!(draft.resource_thresholds.notify && draft.instance_limits.notify);

    for key in [
        "nav.keep_running",
        "nav.resource_thresholds",
        "nav.instance_limits",
    ] {
        click(&mut context, &mut fixture, key);
    }
    let draft = fixture.1.global();
    assert!(!draft.general.keep_running_notifications);
    assert!(!draft.resource_thresholds.notify && !draft.instance_limits.notify);
    assert!(fixture.1.has_unsaved_changes());

    fixture.1.cancel();
    let draft = fixture.1.global();
    assert!(draft.general.windows_notifications && draft.general.keep_running_notifications);
    assert!(draft.resource_thresholds.notify && draft.instance_limits.notify);
}

#[test]
fn preset_select_displays_unmatched_tuning_and_opens_on_click() {
    struct Fixture(Option<u8>);

    impl cpui::App for Fixture {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            if let Some(preset) = preset_select(
                ui,
                "Preset",
                "Custom tuning",
                204,
                self.0,
                &[(Some(0), "Balanced"), (Some(1), "My saved preset")],
            ) {
                self.0 = Some(preset);
            }
        }
    }

    let mut fixture = Fixture(None);
    let mut surface = cpui::Offscreen::new(430.0, 250.0, 1.0).expect("preset select surface");
    let mut theme = Theme::dark();
    theme.motion = 0.0;
    let mut context = cpui::Context::new(theme);
    context.frame(&mut surface, &mut fixture);

    let tree = context.accessibility();
    assert!(tree.nodes.iter().any(|(_, node)| {
        node.role() == Role::ComboBox
            && node.label() == Some("Preset")
            && node.value() == Some("Custom tuning")
    }));
    let fallback = tree
        .nodes
        .iter()
        .find(|(_, node)| node.role() == Role::Label && node.value() == Some("Custom tuning"))
        .and_then(|(_, node)| node.bounds())
        .expect("visible fallback label");

    let mut click = |context: &mut cpui::Context, fixture: &mut Fixture, bounds| {
        let bounds: cpui::accesskit::Rect = bounds;
        context.input.pointer = Some((
            ((bounds.x0 + bounds.x1) / 2.0) as f32,
            ((bounds.y0 + bounds.y1) / 2.0) as f32,
        ));
        (context.input.pressed, context.input.down) = (true, true);
        context.frame(&mut surface, fixture);
        (context.input.released, context.input.down) = (true, false);
        context.frame(&mut surface, fixture);
    };
    click(&mut context, &mut fixture, fallback);
    assert_eq!(fixture.0, None);

    let tree = context.accessibility();
    let options: Vec<_> = tree
        .nodes
        .iter()
        .filter_map(|(_, node)| (node.role() == Role::ListBoxOption).then_some(node))
        .collect();
    let labels: Vec<_> = options.iter().filter_map(|node| node.label()).collect();
    assert_eq!(labels, ["Balanced", "My saved preset"]);
    click(
        &mut context,
        &mut fixture,
        options[1].bounds().expect("saved preset option"),
    );
    assert_eq!(fixture.0, Some(1));
    context.frame(&mut surface, &mut fixture);
    assert!(context.accessibility().nodes.iter().any(|(_, node)| {
        node.role() == Role::ComboBox && node.value() == Some("My saved preset")
    }));
}

#[test]
fn accent_card_header_and_source_select_handle_clicks_independently() {
    #[derive(Default)]
    struct Fixture(Editor, crate::config::AccentSettings);

    impl cpui::App for Fixture {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            ui.column().p(8).children(|ui| {
                self.0.accent_settings(ui, &mut self.1);
            });
        }
    }

    let mut theme = Theme::dark();
    theme.motion = 0.0;
    let mut fixture = Fixture::default();
    let mut surface = cpui::Offscreen::new(560.0, 470.0, 1.0).expect("accent card surface");
    let mut context = cpui::Context::new(theme);
    context.frame(&mut surface, &mut fixture);

    let center = |context: &cpui::Context, role, label: &str| {
        let bounds = context
            .accessibility()
            .nodes
            .into_iter()
            .find_map(|(_, node)| {
                (node.role() == role && node.label() == Some(label))
                    .then(|| node.bounds())
                    .flatten()
            })
            .expect(label);
        (
            ((bounds.x0 + bounds.x1) / 2.0) as f32,
            ((bounds.y0 + bounds.y1) / 2.0) as f32,
        )
    };
    let mut click = |context: &mut cpui::Context, fixture: &mut Fixture, position| {
        context.input.pointer = Some(position);
        (context.input.pressed, context.input.down) = (true, true);
        context.frame(&mut surface, fixture);
        (context.input.released, context.input.down) = (true, false);
        context.frame(&mut surface, fixture);
    };
    let source = t!("accent.source");
    let header_padding = (14.0, center(&context, Role::ComboBox, &source).1);
    click(&mut context, &mut fixture, header_padding);
    assert_eq!(fixture.0.accent_expanded, Some(true));
    click(&mut context, &mut fixture, header_padding);
    assert_eq!(fixture.0.accent_expanded, Some(false));

    for (label, before, after, expected_source) in [
        (t!("accent.custom"), false, true, AccentColorSource::Custom),
        (
            t!("accent.windows"),
            true,
            false,
            AccentColorSource::Windows,
        ),
    ] {
        let select = center(&context, Role::ComboBox, &source);
        click(&mut context, &mut fixture, select);
        assert_eq!(fixture.0.accent_expanded, Some(before), "opening {label}");
        let choice = center(&context, Role::ListBoxOption, &label);
        click(&mut context, &mut fixture, choice);
        assert_eq!(fixture.1.source, expected_source);
        assert_eq!(fixture.0.accent_expanded, Some(after));
    }
}

#[test]
fn visible_accent_palette_and_hex_field_share_the_draft() {
    use cpui::accesskit::{Action, ActionData, ActionRequest, TreeId};

    #[derive(Default)]
    struct Palette(Editor, crate::config::AccentSettings);

    impl cpui::App for Palette {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            self.0.custom_accents(ui, &mut self.1);
        }
    }

    let mut fixture = Palette::default();
    let mut context = cpui::Context::new(Theme::dark());
    let mut surface = cpui::Offscreen::new(560.0, 470.0, 1.0).expect("accent palette");
    context.frame(&mut surface, &mut fixture);
    let find = |context: &cpui::Context, role: Role, label: &str| {
        context
            .accessibility()
            .nodes
            .into_iter()
            .find_map(|(id, node)| {
                (node.role() == role && node.label() == Some(label)).then_some(id)
            })
            .expect(label)
    };
    let click = |context: &mut cpui::Context, label: &str| {
        assert!(context.accessibility_action(ActionRequest {
            action: Action::Click,
            target_tree: TreeId::ROOT,
            target_node: find(context, Role::Button, label),
            data: None,
        }));
    };
    click(&mut context, &format!("#{:06X}", ACCENT_PALETTE[0]));
    context.frame(&mut surface, &mut fixture);
    assert_eq!(fixture.1.custom_color, ACCENT_PALETTE[0]);
    let input = find(&context, Role::TextInput, &t!("accent.hex_color"));
    for (draft, invalid, value) in [
        ("#123", true, ACCENT_PALETTE[0]),
        ("#123456", false, 0x123456),
    ] {
        assert!(context.accessibility_action(ActionRequest {
            action: Action::SetValue,
            target_tree: TreeId::ROOT,
            target_node: input,
            data: Some(ActionData::Value(draft.into())),
        }));
        context.frame(&mut surface, &mut fixture);
        assert_eq!(fixture.0.has_invalid_inputs(), invalid);
        assert_eq!(fixture.1.custom_color, value);
    }
    click(&mut context, &t!("accent.add_color"));
    context.frame(&mut surface, &mut fixture);
    assert!(fixture.1.custom_colors.contains(&0x123456));
}

#[test]
fn startup_update_remains_available_after_dismissing_the_notice() {
    use cpui::accesskit::{Action, ActionRequest, TreeId};

    struct Notice(Editor);

    impl cpui::App for Notice {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            if self.0.has_update_notice() {
                self.0.update_notice(ui);
            }
        }
    }

    let (send, result) = mpsc::channel();
    send.send(Ok(ReleaseCheck {
        latest_version: "v9.0.0".into(),
        available_update: Some(update_checker::AvailableUpdate {
            url: "https://example.invalid/release".into(),
        }),
    }))
    .expect("deliver release check");
    let mut fixture = Notice(Editor {
        pending_check: Some(PendingCheck {
            result,
            notify: true,
        }),
        ..Editor::default()
    });
    fixture.0.receive_check();
    let mut context = cpui::Context::new(Theme::dark());
    let mut surface = cpui::Offscreen::new(360.0, 160.0, 1.0).expect("update notice");
    context.frame(&mut surface, &mut fixture);
    let ignore = t!("about.ignore_update");
    let node = context
        .accessibility()
        .nodes
        .into_iter()
        .find_map(|(id, node)| {
            (node.role() == Role::Button && node.label() == Some(&ignore)).then_some(id)
        })
        .expect("Ignore action on the update notice");
    assert!(context.accessibility_action(ActionRequest {
        action: Action::Click,
        target_tree: TreeId::ROOT,
        target_node: node,
        data: None,
    }));
    context.frame(&mut surface, &mut fixture);
    assert!(!fixture.0.has_update_notice());
    assert!(fixture.0.release.unwrap().available_update.is_some());
}
