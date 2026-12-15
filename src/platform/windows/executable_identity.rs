use std::{
    borrow::Cow,
    path::{Path, PathBuf},
};

use crate::config::{normalize_path_slashes, ExecutableIdentity, ExecutableValidation};

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct WindowsIdentity;

impl ExecutableIdentity for WindowsIdentity {
    fn same_name(&self, left: &str, right: &str) -> bool {
        left.eq_ignore_ascii_case(right) || unicode_case_match(left, right)
    }

    fn same_path(&self, left: &Path, right: &Path) -> bool {
        executable_path_match(left, right).0
    }
}

// Policies can request comparisons through Observe without access to the
// executable lookup or the stricter Instance Limits validation operations.
impl ExecutableIdentity for crate::runtime::observations::ExecutableObservations {
    fn same_name(&self, left: &str, right: &str) -> bool {
        WindowsIdentity.same_name(left, right)
    }

    fn same_path(&self, left: &Path, right: &Path) -> bool {
        WindowsIdentity.same_path(left, right)
    }
}

impl ExecutableValidation for WindowsIdentity {
    fn own_executable(&self) -> Result<PathBuf, String> {
        std::env::current_exe().map_err(|error| error.to_string())
    }

    fn paths_equal(&self, left: &str, right: &str) -> Result<bool, String> {
        super::instance_limits::paths_equal(left, right)
    }
}

pub(crate) fn executable_path_match(left: &Path, right: &Path) -> (bool, bool) {
    if left.as_os_str() == right.as_os_str() {
        return (true, true);
    }
    // A lossy display string cannot establish identity between different native paths.
    let Some((left_text, right_text)) = left.to_str().zip(right.to_str()) else {
        return (false, true);
    };
    let left_key = normalize_path_slashes(left_text);
    let right_key = normalize_path_slashes(right_text);
    if left_key == right_key {
        return (true, true);
    }
    let ascii_case_match = left_key.eq_ignore_ascii_case(&right_key);
    if !ascii_case_match {
        match try_unicode_case_match(&left_key, &right_key) {
            Some(true) => {}
            Some(false) => return (false, true),
            None => return (false, false),
        }
    }

    // Either result can change when Windows resolves a case alias differently.
    let same = match (std::fs::canonicalize(left), std::fs::canonicalize(right)) {
        (Ok(left), Ok(right)) => {
            left.as_os_str() == right.as_os_str()
                || left
                    .to_str()
                    .zip(right.to_str())
                    .is_some_and(|(left, right)| {
                        normalize_path_slashes(left) == normalize_path_slashes(right)
                    })
        }
        (Err(_), Err(_)) => ascii_case_match,
        _ => false,
    };
    (same, false)
}

// Ordinal equality makes Unicode spellings candidates for full path verification.
pub(crate) fn unicode_case_match(left: &str, right: &str) -> bool {
    try_unicode_case_match(left, right) == Some(true)
}

fn try_unicode_case_match(left: &str, right: &str) -> Option<bool> {
    if left.is_ascii() && right.is_ascii() {
        return Some(false);
    }
    let mut left_buffer = [0; 128];
    let mut right_buffer = [0; 128];
    let left = utf16_for_ordinal(left, &mut left_buffer);
    let right = utf16_for_ordinal(right, &mut right_buffer);
    super::ordinal_equal(&left, &right).ok()
}

fn utf16_for_ordinal<'a>(text: &str, buffer: &'a mut [u16]) -> Cow<'a, [u16]> {
    // The UTF-8 byte length bounds the UTF-16 unit count.
    if text.len() > buffer.len() {
        return Cow::Owned(text.encode_utf16().collect());
    }
    let mut len = 0;
    for unit in text.encode_utf16() {
        buffer[len] = unit;
        len += 1;
    }
    Cow::Borrowed(&buffer[..len])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ExecutableSelector, InstanceBalancingRule, InstanceBalancingSettings};

    #[test]
    fn instance_limits_rejects_an_unrepresentable_self_path_before_comparing() {
        use std::{ffi::OsString, os::windows::ffi::OsStringExt};

        struct InvalidSelfPath;

        impl ExecutableIdentity for InvalidSelfPath {
            fn same_name(&self, _: &str, _: &str) -> bool {
                unreachable!()
            }
            fn same_path(&self, _: &Path, _: &Path) -> bool {
                unreachable!()
            }
        }

        impl ExecutableValidation for InvalidSelfPath {
            fn own_executable(&self) -> Result<PathBuf, String> {
                Ok(OsString::from_wide(&[0xd800]).into())
            }
            fn paths_equal(&self, _: &str, _: &str) -> Result<bool, String> {
                panic!("a lossy path cannot establish identity")
            }
        }

        let rule = crate::config::InstanceLimitsRule::new(r"C:\Apps\worker.exe".into());
        assert_eq!(
            rule.validate(&InvalidSelfPath).unwrap_err(),
            "Winderust's executable path contains unsupported Unicode."
        );
    }

    #[test]
    fn windows_selectors_distinguish_ordinal_names_from_verified_paths() {
        let pattern = ExecutableSelector::from_name("\u{00c9}diteur*-?.exe").unwrap();
        let name = "\u{00e9}diteur-a-\u{1f9ea}.EXE";
        let path = Path::new("C:\\Apps\\\u{00c9}diteur-a-\u{1f9ea}.exe");
        assert!(pattern.matches_observed_path(path, name, &WindowsIdentity));
        assert!(!pattern.matches_observed_path(path, "\u{00e9}diteur-b-c.exe", &WindowsIdentity));

        // An invalid directory guarantees both canonicalizations fail.
        let exact = ExecutableSelector::from("  C:\\<missing>\\\u{00c9}diteur.exe");
        assert!(exact.matches_path(
            Path::new("C:/<missing>/\u{00c9}DITEUR.EXE"),
            &WindowsIdentity
        ));
        assert!(exact.basename_may_match("\u{00e9}diteur.exe", &WindowsIdentity));
        assert!(!exact.matches_path(
            Path::new("C:/<missing>/\u{00e9}diteur.exe"),
            &WindowsIdentity
        ));
        assert!(!exact.matches_path(
            Path::new("C:/<missing>/\u{00c9}diteur.exe "),
            &WindowsIdentity
        ));
    }
    #[test]
    fn equivalent_unicode_paths_conflict_even_when_a_rule_or_feature_is_disabled() {
        let mut settings = InstanceBalancingSettings {
            enabled: false,
            rules: vec![
                InstanceBalancingRule {
                    enabled: true,
                    selector: "C:/Apps/\u{00e9}\u{6d4b}\u{8bd5}.exe".into(),
                },
                InstanceBalancingRule {
                    enabled: false,
                    selector: "c:\\apps\\\u{00c9}\u{6d4b}\u{8bd5}.EXE".into(),
                },
            ],
        };
        assert!(settings.validate(&WindowsIdentity).is_err());
        settings.rules[1].selector = r"C:\Other\app.exe".into();
        assert!(settings.validate(&WindowsIdentity).is_ok());
    }
}
