use super::widgets::{settings_card, settings_section};
use crate::{
    application::{
        feature_status::{self, StatusRow},
        workspace::WorkspaceStatus,
        SettingsEditor,
    },
    config::PowerSourceProfile,
};
use cpui::{Tone, Ui};
use rust_i18n::t;

pub(super) fn view(
    ui: &mut Ui<'_>,
    editor: &SettingsEditor,
    runtime: &WorkspaceStatus,
    source: Option<PowerSourceProfile>,
) -> bool {
    let status = feature_status::adaptive_engine_status(editor, runtime, source);
    let view_log = settings_card(ui).w_fill().gap(6).children(|ui| {
        let view_log = ui.row().w_fill().gap(8).items_center().children(|ui| {
            ui.flow().w_fill().gap(8).items_center().children(|ui| {
                ui.text(t!("common.status")).font_semibold().text_sm();
                for row in &status.overview {
                    if matches!(row, StatusRow::Badge { .. }) {
                        render_row(ui, row);
                    }
                }
            });
            ui.button(t!("dashboard.view_log")).link().small().clicked()
        });
        for row in &status.overview {
            match row {
                StatusRow::Muted(_) => render_row(ui, row),
                StatusRow::Detail { label, value } => {
                    ui.text(format_args!("{} · {value}", t!(*label)))
                        .w_fill()
                        .text_sm();
                }
                _ => {}
            }
        }
        view_log
    });
    for section in status.sections {
        settings_section(ui, &t!(section.title), |ui| {
            settings_card(ui).gap(6).children(|ui| {
                for row in &section.rows {
                    render_row(ui, row);
                }
            });
        });
    }
    view_log
}

fn render_row(ui: &mut Ui<'_>, row: &StatusRow) {
    match row {
        StatusRow::Badge { label, color } => {
            let tone = match *color {
                "common.applied" => Tone::Success,
                "common.waiting" => Tone::Warning,
                "common.error" => Tone::Danger,
                _ => Tone::Neutral,
            };
            ui.badge(t!(*label)).tone(tone);
        }
        StatusRow::Muted(value) => {
            ui.text(value).w_fill().text_sm().muted();
        }
        StatusRow::Metric { label, value } => {
            ui.row().w_fill().justify_between().gap(8).children(|ui| {
                ui.text(t!(*label)).w_fill().text_sm().muted();
                ui.text(value).text_sm();
            });
        }
        StatusRow::Detail { label, value } => {
            ui.column().w_fill().gap(2).children(|ui| {
                ui.text(t!(*label)).text_sm().muted();
                ui.text(value).w_fill().text_sm();
            });
        }
        StatusRow::Pair { title, detail } => {
            ui.column().w_fill().gap(2).children(|ui| {
                ui.text(title).w_fill().text_sm();
                ui.text(detail).w_fill().text_sm().muted();
            });
        }
    }
}
