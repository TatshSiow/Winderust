use std::{borrow::Cow, path::Path};

/// Compare executable identities only after the selector's cheap checks pass.
pub(crate) trait ExecutableIdentity {
    /// None means comparison failed. A negative answer requires evidence of a mismatch.
    fn try_same_name(&self, left: &str, right: &str) -> Option<bool>;
    fn try_same_path(&self, left: &Path, right: &Path) -> Option<bool>;

    // Use these only when the caller needs a positive match.
    fn same_name(&self, left: &str, right: &str) -> bool {
        self.try_same_name(left, right) == Some(true)
    }

    fn same_path(&self, left: &Path, right: &Path) -> bool {
        self.try_same_path(left, right) == Some(true)
    }
}

pub(crate) fn path_has_executable_name(
    path: &Path,
    executable_name: &str,
    identity: &impl ExecutableIdentity,
) -> bool {
    path.is_absolute()
        && path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| identity.same_name(name, executable_name))
}

pub(crate) fn executable_basename_may_match(
    process_name: &str,
    basename: &str,
    identity: &impl ExecutableIdentity,
) -> bool {
    try_executable_basename_match(process_name, basename, identity) == Some(true)
}

pub(crate) fn try_executable_basename_match(
    process_name: &str,
    basename: &str,
    identity: &impl ExecutableIdentity,
) -> Option<bool> {
    identity.try_same_name(process_name.trim(), basename.trim())
}

pub(crate) fn normalize_path_slashes(path: &str) -> Cow<'_, str> {
    if path.contains('/') {
        Cow::Owned(path.replace('/', std::path::MAIN_SEPARATOR_STR))
    } else {
        Cow::Borrowed(path)
    }
}

pub(crate) fn executable_path_key(path: &Path) -> String {
    let path = path.to_string_lossy();
    normalize_path_slashes(path.trim()).into_owned()
}

pub(crate) const BUILT_IN_PROCESS_EXCLUSIONS: &[&str] = &[
    "appactions.exe",
    "applicationframehost.exe",
    "audiodg.exe",
    "backgroundtaskhost.exe",
    "conhost.exe",
    "crossdeviceresume.exe",
    "csrss.exe",
    "ctfmon.exe",
    "dllhost.exe",
    "dwm.exe",
    "explorer.exe",
    "fontdrvhost.exe",
    "lockapp.exe",
    "lsaiso.exe",
    "lsass.exe",
    "registry",
    "rtkauduservice64.exe",
    "runtimebroker.exe",
    "searchapp.exe",
    "searchhost.exe",
    "securityhealthservice.exe",
    "securityhealthsystray.exe",
    "services.exe",
    "shellexperiencehost.exe",
    "shellhost.exe",
    "sihost.exe",
    "smss.exe",
    "startmenuexperiencehost.exe",
    "svchost.exe",
    "system",
    "systemsettings.exe",
    "systemsettingsbroker.exe",
    "taskhostw.exe",
    "taskmgr.exe",
    "textinputhost.exe",
    "unsecapp.exe",
    "useroobebroker.exe",
    "wininit.exe",
    "winlogon.exe",
    "wmiprvse.exe",
    "wudfhost.exe",
];

pub(crate) fn is_builtin_process_excluded(process: &str) -> bool {
    builtin_process_name(process).is_some()
}

pub(crate) fn builtin_process_name(process: &str) -> Option<&'static str> {
    let name = Path::new(process)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(process)
        .trim();
    BUILT_IN_PROCESS_EXCLUSIONS
        .iter()
        .copied()
        .find(|builtin| builtin.eq_ignore_ascii_case(name))
}

pub(crate) fn is_process_guard_override_path(path: &Path) -> bool {
    path.is_absolute()
        && path
            .to_str()
            .and_then(builtin_process_name)
            .is_some_and(|name| name.ends_with(".exe"))
}

/// Model fixtures compare synthetic paths without consulting Windows or the filesystem.
#[cfg(test)]
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct TestIdentity;

#[cfg(test)]
impl ExecutableIdentity for TestIdentity {
    fn try_same_name(&self, left: &str, right: &str) -> Option<bool> {
        Some(left.to_lowercase() == right.to_lowercase())
    }

    fn try_same_path(&self, left: &Path, right: &Path) -> Option<bool> {
        Some(
            left.as_os_str() == right.as_os_str()
                || left
                    .to_str()
                    .zip(right.to_str())
                    .is_some_and(|(left, right)| {
                        normalize_path_slashes(left)
                            .eq_ignore_ascii_case(&normalize_path_slashes(right))
                    }),
        )
    }
}

/// Deterministic comparison evidence for tests of uncertain reads and subsequent recovery.
#[cfg(test)]
pub(crate) struct ComparisonFixture {
    pub(crate) name: Option<bool>,
    pub(crate) path: Option<bool>,
}

#[cfg(test)]
impl ExecutableIdentity for ComparisonFixture {
    fn try_same_name(&self, _: &str, _: &str) -> Option<bool> {
        self.name
    }

    fn try_same_path(&self, _: &Path, _: &Path) -> Option<bool> {
        self.path
    }
}
