use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString},
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    time::Instant,
};
#[cfg(test)]
use windows_sys::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_USER};

use crate::{
    cpu::ProcessCpuSample,
    platform::windows::{
        process::{image_path, ProcessImagePathError},
        token_user_sid, TokenUserStorage,
    },
    win_util::WinHandle,
};

use windows_sys::Win32::{
    Foundation::{
        GetLastError, ERROR_INSUFFICIENT_BUFFER, ERROR_NO_MORE_FILES, HANDLE, INVALID_HANDLE_VALUE,
        NTSTATUS,
    },
    Security::{
        IsWellKnownSid, LookupAccountSidW, WinLocalServiceSid, WinLocalSystemSid,
        WinNetworkServiceSid, PSID, SID_NAME_USE, TOKEN_QUERY,
    },
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
            TH32CS_SNAPPROCESS,
        },
        ProcessStatus::{K32EnumProcesses, K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX},
        RemoteDesktop::ProcessIdToSessionId,
        SystemInformation::GetSystemWindowsDirectoryW,
        Threading::{
            GetPriorityClass, GetProcessInformation, IsProcessCritical, OpenProcess,
            OpenProcessToken, ProcessPowerThrottling, ProcessProtectionLevelInfo,
            IDLE_PRIORITY_CLASS, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_STATE,
            PROCESS_PROTECTION_LEVEL_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION,
            PROCESS_SET_INFORMATION, PROCESS_SET_QUOTA, PROCESS_TERMINATE, PROTECTION_LEVEL_NONE,
        },
        WindowsProgramming::PUBLIC_OBJECT_BASIC_INFORMATION,
    },
};

mod basic_snapshot;

unsafe extern "system" {
    fn NtQueryObject(
        handle: HANDLE,
        object_information_class: i32,
        object_information: *mut core::ffi::c_void,
        object_information_length: u32,
        return_length: *mut u32,
    ) -> NTSTATUS;
}

const OBJECT_BASIC_INFORMATION_CLASS: i32 = 0;
const WINDOWS_DIRECTORY_INITIAL_BUFFER_LEN: usize = 260;

pub const BUILT_IN_PROCESS_EXCLUSIONS: &[&str] = &[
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

pub fn is_builtin_process_excluded(process: &str) -> bool {
    builtin_process_name(process).is_some()
}

pub(crate) fn builtin_process_name(process: &str) -> Option<&'static str> {
    let name = Path::new(process)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(process);
    BUILT_IN_PROCESS_EXCLUSIONS
        .iter()
        .copied()
        .find(|builtin| same_process_name(builtin, name))
}

pub(crate) fn is_process_guard_override_path(path: &Path) -> bool {
    path.is_absolute()
        && path
            .to_str()
            .and_then(builtin_process_name)
            .is_some_and(|name| name.ends_with(".exe"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessInfo {
    pub id: u32,
    pub creation_time: Option<u64>,
    pub parent_id: Option<u32>,
    pub session_id: Option<u32>,
    pub user_name: Option<Arc<str>>,
    pub is_service_account: Option<bool>,
    pub is_critical: Option<bool>,
    pub can_set_information: bool,
    pub name: String,
    pub image_path: Option<PathBuf>,
}

impl ProcessInfo {
    pub(crate) fn is_interactive_non_service(&self, service_ids: &BTreeSet<u32>) -> bool {
        self.session_id.is_some_and(|id| id != 0)
            && self.is_service_account == Some(false)
            && !service_ids.contains(&self.id)
    }

    fn from_entry(id: u32, parent_id: u32, name: String) -> Self {
        Self {
            id,
            creation_time: None,
            parent_id: (parent_id != 0).then_some(parent_id),
            session_id: None,
            user_name: None,
            is_service_account: None,
            is_critical: None,
            can_set_information: false,
            name,
            image_path: None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ProcessResourceSample {
    pub cpu: ProcessCpuSample,
    pub creation_time: u64,
    pub working_set_bytes: Option<u64>,
    pub private_commit_bytes: Option<u64>,
    pub efficiency_mode: Option<bool>,
}

#[derive(Clone, Copy)]
pub enum ProcessResourceSampling {
    CpuOnly,
    CpuAndMemory,
    WithEfficiencyMode,
}

impl ProcessResourceSampling {
    fn efficiency_mode(
        self,
        query_eco_qos: impl FnOnce() -> Option<bool>,
        query_priority_class: impl FnOnce() -> u32,
    ) -> Option<bool> {
        if !matches!(self, Self::WithEfficiencyMode) {
            return None;
        }
        if !query_eco_qos()? {
            return Some(false);
        }
        let priority_class = query_priority_class();
        (priority_class != 0).then_some(priority_class == IDLE_PRIORITY_CLASS)
    }
}

pub fn sample_process_resources<'a>(
    processes: impl IntoIterator<Item = &'a ProcessInfo>,
    sampling: ProcessResourceSampling,
) -> BTreeMap<u32, ProcessResourceSample> {
    processes
        .into_iter()
        .filter_map(|process| {
            let (handle, creation_time, cpu_time_100ns) = query_observed_process_times(process)?;
            let sample = sample_process_resource(&handle, creation_time, cpu_time_100ns, sampling);
            Some((process.id, sample))
        })
        .collect()
}

fn sample_process_resource(
    handle: &WinHandle,
    creation_time: u64,
    cpu_time_100ns: u64,
    sampling: ProcessResourceSampling,
) -> ProcessResourceSample {
    let sampled_at = Instant::now();
    let memory_size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    let mut memory = PROCESS_MEMORY_COUNTERS_EX {
        cb: memory_size,
        ..Default::default()
    };
    let memory_available = if matches!(sampling, ProcessResourceSampling::CpuOnly) {
        false
    } else {
        // SAFETY: handle is live and the extended counter buffer is writable for this size.
        unsafe {
            K32GetProcessMemoryInfo(
                handle.raw(),
                std::ptr::from_mut(&mut memory).cast(),
                memory_size,
            ) != 0
        }
    };

    let efficiency_mode = sampling.efficiency_mode(
        || {
            let mut power_throttling = PROCESS_POWER_THROTTLING_STATE {
                Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
                ..Default::default()
            };
            // SAFETY: handle is live and power_throttling is writable for the supplied structure size.
            (unsafe {
                GetProcessInformation(
                    handle.raw(),
                    ProcessPowerThrottling,
                    (&mut power_throttling as *mut PROCESS_POWER_THROTTLING_STATE).cast(),
                    std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
                )
            } != 0)
                .then_some(
                    power_throttling.ControlMask & PROCESS_POWER_THROTTLING_EXECUTION_SPEED != 0
                        && power_throttling.StateMask & PROCESS_POWER_THROTTLING_EXECUTION_SPEED
                            != 0,
                )
        },
        || {
            // SAFETY: handle is live and GetPriorityClass only reads process state.
            unsafe { GetPriorityClass(handle.raw()) }
        },
    );

    ProcessResourceSample {
        cpu: ProcessCpuSample {
            cpu_time_100ns,
            sampled_at,
        },
        creation_time,
        working_set_bytes: memory_available.then_some(memory.WorkingSetSize as u64),
        private_commit_bytes: memory_available.then_some(memory.PrivateUsage as u64),
        efficiency_mode,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessActionTarget {
    pub id: u32,
    pub name: String,
    pub executable_path: PathBuf,
    pub creation_time: u64,
    pub(crate) session_id: Option<u32>,
    pub(crate) is_service_account: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProcessActionAccess {
    SafetyOnly,
    SetInformation,
    TrimWorkingSet,
    Terminate,
    AssignToJob,
}

impl ProcessActionAccess {
    fn desired_access(self) -> u32 {
        match self {
            Self::SafetyOnly => 0,
            Self::SetInformation => PROCESS_SET_INFORMATION,
            Self::TrimWorkingSet => PROCESS_SET_QUOTA,
            Self::Terminate => PROCESS_TERMINATE,
            Self::AssignToJob => PROCESS_SET_QUOTA | PROCESS_TERMINATE,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProcessActionTargetError {
    #[error("Winderust cannot modify this process.")]
    ProtectedProcess,
    #[cfg(test)]
    #[error("Could not determine the current Windows session.")]
    CurrentSessionUnavailable,
    #[cfg(test)]
    #[error("Processes in another Windows session cannot be modified.")]
    DifferentSession,
    #[cfg(test)]
    #[error("The selected process instance has changed.")]
    ProcessChanged,
    #[cfg(test)]
    #[error("The selected process is no longer available (Win32 error {0}).")]
    ProcessUnavailable(u32),
    #[error("Could not identify the selected process instance.")]
    IdentityUnavailable,
}

#[cfg(test)]
pub fn capture_process_action_target(
    process_id: u32,
    expected_executable_path: &Path,
    allow_cross_session: bool,
) -> Result<ProcessActionTarget, ProcessActionTargetError> {
    capture_process_action_target_inner(
        process_id,
        expected_executable_path,
        allow_cross_session,
        true,
    )
}

#[cfg(test)]
fn capture_process_action_target_inner(
    process_id: u32,
    expected_executable_path: &Path,
    allow_cross_session: bool,
    enforce_acquisition_safety: bool,
) -> Result<ProcessActionTarget, ProcessActionTargetError> {
    let current_process_id = std::process::id();
    if process_id == 0 || process_id == current_process_id {
        return Err(ProcessActionTargetError::ProtectedProcess);
    }
    let session_id = process_session_id(process_id);
    if !allow_cross_session {
        let current_session_id = process_session_id(current_process_id)
            .ok_or(ProcessActionTargetError::CurrentSessionUnavailable)?;
        if session_id != Some(current_session_id) {
            return Err(ProcessActionTargetError::DifferentSession);
        }
    }
    if !expected_executable_path.is_absolute() {
        return Err(ProcessActionTargetError::IdentityUnavailable);
    }
    // SAFETY: process_id came from the current process snapshot and no inherited handle is
    // requested.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process_id) };
    if handle.is_null() {
        // SAFETY: GetLastError has no caller requirements and is read immediately after the
        // failing OpenProcess call on this thread.
        return Err(ProcessActionTargetError::ProcessUnavailable(unsafe {
            GetLastError()
        }));
    }
    let process = WinHandle::new(handle);
    if enforce_acquisition_safety && process_critical_from_handle(&process) != Some(false) {
        return Err(ProcessActionTargetError::ProtectedProcess);
    }
    let executable_path = process_image_path_from_handle(&process)
        .ok_or(ProcessActionTargetError::IdentityUnavailable)?;
    if !same_executable_path(&executable_path, expected_executable_path) {
        return Err(ProcessActionTargetError::ProcessChanged);
    }
    let name = executable_path
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .ok_or(ProcessActionTargetError::IdentityUnavailable)?
        .to_ascii_lowercase();
    let creation_time = process
        .process_creation_time()
        .ok_or(ProcessActionTargetError::IdentityUnavailable)?;
    let is_service_account = process_runs_as_service_account_from_handle(&process);
    Ok(ProcessActionTarget {
        id: process_id,
        name,
        executable_path,
        creation_time,
        session_id,
        is_service_account,
    })
}

pub fn process_tree_action_targets(
    captured_roots: &[ProcessActionTarget],
    processes: &[ProcessInfo],
) -> Result<Vec<ProcessActionTarget>, String> {
    if captured_roots.is_empty() {
        return Err("No process targets were available.".to_owned());
    }

    for captured_root in captured_roots {
        let current_root = processes
            .iter()
            .find(|process| process.id == captured_root.id)
            .ok_or_else(|| {
                "A selected process exited before its tree could be stopped.".to_owned()
            })?;
        let current_root = process_action_target_from_snapshot(current_root)?;
        if current_root.creation_time != captured_root.creation_time
            || !same_process_name(&current_root.name, &captured_root.name)
            || !same_executable_path(
                &current_root.executable_path,
                &captured_root.executable_path,
            )
        {
            return Err(
                "A selected process instance changed before its tree could be stopped.".to_owned(),
            );
        }
    }

    let root_ids = captured_roots
        .iter()
        .map(|target| target.id)
        .collect::<Vec<_>>();
    let process_ids = process_tree_ids_postorder(&root_ids, processes)?;

    let mut targets = Vec::with_capacity(process_ids.len());
    for process_id in process_ids {
        let process = processes
            .iter()
            .find(|process| process.id == process_id)
            .ok_or_else(|| "A process exited before its tree could be stopped.".to_owned())?;
        targets.push(process_action_target_from_snapshot(process)?);
    }
    Ok(targets)
}

fn process_action_target_from_snapshot(
    process: &ProcessInfo,
) -> Result<ProcessActionTarget, String> {
    let executable_path = process
        .image_path
        .clone()
        .ok_or_else(|| "A process could not be identified safely.".to_owned())?;
    if !executable_path.is_absolute() {
        return Err("A process could not be identified safely.".to_owned());
    }
    let creation_time = process
        .creation_time
        .ok_or_else(|| "A process instance could not be identified safely.".to_owned())?;
    let name = executable_path
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .ok_or_else(|| "A process could not be identified safely.".to_owned())?
        .to_ascii_lowercase();
    if !same_process_name(&name, &process.name) {
        return Err("A process instance changed before it could be stopped.".to_owned());
    }
    Ok(ProcessActionTarget {
        id: process.id,
        name,
        executable_path,
        creation_time,
        session_id: process.session_id,
        is_service_account: process.is_service_account,
    })
}

fn process_tree_ids_postorder(
    root_ids: &[u32],
    processes: &[ProcessInfo],
) -> Result<Vec<u32>, String> {
    let mut selected = BTreeSet::new();
    let mut ordered = Vec::new();
    let mut pending = root_ids
        .iter()
        .rev()
        .map(|process_id| (*process_id, false))
        .collect::<Vec<_>>();
    while let Some((process_id, expanded)) = pending.pop() {
        if expanded {
            ordered.push(process_id);
            continue;
        }
        if !selected.insert(process_id) {
            continue;
        }
        let parent_creation_time = processes
            .iter()
            .find(|process| process.id == process_id)
            .ok_or_else(|| "A process exited before its tree could be stopped.".to_owned())?
            .creation_time
            .ok_or_else(|| {
                "A process tree relationship could not be verified safely.".to_owned()
            })?;
        pending.push((process_id, true));
        for child in processes
            .iter()
            .filter(|process| process.parent_id == Some(process_id))
        {
            let child_creation_time = child.creation_time.ok_or_else(|| {
                "A process tree relationship could not be verified safely.".to_owned()
            })?;
            if child_creation_time >= parent_creation_time {
                pending.push((child.id, false));
            }
        }
    }
    Ok(ordered)
}

#[cfg(test)]
pub(crate) fn ensure_process_action_target_access(
    target: &ProcessActionTarget,
    access: ProcessActionAccess,
) -> Result<(), String> {
    let process = open_process_for_query(target.id)
        .ok_or_else(|| "The process is no longer accessible.".to_owned())?;
    ensure_process_action_target_safety_on_handle(target, &process, false)?;
    let desired_access = access.desired_access();
    if desired_access != 0 && !process_has_access(target.id, desired_access) {
        return Err("Windows denied process control access.".to_owned());
    }
    Ok(())
}

pub(crate) fn ensure_process_action_target_access_on_handle(
    target: &ProcessActionTarget,
    access: ProcessActionAccess,
    process: &WinHandle,
    guard_disabled: bool,
) -> Result<(), String> {
    if guard_disabled && !is_process_guard_override_path(&target.executable_path) {
        return Err("Process Guard requires an exact path to a listed executable.".to_owned());
    }
    ensure_process_action_target_safety_on_handle(target, process, guard_disabled)?;
    let desired_access = access.desired_access();
    if desired_access != 0 && process_handle_has_access(process, desired_access) != Some(true) {
        return Err("Windows denied process control access.".to_owned());
    }
    Ok(())
}

fn ensure_process_action_target_safety_on_handle(
    target: &ProcessActionTarget,
    process: &WinHandle,
    guard_disabled: bool,
) -> Result<(), String> {
    if is_builtin_process_excluded(&target.name) && !guard_disabled {
        return Err("Process Guard protects this process.".to_owned());
    }
    if process_critical_from_handle(process) != Some(false) {
        return Err("Critical or unverifiable processes cannot be modified.".to_owned());
    }
    if process_protection_from_handle(process) != Some(false) {
        return Err("Windows protected processes cannot be modified.".to_owned());
    }
    Ok(())
}

pub fn open_process_properties(executable_path: &Path) -> Result<(), String> {
    use windows_sys::Win32::{
        System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED},
        UI::Shell::{SHObjectProperties, SHOP_FILEPATH},
    };
    if !executable_path.is_absolute() || !executable_path.is_file() {
        return Err("The process executable path is unavailable.".to_owned());
    }
    let path = executable_path
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    // SAFETY: No reserved pointer is supplied; this background thread owns the COM apartment.
    let initialized = unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) };
    if initialized < 0 {
        return Err(format!(
            "Could not initialize Windows properties: {initialized:#x}."
        ));
    }
    // SAFETY: path is terminated UTF-16, no parent is required, and null selects the default page.
    let opened = unsafe {
        SHObjectProperties(
            std::ptr::null_mut(),
            SHOP_FILEPATH as u32,
            path.as_ptr(),
            std::ptr::null(),
        )
    };
    // SAFETY: Balance the successful COM initialization on this same thread.
    unsafe {
        CoUninitialize();
    }
    if opened == 0 {
        Err("Could not open the executable properties.".to_owned())
    } else {
        Ok(())
    }
}

pub fn open_process_location(executable_path: &Path) -> Result<(), String> {
    if !executable_path.is_absolute() {
        return Err("The process executable path is unavailable.".to_owned());
    }
    let mut argument = OsString::from("/select,");
    argument.push(executable_path);
    Command::new(windows_explorer_path()?)
        .arg(argument)
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("Could not open the process location: {error}."))
}

fn windows_explorer_path() -> Result<PathBuf, String> {
    system_windows_directory()
        .map(|directory| directory.join("explorer.exe"))
        .map_err(|error| format!("Could not locate Windows Explorer (Win32 error {error})."))
}

pub(crate) fn system_windows_directory() -> Result<PathBuf, u32> {
    let mut buffer = vec![0u16; WINDOWS_DIRECTORY_INITIAL_BUFFER_LEN];
    loop {
        // SAFETY: buffer is writable for its declared length and GetSystemWindowsDirectoryW
        // writes at most that many UTF-16 code units.
        let length =
            unsafe { GetSystemWindowsDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) };
        if length == 0 {
            // SAFETY: GetLastError reads thread-local state immediately after the failed call.
            return Err(unsafe { GetLastError() });
        }
        let length = length as usize;
        if length < buffer.len() {
            return Ok(PathBuf::from(OsString::from_wide(&buffer[..length])));
        }
        buffer.resize(length.saturating_add(1), 0);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessCandidateInstance {
    pub pid: u32,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessCandidateInfo {
    pub name: String,
    pub image_path: PathBuf,
    pub has_control_access: bool,
    pub has_suspendable_instance: bool,
    /// A Process Guard exception verified by its live or installed executable path.
    pub guard_override: bool,
    /// Verified live instances. Installed-only candidates can have none.
    pub running: Vec<ProcessCandidateInstance>,
}

pub fn list_process_candidates(
    allow_guard_path: impl Fn(&str) -> bool,
) -> Result<Vec<ProcessCandidateInfo>, String> {
    let current_pid = std::process::id();
    let mut candidates = BTreeMap::new();
    for mut process in list_process_entries()? {
        let Some(observation) = observe_process_metadata(&mut process) else {
            continue;
        };
        let has_control_access = has_candidate_access(&process);
        let can_observe_instance =
            can_observe_candidate_instance(&process, current_pid, observation.is_unprotected);
        let guard_path_allowed = !has_control_access && allow_guard_path(&process.name);
        if !has_control_access && !can_observe_instance && !guard_path_allowed {
            continue;
        }
        process.image_path = process_image_path_from_handle(&observation.handle);
        if has_control_access {
            process.is_service_account =
                process_runs_as_service_account_from_handle(&observation.handle);
        }
        insert_process_candidate(
            &mut candidates,
            process,
            can_observe_instance,
            guard_path_allowed,
        );
    }
    let guard_names = BUILT_IN_PROCESS_EXCLUSIONS
        .iter()
        .copied()
        .filter(|name| name.ends_with(".exe") && allow_guard_path(name))
        .collect::<Vec<_>>();
    if !guard_names.is_empty() {
        if let Ok(windows) = system_windows_directory() {
            let mut directories = vec![windows.join("System32"), windows.clone()];
            if let Ok(system_apps) = std::fs::read_dir(windows.join("SystemApps")) {
                directories.extend(system_apps.flatten().map(|entry| entry.path()));
            }
            for directory in directories {
                for name in &guard_names {
                    let image_path = directory.join(name);
                    if image_path.is_file() {
                        candidates
                            .entry(executable_grouping_key(&image_path).into_owned())
                            .and_modify(|candidate| candidate.guard_override = true)
                            .or_insert_with(|| ProcessCandidateInfo {
                                name: (*name).to_owned(),
                                image_path,
                                has_control_access: false,
                                has_suspendable_instance: false,
                                guard_override: true,
                                running: Vec::new(),
                            });
                    }
                }
            }
        }
    }
    Ok(candidates.into_values().collect())
}

fn has_candidate_access(process: &ProcessInfo) -> bool {
    process.is_critical == Some(false) && process.can_set_information
}

fn can_observe_candidate_instance(
    process: &ProcessInfo,
    current_pid: u32,
    is_unprotected: bool,
) -> bool {
    process.id != current_pid
        && process.creation_time.is_some()
        && process.is_critical == Some(false)
        && is_unprotected
}

fn insert_process_candidate(
    candidates: &mut BTreeMap<OsString, ProcessCandidateInfo>,
    process: ProcessInfo,
    can_observe_instance: bool,
    guard_path_allowed: bool,
) {
    let Some(image_path) = process.image_path.as_ref() else {
        return;
    };
    let has_control_access = has_candidate_access(&process);
    let guard_override = guard_path_allowed
        && process.creation_time.is_some()
        && is_process_guard_override_path(image_path)
        && image_path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| same_process_name(name, &process.name));
    let is_running = can_observe_instance && path_has_executable_name(image_path, &process.name);
    if !has_control_access && !guard_override && !is_running {
        return;
    }

    let has_suspendable_instance = has_control_access
        && process.session_id.is_some_and(|session_id| session_id != 0)
        && process.is_service_account == Some(false);
    let candidate = candidates
        .entry(executable_grouping_key(image_path).into_owned())
        .or_insert_with(|| ProcessCandidateInfo {
            name: process.name.clone(),
            image_path: image_path.clone(),
            has_control_access: false,
            has_suspendable_instance: false,
            guard_override: false,
            running: Vec::new(),
        });
    candidate.has_control_access |= has_control_access;
    candidate.has_suspendable_instance |= has_suspendable_instance;
    candidate.guard_override |= guard_override;
    if !is_running {
        return;
    }
    if let Err(index) = candidate
        .running
        .binary_search_by_key(&process.id, |entry| entry.pid)
    {
        candidate.running.insert(
            index,
            ProcessCandidateInstance {
                pid: process.id,
                name: process.name,
            },
        );
    }
}

fn list_processes_with(
    mut enrich: impl FnMut(&mut ProcessInfo, &WinHandle, Option<(u64, u64)>),
) -> Result<Vec<ProcessInfo>, String> {
    let mut processes = list_process_entries()?;
    for process in &mut processes {
        if let Some(observation) = observe_process_metadata(process) {
            enrich(process, &observation.handle, observation.times);
        }
    }
    Ok(processes)
}

struct ProcessObservation {
    handle: WinHandle,
    times: Option<(u64, u64)>,
    is_unprotected: bool,
}

fn observe_process_metadata(process: &mut ProcessInfo) -> Option<ProcessObservation> {
    let handle = open_process_for_query(process.id);
    process.session_id = process_session_id(process.id);
    let handle = handle?;
    process.is_critical = process_critical_from_handle(&handle);
    let is_unprotected = process_protection_from_handle(&handle) == Some(false);
    process.can_set_information =
        is_unprotected && process_has_access(process.id, PROCESS_SET_INFORMATION);
    let times = handle.process_times().ok();
    process.creation_time = times.map(|(creation, _)| creation);
    Some(ProcessObservation {
        handle,
        times,
        is_unprotected,
    })
}

pub(crate) fn observe_policy_process_metadata(process: &mut ProcessInfo, with_path: bool) {
    let observation = observe_process_metadata(process);
    if let Some(observation) = observation.filter(|_| with_path) {
        read_policy_process_path(process, &observation.handle);
    }
}

pub(crate) fn list_process_ancestry(root: u32) -> Result<Vec<ProcessInfo>, String> {
    let processes = match basic_snapshot::list_process_entries() {
        Some(processes) => processes,
        None => list_process_entries()?,
    };
    Ok(process_ancestry(processes, root))
}

fn process_ancestry(mut processes: Vec<ProcessInfo>, root: u32) -> Vec<ProcessInfo> {
    let mut links: Vec<_> = processes
        .iter()
        .filter_map(|process| process.parent_id.map(|parent| (parent, process.id)))
        .collect();
    links.sort_unstable();
    let mut pending = vec![root];
    let mut candidates = BTreeSet::new();
    while let Some(id) = pending.pop() {
        if candidates.insert(id) {
            let first = links.partition_point(|&(parent, _)| parent < id);
            pending.extend(
                links[first..]
                    .iter()
                    .take_while(|&&(parent, _)| parent == id)
                    .map(|&(_, child)| child),
            );
        }
    }
    processes.retain(|process| candidates.contains(&process.id));
    for process in &mut processes {
        process.creation_time =
            open_process_for_query(process.id).and_then(|handle| handle.process_creation_time());
    }
    processes
}

pub(crate) fn list_process_entries() -> Result<Vec<ProcessInfo>, String> {
    let snapshot = process_snapshot()?;
    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut processes = Vec::new();

    // SAFETY: snapshot is live and entry declares its size and remains writable.
    let mut has_entry = unsafe { Process32FirstW(snapshot.raw(), &mut entry) != 0 };
    while has_entry {
        if let Some(name) = process_name_from_entry(&entry) {
            processes.push(ProcessInfo::from_entry(
                entry.th32ProcessID,
                entry.th32ParentProcessID,
                name,
            ));
        }

        // SAFETY: snapshot remains live and entry remains writable for the next record.
        has_entry = unsafe { Process32NextW(snapshot.raw(), &mut entry) != 0 };
    }
    ensure_process_iteration_complete()?;

    Ok(processes)
}

pub fn list_processes_with_paths() -> Result<Vec<ProcessInfo>, String> {
    list_display_processes(None)
}

pub(crate) fn list_processes_with_resources(
) -> Result<(Vec<ProcessInfo>, BTreeMap<u32, ProcessResourceSample>), String> {
    let mut samples = BTreeMap::new();
    let processes = list_display_processes(Some(&mut samples))?;
    Ok((processes, samples))
}

fn list_display_processes(
    mut samples: Option<&mut BTreeMap<u32, ProcessResourceSample>>,
) -> Result<Vec<ProcessInfo>, String> {
    let mut account_names = BTreeMap::new();
    list_processes_with(|process, handle, times| {
        if let Some((samples, (creation_time, cpu_time_100ns))) = samples.as_deref_mut().zip(times)
        {
            let sample = sample_process_resource(
                handle,
                creation_time,
                cpu_time_100ns,
                ProcessResourceSampling::WithEfficiencyMode,
            );
            samples.insert(process.id, sample);
        }
        process.image_path = process_image_path_from_handle(handle);
        (process.user_name, process.is_service_account) =
            process_identity_from_handle(handle, &mut account_names);
    })
}

fn read_policy_process_path(process: &mut ProcessInfo, handle: &WinHandle) {
    // Policy scans need SID safety classification, not display names.
    process.image_path = process_image_path_from_handle(handle);
    process.user_name = None;
    process.is_service_account = process_runs_as_service_account_from_handle(handle);
}

pub(crate) fn enrich_policy_process_path(process: &mut ProcessInfo) {
    let Some(handle) = open_process_for_query(process.id) else {
        return;
    };
    process.creation_time = handle.process_creation_time();
    process.is_critical = process_critical_from_handle(&handle);
    read_policy_process_path(process, &handle);
}

pub fn list_process_ids(ids: &mut Vec<u32>) -> Result<(), String> {
    read_process_ids(ids, |ids, bytes| {
        let mut returned = 0;
        // SAFETY: ids is writable for bytes and returned receives the initialized byte count.
        if unsafe { K32EnumProcesses(ids.as_mut_ptr(), bytes, &mut returned) } == 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        Ok(returned)
    })
}

fn read_process_ids(
    ids: &mut Vec<u32>,
    mut read: impl FnMut(&mut [u32], u32) -> Result<u32, String>,
) -> Result<(), String> {
    const PID_BYTES: u32 = std::mem::size_of::<u32>() as u32;
    let mut bytes = u32::try_from(ids.capacity().max(512))
        .ok()
        .and_then(|slots| slots.checked_mul(PID_BYTES))
        .ok_or("The process ID list is too large.")?;
    loop {
        let slots = (bytes / PID_BYTES) as usize;
        ids.try_reserve_exact(slots - ids.len())
            .map_err(|error| error.to_string())?;
        ids.resize(slots, 0);
        let returned = read(ids, bytes)?;
        if returned > bytes || !returned.is_multiple_of(PID_BYTES) {
            return Err("Windows returned an invalid process ID count.".to_owned());
        }
        if returned < bytes {
            ids.truncate((returned / PID_BYTES) as usize);
            return Ok(());
        }
        // Windows reports a full buffer even when it did not fit the complete list.
        bytes = bytes
            .checked_mul(2)
            .ok_or("The process ID list is too large.")?;
    }
}

fn ensure_process_iteration_complete() -> Result<(), String> {
    // SAFETY: GetLastError takes no arguments and reads thread-local state immediately after
    // process enumeration.
    let error = unsafe { GetLastError() };
    if error == ERROR_NO_MORE_FILES {
        Ok(())
    } else {
        Err(std::io::Error::from_raw_os_error(error as i32).to_string())
    }
}

pub fn process_session_id(process_id: u32) -> Option<u32> {
    let mut session_id = 0;
    // SAFETY: session_id is writable and process_id is a value, not a borrowed handle.
    let ok = unsafe { ProcessIdToSessionId(process_id, &mut session_id) };
    (ok != 0).then_some(session_id)
}

pub fn is_foreground_process(
    process_id: u32,
    executable_path: &Path,
    foreground_process_id: Option<u32>,
    foreground_executable_path: Option<&Path>,
) -> bool {
    Some(process_id) == foreground_process_id
        || foreground_executable_path
            .is_some_and(|foreground| same_executable_path(foreground, executable_path))
}

#[derive(Debug, Default)]
pub struct ProtectedProcesses {
    process_ids: Arc<BTreeSet<u32>>,
    foreground_process_id: Option<u32>,
    executable_paths: Vec<PathBuf>,
}

impl ProtectedProcesses {
    pub fn capture(
        processes: &[ProcessInfo],
        protect_foreground_app: bool,
        foreground_process_id: Option<u32>,
        visible_window_process_ids: impl Into<Arc<BTreeSet<u32>>>,
    ) -> Self {
        let visible_window_process_ids = visible_window_process_ids.into();
        let foreground_process_id = foreground_process_id.filter(|_| protect_foreground_app);
        let executable_paths = processes
            .iter()
            .filter(|process| {
                visible_window_process_ids.contains(&process.id)
                    || foreground_process_id == Some(process.id)
            })
            .filter_map(verified_process_executable_path)
            .map(Cow::into_owned)
            .collect();
        Self {
            process_ids: visible_window_process_ids,
            foreground_process_id,
            executable_paths,
        }
    }

    pub fn contains(&self, process_id: u32, executable_path: &Path) -> bool {
        self.process_ids.contains(&process_id)
            || self.foreground_process_id == Some(process_id)
            || self
                .executable_paths
                .iter()
                .any(|protected_path| same_executable_path(protected_path, executable_path))
    }

    pub(crate) fn window_owner_ids(&self) -> &BTreeSet<u32> {
        &self.process_ids
    }

    /// A name match only permits a path lookup; it never establishes membership.
    pub(crate) fn may_contain(&self, process: &ProcessInfo) -> bool {
        self.process_ids.contains(&process.id)
            || self.foreground_process_id == Some(process.id)
            || process.image_path.is_some()
            || self.executable_paths.iter().any(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_none_or(|name| same_process_name(&process.name, name))
            })
    }
}

pub fn same_process_name(left: &str, right: &str) -> bool {
    left.trim().eq_ignore_ascii_case(right.trim())
}

pub fn executable_path_key(path: &Path) -> String {
    let path = path.to_string_lossy();
    normalize_path_slashes(path.trim()).into_owned()
}

pub(crate) fn executable_grouping_key(path: &Path) -> Cow<'_, OsStr> {
    match path.to_str().map(normalize_path_slashes) {
        Some(Cow::Owned(path)) => Cow::Owned(path.into()),
        _ => Cow::Borrowed(path.as_os_str()),
    }
}

pub(crate) fn normalize_path_slashes(path: &str) -> Cow<'_, str> {
    if path.contains('/') {
        Cow::Owned(path.replace('/', std::path::MAIN_SEPARATOR_STR))
    } else {
        Cow::Borrowed(path)
    }
}

pub(crate) fn power_profile_executable_path_key(path: &str) -> Cow<'_, str> {
    let normalized = normalize_path_slashes(path);
    // Preserve verbatim paths, including spellings that normalize to the verbatim prefix.
    if normalized.starts_with(r"\\?\") {
        Cow::Borrowed(path)
    } else {
        normalized
    }
}

// Native executable paths preserve literal filename whitespace.
pub fn same_executable_path(left: &Path, right: &Path) -> bool {
    if left.as_os_str() == right.as_os_str() {
        return true;
    }
    // A lossy display string cannot establish identity between different native paths.
    let Some((left_text, right_text)) = left.to_str().zip(right.to_str()) else {
        return false;
    };
    let left_key = normalize_path_slashes(left_text);
    let right_key = normalize_path_slashes(right_text);
    if left_key == right_key {
        return true;
    }
    let ascii_case_match = left_key.eq_ignore_ascii_case(&right_key);
    if !ascii_case_match && !unicode_case_match(&left_key, &right_key) {
        return false;
    }

    match (std::fs::canonicalize(left), std::fs::canonicalize(right)) {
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
    }
}

// Ordinal equality makes Unicode spellings candidates for full path verification.
pub(crate) fn unicode_case_match(left: &str, right: &str) -> bool {
    if left.is_ascii() && right.is_ascii() {
        return false;
    }
    let mut left_buffer = [0; 128];
    let mut right_buffer = [0; 128];
    let left = utf16_for_ordinal(left, &mut left_buffer);
    let right = utf16_for_ordinal(right, &mut right_buffer);
    crate::platform::windows::ordinal_equal(&left, &right).unwrap_or(false)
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

pub(crate) fn same_executable_name(left: &str, right: &str) -> bool {
    left.eq_ignore_ascii_case(right) || unicode_case_match(left, right)
}

pub(crate) fn path_has_executable_name(path: &Path, executable_name: &str) -> bool {
    path.is_absolute()
        && path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| same_executable_name(name, executable_name))
}

pub(crate) fn executable_basename_may_match(process_name: &str, basename: &str) -> bool {
    same_executable_name(process_name.trim(), basename.trim())
}

pub fn process_matches_executable_path(process: &ProcessInfo, executable_path: &str) -> bool {
    let executable_path = Path::new(executable_path);
    let Some(file_name) = executable_path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    if !executable_basename_may_match(&process.name, file_name) {
        return false;
    }

    verified_process_executable_path(process)
        .is_some_and(|actual_path| same_executable_path(&actual_path, executable_path))
}

pub fn process_executable_path(process: &ProcessInfo) -> Option<PathBuf> {
    verified_process_executable_path(process).map(Cow::into_owned)
}

pub fn process_failure_key(process_identity: &str) -> String {
    normalize_path_slashes(process_identity).into_owned()
}

pub fn process_count_label(count: usize) -> String {
    if count == 1 {
        "1 process".to_owned()
    } else {
        format!("{count} processes")
    }
}

fn process_name_from_entry(entry: &PROCESSENTRY32W) -> Option<String> {
    let len = entry
        .szExeFile
        .iter()
        .position(|code| *code == 0)
        .unwrap_or(entry.szExeFile.len());
    process_name_from_utf16(&entry.szExeFile[..len])
}

fn process_name_from_utf16(name: &[u16]) -> Option<String> {
    if name.is_empty() {
        return None;
    }

    let mut name = String::from_utf16_lossy(name);
    name.make_ascii_lowercase();
    (!is_system_process_name(&name)).then_some(name)
}

fn process_snapshot() -> Result<WinHandle, String> {
    // SAFETY: TH32CS_SNAPPROCESS ignores the process id argument and returns an owned handle.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        Err("Failed to read running process list.".to_owned())
    } else {
        Ok(WinHandle::new(snapshot))
    }
}

fn is_system_process_name(name: &str) -> bool {
    name.trim().eq_ignore_ascii_case("[system process]")
}

/// Resolves an absolute image path for one generation in the process catalog.
pub(crate) fn catalog_process_executable_path(
    processes: &[ProcessInfo],
    process_id: u32,
) -> Option<Cow<'_, Path>> {
    let process = processes.iter().find(|process| process.id == process_id)?;
    verified_process_executable_path(process)
}

pub(crate) fn verified_process_executable_path(process: &ProcessInfo) -> Option<Cow<'_, Path>> {
    process.creation_time?;
    process
        .image_path
        .as_deref()
        .map(Cow::Borrowed)
        .or_else(|| observed_process_executable_path(process).map(Cow::Owned))
        .filter(|path| path.is_absolute())
}

/// Reads the image only if the current handle still belongs to the observed process.
pub(crate) fn observed_process_executable_path(process: &ProcessInfo) -> Option<PathBuf> {
    let (handle, _, _) = query_observed_process_times(process)?;
    process_image_path_from_handle(&handle)
}

pub(crate) fn observed_process_executable_path_and_cpu(
    process: &ProcessInfo,
) -> Option<(PathBuf, (ProcessCpuSample, u64))> {
    let (handle, creation_time, cpu_time_100ns) = query_observed_process_times(process)?;
    let sample = ProcessCpuSample {
        cpu_time_100ns,
        sampled_at: Instant::now(),
    };
    let path = process_image_path_from_handle(&handle).filter(|path| path.is_absolute())?;
    Some((path, (sample, creation_time)))
}

fn query_observed_process_times(process: &ProcessInfo) -> Option<(WinHandle, u64, u64)> {
    let expected_creation = process.creation_time?;
    let handle = open_process_for_query(process.id)?;
    let (creation_time, cpu_time_100ns) = handle.process_times().ok()?;
    (creation_time == expected_creation).then_some((handle, creation_time, cpu_time_100ns))
}

pub(super) fn process_image_and_critical(process_id: u32) -> Option<(PathBuf, Option<bool>)> {
    let process = open_process_for_query(process_id)?;
    let path = process_image_path_from_handle(&process)?;
    Some((path, process_critical_from_handle(&process)))
}

fn open_process_for_query(process_id: u32) -> Option<WinHandle> {
    if process_id == 0 {
        return None;
    }

    // SAFETY: process_id came from a current snapshot and no inherited handle is requested.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process_id) };
    (!process.is_null()).then(|| WinHandle::new(process))
}

pub(crate) fn process_cpu_times(process_id: u32) -> Option<(u64, u64)> {
    open_process_for_query(process_id)?.process_times().ok()
}

fn process_has_access(process_id: u32, desired_access: u32) -> bool {
    // SAFETY: process_id came from a current snapshot and no inherited handle is requested.
    let process = unsafe { OpenProcess(desired_access, 0, process_id) };
    let process = (!process.is_null()).then(|| WinHandle::new(process));
    process
        .as_ref()
        .is_some_and(|process| process_handle_has_access(process, desired_access) == Some(true))
}

fn process_handle_has_access(process: &WinHandle, desired_access: u32) -> Option<bool> {
    let mut information = PUBLIC_OBJECT_BASIC_INFORMATION::default();
    // SAFETY: process is live and information is writable for its full declared size.
    let status = unsafe {
        NtQueryObject(
            process.raw(),
            OBJECT_BASIC_INFORMATION_CLASS,
            (&mut information as *mut PUBLIC_OBJECT_BASIC_INFORMATION).cast(),
            std::mem::size_of::<PUBLIC_OBJECT_BASIC_INFORMATION>() as u32,
            std::ptr::null_mut(),
        )
    };
    (status >= 0).then_some(information.GrantedAccess & desired_access == desired_access)
}

fn process_protection_from_handle(process: &WinHandle) -> Option<bool> {
    let mut protection = PROCESS_PROTECTION_LEVEL_INFORMATION::default();
    // SAFETY: process is live with query access and protection is writable for its full size.
    (unsafe {
        GetProcessInformation(
            process.raw(),
            ProcessProtectionLevelInfo,
            (&mut protection as *mut PROCESS_PROTECTION_LEVEL_INFORMATION).cast(),
            std::mem::size_of::<PROCESS_PROTECTION_LEVEL_INFORMATION>() as u32,
        )
    } != 0)
        .then_some(protection.ProtectionLevel != PROTECTION_LEVEL_NONE)
}

fn process_critical_from_handle(process: &WinHandle) -> Option<bool> {
    let mut critical = 0;
    // SAFETY: process is live with query access and critical is writable for the BOOL result.
    (unsafe { IsProcessCritical(process.raw(), &mut critical) } != 0).then_some(critical != 0)
}

fn process_identity_from_handle(
    process: &WinHandle,
    account_names: &mut BTreeMap<Vec<u8>, Arc<str>>,
) -> (Option<Arc<str>>, Option<bool>) {
    let mut storage = TokenUserStorage::default();
    let Some(sid) = process_token_user_sid(process, &mut storage) else {
        return (None, None);
    };
    let native_sid = sid.as_ptr().cast_mut().cast();
    let name = cached_account_name(account_names, sid, || {
        process_user_name_from_sid(native_sid)
    });
    (name, Some(sid_is_service_account(native_sid)))
}

fn cached_account_name(
    account_names: &mut BTreeMap<Vec<u8>, Arc<str>>,
    sid: &[u8],
    lookup: impl FnOnce() -> Option<String>,
) -> Option<Arc<str>> {
    if let Some(name) = account_names.get(sid) {
        return Some(Arc::clone(name));
    }
    let name: Arc<str> = lookup()?.into();
    account_names.insert(sid.to_vec(), Arc::clone(&name));
    Some(name)
}

fn process_user_name_from_sid(sid: PSID) -> Option<String> {
    let mut name_len = 0;
    let mut domain_len = 0;
    let mut sid_use: SID_NAME_USE = 0;
    // SAFETY: the SID comes from the live TokenUser buffer; null outputs request required lengths.
    let first_result = unsafe {
        LookupAccountSidW(
            std::ptr::null(),
            sid,
            std::ptr::null_mut(),
            &mut name_len,
            std::ptr::null_mut(),
            &mut domain_len,
            &mut sid_use,
        )
    };
    // SAFETY: GetLastError reads thread-local state immediately after LookupAccountSidW.
    let first_error = unsafe { GetLastError() };
    if first_result != 0 || name_len == 0 || first_error != ERROR_INSUFFICIENT_BUFFER {
        return None;
    }

    let mut name = vec![0u16; name_len as usize];
    let mut domain = vec![0u16; domain_len as usize];
    // SAFETY: the SID remains valid; both UTF-16 buffers are writable for their declared lengths.
    if unsafe {
        LookupAccountSidW(
            std::ptr::null(),
            sid,
            name.as_mut_ptr(),
            &mut name_len,
            domain.as_mut_ptr(),
            &mut domain_len,
            &mut sid_use,
        )
    } == 0
    {
        return None;
    }

    let name_len = name
        .iter()
        .position(|character| *character == 0)
        .unwrap_or(name.len());
    (name_len != 0).then(|| String::from_utf16_lossy(&name[..name_len]))
}

pub(crate) fn process_runs_as_service_account_from_handle(process: &WinHandle) -> Option<bool> {
    let mut storage = TokenUserStorage::default();
    let sid = process_token_user_sid(process, &mut storage)?;
    Some(sid_is_service_account(sid.as_ptr().cast_mut().cast()))
}

fn sid_is_service_account(sid: PSID) -> bool {
    [WinLocalSystemSid, WinLocalServiceSid, WinNetworkServiceSid]
        .into_iter()
        .any(|sid_type| {
            // SAFETY: callers provide a valid SID and sid_type is a documented
            // WELL_KNOWN_SID_TYPE value.
            unsafe { IsWellKnownSid(sid, sid_type) != 0 }
        })
}

fn process_token_user_sid<'a>(
    process: &WinHandle,
    storage: &'a mut TokenUserStorage,
) -> Option<&'a [u8]> {
    let mut token = std::ptr::null_mut();
    // SAFETY: process is live, token is writable, and the requested token access is query-only.
    if unsafe { OpenProcessToken(process.raw(), TOKEN_QUERY, &mut token) } == 0 {
        return None;
    }
    let token = WinHandle::new(token);
    token_user_sid(&token, storage).ok()
}

fn process_image_path_from_handle(process: &WinHandle) -> Option<PathBuf> {
    query_process_image_path(process).ok()
}

pub(crate) fn query_process_image_path(process: &WinHandle) -> Result<PathBuf, u32> {
    image_path(process)
        .map(PathBuf::from)
        .map_err(ProcessImagePathError::code)
}

#[cfg(test)]
mod tests {
    #[test]
    fn usage_sampling_skips_efficiency_queries() {
        for mode in [
            ProcessResourceSampling::CpuOnly,
            ProcessResourceSampling::CpuAndMemory,
        ] {
            let efficiency = mode.efficiency_mode(
                || panic!("usage-only sampling must not query EcoQoS"),
                || panic!("usage-only sampling must not query priority"),
            );
            assert_eq!(efficiency, None);
        }
    }

    #[test]
    fn efficiency_sampling_queries_priority_only_when_eco_qos_is_enabled() {
        use std::cell::Cell;
        use windows_sys::Win32::System::Threading::NORMAL_PRIORITY_CLASS;

        for (eco_qos, priority_class, expected, expected_priority_queries) in [
            (None, 0, None, 0),
            (Some(false), 0, Some(false), 0),
            (Some(false), IDLE_PRIORITY_CLASS, Some(false), 0),
            (Some(true), 0, None, 1),
            (Some(true), IDLE_PRIORITY_CLASS, Some(true), 1),
            (Some(true), NORMAL_PRIORITY_CLASS, Some(false), 1),
        ] {
            let eco_queries = Cell::new(0);
            let priority_queries = Cell::new(0);
            let efficiency = ProcessResourceSampling::WithEfficiencyMode.efficiency_mode(
                || {
                    eco_queries.set(eco_queries.get() + 1);
                    eco_qos
                },
                || {
                    priority_queries.set(priority_queries.get() + 1);
                    priority_class
                },
            );
            assert_eq!(efficiency, expected);
            assert_eq!(eco_queries.get(), 1);
            assert_eq!(priority_queries.get(), expected_priority_queries);
        }
    }

    #[test]
    fn resource_sampling_keeps_identity_and_cpu_and_reads_selected_counters() {
        let process_id = std::process::id();
        let mut process = ProcessInfo::from_entry(process_id, 0, String::from("current.exe"));
        observe_process_metadata(&mut process)
            .expect("current-process metadata should be readable");
        let sample = |sampling| {
            sample_process_resources(std::slice::from_ref(&process), sampling)[&process_id]
        };
        let cpu = sample(ProcessResourceSampling::CpuOnly);
        let usage = sample(ProcessResourceSampling::CpuAndMemory);
        let (processes, full) =
            list_processes_with_resources().expect("process snapshot is available");
        let full = full[&process_id];
        let catalog = processes
            .iter()
            .find(|entry| entry.id == process_id)
            .unwrap();

        assert_eq!(catalog.creation_time, Some(full.creation_time));
        assert_eq!(cpu.creation_time, usage.creation_time);
        assert_eq!(usage.creation_time, full.creation_time);
        assert_eq!(cpu.working_set_bytes, None);
        assert_eq!(cpu.private_commit_bytes, None);
        assert_eq!(cpu.efficiency_mode, None);
        assert!(usage.working_set_bytes.is_some() && usage.private_commit_bytes.is_some());
        assert!(full.working_set_bytes.is_some() && full.private_commit_bytes.is_some());
        assert_eq!(usage.efficiency_mode, None);
        assert!(usage.cpu.cpu_time_100ns >= cpu.cpu.cpu_time_100ns);
        assert!(usage.cpu.sampled_at >= cpu.cpu.sampled_at);
        assert!(full.cpu.cpu_time_100ns >= usage.cpu.cpu_time_100ns);
        assert!(full.cpu.sampled_at >= usage.cpu.sampled_at);
    }

    #[test]
    fn executable_properties_rejects_unavailable_paths() {
        assert!(super::open_process_properties(std::path::Path::new("")).is_err());
        assert!(super::open_process_properties(std::path::Path::new("relative.exe")).is_err());
    }

    use super::*;

    #[test]
    fn shared_process_exclusions_preserve_the_previous_lists() {
        for process in [
            "lsass.exe",
            r"C:\Windows\System32\SearchHost.exe",
            r"C:/WINDOWS/System32/RtkAudUService64.exe",
            r"\\server\share\RuntimeBroker.exe",
        ] {
            assert!(is_builtin_process_excluded(process), "{process}");
        }
        assert!(!is_builtin_process_excluded("RuntimeBroker.exe.backup"));
        assert!(!is_builtin_process_excluded("worker.exe"));
    }

    #[test]
    fn process_guard_requires_an_absolute_listed_executable_path() {
        assert!(is_process_guard_override_path(Path::new(
            r"C:\Windows\System32\AUDIODG.EXE"
        )));
        assert!(is_process_guard_override_path(Path::new(
            r"C:\Windows\SystemApps\SearchHost.exe"
        )));
        assert!(!is_process_guard_override_path(Path::new(
            r"C:\Apps\editor.exe"
        )));
        assert!(!is_process_guard_override_path(Path::new(
            r"C:\Windows\Registry"
        )));
        assert!(!is_process_guard_override_path(Path::new("audiodg.exe")));
    }

    #[test]
    fn process_name_from_entry_ignores_system_process() {
        let entry = process_entry("[System Process]");

        assert_eq!(process_name_from_entry(&entry), None);
    }

    #[test]
    fn process_name_from_entry_keeps_normal_processes_lowercase() {
        for (name, expected) in [
            ("Explorer.EXE", "explorer.exe"),
            ("ÉDITEUR.EXE", "Éditeur.exe"),
        ] {
            assert_eq!(
                process_name_from_entry(&process_entry(name)).as_deref(),
                Some(expected)
            );
        }
    }

    #[test]
    fn process_action_target_errors_keep_typed_failures_and_win32_codes() {
        assert_eq!(
            ProcessActionTargetError::ProcessChanged.to_string(),
            "The selected process instance has changed."
        );
        assert_eq!(
            ProcessActionTargetError::ProcessUnavailable(5).to_string(),
            "The selected process is no longer available (Win32 error 5)."
        );
    }

    #[test]
    fn process_tree_postorder_covers_multiple_roots_once_and_children_first() {
        let process = |id, parent_id| ProcessInfo {
            id,
            creation_time: Some(u64::from(id)),
            parent_id,
            session_id: None,
            user_name: None,
            is_service_account: None,
            is_critical: Some(false),
            can_set_information: true,
            name: format!("process-{id}.exe"),
            image_path: Some(PathBuf::from(format!(r"C:\Apps\process-{id}.exe"))),
        };
        let processes = [
            process(10, None),
            process(11, Some(10)),
            process(20, None),
            process(21, Some(20)),
        ];
        let captured_roots = [10, 11, 20]
            .into_iter()
            .map(|process_id| {
                process_action_target_from_snapshot(
                    processes
                        .iter()
                        .find(|process| process.id == process_id)
                        .unwrap(),
                )
                .unwrap()
            })
            .collect::<Vec<_>>();

        assert_eq!(
            process_tree_ids_postorder(&[10, 11, 20], &processes).unwrap(),
            vec![11, 10, 21, 20]
        );
        let targets = process_tree_action_targets(&captured_roots, &processes).unwrap();
        assert_eq!(
            targets.iter().map(|target| target.id).collect::<Vec<_>>(),
            vec![11, 10, 21, 20]
        );
        assert_eq!(targets[0].creation_time, 11);
    }

    #[test]
    fn process_tree_rejects_a_reused_root_instance() {
        let process = |creation_time, path: &str| ProcessInfo {
            id: 10,
            creation_time: Some(creation_time),
            parent_id: None,
            session_id: Some(1),
            user_name: None,
            is_service_account: Some(false),
            is_critical: Some(false),
            can_set_information: true,
            name: Path::new(path)
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            image_path: Some(PathBuf::from(path)),
        };
        let captured =
            process_action_target_from_snapshot(&process(100, r"C:\Apps\original.exe")).unwrap();
        let current = [process(200, r"C:\Apps\replacement.exe")];

        let error = process_tree_action_targets(&[captured], &current).unwrap_err();

        assert!(error.contains("selected process instance changed"));
    }

    #[test]
    fn process_tree_excludes_children_older_than_a_reused_parent_pid() {
        let process = |id, parent_id, creation_time| ProcessInfo {
            id,
            creation_time: Some(creation_time),
            parent_id,
            session_id: None,
            user_name: None,
            is_service_account: None,
            is_critical: Some(false),
            can_set_information: true,
            name: format!("process-{id}.exe"),
            image_path: Some(PathBuf::from(format!(r"C:\Apps\process-{id}.exe"))),
        };
        let processes = [
            process(10, None, 100),
            process(11, Some(10), 50),
            process(12, Some(10), 100),
        ];
        let captured_root = process_action_target_from_snapshot(&processes[0]).unwrap();

        assert_eq!(
            process_tree_ids_postorder(&[10], &processes).unwrap(),
            vec![12, 10]
        );
        assert_eq!(
            process_tree_action_targets(&[captured_root], &processes)
                .unwrap()
                .into_iter()
                .map(|target| target.id)
                .collect::<Vec<_>>(),
            vec![12, 10]
        );
    }

    #[test]
    fn protected_processes_match_foreground_and_visible_apps_by_pid_or_path() {
        let process = |id, path: &str| ProcessInfo {
            id,
            creation_time: Some(u64::from(id)),
            parent_id: None,
            session_id: None,
            user_name: None,
            is_service_account: None,
            is_critical: Some(false),
            can_set_information: true,
            name: "app.exe".to_owned(),
            image_path: Some(PathBuf::from(path)),
        };
        let processes = [
            process(42, r"C:\Apps\Foreground\app.exe"),
            process(77, r"C:\Apps\Visible\app.exe"),
        ];
        let protected =
            ProtectedProcesses::capture(&processes, true, Some(42), BTreeSet::from([77]));

        assert!(protected.contains(42, Path::new(r"C:\Apps\helper.exe")));
        assert!(protected.contains(77, Path::new(r"C:\Apps\helper.exe")));
        assert!(protected.contains(99, Path::new(r"c:\apps\visible\APP.EXE")));
        assert!(!protected.contains(99, Path::new(r"D:\Other\app.exe")));

        let mut candidate = process(99, r"D:\Other\app.exe");
        candidate.image_path = None;
        assert!(protected.may_contain(&candidate));
        candidate.name = "unrelated.exe".to_owned();
        assert!(!protected.may_contain(&candidate));
        candidate.id = 77;
        assert!(protected.may_contain(&candidate));
        candidate.id = 99;
        candidate.image_path = Some(PathBuf::from(r"C:\Apps\Visible\app.exe"));
        assert!(protected.may_contain(&candidate));

        let unprotected = ProtectedProcesses::capture(&processes, false, Some(42), BTreeSet::new());
        assert!(!unprotected.contains(42, Path::new(r"C:\Apps\Foreground\app.exe")));
    }

    #[test]
    fn path_enrichment_keeps_safety_metadata_and_limits_account_names_to_ui() {
        let process_id = std::process::id();
        let mut current = list_processes_with_paths()
            .expect("process snapshot is available")
            .into_iter()
            .find(|process| process.id == process_id)
            .expect("current process is present in its own snapshot");
        assert!(current
            .user_name
            .as_ref()
            .is_some_and(|name| !name.is_empty()));
        assert!(current.creation_time.is_some());
        assert!(current.image_path.is_some());
        assert!(current.is_service_account.is_some());
        assert!(current.is_critical.is_some());

        let mut expected = current.clone();
        expected.user_name = None;
        enrich_policy_process_path(&mut current);
        assert!(
            current.user_name.is_none(),
            "runtime enrichment must omit account names"
        );
        assert_eq!(current, expected);

        let mut fresh = list_process_entries()
            .expect("process snapshot is available")
            .into_iter()
            .find(|process| process.id == process_id)
            .expect("current process is present in its own snapshot");
        observe_policy_process_metadata(&mut fresh, true);
        assert_eq!(fresh, expected);
    }

    #[test]
    fn stack_token_user_query_matches_the_size_probed_current_process_sid() {
        let process = open_process_for_query(std::process::id()).expect("query current process");
        let mut storage = TokenUserStorage::default();
        let observed =
            process_token_user_sid(&process, &mut storage).expect("read stack token SID");

        let mut token = std::ptr::null_mut();
        // SAFETY: process is live, the output is writable, and token access is query-only.
        let opened = unsafe { OpenProcessToken(process.raw(), TOKEN_QUERY, &mut token) };
        assert_ne!(opened, 0);
        let token = WinHandle::new(token);
        let mut bytes = 0;
        // SAFETY: a null output and zero capacity request the required TokenUser size.
        let result = unsafe {
            GetTokenInformation(token.raw(), TokenUser, std::ptr::null_mut(), 0, &mut bytes)
        };
        // SAFETY: GetLastError reads the size probe's thread-local error.
        let error = unsafe { GetLastError() };
        assert_eq!(result, 0);
        assert_eq!(error, ERROR_INSUFFICIENT_BUFFER);
        assert!(bytes as usize >= size_of::<TOKEN_USER>());
        let mut reference = vec![0usize; (bytes as usize).div_ceil(size_of::<usize>())];
        // SAFETY: reference is aligned and has the requested writable capacity.
        let result = unsafe {
            GetTokenInformation(
                token.raw(),
                TokenUser,
                reference.as_mut_ptr().cast(),
                bytes,
                &mut bytes,
            )
        };
        assert_ne!(result, 0);
        assert!(bytes as usize <= size_of_val(reference.as_slice()));
        // SAFETY: the successful size-probed response contains the aligned TOKEN_USER header.
        let reference_sid = unsafe { (*reference.as_ptr().cast::<TOKEN_USER>()).User.Sid };
        // SAFETY: reference retains the initialized storage and bytes is within its capacity.
        let reference =
            unsafe { std::slice::from_raw_parts(reference.as_ptr().cast::<u8>(), bytes as usize) };
        assert_eq!(
            observed,
            crate::platform::windows::sid_bytes(reference_sid, reference).unwrap()
        );
        assert_eq!(
            process_runs_as_service_account_from_handle(&process),
            Some(sid_is_service_account(reference_sid))
        );
    }

    #[test]
    fn account_name_cache_reuses_successes_by_sid_and_retries_failures() {
        let mut names = BTreeMap::new();
        assert_eq!(cached_account_name(&mut names, &[1], || None), None);
        let first = cached_account_name(&mut names, &[1], || Some("Alice".to_owned()))
            .expect("name after retry");
        let same_sid = cached_account_name(&mut names, &[1], || panic!("SID is already cached"))
            .expect("name already cached");
        let other_sid = cached_account_name(&mut names, &[2], || Some("Bob".to_owned()))
            .expect("name for the second SID");
        assert!(Arc::ptr_eq(&first, &same_sid));
        assert_eq!(&*first, "Alice");
        assert_eq!(&*other_sid, "Bob");
        assert_eq!(names.len(), 2);
    }

    #[test]
    fn account_names_are_independent_for_new_process_generations() {
        let mut names = BTreeMap::new();
        let mut previous = ProcessInfo::from_entry(42, 0, "example.exe".into());
        previous.creation_time = Some(100);
        previous.user_name = cached_account_name(&mut names, &[1], || Some("Alice".to_owned()));

        let mut names = BTreeMap::new();
        let mut replacement = ProcessInfo::from_entry(42, 0, "example.exe".into());
        replacement.creation_time = Some(101);
        replacement.user_name = cached_account_name(&mut names, &[2], || Some("Bob".to_owned()));
        let after_rename = cached_account_name(&mut names, &[1], || Some("Alice2".to_owned()));

        assert_eq!(previous.id, replacement.id);
        assert_ne!(previous.creation_time, replacement.creation_time);
        assert_eq!(previous.user_name.as_deref(), Some("Alice"));
        assert_eq!(replacement.user_name.as_deref(), Some("Bob"));
        assert_eq!(after_rename.as_deref(), Some("Alice2"));
    }

    #[test]
    fn process_id_capture_retries_then_reuses_the_grown_buffer() {
        let mut ids = Vec::new();
        let mut attempts = 0;
        read_process_ids(&mut ids, |ids, bytes| {
            attempts += 1;
            if attempts == 1 {
                assert_eq!(ids.len(), 512);
                ids[0] = 123;
                return Ok(bytes);
            }
            assert_eq!(ids.len(), 1024);
            ids[..3].copy_from_slice(&[0, 20, 40]);
            Ok(12)
        })
        .expect("the second scan fits");
        assert_eq!(attempts, 2);
        assert_eq!(ids, [0, 20, 40]);

        let buffer = ids.as_ptr();
        read_process_ids(&mut ids, |ids, _| {
            attempts += 1;
            assert_eq!(ids.len(), 1024);
            assert_eq!(ids.as_ptr(), buffer);
            ids[0] = 50;
            Ok(4)
        })
        .expect("the reused buffer fits");
        assert_eq!(attempts, 3);
        assert_eq!(ids, [50]);
    }

    #[test]
    fn process_id_capture_rejects_failed_or_malformed_results() {
        let mut ids = Vec::new();
        let mut attempts = 0;
        let result = read_process_ids(&mut ids, |_, bytes| {
            attempts += 1;
            if attempts == 1 {
                Ok(bytes)
            } else {
                Err("read failed".to_owned())
            }
        });
        assert_eq!(result, Err("read failed".to_owned()));
        for offset in [-1, 4] {
            assert!(
                read_process_ids(&mut ids, |_, bytes| Ok(bytes.saturating_add_signed(offset)))
                    .is_err()
            );
        }
    }

    #[test]
    fn process_id_capture_reads_the_current_process_from_windows() {
        let mut ids = Vec::new();
        list_process_ids(&mut ids).expect("the Windows process ID scan succeeds");
        assert!(ids.contains(&std::process::id()));
    }

    #[test]
    fn basic_snapshot_matches_toolhelp_for_current_process() {
        let id = std::process::id();
        let Some(entries) = basic_snapshot::list_process_entries() else {
            return;
        };
        let basic = process_ancestry(entries, id);
        let toolhelp = process_ancestry(list_process_entries().unwrap(), id);
        let root = |rows: Vec<ProcessInfo>| rows.into_iter().find(|row| row.id == id).unwrap();
        assert_eq!(root(basic), root(toolhelp));
    }

    #[test]
    fn process_snapshot_captures_the_current_process_creation_time() {
        let process_id = std::process::id();
        let processes = list_processes_with(|_, _, _| {}).expect("process snapshot is available");
        let current = processes
            .iter()
            .find(|process| process.id == process_id)
            .expect("current process is present in its own snapshot");

        assert!(current.creation_time.is_some());
    }

    #[test]
    fn observed_image_and_visible_siblings_require_the_captured_generation() {
        let id = std::process::id();
        let handle = open_process_for_query(id).expect("current process should be queryable");
        let (creation_time, initial_cpu_time) = handle
            .process_times()
            .expect("current process times should be readable");
        let path =
            query_process_image_path(&handle).expect("current image path should be readable");
        assert_eq!(
            std::fs::canonicalize(&path).unwrap(),
            std::fs::canonicalize(std::env::current_exe().unwrap()).unwrap()
        );
        let path_text = path.to_str().expect("current image path should be Unicode");
        let mut observed = ProcessInfo {
            id,
            creation_time: Some(creation_time),
            parent_id: None,
            session_id: None,
            user_name: None,
            is_service_account: None,
            is_critical: None,
            can_set_information: false,
            name: path.file_name().unwrap().to_string_lossy().into_owned(),
            image_path: Some(PathBuf::from("cached.exe")),
        };

        assert_eq!(
            observed_process_executable_path(&observed),
            Some(path.clone())
        );
        assert_eq!(process_executable_path(&observed), None);

        let sibling_id = id ^ 1;
        let capture = |process: &ProcessInfo| {
            ProtectedProcesses::capture(
                std::slice::from_ref(process),
                false,
                None,
                BTreeSet::from([id]),
            )
        };
        observed.image_path = None;
        let (sample_path, (sample, sample_creation_time)) =
            observed_process_executable_path_and_cpu(&observed)
                .expect("current process image and CPU time should be readable");
        assert_eq!(sample_path, path);
        assert_eq!(sample_creation_time, creation_time);
        assert!(sample.cpu_time_100ns >= initial_cpu_time);
        assert!(sample.cpu_time_100ns <= handle.process_times().unwrap().1);
        assert_eq!(
            process_executable_path(&observed).as_deref(),
            Some(path.as_path())
        );
        assert!(process_matches_executable_path(&observed, path_text));
        assert!(capture(&observed).contains(sibling_id, &path));

        observed.creation_time = Some(creation_time ^ 1);
        assert_eq!(observed_process_executable_path(&observed), None);
        assert_eq!(observed_process_executable_path_and_cpu(&observed), None);
        assert_eq!(process_executable_path(&observed), None);
        assert!(!process_matches_executable_path(&observed, path_text));
        let stale = capture(&observed);
        assert!(stale.contains(id, &path));
        assert!(!stale.contains(sibling_id, &path));

        observed.creation_time = None;
        assert_eq!(observed_process_executable_path(&observed), None);
        assert_eq!(observed_process_executable_path_and_cpu(&observed), None);
        assert_eq!(process_executable_path(&observed), None);
        assert!(!process_matches_executable_path(&observed, path_text));
        let cached_path = PathBuf::from(r"C:\Apps\cached.exe");
        observed.image_path = Some(cached_path.clone());
        assert_eq!(process_executable_path(&observed), None);
        assert!(!capture(&observed).contains(sibling_id, &cached_path));

        observed.creation_time = Some(creation_time);
        assert!(capture(&observed).contains(sibling_id, &cached_path));
    }

    #[test]
    fn service_account_sids_are_identified() {
        use windows_sys::Win32::Security::{
            CreateWellKnownSid, WinBuiltinUsersSid, SECURITY_MAX_SID_SIZE,
        };

        let make_sid = |sid_type| {
            let mut sid = vec![
                0usize;
                (SECURITY_MAX_SID_SIZE as usize)
                    .div_ceil(std::mem::size_of::<usize>())
            ];
            let mut sid_len = SECURITY_MAX_SID_SIZE;
            assert_ne!(
                // SAFETY: sid is writable for sid_len bytes, the domain SID is optional, and
                // sid_type is a documented WELL_KNOWN_SID_TYPE value.
                unsafe {
                    CreateWellKnownSid(
                        sid_type,
                        std::ptr::null_mut(),
                        sid.as_mut_ptr().cast(),
                        &mut sid_len,
                    )
                },
                0
            );
            sid
        };

        for sid_type in [WinLocalSystemSid, WinLocalServiceSid, WinNetworkServiceSid] {
            let mut sid = make_sid(sid_type);
            assert!(sid_is_service_account(sid.as_mut_ptr().cast()));
        }
        let mut users_sid = make_sid(WinBuiltinUsersSid);
        assert!(!sid_is_service_account(users_sid.as_mut_ptr().cast()));
    }

    #[test]
    fn process_action_targets_use_operation_specific_access() {
        assert_eq!(ProcessActionAccess::SafetyOnly.desired_access(), 0);
        assert_eq!(
            ProcessActionAccess::SetInformation.desired_access(),
            PROCESS_SET_INFORMATION
        );
        assert_eq!(
            ProcessActionAccess::TrimWorkingSet.desired_access(),
            PROCESS_SET_QUOTA
        );
        assert_eq!(
            ProcessActionAccess::Terminate.desired_access(),
            PROCESS_TERMINATE
        );
        assert_eq!(
            ProcessActionAccess::AssignToJob.desired_access(),
            PROCESS_SET_QUOTA | PROCESS_TERMINATE
        );
        let target = ProcessActionTarget {
            id: 42,
            name: "explorer.exe".to_owned(),
            executable_path: PathBuf::from(r"C:\Windows\explorer.exe"),
            creation_time: 1,
            session_id: Some(1),
            is_service_account: Some(false),
        };

        assert!(
            ensure_process_action_target_access(&target, ProcessActionAccess::SafetyOnly).is_err()
        );

        let current_process_id = std::process::id();
        let target = ProcessActionTarget {
            id: current_process_id,
            name: "editor.exe".to_owned(),
            ..target
        };
        assert!(
            ensure_process_action_target_access(&target, ProcessActionAccess::SetInformation)
                .is_ok()
        );
    }

    fn process_candidates_from_processes(
        processes: impl IntoIterator<Item = ProcessInfo>,
        allow_guard_path: impl Fn(&str) -> bool,
    ) -> BTreeMap<OsString, ProcessCandidateInfo> {
        let mut candidates = BTreeMap::new();
        for process in processes {
            let can_observe_instance = can_observe_candidate_instance(&process, 99, true);
            let guard_path_allowed =
                !has_candidate_access(&process) && allow_guard_path(&process.name);
            insert_process_candidate(
                &mut candidates,
                process,
                can_observe_instance,
                guard_path_allowed,
            );
        }
        candidates
    }

    #[test]
    fn process_candidates_keep_control_access_separate_from_live_matches() {
        let process = ProcessInfo {
            id: 42,
            creation_time: Some(1),
            parent_id: None,
            session_id: Some(1),
            user_name: Some("User".into()),
            is_service_account: Some(false),
            is_critical: Some(false),
            can_set_information: true,
            name: "editor.exe".to_owned(),
            image_path: Some(PathBuf::from(r"C:\Apps\editor.exe")),
        };
        let mut critical = process.clone();
        critical.id = 43;
        critical.name = "critical.exe".to_owned();
        critical.image_path = Some(PathBuf::from(r"C:\Windows\critical.exe"));
        critical.is_critical = Some(true);
        let mut unverifiable = process.clone();
        unverifiable.id = 44;
        unverifiable.name = "unknown.exe".to_owned();
        unverifiable.image_path = Some(PathBuf::from(r"C:\Apps\unknown.exe"));
        unverifiable.is_critical = None;
        let mut inaccessible = process.clone();
        inaccessible.id = 45;
        inaccessible.name = "reader.exe".to_owned();
        inaccessible.image_path = Some(PathBuf::from(r"C:\Apps\reader.exe"));
        inaccessible.can_set_information = false;
        let mut session_zero = process.clone();
        session_zero.id = 46;
        session_zero.session_id = Some(0);
        let mut service_account = process.clone();
        service_account.id = 47;
        service_account.is_service_account = Some(true);
        let mut read_only_editor = process.clone();
        read_only_editor.id = 48;
        read_only_editor.can_set_information = false;
        let mut unverified = read_only_editor.clone();
        unverified.id = 49;
        unverified.creation_time = None;
        let mut wrong_name = read_only_editor.clone();
        wrong_name.id = 50;
        wrong_name.name = "other.exe".to_owned();
        let mut own_process = read_only_editor.clone();
        own_process.id = 99;

        let mut candidates = process_candidates_from_processes(
            [
                session_zero.clone(),
                process,
                critical,
                unverifiable,
                inaccessible,
                read_only_editor.clone(),
                read_only_editor.clone(),
                unverified,
                wrong_name,
                own_process,
            ],
            |_| false,
        );
        let mut protected_editor = read_only_editor;
        protected_editor.id = 51;
        let can_observe_instance = can_observe_candidate_instance(&protected_editor, 99, false);
        insert_process_candidate(
            &mut candidates,
            protected_editor,
            can_observe_instance,
            false,
        );
        assert_eq!(candidates.len(), 2);
        let editor = &candidates[OsStr::new(r"C:\Apps\editor.exe")];
        assert!(editor.has_control_access);
        assert!(editor.has_suspendable_instance);
        assert!(!editor.guard_override);
        assert_eq!(
            editor
                .running
                .iter()
                .map(|entry| entry.pid)
                .collect::<Vec<_>>(),
            [42, 46, 48]
        );
        let reader = &candidates[OsStr::new(r"C:\Apps\reader.exe")];
        assert!(!reader.has_control_access);
        assert!(!reader.has_suspendable_instance);
        assert!(!reader.guard_override);
        assert_eq!(reader.running[0].pid, 45);

        let candidates = process_candidates_from_processes([session_zero], |_| false);
        assert_eq!(candidates.len(), 1);
        assert!(!candidates.values().next().unwrap().has_suspendable_instance);

        let candidates = process_candidates_from_processes([service_account], |_| false);
        assert_eq!(candidates.len(), 1);
        assert!(!candidates.values().next().unwrap().has_suspendable_instance);
    }

    #[test]
    fn process_guard_paths_can_be_listed_without_control_access() {
        let protected = ProcessInfo {
            id: 42,
            creation_time: Some(1),
            parent_id: None,
            session_id: Some(1),
            user_name: None,
            is_service_account: Some(false),
            is_critical: Some(true),
            can_set_information: false,
            name: "SearchHost.exe".to_owned(),
            image_path: Some(r"C:\Windows\SystemApps\SearchHost.exe".into()),
        };
        let wrong_path = ProcessInfo {
            image_path: Some(r"C:\Windows\System32\audiodg.exe".into()),
            ..protected.clone()
        };
        let unidentified = ProcessInfo {
            creation_time: None,
            image_path: Some(r"C:\Apps\SearchHost.exe".into()),
            ..protected.clone()
        };
        let processes = [protected, wrong_path, unidentified];
        assert!(process_candidates_from_processes(processes.clone(), |_| false).is_empty());

        let candidates = process_candidates_from_processes(processes, |name| {
            name.eq_ignore_ascii_case("searchhost.exe")
        });
        assert_eq!(candidates.len(), 1);
        let candidate = candidates.values().next().unwrap();
        assert_eq!(
            candidate.image_path,
            Path::new(r"C:\Windows\SystemApps\SearchHost.exe")
        );
        assert!(!candidate.has_control_access);
        assert!(!candidate.has_suspendable_instance);
        assert!(candidate.guard_override);
        assert!(candidate.running.is_empty());
    }

    #[test]
    fn unchecked_guard_lists_the_installed_csrss_executable() {
        let path = system_windows_directory()
            .unwrap()
            .join("System32")
            .join("csrss.exe");
        assert!(path.is_file());
        let candidates =
            list_process_candidates(|name| name.eq_ignore_ascii_case("csrss.exe")).unwrap();
        assert!(candidates.iter().any(|candidate| {
            same_executable_path(&candidate.image_path, &path)
                && !candidate.has_control_access
                && !candidate.has_suspendable_instance
                && candidate.guard_override
                && candidate.running.is_empty()
        }));
    }

    #[test]
    fn catalog_keeps_suspendability_separate_for_lookalike_paths() {
        let path = "C:\\Apps\\\u{fffd}\\editor.exe";
        let valid = ProcessInfo {
            id: 42,
            creation_time: Some(1),
            parent_id: None,
            session_id: Some(0),
            user_name: None,
            is_service_account: Some(false),
            is_critical: Some(false),
            can_set_information: true,
            name: "editor.exe".to_owned(),
            image_path: Some(path.into()),
        };
        let malformed = path
            .encode_utf16()
            .map(|unit| if unit == 0xfffd { 0xd800 } else { unit })
            .collect::<Vec<_>>();
        let raw = ProcessInfo {
            id: 43,
            session_id: Some(1),
            image_path: Some(OsString::from_wide(&malformed).into()),
            ..valid.clone()
        };

        let candidates = process_candidates_from_processes([raw, valid], |_| false);
        assert_eq!(candidates.len(), 2);
        assert!(candidates.values().any(|candidate| {
            candidate.image_path == Path::new(path) && !candidate.has_suspendable_instance
        }));
    }

    #[test]
    fn windows_explorer_path_is_absolute_and_trusted() {
        let path = windows_explorer_path().expect("Windows directory is available");

        assert!(path.is_absolute());
        assert_eq!(path.file_name(), Some(std::ffi::OsStr::new("explorer.exe")));
    }

    #[test]
    fn executable_path_comparison_preserves_normalization_and_identity() {
        let path = Path::new(r"C:\Games\game.exe");
        for (other, expected) in [
            (r"C:\Games\game.exe", true),
            ("C:/Games/game.exe", true),
            ("C:\\Games\\game.exe\u{3000}", false),
            ("C:\\Games\\game.exe ", false),
            (r"c:\games\GAME.exe", true),
            (r"C:\Other\game.exe", false),
            (r"C:\Games\other.exe", false),
        ] {
            assert_eq!(
                same_executable_path(path, Path::new(other)),
                expected,
                "{other}"
            );
        }
    }

    #[test]
    fn executable_path_comparison_requires_exact_native_identity_for_non_unicode_paths() {
        let native_path = |unit| {
            let mut wide = r"C:\Games\directory-".encode_utf16().collect::<Vec<_>>();
            wide.push(unit);
            wide.extend(r"\game.exe".encode_utf16());
            PathBuf::from(OsString::from_wide(&wide))
        };
        let path = native_path(0xd800);

        assert!(same_executable_path(&path, &native_path(0xd800)));
        assert!(!same_executable_path(&path, &native_path(0xd801)));
        assert!(!same_executable_path(
            &path,
            Path::new("C:\\Games\\directory-\u{fffd}\\game.exe"),
        ));
    }

    #[test]
    fn executable_name_comparison_preserves_unicode_on_both_buffer_paths() {
        for prefix in [String::new(), "a".repeat(128)] {
            let upper = format!("{prefix}Ü\u{1f680}.EXE");
            let lower = format!("{prefix}ü\u{1f680}.exe");
            let different = format!("{prefix}ü\u{1f681}.exe");
            assert!(same_executable_name(&upper, &lower));
            assert!(!same_executable_name(&upper, &different));
        }
    }

    #[test]
    fn power_profile_keys_preserve_verbatim_path_spellings() {
        for (left, right, equivalent) in [
            (r"C:\Apps\worker.exe", "C:/Apps/worker.exe", true),
            (
                r"\\server\share\Apps\worker.exe",
                "//server/share/Apps/worker.exe",
                true,
            ),
            (r"\\?\C:\Apps\worker.exe", r"\\?\C:\Apps/worker.exe", false),
            (r"\\?\C:\Apps\worker.exe", "//?/C:/Apps/worker.exe", false),
            (
                r"\\?\UNC\server\share\Apps\worker.exe",
                r"\\?\UNC\server\share\Apps/worker.exe",
                false,
            ),
        ] {
            assert_eq!(
                power_profile_executable_path_key(left) == power_profile_executable_path_key(right),
                equivalent
            );
        }
    }

    #[test]
    fn executable_path_matching_distinguishes_same_named_binaries() {
        let process = ProcessInfo {
            id: 0,
            creation_time: Some(1),
            parent_id: None,
            session_id: None,
            user_name: None,
            is_service_account: None,
            is_critical: Some(false),
            can_set_information: true,
            name: "game.exe".to_owned(),
            image_path: Some(PathBuf::from(r"C:\Games\game.exe")),
        };

        assert!(process_matches_executable_path(
            &process,
            r"C:\Games\game.exe"
        ));
        assert!(process_matches_executable_path(
            &process,
            "C:/Games/game.exe"
        ));
        assert!(process_matches_executable_path(
            &process,
            "c:/games/GAME.exe"
        ));
        assert!(!process_matches_executable_path(
            &process,
            r"C:\Other\game.exe"
        ));
        assert!(!process_matches_executable_path(&process, "game.exe"));
        let process = ProcessInfo {
            image_path: None,
            ..process
        };
        assert!(!process_matches_executable_path(
            &process,
            r"C:\Games\game.exe"
        ));

        let unicode_path = r"C:\Games\éditeur.exe";
        let process = ProcessInfo {
            name: "Éditeur.exe".into(),
            image_path: Some(unicode_path.into()),
            ..process
        };
        assert!(process_matches_executable_path(&process, unicode_path));
    }

    #[test]
    fn process_failure_keys_preserve_exact_path_identity() {
        assert_eq!(
            process_failure_key(r"C:/Games/app.exe"),
            process_failure_key(r"C:\Games\app.exe")
        );
        assert_ne!(
            process_failure_key(r"C:\Games\APP.exe"),
            process_failure_key(r"C:\Games\app.exe")
        );
        assert_ne!(
            process_failure_key(r"C:\Games\app.exe"),
            process_failure_key(r"C:\Tools\app.exe")
        );
    }

    fn process_entry(name: &str) -> PROCESSENTRY32W {
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };

        for (index, code) in name.encode_utf16().enumerate() {
            entry.szExeFile[index] = code;
        }

        entry
    }
}
