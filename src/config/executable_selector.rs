use std::path::Path;

use serde::{Deserialize, Serialize};

use super::{
    executable_identity::{path_has_executable_name, try_executable_basename_match},
    ExecutableIdentity,
};

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged, try_from = "ExecutableSelectorFields")]
pub enum ExecutableSelector {
    ExactPath {
        executable_path: String,
    },
    ExactName {
        executable_name: String,
    },
    NamePattern {
        executable_name_pattern: ExecutableNamePattern,
    },
}

/// A rule that could outrank the fallback could not be checked this pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct UnresolvedRule;

#[derive(Deserialize)]
pub(super) struct ExecutableSelectorFields {
    pub(super) executable_path: Option<String>,
    pub(super) executable_name: Option<String>,
    pub(super) executable_name_pattern: Option<ExecutableNamePattern>,
}

impl TryFrom<ExecutableSelectorFields> for ExecutableSelector {
    type Error = &'static str;

    fn try_from(fields: ExecutableSelectorFields) -> Result<Self, Self::Error> {
        match (
            fields.executable_path,
            fields.executable_name,
            fields.executable_name_pattern,
        ) {
            (Some(executable_path), None, None) => Ok(Self::ExactPath { executable_path }),
            (None, Some(executable_name), None) => Ok(Self::ExactName { executable_name }),
            (None, None, Some(executable_name_pattern)) => Ok(Self::NamePattern {
                executable_name_pattern,
            }),
            _ => Err("Specify exactly one executable path, name, or name pattern."),
        }
    }
}

impl From<String> for ExecutableSelector {
    fn from(executable_path: String) -> Self {
        Self::ExactPath { executable_path }
    }
}

impl From<&str> for ExecutableSelector {
    fn from(executable_path: &str) -> Self {
        executable_path.to_owned().into()
    }
}

impl ExecutableSelector {
    pub fn value(&self) -> &str {
        match self {
            Self::ExactPath { executable_path } => executable_path,
            Self::ExactName { executable_name } => executable_name,
            Self::NamePattern {
                executable_name_pattern,
            } => executable_name_pattern.as_str(),
        }
    }

    pub fn exact_path(&self) -> Option<&str> {
        match self {
            Self::ExactPath { executable_path } => Some(executable_path),
            Self::ExactName { .. } | Self::NamePattern { .. } => None,
        }
    }

    pub(crate) fn from_name(name: &str) -> Option<Self> {
        if name.contains(['*', '?']) {
            ExecutableNamePattern::try_from(name.to_owned())
                .ok()
                .map(|executable_name_pattern| Self::NamePattern {
                    executable_name_pattern,
                })
        } else {
            is_valid_executable_name(name).then(|| Self::ExactName {
                executable_name: name.to_owned(),
            })
        }
    }

    pub(crate) fn matches_name(&self, name: &str, identity: &impl ExecutableIdentity) -> bool {
        self.try_matches_name(name, identity) == Some(true)
    }

    pub(crate) fn try_matches_name(
        &self,
        name: &str,
        identity: &impl ExecutableIdentity,
    ) -> Option<bool> {
        match self {
            Self::ExactPath { .. } => Some(false),
            Self::ExactName { executable_name } => identity.try_same_name(name, executable_name),
            Self::NamePattern {
                executable_name_pattern,
            } => executable_name_pattern.try_matches(name, identity),
        }
    }

    pub(crate) fn basename_may_match(
        &self,
        name: &str,
        identity: &impl ExecutableIdentity,
    ) -> bool {
        self.try_basename_match(name, identity) == Some(true)
    }

    pub(crate) fn try_basename_match(
        &self,
        name: &str,
        identity: &impl ExecutableIdentity,
    ) -> Option<bool> {
        match self.exact_path() {
            Some(path) => Path::new(path.trim_start())
                .file_name()
                .and_then(|value| value.to_str())
                .map_or(Some(false), |value| {
                    try_executable_basename_match(name, value, identity)
                }),
            None => self.try_matches_name(name, identity),
        }
    }

    pub(crate) fn matches_path(&self, path: &Path, identity: &impl ExecutableIdentity) -> bool {
        self.try_matches_path(path, identity) == Some(true)
    }

    pub(crate) fn try_matches_path(
        &self,
        path: &Path,
        identity: &impl ExecutableIdentity,
    ) -> Option<bool> {
        if let Some(target) = self.exact_path() {
            let target = target.trim_start();
            if target.is_empty() || path.as_os_str().is_empty() {
                return Some(false);
            }
            return identity.try_same_path(Path::new(target), path);
        }
        if !path.is_absolute() {
            return Some(false);
        }
        match path.file_name().and_then(|name| name.to_str()) {
            Some(name) => self.try_matches_name(name, identity),
            None => Some(false),
        }
    }

    pub(crate) fn matches_observed_path(
        &self,
        path: &Path,
        name: &str,
        identity: &impl ExecutableIdentity,
    ) -> bool {
        self.basename_may_match(name, identity)
            && (self.exact_path().is_some() || path_has_executable_name(path, name, identity))
            && self.matches_path(path, identity)
    }

    pub(crate) fn same_target(&self, other: &Self, identity: &impl ExecutableIdentity) -> bool {
        match (self, other) {
            (Self::ExactPath { .. }, Self::ExactPath { executable_path }) => {
                self.matches_path(Path::new(executable_path.trim_start()), identity)
            }
            (Self::ExactName { .. }, Self::ExactName { .. })
            | (Self::NamePattern { .. }, Self::NamePattern { .. }) => {
                identity.same_name(self.value(), other.value())
            }
            _ => false,
        }
    }

    pub(crate) fn is_configured(&self) -> bool {
        match self {
            Self::ExactPath { executable_path } => {
                Path::new(executable_path.trim_start()).is_absolute()
                    && !executable_path.contains('\0')
            }
            Self::ExactName { executable_name } => is_valid_executable_name(executable_name),
            Self::NamePattern { .. } => true,
        }
    }

    /// Resolve an edit against one snapshot, including disabled exact rules.
    /// Do not append or remove anything if an existing path might be the same target.
    pub(crate) fn exact_indices<'a>(
        selectors: impl Iterator<Item = &'a Self>,
        path: &Path,
        identity: &impl ExecutableIdentity,
    ) -> Result<Vec<usize>, UnresolvedRule> {
        let mut indices = Vec::new();
        for (index, selector) in selectors.enumerate() {
            if selector.exact_path().is_some()
                && selector
                    .try_matches_path(path, identity)
                    .ok_or(UnresolvedRule)?
            {
                indices.push(index);
            }
        }
        Ok(indices)
    }

    /// Compare only candidates that could still win. Equal ranks keep the first
    /// configured rule, including when its identity has not been verified.
    pub(crate) fn select_rule<'a, R>(
        rules: &'a [R],
        path: &Path,
        identity: &impl ExecutableIdentity,
        selector: impl Fn(&R) -> Option<&Self>,
    ) -> Result<Option<&'a R>, UnresolvedRule> {
        let mut best = None;
        for rule in rules {
            let Some(candidate) = selector(rule) else {
                continue;
            };
            let rank = candidate.specificity();
            if best.as_ref().is_some_and(|(prior, _)| *prior <= rank) {
                continue;
            }
            let result = match candidate.try_matches_path(path, identity) {
                Some(false) => continue,
                Some(true) => Ok(rule),
                None => Err(UnresolvedRule),
            };
            best = Some((rank, result));
            if candidate.exact_path().is_some() {
                break;
            }
        }
        best.map(|(_, result)| result).transpose()
    }

    pub(crate) fn specificity(&self) -> u8 {
        match self {
            Self::ExactPath { .. } => 0,
            Self::ExactName { .. } => 1,
            Self::NamePattern { .. } => 2,
        }
    }
}

pub(crate) fn is_valid_executable_name(name: &str) -> bool {
    name.trim() == name
        && !name.contains(['?', '*'])
        && name.chars().all(executable_pattern_character)
        && Path::new(name).file_name().is_some()
}

pub(crate) fn executable_pattern_character(character: char) -> bool {
    !character.is_ascii_control() && !r#"<>:"/\|"#.contains(character)
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct ExecutableNamePattern(String);

impl TryFrom<String> for ExecutableNamePattern {
    type Error = String;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        if value.trim() == value
            && value.contains(['*', '?'])
            && value.chars().take(256).count() <= 255
            && value.chars().all(executable_pattern_character)
        {
            Ok(Self(value))
        } else {
            Err(rust_i18n::t!("common.executable_name_pattern_invalid").into_owned())
        }
    }
}

impl ExecutableNamePattern {
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }

    pub(crate) fn matches(&self, name: &str, identity: &impl ExecutableIdentity) -> bool {
        self.try_matches(name, identity) == Some(true)
    }

    fn try_matches(&self, name: &str, identity: &impl ExecutableIdentity) -> Option<bool> {
        if name.is_empty() {
            return Some(false);
        }
        // A later star retry can prove a match even after an ordinal failure.
        let mut mismatch = Some(false);
        let mut pattern = self.as_str();
        let mut remaining = name;
        // Keep the last star so it can consume another character if the suffix fails.
        let mut retry = None;
        while let Some(&actual) = remaining.as_bytes().first() {
            match pattern.as_bytes().first().copied() {
                Some(b'*') => {
                    pattern = &pattern[1..];
                    retry = Some((pattern, remaining));
                    continue;
                }
                Some(expected)
                    if actual.is_ascii()
                        && (expected == b'?' || expected.eq_ignore_ascii_case(&actual)) =>
                {
                    pattern = &pattern[1..];
                    remaining = &remaining[1..];
                    continue;
                }
                Some(expected) if !expected.is_ascii() || !actual.is_ascii() => {
                    let (Some(expected), Some(actual)) =
                        (pattern.chars().next(), remaining.chars().next())
                    else {
                        return mismatch;
                    };
                    let expected_len = expected.len_utf8();
                    let actual_len = actual.len_utf8();
                    if expected == '?'
                        || identity
                            .try_same_name(&pattern[..expected_len], &remaining[..actual_len])
                            .unwrap_or_else(|| {
                                mismatch = None;
                                false
                            })
                    {
                        pattern = &pattern[expected_len..];
                        remaining = &remaining[actual_len..];
                        continue;
                    }
                }
                _ => {}
            }
            let Some((suffix, rest)) = retry else {
                return mismatch;
            };
            let Some(next) = rest.chars().next() else {
                return mismatch;
            };
            remaining = &rest[next.len_utf8()..];
            pattern = suffix;
            retry = Some((suffix, remaining));
        }
        if pattern.bytes().all(|byte| byte == b'*') {
            Some(true)
        } else {
            mismatch
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ExecutableIdentity, ExecutableNamePattern, ExecutableSelector, Path};
    use crate::config::TestIdentity;

    #[test]
    fn unresolved_exact_rule_blocks_edit_and_wins_only_if_it_precedes_a_match() {
        struct Partial;
        impl ExecutableIdentity for Partial {
            fn try_same_name(&self, _: &str, _: &str) -> Option<bool> {
                panic!("exact comparison should not read names")
            }
            fn try_same_path(&self, target: &Path, actual: &Path) -> Option<bool> {
                (target == actual).then_some(true)
            }
        }
        let path = Path::new(r"C:\Apps\worker.exe");
        let mut rules = [
            ExecutableSelector::from(r"C:\Alias\worker.exe"),
            ExecutableSelector::from(r"C:\Apps\worker.exe"),
        ];
        assert!(ExecutableSelector::select_rule(&rules, path, &Partial, |s| Some(s)).is_err());
        rules.reverse();
        assert_eq!(
            ExecutableSelector::select_rule(&rules, path, &Partial, |s| Some(s)),
            Ok(Some(&rules[0]))
        );
        assert!(ExecutableSelector::exact_indices(rules.iter(), path, &Partial).is_err());
        assert_eq!(
            ExecutableSelector::exact_indices(rules.iter(), path, &TestIdentity),
            Ok(vec![0])
        );
    }

    #[test]
    fn selector_short_circuits_before_native_comparisons() {
        struct RejectBasename;

        impl ExecutableIdentity for RejectBasename {
            fn try_same_name(&self, left: &str, right: &str) -> Option<bool> {
                assert_eq!((left, right), ("other.exe", "worker.exe"));
                Some(false)
            }

            fn try_same_path(&self, _: &Path, _: &Path) -> Option<bool> {
                panic!("rejected candidates must skip path comparisons")
            }
        }

        let exact = ExecutableSelector::from(r"C:\Apps\worker.exe");
        assert!(!exact.matches_observed_path(
            Path::new(r"C:\Apps\worker.exe"),
            "other.exe",
            &RejectBasename,
        ));
        assert!(!exact.matches_path(Path::new(""), &RejectBasename));
        let pattern = ExecutableSelector::from_name("worker-?.exe").unwrap();
        assert!(pattern.matches_name("WORKER-\u{1f9ea}.exe", &RejectBasename));
        assert!(!pattern.same_target(&exact, &RejectBasename));
    }

    #[test]
    fn shared_selector_verifies_path_and_basename_before_matching() {
        let target = ExecutableSelector::from_name("Worker-?.exe").unwrap();
        for path in [r"C:\Apps\Worker-A.exe", r"D:\Tools\Worker-A.exe"] {
            assert!(target.matches_observed_path(Path::new(path), "worker-a.exe", &TestIdentity));
        }
        assert!(!target.matches_observed_path(
            Path::new(r"C:\Apps\Worker-B.exe"),
            "worker-a.exe",
            &TestIdentity
        ));
        assert!(!target.matches_path(Path::new("Worker-A.exe"), &TestIdentity));
        let exact: ExecutableSelector = r"C:\Apps\Worker-A.exe".into();
        assert!(!exact.matches_path(Path::new(r"D:\Tools\Worker-A.exe"), &TestIdentity));
    }

    #[test]
    fn executable_name_patterns_match_the_entire_name_and_retry_stars() {
        let pattern = ExecutableNamePattern::try_from("\u{00c9}diteur*-?.exe".to_owned()).unwrap();
        for name in ["\u{00e9}diteur-\u{1f9ea}.EXE", "\u{00e9}diteur-a-b.EXE"] {
            assert!(pattern.matches(name, &TestIdentity), "{name}");
        }
        for name in [
            "\u{00e9}diteur-.exe",
            "\u{00e9}diteur-xy.exe",
            "\u{00e9}diteur-a.exe.old",
            "my-\u{00e9}diteur-a.exe",
        ] {
            assert!(!pattern.matches(name, &TestIdentity), "{name}");
        }
    }

    #[test]
    fn executable_name_patterns_match_ascii_and_unicode_in_the_same_rule() {
        let pattern = ExecutableNamePattern::try_from("worker-**?b.exe".to_owned()).unwrap();
        for name in [
            "WORKER-Ab.EXE",
            "worker-\u{1f9ea}b.exe",
            "worker-\u{1f9ea}xb.exe",
        ] {
            assert!(pattern.matches(name, &TestIdentity), "{name}");
        }
        for name in ["", "worker-b.exe", "worker-\u{1f9ea}xb.exe.old"] {
            assert!(!pattern.matches(name, &TestIdentity), "{name}");
        }
    }
}
