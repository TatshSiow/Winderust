use cpui::Ui;
use rust_i18n::t;

use super::{setting_row, settings_card, settings_section, toggle_card, Page, SettingsEditor};
use crate::{
    application::navigation::{feature_page_enabled, workspace_sections},
    config::Settings,
};

pub(super) fn view(ui: &mut Ui<'_>, settings: &mut SettingsEditor, pid: &mut String) {
    let loaded = settings.load_error().is_none();
    if !loaded {
        ui.alert(t!("settings.automation_load_error")).danger();
    }
    settings_section(ui, &t!("settings.functionality"), |ui| {
        let mut enabled = settings.global().general.enabled;
        toggle_card(
            ui,
            &mut enabled,
            &t!("settings.master_switch"),
            Some(&t!("settings.master_switch_help")),
        );
        if enabled != settings.global().general.enabled {
            settings.edit_global(|draft| draft.general.enabled = enabled);
        }
        let previous = settings.persisted().general.enabled;
        if loaded && enabled != previous {
            let saved = if previous {
                t!("common.on")
            } else {
                t!("common.off")
            };
            ui.text(t!("settings.saved_value", value = saved)).muted();
        }
    });

    let draft = settings.global();
    let saved = settings.persisted();
    let advanced = draft.advanced.show_advanced_controls;
    settings_section(ui, &t!("settings.configured_features"), |ui| {
        ui.text(t!("settings.configured_help")).w_fill().muted();
        settings_card(ui).children(|ui| {
            for (title, source, previous, profiled) in [
                ("settings.shared_features", draft, saved, false),
                ("power_source.plugged_in", draft, saved, true),
                (
                    "power_source.on_battery",
                    draft.battery_profile(),
                    saved.battery_profile(),
                    true,
                ),
            ] {
                if profiled {
                    ui.separator();
                }
                ui.text(t!(title)).font_medium();
                ui.text(feature_names(source, profiled, advanced)).w_fill();
                if loaded
                    && !configured(previous, profiled, advanced)
                        .eq(configured(source, profiled, advanced))
                {
                    let names = feature_names(previous, profiled, advanced);
                    ui.text(t!("settings.saved_value", value = names))
                        .w_fill()
                        .muted();
                }
            }
        });
    });

    settings_card(ui).children(|ui| {
        ui.collapsible(t!("settings.cli_commands"))
            .default_open(false)
            .children(|ui| {
                ui.text(t!("settings.cli_help")).w_fill().muted();
                for command in [
                    r"& .\winderust.exe cli help | Out-String",
                    r"& .\winderust.exe cli version | Out-String",
                    r"& .\winderust.exe cli capabilities --json | Out-String",
                ] {
                    ui.text(command).mono().w_fill().selectable();
                }
                ui.separator();
                ui.text(t!("settings.cli_preview")).font_medium();
                cli_preview(ui, pid);
            });
    });
}

fn cli_preview(ui: &mut Ui<'_>, input: &mut String) {
    ui.text(t!("settings.cli_preview_help")).w_fill().muted();
    ui.text(t!("settings.cli_status")).font_medium();
    ui.text(r"& .\winderust.exe cli status --json | Out-String")
        .mono()
        .w_fill()
        .selectable();
    ui.separator();
    let label = t!("settings.cli_explain");
    let help = t!("settings.cli_explain_help");
    setting_row(ui, &label, Some(&help), |ui| {
        // Keep one excess digit so a long paste cannot become a different valid PID.
        ui.text_input(input)
            .aria_label(&label)
            .aria_description(&help)
            .placeholder("1234")
            .max_length(11)
            .w(132);
    });
    if input.is_empty() {
        return;
    }
    match input.parse::<std::num::NonZeroU32>() {
        Ok(pid) if input.len() <= 10 && input.bytes().all(|b| b.is_ascii_digit()) => {
            ui.text(format_args!(
                r"& .\winderust.exe cli explain --pid {pid} --json | Out-String"
            ))
            .mono()
            .w_fill()
            .selectable();
        }
        _ => {
            ui.alert(t!("settings.cli_invalid_pid")).danger();
        }
    }
}

fn configured(
    settings: &Settings,
    profiled: bool,
    advanced: bool,
) -> impl Iterator<Item = Page> + '_ {
    workspace_sections(advanced)
        .flat_map(|section| section.pages.iter().copied())
        .filter(move |page| {
            page.supports_power_source_profiles() == profiled
                && feature_page_enabled(settings, *page) == Some(true)
        })
}

fn feature_names(settings: &Settings, profiled: bool, advanced: bool) -> String {
    let mut names = String::new();
    for page in configured(settings, profiled, advanced) {
        if !names.is_empty() {
            names.push_str(" · ");
        }
        names.push_str(&page.label());
    }
    if names.is_empty() {
        t!("common.none").into_owned()
    } else {
        names
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::navigation::{
        feature_toggle, navigation_search_choices, search_pages, SearchScope,
    };
    use crate::config::PowerSourceProfile;
    use cpui::{accesskit::Role, Theme};
    use cpui_test::{Harness, Setup};

    #[test]
    fn automation_previews_sources_and_stages_only_the_master_in_both_languages() {
        struct Fixture(SettingsEditor, String);
        impl cpui::App for Fixture {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                view(ui, &mut self.0, &mut self.1);
            }
        }

        crate::ui::test_both_languages(|language| {
            for query in [
                Page::Automation.label().as_str(),
                "Automation",
                "cli capabilities",
            ] {
                let results = search_pages(query, false);
                assert_eq!(results.first(), Some(&Page::Automation));
                assert!(
                    navigation_search_choices(query, false, SearchScope(Some(Page::About)))
                        .is_empty()
                );
            }
            for (width, theme) in [(560, Theme::dark()), (1280, Theme::light())] {
                let mut settings = Settings::default();
                for field in Page::sections()
                    .iter()
                    .flat_map(|s| s.pages)
                    .copied()
                    .filter_map(feature_toggle)
                {
                    *field(&mut settings) = false;
                }
                settings.general.enabled = false;
                settings.memory_trim.enabled = true;
                settings.cpu_limiter.enabled = true;
                settings.timer_resolution.enabled = true;
                settings.battery_profile_mut().cpu_limiter.enabled = false;
                settings.battery_profile_mut().process_priority.enabled = true;
                let mut editor = SettingsEditor::with_memory_storage(settings);
                editor.select_power_source(PowerSourceProfile::OnBattery);
                let mut test = Harness::with(
                    Setup::new()
                        .size(width, 960)
                        .theme(theme)
                        .fonts(cpui::FontSet::default()),
                    Fixture(editor, String::new()),
                );
                test.ctx.set_locale(crate::ui::locale(language));
                test.frame();
                for page in [Page::MemoryTrim, Page::CpuLimiter, Page::ProcessPriority] {
                    test.get(Role::Label, &page.label());
                }
                assert!(test
                    .find(Role::Label, &Page::TimerResolution.label())
                    .is_none());
                test.click(Role::Button, &t!("settings.cli_commands"));
                test.get(
                    Role::Label,
                    r"& .\winderust.exe cli capabilities --json | Out-String",
                );
                assert!(!test.app.0.has_unsaved_changes());
                test.click(Role::Switch, &t!("settings.master_switch"));
                assert!(test.app.0.global().general.enabled);
                assert!(test.app.0.global().battery_profile().general.enabled);
                assert!(!test.app.0.persisted().general.enabled);
                assert_eq!(
                    test.app.0.selected_power_source(),
                    PowerSourceProfile::OnBattery
                );
                test.app
                    .0
                    .edit_global(|draft| draft.cpu_limiter.enabled = false);
                test.frame();
                test.get(
                    Role::Label,
                    &t!("settings.saved_value", value = Page::CpuLimiter.label()),
                );
                test.app.0.cancel();
                assert!(!test.app.0.has_unsaved_changes());
                assert!(test.app.0.global().cpu_limiter.enabled);
                assert!(!test.app.0.global().battery_profile().cpu_limiter.enabled);
                #[cfg(not(miri))]
                {
                    test.app.0 = SettingsEditor::with_exclusion_storage(
                        Default::default(),
                        true,
                        Default::default(),
                    );
                    test.app.0.edit_global(|s| {
                        s.general.enabled = false;
                        s.cpu_limiter.enabled = true;
                    });
                    test.app.1 = "0".into();
                    test.frame();
                    for warning in [
                        t!("settings.automation_load_error"),
                        t!("settings.cli_invalid_pid"),
                    ] {
                        assert!(test
                            .all(Role::Alert)
                            .iter()
                            .any(|entry| entry.node.value() == Some(warning.as_ref())));
                    }
                    for value in [t!("common.on"), t!("common.none")] {
                        assert!(test
                            .find(Role::Label, &t!("settings.saved_value", value = value))
                            .is_none());
                    }
                }
            }
        });
    }
}
