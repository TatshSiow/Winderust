use std::{
    borrow::Cow,
    path::{Path, PathBuf},
};

use crate::config::{normalize_path_slashes, ExecutableIdentity, ExecutableValidation};

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct WindowsIdentity;

impl ExecutableIdentity for WindowsIdentity {
    fn try_same_name(&self, left: &str, right: &str) -> Option<bool> {
        if left.eq_ignore_ascii_case(right) {
            Some(true)
        } else {
            try_unicode_case_match(left, right)
        }
    }

    fn try_same_path(&self, left: &Path, right: &Path) -> Option<bool> {
        observed_path_match(left, right).0
    }
}

// Policies can request comparisons through Observe without access to the
// executable lookup or the stricter Instance Limits validation operations.
impl ExecutableIdentity for crate::runtime::observations::ExecutableObservations {
    fn try_same_name(&self, left: &str, right: &str) -> Option<bool> {
        WindowsIdentity.try_same_name(left, right)
    }

    fn try_same_path(&self, left: &Path, right: &Path) -> Option<bool> {
        WindowsIdentity.try_same_path(left, right)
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
    let (same, reusable) = observed_path_match(left, right);
    (same == Some(true), reusable)
}

fn observed_path_match(left: &Path, right: &Path) -> (Option<bool>, bool) {
    compare_paths(left, right, try_unicode_case_match, |path| {
        std::fs::canonicalize(path)
    })
}

// Comparison certainty and eligibility for next-pass reuse are independent.
fn compare_paths(
    left: &Path,
    right: &Path,
    ordinal: impl FnOnce(&str, &str) -> Option<bool>,
    resolve: impl FnMut(&Path) -> std::io::Result<PathBuf>,
) -> (Option<bool>, bool) {
    compare_paths_with_ascii_fallback(left, right, ordinal, resolve, true)
}

fn compare_paths_with_ascii_fallback(
    left: &Path,
    right: &Path,
    ordinal: impl FnOnce(&str, &str) -> Option<bool>,
    mut resolve: impl FnMut(&Path) -> std::io::Result<PathBuf>,
    allow_ascii_fallback: bool,
) -> (Option<bool>, bool) {
    if left.as_os_str() == right.as_os_str() {
        return (Some(true), true);
    }
    // A lossy display string cannot establish identity between different native paths.
    let Some((left_text, right_text)) = left.to_str().zip(right.to_str()) else {
        return (Some(false), true);
    };
    let left_key = normalize_path_slashes(left_text);
    let right_key = normalize_path_slashes(right_text);
    if left_key == right_key {
        return (Some(true), true);
    }
    let ascii_case_match = left_key.eq_ignore_ascii_case(&right_key);
    if !ascii_case_match {
        match ordinal(&left_key, &right_key) {
            Some(true) => {}
            Some(false) => return (Some(false), true),
            None => return (None, false),
        }
    }

    // Either result can change when Windows resolves a case alias differently.
    let same = match (resolve(left), resolve(right)) {
        (Ok(left), Ok(right)) => Some(
            left.as_os_str() == right.as_os_str()
                || left
                    .to_str()
                    .zip(right.to_str())
                    .is_some_and(|(left, right)| {
                        normalize_path_slashes(left) == normalize_path_slashes(right)
                    }),
        ),
        // Preserve the existing ASCII case fallback when neither spelling resolves.
        (Err(_), Err(_)) if allow_ascii_fallback && ascii_case_match => Some(true),
        _ => None,
    };
    (same, false)
}

// Ordinal equality makes Unicode spellings candidates for full path verification.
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

/// Case aliases require filesystem evidence when merging installations or applying a Game profile.
pub(crate) struct VerifiedExecutablePaths<F>(pub(crate) F);

pub(crate) fn verified_executable_paths() -> impl ExecutableIdentity {
    VerifiedExecutablePaths(|path: &Path| std::fs::canonicalize(path))
}

impl<F: Fn(&Path) -> std::io::Result<PathBuf>> ExecutableIdentity for VerifiedExecutablePaths<F> {
    fn try_same_name(&self, left: &str, right: &str) -> Option<bool> {
        WindowsIdentity.try_same_name(left, right)
    }

    fn try_same_path(&self, left: &Path, right: &Path) -> Option<bool> {
        compare_paths_with_ascii_fallback(left, right, try_unicode_case_match, &self.0, false).0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ExecutableSelector, InstanceBalancingRule, InstanceBalancingSettings};

    #[test]
    fn path_comparison_retries_partial_resolution_without_reusing_an_answer() {
        let left = Path::new(r"C:\Game\app.exe");
        let right = Path::new(r"C:\Game\APP.exe");
        let no_ordinal = |_: &str, _: &str| -> Option<bool> {
            panic!("ASCII case does not need an ordinal read")
        };
        for missing in [left, right] {
            let mut calls = 0;
            let result = compare_paths(left, right, no_ordinal, |path| {
                calls += 1;
                if path == missing {
                    Err(std::io::ErrorKind::PermissionDenied.into())
                } else {
                    Ok(left.to_owned())
                }
            });
            assert_eq!(result, (None, false));
            assert_eq!(calls, 2);
        }
        assert_eq!(
            compare_paths(left, right, no_ordinal, |_| Ok(left.to_owned())),
            (Some(true), false)
        );
        assert_eq!(
            compare_paths(left, right, no_ordinal, |path| Ok(path.to_owned())),
            (Some(false), false)
        );
        let missing = |_: &Path| Err(std::io::ErrorKind::NotFound.into());
        assert_eq!(
            compare_paths(left, right, no_ordinal, missing),
            (Some(true), false)
        );
        assert_eq!(
            compare_paths(
                Path::new("\u{c9}.exe"),
                Path::new("\u{e9}.exe"),
                |_, _| Some(true),
                missing
            ),
            (None, false)
        );
    }

    #[test]
    fn ordinal_failure_does_not_resolve_paths_and_fast_paths_stay_lazy() {
        let path = Path::new(r"C:\Apps\app.exe");
        let no_read =
            |_: &Path| -> std::io::Result<PathBuf> { panic!("unexpected canonicalization") };
        for other in [path, Path::new("C:/Apps/app.exe")] {
            assert_eq!(
                compare_paths(
                    path,
                    other,
                    |_, _| panic!("unexpected ordinal read"),
                    no_read
                ),
                (Some(true), true)
            );
        }
        let other = Path::new("C:/Apps/\u{e9}.exe");
        assert_eq!(
            compare_paths(path, other, |_, _| None, no_read),
            (None, false)
        );
        assert_eq!(
            compare_paths(path, other, |_, _| Some(false), no_read),
            (Some(false), true)
        );
    }

    #[test]
    fn instance_limits_rejects_an_unrepresentable_self_path_before_comparing() {
        use std::{ffi::OsString, os::windows::ffi::OsStringExt};

        struct InvalidSelfPath;

        impl ExecutableIdentity for InvalidSelfPath {
            fn try_same_name(&self, _: &str, _: &str) -> Option<bool> {
                unreachable!()
            }
            fn try_same_path(&self, _: &Path, _: &Path) -> Option<bool> {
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
