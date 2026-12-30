//! CPUI composition root for the interactive Windows application.

use super::colors::{contrast_ratio, relative_luminance};
use super::widgets::{
    power_profile_control, reveal_progress_with_exit, selection_surface, TabLayout, CARD_RADIUS,
};
use super::{
    action_log, adaptive_processor_power, advanced_controls, advanced_power_plan, cpu_pages,
    dashboard, feature_status,
    icons::{page_icon, APP_LOGO},
    interrupt_timing, lifecycle, notifications, power_pages, priority_pages, process_list,
    rule_picker, search, settings_pages, watchdog,
};
use super::{ReadRequest, ReaderState, Reading};
use crate::application::interrupt_timing::StartCapture;
use crate::application::navigation::{
    feature_page_enabled, feature_toggle, section_enabled_feature_count, workspace_sections,
    workspace_shortcut_defaults, History, Page,
};
use crate::application::settings::SettingsResult;
use crate::application::SettingsEditor;
use crate::application::{
    feature_status::power_plan::PowerProfileStatus,
    workspace::{Session, WorkspaceStatus},
};
use crate::backend::tray::{FeatureScope, MenuAction};
use crate::config::{AppThemeMode, KeyboardShortcut, PowerSourceProfile, Settings, ShortcutAction};
use cpui::accesskit::Role;
use cpui::{
    App, AppControl, Appearance, Color, CursorIcon, FileDialog, FileDialogOutcome, Font, IconName,
    Key, KeyCode, Mods, Motion, Options, Response, Shortcut, Sizing, Tone, Ui, Window,
};
use rust_i18n::t;
use std::io;
#[cfg(test)]
use std::sync::Arc;

mod exit;
use exit::{ExitAction, Shutdown, EXIT_DIALOG};

const SETTINGS_IMPORT: &str = "workspace-settings-import";
const SETTINGS_EXPORT: &str = "workspace-settings-export";
const LOG_EXPORT: &str = "workspace-action-log-export";
const PAGE_LIST_WIDTH: i32 = 232;
const FEATURE_DOT_SIZE: i32 = 6;
const FEATURE_DOT_INSET: f32 = 9.0;
const WORKSPACE_TABS_MIN_WIDTH: f32 = 1100.0;
const TITLE_SEARCH_MAX_WIDTH: f32 = 420.0;
const TITLE_SIDE_SPACE: f32 = 148.0;
const TITLE_LOGO_SPACE: f32 = 38.0;
const TITLE_NAME_GAP: f32 = 16.0;
const SEARCH_CAPTION_GAP: f32 = 16.0;
const UPDATE_BADGE_GAP: f32 = 8.0;
const DESTINATION_CARD_HEIGHT: i32 = 72;
const PAGE_HEADER_HEIGHT: i32 = 48;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum PowerPlanTab {
    #[default]
    Setup,
    Automation,
    Advanced,
}

fn report_restore_listener(listener: io::Result<()>, startup_warnings: &mut Vec<String>) {
    if let Err(error) = listener {
        let warning = t!("status.restore_listener_failed", error = error).into_owned();
        crate::application::diagnostics::error("ui.restore_listener.start_failed", &warning);
        startup_warnings.push(warning);
    }
}

pub(crate) struct AdvancedEditors {
    controls: advanced_controls::Editor,
    power_plan: advanced_power_plan::Editor,
}

impl AdvancedEditors {
    pub(crate) fn new(
        priority: crate::application::Win32PrioritySeparationService,
        tuning: crate::application::AdvancedPowerPlanTuningService,
        report_unregister_error: fn(u32),
    ) -> Self {
        Self {
            controls: advanced_controls::Editor::new(priority),
            power_plan: advanced_power_plan::Editor::new(report_unregister_error, tuning),
        }
    }

    #[cfg(test)]
    fn for_test() -> Self {
        Self::new(Default::default(), Default::default(), |_| {})
    }
}

pub(crate) fn run_workspace(
    settings: SettingsEditor,
    mut startup_warnings: Vec<String>,
    session: Session,
    start_restore_listener: impl FnOnce() -> io::Result<()>,

    advanced: AdvancedEditors,
    start_capture: StartCapture,
) -> Result<(), cpui::Error> {
    let general = &settings.persisted().general;
    rust_i18n::set_locale(general.language.locale());
    let options = window_options(&settings).visible(!general.start_minimized);
    report_restore_listener(start_restore_listener(), &mut startup_warnings);
    cpui::run(
        options,
        Workspace::new(settings, session, startup_warnings, advanced, start_capture),
    )
}

pub(super) fn window_options(settings: &SettingsEditor) -> Options {
    let general = &settings.global().general;
    Options::new(t!("app.name", locale = general.language.locale()).as_ref())
        .size(1120, 760)
        .min_size(560, 470)
        .decorations(false)
        .locale(super::locale(general.language))
        .appearance(appearance(general.theme_mode))
}

impl Workspace {
    fn new(
        settings: SettingsEditor,
        session: Session,
        warnings: Vec<String>,

        advanced: AdvancedEditors,
        start_capture: StartCapture,
    ) -> Self {
        let request_end = session.session_end_callback();
        Self {
            settings,
            session,
            pending_toasts: warnings
                .into_iter()
                .map(|warning| (Tone::Warning, warning))
                .collect(),
            shortcut_toast: None,
            shutdown: None,
            lifecycle: lifecycle::Lifecycle::new(request_end),
            reader: ReaderState::Parked,
            metrics_reader: ReaderState::Parked,
            dashboard: dashboard::Dashboard::default(),
            processes: process_list::LiveList::default(),
            settings_pages: settings_pages::Editor::default(),
            watchdog: watchdog::Editor::default(),
            action_log: action_log::Editor::default(),
            advanced_controls: advanced.controls,
            advanced_power_plan: advanced.power_plan,
            adaptive_processor_power: adaptive_processor_power::Editor::default(),
            cpu: cpu_pages::Editor::default(),
            interrupt_timing: interrupt_timing::Editor::new(start_capture),
            power_pages: power_pages::Editor::default(),
            priority: priority_pages::Editor::default(),
            status: WorkspaceStatus::default(),
            auto_exclusion_generation: 0,
            auto_exclusion_waker_installed: false,
            auto_exclusion_error: None,
            page: Page::Dashboard,
            power_plan_tab: PowerPlanTab::Setup,
            request_exit: false,
            exit_after_tuning_review: false,
            log_export: None,
            settings_dialog: None,
            search: search::Editor::default(),
            history: History::default(),
        }
    }
}

struct Workspace {
    settings: SettingsEditor,
    session: Session,
    pending_toasts: Vec<(Tone, String)>,
    shortcut_toast: Option<(Tone, String)>,

    shutdown: Option<Shutdown>,
    lifecycle: lifecycle::Lifecycle,
    reader: ReaderState,
    metrics_reader: ReaderState,
    dashboard: dashboard::Dashboard,
    processes: process_list::LiveList,
    settings_pages: settings_pages::Editor,
    watchdog: watchdog::Editor,
    action_log: action_log::Editor,
    advanced_controls: advanced_controls::Editor,
    advanced_power_plan: advanced_power_plan::Editor,
    adaptive_processor_power: adaptive_processor_power::Editor,
    cpu: cpu_pages::Editor,
    interrupt_timing: interrupt_timing::Editor,
    power_pages: power_pages::Editor,
    priority: priority_pages::Editor,
    status: WorkspaceStatus,
    auto_exclusion_generation: u64,
    auto_exclusion_waker_installed: bool,
    auto_exclusion_error: Option<String>,
    page: Page,
    power_plan_tab: PowerPlanTab,
    request_exit: bool,
    exit_after_tuning_review: bool,
    log_export: Option<String>,
    settings_dialog: Option<&'static str>,
    search: search::Editor,
    history: History,
}

impl App for Workspace {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        if self.render_shutdown(ui) {
            return;
        }
        let window_events = self.refresh(ui);
        self.settings_pages.update(ui, &mut self.settings);
        self.power_pages.update(ui, &self.status.power.plan);
        self.interrupt_timing.poll(ui);
        self.watchdog.poll_actions(ui);
        self.processes.poll_action(ui);
        self.handle_shortcuts(ui, window_events.repeated_key_press);
        self.file_results(ui);
        self.workspace(ui);
        self.settings_notice(ui);
        self.exit_dialog(ui);
        self.tuning_review(ui);
        self.show_pending_toasts(ui);
        self.finish_frame(ui);
        if self.page == Page::Dashboard
            || self.power_pages.switch_pending()
            || self.lifecycle.tray_registration_pending()
        {
            if let ReaderState::Active(reader) = &self.reader {
                reader.expedite_status();
            }
        }
    }

    fn update(&mut self, app: &mut AppControl<'_>) {
        if self.session.session_ending() {
            app.quit();
            return;
        }
        if self.shutdown.is_some() {
            return;
        }
        if !self.auto_exclusion_waker_installed {
            let waker = app.waker();
            self.session.watch_exclusions(move || waker.wake());
            self.auto_exclusion_waker_installed = true;
        }
        self.settings_pages
            .startup_update_check(app.waker(), &self.settings);
        let events = self.lifecycle.update(app, &self.settings);
        if events.parked {
            self.park_readings();
            if self.lifecycle.view_released() {
                self.settings_pages.invalidate_appearance();
                self.processes.dismiss_context_menu();
            }
        }
        self.request_exit |= events.exit;
        if let Some(error) = events.error {
            self.pending_toasts.push((Tone::Danger, error));
        }
        for action in events.menu_actions {
            self.tray_action(action);
        }
        self.handle_system_wide_shortcuts(events.shortcut_actions);
        self.apply_auto_exclusions();
    }

    fn close_requested(&mut self, _window: Window) -> bool {
        if self.shutdown.is_some() {
            return false;
        }
        if self.settings.global().general.hide_to_tray && self.lifecycle.request_hide() {
            return false;
        }
        self.request_exit = true;
        crate::backend::tray::request_restore();
        false
    }
}

impl Workspace {
    fn finish_frame(&mut self, ui: &Ui<'_>) {
        // Rule filters, sort order, editor scroll positions and undo history live in CPUI.
        // Only the Dashboard can be rebuilt from the workspace and a fresh process sample.
        let retain = self.page != Page::Dashboard
            || self.settings_dialog.is_some()
            || self.log_export.is_some()
            || !self.navigation_available(ui);
        self.lifecycle.finish_frame(ui, retain);
    }

    fn workspace(&mut self, ui: &mut Ui<'_>) {
        if !self.navigation_available(ui) {
            // A dialog can raise the toast stack above its footer during layout.
            notifications::position(ui, Some(0.0), false);
        }
        let title_height = ui.theme().control_height_lg;
        let window_width = ui.window_size().0;
        let side_space = TITLE_SIDE_SPACE.max(3.0 * title_height + SEARCH_CAPTION_GAP);
        let panel_width = (window_width - 2.0 * side_space).clamp(0.0, TITLE_SEARCH_MAX_WIDTH);
        let update = self
            .settings_pages
            .available_update()
            .is_some()
            .then(|| t!("about.update_available"));
        let (search_left, search_width) = if let Some(label) = &update {
            let font_size = ui.theme().font_size_sm;
            let font = Font::ui(font_size);
            let measure = |label: &str| ui.font_system().measure(font, label).ceil();
            // Match CPUI's small outline button padding, icon gap, and border.
            let badge_width =
                measure(label) + 3.25 * update_badge_theme(ui).spacing + font_size + 4.0;
            let right_edge = window_width
                - 3.0 * title_height
                - UPDATE_BADGE_GAP
                - badge_width
                - SEARCH_CAPTION_GAP;
            let brand_width = TITLE_LOGO_SPACE + TITLE_NAME_GAP + measure(&t!("app.name"));
            let left_inset = if right_edge - brand_width >= 96.0 {
                brand_width
            } else {
                TITLE_LOGO_SPACE
            };
            let width = (right_edge - left_inset).clamp(0.0, panel_width);
            (
                ((window_width - width) / 2.0).min(right_edge - width),
                width,
            )
        } else {
            ((window_width - panel_width) / 2.0, panel_width)
        };
        let (input, search_reveal) = ui.column().fill().children(|ui| {
            let input = self.title_bar(
                ui,
                title_height,
                search_left,
                search_width,
                update.as_deref(),
            );
            let reveal = ui.stack().fill().children(|ui| {
                self.workspace_body(ui, title_height);
                self.search.backdrop(ui)
            });
            (input, reveal)
        });
        let results_width =
            panel_width.max((12.0 * ui.theme().font_size).min(TITLE_SEARCH_MAX_WIDTH));
        let results_left = search_left.min(window_width - results_width - 16.0);
        if let Some(page) = self.search.panel(
            ui,
            &input,
            (results_left, results_width),
            title_height,
            search_reveal,
            self.settings.global().advanced.show_advanced_controls,
        ) {
            self.navigate(page);
        }
    }

    fn title_bar(
        &mut self,
        ui: &mut Ui<'_>,
        height: f32,
        search_left: f32,
        search_width: f32,
        update: Option<&str>,
    ) -> Response {
        let search_available = self.title_search_available(ui);
        let right_width = ui.window_size().0 - search_left - search_width;
        let show_name = search_left > TITLE_LOGO_SPACE;
        let ((input, field, close), title) = ui
            .row()
            .w_fill()
            .h(height)
            .items_center()
            .bg_surface()
            .drag_window()
            .children_with_response(|ui| {
                ui.row()
                    .w(search_left)
                    .pl(12)
                    .when(show_name, |row| row.pr(TITLE_NAME_GAP))
                    .gap(8)
                    .items_center()
                    .children(|ui| {
                        if let Some(logo) = APP_LOGO.as_ref() {
                            ui.image(logo).size(18, 18);
                        }
                        if show_name {
                            ui.text(t!("app.name")).text_sm().w_fill().truncate();
                        }
                    });
                let (input, field) = self.search.field(ui, search_width, search_available);
                let close = ui
                    .row()
                    .w(right_width)
                    .pl(SEARCH_CAPTION_GAP)
                    .justify_end()
                    .items_center()
                    .children(|ui| {
                        if let Some(label) = update {
                            let open_about = ui.row().pr(UPDATE_BADGE_GAP).children(|ui| {
                                ui.with_theme(update_badge_theme(ui), |ui| {
                                    ui.button(label)
                                        .icon(IconName::Download)
                                        .outline()
                                        .small()
                                        .disabled(!search_available)
                                        .clicked()
                                })
                            });
                            if open_about {
                                self.search.close(ui);
                                self.navigate(Page::About);
                            }
                        }
                        self.caption_controls(ui, search_available)
                    });
                (input, field, close)
            });
        lifecycle::keep_widget_state(ui, &input, input.changed());
        // A title-bar press normally dismisses Search before Close fires on release.
        let tray_close = close.hovered() && self.settings.global().general.hide_to_tray;
        if self.search.is_open()
            && ui.input().pressed
            && title.hovered()
            && !field.hovered()
            && !tray_close
        {
            self.search.close(ui);
        }
        input
    }

    fn caption_controls(&mut self, ui: &mut Ui<'_>, native_hit_test: bool) -> Response {
        let maximized = ui.window_maximized();
        let control = |ui: &mut Ui<'_>, key, icon, maximize_button| {
            let label = t!(key);
            ui.button(&label)
                .ghost()
                .large()
                .icon(icon)
                .icon_only()
                .tooltip(&label)
                .when(maximize_button, |button| button.maximize_button())
                .response()
        };
        let minimize = control(ui, "window.minimize", IconName::Minus, false);
        let maximize = control(
            ui,
            if maximized {
                "window.restore"
            } else {
                "window.maximize"
            },
            if maximized {
                IconName::Copy
            } else {
                IconName::Expand
            },
            native_hit_test,
        );
        let close = if self.settings_pages.contrast_theme_active {
            control(ui, "common.close", IconName::Close, false)
        } else {
            close_caption_button(ui, &t!("common.close"))
        };
        if minimize.clicked() {
            ui.minimize_window();
        } else if maximize.clicked() {
            ui.set_window_maximized(!maximized);
        } else if close.clicked() {
            ui.request_close();
        }
        close
    }

    fn workspace_body(&mut self, ui: &mut Ui<'_>, navbar_height: f32) {
        let gap = if self.page == Page::Dashboard { 8 } else { 12 };
        ui.column()
            .w_fill()
            .h_fill()
            .px(16)
            .pb(16)
            .gap(gap)
            .disabled(self.search.is_open())
            .children(|ui| {
                ui.row()
                    .w_fill()
                    .h(navbar_height)
                    .gap(8)
                    .items_center()
                    .children(|ui| self.navigation(ui));
                if !self.page_list_visible(ui) {
                    self.compact_section_links(ui);
                }
                let page_list = self.page_list_visible(ui);
                let editor_width = ui.window_size().0
                    - 32.0
                    - if page_list {
                        PAGE_LIST_WIDTH as f32 + 16.0
                    } else {
                        0.0
                    };
                ui.row().w_fill().h_fill().gap(16).children(|ui| {
                    if page_list {
                        self.section_links(ui);
                    }
                    ui.column().w_fill().h_fill().items_center().children(|ui| {
                        ui.column()
                            .w_fill()
                            .max_w(1440)
                            .h_fill()
                            .gap(gap)
                            .children(|ui| {
                                if self.page != Page::Dashboard {
                                    self.page_header(ui, editor_width < 720.0);
                                }
                                let tuning_profile = (self.page == Page::AdvancedPowerPlanTuning
                                    && !self.advanced_power_plan.presets_selected())
                                .then_some(self.advanced_power_plan.profile as u8);
                                ui.key((self.page, tuning_profile), |ui| self.content(ui));
                            });
                    });
                });
            });
        self.adaptive_processor_power
            .dialogs(ui, &mut self.settings);
        self.advanced_power_plan
            .preset_dialog(ui, &mut self.settings);
    }

    fn refresh(&mut self, ui: &mut Ui<'_>) -> lifecycle::WindowEvents {
        if let Some(error) = self.lifecycle.attach_window(ui) {
            self.pending_toasts.push((Tone::Danger, error));
        }
        let window_events = lifecycle::take_window_events();
        if window_events.appearance_changed {
            self.settings_pages.invalidate_appearance();
        }
        if self.navigation_available(ui) {
            if ui.back_pressed() {
                self.navigate_history(false);
            } else if ui.forward_pressed() {
                self.navigate_history(true);
            }
            if window_events.context_menu_key && self.page == Page::Dashboard {
                self.processes.request_context_menu();
            }
        }

        self.apply_auto_exclusions();
        if crate::application::diagnostics::take_write_warning() {
            notifications::warning(ui, t!("status.diagnostic_log_unavailable"));
        }
        if let Some(snapshot) = self.session.status_since(self.status.generation) {
            self.record_runtime_status(snapshot);
        }
        let request = if self.page == Page::Dashboard {
            if let Some(Reading::Metrics(sample)) =
                self.metrics_reader.refresh(ui, ReadRequest::Metrics, None)
            {
                self.dashboard.record(sample);
            }
            ReadRequest::Dashboard {
                gpu_usage: self.settings.global().process_list.gpu_usage_visible(),
                gpu_memory: self.settings.global().process_list.gpu_memory_visible(),
                priorities: self.settings.priority_request().clone(),
            }
        } else {
            self.metrics_reader.park();
            ReadRequest::Status {
                generation: self.status.generation,
            }
        };
        match self.reader.refresh(ui, request, Some(&self.session)) {
            Some(Reading::Dashboard(processes)) => self.processes.record(processes),
            Some(Reading::DashboardRows(snapshot)) => self.processes.record(Ok(snapshot)),
            Some(Reading::DashboardGpuMemory(memory)) => {
                self.processes.record_initial_gpu_memory(memory);
            }
            _ => {}
        }
        window_events
    }

    fn apply_auto_exclusions(&mut self) {
        if let Some(result) = self
            .session
            .apply_exclusions(&mut self.settings, &mut self.auto_exclusion_generation)
        {
            match result {
                Ok(changed) => {
                    self.auto_exclusion_error = None;
                    if changed {
                        self.publish_settings();
                    }
                }
                Err(error) => {
                    let error = error.to_string();
                    if self.auto_exclusion_error.as_ref() != Some(&error) {
                        self.pending_toasts.push((Tone::Danger, error.clone()));
                        self.auto_exclusion_error = Some(error);
                    }
                }
            }
        }
    }

    fn park_readings(&mut self) {
        self.reader.park();
        self.metrics_reader.park();
        self.processes.clear_snapshot(self.page == Page::Dashboard);
        self.power_pages.invalidate_catalog();
    }

    fn record_runtime_status(&mut self, snapshot: WorkspaceStatus) {
        if snapshot.appearance_change_generation != self.status.appearance_change_generation {
            self.settings_pages.invalidate_appearance();
        }
        if snapshot.worker_error != self.status.worker_error {
            if let Some(error) = &snapshot.worker_error {
                self.pending_toasts.push((Tone::Danger, error.clone()));
            }
        }
        let power_error = &snapshot.power.plan.adaptive_processor_power_error;
        if power_error != &self.status.power.plan.adaptive_processor_power_error {
            if let Some(error) = power_error {
                use crate::application::feature_status::power_plan::adaptive_error_message;

                self.pending_toasts.push((
                    Tone::Danger,
                    format!(
                        "{}\n{}",
                        Page::AdaptiveProcessorPower.label(),
                        adaptive_error_message(error)
                    ),
                ));
            }
        }
        self.status = snapshot;
    }

    fn navigation(&mut self, ui: &mut Ui<'_>) {
        let settings = self.settings.global();
        let advanced = settings.advanced.show_advanced_controls;
        let sections: Vec<_> = workspace_sections(advanced)
            .map(|section| section.landing_page)
            .map(|page| {
                let label = page.label();
                let count = settings
                    .general
                    .show_enabled_feature_counts
                    .then(|| section_enabled_feature_count(settings, page))
                    .flatten()
                    .filter(|count| *count > 0);
                // CPUI tabs and selects both use text labels, so the badge travels with the label.
                let label = if let Some(count) = count {
                    const COUNT_BADGES: [char; 10] =
                        ['❶', '❷', '❸', '❹', '❺', '❻', '❼', '❽', '❾', '❿'];
                    match COUNT_BADGES.get(count - 1) {
                        Some(badge) => format!("{label}\u{2002}{badge}"),
                        None => format!("{label} · {count}"),
                    }
                } else {
                    label
                };
                (page, label)
            })
            .collect();
        let mut section = self.page.section_landing_page();
        if section == Page::AdvancedControls && !advanced {
            self.navigate(Page::Dashboard);
            section = Page::Dashboard;
        }
        let layout = TabLayout::new(
            ui.window_size().0 < WORKSPACE_TABS_MIN_WIDTH,
            self.search.is_open(),
        );
        let navigation = if layout == TabLayout::Compact {
            ui.select(&mut section, &sections)
                .w_fill()
                .aria_label(t!("nav.workspace"))
                .response()
        } else {
            let mut theme = ui.theme();
            if !self.settings_pages.contrast_theme_active {
                // CPUI shares the active label and underline color for line tabs.
                theme.foreground = theme.foreground.mix(theme.accent, 0.75);
            }
            ui.with_theme(theme, |ui| {
                layout.show_tabs(ui, &mut section, &sections, true)
            })
        };
        let scrolled =
            navigation.hovered() && (ui.input().scroll != 0.0 || ui.input().scroll_x != 0.0);
        lifecycle::keep_widget_state(ui, &navigation, scrolled);
        if section != self.page.section_landing_page() {
            self.navigate(section);
        }
    }

    fn page_list_visible(&self, ui: &Ui<'_>) -> bool {
        self.page
            .section_landing_page()
            .child_pages()
            .is_some_and(|pages| pages.len() > 1)
            && ui.window_size().0 >= 820.0
    }

    fn section_links(&mut self, ui: &mut Ui<'_>) {
        let section = self.page.section_landing_page();
        let Some(pages) = section.child_pages().filter(|pages| pages.len() > 1) else {
            return;
        };
        ui.scroll()
            .w(PAGE_LIST_WIDTH)
            .h_fill()
            .gap(4)
            .children(|ui| {
                let mut selected = self.page;
                let theme = ui.theme();
                let large_text = theme.text_scale > 1.0;
                let mut selected_theme = theme;
                selected_theme.muted = selection_surface(theme);
                let indicator = if self.settings_pages.contrast_theme_active {
                    theme.foreground
                } else {
                    let accent = relative_luminance(theme.accent);
                    let backgrounds = [theme.background, theme.muted, selected_theme.muted];
                    if backgrounds
                        .map(relative_luminance)
                        .into_iter()
                        .all(|background| contrast_ratio(accent, background) >= 3.05)
                    {
                        theme.accent
                    } else {
                        theme.ring.alpha(1.0)
                    }
                };
                for page in std::iter::once(section).chain(pages.iter().copied()) {
                    let label = page.label();
                    let enabled = feature_page_enabled(self.settings.global(), page) == Some(true);
                    let row_theme = if selected == page {
                        selected_theme
                    } else {
                        theme
                    };
                    ui.stack().w_fill().children(|ui| {
                        ui.with_theme(row_theme, |ui| {
                            ui.sidebar_item(&mut selected, page, &label)
                                .icon(page_icon(page))
                                .when(large_text, |item| item.tooltip(&label))
                                .when(enabled, |item| {
                                    // Reserve CPUI's badge slot so long page names clear the dot.
                                    item.badge("\u{2002}")
                                        .aria_description(t!("common.enabled"))
                                });
                        });
                        if enabled {
                            ui.row()
                                .size(FEATURE_DOT_SIZE, FEATURE_DOT_SIZE)
                                .rounded(FEATURE_DOT_SIZE / 2)
                                .bg(indicator)
                                .self_center()
                                .justify_self_end()
                                .offset(-FEATURE_DOT_INSET, 0)
                                .children(|_| {});
                        }
                    });
                }
                self.navigate(selected);
            });
    }

    fn compact_section_links(&mut self, ui: &mut Ui<'_>) {
        let section = self.page.section_landing_page();
        let Some(pages) = section.child_pages().filter(|pages| pages.len() > 1) else {
            return;
        };
        let destinations: Vec<_> = std::iter::once(section)
            .chain(pages.iter().copied())
            .map(|page| (page, page.label()))
            .collect();
        let mut page = self.page;
        ui.select(&mut page, &destinations)
            .w_fill()
            .aria_label(t!("nav.feature_page"));
        self.navigate(page);
    }

    fn page_header(&mut self, ui: &mut Ui<'_>, compact: bool) {
        let layout = TabLayout::new(compact, self.search.is_open());
        ui.row()
            .w_fill()
            .h(PAGE_HEADER_HEIGHT)
            .gap(8)
            .items_center()
            .children(|ui| {
                let label = self.page.label();
                let may_clip = compact || ui.theme().text_scale > 1.0;
                ui.text(&label)
                    .text_size(18)
                    .font_semibold()
                    .aria_role(Role::Heading)
                    .aria_label(&label)
                    .w_fill()
                    .truncate()
                    .when(may_clip, |title| title.tooltip(&label));
                match self.page.section_landing_page() {
                    Page::Watchdog if self.page != Page::Watchdog => {
                        self.watchdog.tabs(ui, self.page, layout)
                    }
                    Page::CpuControl if self.page != Page::CpuControl => {
                        self.cpu.tabs(ui, self.page, layout)
                    }
                    Page::PriorityControl if self.page != Page::PriorityControl => {
                        self.priority.tabs(ui, self.page, layout)
                    }
                    _ => match self.page {
                        Page::AdaptiveProcessorPower => {
                            self.adaptive_processor_power.tabs(ui, layout)
                        }
                        Page::AdvancedPowerPlanTuning => self.advanced_power_plan.tabs(ui, layout),
                        Page::KeyboardShortcuts => self.settings_pages.shortcut_tabs(ui, layout),
                        Page::PowerPlanControl => {
                            let invalid = self.power_pages.invalid_setup();
                            super::widgets::editor_tabs_with_errors(
                                ui,
                                &mut self.power_plan_tab,
                                &[
                                    (PowerPlanTab::Setup, t!("common.setup")),
                                    (
                                        PowerPlanTab::Automation,
                                        t!("power_plan_control.automation"),
                                    ),
                                    (PowerPlanTab::Advanced, t!("settings.advanced")),
                                ],
                                layout,
                                |tab| *tab == PowerPlanTab::Setup && invalid,
                            )
                        }
                        _ => {}
                    },
                }
                self.profile_selector(ui, compact);
            });
    }

    fn profile_selector(&mut self, ui: &mut Ui<'_>, compact: bool) {
        if self.page == Page::AdvancedPowerPlanTuning {
            let invalid = self.advanced_power_plan.invalid_profiles();
            power_profile_control(
                ui,
                &mut self.advanced_power_plan.profile,
                compact,
                invalid,
                PowerProfileStatus::read(),
            );
            return;
        }
        if !self.page.supports_power_source_profiles() {
            return;
        }
        let disabled = match self.page {
            Page::AdaptiveEngine => self.cpu.tab(self.page) == cpu_pages::Tab::Status,
            Page::CpuSetsSoft | Page::ProcessorAffinityHard => {
                self.cpu.tab(self.page) == cpu_pages::Tab::Presets
            }
            _ => self.priority.at_launch(self.page),
        };
        let mut profile = self.settings.selected_power_source();
        let invalid = match self.page {
            Page::ByActivity => self.power_pages.invalid_activity_profiles(),
            _ => self.cpu.invalid_profiles(self.page),
        };
        ui.row().disabled(disabled).children(|ui| {
            power_profile_control(
                ui,
                &mut profile,
                compact,
                invalid,
                PowerProfileStatus::read(),
            );
        });
        if !disabled {
            self.settings.select_power_source(profile);
        }
    }

    fn content(&mut self, ui: &mut Ui<'_>) {
        match self.page {
            Page::Dashboard => {
                self.dashboard
                    .view(ui, self.settings_pages.contrast_theme_active);
                let plan = self
                    .power_pages
                    .current_plan_label(ui, &self.status.power.plan);
                if self
                    .dashboard
                    .status_cards(ui, &plan, self.status.log.entries.last())
                {
                    self.navigate(Page::ActionLog);
                    self.action_log.open_from_status(None);
                    ui.request_repaint();
                }
                if let Some(path) = self.processes.view(
                    ui,
                    self.session.process_commands(),
                    self.status.suspended_instances(),
                    &mut self.settings,
                ) {
                    self.priority.open_at_launch(path);
                    self.navigate(Page::ProcessPriority);
                    ui.request_repaint();
                }
            }
            Page::ActionLog => {
                let action = self
                    .action_log
                    .view(ui, &self.status.log, &mut self.settings);
                self.handle_log_action(ui, action);
            }
            Page::AdaptiveProcessorPower if self.adaptive_processor_power.presets_selected() => {
                self.adaptive_processor_power.view(ui, &mut self.settings);
            }
            Page::AdvancedPowerPlanTuning if self.advanced_power_plan.presets_selected() => {
                self.advanced_power_plan.view(ui, &mut self.settings);
            }
            page if page.section_landing_page() == Page::CpuControl && page != Page::CpuControl => {
                self.cpu.prepare_page(page);
                self.cpu.observe_runtime(ui, page, &self.status);
                let tab = self.cpu.tab(page);
                ui.key(tab, |ui| match tab {
                    cpu_pages::Tab::Presets => self.cpu.presets(ui, page, &mut self.settings),
                    cpu_pages::Tab::Status => {
                        let view_log = ui
                            .scroll()
                            .w_fill()
                            .h_fill()
                            .scrollbar_gutter()
                            .gap(12)
                            .children(|ui| {
                                feature_status::view(
                                    ui,
                                    &self.settings,
                                    &self.status,
                                    PowerProfileStatus::current_source(),
                                )
                            });
                        if view_log {
                            self.navigate(Page::ActionLog);
                            if self.page == Page::ActionLog {
                                self.action_log.open_from_status(Some(
                                    crate::action_log::ActionLogFeature::AdaptiveEngine,
                                ));
                                ui.request_repaint();
                            }
                        }
                    }
                    _ => self.editor_content(ui),
                });
            }
            Page::KeyboardShortcuts => {
                ui.key(self.settings_pages.shortcut_scope(), |ui| {
                    self.editor_content(ui)
                });
            }
            _ => self.editor_content(ui),
        }
    }

    fn editor_content(&mut self, ui: &mut Ui<'_>) {
        ui.scroll()
            .w_fill()
            .h_fill()
            .scrollbar_gutter()
            .gap(12)
            .children(|ui| {
                if self.page.supports_power_source_profiles() {
                    super::table::sync_rule_profile(ui, self.settings.selected_power_source());
                }
                match self.page.section_landing_page() {
                    Page::Watchdog if self.page != Page::Watchdog => self.watchdog.view(
                        ui,
                        self.page,
                        &mut self.settings,
                        Some(self.session.watchdog()),
                        self.status.watchdog(),
                    ),
                    Page::SettingsHome if self.page == Page::ExperimentalFeatures => {
                        settings_pages::experimental(
                            ui,
                            &mut self.settings,
                            &mut self.interrupt_timing,
                        );
                    }
                    Page::SettingsHome | Page::About if self.page != Page::SettingsHome => {
                        if let Some(action) =
                            self.settings_pages.view(ui, self.page, &mut self.settings)
                        {
                            self.settings_action(ui, action);
                        }
                    }
                    Page::PriorityControl if self.page != Page::PriorityControl => {
                        self.priority.view(ui, self.page, &mut self.settings)
                    }
                    Page::PowerPlanControl => match self.page {
                        Page::AdaptiveProcessorPower => {
                            self.adaptive_processor_power.view(ui, &mut self.settings)
                        }
                        Page::AdvancedPowerPlanTuning => {
                            self.advanced_power_plan.view(ui, &mut self.settings)
                        }
                        Page::PowerPlanControl if self.power_plan_tab != PowerPlanTab::Setup => {}
                        _ => {
                            if let Some(power_pages::Action::OpenAdaptiveProcessorPower) =
                                self.power_pages.view(
                                    ui,
                                    self.page,
                                    &mut self.settings,
                                    self.session.manual_switch(),
                                    &self.status.power,
                                )
                            {
                                let source = PowerProfileStatus::current_source()
                                    .unwrap_or(PowerSourceProfile::PluggedIn);
                                self.settings.select_power_source(source);
                                self.navigate(Page::AdaptiveProcessorPower);
                            }
                        }
                    },
                    Page::CpuControl if self.page != Page::CpuControl => {
                        self.cpu
                            .view(ui, self.page, &mut self.settings, &self.status);
                    }
                    Page::AdvancedControls if self.page != Page::AdvancedControls => {
                        self.advanced_controls.view(
                            ui,
                            self.page,
                            &mut self.settings,
                            self.status.timer_resolution(),
                        )
                    }
                    _ => {}
                }
                if self.page == self.page.section_landing_page()
                    && (self.page != Page::PowerPlanControl
                        || self.power_plan_tab != PowerPlanTab::Setup)
                {
                    self.links(ui);
                }
            });
    }

    fn links(&mut self, ui: &mut Ui<'_>) {
        let current = self.page;
        let Some(pages) = current.child_pages() else {
            return;
        };
        if current == Page::PowerPlanControl && self.power_plan_tab == PowerPlanTab::Automation {
            ui.text(t!("power_plan_control.rule_priority")).muted();
        }
        let theme = ui.theme();
        let pressed_surface = theme.muted.mix(theme.foreground, 0.06);
        // CPUI measures badge text against the theme background. Use the card's pressed fill.
        let badge_theme = cpui::Theme {
            background: pressed_surface,
            ..theme
        };
        let show_status = self.settings.global().general.show_feature_status_on_cards;
        for &page in pages.iter().filter(|&&page| page != current) {
            if current == Page::PowerPlanControl
                && (self.power_plan_tab == PowerPlanTab::Advanced)
                    != matches!(
                        page,
                        Page::AdaptiveProcessorPower | Page::AdvancedPowerPlanTuning
                    )
            {
                continue;
            }
            let label = page.label();
            let status = show_status
                .then(|| feature_page_enabled(self.settings.global(), page))
                .flatten()
                .map(|enabled| {
                    if enabled {
                        (t!("common.enabled"), Tone::Accent)
                    } else {
                        (t!("common.disabled"), Tone::Neutral)
                    }
                });
            let clicked = ui.key(page, |ui| {
                ui.stack()
                    .w_fill()
                    .h(DESTINATION_CARD_HEIGHT)
                    .rounded(CARD_RADIUS)
                    .bg_surface()
                    .border(1, theme.border)
                    .hover(|style| style.bg(theme.muted))
                    .active(|style| style.bg(pressed_surface))
                    .children(|ui| {
                        ui.row()
                            .w_fill()
                            .h_fill()
                            .px(16)
                            .gap(16)
                            .items_center()
                            .children(|ui| {
                                ui.icon(page_icon(page)).size(18);
                                ui.text(&label)
                                    .w_fill()
                                    .truncate()
                                    .font_semibold()
                                    .aria_role(Role::GenericContainer);
                                if let Some((status, tone)) = &status {
                                    ui.with_theme(badge_theme, |ui| {
                                        ui.badge(status)
                                            .tone(*tone)
                                            .aria_role(Role::GenericContainer);
                                    });
                                }
                                ui.icon(IconName::ChevronRight).size(18);
                            });
                        let accessible_label = match status {
                            Some((status, _)) => format!("{label}, {status}"),
                            None => label,
                        };
                        // Give the entire card one focus and click target.
                        let hit = ui
                            .canvas(Sizing::FILL, Sizing::FILL)
                            .rounded(CARD_RADIUS)
                            .keys(&[Key::Enter, Key::Space])
                            .aria_role(Role::Button)
                            .aria_label(accessible_label)
                            .paint(|_| {});
                        if hit.hovered() {
                            ui.set_cursor(CursorIcon::Pointer);
                        }
                        hit.clicked()
                            || ui.key_pressed_on(&hit, Key::Enter)
                            || ui.key_pressed_on(&hit, Key::Space)
                    })
            });
            if clicked {
                self.navigate(page);
            }
        }
    }

    fn navigation_available(&self, ui: &Ui<'_>) -> bool {
        !self.search.is_open() && self.title_search_available(ui)
    }

    fn title_search_available(&self, ui: &Ui<'_>) -> bool {
        !self.request_exit
            && !self.settings_pages.recording_shortcut()
            && !self.cpu.editor_open()
            && !ui.is_dialog_open(EXIT_DIALOG)
            && !rule_picker::PathField::add_rule_dialog_open(ui)
            && !settings_pages::modal_open(ui)
            && !advanced_power_plan::modal_open(ui)
            && !match self.page {
                Page::Dashboard => self.processes.overlay_open(ui),
                Page::ActionLog => action_log::modal_open(ui),
                Page::ExperimentalFeatures => interrupt_timing::modal_open(ui),
                page if page.section_landing_page() == Page::CpuControl => {
                    cpu_pages::modal_open(ui)
                }
                Page::AdaptiveProcessorPower => adaptive_processor_power::modal_open(ui),
                page if page.section_landing_page() == Page::Watchdog => watchdog::modal_open(ui),
                page if page.section_landing_page() == Page::PowerPlanControl => {
                    power_pages::modal_open(ui)
                }
                _ => false,
            }
    }

    fn navigate_history(&mut self, forward: bool) {
        let advanced = self.settings.global().advanced.show_advanced_controls;
        if let Some(page) = self.history.travel(forward, |page| {
            advanced || page.section_landing_page() != Page::AdvancedControls
        }) {
            self.navigate(page);
        }
    }

    fn navigate(&mut self, page: Page) {
        if self.cpu.editor_open() {
            return;
        }
        self.history.visit(page);
        if self.page != page {
            if self.page == Page::AdvancedPowerPlanTuning {
                self.advanced_power_plan.cancel_refresh();
            }
            self.settings_pages.cancel_shortcut_capture();
            self.page = page;
        }
    }

    fn show_pending_toasts(&mut self, ui: &mut Ui<'_>) {
        for (tone, message) in self.pending_toasts.drain(..) {
            notifications::report(ui, &message, tone);
        }
        if let Some((tone, message)) = self.shortcut_toast.take() {
            notifications::report(ui, &message, tone);
        }
    }

    fn handle_shortcuts(&mut self, ui: &mut Ui<'_>, repeated: bool) {
        if ui.input().shortcuts.is_empty() || !ui.window_focused() || !self.navigation_available(ui)
        {
            return;
        }
        let saved = self.settings.persisted();
        if cpui_shortcut(&saved.general.search_shortcut.primary)
            .is_some_and(|shortcut| ui.shortcut_pressed(shortcut))
        {
            self.search.open();
        } else if !repeated {
            let defaults =
                workspace_shortcut_defaults(self.settings.global().advanced.show_advanced_controls);
            let destination = defaults.iter().find_map(|&(workspace, _)| {
                let binding = saved
                    .general
                    .shortcut_for_workspace(ShortcutAction::Workspace(workspace), &defaults)?;
                ui.shortcut_pressed(cpui_shortcut(&binding)?)
                    .then(|| workspace.page())
            });
            if let Some(page) = destination {
                if page != self.page.section_landing_page() {
                    self.navigate(page);
                }
            }
        }
    }

    fn handle_system_wide_shortcuts(&mut self, actions: Vec<ShortcutAction>) {
        if self.request_exit || actions.is_empty() {
            return;
        }
        let capturing = self.settings_pages.recording_shortcut() && self.lifecycle.window_focused();
        for action in actions {
            if !action.is_system_wide() {
                continue;
            }
            let Some(binding) = self.settings.persisted().general.shortcut(action) else {
                continue;
            };
            if capturing {
                self.settings_pages.capture_registered_shortcut(binding);
            } else if action != ShortcutAction::ShowWinderust
                && (self.settings.persisted().advanced.show_advanced_controls
                    || action
                        .page()
                        .is_none_or(|page| page.section_landing_page() != Page::AdvancedControls))
            {
                self.toggle_shortcut_feature(action);
            }
        }
    }

    fn toggle_shortcut_feature(&mut self, action: ShortcutAction) {
        let saved = self.settings.persisted();
        let (command, enabled) = if let Some(page) = action.page() {
            let (scope, config) = if page.supports_power_source_profiles() {
                match PowerProfileStatus::current_source() {
                    Some(profile) => (
                        FeatureScope::Profile(profile),
                        match profile {
                            PowerSourceProfile::PluggedIn => saved,
                            PowerSourceProfile::OnBattery => saved.battery_profile(),
                        },
                    ),
                    None => {
                        self.shortcut_toast = Some((
                            Tone::Warning,
                            t!("dashboard.power_source_unavailable").into_owned(),
                        ));
                        return;
                    }
                }
            } else {
                (FeatureScope::Shared, saved)
            };
            let Some(enabled) = feature_page_enabled(config, page).map(|enabled| !enabled) else {
                unreachable!("Feature shortcut has no feature switch");
            };
            (
                MenuAction::Feature {
                    id: page as usize,
                    scope,
                    enabled,
                },
                enabled,
            )
        } else {
            let enabled = !saved.general.enabled;
            (MenuAction::MasterSwitch(enabled), enabled)
        };
        match self.apply_switch(command) {
            Ok(true) => {
                let state = if enabled {
                    t!("common.enabled")
                } else {
                    t!("common.disabled")
                };
                self.shortcut_toast = Some((
                    Tone::Success,
                    t!(
                        "settings.feature_shortcut_changed",
                        feature = action.feature_name(),
                        state = state
                    )
                    .into_owned(),
                ));
            }
            Ok(false) => {}
            Err(error) => self.shortcut_toast = Some((Tone::Danger, error.to_string())),
        }
    }

    fn apply_switch(&mut self, action: MenuAction) -> SettingsResult<bool> {
        let changed = match action {
            MenuAction::MasterSwitch(enabled) => self.settings.set_master_enabled(enabled),
            MenuAction::Feature { id, scope, enabled } => {
                let Some(page) = lifecycle::feature_page_for_id(id) else {
                    return Ok(false);
                };
                let Some(field) = feature_toggle(page) else {
                    return Ok(false);
                };
                match scope {
                    FeatureScope::Profile(profile) if page == Page::AdaptiveEngine => {
                        self.settings.patch_feature_profile(profile, |settings| {
                            crate::application::adaptive_presets::set_enabled(settings, enabled)
                        })
                    }
                    FeatureScope::Profile(profile) => {
                        self.settings.set_feature_enabled(profile, field, enabled)
                    }
                    FeatureScope::Shared => {
                        self.settings.set_shared_feature_enabled(field, enabled)
                    }
                }
            }
        }?;
        if changed {
            self.publish_settings();
        }
        Ok(changed)
    }

    fn tray_action(&mut self, action: MenuAction) {
        if let Err(error) = self.apply_switch(action) {
            self.pending_toasts.push((Tone::Danger, error.to_string()));
            crate::backend::tray::request_restore();
        }
    }

    fn settings_notice(&mut self, ui: &mut Ui<'_>) {
        let available = self.navigation_available(ui);
        let unsaved = available && self.pending_changes();
        if unsaved {
            lifecycle::keep_window_draft();
        }
        let exit =
            Motion::new(if available { 0.125 } else { 0.0 }).cubic_bezier(0.4, 0.0, 1.0, 1.0);
        let save_reveal = reveal_progress_with_exit(ui, "unsaved-settings-notice", unsaved, exit);
        if !unsaved && save_reveal == 0.0 {
            if available {
                notifications::position(ui, Some(0.0), true);
            }
            return;
        }
        let inline = notifications::inline_actions(ui);
        let rows = if inline { 1 } else { 2 };
        notifications::action_card(ui, save_reveal, unsaved, rows, |ui| {
            let title = t!("unsaved.title");
            let height = ui.theme().control_height;
            if !inline {
                notifications::action_title(ui, IconName::Save, &title);
            }
            ui.row()
                .w_fill()
                .h(height)
                .gap(8)
                .items_center()
                .justify_end()
                .children(|ui| {
                    if inline {
                        notifications::action_title(ui, IconName::Save, &title);
                    }
                    if ui
                        .button(t!("common.discard"))
                        .outline()
                        .disabled(!unsaved)
                        .clicked()
                    {
                        self.discard(ui);
                    }
                    if ui
                        .button(t!("common.save"))
                        .primary()
                        .disabled(!unsaved || !self.can_save())
                        .clicked()
                    {
                        self.request_save(ui, false);
                        ui.request_repaint();
                    }
                });
        });
    }

    fn pending_changes(&self) -> bool {
        self.settings.has_unsaved_changes()
            || self.has_invalid_inputs()
            || self.advanced_power_plan.has_pending_changes()
    }

    fn has_invalid_inputs(&self) -> bool {
        self.settings_pages.has_invalid_inputs()
            || self.watchdog.has_invalid_inputs()
            || self.cpu.editor_open()
            || self.cpu.has_invalid_inputs()
            || self.power_pages.has_invalid_inputs()
    }

    fn can_save(&self) -> bool {
        !self.has_invalid_inputs()
            && !self.advanced_power_plan.blocks_save()
            && !self.power_pages.switch_pending()
    }

    fn reset_editors(&mut self) {
        self.settings_pages.reset_drafts();
        self.watchdog.reset_drafts();
        self.advanced_controls.reset_drafts();
        self.power_pages.reset_drafts();
        self.adaptive_processor_power.reset_drafts();
        self.cpu.reset();
        self.priority.reset_drafts();
    }

    fn discard(&mut self, ui: &mut Ui<'_>) {
        let tray_changed = self.settings.global().general.hide_to_tray
            != self.settings.persisted().general.hide_to_tray;
        self.settings.cancel();
        self.advanced_power_plan.discard(ui);
        self.reset_editors();
        if tray_changed {
            ui.waker().wake();
        }
        ui.request_repaint();
    }

    fn publish_settings(&mut self) {
        self.session.publish(&mut self.settings);
        self.lifecycle.settings_changed();
    }

    fn request_save(&mut self, ui: &mut Ui<'_>, exit: bool) {
        if !self.can_save() {
            return;
        }
        match self.advanced_power_plan.review_save(ui) {
            Ok(true) => {
                self.exit_after_tuning_review = exit;
                if exit {
                    ui.close_dialog(EXIT_DIALOG);
                }
            }
            Ok(false) => self.finish_save(ui, exit, false),
            Err(error) => self.report_save_error(ui, exit, error),
        }
    }

    fn finish_save(&mut self, ui: &mut Ui<'_>, exit: bool, apply_tuning: bool) {
        match self.save_settings(apply_tuning) {
            Ok(()) if exit => self.begin_shutdown(ui, ExitAction::SaveAndExit),
            Ok(()) => notifications::success(ui, &t!("settings.saved")),
            Err(error) => {
                self.advanced_power_plan.cancel_review(ui);
                self.report_save_error(ui, exit, error);
            }
        }
    }

    fn report_save_error(&mut self, ui: &mut Ui<'_>, exit: bool, error: String) {
        if exit && !ui.is_dialog_open(EXIT_DIALOG) {
            ui.open_dialog(EXIT_DIALOG);
        }
        notifications::error(ui, error);
        ui.request_repaint();
    }

    fn save_settings(&mut self, apply_tuning: bool) -> Result<(), String> {
        if apply_tuning {
            self.advanced_power_plan.preflight_save()?;
        }
        let settings_changed = self.settings.has_unsaved_changes();
        let saved_shortcuts = lifecycle::system_wide_shortcuts(self.settings.persisted()).collect();
        let prepared = self
            .lifecycle
            .prepare_shortcuts(&saved_shortcuts, self.settings.global())
            .map_err(|error| error.localized())?;
        let outcome = self.settings.save().map_err(|error| error.to_string())?;
        self.lifecycle.commit_shortcuts(prepared);
        self.publish_settings();
        let windows_warning =
            outcome.saved_warning(self.settings.persisted().general.language.locale());
        if apply_tuning {
            if let Err(error) = self.advanced_power_plan.apply_review() {
                return Err(if let Some(warning) = windows_warning {
                    let tuning_error = t!("processor_power.apply_failed", error = &error);
                    format!("{warning}\n{tuning_error}")
                } else if settings_changed {
                    t!(
                        "processor_power.settings_saved_tuning_failed",
                        error = &error
                    )
                    .into_owned()
                } else {
                    error
                });
            }
        }
        self.reset_editors();
        windows_warning.map_or(Ok(()), Err)
    }

    fn settings_action(&mut self, ui: &mut Ui<'_>, action: settings_pages::Action) {
        use settings_pages::Action;
        let (key, dialog) = match action {
            Action::ReplaceSettings => {
                if !self.advanced_power_plan.has_pending_changes() {
                    self.request_save(ui, false);
                }
                return;
            }
            Action::Import => (
                SETTINGS_IMPORT,
                FileDialog::open_file().title(t!("settings.import_settings")),
            ),
            Action::Export => {
                let mut dialog = FileDialog::save_file()
                    .title(t!("settings.export_settings"))
                    .file_name(crate::config::storage::default_export_toml_filename());
                if let Ok(directory) = crate::config::storage::config_dir() {
                    dialog = dialog.directory(directory);
                }
                (SETTINGS_EXPORT, dialog)
            }
        };
        self.settings_dialog = Some(key);
        ui.show_file_dialog(key, dialog.filter(t!("settings.settings_files"), &["toml"]));
    }

    fn file_results(&mut self, ui: &mut Ui<'_>) {
        if self
            .settings_dialog
            .is_some_and(|key| ui.file_dialog_outcome(key).is_some())
        {
            self.settings_dialog = None;
        }
        if ui.input().file_dialog_unavailable.is_some() {
            notifications::error(ui, t!("status.file_dialog_unavailable"));
        }
        if let Some([path]) = ui.file_dialog_result(SETTINGS_IMPORT) {
            let saved_shortcuts =
                lifecycle::system_wide_shortcuts(self.settings.persisted()).collect();
            let lifecycle = &mut self.lifecycle;
            match self.settings.import_toml_from(path, |next: &Settings| {
                lifecycle
                    .prepare_shortcuts(&saved_shortcuts, next)
                    .map_err(|error| error.localized())
            }) {
                Ok((outcome, prepared)) => {
                    self.lifecycle.commit_shortcuts(prepared);
                    self.publish_settings();
                    self.reset_editors();
                    if let Some(warning) =
                        outcome.saved_warning(self.settings.persisted().general.language.locale())
                    {
                        notifications::warning(ui, warning);
                    } else {
                        notifications::success(ui, &t!("settings.imported"));
                    }
                }
                Err(error) => notifications::error(ui, error),
            }
        }
        if let Some([path]) = ui.file_dialog_result(SETTINGS_EXPORT) {
            match self.settings.export_toml_to(path) {
                Ok(()) => notifications::success(ui, &t!("settings.exported")),
                Err(error) => notifications::error(ui, error),
            }
        }
        if let Some(outcome) = ui.file_dialog_outcome(LOG_EXPORT) {
            if let (Some(csv), FileDialogOutcome::Chosen([path])) =
                (self.log_export.take(), outcome)
            {
                match crate::config::storage::export_bytes(path, csv.as_bytes()) {
                    Ok(()) => notifications::success(ui, &t!("action_log.exported")),
                    Err(error) => notifications::error(ui, error),
                }
            }
        }
    }

    fn handle_log_action(&mut self, ui: &mut Ui<'_>, action: Option<action_log::Action>) {
        match action {
            Some(action_log::Action::Clear) => {
                self.session.clear_action_log();
                notifications::success(ui, &t!("action_log.cleared"));
            }
            Some(action_log::Action::Export(entries)) => {
                let csv =
                    crate::application::action_log_values::action_log_entries_to_csv(&entries);
                self.log_export = Some(csv);
                ui.show_file_dialog(
                    LOG_EXPORT,
                    FileDialog::save_file()
                        .title(t!("action_log.export_csv"))
                        .file_name("winderust-action-log.csv")
                        .filter("CSV", &["csv"]),
                );
            }
            None => {}
        }
    }

    fn tuning_review(&mut self, ui: &mut Ui<'_>) {
        if self
            .advanced_power_plan
            .review_dialog(ui, &self.status.power.plan)
        {
            let exit = std::mem::take(&mut self.exit_after_tuning_review);
            self.finish_save(ui, exit, true);
        } else if !advanced_power_plan::review_open(ui)
            && std::mem::take(&mut self.exit_after_tuning_review)
        {
            ui.open_dialog(EXIT_DIALOG);
            ui.request_repaint();
        }
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        self.finish_exit_capture();
    }
}

fn update_badge_theme(ui: &Ui<'_>) -> cpui::Theme {
    let theme = ui.theme();
    cpui::Theme {
        spacing: theme.compact().spacing,
        ..theme
    }
}

fn close_caption_button(ui: &mut Ui<'_>, label: &str) -> Response {
    let theme = ui.theme();
    let hover = Color::hex(0xe81123);
    let caption_theme = cpui::Theme {
        danger: hover.alpha(0.0),
        danger_hover: hover,
        danger_active: Color::hex(0xcf181f),
        danger_foreground: theme.foreground,
        radius: 0.0,
        ..theme
    };
    ui.with_theme(caption_theme, |ui| {
        ui.button(label)
            .danger()
            .large()
            .icon(IconName::Close)
            .icon_only()
            .tooltip(label)
            .response()
    })
}

fn appearance(theme: AppThemeMode) -> Appearance {
    match theme {
        AppThemeMode::System => Appearance::System,
        AppThemeMode::Light => Appearance::Light,
        AppThemeMode::Dark | AppThemeMode::Amoled => Appearance::Dark,
    }
}

fn cpui_shortcut(binding: &KeyboardShortcut) -> Option<Shortcut> {
    if !binding.enabled {
        return None;
    }
    let key = if let Ok(character) = binding.key.parse::<char>() {
        KeyCode::from(character)
    } else {
        // Match the numeric function keys accepted by the settings validator.
        let number = binding.key.strip_prefix(['f', 'F'])?.parse::<u8>().ok()?;
        Shortcut::parse(&format!("f{number}"))?.key
    };
    Some(Shortcut {
        key,
        mods: Mods {
            cmd: false,
            ctrl: binding.ctrl,
            alt: binding.alt,
            shift: binding.shift,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::widgets::tab_bar;
    use cpui_test::{Harness, Setup};
    use exit::EXIT_DELAY_NOTICE_AFTER;
    use std::{sync::mpsc, time::Instant};

    #[test]
    fn restore_listener_failure_appends_a_localized_startup_warning() {
        crate::ui::test_both_languages(|language| {
            let mut warnings = vec!["existing".to_owned()];
            report_restore_listener(Ok(()), &mut warnings);
            assert_eq!(warnings, ["existing"]);
            report_restore_listener(Err(io::Error::other("test error")), &mut warnings);
            let localized = t!(
                "status.restore_listener_failed",
                locale = language.locale(),
                error = "test error"
            );
            assert_eq!(warnings, ["existing", localized.as_ref()]);
        });
    }

    #[test]
    fn workspace_shortcuts_accept_function_numbers_and_single_characters_only() {
        let mut binding = KeyboardShortcut {
            key: "F01".into(),
            enabled: true,
            ctrl: true,
            alt: false,
            shift: true,
        };
        assert_eq!(
            cpui_shortcut(&binding),
            Some(Shortcut::new(Key::F1).ctrl().shift())
        );
        binding.key = "-".into();
        assert_eq!(
            cpui_shortcut(&binding),
            Some(Shortcut::new('-').ctrl().shift())
        );
        for invalid in ["f13", "escape", "ctrl-k"] {
            binding.key = invalid.into();
            assert_eq!(cpui_shortcut(&binding), None);
        }
    }

    #[test]
    fn shortcut_dispatch_uses_saved_bindings_and_preserves_other_drafts() {
        use crate::config::WorkspaceShortcut;

        struct Fixture(Workspace, bool, bool, String);

        impl App for Fixture {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                let input = ui.text_input(&mut self.3).response();
                if std::mem::take(&mut self.2) {
                    ui.focus(&input);
                }
                self.0.handle_shortcuts(ui, self.1);
            }
        }

        let mut settings = Settings::default();
        settings.general.enabled = false;
        settings.keep_running.enabled = false;
        let mut editor = SettingsEditor::with_memory_storage(settings);
        let chord = KeyboardShortcut {
            key: "f8".into(),
            enabled: true,
            ctrl: true,
            alt: false,
            shift: false,
        };
        editor.edit_global(|settings| {
            settings
                .general
                .set_shortcut(ShortcutAction::KeepRunning, Some(chord.clone()), &[])
                .unwrap();
        });
        let runtime = Session::for_test(&mut editor);
        let mut test = Harness::with(
            Setup::new()
                .size(560, 470)
                .theme(cpui::Theme::dark())
                .fonts(cpui::FontSet::default()),
            Fixture(
                Workspace::new(
                    editor,
                    runtime,
                    Vec::new(),
                    AdvancedEditors::for_test(),
                    interrupt_timing::unexpected_capture,
                ),
                false,
                false,
                String::new(),
            ),
        );
        test.ctx.set_window_focused(true);
        test.app
            .0
            .handle_system_wide_shortcuts(vec![ShortcutAction::KeepRunning]);
        assert!(!test.app.0.settings.persisted().keep_running.enabled);
        test.app.0.settings.save().unwrap();
        test.app
            .0
            .settings
            .edit_global(|settings| settings.memory_trim.enabled = true);
        assert!(!test.app.0.settings.persisted().memory_trim.enabled);

        test.shortcut(cpui_shortcut(&chord).unwrap());
        assert!(!test.app.0.settings.persisted().keep_running.enabled);
        test.ctx.set_window_focused(false);
        test.app
            .0
            .handle_system_wide_shortcuts(vec![ShortcutAction::KeepRunning]);
        assert!(test.app.0.settings.persisted().keep_running.enabled);
        assert!(test.app.0.settings.global().memory_trim.enabled);
        assert!(!test.app.0.settings.persisted().memory_trim.enabled);

        test.app.1 = true;
        test.ctx.set_window_focused(true);
        test.shortcut(Shortcut::new('2'));
        assert_eq!(test.app.0.page, Page::Dashboard);
        test.app.1 = false;
        test.ctx.set_window_focused(false);
        test.shortcut(Shortcut::new('2'));
        assert_eq!(test.app.0.page, Page::Dashboard);
        test.ctx.set_window_focused(true);
        test.shortcut(Shortcut::new('2'));
        assert_eq!(test.app.0.page, Page::Watchdog);
        test.app.0.navigate(Page::KeepRunning);
        test.shortcut(Shortcut::new('2'));
        assert_eq!(test.app.0.page, Page::KeepRunning);

        let remapped = KeyboardShortcut {
            key: "0".into(),
            ctrl: false,
            ..chord.clone()
        };
        test.app.0.settings.edit_global(|settings| {
            settings
                .general
                .set_shortcut(
                    ShortcutAction::Workspace(WorkspaceShortcut::Dashboard),
                    Some(remapped),
                    &workspace_shortcut_defaults(false),
                )
                .unwrap();
        });
        test.shortcut(Shortcut::new('0'));
        assert_eq!(test.app.0.page, Page::KeepRunning);
        test.app.0.settings.save().unwrap();
        test.shortcut(Shortcut::new('1'));
        assert_eq!(test.app.0.page, Page::KeepRunning);
        test.shortcut(Shortcut::new('0'));
        assert_eq!(test.app.0.page, Page::Dashboard);
        test.app.0.navigate(Page::KeepRunning);

        test.shortcut(Shortcut::new('/'));
        assert!(!test.app.0.search.is_open());

        let search = cpui_shortcut(
            &test
                .app
                .0
                .settings
                .persisted()
                .general
                .search_shortcut
                .primary,
        );
        test.shortcut(search.unwrap());
        assert!(test.app.0.search.is_open());

        test.app.0.search = search::Editor::default();
        test.app.2 = true;
        test.frame();
        test.shortcut(Shortcut::new('0'));
        assert_eq!(test.app.3, "0");
        assert_eq!(test.app.0.page, Page::KeepRunning);

        check_search_tab_layout(test.app.0);
    }

    fn check_search_tab_layout(mut workspace: Workspace) {
        use cpui::accesskit::{Action, ActionRequest, TreeId};
        use std::time::Duration;

        struct Fixture(Workspace, usize);
        impl App for Fixture {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                self.1 += 1;
                self.0.handle_shortcuts(ui, false);
                self.0.workspace(ui);
            }
        }

        crate::ui::test_both_languages(|language| {
            workspace.settings.edit_global(|settings| {
                settings.general.language = language;
                settings.general.show_enabled_feature_counts = false;
            });
            let mut app = Fixture(workspace, 0);
            // At 1024 the workspace is a Select but the editor still uses tabs.
            for (width, tab_lists) in [(1120.0, 2), (1024.0, 1), (560.0, 0)] {
                app.0.navigate(Page::ProcessPriority);
                let mut surface = cpui::Offscreen::new(width, 760.0, 1.0).unwrap();
                let mut theme = cpui::Theme::light();
                theme.motion = 0.0;
                let mut ctx = cpui::Context::new(theme);
                ctx.set_locale(crate::ui::locale(language));
                ctx.set_window_focused(true);
                ctx.frame(&mut surface, &mut app);
                ctx.input.push_shortcut(Shortcut::new('k').ctrl());
                ctx.frame(&mut surface, &mut app);
                assert!(app.0.search.is_open());
                ctx.input.pointer = Some((60.0, 60.0));
                ctx.input.push_shortcut(Shortcut::new('2'));
                ctx.frame(&mut surface, &mut app);
                let start = Instant::now();
                for ms in [1000, 2000, 3000] {
                    ctx.input.time = Some(start + Duration::from_millis(ms));
                    app.1 = 0;
                    let frame = ctx.frame(&mut surface, &mut app);
                    assert!(
                        !frame.repaint,
                        "idle Search requested a redraw at {width}px"
                    );
                    assert_eq!(app.1, 1, "unsettled Search layout at {width}px");
                }
                assert_eq!(app.0.page, Page::ProcessPriority);
                let tree = ctx.accessibility();
                assert!(tree.nodes.iter().any(|(id, node)| {
                    *id == tree.focus && node.label() == Some(&t!("dashboard.search_placeholder"))
                }));
                assert!(!tree
                    .nodes
                    .iter()
                    .any(|(_, node)| node.role() == Role::Tooltip));
                assert_eq!(
                    tree.nodes
                        .iter()
                        .filter(|(_, node)| node.role() == Role::TabList)
                        .count(),
                    tab_lists
                );
                let mut selected = Vec::new();
                for (id, tab) in tree
                    .nodes
                    .iter()
                    .filter(|(_, node)| node.role() == Role::Tab)
                {
                    assert!(tab.is_disabled());
                    assert!(!ctx.accessibility_action(ActionRequest {
                        action: Action::Click,
                        target_tree: TreeId::ROOT,
                        target_node: *id,
                        data: None,
                    }));
                    if tab.is_selected() == Some(true) {
                        let bounds = tab.bounds().unwrap();
                        assert!(
                            bounds.x1 > bounds.x0
                                && bounds.x0 >= 0.0
                                && bounds.x1 <= f64::from(width)
                        );
                        selected.push(tab.label().unwrap());
                    }
                }
                assert_eq!(selected.len(), tab_lists);
                assert_eq!(
                    selected.contains(&Page::PriorityControl.label().as_str()),
                    tab_lists == 2
                );
                assert_eq!(
                    selected.contains(&t!("common.setup").as_ref()),
                    tab_lists > 0
                );

                for (id, _) in tree
                    .nodes
                    .iter()
                    .filter(|(_, node)| node.role() == Role::TabList)
                {
                    let accepted = ctx.accessibility_action(ActionRequest {
                        action: Action::Focus,
                        target_tree: TreeId::ROOT,
                        target_node: *id,
                        data: None,
                    });
                    ctx.frame(&mut surface, &mut app);
                    let after = ctx.accessibility();
                    let tooltip = after
                        .nodes
                        .iter()
                        .any(|(_, node)| node.role() == Role::Tooltip);
                    assert!(
                        after.focus == tree.focus && !tooltip,
                        "covered TabList at {width}px: accepted={accepted}, focused={}, tooltip={tooltip}",
                        after.focus == *id
                    );
                }

                ctx.input.push_key(Key::Escape);
                ctx.frame(&mut surface, &mut app);
                assert!(!app.0.search.is_open());
                ctx.frame(&mut surface, &mut app);
                if tab_lists == 2 {
                    let watchdog = Page::Watchdog.label();
                    let target_node = tree
                        .nodes
                        .iter()
                        .find(|(_, node)| {
                            node.role() == Role::Tab && node.label() == Some(&watchdog)
                        })
                        .unwrap()
                        .0;
                    assert!(ctx.accessibility_action(ActionRequest {
                        action: Action::Click,
                        target_tree: TreeId::ROOT,
                        target_node,
                        data: None,
                    }));
                    ctx.frame(&mut surface, &mut app);
                    assert_eq!(app.0.page, Page::Watchdog);
                }

                app.0.search.open();
                ctx.frame(&mut surface, &mut app);
                ctx.input.text.push_str("cpu");
                ctx.frame(&mut surface, &mut app);
                let close = ctx
                    .accessibility()
                    .nodes
                    .into_iter()
                    .find(|(_, node)| {
                        node.role() == Role::Button && node.label() == Some(&t!("common.close"))
                    })
                    .and_then(|(_, node)| node.bounds())
                    .expect("Close button");
                ctx.input.pointer = Some((
                    close.x0.midpoint(close.x1) as f32,
                    close.y0.midpoint(close.y1) as f32,
                ));
                for hide in [true, false] {
                    app.0
                        .settings
                        .edit_global(|draft| draft.general.hide_to_tray = hide);
                    (ctx.input.pressed, ctx.input.down) = (true, true);
                    ctx.frame(&mut surface, &mut app);
                    assert_eq!(app.0.search.is_open(), hide);
                    (ctx.input.released, ctx.input.down) = (true, false);
                    assert!(ctx.frame(&mut surface, &mut app).request_close);
                    assert_eq!(app.0.search.is_open(), hide);
                    assert_eq!(
                        ctx.accessibility().nodes.iter().any(|(_, node)| {
                            node.role() == Role::TextInput && node.value() == Some("cpu")
                        }),
                        hide
                    );
                }
            }
        });
    }

    #[test]
    fn title_bar_update_badge_stays_reachable_and_opens_about() {
        struct Fixture(Workspace);

        impl App for Fixture {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                self.0.workspace(ui);
            }
        }

        let mut saved = Settings::default();
        saved.general.enabled = false;
        let mut settings = SettingsEditor::with_settings(saved);
        let runtime = Session::for_test(&mut settings);
        let mut app = Fixture(Workspace::new(
            settings,
            runtime,
            vec![],
            AdvancedEditors::for_test(),
            interrupt_timing::unexpected_capture,
        ));
        let update_label = t!("about.update_available");
        for (width, mut theme) in [(560.0, cpui::Theme::dark()), (1440.0, cpui::Theme::light())] {
            let mut window = cpui::Offscreen::new(width, 470.0, 1.0).expect("title bar surface");
            theme.motion = 0.0;
            let mut context = cpui::Context::new(theme);
            for available in [false, true] {
                app.0.settings_pages = if available {
                    settings_pages::Editor::with_test_update()
                } else {
                    settings_pages::Editor::default()
                };
                for scale in [1.0, 1.5, 2.25] {
                    context.set_system_text_scale(scale);
                    window.invalidate();
                    context.frame(&mut window, &mut app);
                    let tree = context.accessibility();
                    let bounds = |role, label: &str| {
                        let rect = tree
                            .nodes
                            .iter()
                            .find(|(_, node)| node.role() == role && node.label() == Some(label))
                            .and_then(|(_, node)| node.bounds())
                            .expect("visible title bar control");
                        assert!(
                            context.title_bar_widget_at(
                                rect.x0.midpoint(rect.x1) as f32,
                                rect.y0.midpoint(rect.y1) as f32,
                            ),
                            "{label} must receive pointer input at {width}px, scale {scale}"
                        );
                        rect
                    };
                    let search = bounds(Role::TextInput, &t!("dashboard.search_placeholder"));
                    let title_midline = search.y0.midpoint(search.y1) as f32;
                    assert!(!context.title_bar_widget_at(6.0, title_midline));
                    assert!(search.x1 > search.x0, "{width}px at {scale}: {search:?}");
                    let scaled_theme = theme.with_text_scale(scale);
                    let icon_and_gap =
                        f64::from(scaled_theme.font_size + 2.0 + scaled_theme.spacing * 0.75);
                    if !available || width == 1440.0 {
                        let center = (search.x0 + search.x1 - icon_and_gap) * 0.5;
                        assert!(
                            (center - f64::from(width) * 0.5).abs() <= 1.0,
                            "Search center {center} at {width}px, scale {scale}, update {available}"
                        );
                    }
                    let badge = tree
                        .nodes
                        .iter()
                        .find(|(_, node)| {
                            node.role() == Role::Button
                                && node.label() == Some(update_label.as_ref())
                        })
                        .and_then(|(_, node)| node.bounds());
                    assert_eq!(badge.is_some(), available);
                    let minimize = bounds(Role::Button, &t!("window.minimize"));
                    if let Some(badge) = badge {
                        assert!(badge.x0 >= search.x1);
                        assert!(
                            (minimize.x0 - badge.x1 - f64::from(UPDATE_BADGE_GAP)).abs() <= 1.0
                        );
                        assert!(((badge.y0 + badge.y1) - (minimize.y0 + minimize.y1)).abs() <= 1.0);
                    }
                    let mut left = search.x1;
                    for caption in [
                        t!("window.minimize"),
                        t!("window.maximize"),
                        t!("common.close"),
                    ] {
                        let button = bounds(Role::Button, &caption);
                        assert!(button.x0 >= left && button.x1 <= f64::from(width));
                        left = button.x1;
                    }
                    assert_eq!(left, f64::from(width));
                    if available && width == 560.0 && scale == 2.25 {
                        app.0.search.open();
                        window.invalidate();
                        context.frame(&mut window, &mut app);
                        context.input.text.push_str("cpu");
                        context.frame(&mut window, &mut app);
                        let tree = context.accessibility();
                        let query = tree
                            .nodes
                            .iter()
                            .find(|(_, node)| {
                                node.role() == Role::TextInput && node.value() == Some("cpu")
                            })
                            .and_then(|(_, node)| node.bounds())
                            .expect("editable Search query beside the update badge");
                        assert!(
                            query.x1 - query.x0 >= 2.25 * f64::from(scaled_theme.font_size),
                            "{query:?}"
                        );
                        context.input.push_key(Key::Escape);
                        context.frame(&mut window, &mut app);
                    }
                }
            }
        }

        let mut theme = cpui::Theme::dark();
        theme.motion = 0.0;
        let mut window = cpui::Offscreen::new(960.0, 680.0, 1.0).expect("update action surface");
        let mut context = cpui::Context::new(theme);
        let release_label = t!("about.open_release_page");
        let status_label = t!("about.update_status");
        for pointer in [true, false] {
            app.0.navigate(Page::Dashboard);
            context.input.pointer = None;
            window.invalidate();
            context.frame(&mut window, &mut app);
            let tree = context.accessibility();
            let (id, badge) = tree
                .nodes
                .iter()
                .find(|(_, node)| {
                    node.role() == Role::Button && node.label() == Some(update_label.as_ref())
                })
                .expect("title bar update button");
            if pointer {
                let bounds = badge.bounds().expect("update button bounds");
                context.input.pointer = Some((
                    bounds.x0.midpoint(bounds.x1) as f32,
                    bounds.y0.midpoint(bounds.y1) as f32,
                ));
                (context.input.pressed, context.input.down) = (true, true);
                context.frame(&mut window, &mut app);
                (context.input.released, context.input.down) = (true, false);
            } else {
                assert!(
                    context.accessibility_action(cpui::accesskit::ActionRequest {
                        action: cpui::accesskit::Action::Click,
                        target_tree: cpui::accesskit::TreeId::ROOT,
                        target_node: *id,
                        data: None,
                    })
                );
            }
            context.frame(&mut window, &mut app);
            assert_eq!(app.0.page, Page::About);

            let tree = context.accessibility();
            let status = tree
                .nodes
                .iter()
                .find(|(_, node)| {
                    node.role() == Role::Label && node.value() == Some(status_label.as_ref())
                })
                .and_then(|(_, node)| node.bounds())
                .expect("update status row");
            let mut links = tree.nodes.iter().filter(|(_, node)| {
                node.role() == Role::Button && node.label() == Some(release_label.as_ref())
            });
            let link = links
                .next()
                .and_then(|(_, node)| node.bounds())
                .expect("Open release page action");
            assert!(links.next().is_none());
            assert!(status.y0 < link.y1 && link.y0 < status.y1);
            assert!(!tree.nodes.iter().any(|(_, node)| {
                node.role() == Role::Label && node.value() == Some(update_label.as_ref())
            }));
        }
    }

    #[test]
    fn file_dialog_failure_notifies_while_cancellation_is_silent() {
        struct Export(Workspace, Option<action_log::Action>);

        impl App for Export {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                self.0.file_results(ui);
                self.0.handle_log_action(ui, self.1.take());
            }
        }

        crate::ui::test_both_languages(|language| {
            let mut saved = Settings::default();
            saved.general.enabled = false;
            saved.general.language = language;
            let mut settings = SettingsEditor::with_memory_storage(saved);
            let runtime = Session::for_test(&mut settings);
            let workspace = Workspace::new(
                settings,
                runtime,
                Vec::new(),
                AdvancedEditors::for_test(),
                interrupt_timing::unexpected_capture,
            );
            let mut test = Harness::new(Export(workspace, None));
            test.ctx.set_locale(crate::ui::locale(language));

            for unavailable in [false, true] {
                test.app.1 = Some(action_log::Action::Export(Arc::default()));
                let (id, _) = test.frame().file_dialog.expect("Action Log export");
                assert!(test.app.0.log_export.is_some());
                if unavailable {
                    test.ctx.input.file_dialog_unavailable = Some(id);
                } else {
                    test.ctx.input.file_dialog = Some((id, Vec::new()));
                }
                test.frame();
                assert!(test.app.0.log_export.is_none());
                assert_eq!(test.all(Role::Status).len(), usize::from(unavailable));
            }
            let error = t!("status.file_dialog_unavailable");
            assert!(test.find(Role::Status, &error).is_some());
        });
    }

    #[test]
    fn malformed_settings_notice_is_a_dismissible_bottom_toast() {
        struct Visible(Workspace, bool);

        impl App for Visible {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                if self.1 {
                    self.0.show_pending_toasts(ui);
                }
            }
        }

        let mut saved = Settings::default();
        saved.general.enabled = false;
        let mut settings = SettingsEditor::with_settings(saved);
        let path = std::env::temp_dir().join(format!(
            "winderust-startup-toast-{}.toml",
            std::process::id()
        ));
        let source = format!("broken = [{} ?]", "1, ".repeat(500));
        std::fs::write(&path, source).expect("write malformed fixture");
        let result = settings.import_toml_from(&path, |_| Ok(()));
        std::fs::remove_file(path).expect("remove malformed fixture");
        let warning = result
            .expect_err("malformed settings must be rejected")
            .to_string();
        let (_, details) = warning
            .split_once('\n')
            .expect("TOML error includes details");

        let runtime = Session::for_test(&mut settings);
        let workspace = Workspace::new(
            settings,
            runtime,
            vec![warning.clone()],
            AdvancedEditors::for_test(),
            interrupt_timing::unexpected_capture,
        );
        let mut app = Visible(workspace, false);
        let mut theme = cpui::Theme::dark();
        theme.motion = 0.0;
        let mut context = cpui::Context::new(theme);
        let mut surface = cpui::Offscreen::new(560.0, 470.0, 1.0).expect("toast test surface");
        let find_toast = |context: &cpui::Context| {
            context
                .accessibility()
                .nodes
                .into_iter()
                .find_map(|(_, node)| (node.role() == Role::Status).then_some(node))
        };

        context.frame(&mut surface, &mut app);
        assert!(find_toast(&context).is_none());
        app.1 = true;
        for _ in 0..3 {
            surface.invalidate();
            context.frame(&mut surface, &mut app);
        }
        let toast = find_toast(&context).expect("toast after the first visible frame");
        assert!(toast
            .label()
            .is_some_and(|title| title.contains("Failed to parse")));
        let description = toast.description().expect("TOML error detail");
        assert!(description.contains('…'));
        assert!(description.ends_with(details.trim_end().lines().last().unwrap()));
        let bounds = toast.bounds().expect("toast bounds");
        assert!(((bounds.x0 + bounds.x1) / 2.0 - 280.0).abs() <= 1.0);
        assert_eq!(bounds.y1, 454.0, "{bounds:?}");
        assert!(app.0.pending_toasts.is_empty());

        context.input.pointer = Some((280.0, (bounds.y0 + bounds.y1) as f32 / 2.0));
        context.frame(&mut surface, &mut app);
        let close = context
            .accessibility()
            .nodes
            .into_iter()
            .find(|(_, node)| node.role() == Role::Button)
            .expect("accessible toast dismiss button")
            .0;
        assert!(
            context.accessibility_action(cpui::accesskit::ActionRequest {
                action: cpui::accesskit::Action::Click,
                target_tree: cpui::accesskit::TreeId::ROOT,
                target_node: close,
                data: None,
            })
        );
        for _ in 0..3 {
            surface.invalidate();
            context.frame(&mut surface, &mut app);
        }
        assert!(find_toast(&context).is_none());
    }

    #[test]
    fn runtime_failures_show_once_and_survive_status_updates() {
        use crate::power::decision::{AdaptiveProcessorPowerError, PowerPlanStatus};

        let mut saved = Settings::default();
        saved.general.enabled = false;
        let mut settings = SettingsEditor::with_settings(saved);
        let runtime = Session::for_test(&mut settings);
        let mut workspace = Workspace::new(
            settings,
            runtime,
            Vec::new(),
            AdvancedEditors::for_test(),
            interrupt_timing::unexpected_capture,
        );
        let error = "Background automation worker stopped";
        let cleanup_error = "Could not restore the previous plan";
        let mut failure = WorkspaceStatus::default();
        failure.generation = 1;
        failure.worker_error = Some(error.into());
        failure.power.plan = Arc::new(PowerPlanStatus {
            adaptive_processor_power_error: Some(AdaptiveProcessorPowerError::CleanupRetry(
                cleanup_error.into(),
            )),
            ..Default::default()
        });
        workspace.record_runtime_status(failure.clone());
        failure.generation = 2;
        workspace.record_runtime_status(failure);
        assert_eq!(workspace.pending_toasts.len(), 2);
        assert_eq!(workspace.pending_toasts[0], (Tone::Danger, error.into()));
        assert_eq!(workspace.pending_toasts[1].0, Tone::Danger);
        assert!(workspace.pending_toasts[1].1.contains(cleanup_error));
        assert_eq!(workspace.status.worker_error.as_deref(), Some(error));

        let mut recovered = WorkspaceStatus::default();
        recovered.generation = 3;
        workspace.record_runtime_status(recovered);
        assert_eq!(workspace.pending_toasts.len(), 2);
        assert_eq!(workspace.status.generation, 3);
        assert!(workspace.status.worker_error.is_none());
    }

    #[test]
    fn close_caption_fills_its_target_on_hover_and_press() {
        #[derive(Default)]
        struct Fixture(bool);

        impl App for Fixture {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                self.0 |= close_caption_button(ui, "Close").clicked();
            }
        }

        let mut theme = cpui::Theme::light();
        theme.motion = 0.0;
        let mut fixture = Fixture::default();
        let mut context = cpui::Context::new(theme);
        let mut surface = cpui::Offscreen::new(80.0, 48.0, 1.0).expect("caption button surface");
        let corner = |surface: &cpui::Offscreen| surface.snapshot().pixels[81] & 0xffffff;
        context.frame(&mut surface, &mut fixture);
        let (button_id, button) = context
            .accessibility()
            .nodes
            .into_iter()
            .find(|(_, node)| {
                node.role() == cpui::accesskit::Role::Button && node.label() == Some("Close")
            })
            .expect("accessible Close button");
        let bounds = button.bounds().expect("Close button bounds");
        let size = f64::from(theme.control_height_lg);
        assert_eq!((bounds.width(), bounds.height()), (size, size));
        let idle = corner(&surface);
        context.input.pointer = Some((1.0, 1.0));
        context.frame(&mut surface, &mut fixture);
        assert_eq!(corner(&surface), 0xe81123);

        (context.input.pressed, context.input.down) = (true, true);
        context.frame(&mut surface, &mut fixture);
        assert_eq!(corner(&surface), 0xcf181f);
        assert!(!fixture.0);
        (context.input.released, context.input.down) = (true, false);
        context.frame(&mut surface, &mut fixture);
        assert!(fixture.0);
        context.input.pointer = None;
        context.frame(&mut surface, &mut fixture);
        assert_eq!(corner(&surface), idle);

        fixture.0 = false;
        context.input.push_key(Key::Tab);
        context.frame(&mut surface, &mut fixture);
        assert_eq!(context.accessibility().focus, button_id);
        context.input.push_key(Key::Enter);
        context.frame(&mut surface, &mut fixture);
        assert!(fixture.0);
    }

    #[test]
    fn selected_tabs_render_without_a_shadow_at_scaled_dpi() {
        struct Tabs(PowerSourceProfile, bool);

        impl App for Tabs {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                power_profile_control(
                    ui,
                    &mut self.0,
                    false,
                    [false; 2],
                    PowerProfileStatus {
                        plugged_in: Some(true),
                        ..Default::default()
                    },
                );
                tab_bar(ui, &mut self.1, &[(false, "Setup"), (true, "Rules")]);
            }
        }

        let render = |mut theme: cpui::Theme| {
            theme.motion = 0.0;
            let mut context = cpui::Context::new(theme);
            let mut surface = cpui::Offscreen::new(560.0, 120.0, 1.25).unwrap();
            let mut tabs = Tabs(PowerSourceProfile::OnBattery, true);
            for _ in 0..2 {
                surface.invalidate();
                context.frame(&mut surface, &mut tabs);
            }
            surface.snapshot().pixels.clone()
        };
        for theme in [cpui::Theme::light(), cpui::Theme::dark()] {
            let mut shadowless = theme;
            shadowless.shadow = shadowless.shadow.alpha(0.0);
            assert!(
                render(theme) == render(shadowless),
                "tab selection painted a shadow"
            );
        }
    }

    #[test]
    fn enabled_sidebar_dot_uses_readable_ink_and_preserves_link_hit_target() {
        struct Sidebar(Workspace);

        impl App for Sidebar {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                self.0.section_links(ui);
            }
        }

        let mut saved = Settings::default();
        saved.general.enabled = false;
        saved.resource_thresholds.enabled = true;
        saved.keep_running.enabled = false;
        let mut settings = SettingsEditor::with_settings(saved);
        let runtime = Session::for_test(&mut settings);
        let mut app = Sidebar(Workspace::new(
            settings,
            runtime,
            Vec::new(),
            AdvancedEditors::for_test(),
            interrupt_timing::unexpected_capture,
        ));
        for (contrast, accent, ink) in [
            (false, 0x66ddaa, 0x66ddaa),
            (false, 0x121212, 0xefb747),
            (true, 0x66ddaa, 0xffffff),
        ] {
            app.0.navigate(Page::Watchdog);
            app.0.settings_pages.contrast_theme_active = contrast;
            let mut theme = cpui::Theme::dark();
            theme.motion = 0.0;
            theme.foreground = Color::hex(0xffffff);
            theme.accent = Color::hex(accent);
            theme.ring = Color::hex(0xefb747);
            let mut context = cpui::Context::new(theme);
            let mut surface = cpui::Offscreen::new(340.0, 450.0, 1.0).expect("sidebar surface");
            context.frame(&mut surface, &mut app);
            let item = |page: Page| {
                let label = page.label();
                context
                    .accessibility()
                    .nodes
                    .into_iter()
                    .find(|(_, node)| node.role() == Role::Link && node.label() == Some(&label))
                    .expect("sidebar link")
                    .1
            };
            let enabled = item(Page::ResourceThresholds);
            let disabled = item(Page::KeepRunning);
            assert_eq!(enabled.description(), Some(t!("common.enabled").as_ref()));
            assert_eq!(disabled.description(), None);

            let dot_center = |bounds: cpui::accesskit::Rect| {
                (
                    bounds.x1 - f64::from(FEATURE_DOT_INSET) - f64::from(FEATURE_DOT_SIZE) / 2.0,
                    bounds.y0.midpoint(bounds.y1),
                )
            };
            let pixel = |(x, y): (f64, f64)| {
                let snapshot = surface.snapshot();
                snapshot.pixels[y as usize * snapshot.width as usize + x as usize] & 0x00ff_ffff
            };
            let center = dot_center(enabled.bounds().expect("enabled link bounds"));
            assert_eq!(pixel(center), ink);
            assert_ne!(
                pixel(dot_center(disabled.bounds().expect("disabled link bounds"))),
                ink
            );
            context.input.pointer = Some((center.0 as f32, center.1 as f32));
            (context.input.pressed, context.input.down) = (true, true);
            context.frame(&mut surface, &mut app);
            (context.input.released, context.input.down) = (true, false);
            context.frame(&mut surface, &mut app);
            assert_eq!(app.0.page, Page::ResourceThresholds);
        }
    }

    #[test]
    fn destination_cards_navigate_from_the_full_card_and_keyboard() {
        struct Links(Workspace);

        impl App for Links {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                self.0.links(ui);
            }
        }

        let mut saved = Settings::default();
        saved.general.enabled = false;
        saved.general.show_feature_status_on_cards = true;
        saved.resource_thresholds.enabled = true;
        saved.keep_running.enabled = false;
        let mut settings = SettingsEditor::with_settings(saved);
        let runtime = Session::for_test(&mut settings);
        let mut app = Links(Workspace::new(
            settings,
            runtime,
            Vec::new(),
            AdvancedEditors::for_test(),
            interrupt_timing::unexpected_capture,
        ));
        app.0.reader = ReaderState::Unavailable;
        app.0.metrics_reader = ReaderState::Unavailable;
        let target = Page::ResourceThresholds;
        let label = format!("{}, {}", target.label(), t!("common.enabled"));
        let mut theme = cpui::Theme::dark();
        theme.motion = 0.0;
        let mut surface = cpui::Offscreen::new(560.0, 540.0, 1.0).expect("destination cards");
        let mut context = cpui::Context::new(theme);
        app.0.navigate(Page::Watchdog);
        context.frame(&mut surface, &mut app);
        let tree = context.accessibility();
        let disabled = format!("{}, {}", Page::KeepRunning.label(), t!("common.disabled"));
        assert!(tree
            .nodes
            .iter()
            .any(|(_, node)| node.role() == Role::Button && node.label() == Some(&disabled)));
        let (id, node) = tree
            .nodes
            .iter()
            .find(|(_, node)| node.role() == Role::Button && node.label() == Some(&label))
            .expect("resource thresholds card with feature status");
        let bounds = node.bounds().expect("full card bounds");
        assert_eq!(bounds.y1 - bounds.y0, f64::from(DESTINATION_CARD_HEIGHT));
        let middle_y = (bounds.y0 + bounds.y1) / 2.0;
        for (x, y) in [
            (bounds.x0 + 5.0, middle_y),
            (bounds.x1 - 25.0, middle_y),
            ((bounds.x0 + bounds.x1) / 2.0, bounds.y1 - 3.0),
        ] {
            app.0.navigate(Page::Watchdog);
            surface.invalidate();
            context.frame(&mut surface, &mut app);
            context.input.pointer = Some((x as f32, y as f32));
            (context.input.pressed, context.input.down) = (true, true);
            assert_eq!(
                context.frame(&mut surface, &mut app).cursor,
                CursorIcon::Pointer
            );
            (context.input.released, context.input.down) = (true, false);
            context.frame(&mut surface, &mut app);
            assert_eq!(app.0.page, target, "card click at ({x}, {y})");
        }

        app.0.navigate(Page::Watchdog);
        surface.invalidate();
        context.frame(&mut surface, &mut app);
        assert!(
            context.accessibility_action(cpui::accesskit::ActionRequest {
                action: cpui::accesskit::Action::Click,
                target_tree: cpui::accesskit::TreeId::ROOT,
                target_node: *id,
                data: None,
            })
        );
        context.frame(&mut surface, &mut app);
        assert_eq!(app.0.page, target);

        for key in [Key::Enter, Key::Space] {
            let mut context = cpui::Context::new(theme);
            app.0.navigate(Page::Watchdog);
            context.frame(&mut surface, &mut app);
            context.input.push_key(Key::Tab);
            context.frame(&mut surface, &mut app);
            context.input.push_key(key);
            context.frame(&mut surface, &mut app);
            assert_eq!(app.0.page, target);
        }

        app.0
            .settings
            .edit_global(|draft| draft.general.show_feature_status_on_cards = false);
        app.0.navigate(Page::Watchdog);
        surface.invalidate();
        context.frame(&mut surface, &mut app);
        let tree = context.accessibility();
        let plain_label = target.label();
        assert!(tree
            .nodes
            .iter()
            .any(|(_, node)| node.role() == Role::Button && node.label() == Some(&plain_label)));
    }

    #[test]
    fn floating_save_notice_pushes_the_toast_stack_before_releasing_it() {
        use cpui::accesskit::{Action, ActionRequest, TreeId};
        use std::time::{Duration, Instant};

        struct Notice(Workspace, bool);

        impl App for Notice {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                ui.button("Page action");
                self.0.settings_notice(ui);
                if std::mem::take(&mut self.1) {
                    notifications::report(ui, "Action complete", Tone::Success);
                }
            }
        }

        for (width, height, motion) in [(560.0, 470.0, 0.1), (1400.0, 800.0, 0.0)] {
            let mut saved = Settings::default();
            saved.general.enabled = false;
            let mut settings = SettingsEditor::with_settings(saved);
            let runtime = Session::for_test(&mut settings);
            let mut app = Notice(
                Workspace::new(
                    settings,
                    runtime,
                    vec![],
                    AdvancedEditors::for_test(),
                    interrupt_timing::unexpected_capture,
                ),
                true,
            );
            let mut theme = cpui::Theme::dark();
            theme.motion = motion;
            let mut context = cpui::Context::new(theme);
            let mut surface =
                cpui::Offscreen::new(width, height, 1.0).expect("save notice surface");
            let start = Instant::now();
            let frame = |context: &mut cpui::Context,
                         surface: &mut cpui::Offscreen,
                         app: &mut Notice,
                         ms| {
                context.input.time = Some(start + Duration::from_millis(ms));
                surface.invalidate();
                context.frame(surface, app)
            };
            let button = |context: &cpui::Context, label: &str| {
                context
                    .accessibility()
                    .nodes
                    .into_iter()
                    .find_map(|(id, node)| {
                        (node.role() == Role::Button && node.label() == Some(label))
                            .then(|| node.bounds().map(|bounds| (id, bounds)))
                            .flatten()
                    })
            };
            let toast_bounds = |context: &cpui::Context| {
                context
                    .accessibility()
                    .nodes
                    .into_iter()
                    .find(|(_, node)| {
                        node.role() == Role::Status && node.label() == Some("Action complete")
                    })
                    .and_then(|(_, node)| node.bounds())
                    .expect("action toast bounds")
            };
            let discard = t!("common.discard");
            for ms in (0..=256).step_by(16) {
                frame(&mut context, &mut surface, &mut app, ms);
            }
            let page = button(&context, "Page action").expect("page action");
            let unstacked = toast_bounds(&context);
            assert!(button(&context, &discard).is_none());

            app.0
                .settings
                .edit_global(|draft| draft.general.show_feature_status_on_cards = false);
            let opened = frame(&mut context, &mut surface, &mut app, 272);
            let (_, entering) =
                button(&context, &discard).expect("discard is immediately available");
            let mut previous = toast_bounds(&context).y1;
            let mut steps = usize::from(previous < unstacked.y1);
            for ms in (288..=512).step_by(16) {
                frame(&mut context, &mut surface, &mut app, ms);
                let (_, discard) = button(&context, &discard).expect("discard during entrance");
                let toast = toast_bounds(&context);
                assert!(toast.y1 <= discard.y0 - f64::from(theme.spacing * 1.5));
                assert!(toast.y1 <= previous, "the toast moved down at {ms} ms");
                steps += usize::from(toast.y1 < previous);
                previous = toast.y1;
            }
            let idle = frame(&mut context, &mut surface, &mut app, 528);
            let (id, settled) = button(&context, &discard).expect("discard at rest");
            let stacked = toast_bounds(&context);
            assert_eq!(opened.repaint, motion > 0.0);
            assert_eq!(entering.x0, settled.x0);
            if motion > 0.0 {
                assert!(entering.y0 > settled.y0);
                assert!(steps >= 3, "the toast jumped upward instead of sliding");
            } else {
                assert_eq!(entering.y0, settled.y0);
                assert_eq!(steps, 1);
            }
            assert!(!idle.repaint);
            assert_eq!(button(&context, "Page action"), Some(page));

            assert!(context.accessibility_action(ActionRequest {
                action: Action::Click,
                target_tree: TreeId::ROOT,
                target_node: id,
                data: None,
            }));
            frame(&mut context, &mut surface, &mut app, 544);
            let closing = frame(&mut context, &mut surface, &mut app, 560);
            assert!(!app.0.pending_changes());
            assert_eq!(closing.repaint, motion > 0.0);
            if motion > 0.0 {
                let (_, exiting) = button(&context, &discard).expect("discard during exit");
                assert!(exiting.y0 > settled.y0);
                let save = t!("common.save");
                let accessibility = context.accessibility();
                for label in [&discard, &save] {
                    let (_, node) = accessibility
                        .nodes
                        .iter()
                        .find(|(_, node)| {
                            node.role() == Role::Button && node.label() == Some(label.as_ref())
                        })
                        .expect("button during exit");
                    assert!(node.is_disabled());
                    assert!(!node.supports_action(Action::Click));
                }
                assert_eq!(toast_bounds(&context), stacked);
                let mut previous = stacked.y1;
                let mut steps = 0;
                for ms in (576..=864).step_by(16) {
                    frame(&mut context, &mut surface, &mut app, ms);
                    let bottom = toast_bounds(&context).y1;
                    if button(&context, &discard).is_some() {
                        assert_eq!(bottom, stacked.y1);
                    }
                    assert!(bottom >= previous, "the toast moved upward at {ms} ms");
                    steps += usize::from(bottom > previous);
                    previous = bottom;
                }
                assert!(steps >= 3, "the toast jumped instead of sliding");
                assert!(!frame(&mut context, &mut surface, &mut app, 880).repaint);
            }
            assert!(button(&context, &discard).is_none());
            assert_eq!(toast_bounds(&context), unstacked);
            assert_eq!(button(&context, "Page action"), Some(page));
            let unloaded_plan = t!("processor_power.no_active_plan");
            assert!(!context.accessibility().nodes.iter().any(|(_, node)| {
                node.role() == Role::Status && node.label() == Some(unloaded_plan.as_ref())
            }));
        }
    }

    struct ExitPrompt(Workspace);

    impl App for ExitPrompt {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            if self.0.shutdown.is_some() {
                self.0.ui(ui);
            } else {
                self.0.exit_dialog(ui);
            }
        }
    }

    #[test]
    fn cancelling_exit_preserves_unsaved_settings() {
        crate::ui::test_both_languages(check_cancel_exit);
    }

    fn check_cancel_exit(language: crate::config::AppLanguage) {
        use cpui::accesskit::{Action, ActionRequest, TreeId};

        let mut saved = Settings::default();
        saved.general.enabled = false;
        saved.general.language = language;
        saved.general.show_feature_status_on_cards = true;
        let mut settings = SettingsEditor::with_memory_storage(saved);
        settings.edit_global(|draft| draft.general.show_feature_status_on_cards = false);
        let runtime = Session::for_test(&mut settings);
        let mut app = ExitPrompt(Workspace::new(
            settings,
            runtime,
            Vec::new(),
            AdvancedEditors::for_test(),
            interrupt_timing::unexpected_capture,
        ));
        app.0.request_exit = true;
        let mut theme = cpui::Theme::dark();
        theme.motion = 0.0;
        let mut context = cpui::Context::new(theme);
        context.set_locale(crate::ui::locale(language));
        let mut surface = cpui::Offscreen::new(560.0, 470.0, 1.0).unwrap();
        assert!(!context.frame(&mut surface, &mut app).quit);
        let cancel = t!("common.cancel");
        let (target_node, _) = context
            .accessibility()
            .nodes
            .into_iter()
            .find(|(_, node)| {
                node.role() == Role::Button && node.label() == Some(&cancel) && !node.is_disabled()
            })
            .expect("Cancel button before cleanup starts");
        assert!(context.accessibility_action(ActionRequest {
            action: Action::Click,
            target_tree: TreeId::ROOT,
            target_node,
            data: None,
        }));
        assert!(!context.frame(&mut surface, &mut app).quit);
        surface.invalidate();
        assert!(!context.frame(&mut surface, &mut app).quit);

        assert!(!app.0.request_exit);
        assert!(app.0.shutdown.is_none());
        assert!(app.0.settings.has_unsaved_changes());
        assert!(!app.0.settings.global().general.show_feature_status_on_cards);
        assert!(
            app.0
                .settings
                .persisted()
                .general
                .show_feature_status_on_cards
        );
        assert!(context
            .accessibility()
            .nodes
            .iter()
            .all(|(_, node)| node.role() != Role::Dialog));
    }

    #[test]
    fn shutdown_keeps_the_confirmation_and_replaces_the_chosen_action() {
        crate::ui::test_both_languages(check_shutdown_confirmation);
    }

    fn check_shutdown_confirmation(language: crate::config::AppLanguage) {
        for (action, label) in [
            (ExitAction::Exit, t!("tray.exit")),
            (ExitAction::SaveAndExit, t!("exit_prompt.save_and_exit")),
            (
                ExitAction::ExitWithoutSaving,
                t!("exit_prompt.without_saving"),
            ),
        ] {
            let mut saved = Settings::default();
            saved.general.enabled = false;
            saved.general.language = language;
            let mut settings = SettingsEditor::with_settings(saved);
            if action != ExitAction::Exit {
                settings.edit_global(|draft| draft.general.show_feature_status_on_cards = false);
            }
            let runtime = Session::for_test(&mut settings);
            let mut app = ExitPrompt(Workspace::new(
                settings,
                runtime,
                Vec::new(),
                AdvancedEditors::for_test(),
                interrupt_timing::unexpected_capture,
            ));
            app.0.request_exit = true;
            let mut theme = cpui::Theme::dark();
            theme.motion = 0.0;
            let mut context = cpui::Context::new(theme);
            context.set_locale(crate::ui::locale(language));
            let mut surface = cpui::Offscreen::new(560.0, 470.0, 1.0).unwrap();
            context.frame(&mut surface, &mut app);

            let title = t!("exit_prompt.title");
            let dialog = |context: &cpui::Context| {
                context
                    .accessibility()
                    .nodes
                    .into_iter()
                    .find_map(|(id, node)| {
                        (node.role() == Role::Dialog && node.label() == Some(&title))
                            .then(|| (id, node.bounds().unwrap()))
                    })
                    .expect("exit confirmation")
            };
            let before = dialog(&context);
            let button = |context: &cpui::Context, label: &str| {
                context
                    .accessibility()
                    .nodes
                    .into_iter()
                    .find(|(_, node)| node.role() == Role::Button && node.label() == Some(label))
                    .expect("exit action")
            };
            let (action_id, active) = button(&context, &label);
            assert!(!active.is_disabled());
            let fill = |surface: &cpui::Offscreen, bounds: cpui::accesskit::Rect| {
                let snapshot = surface.snapshot();
                let x = bounds.x0.midpoint(bounds.x1) as usize;
                let y = bounds.y0 as usize + 4;
                snapshot.pixels[y * snapshot.width as usize + x]
            };
            let color = fill(&surface, active.bounds().unwrap());

            if action == ExitAction::SaveAndExit {
                app.0.settings.cancel();
            }
            let (finished, done) = mpsc::channel();
            app.0.shutdown = Some(Shutdown::Restoring {
                done,
                capture_handed_off: false,
                action,
                notice_at: Instant::now() + EXIT_DELAY_NOTICE_AFTER,
            });
            surface.invalidate();
            context.frame(&mut surface, &mut app);

            assert_eq!(dialog(&context), before);
            let (exiting_id, exiting) = button(&context, &t!("exit_prompt.exiting"));
            assert_eq!(exiting_id, action_id);
            assert_ne!(fill(&surface, exiting.bounds().unwrap()), color);
            assert!(context
                .accessibility()
                .nodes
                .iter()
                .all(|(_, node)| { node.role() != Role::Button || node.is_disabled() }));

            context.input.push_key(Key::Escape);
            context.frame(&mut surface, &mut app);
            surface.invalidate();
            context.frame(&mut surface, &mut app);
            assert_eq!(dialog(&context), before);

            if let Some(Shutdown::Restoring { notice_at, .. }) = &mut app.0.shutdown {
                *notice_at = Instant::now();
            }
            let shows_message = |context: &cpui::Context, label: &str| {
                context
                    .accessibility()
                    .nodes
                    .iter()
                    .any(|(_, node)| node.label() == Some(label) || node.value() == Some(label))
            };
            surface.invalidate();
            context.frame(&mut surface, &mut app);
            assert_eq!(dialog(&context), before);
            assert!(shows_message(&context, &t!("exit_prompt.still_restoring")));

            finished
                .send(Err("simulated restore failure".into()))
                .unwrap();
            surface.invalidate();
            context.frame(&mut surface, &mut app);
            assert_eq!(dialog(&context), before);
            assert!(shows_message(&context, &t!("exit_prompt.unconfirmed")));
            assert!(!button(&context, &t!("tray.exit")).1.is_disabled());
        }
    }

    #[test]
    fn successful_cleanup_keeps_requesting_exit_across_render_passes() {
        let mut saved = Settings::default();
        saved.general.enabled = false;
        let mut settings = SettingsEditor::with_settings(saved);
        let runtime = Session::for_test(&mut settings);
        let mut workspace = Workspace::new(
            settings,
            runtime,
            Vec::new(),
            AdvancedEditors::for_test(),
            interrupt_timing::unexpected_capture,
        );
        let (finished, done) = mpsc::channel();
        workspace.shutdown = Some(Shutdown::Restoring {
            done,
            capture_handed_off: false,
            action: ExitAction::Exit,
            notice_at: Instant::now() + EXIT_DELAY_NOTICE_AFTER,
        });
        finished.send(Ok(())).unwrap();
        drop(finished);

        let mut context = cpui::Context::new(cpui::Theme::dark());
        let mut surface = cpui::Offscreen::new(560.0, 470.0, 1.0).unwrap();
        for _ in 0..2 {
            surface.invalidate();
            assert!(context.frame(&mut surface, &mut workspace).quit);
            assert!(matches!(workspace.shutdown, Some(Shutdown::Confirmed)));
        }
    }

    #[test]
    fn shutdown_worker_disconnect_without_result_requires_explicit_exit() {
        crate::ui::test_both_languages(check_disconnected_exit);
    }

    fn check_disconnected_exit(language: crate::config::AppLanguage) {
        use cpui::accesskit::{Action, ActionRequest, TreeId};

        let mut saved = Settings::default();
        saved.general.enabled = false;
        saved.general.language = language;
        let mut settings = SettingsEditor::with_settings(saved);
        let runtime = Session::for_test(&mut settings);
        let mut workspace = Workspace::new(
            settings,
            runtime,
            Vec::new(),
            AdvancedEditors::for_test(),
            interrupt_timing::unexpected_capture,
        );
        let (finished, done) = mpsc::channel();
        workspace.shutdown = Some(Shutdown::Restoring {
            done,
            capture_handed_off: false,
            action: ExitAction::Exit,
            notice_at: Instant::now() + EXIT_DELAY_NOTICE_AFTER,
        });
        drop(finished);

        let mut theme = cpui::Theme::dark();
        theme.motion = 0.0;
        let mut context = cpui::Context::new(theme);
        context.set_locale(crate::ui::locale(language));
        let mut surface = cpui::Offscreen::new(560.0, 470.0, 1.0).unwrap();
        assert!(!context.frame(&mut surface, &mut workspace).quit);
        assert!(matches!(workspace.shutdown, Some(Shutdown::Unconfirmed)));

        context.input.push_key(Key::Escape);
        assert!(!context.frame(&mut surface, &mut workspace).quit);
        surface.invalidate();
        assert!(!context.frame(&mut surface, &mut workspace).quit);
        assert!(matches!(workspace.shutdown, Some(Shutdown::Unconfirmed)));

        let nodes = context.accessibility().nodes;
        let message = t!("exit_prompt.unconfirmed");
        assert!(nodes
            .iter()
            .any(|(_, node)| node.label() == Some(&message) || node.value() == Some(&message)));
        let exit = t!("tray.exit");
        let (target_node, _) = nodes
            .into_iter()
            .find(|(_, node)| {
                node.role() == Role::Button && node.label() == Some(&exit) && !node.is_disabled()
            })
            .expect("Exit button for unconfirmed cleanup");
        assert!(!context.accessibility().nodes.iter().any(|(_, node)| {
            node.role() == Role::Button && node.label() == Some(t!("common.cancel").as_ref())
        }));
        assert!(context.accessibility_action(ActionRequest {
            action: Action::Click,
            target_tree: TreeId::ROOT,
            target_node,
            data: None,
        }));
        assert!(context.frame(&mut surface, &mut workspace).quit);
    }

    #[test]
    fn save_and_exit_review_pending_tuning_before_writing_settings() {
        struct ReviewFlow(Workspace, Option<String>);

        impl App for ReviewFlow {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                if let Some(error) = self.1.take() {
                    self.0.report_save_error(ui, true, error);
                }
                if self.0.navigation_available(ui) {
                    self.0.settings_notice(ui);
                }
                self.0.exit_dialog(ui);
                self.0.tuning_review(ui);
            }
        }

        let mut saved = Settings::default();
        saved.general.enabled = false;
        let mut settings = SettingsEditor::with_settings(saved);
        let runtime = Session::for_test(&mut settings);
        settings.edit_global(|draft| draft.general.show_feature_status_on_cards = false);
        let tuning = advanced_power_plan::Editor::with_pending_fixture();
        let mut workspace = Workspace::new(
            settings,
            runtime,
            Vec::new(),
            AdvancedEditors::for_test(),
            interrupt_timing::unexpected_capture,
        );
        workspace.reader = ReaderState::Unavailable;
        workspace.metrics_reader = ReaderState::Unavailable;
        workspace.advanced_power_plan = tuning;
        let mut test = Harness::with(
            Setup::new()
                .size(840, 620)
                .theme(cpui::Theme::dark())
                .fonts(cpui::FontSet::default()),
            ReviewFlow(workspace, None),
        );
        let button = |test: &Harness<ReviewFlow>, label: &str| {
            test.find(Role::Button, label)
                .filter(|button| !button.node.is_disabled())?
                .node
                .bounds()
        };
        for (exit, label) in [
            (false, t!("common.save")),
            (true, t!("exit_prompt.save_and_exit")),
        ] {
            test.app.0.request_exit = exit;
            test.frame();
            assert!(button(&test, &label).is_some());
            test.click(Role::Button, &label);
            test.frame();

            assert!(button(&test, &t!("settings.apply")).is_some());
            assert_eq!(test.app.0.exit_after_tuning_review, exit);
            assert!(test.app.0.settings.has_unsaved_changes());

            test.key(Key::Escape);
            test.frame();

            assert!(button(&test, &t!("settings.apply")).is_none());
            let footer = button(&test, &label).expect("enabled save button after cancellation");
            assert!(test.app.0.settings.has_unsaved_changes());
            assert!(test.app.0.advanced_power_plan.has_pending_changes());
            assert!(test.app.0.shutdown.is_none());
            if exit {
                let error = "The settings file could not be saved.";
                test.app.1 = Some(error.into());
                test.frame();
                assert_eq!(button(&test, &label), Some(footer));
                assert!(test.find(Role::Status, error).is_some());
            }
        }
    }

    #[test]
    fn tray_retains_rule_filter_sort_scroll_focus_undo_and_navigation() {
        use crate::application::process_rules::new_app_suspension_rule;

        struct View(Workspace);
        impl App for View {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                self.0.workspace(ui);
                self.0.settings_notice(ui);
                self.0.finish_frame(ui);
            }
        }

        crate::ui::test_both_languages(|language| {
            let mut saved = Settings::default();
            saved.general.enabled = false;
            saved.general.language = language;
            saved.app_suspension.suspendable_apps = (0..40)
                .rev()
                .map(|id| new_app_suspension_rule(format!(r"C:\Apps\Fixture{id:02}.exe").into()))
                .collect();
            saved
                .app_suspension
                .suspendable_apps
                .insert(0, new_app_suspension_rule(r"C:\Apps\Excluded.exe".into()));
            let mut settings = SettingsEditor::with_memory_storage(saved);
            let session = Session::for_test(&mut settings);
            let mut test = Harness::with(
                Setup::new().size(1400, 800).theme(cpui::Theme::dark()),
                View(Workspace::new(
                    settings,
                    session,
                    Vec::new(),
                    AdvancedEditors::for_test(),
                    interrupt_timing::unexpected_capture,
                )),
            );
            test.frame();
            assert!(!test.app.0.lifecycle.keeps_view());
            let toggle = |settings: &mut Settings| {
                settings.general.show_feature_status_on_cards =
                    !settings.general.show_feature_status_on_cards;
            };
            test.app.0.settings.edit_global(toggle);
            test.frame();
            assert!(test.app.0.lifecycle.keeps_view());
            test.app.0.settings.edit_global(toggle);
            test.app.0.navigate(Page::AppSuspension);
            test.frame();
            test.click(Role::Tab, &t!("common.rules"));
            test.frame();
            let search = t!("common.search_rules");
            test.click(Role::TextInput, &search);
            test.type_text("Fixture");
            test.frame();
            assert!(test.find(Role::Label, "Excluded.exe").is_none());
            assert!(test.find(Role::Label, "Fixture39.exe").is_some());
            let header = test.get(Role::ColumnHeader, &t!("process_list.app_name"));
            test.click_at(header.center());
            test.frame();
            let first = test.get(Role::Label, "Fixture00.exe");
            test.scroll_at(first.center(), 0.0, 800.0);
            test.frame();
            assert!(test.find(Role::Label, "Fixture00.exe").is_none());
            test.click(Role::TextInput, &search);
            let rows = |test: &Harness<View>| {
                test.all(Role::Label)
                    .into_iter()
                    .filter(|row| row.name().is_some_and(|name| name.starts_with("Fixture")))
                    .map(|row| (row.name().unwrap().to_owned(), row.node.bounds()))
                    .collect::<Vec<_>>()
            };
            let before = rows(&test);
            assert!(!before.is_empty());
            assert!(test.app.0.lifecycle.keeps_view());
            test.app.0.park_readings();
            test.frame();
            assert_eq!(rows(&test), before);
            assert_eq!(
                test.ctx.accessibility().focus,
                test.get(Role::TextInput, &search).id
            );
            test.shortcut(Shortcut::new('z').ctrl());
            test.frame();
            assert!(test.find(Role::Label, "Excluded.exe").is_some());
            assert_eq!(test.app.0.page, Page::AppSuspension);
            test.app.0.navigate_history(false);
            assert_eq!(test.app.0.page, Page::Dashboard);
            test.app.0.navigate_history(true);
            assert_eq!(test.app.0.page, Page::AppSuspension);
        });
    }

    #[test]
    fn floating_notices_leave_the_editor_viewport_and_scroll_range_intact() {
        use crate::application::process_rules::new_app_suspension_rule;
        use cpui::accesskit::{Action, ActionRequest, TreeId};

        struct Content(Workspace);

        impl App for Content {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                self.0.workspace(ui);
                if self.0.navigation_available(ui) {
                    self.0.settings_notice(ui);
                }
                self.0.show_pending_toasts(ui);
            }
        }

        let mut saved = Settings::default();
        saved.general.enabled = false;
        saved.app_suspension.suspendable_apps = (0..32)
            .map(|index| new_app_suspension_rule(format!(r"C:\Apps\Fixture{index}.exe").into()))
            .collect();
        let mut editor = SettingsEditor::with_settings(saved);
        let runtime = Session::for_test(&mut editor);
        let mut workspace = Workspace::new(
            editor,
            runtime,
            Vec::new(),
            AdvancedEditors::for_test(),
            interrupt_timing::unexpected_capture,
        );
        workspace.reader = ReaderState::Unavailable;
        workspace.metrics_reader = ReaderState::Unavailable;
        workspace.navigate(Page::AppSuspension);
        let mut app = Content(workspace);

        let mut theme = cpui::Theme::dark();
        theme.motion = 0.0;
        let mut context = cpui::Context::new(theme);
        let mut surface = cpui::Offscreen::new(1400.0, 800.0, 1.0).expect("rules editor surface");
        let find = |context: &cpui::Context, role, label: Option<&str>| {
            context
                .accessibility()
                .nodes
                .into_iter()
                .find(|(_, node)| {
                    node.role() == role && label.is_none_or(|s| node.label() == Some(s))
                })
                .expect("rules editor element")
        };
        let act = |context: &mut cpui::Context, action, target_node| {
            assert!(context.accessibility_action(ActionRequest {
                action,
                target_tree: TreeId::ROOT,
                target_node,
                data: None,
            }));
        };

        context.frame(&mut surface, &mut app);
        let rules = find(&context, Role::Tab, Some(&t!("common.rules"))).0;
        act(&mut context, Action::Click, rules);
        context.frame(&mut surface, &mut app);
        let (table_id, table) = find(&context, Role::Table, None);
        let initial = table.bounds().expect("table bounds");
        // The native scrollbar gutter sits inside the table frame.
        assert_eq!(initial.y1, 784.0, "workspace bottom inset");

        const LAST_RULE: &str = "UnsavedFixture.exe";
        app.0.settings.edit_global(|settings| {
            settings
                .app_suspension
                .suspendable_apps
                .push(new_app_suspension_rule(
                    r"C:\Apps\UnsavedFixture.exe".into(),
                ));
        });
        app.0
            .pending_toasts
            .push((Tone::Success, "Test toast".into()));
        surface.invalidate();
        context.frame(&mut surface, &mut app);
        context.frame(&mut surface, &mut app);
        let (_, table) = find(&context, Role::Table, None);
        assert_eq!(
            table.bounds(),
            Some(initial),
            "Save must not shrink the table"
        );

        context.input.pointer = Some((1379.0, initial.y0 as f32 + 20.0));
        context.input.scroll = 256.0;
        context.frame(&mut surface, &mut app);
        let scrolled = find(&context, Role::Table, None)
            .1
            .bounds()
            .expect("table bounds");
        assert_eq!(
            scrolled, initial,
            "the notice must add no page scroll range"
        );

        let notice_title = t!("unsaved.title");
        let padding = f64::from(theme.spacing * 1.5);
        let notice = context
            .accessibility()
            .nodes
            .into_iter()
            .find(|(_, node)| node.value() == Some(notice_title.as_ref()))
            .and_then(|(_, node)| node.bounds())
            .expect("floating Save title bounds");
        let (_, toast) = find(&context, Role::Status, Some("Test toast"));
        let toast = toast.bounds().expect("toast bounds");
        assert_eq!((toast.x0 + toast.x1) / 2.0, 700.0);
        assert!(
            toast.y1 <= notice.y0 - padding,
            "{toast:?} overlaps {notice:?}"
        );
        let (_, save) = find(&context, Role::Button, Some(&t!("common.save")));
        let save = save.bounds().expect("save action bounds");
        assert!(save.x0 >= notice.x1 && save.y0 < notice.y1);

        act(&mut context, Action::Focus, table_id);
        context.frame(&mut surface, &mut app);
        context.input.push_key(Key::End);
        context.frame(&mut surface, &mut app);
        context.frame(&mut surface, &mut app);
        let last = context
            .accessibility()
            .nodes
            .into_iter()
            .find(|(_, node)| node.value() == Some(LAST_RULE))
            .and_then(|(_, node)| node.bounds())
            .expect("last rule visible after pressing End");
        assert!(last.y0 >= initial.y0 && last.y1 <= initial.y1);
        let discard = find(&context, Role::Button, Some(&t!("common.discard"))).0;
        act(&mut context, Action::Click, discard);
        context.frame(&mut surface, &mut app);
        assert!(!app.0.pending_changes());
        assert_eq!(find(&context, Role::Table, None).1.bounds(), Some(initial));
        let (_, remaining) = find(&context, Role::Status, Some("Test toast"));
        let remaining = remaining.bounds().expect("toast after discarding");
        assert!(remaining.y1 > toast.y1);

        app.0.navigate(Page::Dashboard);
        surface.invalidate();
        context.frame(&mut surface, &mut app);
        assert_eq!(
            find(&context, Role::Status, Some("Test toast")).1.bounds(),
            Some(remaining)
        );
        app.0.navigate(Page::AppSuspension);

        let mut surface = cpui::Offscreen::new(560.0, 470.0, 1.0).expect("compact editor surface");
        let mut compact_theme = cpui::Theme::light();
        compact_theme.motion = 0.0;
        let mut context = cpui::Context::new(compact_theme);
        context.set_system_text_scale(2.25);
        app.0.settings.edit_global(|settings| {
            settings.general.show_feature_status_on_cards = false;
        });
        app.0
            .pending_toasts
            .push((Tone::Success, "Test toast".into()));
        context.frame(&mut surface, &mut app);
        context.frame(&mut surface, &mut app);
        let (_, toast) = find(&context, Role::Status, Some("Test toast"));
        let toast = toast.bounds().expect("compact toast bounds");
        assert!(toast.width() <= 420.0 && toast.x0 >= 70.0, "{toast:?}");
        let notice = context
            .accessibility()
            .nodes
            .into_iter()
            .find(|(_, node)| node.value() == Some(notice_title.as_ref()))
            .and_then(|(_, node)| node.bounds())
            .expect("compact Save title bounds");
        assert!(
            toast.y1 <= notice.y0 - padding,
            "{toast:?} overlaps {notice:?}"
        );
        let (_, save) = find(&context, Role::Button, Some(&t!("common.save")));
        let save = save.bounds().expect("compact save action bounds");
        assert!(save.y0 >= notice.y1, "the actions wrap below the title");
    }

    #[test]
    fn power_profile_selector_stays_in_place_on_tabs_that_ignore_the_profile() {
        use cpui::accesskit::{Action, ActionRequest, TreeId};

        struct Header(Workspace, bool);

        impl App for Header {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                self.0.page_header(ui, self.1);
            }
        }

        let mut saved = Settings::default();
        saved.general.enabled = false;
        let mut settings = SettingsEditor::with_settings(saved);
        let runtime = Session::for_test(&mut settings);
        let mut fixture = Header(
            Workspace::new(
                settings,
                runtime,
                Vec::new(),
                AdvancedEditors::for_test(),
                interrupt_timing::unexpected_capture,
            ),
            false,
        );
        let profile_label = t!("power_source.editing_profile");
        let find_profile = |context: &cpui::Context, role| {
            context
                .accessibility()
                .nodes
                .into_iter()
                .find(|(_, node)| {
                    node.role() == role
                        && node
                            .label()
                            .is_some_and(|label| label.starts_with(profile_label.as_ref()))
                })
                .expect("visible power source control")
                .1
        };
        for (width, mut theme) in [(560.0, cpui::Theme::dark()), (1280.0, cpui::Theme::light())] {
            let compact = width < 720.0;
            fixture.1 = compact;
            theme.motion = 0.0;
            let mut context = cpui::Context::new(theme);
            let mut surface = cpui::Offscreen::new(width, 220.0, 1.0).expect("editor header");
            let role = if compact {
                Role::ComboBox
            } else {
                Role::RadioGroup
            };
            for (page, shared_view) in [
                (Page::ProcessPriority, "process_priority.at_launch"),
                (Page::IoPriority, "process_priority.at_launch"),
                (Page::MemoryPriority, "process_priority.at_launch"),
                (Page::CpuSetsSoft, "common.presets"),
                (Page::ProcessorAffinityHard, "common.presets"),
                (Page::AdaptiveEngine, "common.status"),
            ] {
                fixture.0.navigate(page);
                fixture
                    .0
                    .settings
                    .select_power_source(PowerSourceProfile::OnBattery);
                surface.invalidate();
                context.frame(&mut surface, &mut fixture);
                let initial = find_profile(&context, role)
                    .bounds()
                    .expect("profile bounds");
                let selected = fixture.0.settings.selected_power_source();
                for (view, disabled) in [(shared_view, true), ("common.setup", false)] {
                    let mut click = |role, label: &str| {
                        let target_node = context
                            .accessibility()
                            .nodes
                            .into_iter()
                            .find(|(_, node)| node.role() == role && node.label() == Some(label))
                            .unwrap_or_else(|| panic!("{label} at {width}px"))
                            .0;
                        assert!(context.accessibility_action(ActionRequest {
                            action: Action::Click,
                            target_tree: TreeId::ROOT,
                            target_node,
                            data: None,
                        }));
                        context.frame(&mut surface, &mut fixture);
                    };
                    if compact {
                        click(Role::ComboBox, &t!("nav.feature_view"));
                        click(Role::ListBoxOption, &t!(view));
                    } else {
                        click(Role::Tab, &t!(view));
                    }
                    let profile = find_profile(&context, role);
                    assert_eq!(profile.bounds(), Some(initial), "{view} at {width}px");
                    assert_eq!(fixture.0.settings.selected_power_source(), selected);
                    if compact {
                        assert_eq!(profile.is_disabled(), disabled);
                    } else {
                        let tree = context.accessibility();
                        for key in ["power_source.plugged_in", "power_source.on_battery"] {
                            let label = t!(key);
                            let (_, segment) = tree
                                .nodes
                                .iter()
                                .find(|(_, node)| {
                                    node.role() == Role::RadioButton && node.label() == Some(&label)
                                })
                                .expect("visible power source segment");
                            let battery_blocked = key == "power_source.on_battery"
                                && PowerProfileStatus::read().no_system_battery;
                            assert_eq!(segment.is_disabled(), disabled || battery_blocked);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn cpu_presets_and_status_use_page_tabs_at_both_widths() {
        use cpui::accesskit::{Action, ActionRequest, TreeId};

        struct Content(Workspace);

        impl App for Content {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                self.0.workspace(ui);
            }
        }

        let mut saved = Settings::default();
        saved.general.enabled = false;
        saved.adaptive_engine_presets = (1..=30)
            .map(|number| {
                crate::application::adaptive_presets::capture_adaptive_engine_preset(
                    &saved.adaptive_engine_process,
                    format!("Test preset {number}"),
                )
            })
            .collect();
        let mut theme = cpui::Theme::dark();
        theme.motion = 0.0;
        let add = t!("common.add_preset");
        let name = t!("adaptive_engine.preset_name");
        for width in [560.0, 1280.0] {
            let mut settings = SettingsEditor::with_settings(saved.clone());
            let runtime = Session::for_test(&mut settings);
            let mut app = Content(Workspace::new(
                settings,
                runtime,
                Vec::new(),
                AdvancedEditors::for_test(),
                interrupt_timing::unexpected_capture,
            ));
            app.0.navigate(Page::AdaptiveEngine);
            let mut surface = cpui::Offscreen::new(width, 470.0, 1.0).expect("CPU presets surface");
            let mut context = cpui::Context::new(theme);
            context.frame(&mut surface, &mut app);
            let source_bounds = |context: &cpui::Context| {
                let label = t!("power_source.editing_profile");
                context
                    .accessibility()
                    .nodes
                    .into_iter()
                    .find_map(|(_, node)| {
                        (matches!(node.role(), Role::ComboBox | Role::RadioGroup)
                            && node
                                .label()
                                .is_some_and(|text| text.starts_with(label.as_ref())))
                        .then(|| node.bounds())
                        .flatten()
                    })
                    .expect("power source selector bounds")
            };
            let source_before = source_bounds(&context);
            if width == 1280.0 {
                let expected = [
                    "common.setup",
                    "common.presets",
                    "common.exclusions",
                    "common.status",
                ]
                .map(|key| t!(key));
                let tree = context.accessibility();
                let feature_tabs = tree
                    .nodes
                    .iter()
                    .filter(|(_, node)| node.role() == Role::Tab)
                    .filter_map(|(_, node)| node.label())
                    .filter(|label| expected.iter().any(|tab| tab.as_ref() == *label));
                assert!(feature_tabs.eq(expected.iter().map(|tab| tab.as_ref())));
            }
            let mut select_tab = |context: &mut cpui::Context, app: &mut Content, label: &str| {
                let mut click = |role, label: &str| {
                    let target_node = context
                        .accessibility()
                        .nodes
                        .iter()
                        .find(|(_, node)| node.role() == role && node.label() == Some(label))
                        .unwrap_or_else(|| panic!("{label} at {width}px"))
                        .0;
                    assert!(context.accessibility_action(ActionRequest {
                        action: Action::Click,
                        target_tree: TreeId::ROOT,
                        target_node,
                        data: None,
                    }));
                    context.frame(&mut surface, app);
                };
                if width == 560.0 {
                    click(Role::ComboBox, &t!("nav.feature_view"));
                    click(Role::ListBoxOption, label);
                } else {
                    click(Role::Tab, label);
                }
            };
            select_tab(&mut context, &mut app, &t!("common.status"));
            assert!(app.0.cpu.tab(Page::AdaptiveEngine) == cpu_pages::Tab::Status);
            assert_eq!(source_bounds(&context), source_before);
            let activity = t!("common.process_activity");
            assert!(context.accessibility().nodes.iter().any(|(_, node)| {
                node.label() == Some(&activity) || node.value() == Some(&activity)
            }));
            select_tab(&mut context, &mut app, &t!("common.presets"));
            let button = |context: &cpui::Context| {
                context
                    .accessibility()
                    .nodes
                    .into_iter()
                    .find(|(_, node)| node.role() == Role::Button && node.label() == Some(&add))
                    .expect("Add preset action")
                    .1
                    .bounds()
                    .expect("Add preset bounds")
            };
            let bounds = button(&context);
            let table = context
                .accessibility()
                .nodes
                .into_iter()
                .find_map(|(_, node)| {
                    (node.role() == Role::Table)
                        .then(|| node.bounds())
                        .flatten()
                })
                .expect("preset table bounds");
            assert!(bounds.y1 <= table.y0, "{bounds:?} overlaps {table:?}");
            let x = bounds.x0.midpoint(bounds.x1) as f32;
            context.input.pointer = Some((
                table.x0.midpoint(table.x1) as f32,
                table.y0.midpoint(table.y1) as f32,
            ));
            context.input.scroll = 320.0;
            context.frame(&mut surface, &mut app);
            assert_eq!(button(&context), bounds);

            context.input.pointer = Some((x, bounds.y0.midpoint(bounds.y1) as f32));
            (context.input.pressed, context.input.down) = (true, true);
            context.frame(&mut surface, &mut app);
            (context.input.released, context.input.down) = (true, false);
            context.frame(&mut surface, &mut app);
            surface.invalidate();
            context.frame(&mut surface, &mut app);
            assert!(context.accessibility().nodes.iter().any(|(_, node)| {
                node.role() == Role::TextInput && node.label() == Some(&name)
            }));
        }
    }

    #[test]
    fn every_workspace_route_renders_with_stock_cpui_widgets() {
        use crate::action_log::{ActionLogEntry, ActionLogFeature, ActionLogResult};
        use cpui::accesskit::Role;

        struct Content(Workspace);

        impl App for Content {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                self.0.workspace(ui);
            }
        }

        let mut saved = Settings::default();
        saved.general.enabled = false;
        saved.general.check_for_updates = false;
        saved.general.show_enabled_feature_counts = true;
        saved.advanced.show_advanced_controls = true;
        saved.keep_running.enabled = true;
        let mut editor = SettingsEditor::with_settings(saved);
        let runtime = Session::for_test(&mut editor);
        let mut workspace = Workspace::new(
            editor,
            runtime.clone(),
            Vec::new(),
            AdvancedEditors::for_test(),
            interrupt_timing::unexpected_capture,
        );
        workspace.reader = ReaderState::Unavailable;
        workspace.metrics_reader = ReaderState::Unavailable;
        let latest_entry = ActionLogEntry {
            sequence: 2,
            batch_id: 1,
            timestamp_epoch_ms: 1_700_000_000_000,
            feature: ActionLogFeature::ProcessPriority,
            process_id: Some(1234),
            process_name: "example.exe".into(),
            result: ActionLogResult::Applied,
            reason: "Applied fixture rule".into(),
        };
        workspace.status.log.entries = Arc::from([
            ActionLogEntry {
                sequence: 1,
                reason: "Older fixture rule".into(),
                ..latest_entry.clone()
            },
            latest_entry,
        ]);
        let plan_status = Arc::make_mut(&mut workspace.status.power.plan);
        plan_status.current_guid = Some("adaptive-fixture".into());
        plan_status.target_guid = Some("adaptive-fixture".into());
        plan_status.owner = Some(crate::power::decision::PowerPlanOwner::AdaptiveProcessorPower);
        workspace.processes.record(process_list::grouped_fixture());
        let mut content = Content(workspace);
        let column_bounds = |context: &cpui::Context, label: &str| {
            context
                .accessibility()
                .nodes
                .into_iter()
                .find(|(_, node)| node.role() == Role::ColumnHeader && node.label() == Some(label))
                .and_then(|(_, node)| node.bounds())
                .expect("Workspace table column")
        };
        for (width, height, mut theme) in [
            (560.0, 470.0, cpui::Theme::dark()),
            (1120.0, 680.0, cpui::Theme::light()),
            (1400.0, 620.0, cpui::Theme::light()),
        ] {
            theme.motion = 0.0;
            let mut surface =
                cpui::Offscreen::new(width, height, 1.0).expect("create CPUI test surface");
            let mut context = cpui::Context::new(theme);
            for section in Page::sections() {
                let child_pages = section
                    .pages
                    .iter()
                    .copied()
                    .filter(|&page| page != section.landing_page);
                for page in std::iter::once(section.landing_page).chain(child_pages) {
                    content.0.navigate(page);
                    surface.invalidate();
                    assert!(
                        context.frame(&mut surface, &mut content).drawn,
                        "{} at {width}px",
                        page.label()
                    );
                    if page != Page::Dashboard {
                        let title = page.label();
                        let charging_status = t!("dashboard.charging_status");
                        let view_log = t!("dashboard.view_log");
                        let tree = context.accessibility();
                        assert!(
                            tree.nodes.iter().any(|(_, node)| {
                                node.role() == Role::Heading && node.label() == Some(title.as_str())
                            }),
                            "page heading for {title} at {width}px"
                        );
                        assert!(
                            !tree.nodes.iter().any(|(_, node)| {
                                (node.role() == Role::Label
                                    && node.value() == Some(&charging_status))
                                    || (node.role() == Role::Button
                                        && node.label() == Some(&view_log))
                            }),
                            "standalone status on {title} at {width}px"
                        );
                    }
                    if matches!(page, Page::ExperimentalFeatures | Page::AdaptiveEngine) {
                        let tree = context.accessibility();
                        let run_label = t!("interrupt_timing.run");
                        assert!(
                            !tree.nodes.iter().any(|(_, node)| {
                                node.role() == Role::Button && node.label() == Some(&run_label)
                            }),
                            "Run diagnostic belongs in the modal"
                        );
                        if page == Page::ExperimentalFeatures {
                            let diagnostics = t!("settings.diagnostics");
                            let heading = tree
                                .nodes
                                .iter()
                                .find(|(_, node)| {
                                    node.role() == Role::Heading
                                        && node.label() == Some(&diagnostics)
                                })
                                .and_then(|(_, node)| node.bounds())
                                .expect("Diagnostics section heading");
                            let open_label = t!("interrupt_timing.open");
                            let (_, open) = tree
                                .nodes
                                .iter()
                                .find(|(_, node)| {
                                    node.role() == Role::Button && node.label() == Some(&open_label)
                                })
                                .expect("Open diagnostic action");
                            let bounds = open.bounds().expect("Open diagnostic bounds");
                            assert!(!open.is_disabled());
                            assert!(
                                heading.y1 <= bounds.y0 && bounds.y1 <= f64::from(height) - 16.0,
                                "Open diagnostic is outside the editor at {width}x{height}: {bounds:?}"
                            );
                        } else {
                            let label = t!("interrupt_timing.title");
                            assert!(!tree.nodes.iter().any(|(_, node)| {
                                node.label() == Some(&label) || node.value() == Some(&label)
                            }));
                        }
                    }
                    if page == Page::InstanceLimits {
                        let tree = context.accessibility();
                        let node = |role, label: Option<&str>| {
                            tree.nodes
                                .iter()
                                .map(|(_, node)| node)
                                .find(|node| {
                                    node.role() == role
                                        && label.is_none_or(|label| node.label() == Some(label))
                                })
                                .unwrap_or_else(|| {
                                    panic!("missing {role:?} {label:?} at {width}px")
                                })
                        };
                        let switch = node(Role::Switch, Some(&t!("instance_limits.enable")));
                        let heading = node(Role::Heading, Some(&t!("common.rules")));
                        let search = node(Role::TextInput, Some(&t!("common.search_rules")));
                        let add = node(Role::Button, Some(&t!("common.add_rule")));
                        let table = node(Role::Table, None).bounds().unwrap();
                        assert!(!content.0.settings.global().instance_limits.enabled);
                        assert!(!add.is_disabled());
                        assert!(switch.bounds().unwrap().y1 <= heading.bounds().unwrap().y0);
                        assert!(heading.bounds().unwrap().y1 <= search.bounds().unwrap().y0);
                        assert!(search.bounds().unwrap().x1 <= add.bounds().unwrap().x0);
                        assert!(add.bounds().unwrap().y1 <= table.y0);
                        assert!(table.y1 >= f64::from(height) - 26.0);
                        assert!(!tree.nodes.iter().any(|(_, node)| {
                            (node.role() == Role::Tab && node.label() == Some(&t!("common.rules")))
                                || node.label() == Some(&t!("nav.feature_view"))
                        }));
                    }
                    if page == Page::Dashboard {
                        let tree = context.accessibility();
                        let navigation = if width >= WORKSPACE_TABS_MIN_WIDTH {
                            let about = t!("nav.about");
                            let tab = tree
                                .nodes
                                .iter()
                                .find_map(|(_, node)| {
                                    (node.role() == Role::Tab && node.label() == Some(&about))
                                        .then(|| node.bounds())
                                        .flatten()
                                })
                                .expect("About is reachable from the workspace tabs");
                            assert!(tab.x1 <= f64::from(width) - 16.0);
                            tab
                        } else {
                            let workspace = t!("nav.workspace");
                            tree.nodes
                                .iter()
                                .find(|(_, node)| {
                                    node.role() == Role::ComboBox
                                        && node.label() == Some(&workspace)
                                })
                                .and_then(|(_, node)| node.bounds())
                                .expect("compact workspace selector")
                        };
                        assert_eq!((navigation.y0, navigation.y1), (44.0, 76.0));
                        let search = tree
                            .nodes
                            .iter()
                            .find(|(_, node)| {
                                node.role() == Role::TextInput
                                    && node.label()
                                        == Some(t!("dashboard.search_placeholder").as_ref())
                            })
                            .and_then(|(_, node)| node.bounds())
                            .expect("title-bar Search input");
                        assert!((search.y0 - 4.0).abs() <= 0.5);
                        assert!((search.y1 - 36.0).abs() <= 0.5);
                        // CPUI exposes the editable area without the leading icon and its gap.
                        let icon_and_gap = f64::from(theme.font_size + 2.0 + theme.spacing * 0.75);
                        let centered = (search.x0 + search.x1 - icon_and_gap) * 0.5;
                        assert!(
                            (centered - f64::from(width) * 0.5).abs() <= 1.0,
                            "Search center at {centered}px in a {width}px window"
                        );
                        let mut left = search.x1;
                        for caption in [
                            t!("window.minimize"),
                            t!("window.maximize"),
                            t!("common.close"),
                        ] {
                            let bounds = tree
                                .nodes
                                .iter()
                                .find_map(|(_, node)| {
                                    (node.role() == Role::Button && node.label() == Some(&caption))
                                        .then(|| node.bounds())
                                        .flatten()
                                })
                                .expect("named caption button");
                            assert!(bounds.x0 >= left && bounds.x1 <= f64::from(width));
                            assert_eq!(bounds.x1 - bounds.x0, 40.0);
                            assert_eq!((bounds.y0, bounds.y1), (0.0, 40.0));
                            left = bounds.x1;
                        }
                        assert_eq!(left, f64::from(width), "Close reaches the right edge");
                        let chart_labels = [
                            t!("dashboard.by_cpu_load"),
                            t!("dashboard.memory_usage"),
                            t!("dashboard.io_usage"),
                            t!("dashboard.network_usage"),
                        ];
                        let mut charts: Vec<_> = tree
                            .nodes
                            .iter()
                            .map(|(_, node)| node)
                            .filter(|node| {
                                node.role() == Role::Image
                                    && chart_labels.iter().any(|label| node.label() == Some(label))
                            })
                            .filter_map(|node| node.bounds())
                            .collect();
                        let table = tree
                            .nodes
                            .iter()
                            .find(|(_, node)| node.role() == Role::Table)
                            .and_then(|(_, node)| node.bounds())
                            .expect("Process List table below Dashboard charts");
                        assert_eq!(charts.len(), 4);
                        let plot_height = if width < 888.0 { 42.0 } else { 80.0 };
                        for chart in &charts {
                            assert_eq!(chart.y1 - chart.y0, plot_height, "{chart:?} at {width}px");
                            assert!(
                                chart.x1 <= f64::from(width) - 12.0,
                                "{chart:?} at {width}px"
                            );
                        }
                        charts.sort_by(|a, b| a.x0.total_cmp(&b.x0));
                        for pair in charts.windows(2) {
                            assert!((pair[0].y0 - pair[1].y0).abs() < 1.0);
                            assert!(pair[0].x1 <= pair[1].x0);
                        }
                        assert!(charts[0].y1 <= table.y0);
                        let min_table_height = if width == 560.0 { 108.0 } else { 144.0 };
                        assert!(
                            table.y1 - table.y0 >= min_table_height,
                            "{table:?} at {width}px"
                        );
                        for (x, open, release) in [
                            (width / 2.0, true, false),
                            (40.0, false, false),
                            (width / 2.0, true, false),
                            (width - 128.0, false, true),
                        ] {
                            context.input.pointer = Some((x, 20.0));
                            (
                                context.input.pressed,
                                context.input.released,
                                context.input.down,
                            ) = (true, release, !release);
                            context.frame(&mut surface, &mut content);
                            assert_eq!(content.0.search.is_open(), open, "title press at {x}px");
                            let tree = context.accessibility();
                            let search_focused = tree.nodes.iter().any(|(id, node)| {
                                *id == tree.focus
                                    && node.label()
                                        == Some(t!("dashboard.search_placeholder").as_ref())
                            });
                            assert_eq!(
                                search_focused, open,
                                "Search focus after title press at {x}px"
                            );
                            if !release {
                                (context.input.released, context.input.down) = (true, false);
                                context.frame(&mut surface, &mut content);
                            }
                        }
                        context.input.pointer = None;
                        if width == 560.0 {
                            let process_name = t!("process_list.process_name");
                            let before = column_bounds(&context, &process_name);
                            context.input.pointer =
                                Some((width * 0.5, ((table.y0 + table.y1) * 0.5) as f32));
                            context.input.scroll_x = 120.0;
                            assert!(context.frame(&mut surface, &mut content).drawn);
                            assert!(column_bounds(&context, &process_name).x0 < before.x0);
                            context.input.pointer = None;
                        }
                    }
                    if page == Page::LanguageAndAppearance {
                        let language = t!("common.language");
                        let bounds = context
                            .accessibility()
                            .nodes
                            .into_iter()
                            .find(|(_, node)| {
                                node.role() == Role::ComboBox && node.label() == Some(&language)
                            })
                            .and_then(|(_, node)| node.bounds())
                            .expect("Language selector");
                        assert!(
                            bounds.x1 >= f64::from(width) - 48.0,
                            "{bounds:?} at {width}px"
                        );
                    }
                    if width == 560.0 && matches!(page, Page::Dashboard | Page::ActionLog) {
                        let table = |context: &cpui::Context| {
                            context
                                .accessibility()
                                .nodes
                                .into_iter()
                                .find(|(_, node)| node.role() == Role::Table)
                                .expect("Workspace table")
                        };
                        assert!(
                            context.accessibility_action(cpui::accesskit::ActionRequest {
                                action: cpui::accesskit::Action::Focus,
                                target_tree: cpui::accesskit::TreeId::ROOT,
                                target_node: table(&context).0,
                                data: None,
                            })
                        );
                        context.frame(&mut surface, &mut content);
                        let header = if page == Page::Dashboard {
                            t!("process_list.process_name")
                        } else {
                            t!("action_log.time")
                        };
                        let before = column_bounds(&context, &header);
                        context.input.push_key(Key::Right);
                        context.frame(&mut surface, &mut content);
                        let after = column_bounds(&context, &header);
                        assert!(after.x0 < before.x0, "{} at {width}px", page.label());
                    }
                }
            }
            let contains_label = |context: &cpui::Context, label: &str| {
                context
                    .accessibility()
                    .nodes
                    .iter()
                    .any(|(_, node)| node.label() == Some(label) || node.value() == Some(label))
            };
            let activate = |context: &mut cpui::Context,
                            surface: &mut cpui::Offscreen,
                            content: &mut Content,
                            label: &str| {
                let bounds = context
                    .accessibility()
                    .nodes
                    .iter()
                    .rev()
                    .find_map(|(_, node)| {
                        (matches!(
                            node.role(),
                            Role::Button
                                | Role::Link
                                | Role::Tab
                                | Role::RadioButton
                                | Role::MenuItem
                                | Role::ComboBox
                                | Role::ListBoxOption
                        ) && node.label() == Some(label))
                        .then(|| node.bounds())
                        .flatten()
                    })
                    .unwrap_or_else(|| panic!("{label} at {width}px"));
                context.input.pointer = Some((
                    ((bounds.x0 + bounds.x1) * 0.5) as f32,
                    ((bounds.y0 + bounds.y1) * 0.5) as f32,
                ));
                (context.input.pressed, context.input.down) = (true, true);
                context.frame(surface, content);
                (context.input.released, context.input.down) = (true, false);
                context.frame(surface, content);
                surface.invalidate();
                context.frame(surface, content);
            };
            let feature_view = |context: &mut cpui::Context,
                                surface: &mut cpui::Offscreen,
                                content: &mut Content,
                                label: &str| {
                if width == 560.0 {
                    activate(context, surface, content, &t!("nav.feature_view"));
                }
                activate(context, surface, content, label);
            };
            content.0.navigate(Page::WinderustBehaviour);
            surface.invalidate();
            context.frame(&mut surface, &mut content);
            let reset_shortcuts = t!("settings.reset_shortcuts");
            let windows_notifications = t!("settings.windows_notifications");
            let feature_page = t!("nav.feature_page");
            assert!(!contains_label(&context, &reset_shortcuts));
            assert!(!contains_label(&context, &windows_notifications));

            for page in [Page::KeyboardShortcuts, Page::Notifications] {
                if contains_label(&context, &feature_page) {
                    activate(&mut context, &mut surface, &mut content, &feature_page);
                }
                activate(&mut context, &mut surface, &mut content, &page.label());
                assert_eq!(content.0.page, page);
                if page == Page::KeyboardShortcuts {
                    assert!(contains_label(&context, &reset_shortcuts));
                    assert!(!contains_label(&context, &windows_notifications));
                    let show_winderust = ShortcutAction::ShowWinderust.label();
                    let toggle = ShortcutAction::MasterAutomation.label();
                    assert!(!contains_label(&context, &show_winderust));
                    assert!(!contains_label(&context, &toggle));
                    assert!(contains_label(
                        &context,
                        &t!("settings.workspace_shortcuts")
                    ));
                    let shortcut = content
                        .0
                        .settings
                        .global()
                        .general
                        .search_shortcut
                        .primary
                        .to_string();
                    let binding = t!(
                        "settings.shortcut_binding",
                        action = ShortcutAction::Search.label(),
                        shortcut = shortcut,
                    );
                    feature_view(
                        &mut context,
                        &mut surface,
                        &mut content,
                        &t!("settings.shortcuts_system_wide"),
                    );
                    assert!(contains_label(&context, &show_winderust));
                    assert!(contains_label(&context, &toggle));
                    assert!(contains_label(&context, &reset_shortcuts));
                    assert!(!contains_label(&context, &binding));
                    feature_view(
                        &mut context,
                        &mut surface,
                        &mut content,
                        &t!("settings.shortcuts_in_winderust"),
                    );
                    assert!(!contains_label(&context, &show_winderust));
                    activate(&mut context, &mut surface, &mut content, &binding);
                    assert!(content.0.settings_pages.recording_shortcut());
                    assert!(contains_label(&context, &t!("settings.assign_shortcut")));
                    context.input.push_key(Key::Escape);
                    context.frame(&mut surface, &mut content);
                    surface.invalidate();
                    context.frame(&mut surface, &mut content);
                    assert!(!content.0.settings_pages.recording_shortcut());
                } else {
                    assert!(contains_label(&context, &windows_notifications));
                    assert!(!contains_label(&context, &reset_shortcuts));
                    assert!(!content.0.settings_pages.recording_shortcut());
                }
            }
            content.0.navigate(Page::AdvancedPowerPlanTuning);
            let settings_profile = content.0.settings.selected_power_source();
            surface.invalidate();
            context.frame(&mut surface, &mut content);
            let source = PowerProfileStatus::read();
            for (profile, label) in super::super::widgets::power_profile_options(
                (width == 560.0)
                    .then_some(source.plugged_in)
                    .flatten()
                    .filter(|&on_ac| on_ac || !source.no_system_battery),
                [false; 2],
            )
            .into_iter()
            .rev()
            {
                let role = if width == 560.0 {
                    Role::ComboBox
                } else {
                    Role::RadioGroup
                };
                let selector = t!("power_source.editing_profile");
                let tree = context.accessibility();
                let tab = tree
                    .nodes
                    .iter()
                    .map(|(_, node)| node)
                    .find(|node| {
                        node.role() == role
                            && node
                                .label()
                                .is_some_and(|text| text.starts_with(selector.as_ref()))
                    })
                    .expect("Power source selector");
                let bounds = tab.bounds().expect("Visible power source tab");
                assert!(
                    bounds.x1 <= f64::from(width) - 16.0,
                    "{bounds:?} at {width}px"
                );
                if width == 560.0 {
                    activate(
                        &mut context,
                        &mut surface,
                        &mut content,
                        tab.label().expect("Named power source selector"),
                    );
                }
                activate(&mut context, &mut surface, &mut content, &label);
                // A disabled option leaves the dropdown open for another choice.
                if width == 560.0
                    && source.no_system_battery
                    && profile == PowerSourceProfile::OnBattery
                {
                    context.input.push_key(Key::Escape);
                    context.frame(&mut surface, &mut content);
                }
                let expected = if source.no_system_battery {
                    PowerSourceProfile::PluggedIn
                } else {
                    profile
                };
                assert_eq!(content.0.advanced_power_plan.profile, expected);
                assert_eq!(content.0.settings.selected_power_source(), settings_profile);
            }
            feature_view(
                &mut context,
                &mut surface,
                &mut content,
                &t!("common.presets"),
            );
            assert!(content.0.advanced_power_plan.presets_selected());
            assert!(contains_label(&context, &t!("common.search_presets")));
            feature_view(
                &mut context,
                &mut surface,
                &mut content,
                &t!("common.setup"),
            );
            content.0.navigate(Page::Dashboard);
            content.0.dashboard.record(crate::metric_values::Sample {
                charging_status: crate::metric_values::ChargingStatus::Charging,
                ..Default::default()
            });
            surface.invalidate();
            context.frame(&mut surface, &mut content);
            let watchdog = Page::Watchdog.label();
            let counted_watchdog = format!("{watchdog}\u{2002}❶");
            let compact = width < WORKSPACE_TABS_MIN_WIDTH;
            let workspace_selector = t!("nav.workspace");
            if compact {
                activate(
                    &mut context,
                    &mut surface,
                    &mut content,
                    &workspace_selector,
                );
            }
            let navigation_role = if compact {
                Role::ListBoxOption
            } else {
                Role::Tab
            };
            assert!(context.accessibility().nodes.iter().any(|(_, node)| {
                node.role() == navigation_role && node.label() == Some(counted_watchdog.as_str())
            }));
            assert!(!contains_label(&context, &format!("{watchdog} (1)")));
            let no_count = Page::PowerPlanControl.label();
            assert!(context.accessibility().nodes.iter().any(|(_, node)| {
                node.role() == navigation_role && node.label() == Some(no_count.as_str())
            }));
            activate(&mut context, &mut surface, &mut content, &counted_watchdog);
            assert_eq!(content.0.page, Page::Watchdog);
            if compact {
                assert!(context.accessibility().nodes.iter().any(|(_, node)| {
                    node.role() == Role::ComboBox && node.value() == Some(counted_watchdog.as_str())
                }));
            }
            content.0.navigate(Page::Dashboard);
            surface.invalidate();
            context.frame(&mut surface, &mut content);
            for label in [
                t!("dashboard.charging_status"),
                t!("common.current_power_plan"),
                t!("dashboard.recent_activity"),
                t!("dashboard.view_log"),
            ] {
                assert!(contains_label(&context, &label), "{label} at {width}px");
            }
            let contains_text = |text: &str| {
                context
                    .accessibility()
                    .nodes
                    .iter()
                    .any(|(_, node)| node.value().is_some_and(|value| value.contains(text)))
            };
            assert!(contains_label(&context, &t!("dashboard.charging")));
            assert!(contains_label(
                &context,
                crate::power::plan::ADAPTIVE_PLAN_NAME
            ));
            assert!(contains_text("Applied fixture rule"));
            assert!(!contains_text("Older fixture rule"));
            activate(
                &mut context,
                &mut surface,
                &mut content,
                &t!("dashboard.view_log"),
            );
            assert_eq!(content.0.page, Page::ActionLog);
            assert!(contains_label(&context, &t!("action_log.export_csv")));
            assert!(contains_label(&context, &t!("action_log.settings")));
            assert!(!contains_label(&context, &t!("settings.action_log_mode")));
            let title_search_available = |context: &cpui::Context| {
                let label = t!("dashboard.search_placeholder");
                context
                    .accessibility()
                    .nodes
                    .iter()
                    .any(|(_, node)| node.label() == Some(&label) && !node.is_disabled())
            };
            assert!(title_search_available(&context));
            activate(
                &mut context,
                &mut surface,
                &mut content,
                &t!("action_log.settings"),
            );
            assert!(contains_label(&context, &t!("settings.action_log_mode")));
            assert!(contains_label(&context, &t!("action_log.level_filter")));
            assert!(!title_search_available(&context));
            context.input.push_key(Key::Escape);
            context.frame(&mut surface, &mut content);
            surface.invalidate();
            context.frame(&mut surface, &mut content);
            assert!(!contains_label(&context, &t!("settings.action_log_mode")));
            assert!(title_search_available(&context));
            content.0.navigate(Page::AdaptiveEngine);
            surface.invalidate();
            context.frame(&mut surface, &mut content);
            feature_view(
                &mut context,
                &mut surface,
                &mut content,
                &t!("common.status"),
            );
            activate(
                &mut context,
                &mut surface,
                &mut content,
                &t!("dashboard.view_log"),
            );
            assert_eq!(content.0.page, Page::ActionLog);
            assert!(contains_label(
                &context,
                &t!("action_log.settings_filtered")
            ));
            content.0.navigate(Page::AdaptiveEngine);
            surface.invalidate();
            context.frame(&mut surface, &mut content);
            feature_view(
                &mut context,
                &mut surface,
                &mut content,
                &t!("common.setup"),
            );
            content.0.navigate(Page::ExperimentalFeatures);
            surface.invalidate();
            context.frame(&mut surface, &mut content);
            activate(
                &mut context,
                &mut surface,
                &mut content,
                &t!("interrupt_timing.open"),
            );
            assert!(contains_label(&context, &t!("interrupt_timing.run")));
            assert!(!title_search_available(&context));
            context.input.push_key(Key::Escape);
            context.frame(&mut surface, &mut content);
            surface.invalidate();
            context.frame(&mut surface, &mut content);
            assert_eq!(content.0.page, Page::ExperimentalFeatures);
            assert!(!contains_label(&context, &t!("interrupt_timing.run")));
            assert!(title_search_available(&context));
            content.0.navigate(Page::PowerPlanControl);
            for (tab, label) in [
                (PowerPlanTab::Setup, t!("common.current_power_plan")),
                (
                    PowerPlanTab::Automation,
                    t!("power_plan_control.rule_priority"),
                ),
                (PowerPlanTab::Advanced, t!("nav.advanced_power_plan_tuning")),
            ] {
                content.0.power_plan_tab = tab;
                surface.invalidate();
                assert!(context.frame(&mut surface, &mut content).drawn);
                assert!(contains_label(&context, &label), "{label} at {width}px");
            }
            content.0.power_plan_tab = PowerPlanTab::Setup;
            surface.invalidate();
            context.frame(&mut surface, &mut content);
            assert!(contains_label(
                &context,
                crate::power::plan::ADAPTIVE_PLAN_NAME
            ));
            activate(
                &mut context,
                &mut surface,
                &mut content,
                &Page::AdaptiveProcessorPower.label(),
            );
            assert_eq!(content.0.page, Page::AdaptiveProcessorPower);
            let label = t!("adaptive_processor_power.enable");
            assert!(context
                .accessibility()
                .nodes
                .iter()
                .any(|(_, node)| { node.role() == Role::Switch && node.label() == Some(&label) }));
            feature_view(
                &mut context,
                &mut surface,
                &mut content,
                &t!("common.presets"),
            );
            assert!(content.0.adaptive_processor_power.presets_selected());
            assert!(contains_label(&context, &t!("common.search_presets")));
            feature_view(
                &mut context,
                &mut surface,
                &mut content,
                &t!("adaptive_processor_power.base_processor_policy"),
            );
        }
        runtime.shutdown().expect("stop isolated runtime");
    }
}
