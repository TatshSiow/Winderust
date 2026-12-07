use super::{design, scrolling::scrollable, widgets};
pub(super) use crate::application::feature_status::saved_rail_settings;
use crate::{
    application::feature_status::{self, StatusRow},
    automation::RuntimeStatusSnapshot,
    config::Settings,
    power::PowerPlan,
    ui::Page,
};
use iced::widget::{column, container, row, text};
use iced::{Element, Fill};
use rust_i18n::t;

#[derive(Debug, Clone)]
pub(super) enum Message {
    RelaunchAdmin,
}

pub(super) fn view(
    page: Page,
    settings: &Settings,
    runtime: &RuntimeStatusSnapshot,
    plans: &[PowerPlan],
    plugged_in: Option<bool>,
) -> Option<Element<'static, Message>> {
    let panel = feature_status::project(page, settings, runtime, plans, plugged_in)?;
    let mut body = column![].spacing(design::space::MEDIUM);
    for item in panel.overview {
        body = body.push(render_row(item));
    }
    for section in panel.sections {
        let rows = column(section.rows.into_iter().map(render_row)).spacing(design::space::CONTROL);
        let card = widgets::settings_card(rows);
        body = if let Some(title) = section.title {
            body.push(
                column![
                    widgets::heading(t!(title).to_string(), design::typography::SECONDARY),
                    card
                ]
                .spacing(design::space::SMALL),
            )
        } else {
            body.push(card)
        };
    }
    if panel.can_relaunch_admin {
        body = body.push(
            widgets::action_button(t!("admin_rights.relaunch").to_string())
                .on_press(Message::RelaunchAdmin),
        );
    }
    Some(
        scrollable(
            container(body.width(Fill))
                .width(Fill)
                .padding([0, design::space::MEDIUM as u16]),
        )
        .width(Fill)
        .height(Fill)
        .into(),
    )
}

fn render_row(item: StatusRow) -> Element<'static, Message> {
    match item {
        StatusRow::Badge { label, color } => {
            container(text(t!(label).into_owned()).size(design::typography::SECONDARY))
                .padding([4, 8])
                .style(move |theme| widgets::rule_status_chip(theme, color))
                .into()
        }
        StatusRow::Text(value) => text(value).wrapping(text::Wrapping::WordOrGlyph).into(),
        StatusRow::Muted(value) => text(value)
            .size(design::typography::CAPTION)
            .style(text::secondary)
            .wrapping(text::Wrapping::WordOrGlyph)
            .into(),
        StatusRow::Metric { label, value } => row![
            text(t!(label).into_owned())
                .width(iced::Length::FillPortion(2))
                .size(design::typography::CAPTION),
            text(value)
                .width(iced::Length::FillPortion(1))
                .align_x(iced::Right)
                .size(design::typography::SECONDARY)
        ]
        .spacing(design::space::SMALL)
        .width(Fill)
        .into(),
        StatusRow::Detail { label, value } => labelled_detail(label, value, false),
        StatusRow::Error { label, value } => labelled_detail(label, value, true),
        StatusRow::Pair { title, detail } => column![
            text(title)
                .size(design::typography::SECONDARY)
                .wrapping(text::Wrapping::WordOrGlyph),
            text(detail)
                .size(design::typography::CAPTION)
                .style(text::secondary)
                .wrapping(text::Wrapping::WordOrGlyph),
        ]
        .spacing(design::space::TIGHT)
        .width(Fill)
        .into(),
    }
}

fn labelled_detail(label: &str, value: String, error: bool) -> Element<'static, Message> {
    column![
        text(t!(label).into_owned()).size(design::typography::CAPTION),
        text(value)
            .size(design::typography::CAPTION)
            .style(if error { text::danger } else { text::default })
            .wrapping(text::Wrapping::WordOrGlyph)
    ]
    .spacing(design::space::TIGHT)
    .width(Fill)
    .into()
}
