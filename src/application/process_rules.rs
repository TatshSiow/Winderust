use crate::config::executable_validation::validate_path;
use crate::config::{
    normalize_path_slashes, AppSuspensionRule, NetworkThresholdUnit, ProcessExclusionRule,
    ProcessGuardSettings, Settings, TimerResolutionRule, TimerResolutionSettings,
};
use crate::config::{ByFocusRule, ByRunningAppRule, ExecutableSelector};
use crate::config::{CpuLimiterRule, CpuLimiterSettings, ProcessRuleMode};
use crate::foreground::same_executable_path;
use crate::platform::windows::executable_identity::WindowsIdentity;
use std::path::Path;

pub(crate) mod picker;
pub(crate) mod power_preview;

pub(crate) fn contains_process_path(list: &[String], executable_path: &str) -> bool {
    crate::foreground::process_list::matching_process_path(list, executable_path).is_some()
}

pub(crate) fn executable_identity() -> impl crate::config::ExecutableValidation {
    WindowsIdentity
}

pub(crate) fn can_add_exact_process_candidate(
    process: &str,
    contains_process: impl FnOnce(&str) -> bool,
    is_builtin_excluded: impl FnOnce(&str) -> bool,
) -> bool {
    let process_path = Path::new(process);
    let process_name = process_path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(process);
    process_path.is_absolute() && !contains_process(process) && !is_builtin_excluded(process_name)
}

pub(crate) fn can_add_process_target<'a>(
    target: &ExecutableSelector,
    existing: impl IntoIterator<Item = &'a ExecutableSelector>,
    guard: impl FnOnce(&str) -> bool,
) -> bool {
    if !target.is_configured()
        || existing
            .into_iter()
            .any(|other| target.same_target(other, &WindowsIdentity))
    {
        return false;
    }
    match target {
        ExecutableSelector::ExactPath { executable_path } => {
            can_add_exact_process_candidate(executable_path, |_| false, guard)
        }
        ExecutableSelector::ExactName { executable_name } => !guard(executable_name),
        ExecutableSelector::NamePattern { .. } => true,
    }
}

pub(crate) fn can_add_cpu_limiter_target(
    settings: &CpuLimiterSettings,
    process_guard: &ProcessGuardSettings,
    target: &ExecutableSelector,
) -> bool {
    can_add_process_target(
        target,
        settings.rules.iter().map(|rule| &rule.selector),
        |name| process_guard.excludes(name),
    )
}

pub(crate) fn new_cpu_limiter_rule(selector: ExecutableSelector) -> CpuLimiterRule {
    CpuLimiterRule {
        enabled: true,
        selector,
        focus_mode: ProcessRuleMode::Default,
        visible_window_mode: ProcessRuleMode::Default,
        background_mode: ProcessRuleMode::Default,
        focus_allowed_cpu_time_percent: 50,
        visible_window_allowed_cpu_time_percent: 50,
        background_allowed_cpu_time_percent: 50,
        affinity_limit: None,
    }
}

pub(crate) fn exact_path_input(input: &str) -> &str {
    let input = input.trim_start();
    if let Some(quoted) = input
        .trim_end()
        .strip_prefix('"')
        .and_then(|path| path.strip_suffix('"'))
    {
        return quoted;
    }
    if input.starts_with(r"\\?\") {
        input
    } else {
        input.trim_ascii_end()
    }
}

pub(crate) fn picked_path_input(path: String) -> String {
    if exact_path_input(&path) == path {
        path
    } else {
        format!("\"{path}\"")
    }
}

pub(crate) fn power_rule_path(input: &str) -> Option<&str> {
    let path = exact_path_input(input);
    validate_path(path).is_ok().then_some(path)
}

pub(crate) fn addable_by_focus_path<'a>(settings: &Settings, path: &'a str) -> Option<&'a str> {
    validate_path(path).ok()?;
    (!settings
        .by_focus
        .rules
        .iter()
        .any(|rule| selector_path_matches(&rule.selector, path)))
    .then_some(path)
}

pub(crate) fn can_add_by_focus_target(settings: &Settings, selector: &ExecutableSelector) -> bool {
    if settings.advanced.process_guard.excludes(selector.value()) {
        return false;
    }
    match selector.exact_path() {
        Some(path) => addable_by_focus_path(settings, path).is_some(),
        None => !settings
            .by_focus
            .rules
            .iter()
            .any(|rule| rule.selector.same_target(selector, &WindowsIdentity)),
    }
}

pub(crate) fn new_by_focus_rule(
    selector: impl Into<ExecutableSelector>,
    power_plan_guid: Option<String>,
) -> ByFocusRule {
    let (selector, name) = power_rule_target(selector.into());
    ByFocusRule {
        enabled: true,
        name,
        selector,
        power_plan_guid,
    }
}

pub(crate) fn addable_by_running_app_path<'a>(
    settings: &Settings,
    path: &'a str,
) -> Option<&'a str> {
    validate_path(path).ok()?;
    can_add_exact_process_candidate(
        path,
        |path| {
            settings
                .by_running_app
                .rules
                .iter()
                .any(|rule| selector_path_matches(&rule.selector, path))
        },
        |name| settings.advanced.process_guard.excludes(name),
    )
    .then_some(path)
}

pub(crate) fn selector_path_matches(selector: &ExecutableSelector, path: &str) -> bool {
    selector
        .exact_path()
        .is_some_and(|target| same_executable_path(Path::new(target.trim_start()), Path::new(path)))
}

pub(crate) fn can_add_by_running_app_target(
    settings: &Settings,
    selector: &ExecutableSelector,
) -> bool {
    match selector.exact_path() {
        Some(path) => addable_by_running_app_path(settings, path).is_some(),
        None => {
            !settings.advanced.process_guard.excludes(selector.value())
                && !settings
                    .by_running_app
                    .rules
                    .iter()
                    .any(|rule| rule.selector.same_target(selector, &WindowsIdentity))
        }
    }
}

pub(crate) fn new_by_running_app_rule(
    selector: impl Into<ExecutableSelector>,
    power_plan_guid: Option<String>,
) -> ByRunningAppRule {
    let (selector, name) = power_rule_target(selector.into());
    ByRunningAppRule {
        enabled: true,
        name,
        selector,
        power_plan_guid,
    }
}

fn power_rule_target(mut selector: ExecutableSelector) -> (ExecutableSelector, String) {
    let name = match &mut selector {
        ExecutableSelector::ExactPath { executable_path } => {
            *executable_path = normalize_path_slashes(executable_path).into_owned();
            Path::new(executable_path)
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or(executable_path)
                .to_owned()
        }
        _ => selector.value().to_owned(),
    };
    (selector, name)
}

pub(crate) fn new_process_exclusion_rule(process: &str) -> ProcessExclusionRule {
    ProcessExclusionRule {
        selector: normalize_path_slashes(process).into_owned().into(),
        ..Default::default()
    }
}

pub(crate) fn new_app_suspension_rule(selector: ExecutableSelector) -> AppSuspensionRule {
    AppSuspensionRule {
        enabled: true,
        selector,
        window_policy: None,
        network_wake_enabled: true,
        audio_wake_enabled: true,
        network_download_threshold_bytes: 1,
        network_download_threshold_unit: NetworkThresholdUnit::Bytes,
        network_upload_threshold_bytes: 0,
        network_upload_threshold_unit: NetworkThresholdUnit::Bytes,
    }
}

pub(crate) fn can_add_timer_resolution_process(
    settings: &TimerResolutionSettings,
    target: &ExecutableSelector,
) -> bool {
    can_add_process_target(
        target,
        settings.rules.iter().map(|rule| &rule.selector),
        |_| false,
    )
}

pub(crate) fn new_timer_resolution_rule(
    selector: ExecutableSelector,
    desired_100ns: u32,
) -> TimerResolutionRule {
    TimerResolutionRule {
        enabled: true,
        selector,
        desired_100ns,
    }
}

#[test]
fn memory_trim_add_rejects_enabled_and_disabled_equivalent_exclusions() {
    let mut settings = crate::config::MemoryTrimSettings::default();
    let can_add = |settings: &crate::config::MemoryTrimSettings, path: &str| {
        can_add_process_target(
            &path.into(),
            settings.exclusions.iter().map(|rule| &rule.selector),
            |_| false,
        )
    };
    assert!(can_add(&settings, "C:/Apps/example.exe"));
    settings
        .exclusions
        .push(new_process_exclusion_rule("C:/Apps/example.exe"));
    for enabled in [true, false] {
        settings.exclusions[0].enabled = enabled;
        assert!(!can_add(&settings, "c:/apps/EXAMPLE.exe"));
    }
}

#[test]
fn custom_rule_eligibility_tracks_the_shared_process_guard() {
    let mut settings = Settings::default();
    let name = "SystemSettings.EXE";
    let path = r"C:\Windows\ImmersiveControlPanel\SystemSettings.exe";
    for allowed in [false, true] {
        settings.advanced.process_guard.set_enabled(name, !allowed);
        let guard = &settings.advanced.process_guard;
        assert_eq!(
            can_add_cpu_limiter_target(&settings.cpu_limiter, guard, &path.into()),
            allowed
        );
        assert!(can_add_process_target(
            &path.into(),
            settings
                .memory_trim
                .exclusions
                .iter()
                .map(|rule| &rule.selector),
            |_| false,
        ));
        assert_eq!(
            can_add_process_target(
                &path.into(),
                settings
                    .app_suspension
                    .suspendable_apps
                    .iter()
                    .map(|rule| &rule.selector),
                |name| guard.excludes(name),
            ),
            allowed
        );
        assert_eq!(
            addable_by_running_app_path(&settings, path),
            allowed.then_some(path)
        );
        let selector = ExecutableSelector::from_name(name).unwrap();
        assert_eq!(can_add_by_running_app_target(&settings, &selector), allowed);
        assert_eq!(can_add_by_focus_target(&settings, &selector), allowed);
    }
}

pub(crate) fn instance_balancing_status(
    enabled: bool,
    result: Option<(
        crate::action_log::ActionLogResult,
        &crate::runtime::automation::InstanceBalancingDetail,
    )>,
) -> &'static str {
    use crate::action_log::ActionLogResult;
    use crate::runtime::automation::InstanceBalancingDetail::{
        Assigned, Diagnostic, InsufficientCapacity, WaitingForInstances, WaitingForStableCohort,
    };

    if !enabled {
        return "common.inactive";
    }
    match result {
        Some((ActionLogResult::Applied, Assigned(_))) => "common.applied",
        Some((ActionLogResult::Failed, _)) => "common.error",
        Some((_, WaitingForInstances | WaitingForStableCohort | InsufficientCapacity)) => {
            "common.waiting"
        }
        Some((_, Diagnostic(_))) => "common.unavailable",
        _ => "common.unknown",
    }
}
