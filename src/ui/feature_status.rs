use super::widgets::{settings_card, settings_section};
use crate::{
    action_log::ActionLogFeature,
    application::{
        feature_status::{self, StatusRow},
        navigation::Page,
        SettingsEditor,
    },
    power::PowerPlan,
    runtime::automation::RuntimeStatusSnapshot,
};
use cpui::{Tone, Ui};
use rust_i18n::t;

pub(super) use crate::application::feature_status::Layout;

pub(super) enum Action {
    RelaunchAdmin,
    ViewLog(ActionLogFeature),
}

pub(super) fn view(
    ui: &mut Ui<'_>,
    page: Page,
    editor: &SettingsEditor,
    runtime: &RuntimeStatusSnapshot,
    plans: &[PowerPlan],
    plugged_in: Option<bool>,
    layout: Layout,
) -> Option<Action> {
    let settings = feature_status::saved_feature_settings(editor, page, runtime, plugged_in);
    let status = feature_status::project(page, settings, runtime, plans, plugged_in, layout)?;
    let action = settings_card(ui).w_fill().gap(6).children(|ui| {
        let action = ui.row().w_fill().gap(8).items_center().children(|ui| {
            ui.flow().w_fill().gap(8).items_center().children(|ui| {
                ui.text(t!("common.status")).font_semibold().text_sm();
                for row in &status.overview {
                    match row {
                        StatusRow::Badge { .. } => render_row(ui, row),
                        StatusRow::Metric { label, value } => {
                            ui.text(format_args!("{} · {value}", t!(*label))).text_sm();
                        }
                        _ => {}
                    }
                }
            });
            status.log_feature.and_then(|feature| {
                ui.button(t!("dashboard.view_log"))
                    .link()
                    .small()
                    .clicked()
                    .then_some(Action::ViewLog(feature))
            })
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
        if layout == Layout::Inline {
            for section in &status.sections {
                ui.collapsible(t!(section.title)).children(|ui| {
                    for row in &section.rows {
                        render_row(ui, row);
                    }
                });
            }
        }
        if status.can_relaunch_admin && ui.button(t!("admin_rights.relaunch")).outline().clicked() {
            return Some(Action::RelaunchAdmin);
        }
        action
    });
    if layout == Layout::Detailed {
        for section in status.sections {
            settings_section(ui, &t!(section.title), |ui| {
                settings_card(ui).gap(6).children(|ui| {
                    for row in &section.rows {
                        render_row(ui, row);
                    }
                });
            });
        }
    }
    action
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        action_log::{ActionLog, ActionLogResult},
        config::Settings,
    };
    use cpui::{
        accesskit::{Action as AccessibilityAction, ActionRequest, Role, TreeId},
        App, Context, Offscreen, Theme,
    };

    #[test]
    fn compact_status_card_shows_live_error_and_log_link() {
        struct Fixture {
            editor: SettingsEditor,
            runtime: RuntimeStatusSnapshot,
            action: Option<Action>,
        }

        impl App for Fixture {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                let action = ui.scroll().w_fill().h_fill().gap(8).children(|ui| {
                    view(
                        ui,
                        Page::IoPriority,
                        &self.editor,
                        &self.runtime,
                        &[],
                        Some(true),
                        Layout::Inline,
                    )
                });
                if action.is_some() {
                    self.action = action;
                }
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
            action: None,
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
        assert!(!contains("older apply failure"));
        let (link, _) = access
            .nodes
            .iter()
            .find(|(_, node)| {
                node.role() == Role::Button
                    && node.label() == Some(t!("dashboard.view_log").as_ref())
            })
            .expect("find the feature log button");
        assert!(context.accessibility_action(ActionRequest {
            action: AccessibilityAction::Click,
            target_tree: TreeId::ROOT,
            target_node: *link,
            data: None,
        }));
        context.frame(&mut surface, &mut fixture);
        assert!(matches!(
            fixture.action,
            Some(Action::ViewLog(ActionLogFeature::IoPriority))
        ));
    }
}
