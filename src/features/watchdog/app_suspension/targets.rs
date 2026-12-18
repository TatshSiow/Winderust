//! App Suspension eligibility from supplied catalog, identity and window evidence.
use std::path::Path;

use crate::{
    config::{
        AppSuspensionRule, AppSuspensionSettings, AppSuspensionWindowPolicy, ExecutableIdentity,
        ProcessGuardSettings,
    },
    process_values::ProcessInfo,
};

pub(crate) struct TargetContext {
    pub(crate) foreground_process_id: u32,
    pub(crate) current_process_id: u32,
    pub(crate) current_session_id: u32,
    pub(crate) allow_cross_session_process_control: bool,
}

pub(crate) fn enabled_rules<'a>(
    settings: &'a AppSuspensionSettings,
    guard: &'a ProcessGuardSettings,
) -> impl Iterator<Item = &'a AppSuspensionRule> + Clone {
    settings.suspendable_apps.iter().filter(move |rule| {
        rule.enabled
            && rule.selector.is_configured()
            && rule.selector.exact_path().is_none_or(|path| {
                let path = path.trim_start();
                Path::new(path).file_name().is_some() && !guard.excludes(path)
            })
    })
}

pub(crate) fn has_enabled_rules(
    settings: &AppSuspensionSettings,
    guard: &ProcessGuardSettings,
) -> bool {
    enabled_rules(settings, guard).next().is_some()
}

pub(crate) fn matches_enabled_name<'a>(
    mut rules: impl Iterator<Item = &'a AppSuspensionRule>,
    name: &str,
    identity: &impl ExecutableIdentity,
) -> bool {
    rules.any(|rule| rule.selector.try_basename_match(name, identity) != Some(false))
}

/// A potentially matching row with missing evidence prevents reporting the app as absent.
pub(crate) fn fully_observed(
    rule: &AppSuspensionRule,
    unresolved: &[(&str, Option<&Path>)],
    identity: &impl ExecutableIdentity,
) -> bool {
    !unresolved.iter().any(|(candidate, observed_path)| {
        rule.selector.try_basename_match(candidate, identity) != Some(false)
            && observed_path
                .is_none_or(|path| rule.selector.try_matches_path(path, identity) != Some(false))
    })
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Candidate {
    Skip,
    Unresolved,
    VerifyImage(u64),
}

impl TargetContext {
    pub(crate) fn candidate<'a>(
        &self,
        process: &ProcessInfo,
        guard: &ProcessGuardSettings,
        rules: impl Iterator<Item = &'a AppSuspensionRule>,
        identity: &impl ExecutableIdentity,
    ) -> Candidate {
        if process.id == 0
            || process.id == self.current_process_id
            || guard.excludes(&process.name)
            || process.is_critical == Some(true)
            || process.session_id == Some(0)
            || process.is_service_account == Some(true)
            || !matches_enabled_name(rules, &process.name, identity)
        {
            return Candidate::Skip;
        }

        match (
            process.creation_time,
            process.session_id,
            process.is_critical,
            process.is_service_account,
        ) {
            (Some(generation), Some(_), Some(false), Some(false)) => {
                Candidate::VerifyImage(generation)
            }
            (_, Some(id), _, _)
                if !self.allow_cross_session_process_control && id != self.current_session_id =>
            {
                Candidate::Skip
            }
            _ => Candidate::Unresolved,
        }
    }

    pub(crate) fn in_session(&self, generation: u64, session: Option<u32>) -> Candidate {
        match session {
            Some(id) if id == self.current_session_id => Candidate::VerifyImage(generation),
            Some(_) => Candidate::Skip,
            None => Candidate::Unresolved,
        }
    }
}

pub(crate) enum ImageMatch<'a, 's> {
    Skip,
    Unresolved,
    Matched(&'a str, &'s AppSuspensionRule),
}

/// An unavailable image or comparison can neither authorize a freeze nor prove absence.
pub(crate) fn match_image<'a, 's>(
    settings: &'s AppSuspensionSettings,
    image: Option<&'a Path>,
    identity: &impl ExecutableIdentity,
) -> ImageMatch<'a, 's> {
    let Some(image) = image else {
        return ImageMatch::Unresolved;
    };
    let Some(path) = image.to_str() else {
        return ImageMatch::Skip;
    };
    match settings.matching_suspendable_app(path, identity) {
        Ok(Some(rule)) => ImageMatch::Matched(path, rule),
        Ok(None) => ImageMatch::Skip,
        Err(_) => ImageMatch::Unresolved,
    }
}

pub(crate) fn needs_visibility(policy: AppSuspensionWindowPolicy) -> bool {
    policy.suspend_visible_window_apps != policy.suspend_background_apps
}

pub(crate) fn window_allows_suspension(
    policy: AppSuspensionWindowPolicy,
    focused: bool,
    visible: impl FnOnce() -> bool,
) -> bool {
    if focused {
        return false;
    }
    if needs_visibility(policy) && visible() {
        policy.suspend_visible_window_apps
    } else {
        policy.suspend_background_apps
    }
}

pub(crate) fn release_without_visibility(
    settings: &AppSuspensionSettings,
    manual: bool,
    path: &Path,
    focused: impl FnOnce() -> bool,
    identity: &impl ExecutableIdentity,
) -> bool {
    if manual {
        return false;
    }
    focused()
        || path.to_str().is_some_and(|path| {
            !settings
                .window_policy_for(path, identity)
                .is_ok_and(|policy| {
                    policy.suspend_visible_window_apps || policy.suspend_background_apps
                })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{executable_identity::ComparisonFixture, TestIdentity};

    fn rule() -> AppSuspensionRule {
        AppSuspensionRule {
            enabled: true,
            selector: r"C:\Apps\chat.exe".into(),
            window_policy: None,
            network_wake_enabled: false,
            audio_wake_enabled: false,
            network_download_threshold_bytes: 0,
            network_download_threshold_unit: Default::default(),
            network_upload_threshold_bytes: 0,
            network_upload_threshold_unit: Default::default(),
        }
    }

    #[test]
    fn distinguish_missing_metadata_from_known_ineligible_sessions() {
        let context = TargetContext {
            foreground_process_id: 1,
            current_process_id: 2,
            current_session_id: 3,
            allow_cross_session_process_control: false,
        };
        let guard = ProcessGuardSettings::default();
        let rule = rule();
        let classify = |row: &ProcessInfo| {
            context.candidate(row, &guard, std::iter::once(&rule), &TestIdentity)
        };
        let mut row = ProcessInfo::from_entry(42, 0, "chat.exe".into());
        assert_eq!(classify(&row), Candidate::Unresolved);
        row.session_id = Some(4);
        assert_eq!(classify(&row), Candidate::Skip);
        row.session_id = Some(3);
        row.is_critical = Some(false);
        row.is_service_account = Some(false);
        assert_eq!(classify(&row), Candidate::Unresolved);
        row.creation_time = Some(91);
        assert_eq!(classify(&row), Candidate::VerifyImage(91));
        assert_eq!(context.in_session(91, None), Candidate::Unresolved);
        assert_eq!(context.in_session(91, Some(4)), Candidate::Skip);
        assert_eq!(context.in_session(91, Some(3)), Candidate::VerifyImage(91));
        row.session_id = Some(0);
        assert_eq!(classify(&row), Candidate::Skip);
    }

    #[test]
    fn uncertain_image_evidence_keeps_only_the_possible_rule_unresolved() {
        let settings = AppSuspensionSettings {
            suspendable_apps: vec![rule()],
            ..Default::default()
        };
        let rule = &settings.suspendable_apps[0];
        let image = Some(Path::new(r"C:\Apps\chat.exe"));
        let unknown = ComparisonFixture {
            name: Some(true),
            path: None,
        };
        assert!(matches!(
            match_image(&settings, None, &TestIdentity),
            ImageMatch::Unresolved
        ));
        assert!(matches!(
            match_image(&settings, image, &unknown),
            ImageMatch::Unresolved
        ));
        let unresolved = [("chat.exe", image)];
        assert!(!fully_observed(rule, &unresolved, &unknown));
        assert!(fully_observed(rule, &[("mail.exe", None)], &TestIdentity));
        assert!(matches!(
            match_image(&settings, image, &TestIdentity),
            ImageMatch::Matched(_, _)
        ));
    }

    #[test]
    fn focus_and_uniform_window_actions_need_no_visibility_check() {
        for background in [false, true] {
            for visible in [false, true] {
                let policy = AppSuspensionWindowPolicy {
                    suspend_visible_window_apps: visible,
                    suspend_background_apps: background,
                };
                assert!(!window_allows_suspension(policy, true, || panic!(
                    "focus wins"
                )));
                for is_visible in [false, true] {
                    assert_eq!(
                        window_allows_suspension(policy, false, || {
                            assert_ne!(visible, background);
                            is_visible
                        }),
                        if is_visible { visible } else { background }
                    );
                }
            }
        }
    }

    #[test]
    fn lost_visibility_preserves_manual_freezes_and_releases_known_non_targets() {
        let mut settings = AppSuspensionSettings {
            suspendable_apps: vec![rule()],
            ..Default::default()
        };
        let path = Path::new(r"C:\Apps\chat.exe");
        assert!(!release_without_visibility(
            &settings,
            true,
            path,
            || panic!("manual owner"),
            &TestIdentity
        ));
        let release = |s: &AppSuspensionSettings, focused| {
            release_without_visibility(s, false, path, || focused, &TestIdentity)
        };
        assert!(release(&settings, true));
        assert!(!release(&settings, false));
        settings.suspend_background_apps = false;
        assert!(release(&settings, false));
    }
}
