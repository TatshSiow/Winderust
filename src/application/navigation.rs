use std::collections::HashSet;

use crate::config::{Settings, ShortcutAction, ShortcutAssignmentError, WorkspaceShortcut};
use rust_i18n::t;

pub(crate) fn section_enabled_feature_count(settings: &Settings, page: Page) -> Option<usize> {
    if !matches!(
        page,
        Page::Watchdog | Page::PowerPlanControl | Page::PriorityControl | Page::CpuControl
    ) {
        return None;
    }
    page.child_pages().map(|pages| {
        pages
            .iter()
            .filter(|page| feature_page_enabled(settings, **page) == Some(true))
            .count()
    })
}

// Navigation, tray and keyboard shortcuts must read and edit the same setting.
// Generate the two typed accessors from one list without a runtime registry.
macro_rules! feature_toggles {
    ($($page:ident => $section:ident.$field:ident,)+) => {
        pub(crate) fn feature_page_enabled(settings: &Settings, page: Page) -> Option<bool> {
            match page {
                $(Page::$page => Some(settings.$section.$field),)+
                _ => None,
            }
        }

        pub(crate) fn feature_toggle(page: Page) -> Option<fn(&mut Settings) -> &mut bool> {
            match page {
                $(Page::$page => Some(|settings| &mut settings.$section.$field),)+
                _ => None,
            }
        }
    };
}

feature_toggles! {
    AdaptiveEngine => adaptive_engine.enabled,
    AdaptiveProcessorPower => adaptive_engine.adaptive_processor_power_enabled,
    EfficiencyMode => efficiency_mode.enabled,
    MemoryTrim => memory_trim.enabled,
    ResourceThresholds => resource_thresholds.enabled,
    KeepRunning => keep_running.enabled,
    InstanceLimits => instance_limits.enabled,
    InstanceBalancing => instance_balancing.enabled,
    ByFocus => by_focus.enabled,
    ByRunningApp => by_running_app.enabled,
    ByCpuLoad => by_cpu_load.enabled,
    ByActivity => by_activity.enabled,
    ByTime => by_time.enabled,
    ProcessPriority => process_priority.enabled,
    ThreadPriority => thread_priority.enabled,
    DynamicPriorityBoost => dynamic_priority_boost.enabled,
    IoPriority => io_priority.enabled,
    GpuPriority => gpu_priority.enabled,
    MemoryPriority => memory_priority.enabled,
    CpuLimiter => cpu_limiter.enabled,
    CpuSetsSoft => cpu_sets_soft.enabled,
    ProcessorAffinityHard => processor_affinity_hard.enabled,
    AppSuspension => app_suspension.enabled,
    SleepPrevention => sleep_prevention.enabled,
    TimerResolution => timer_resolution.enabled,
}

impl ShortcutAction {
    pub(crate) fn page(self) -> Option<Page> {
        use ShortcutAction as Action;
        Some(match self {
            Action::Search
            | Action::Workspace(_)
            | Action::ShowWinderust
            | Action::MasterAutomation => {
                return None;
            }
            Action::ResourceThresholds => Page::ResourceThresholds,
            Action::MemoryTrim => Page::MemoryTrim,
            Action::KeepRunning => Page::KeepRunning,
            Action::SleepPrevention => Page::SleepPrevention,
            Action::InstanceLimits => Page::InstanceLimits,
            Action::AppSuspension => Page::AppSuspension,
            Action::ByFocus => Page::ByFocus,
            Action::ByRunningApp => Page::ByRunningApp,
            Action::ByCpuLoad => Page::ByCpuLoad,
            Action::ByActivity => Page::ByActivity,
            Action::ByTime => Page::ByTime,
            Action::AdaptiveProcessorPower => Page::AdaptiveProcessorPower,
            Action::ProcessPriority => Page::ProcessPriority,
            Action::EfficiencyMode => Page::EfficiencyMode,
            Action::ThreadPriority => Page::ThreadPriority,
            Action::DynamicPriorityBoost => Page::DynamicPriorityBoost,
            Action::IoPriority => Page::IoPriority,
            Action::GpuPriority => Page::GpuPriority,
            Action::MemoryPriority => Page::MemoryPriority,
            Action::AdaptiveEngine => Page::AdaptiveEngine,
            Action::CpuLimiter => Page::CpuLimiter,
            Action::CpuSetsSoft => Page::CpuSetsSoft,
            Action::ProcessorAffinityHard => Page::ProcessorAffinityHard,
            Action::InstanceBalancing => Page::InstanceBalancing,
            Action::TimerResolution => Page::TimerResolution,
        })
    }

    pub(crate) fn label(self) -> String {
        match self {
            Self::Search => t!("settings.search_shortcut"),
            Self::Workspace(workspace) => return workspace.page().label(),
            Self::ShowWinderust => t!("settings.show_winderust_shortcut"),
            _ => t!(
                "settings.toggle_feature_shortcut",
                feature = self.feature_name()
            ),
        }
        .into_owned()
    }

    pub(crate) fn feature_name(self) -> String {
        if self == Self::MasterAutomation {
            t!("settings.master_switch").into_owned()
        } else {
            let Some(page) = self.page() else {
                unreachable!("Every feature shortcut other than the master switch has a page");
            };
            page.label()
        }
    }
}

impl ShortcutAssignmentError {
    pub(crate) fn localized(self) -> String {
        match self {
            Self::Invalid => t!("settings.shortcut_assignment_invalid"),
            Self::Reserved => t!("settings.shortcut_assignment_reserved"),
            Self::Conflict(action) => {
                t!(
                    "settings.shortcut_assignment_conflict",
                    action = action.label()
                )
            }
        }
        .into_owned()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Page {
    Dashboard,
    PowerPlanControl,
    Watchdog,
    CpuControl,
    PriorityControl,
    SettingsHome,
    AdvancedControls,
    ByActivity,
    ByCpuLoad,
    AdaptiveProcessorPower,
    AdvancedPowerPlanTuning,
    ProcessPriority,
    ThreadPriority,
    DynamicPriorityBoost,
    CpuLimiter,
    CpuSetsSoft,
    AdaptiveEngine,
    EfficiencyMode,
    AppSuspension,
    SleepPrevention,
    KeepRunning,
    InstanceLimits,
    ByRunningApp,
    IoPriority,
    GpuPriority,
    MemoryPriority,
    MemoryTrim,
    ResourceThresholds,
    ProcessorAffinityHard,
    InstanceBalancing,
    ProcessorGroups,
    ByFocus,
    ByTime,
    ActionLog,
    WinderustBehaviour,
    Automation,
    LanguageAndAppearance,
    KeyboardShortcuts,
    Notifications,
    Diagnostics,
    ExperimentalFeatures,
    TimerResolution,
    Win32PrioritySeparation,
    About,
}

pub struct PageSection {
    pub landing_page: Page,
    pub pages: &'static [Page],
    shortcut: WorkspaceShortcut,
}

const DASHBOARD_PAGES: [Page; 1] = [Page::Dashboard];
const POWER_PLAN_CONTROL_PAGES: [Page; 7] = [
    Page::ByFocus,
    Page::ByRunningApp,
    Page::ByCpuLoad,
    Page::ByActivity,
    Page::ByTime,
    Page::AdaptiveProcessorPower,
    Page::AdvancedPowerPlanTuning,
];
const CPU_CONTROL_PAGES: [Page; 6] = [
    Page::AdaptiveEngine,
    Page::CpuLimiter,
    Page::CpuSetsSoft,
    Page::ProcessorAffinityHard,
    Page::InstanceBalancing,
    Page::ProcessorGroups,
];
const PRIORITY_CONTROL_PAGES: [Page; 7] = [
    Page::ProcessPriority,
    Page::EfficiencyMode,
    Page::ThreadPriority,
    Page::DynamicPriorityBoost,
    Page::IoPriority,
    Page::GpuPriority,
    Page::MemoryPriority,
];
const WATCHDOG_PAGES: [Page; 6] = [
    Page::ResourceThresholds,
    Page::MemoryTrim,
    Page::KeepRunning,
    Page::SleepPrevention,
    Page::InstanceLimits,
    Page::AppSuspension,
];
const ACTION_LOG_PAGES: [Page; 1] = [Page::ActionLog];
const SETTINGS_PAGES: [Page; 7] = [
    Page::WinderustBehaviour,
    Page::Automation,
    Page::LanguageAndAppearance,
    Page::KeyboardShortcuts,
    Page::Notifications,
    Page::Diagnostics,
    Page::ExperimentalFeatures,
];
const ABOUT_PAGES: [Page; 1] = [Page::About];
const ADVANCED_CONTROLS_PAGES: [Page; 2] = [Page::TimerResolution, Page::Win32PrioritySeparation];
const PAGE_SECTIONS: [PageSection; 9] = [
    PageSection {
        landing_page: Page::Dashboard,
        pages: &DASHBOARD_PAGES,
        shortcut: WorkspaceShortcut::Dashboard,
    },
    PageSection {
        landing_page: Page::Watchdog,
        pages: &WATCHDOG_PAGES,
        shortcut: WorkspaceShortcut::Watchdog,
    },
    PageSection {
        landing_page: Page::PowerPlanControl,
        pages: &POWER_PLAN_CONTROL_PAGES,
        shortcut: WorkspaceShortcut::PowerPlanControl,
    },
    PageSection {
        landing_page: Page::PriorityControl,
        pages: &PRIORITY_CONTROL_PAGES,
        shortcut: WorkspaceShortcut::PriorityControl,
    },
    PageSection {
        landing_page: Page::CpuControl,
        pages: &CPU_CONTROL_PAGES,
        shortcut: WorkspaceShortcut::CpuControl,
    },
    PageSection {
        landing_page: Page::ActionLog,
        pages: &ACTION_LOG_PAGES,
        shortcut: WorkspaceShortcut::ActionLog,
    },
    PageSection {
        landing_page: Page::SettingsHome,
        pages: &SETTINGS_PAGES,
        shortcut: WorkspaceShortcut::SettingsHome,
    },
    PageSection {
        landing_page: Page::About,
        pages: &ABOUT_PAGES,
        shortcut: WorkspaceShortcut::About,
    },
    PageSection {
        landing_page: Page::AdvancedControls,
        pages: &ADVANCED_CONTROLS_PAGES,
        shortcut: WorkspaceShortcut::AdvancedControls,
    },
];

impl Page {
    pub const fn supports_power_source_profiles(self) -> bool {
        matches!(
            self,
            Self::ByActivity
                | Self::ByCpuLoad
                | Self::AdaptiveProcessorPower
                | Self::ProcessPriority
                | Self::ThreadPriority
                | Self::DynamicPriorityBoost
                | Self::CpuLimiter
                | Self::CpuSetsSoft
                | Self::AdaptiveEngine
                | Self::EfficiencyMode
                | Self::ByRunningApp
                | Self::IoPriority
                | Self::GpuPriority
                | Self::MemoryPriority
                | Self::ProcessorAffinityHard
                | Self::ByFocus
                | Self::ByTime
                | Self::TimerResolution
        )
    }

    pub fn label(self) -> String {
        match self {
            Self::Dashboard => t!("nav.dashboard"),
            Self::PowerPlanControl => t!("nav.power_plan_control"),
            Self::Watchdog => t!("nav.watchdog"),
            Self::CpuControl => t!("nav.cpu_control"),
            Self::PriorityControl => t!("nav.priority_control"),
            Self::SettingsHome => t!("nav.settings"),
            Self::AdvancedControls => t!("nav.advanced"),
            Self::ByActivity => t!("nav.by_activity"),
            Self::ByCpuLoad => t!("nav.by_cpu_load"),
            Self::AdaptiveProcessorPower => t!("nav.adaptive_processor_power"),
            Self::AdvancedPowerPlanTuning => t!("nav.advanced_power_plan_tuning"),
            Self::ProcessPriority => t!("nav.process_priority"),
            Self::ThreadPriority => t!("nav.thread_priority"),
            Self::DynamicPriorityBoost => t!("nav.dynamic_priority_boost"),
            Self::CpuLimiter => t!("nav.cpu_limiter"),
            Self::CpuSetsSoft => t!("nav.cpu_sets_soft"),
            Self::AdaptiveEngine => t!("nav.adaptive_engine"),
            Self::EfficiencyMode => t!("nav.efficiency_mode"),
            Self::AppSuspension => t!("nav.app_suspension"),
            Self::SleepPrevention => t!("nav.sleep_prevention"),
            Self::KeepRunning => t!("nav.keep_running"),
            Self::InstanceLimits => t!("nav.instance_limits"),
            Self::ByRunningApp => t!("nav.by_running_app"),
            Self::IoPriority => t!("nav.io_priority"),
            Self::GpuPriority => t!("nav.gpu_priority"),
            Self::MemoryPriority => t!("nav.memory_priority"),
            Self::MemoryTrim => t!("nav.memory_trim"),
            Self::ResourceThresholds => t!("nav.resource_thresholds"),
            Self::ProcessorAffinityHard => t!("nav.processor_affinity_hard"),
            Self::InstanceBalancing => t!("nav.instance_balancing"),
            Self::ProcessorGroups => t!("nav.processor_groups"),
            Self::ByFocus => t!("nav.by_focus"),
            Self::ByTime => t!("nav.by_time"),
            Self::ActionLog => t!("nav.action_log"),
            Self::WinderustBehaviour => t!("settings.winderust_behaviour"),
            Self::Automation => t!("settings.automation"),
            Self::LanguageAndAppearance => t!("settings.language_and_appearance"),
            Self::KeyboardShortcuts => t!("settings.keyboard_shortcuts"),
            Self::Notifications => t!("settings.notifications"),
            Self::Diagnostics => t!("settings.diagnostics"),
            Self::ExperimentalFeatures => t!("settings.experimental_features"),
            Self::TimerResolution => t!("nav.timer_resolution"),
            Self::Win32PrioritySeparation => t!("nav.win32_priority_separation"),
            Self::About => t!("nav.about"),
        }
        .to_string()
    }

    pub fn section_label(self) -> String {
        self.section_landing_page().label()
    }

    pub const fn section_landing_page(self) -> Page {
        match self {
            Self::Dashboard => Self::Dashboard,
            Self::Watchdog
            | Self::ResourceThresholds
            | Self::MemoryTrim
            | Self::KeepRunning
            | Self::SleepPrevention
            | Self::InstanceLimits
            | Self::AppSuspension => Self::Watchdog,
            Self::PowerPlanControl
            | Self::ByActivity
            | Self::ByTime
            | Self::ByFocus
            | Self::ByRunningApp
            | Self::ByCpuLoad
            | Self::AdaptiveProcessorPower
            | Self::AdvancedPowerPlanTuning => Self::PowerPlanControl,
            Self::CpuControl
            | Self::AdaptiveEngine
            | Self::CpuLimiter
            | Self::CpuSetsSoft
            | Self::InstanceBalancing
            | Self::ProcessorGroups
            | Self::ProcessorAffinityHard => Self::CpuControl,
            Self::PriorityControl
            | Self::ProcessPriority
            | Self::EfficiencyMode
            | Self::ThreadPriority
            | Self::DynamicPriorityBoost
            | Self::IoPriority
            | Self::GpuPriority
            | Self::MemoryPriority => Self::PriorityControl,
            Self::ActionLog => Self::ActionLog,
            Self::SettingsHome
            | Self::WinderustBehaviour
            | Self::Automation
            | Self::LanguageAndAppearance
            | Self::KeyboardShortcuts
            | Self::Notifications
            | Self::Diagnostics
            | Self::ExperimentalFeatures => Self::SettingsHome,
            Self::About => Self::About,
            Self::AdvancedControls | Self::TimerResolution | Self::Win32PrioritySeparation => {
                Self::AdvancedControls
            }
        }
    }

    pub fn child_pages(self) -> Option<&'static [Page]> {
        PAGE_SECTIONS
            .iter()
            .find(|section| section.landing_page == self)
            .map(|section| section.pages)
    }

    pub const fn sections() -> &'static [PageSection] {
        &PAGE_SECTIONS
    }
}

fn is_utility(page: Page) -> bool {
    matches!(page, Page::ActionLog | Page::SettingsHome | Page::About)
}

pub(crate) fn workspace_sections(
    show_advanced: bool,
) -> impl Iterator<Item = &'static PageSection> {
    let sections = Page::sections().iter();
    sections
        .clone()
        .filter(move |section| {
            !is_utility(section.landing_page)
                && (show_advanced || section.landing_page != Page::AdvancedControls)
        })
        .chain(sections.filter(|section| is_utility(section.landing_page)))
}

impl WorkspaceShortcut {
    pub(crate) fn page(self) -> Page {
        PAGE_SECTIONS
            .iter()
            .find(|section| section.shortcut == self)
            .unwrap_or_else(|| unreachable!("Every workspace shortcut has a navigation section"))
            .landing_page
    }
}

pub(crate) fn workspace_shortcut_defaults(show_advanced: bool) -> Vec<(WorkspaceShortcut, char)> {
    workspace_sections(show_advanced)
        .zip('1'..='9')
        .map(|(section, key)| (section.shortcut, key))
        .collect()
}

pub(crate) fn search_pages(query: &str, show_advanced_controls: bool) -> Vec<Page> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return Vec::new();
    }

    let mut pages = Vec::new();
    let mut seen = HashSet::new();
    // Several sections mention automation. Enter on the exact page name should open Settings.
    if query == "automation" || query == t!("settings.automation").to_lowercase() {
        pages.push(Page::Automation);
        seen.insert(Page::Automation);
    }

    for section in workspace_sections(show_advanced_controls) {
        let section_matches = page_matches_query(section.landing_page, &query);
        if section_matches && seen.insert(section.landing_page) {
            pages.push(section.landing_page);
        }

        for page in section.pages.iter().copied() {
            if !seen.insert(page) {
                continue;
            }

            if section_matches || page_matches_query(page, &query) {
                pages.push(page);
            }
        }
    }

    pages
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SearchScope(pub(crate) Option<Page>);

impl std::fmt::Display for SearchScope {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(
            &self
                .0
                .map(Page::label)
                .unwrap_or_else(|| t!("common.all").to_string()),
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum SearchDestination {
    Page(Page),
    GameProfiles,
}

impl SearchDestination {
    pub(crate) fn page(self) -> Page {
        match self {
            Self::Page(page) => page,
            Self::GameProfiles => Page::AdaptiveEngine,
        }
    }
}

pub(crate) fn navigation_search_choices(
    query: &str,
    advanced: bool,
    scope: SearchScope,
) -> Vec<SearchDestination> {
    let mut pages = if query.trim().is_empty() {
        workspace_sections(advanced)
            .filter(|section| scope.0 == Some(section.landing_page))
            .flat_map(|section| {
                std::iter::once(section.landing_page).chain(section.pages.iter().copied())
            })
            .collect::<Vec<_>>()
    } else {
        search_pages(query, advanced)
    };
    if let Some(section) = scope.0 {
        pages.retain(|page| page.section_landing_page() == section);
    }
    pages.dedup();
    let mut choices: Vec<_> = pages.into_iter().map(SearchDestination::Page).collect();
    if matches!(scope.0, None | Some(Page::CpuControl)) {
        let query = query.trim().to_lowercase();
        if query.is_empty() {
            // Browsing CPU Control shows the tab beside its parent. Empty All stays empty.
            if let Some(i) = choices
                .iter()
                .position(|item| item.page() == Page::AdaptiveEngine)
            {
                choices.insert(i + 1, SearchDestination::GameProfiles);
            }
        } else {
            let title = t!("adaptive_game.title").to_lowercase();
            if title.contains(&query) || "game profiles".contains(&query) {
                // A partial hit must not displace the usual Enter target for a page search.
                let direct = query == title || matches!(query.as_str(), "game" | "game profiles");
                choices.insert(
                    if direct { 0 } else { choices.len() },
                    SearchDestination::GameProfiles,
                );
            }
        }
    }
    choices
}

pub(crate) fn search_selection(selected: usize, count: usize, down: bool) -> usize {
    if count == 0 {
        0
    } else if down {
        selected.saturating_add(1).min(count - 1)
    } else {
        selected.saturating_sub(1).min(count - 1)
    }
}

pub(crate) struct History {
    pages: Vec<Page>,
    cursor: usize,
}

impl Default for History {
    fn default() -> Self {
        Self {
            pages: vec![Page::Dashboard],
            cursor: 0,
        }
    }
}

impl History {
    pub(crate) fn visit(&mut self, page: Page) {
        if self.pages[self.cursor] != page {
            self.pages.truncate(self.cursor + 1);
            self.pages.push(page);
            self.cursor += 1;
        }
    }

    pub(crate) fn travel(&mut self, forward: bool, include: impl Fn(Page) -> bool) -> Option<Page> {
        let mut cursor = self.cursor;
        loop {
            cursor = if forward {
                cursor.checked_add(1)?
            } else {
                cursor.checked_sub(1)?
            };
            let page = *self.pages.get(cursor)?;
            if include(page) {
                self.cursor = cursor;
                return Some(page);
            }
        }
    }
}

fn page_matches_query(page: Page, query: &str) -> bool {
    let mut text = page_search_text(page);
    if text.is_ascii() {
        text.make_ascii_lowercase();
    } else {
        text = text.to_lowercase();
    }
    query.split_whitespace().all(|term| text.contains(term))
}

fn page_search_text(page: Page) -> String {
    let label = page.label();
    let section = page.section_label();
    let mut search = match page {
        Page::Dashboard => format!(
            "{label} {section} {} {} {} {} {} process list running processes pid process rules priority gpu cpu affinity efficiency policy overview summary current automation decision power plan enabled features telemetry history",
            t!("process_list.title"),
            t!("dashboard.by_cpu_load"),
            t!("dashboard.memory_usage"),
            t!("dashboard.io_usage"),
            t!("dashboard.network_usage"),
        ),
        Page::PowerPlanControl => format!(
            "{label} {section} {} {} power plan automation foreground focused app running app performance mode cpu load activity idle schedule time battery plugged ac dc",
            t!("power_plan_control.automatic_power_plan_restoration"),
            t!("power_plan_control.automatic_power_plan_restoration_help"),
        ),
        Page::Watchdog => format!("{label} {section} app automation"),
        Page::CpuControl => format!(
            "{label} {section} processor cpu controls limiter background restriction affinity steering e cores p cores",
        ),
        Page::PriorityControl => format!(
            "{label} {section} priority control process thread dynamic boost io gpu memory launch registry ifeo scheduler base priority",
        ),
        Page::ActionLog => format!(
            "{label} {section} {} {} {} {} {} log action history details csv export skipped failed applied restored reason log level",
            t!("action_log.intro_1"),
            t!("action_log.intro_2"),
            t!("action_log.settings"),
            t!("settings.action_log_mode"),
            t!("action_log.level_filter"),
        ),
        Page::SettingsHome => format!(
            "{label} {section} settings winderust behaviour startup tray toggles fail suppression appearance language theme accent color palette",
        ),
        Page::AdvancedControls => format!(
            "{label} {section} advanced windows scheduler win32 priority separation quantum foreground boost registry",
        ),
        Page::ByActivity => format!(
            "{label} {section} {} idle active input keyboard mouse controller gamepad activity power plan battery plugged",
            t!("by_activity.enable_help"),
        ),
        Page::ByFocus => format!(
            "{label} {section} {} focus focused app process window power plan priority rule",
            t!("by_focus.enable_help"),
        ),
        Page::ByTime => format!(
            "{label} {section} {} time schedule clock date weekday overnight power plan",
            t!("by_time.enable_help"),
        ),
        Page::ByCpuLoad => format!(
            "{label} {section} {} cpu load usage threshold sustained power plan percent samples",
            t!("by_cpu_load.enable_help"),
        ),
        Page::AdaptiveProcessorPower => format!(
            "{label} {section} {} adaptive processor power core parking boost processor min max ac dc battery temporary power plan background pressure focus launch",
            t!("adaptive_processor_power.enable_help"),
        ),
        Page::AdvancedPowerPlanTuning => format!(
            "{label} {section} {} {} {} {} core parking processor power boost min max ac dc battery plugged performance saver balanced scheduling hybrid long short thread policy schedpolicy shortschedpolicy",
            t!("processor_power.target_plan_help"),
            t!("processor_power.performance_help"),
            t!("processor_power.balanced_help"),
            t!("processor_power.saver_help"),
        ),
        Page::CpuLimiter => format!(
            "{label} {section} {} {} {} {} {} {} cpu limiter allowed time duty cycle freeze resume background process audio video network stutter child job group",
            t!("cpu_limiter.limit_method_help"),
            t!("cpu_limiter.cpu_time_defaults_help"),
            t!("cpu_limiter.cpu_time_scope_help"),
            t!("cpu_limiter.profile_limit"),
            t!("cpu_limiter.no_time_cap"),
            t!("cpu_limiter.load_triggered_affinity"),
        ),
        Page::ProcessPriority => format!(
            "{label} {section} {} {} {} audiodg.exe registry IFEO process priority base priority normal below normal idle above normal high background foreground exclusion",
            t!("process_priority.enable_help"),
            t!("priority_control.rule_default_help"),
            t!("process_priority.at_launch"),
        ),
        Page::ThreadPriority => format!(
            "{label} {section} {} {} thread priority time critical highest above normal normal below normal lowest idle background foreground exclusion",
            t!("thread_priority.enable_help"),
            t!("priority_control.rule_default_help"),
        ),
        Page::DynamicPriorityBoost => format!(
            "{label} {section} {} {} dynamic priority boost process scheduler enabled disabled background foreground exclusion",
            t!("dynamic_priority_boost.enable_help"),
            t!("priority_control.rule_default_help"),
        ),
        Page::CpuSetsSoft => format!(
            "{label} {section} {} {} cpu sets soft preferred processors per app foreground",
            t!("cpu_sets_soft.enable_help"),
            t!("cpu_allocation.rule_scope"),
        ),
        Page::AdaptiveEngine => format!(
            "{label} {section} {} adaptive engine cpu scheduling foreground background priority cpu spike stutter restraint processor placement",
            t!("adaptive_engine.enable_help"),
        ),
        Page::EfficiencyMode => format!(
            "{label} {section} {} {} {} {} efficiency mode efficiency_mode qos throttle background priority exclusion custom_rules",
            t!("efficiency_mode.enable_help"),
            t!("common.foreground_detection_help"),
            t!("common.visible_window_detection_help"),
            t!("efficiency_mode.rule_default_help"),
        ),
        Page::AppSuspension => format!(
            "{label} {section} {} {} {} {} {} {} {} {} {} {} {} {} {} suspend freeze thaw resume foreground background app process job object delay network audio",
            t!("app_suspension.enable_help"),
            t!("app_suspension.suspendable_help"),
            t!("app_suspension.window_state"),
            t!("app_suspension.visible_window_suspension"),
            t!("app_suspension.background_suspension"),
            t!("cpu_allocation.focus"),
            t!("app_suspension.background_delay"),
            t!("app_suspension.tcp_detection_section"),
            t!("app_suspension.network_detection"),
            t!("app_suspension.audio_detection_section"),
            t!("app_suspension.audio_detection"),
            t!("app_suspension.temporary_resume_section"),
            t!("app_suspension.temporary_resume"),
        ),
        Page::SleepPrevention => format!(
            "{label} {section} {} {} {} sleep prevention awake system idle display monitor running app power request",
            t!("sleep_prevention.enable_help"),
            t!("sleep_prevention.temporary_keep_awake"),
            t!("sleep_prevention.temporary_keep_display_on"),
        ),
        Page::ByRunningApp => format!(
            "{label} {section} {} {} running app performance mode power plan process game gaming active restore",
            t!("by_running_app.enable_help"),
            t!("by_running_app.rules_help"),
        ),
        Page::IoPriority => format!(
            "{label} {section} {} {} {} {} IFEO registry io i/o disk storage priority low very low background foreground detection default exclusion",
            t!("process_priority.at_launch"),
            t!("io_priority.enable_help"),
            t!("common.foreground_detection"),
            t!("priority_control.rule_default_help"),
        ),
        Page::GpuPriority => format!(
            "{label} {section} {} {} {} gpu graphics scheduling priority d3dkmt idle below normal above normal foreground detection background default exclusion",
            t!("gpu_priority.enable_help"),
            t!("common.foreground_detection"),
            t!("priority_control.rule_default_help"),
        ),
        Page::MemoryPriority => format!(
            "{label} {section} {} {} {} {} IFEO registry memory priority page priority ram paging working set very low low medium background foreground detection default exclusion",
            t!("process_priority.at_launch"),
            t!("memory_priority.enable_help"),
            t!("common.foreground_detection"),
            t!("priority_control.rule_default_help"),
        ),
        Page::ResourceThresholds => format!(
            "{label} {section} {} monitor cpu memory ram threshold warning critical toast notification terminate kill process",
            t!("resource_thresholds.enable_help"),
        ),
        Page::InstanceLimits => format!(
            "{label} {section} {} instance limits count maximum processes monitor notifications full path",
            t!("instance_limits.enable_help"),
        ),
        Page::InstanceBalancing => format!(
            "{label} {section} {} instance balancing instances processes executable full path whole cores scheduling preferences CPU Sets",
            t!("instance_balancing.enable_help"),
        ),
        Page::KeepRunning => format!(
            "{label} {section} {} keep running relaunch restart app process exit arguments retry resume",
            t!("keep_running.enable_help"),
        ),
        Page::MemoryTrim => format!(
            "{label} {section} {} {} {} {} memory ram trim working set idle background exclusion",
            t!("memory_trim.enable_help"),
            t!("memory_trim.rules_help"),
            t!("memory_trim.exclude_foreground"),
            t!("memory_trim.exclude_visible_windows"),
        ),
        Page::ProcessorAffinityHard => format!(
            "{label} {section} {} {} processor affinity hard allowed processors per app foreground",
            t!("processor_affinity_hard.enable_help"),
            t!("cpu_allocation.rule_scope"),
        ),
        Page::WinderustBehaviour => format!(
            "{label} {section} {} {} {} winderust behaviour startup tray fail failure suppression export import",
            t!("settings.intro_1"),
            t!("settings.intro_2"),
            t!("settings.failure_suppression_threshold_help"),
        ),
        Page::Automation => format!(
            "{label} {section} {} {} {} {} {} {} automation master switch enabled features power source profiles read-only CLI PowerShell capabilities status explain --pid --json --enable-read-only-cli",
            t!("settings.master_switch"),
            t!("settings.configured_features"),
            t!("settings.cli_commands"),
            t!("settings.cli_preview"),
            t!("settings.cli_status"),
            t!("settings.cli_explain"),
        ),
        Page::LanguageAndAppearance => format!(
            "{label} {section} {} language appearance theme dark light amoled oled pure black system accent color palette localization display ui enabled feature counts status cards pills",
            t!("common.theme_help"),
        ),
        Page::KeyboardShortcuts => format!(
            "{label} {section} {} {} {} {} keyboard shortcuts hotkeys keybindings show winderust background system-wide shortcut",
            t!("settings.search_shortcut"),
            t!("settings.show_winderust_shortcut"),
            t!("settings.shortcuts_system_wide"),
            t!("settings.reset_shortcuts"),
        ),
        Page::Notifications => format!(
            "{label} {section} {} windows notifications alerts",
            t!("settings.windows_notifications"),
        ),
        Page::ProcessorGroups => format!(
            "{label} {section} {} {} processor groups cpu topology multi-group ideal processor",
            t!("processor_groups.layout"),
            t!("processor_groups.ideal"),
        ),
        Page::Diagnostics => format!(
            "{label} {section} {} {} {} interrupt timing dpc isr etw diagnostics latency trace frame report fps frametime frame time presentmon csv",
            t!("interrupt_timing.title"),
            t!("frame_report.title"),
            t!("frame_report.open"),
        ),
        Page::ExperimentalFeatures => format!(
            "{label} {section} {} {} experimental features process priority realtime advanced priority values",
            t!("settings.expose_all_priority_values_help"),
            t!("settings.process_guard"),
        ),
        Page::TimerResolution => format!(
            "{label} {section} {} {} timer resolution ntsettimerresolution scheduler latency wakeups battery high resolution timer foreground process rule",
            t!("timer_resolution.enable_help"),
            t!("timer_resolution.requested_help"),
        ),
        Page::Win32PrioritySeparation => format!(
            "{label} {section} {} {} {} win32 priority separation windows scheduler quantum foreground boost games gaming registry",
            t!("settings.win32_priority_separation_quantum_duration_help"),
            t!("settings.win32_priority_separation_quantum_behaviour_help"),
            t!("settings.win32_priority_separation_foreground_boost_help"),
        ),
        Page::About => format!(
            "{label} {section} {} {} {} about version project winderust update automatic check startup stable pre-release channel",
            t!("app.description"),
            t!("about.current_version"),
            t!("about.update_channel"),
        ),
    };
    if page != Page::PriorityControl && page.section_landing_page() == Page::PriorityControl {
        search.push(' ');
        search.push_str(&t!("priority_control.protect_child_processes"));
        search.push_str(" child processes descendants");
    }
    search
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn each_feature_toggle_reads_and_changes_its_settings_field() {
        // Keep this expectation independent of the generated accessors so a
        // page wired to the wrong field cannot pass a read/write round trip.
        type Toggle = fn(&mut Settings) -> &mut bool;
        let fields: &[(Page, Toggle)] = &[
            (Page::AdaptiveEngine, |s| &mut s.adaptive_engine.enabled),
            (Page::AdaptiveProcessorPower, |s| {
                &mut s.adaptive_engine.adaptive_processor_power_enabled
            }),
            (Page::EfficiencyMode, |s| &mut s.efficiency_mode.enabled),
            (Page::MemoryTrim, |s| &mut s.memory_trim.enabled),
            (Page::ResourceThresholds, |s| {
                &mut s.resource_thresholds.enabled
            }),
            (Page::KeepRunning, |s| &mut s.keep_running.enabled),
            (Page::InstanceLimits, |s| &mut s.instance_limits.enabled),
            (Page::InstanceBalancing, |s| {
                &mut s.instance_balancing.enabled
            }),
            (Page::ByFocus, |s| &mut s.by_focus.enabled),
            (Page::ByRunningApp, |s| &mut s.by_running_app.enabled),
            (Page::ByCpuLoad, |s| &mut s.by_cpu_load.enabled),
            (Page::ByActivity, |s| &mut s.by_activity.enabled),
            (Page::ByTime, |s| &mut s.by_time.enabled),
            (Page::ProcessPriority, |s| &mut s.process_priority.enabled),
            (Page::ThreadPriority, |s| &mut s.thread_priority.enabled),
            (Page::DynamicPriorityBoost, |s| {
                &mut s.dynamic_priority_boost.enabled
            }),
            (Page::IoPriority, |s| &mut s.io_priority.enabled),
            (Page::GpuPriority, |s| &mut s.gpu_priority.enabled),
            (Page::MemoryPriority, |s| &mut s.memory_priority.enabled),
            (Page::CpuLimiter, |s| &mut s.cpu_limiter.enabled),
            (Page::CpuSetsSoft, |s| &mut s.cpu_sets_soft.enabled),
            (Page::ProcessorAffinityHard, |s| {
                &mut s.processor_affinity_hard.enabled
            }),
            (Page::AppSuspension, |s| &mut s.app_suspension.enabled),
            (Page::SleepPrevention, |s| &mut s.sleep_prevention.enabled),
            (Page::TimerResolution, |s| &mut s.timer_resolution.enabled),
        ];
        let pages = Page::sections()
            .iter()
            .flat_map(|section| {
                std::iter::once(section.landing_page).chain(section.pages.iter().copied())
            })
            .collect::<HashSet<_>>();
        assert!(fields.iter().all(|(page, _)| pages.contains(page)));
        let baseline = Settings::default();
        for page in pages {
            let Some((_, expected_field)) = fields.iter().find(|(route, _)| *route == page) else {
                assert!(feature_toggle(page).is_none(), "{page:?}");
                assert_eq!(feature_page_enabled(&baseline, page), None, "{page:?}");
                continue;
            };
            let toggle = feature_toggle(page).expect("toggle for registered feature page");
            let mut settings = baseline.clone();
            let mut expected = baseline.clone();
            let field = expected_field(&mut expected);
            let enabled = *field;
            assert_eq!(
                feature_page_enabled(&settings, page),
                Some(enabled),
                "{page:?}"
            );
            *field = !enabled;
            *toggle(&mut settings) = !enabled;
            assert!(
                settings == expected,
                "{page:?} wrote an unexpected settings field"
            );
            assert_eq!(
                feature_page_enabled(&settings, page),
                Some(!enabled),
                "{page:?}"
            );
        }
    }

    #[test]
    fn every_feature_toggle_has_one_shortcut_action_in_navigation_order() {
        let pages = Page::sections()
            .iter()
            .flat_map(|section| section.pages.iter().copied())
            .filter(|page| feature_toggle(*page).is_some());
        let shortcut_pages = ShortcutAction::FEATURES
            .into_iter()
            .filter_map(ShortcutAction::page);
        assert!(pages.eq(shortcut_pages));
    }

    #[test]
    fn default_workspace_shortcuts_follow_visible_navigation_order() {
        for show_advanced in [false, true] {
            let defaults = workspace_shortcut_defaults(show_advanced);
            assert!(defaults
                .iter()
                .map(|&(workspace, key)| (workspace.page(), key))
                .eq(workspace_sections(show_advanced)
                    .map(|section| section.landing_page)
                    .zip('1'..='9')));
        }
    }

    #[test]
    fn history_skips_hidden_advanced_pages_without_losing_the_cursor() {
        let visible = |page: Page| page.section_landing_page() != Page::AdvancedControls;
        let mut history = History::default();
        history.visit(Page::TimerResolution);
        history.visit(Page::About);

        assert_eq!(history.travel(false, visible), Some(Page::Dashboard));
        assert_eq!(history.travel(false, visible), None);
        assert_eq!(history.travel(true, visible), Some(Page::About));
        assert_eq!(history.travel(false, |_| true), Some(Page::TimerResolution));
    }

    #[test]
    fn page_sections_are_consistent() {
        let mut pages = HashSet::new();

        for section in Page::sections() {
            assert_eq!(section.landing_page.child_pages(), Some(section.pages));
            for page in section.pages {
                assert_eq!(page.section_landing_page(), section.landing_page);
                assert!(pages.insert(*page), "{page:?} belongs to multiple sections");
            }
        }
    }

    #[test]
    fn diagnostic_and_layout_queries_open_the_read_only_pages() {
        let title = t!("interrupt_timing.title");
        let diagnostics = t!("settings.diagnostics");
        for query in [
            title.as_ref(),
            diagnostics.as_ref(),
            "DPC latency",
            "ISR",
            "ETW trace",
            "PresentMon",
            "FPS",
            "frame time",
        ] {
            assert_eq!(
                search_pages(query, false),
                vec![Page::Diagnostics],
                "{query}"
            );
        }
        for query in ["CPU topology", "multi-group", "Ideal Processor"] {
            assert_eq!(search_pages(query, false), vec![Page::ProcessorGroups]);
        }
        for page in [Page::ProcessorGroups, Page::Diagnostics] {
            assert!(!page.supports_power_source_profiles());
            assert!(feature_toggle(page).is_none());
        }
    }

    #[test]
    fn game_profiles_are_scoped_to_cpu_control_without_a_second_page() {
        let choices =
            |query: &str, section| navigation_search_choices(query, false, SearchScope(section));
        let game = SearchDestination::GameProfiles;
        assert_eq!(choices("GAME", None).first(), Some(&game));
        assert!(choices("", None).is_empty());
        assert!(!choices("game", Some(Page::PowerPlanControl)).contains(&game));
        let cpu = choices("", Some(Page::CpuControl));
        assert!(cpu
            .windows(2)
            .any(|items| items == [SearchDestination::Page(Page::AdaptiveEngine), game]));
        assert_eq!(cpu.iter().filter(|&&item| item == game).count(), 1);
    }

    #[test]
    fn settings_search_finds_dedicated_shortcuts_and_notification_pages() {
        assert_eq!(
            search_pages("hotkeys", false),
            vec![Page::KeyboardShortcuts]
        );

        let pages = search_pages("windows notifications", false);
        assert!(pages.contains(&Page::Notifications));
        assert!(!pages.contains(&Page::WinderustBehaviour));
    }

    #[test]
    fn power_source_profiles_are_limited_to_configurable_feature_pages() {
        assert!(Page::AdaptiveEngine.supports_power_source_profiles());
        assert!(Page::AdaptiveProcessorPower.supports_power_source_profiles());
        assert!(Page::ByFocus.supports_power_source_profiles());
        assert!(Page::TimerResolution.supports_power_source_profiles());
        assert!(!Page::Dashboard.supports_power_source_profiles());
        assert!(!Page::Watchdog.supports_power_source_profiles());
        for page in WATCHDOG_PAGES {
            assert!(!page.supports_power_source_profiles(), "{page:?}");
        }
        assert!(!Page::InstanceBalancing.supports_power_source_profiles());
        assert!(!Page::PowerPlanControl.supports_power_source_profiles());
        assert!(!Page::ActionLog.supports_power_source_profiles());
        assert!(!Page::WinderustBehaviour.supports_power_source_profiles());
        assert!(!Page::About.supports_power_source_profiles());
    }
}
