use super::settings_pages::{settings_card, settings_section};
use crate::{
    application::{
        feature_status::{self, StatusRow},
        navigation::Page,
        SettingsEditor,
    },
    automation::RuntimeStatusSnapshot,
    power::PowerPlan,
};
use cpui::{Tone, Ui};
use rust_i18n::t;

pub(super) enum Action {
    RelaunchAdmin,
}

pub(super) fn view(
    ui: &mut Ui<'_>,
    page: Page,
    editor: &SettingsEditor,
    runtime: &RuntimeStatusSnapshot,
    plans: &[PowerPlan],
    plugged_in: Option<bool>,
) -> Option<Action> {
    let settings = feature_status::saved_rail_settings(editor, page, runtime, plugged_in);
    let panel = feature_status::project(page, settings, runtime, plans, plugged_in)?;
    for row in panel.overview {
        render_row(ui, row);
    }
    for section in panel.sections {
        let card = |ui: &mut Ui<'_>| {
            settings_card(ui).gap(6).children(|ui| {
                for row in section.rows {
                    render_row(ui, row);
                }
            });
        };
        if let Some(title) = section.title {
            settings_section(ui, &t!(title), card);
        } else {
            card(ui);
        }
    }
    if panel.can_relaunch_admin && ui.button(t!("admin_rights.relaunch")).outline().clicked() {
        return Some(Action::RelaunchAdmin);
    }
    None
}

fn render_row(ui: &mut Ui<'_>, row: StatusRow) {
    match row {
        StatusRow::Badge { label, color } => {
            let tone = match color {
                "common.applied" => Tone::Success,
                "common.waiting" => Tone::Warning,
                "common.error" => Tone::Danger,
                _ => Tone::Neutral,
            };
            ui.badge(t!(label)).tone(tone);
        }
        StatusRow::Text(value) => {
            ui.text(value).w_fill();
        }
        StatusRow::Muted(value) => {
            ui.text(value).w_fill().text_sm().muted();
        }
        StatusRow::Metric { label, value } => {
            ui.row().w_fill().justify_between().gap(8).children(|ui| {
                ui.text(t!(label)).w_fill().text_sm().muted();
                ui.text(value).text_sm();
            });
        }
        StatusRow::Detail { label, value } => {
            ui.column().w_fill().gap(2).children(|ui| {
                ui.text(t!(label)).text_sm().muted();
                ui.text(value).w_fill().text_sm();
            });
        }
        StatusRow::Error { label, value } => {
            ui.alert(value).danger().title(t!(label));
        }
        StatusRow::Pair { title, detail } => {
            ui.column().w_fill().gap(2).children(|ui| {
                ui.text(title).w_fill().text_sm();
                ui.text(detail).w_fill().text_sm().muted();
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        action_log::{ActionLog, ActionLogFeature, ActionLogResult},
        config::Settings,
    };
    use cpui::{App, Context, Offscreen, Theme};

    #[test]
    fn compact_status_panel_shows_live_error_and_recent_action() {
        struct Fixture {
            editor: SettingsEditor,
            runtime: RuntimeStatusSnapshot,
        }

        impl App for Fixture {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                ui.scroll().w_fill().h_fill().gap(8).children(|ui| {
                    view(
                        ui,
                        Page::IoPriority,
                        &self.editor,
                        &self.runtime,
                        &[],
                        Some(true),
                    );
                });
            }
        }

        let mut saved = Settings::default();
        saved.general.enabled = true;
        saved.io_priority.enabled = true;
        let mut log = ActionLog::new(4);
        log.record(
            ActionLogFeature::IoPriority,
            Some(42),
            "app.exe",
            ActionLogResult::Failed,
            "older apply failure",
        );
        let mut runtime = RuntimeStatusSnapshot {
            generation: 1,
            action_log_summaries: log.summaries().into(),
            ..Default::default()
        };
        std::sync::Arc::make_mut(&mut runtime.feature_status)
            .io_priority
            .last_error = Some("current restore failure".into());
        let mut fixture = Fixture {
            editor: SettingsEditor::with_settings(saved),
            runtime,
        };
        let mut surface = Offscreen::new(240.0, 600.0, 1.0).expect("create compact status surface");
        let mut context = Context::new(Theme::dark());
        assert!(context.frame(&mut surface, &mut fixture).drawn);
        let access = context.accessibility();
        let contains = |text: &str| {
            access.nodes.iter().any(|(_, node)| {
                [node.label(), node.value()]
                    .into_iter()
                    .flatten()
                    .any(|value| value.contains(text))
            })
        };
        assert!(contains(&t!("common.error")));
        assert!(contains("current restore failure"));
        assert!(contains("older apply failure"));
    }
}
