use std::path::Path;

use cpui::{Align, FileDialog, IconName, TableColumn, Ui};
use rust_i18n::t;

use super::{
    adaptive_engine::{adaptive_profile, number_errors},
    cpu_dialog_body_height, modal_open, percentage_setting, profile_index, Editor, LimitDrafts,
};
use crate::{
    application::{
        adaptive_game::game_preview,
        process_rules::{exact_path_input, executable_identity, picked_path_input},
        SettingsEditor,
    },
    config::{AdaptiveGameProfile, PowerSourceProfile},
    ui::{
        table::{
            app_rule_table, rule_actions, rule_checkbox_column, rule_enabled, rule_toolbar,
            table_fill_width, TableSortKey,
        },
        widgets::{confirmation_footer, stateful_dialog},
    },
};

pub(super) const EDIT: &str = "adaptive-game-edit";
const BROWSE: &str = "adaptive-game-executable";
const BUSY: &str = "adaptive_engine_process.background_app_cpu_threshold";
const RECOVERY: &str = "adaptive_engine_process.cpu_recovery_threshold";

enum Action {
    Edit(Option<usize>),
    Remove(usize),
    Enable(usize, bool),
}

impl Editor {
    pub(super) fn game_profiles(&mut self, ui: &mut Ui<'_>, settings: &mut SettingsEditor) {
        let source = profile_index(settings);
        ui.text(t!("adaptive_game.help")).muted().w_fill();
        let action = ui.key(source, |ui| profiles(ui, &settings.adaptive_game_profiles));
        if let Some(action) = action.filter(|_| !modal_open(ui)) {
            match action {
                Action::Edit(index) => {
                    self.game_profile = Some(Draft::new(settings, index));
                    ui.open_dialog(EDIT);
                }
                Action::Remove(index) => {
                    adaptive_profile(settings)
                        .adaptive_game_profiles
                        .remove(index);
                }
                Action::Enable(index, enabled) => {
                    adaptive_profile(settings).adaptive_game_profiles[index].enabled = enabled;
                }
            }
        }
        if let Some(draft) = &mut self.game_profile {
            let title = if draft.original.is_some() {
                "common.edit_rule"
            } else {
                "common.add_rule"
            };
            let (buttons, finished) = stateful_dialog(ui, EDIT, t!(title), |ui, open| {
                let height = cpu_dialog_body_height(ui);
                let valid = ui.scroll().w_fill().h(height).gap(8).children(|ui| {
                    draft.fields(ui, settings, open, self.adaptive_numbers[source].is_empty())
                });
                confirmation_footer(ui, t!("common.done"), valid && open)
            });
            let (cancel, done) = buttons.unwrap_or_default();
            if cancel || (done && ui.is_dialog_open(EDIT) && draft.stage(settings)) {
                ui.close_dialog(EDIT);
            }
            if finished {
                self.game_profile = None;
            }
        }
        self.editor_open = modal_open(ui);
    }
}

fn profiles(ui: &mut Ui<'_>, profiles: &[AdaptiveGameProfile]) -> Option<Action> {
    let (rows, add) = rule_toolbar(ui, profiles, |query, game| {
        query.matches(&game.name) || query.matches(&game.executable_path)
    });
    let [enable, name, thresholds, actions] = [
        "common.enable",
        "adaptive_game.name",
        "adaptive_game.thresholds",
        "common.actions",
    ]
    .map(|key| t!(key));
    let columns = [
        rule_checkbox_column(&enable, 64),
        TableColumn::new(&name)
            .sortable()
            .w(table_fill_width(ui, 470.0, 142.0)),
        TableColumn::new(&thresholds).sortable().w(140),
        TableColumn::new(&actions).w(86).align(Align::Center),
    ];
    let rows = rows.sorted(ui, |index, column| {
        let game = &profiles[index];
        match column {
            0 => TableSortKey::number(game.enabled),
            1 => TableSortKey::text(&game.name),
            2 => TableSortKey::Numbers(
                game.background_app_cpu_threshold_percent.into(),
                game.cpu_recovery_threshold_percent.into(),
                0,
            ),
            _ => TableSortKey::Empty,
        }
    });
    let mut action = add.then_some(Action::Edit(None));
    app_rule_table(ui, &columns, rows, 50, |row, index, icons| {
        let game = &profiles[index];
        let path = game.executable_path.as_str();
        let mut enabled = game.enabled;
        row.cell(|ui| ui.key(path, |ui| rule_enabled(ui, &mut enabled)));
        row.cell(|ui| {
            ui.row().w_fill().gap(8).items_center().children(|ui| {
                if let Some(icon) = icons.get(Path::new(path)) {
                    ui.image(icon).size(18, 18);
                } else {
                    ui.icon(IconName::FloatingWindow).size(18);
                }
                ui.column().w_fill().gap(2).children(|ui| {
                    ui.text(&game.name).truncate().tooltip(&game.name);
                    ui.text(path).text_sm().muted().truncate().tooltip(path);
                });
            });
        });
        row.cell(|ui| {
            ui.text(format!(
                "{}% / {}%",
                game.background_app_cpu_threshold_percent, game.cpu_recovery_threshold_percent
            ));
        });
        let (edit, remove) = row.cell(|ui| ui.key(path, rule_actions));
        if edit {
            action = Some(Action::Edit(Some(index)));
        } else if remove {
            action = Some(Action::Remove(index));
        } else if enabled != game.enabled {
            action = Some(Action::Enable(index, enabled));
        }
    });
    action
}

pub(super) struct Draft {
    source: PowerSourceProfile,
    original: Option<(usize, AdaptiveGameProfile)>,
    profile: AdaptiveGameProfile,
    path_input: String,
    invalid_unicode: bool,
    numbers: LimitDrafts,
    error: Option<String>,
}

impl Draft {
    fn new(settings: &SettingsEditor, index: Option<usize>) -> Self {
        let base = &settings.adaptive_engine_process;
        let original = index.map(|i| (i, settings.adaptive_game_profiles[i].clone()));
        let profile = match &original {
            Some((_, game)) => game.clone(),
            None => AdaptiveGameProfile {
                enabled: false,
                name: String::new(),
                executable_path: String::new(),
                background_app_cpu_threshold_percent: base.background_app_cpu_threshold_percent,
                cpu_recovery_threshold_percent: base.cpu_recovery_threshold_percent,
            },
        };
        let mut draft = Self {
            source: settings.selected_power_source(),
            original,
            path_input: picked_path_input(profile.executable_path.clone()),
            profile,
            invalid_unicode: false,
            numbers: LimitDrafts::new(),
            error: None,
        };
        draft.validate(settings);
        draft
    }

    fn current(&self, settings: &SettingsEditor) -> bool {
        settings.selected_power_source() == self.source
            && self.original.as_ref().is_none_or(|(index, original)| {
                settings.adaptive_game_profiles.get(*index) == Some(original)
            })
    }

    fn validate(&mut self, settings: &SettingsEditor) {
        let editing = self.original.as_ref().map(|(index, _)| *index);
        let others = settings
            .adaptive_game_profiles
            .iter()
            .enumerate()
            .filter_map(|(index, profile)| (Some(index) != editing).then_some(profile));
        self.error = self.profile.validate(others, &executable_identity()).err();
    }

    fn stage(&mut self, settings: &mut SettingsEditor) -> bool {
        if !self.current(settings) || self.invalid_unicode || !self.numbers.is_empty() {
            return false;
        }
        self.validate(settings);
        if self.error.is_some() {
            return false;
        }
        let mut profile = self.profile.clone();
        profile.name = profile.name.trim().to_owned();
        if let Some((index, original)) = &self.original {
            if profile != *original {
                adaptive_profile(settings).adaptive_game_profiles[*index] = profile;
            }
        } else {
            adaptive_profile(settings)
                .adaptive_game_profiles
                .push(profile);
        }
        true
    }

    fn executable_field(&mut self, ui: &mut Ui<'_>, open: bool) -> bool {
        let mut changed = false;
        let path_label = t!("common.executable_path");
        if open {
            if let Some([path]) = ui.file_dialog_result(BROWSE) {
                if let Some(path) = path.to_str() {
                    self.path_input = picked_path_input(path.to_owned());
                    self.invalid_unicode = false;
                    changed = true;
                } else {
                    self.invalid_unicode = true;
                }
            }
        }
        ui.field(&path_label).children(|ui| {
            ui.row().w_fill().gap(8).items_center().children(|ui| {
                if ui
                    .text_input(&mut self.path_input)
                    .aria_label(&path_label)
                    .w_fill()
                    .changed()
                {
                    self.invalid_unicode = false;
                    changed = true;
                }
                let browse = t!("common.browse_local_executable");
                if ui
                    .button(&browse)
                    .icon(IconName::FolderOpen)
                    .icon_only()
                    .aria_label(&browse)
                    .tooltip(&browse)
                    .clicked()
                    && open
                {
                    ui.show_file_dialog(
                        BROWSE,
                        FileDialog::open_file()
                            .title(t!("common.select_executable"))
                            .filter(t!("common.executable_files"), &["exe"]),
                    );
                }
            });
        });
        if changed {
            exact_path_input(&self.path_input).clone_into(&mut self.profile.executable_path);
        }
        changed
    }

    fn fields(
        &mut self,
        ui: &mut Ui<'_>,
        settings: &SettingsEditor,
        open: bool,
        valid_setup: bool,
    ) -> bool {
        let mut changed = ui.field(t!("adaptive_game.name")).children(|ui| {
            ui.text_input(&mut self.profile.name)
                .w_fill()
                .autofocus()
                .changed()
        });
        changed |= self.executable_field(ui, open);
        ui.checkbox(&mut self.profile.enabled, t!("common.enable"));
        changed |= percentage_setting(
            ui,
            BUSY,
            &t!(BUSY),
            &mut self.profile.background_app_cpu_threshold_percent,
            1..=100,
            Some(&mut self.numbers),
        );
        changed |= percentage_setting(
            ui,
            RECOVERY,
            &t!(RECOVERY),
            &mut self.profile.cpu_recovery_threshold_percent,
            1..=100,
            Some(&mut self.numbers),
        );
        if changed {
            self.validate(settings);
        }
        if !self.current(settings) {
            ui.alert(t!("adaptive_game.stale")).danger();
        } else if self.invalid_unicode {
            ui.alert(t!("common.unsupported_unicode_path")).danger();
        } else if !self.numbers.is_empty() {
            number_errors(ui, &self.numbers);
        } else if let Some(error) = &self.error {
            ui.alert(error).danger();
        } else {
            if valid_setup {
                self.preview(ui, settings);
            } else {
                ui.text(t!("adaptive_game.invalid_setup")).muted().w_fill();
            }
            return true;
        }
        false
    }

    fn preview(&self, ui: &mut Ui<'_>, settings: &SettingsEditor) {
        let source = match self.source {
            PowerSourceProfile::PluggedIn => t!("power_source.plugged_in"),
            PowerSourceProfile::OnBattery => t!("power_source.on_battery"),
        };
        let preview = game_preview(settings, &self.profile);
        // Setup permits overlapping thresholds. As in Setup, show the actual recovery bound.
        let recovery = |(busy, recovery): (u8, u8)| {
            if recovery >= busy {
                format!("<{busy}")
            } else {
                recovery.to_string()
            }
        };
        ui.text(t!("adaptive_game.preview", source = source))
            .font_medium();
        ui.text(t!(
            "adaptive_game.values",
            hot = preview.base.0,
            recovery = recovery(preview.base),
            effective_hot = preview.effective.0,
            effective_recovery = recovery(preview.effective)
        ))
        .w_fill();
        ui.text(t!(preview.reason)).text_sm().muted().w_fill();
    }
}

#[cfg(test)]
mod tests;
