use super::{assets, design, widgets};
pub(super) use crate::application::navigation::{workspace_sections, History};
use crate::config::Settings;
use crate::ui::Page;
use iced::{advanced::widget::Id, Element, Fill};
use rust_i18n::t;

pub(super) const PAGE_LIST_ID: &str = "navigation-page-list";
pub(super) const SIDE_PANEL_TOGGLE: &str = "side-panel-toggle";

#[derive(Debug, Clone)]
pub(super) enum Event {
    Select(Page),
    ToggleSidePanel,
}

pub(super) fn workspace_id(page: Page) -> Id {
    format!("navigation-workspace-{page:?}").into()
}

pub(super) fn page_id(page: Page) -> Id {
    format!("navigation-page-{page:?}").into()
}

pub(super) fn children(section: Page) -> Vec<Page> {
    section
        .child_pages()
        .unwrap_or_default()
        .iter()
        .copied()
        .filter(|page| *page != section)
        .collect()
}

pub(super) fn workspace_pages(show_advanced: bool) -> impl Iterator<Item = Page> {
    workspace_sections(show_advanced).map(|section| section.landing_page)
}

pub(super) fn has_children(page: Page) -> bool {
    page.child_pages()
        .is_some_and(|pages| pages.iter().any(|child| *child != page))
}

pub(super) fn top_bar(
    current: Page,
    settings: &Settings,
    side_panel: Option<bool>,
    width: f32,
) -> Element<'static, Event> {
    use iced::widget::{container, row, text, tooltip};

    let active = current.section_landing_page();
    let workspace_inset = if width < 960.0 {
        design::space::TIGHT
    } else {
        design::space::CONTROL
    } as u16;
    let mut workspaces = row![].spacing(design::space::TINY).align_y(iced::Center);
    for page in workspace_pages(settings.advanced.show_advanced_controls) {
        let label = text(page.label())
            .size(design::typography::SECONDARY)
            .wrapping(text::Wrapping::None);
        let mut entry = row![label]
            .spacing(design::space::TIGHT)
            .align_y(iced::Center);
        let count = settings
            .general
            .show_enabled_feature_counts
            .then(|| section_enabled_feature_count(settings, page))
            .flatten()
            .filter(|count| *count > 0);
        if let Some(count) = count {
            entry = entry.push(widgets::tooltip(
                container(text(count.to_string()).size(design::typography::BADGE))
                    .padding([2, 6])
                    .style(|theme| widgets::indicator_chip(theme, true)),
                text(t!("dashboard.enabled_features").into_owned()),
                tooltip::Position::Bottom,
            ));
        }
        workspaces = workspaces.push(
            widgets::button(container(entry).center_y(Fill))
                .height(design::BUTTON_HEIGHT)
                .padding([0, workspace_inset])
                .focus_id(workspace_id(page))
                .selected(active == page, widgets::selected)
                .on_press(Event::Select(page)),
        );
    }

    let panel_entry = row![
        glyph_with_opacity(
            "icons/panel-right-open.svg",
            if side_panel.is_some() { 1.0 } else { 0.45 },
        ),
        text(t!("nav.side_panel").into_owned())
            .size(design::typography::SECONDARY)
            .wrapping(text::Wrapping::None),
    ]
    .spacing(design::space::TIGHT)
    .align_y(iced::Center);
    let panel_button = widgets::button(container(panel_entry).center_y(Fill))
        .height(design::BUTTON_HEIGHT)
        .padding([0, design::space::CONTROL as u16])
        .focus_id(SIDE_PANEL_TOGGLE)
        .style(widgets::quiet)
        .selected(side_panel == Some(true), widgets::selected)
        .on_press_maybe(side_panel.map(|_| Event::ToggleSidePanel));
    let panel_button = widgets::tooltip(
        panel_button,
        text(
            t!(match side_panel {
                Some(true) => "nav.hide_side_panel",
                Some(false) => "nav.show_side_panel",
                None => "nav.side_panel",
            })
            .into_owned(),
        ),
        tooltip::Position::Bottom,
    );
    container(
        row![workspaces.width(Fill), panel_button]
            .height(Fill)
            .spacing(design::space::TIGHT)
            .align_y(iced::Center),
    )
    .padding([0, design::space::SMALL as u16])
    .width(Fill)
    .height(design::NAVIGATION_ROW_HEIGHT)
    .into()
}

pub(super) fn page_list(current: Page, settings: &Settings) -> Option<Element<'static, Event>> {
    use iced::widget::{column, container, row, text, Space};

    let section = current.section_landing_page();
    if !has_children(section) {
        return None;
    }

    let mut entries = column![].spacing(design::space::TINY).width(Fill);
    for page in std::iter::once(section).chain(children(section)) {
        let active = current == page;
        let mut entry = row![
            icon(page, active),
            text(page.label())
                .size(design::typography::SECONDARY)
                .wrapping(text::Wrapping::WordOrGlyph)
                .width(Fill),
        ]
        .spacing(design::space::SMALL)
        .align_y(iced::Center);

        if let Some(enabled) = feature_page_enabled(settings, page) {
            entry = entry.push(container(Space::new()).width(6).height(6).style(
                move |theme: &iced::Theme| container::Style {
                    background: enabled.then(|| theme.palette().success.into()),
                    border: iced::border::rounded(3),
                    ..Default::default()
                },
            ));
        }

        entries = entries.push(
            widgets::button(entry)
                .focus_id(page_id(page))
                .width(Fill)
                .padding(design::space::SMALL as u16)
                .selected(active, widgets::selected)
                .on_press(Event::Select(page)),
        );
    }

    let scroll = super::scrolling::navigation_scrollable(
        entries.padding([design::space::CONTROL as u16, 0]),
    )
    .id(PAGE_LIST_ID)
    .width(Fill)
    .height(Fill);
    Some(super::motion::wrap(
        scroll,
        false,
        super::motion::Effect::Content(section as u64),
    ))
}

pub(super) fn icon<'a, Message: 'a>(page: Page, selected: bool) -> Element<'a, Message> {
    assets::icon(icon_path(page), design::ICON_SIZE, move |theme| {
        if selected {
            super::widgets::accent_text(
                theme,
                Some(theme.palette().primary.scale_alpha(0.22).into()),
            )
        } else {
            super::widgets::muted_color(theme)
        }
    })
}

pub(super) fn glyph<'a, Message: 'a>(path: &'static str) -> Element<'a, Message> {
    glyph_with_opacity(path, 1.0)
}

pub(super) fn glyph_with_opacity<'a, Message: 'a>(
    path: &'static str,
    opacity: f32,
) -> Element<'a, Message> {
    assets::icon(path, design::ICON_SIZE, move |theme| {
        super::widgets::muted_color(theme).scale_alpha(opacity)
    })
}
pub(super) fn icon_path(page: Page) -> &'static str {
    match page {
        Page::Dashboard => "icons/house.svg",
        Page::PowerPlanControl => "icons/zap.svg",
        Page::Watchdog => "icons/shield.svg",
        Page::CpuControl => "icons/cpu.svg",
        Page::PriorityControl => "icons/circle-fading-arrow-up.svg",
        Page::SettingsHome => "icons/settings.svg",
        Page::AdvancedControls => "icons/cog.svg",
        Page::ByActivity => "icons/square-activity.svg",
        Page::ByCpuLoad => "icons/chart-column.svg",
        Page::AdaptiveProcessorPower => "icons/zap.svg",
        Page::AdvancedPowerPlanTuning => "icons/drill.svg",
        Page::ProcessPriority => "icons/panels-top-left.svg",
        Page::ThreadPriority => "icons/spline.svg",
        Page::DynamicPriorityBoost => "icons/trending-up-down.svg",
        Page::CpuLimiter => "icons/octagon-minus.svg",
        Page::CpuSetsSoft => "icons/life-buoy.svg",
        Page::AdaptiveEngine => "icons/brain-circuit.svg",
        Page::EfficiencyMode => "icons/leaf.svg",
        Page::AppSuspension => "icons/monitor-pause.svg",
        Page::SleepPrevention => "icons/coffee.svg",
        Page::KeepRunning => "icons/rotate-ccw.svg",
        Page::InstanceLimits => "icons/list.svg",
        Page::InstanceBalancing => "icons/scale.svg",
        Page::ByRunningApp => "icons/footprints.svg",
        Page::IoPriority => "icons/rotate-3d.svg",
        Page::GpuPriority => "icons/gpu.svg",
        Page::MemoryPriority => "icons/memory-stick.svg",
        Page::MemoryTrim => "icons/scissors.svg",
        Page::ResourceThresholds => "icons/square-activity.svg",
        Page::ProcessorAffinityHard => "icons/monitor-x.svg",
        Page::ByFocus => "icons/bring-to-front.svg",
        Page::ByTime => "icons/calendar-days.svg",
        Page::ActionLog => "icons/square-menu.svg",
        Page::WinderustBehaviour => "icons/settings.svg",
        Page::LanguageAndAppearance => "icons/palette.svg",
        Page::ExperimentalFeatures => "icons/flask-conical.svg",
        Page::TimerResolution => "icons/hourglass.svg",
        Page::Win32PrioritySeparation => "icons/wrench.svg",
        Page::About => "icons/info.svg",
    }
}
pub(super) use crate::application::navigation::{
    feature_page_enabled, feature_toggle, section_enabled_feature_count,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::navigation::search_pages;

    #[test]
    fn process_list_search_finds_dashboard() {
        assert_eq!(
            search_pages("process list", false).first(),
            Some(&Page::Dashboard)
        );
    }

    #[test]
    fn watchdog_pages_are_discoverable_with_advanced_controls_hidden() {
        assert_eq!(
            workspace_pages(false).take(3).collect::<Vec<_>>(),
            [Page::Dashboard, Page::Watchdog, Page::PowerPlanControl],
        );
        assert_eq!(
            search_pages("watchdog", false),
            [
                Page::Watchdog,
                Page::ResourceThresholds,
                Page::MemoryTrim,
                Page::KeepRunning,
                Page::SleepPrevention,
                Page::InstanceLimits,
                Page::AppSuspension,
            ]
        );
        assert!(feature_toggle(Page::Watchdog).is_none());
        assert!(search_pages("memory trim", false).contains(&Page::MemoryTrim));
    }

    #[test]
    fn feature_toggle_fields_match_navigation_indicators() {
        for page in Page::sections().iter().flat_map(|section| section.pages) {
            let mut settings = Settings::default();
            match feature_toggle(*page) {
                Some(field) => {
                    for enabled in [true, false] {
                        *field(&mut settings) = enabled;
                        assert_eq!(feature_page_enabled(&settings, *page), Some(enabled));
                    }
                }
                None => assert_eq!(feature_page_enabled(&settings, *page), None),
            }
        }
    }

    #[test]
    fn page_history_supports_back_forward_and_new_branches() {
        let mut history = History::default();
        assert_eq!(history.travel(false, |_| true), None);
        history.visit(Page::Watchdog);
        history.visit(Page::ActionLog);
        assert_eq!(history.travel(false, |_| true), Some(Page::Watchdog));
        history.visit(Page::Watchdog);
        assert_eq!(history.travel(true, |_| true), Some(Page::ActionLog));
        assert_eq!(history.travel(true, |_| true), None);
        assert_eq!(history.travel(false, |_| true), Some(Page::Watchdog));
        history.visit(Page::About);
        assert_eq!(history.travel(true, |_| true), None);
        assert_eq!(history.travel(false, |_| true), Some(Page::Watchdog));
        assert_eq!(history.travel(false, |_| true), Some(Page::Dashboard));
    }

    #[test]
    fn page_list_is_only_present_for_workspaces_with_children() {
        let settings = Settings::default();
        for section in Page::sections() {
            for page in std::iter::once(section.landing_page).chain(section.pages.iter().copied()) {
                assert_eq!(
                    page_list(page, &settings).is_some(),
                    section.pages != [section.landing_page],
                    "{page:?}",
                );
            }
        }
    }

    #[test]
    fn advanced_workspace_is_optional_and_utilities_keep_their_order() {
        let standard: Vec<_> = workspace_pages(false).collect();
        let extended: Vec<_> = workspace_pages(true).collect();
        assert_eq!(
            &standard[standard.len() - 3..],
            &[Page::ActionLog, Page::SettingsHome, Page::About],
        );
        assert_eq!(extended[standard.len() - 3], Page::AdvancedControls);
        assert_eq!(
            extended
                .into_iter()
                .filter(|page| *page != Page::AdvancedControls)
                .collect::<Vec<_>>(),
            standard,
        );
    }

    #[test]
    fn every_page_has_a_bundled_icon_and_sidebar_counts_follow_feature_settings() {
        for section in Page::sections() {
            assert!(assets::has_icon(icon_path(section.landing_page)));
            for page in section.pages {
                assert!(assets::has_icon(icon_path(*page)));
            }
        }
        let mut settings = Settings::default();
        assert_eq!(
            &Page::PriorityControl.child_pages().unwrap()[..2],
            &[Page::ProcessPriority, Page::EfficiencyMode]
        );
        for page in [
            Page::ProcessPriority,
            Page::EfficiencyMode,
            Page::ThreadPriority,
            Page::DynamicPriorityBoost,
            Page::IoPriority,
            Page::GpuPriority,
            Page::MemoryPriority,
        ] {
            assert_eq!(feature_page_enabled(&settings, page), Some(false));
        }
        settings.process_priority.enabled = true;
        assert_eq!(
            section_enabled_feature_count(&settings, Page::PriorityControl),
            Some(1)
        );
        settings.efficiency_mode.enabled = true;
        assert_eq!(
            section_enabled_feature_count(&settings, Page::PriorityControl),
            Some(2)
        );
        let watchdog_count = section_enabled_feature_count(&settings, Page::Watchdog).unwrap();
        settings.memory_trim.enabled = true;
        assert_eq!(
            section_enabled_feature_count(&settings, Page::Watchdog),
            Some(watchdog_count + 1)
        );
        settings.adaptive_engine.enabled = false;
        let cpu_count = section_enabled_feature_count(&settings, Page::CpuControl).unwrap();
        settings.adaptive_engine.enabled = true;
        assert_eq!(
            Page::CpuControl.child_pages().unwrap().first(),
            Some(&Page::AdaptiveEngine)
        );
        assert_eq!(
            section_enabled_feature_count(&settings, Page::CpuControl),
            Some(cpu_count + 1)
        );
        assert!(search_pages("adaptive engine", false).contains(&Page::AdaptiveEngine));
        assert!(search_pages("efficiency mode", false).contains(&Page::EfficiencyMode));
        assert!(search_pages("suspension", false).contains(&Page::AppSuspension));
        assert!(!search_pages("timer resolution", false).contains(&Page::TimerResolution));
        assert!(search_pages("timer resolution", true).contains(&Page::TimerResolution));
    }
}
