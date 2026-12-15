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

use crate::{
    cpu::ProcessCpuSample,
    platform::windows::{
        basic_snapshot,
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

mod installed_guard_candidates;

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
            installed_guard_candidates::insert(&windows, &guard_names, &mut candidates);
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

fn basic_process_entries() -> Option<Vec<ProcessInfo>> {
    basic_snapshot::list_process_entries(|id, parent, name| {
        Some(ProcessInfo::from_entry(
            id,
            parent,
            process_name_from_utf16(name)?,
        ))
    })
}

pub(crate) fn list_process_ancestry(root: u32) -> Result<Vec<ProcessInfo>, String> {
    let processes = match basic_process_entries() {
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
    // Confirmed tree actions still take a fresh Toolhelp snapshot.
    Ok(enrich_display_processes(list_process_entries()?, None))
}

fn catalog_entries(snapshot: Option<Vec<ProcessInfo>>) -> Result<Vec<ProcessInfo>, String> {
    snapshot
        .filter(|entries| !entries.is_empty())
        .map_or_else(list_process_entries, Ok)
}

pub(crate) fn list_catalog_process_entries() -> Result<Vec<ProcessInfo>, String> {
    catalog_entries(basic_process_entries())
}

pub(crate) fn list_processes_for_display() -> Result<Vec<ProcessInfo>, String> {
    let entries = list_catalog_process_entries()?;
    Ok(enrich_display_processes(entries, None))
}

pub(crate) fn list_processes_with_resources(
) -> Result<(Vec<ProcessInfo>, BTreeMap<u32, ProcessResourceSample>), String> {
    let mut samples = BTreeMap::new();
    let entries = list_catalog_process_entries()?;
    let processes = enrich_display_processes(entries, Some(&mut samples));
    Ok((processes, samples))
}

fn enrich_display_processes(
    mut processes: Vec<ProcessInfo>,
    mut samples: Option<&mut BTreeMap<u32, ProcessResourceSample>>,
) -> Vec<ProcessInfo> {
    let mut accounts = BTreeMap::new();
    for process in &mut processes {
        let Some(observation) = observe_process_metadata(process) else {
            continue;
        };
        let handle = &observation.handle;
        if let Some((samples, (creation_time, cpu_time_100ns))) =
            samples.as_deref_mut().zip(observation.times)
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
            process_identity_from_handle(handle, &mut accounts);
    }
    processes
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

#[derive(Clone, Debug, Default)]
pub struct ProtectedProcesses {
    process_ids: Arc<BTreeSet<u32>>,
    foreground_process_id: Option<u32>,
    executable_paths: Vec<PathBuf>,
    unresolved_rows: BTreeSet<usize>,
    pub(crate) window_paths_complete: bool,
}

impl ProtectedProcesses {
    pub(crate) fn capture(
        processes: &[ProcessInfo],
        foreground_process_id: Option<u32>,
        visible_window_process_ids: impl Into<Arc<BTreeSet<u32>>>,
        previous: Option<&Arc<Self>>,
        mut early_paths: Option<&mut BTreeMap<(usize, u32, u64), PathBuf>>,
    ) -> Arc<Self> {
        let process_ids = visible_window_process_ids.into();
        if let Some(previous) = previous {
            // Only the shared, enriched snapshot has a prior classification.
            debug_assert!(Arc::ptr_eq(&process_ids, &previous.process_ids));
            let mut visible = Arc::clone(previous);
            for &row in &previous.unresolved_rows {
                if let Some(path) = verified_process_executable_path(&processes[row]) {
                    let updated = Arc::make_mut(&mut visible);
                    updated.unresolved_rows.remove(&row);
                    updated.executable_paths.push(path.into_owned());
                    updated.window_paths_complete =
                        updated.executable_paths.len() == process_ids.len();
                }
            }
            return visible;
        }
        let mut executable_paths = Vec::new();
        let mut unresolved_rows = BTreeSet::new();
        for (index, process) in processes.iter().enumerate() {
            if !process_ids.contains(&process.id) && foreground_process_id != Some(process.id) {
                continue;
            }
            let Some(generation) = process.creation_time else {
                continue;
            };
            let key = (index, process.id, generation);
            if let Some(paths) = &mut early_paths {
                if let Some(saved) = paths.get(&key).filter(|_| process.image_path.is_none()) {
                    executable_paths.push(saved.clone());
                    continue;
                }
            }
            if let Some(path) = verified_process_executable_path(process) {
                if let Some(paths) = &mut early_paths {
                    paths.entry(key).or_insert_with(|| path.to_path_buf());
                }
                executable_paths.push(path.into_owned());
            } else {
                unresolved_rows.insert(index);
            }
        }
        Arc::new(Self {
            window_paths_complete: foreground_process_id.is_none()
                && executable_paths.len() == process_ids.len(),
            process_ids,
            foreground_process_id,
            executable_paths,
            unresolved_rows,
        })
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

    /// Indices belong to this snapshot. A different owner of the same raw path
    /// does not change path membership.
    pub(crate) fn added_window_paths(&self, previous: &Self) -> (Vec<usize>, bool) {
        let paths = self.executable_paths.iter().map(|p| p.as_os_str());
        let old = previous.executable_paths.iter().map(|p| p.as_os_str());
        if paths.clone().eq(old.clone()) {
            return (Vec::new(), false);
        }
        let old: BTreeSet<_> = old.collect();
        let mut current = BTreeSet::new();
        let mut added = Vec::new();
        for (index, path) in paths.enumerate() {
            if current.insert(path) && !old.contains(path) {
                added.push(index);
            }
        }
        (added, !old.is_subset(&current))
    }

    /// Return path membership and whether it can be carried to the next pass.
    pub(crate) fn window_path_match(&self, path: &Path, subset: Option<&[usize]>) -> (bool, bool) {
        let mut stable = true;
        let check = |candidate: &PathBuf| {
            let (same, reusable) = executable_path_match(candidate, path);
            stable &= reusable;
            same.then_some(reusable)
        };
        let matched = match subset {
            Some(indices) => indices
                .iter()
                .map(|&i| &self.executable_paths[i])
                .find_map(check),
            None => self.executable_paths.iter().find_map(check),
        };
        (matched.is_some(), matched.unwrap_or(stable))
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
    executable_path_match(left, right).0
}

fn executable_path_match(left: &Path, right: &Path) -> (bool, bool) {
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
    crate::platform::windows::ordinal_equal(&left, &right).ok()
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

#[cfg(test)]
thread_local! {
    pub(crate) static VERIFIED_PROCESS_PATH_LOOKUP: std::cell::Cell<fn(&ProcessInfo) -> Option<PathBuf>> =
        const { std::cell::Cell::new(observed_process_executable_path) };
}

pub(crate) fn verified_process_executable_path(process: &ProcessInfo) -> Option<Cow<'_, Path>> {
    process.creation_time?;
    process
        .image_path
        .as_deref()
        .map(Cow::Borrowed)
        .or_else(|| {
            #[cfg(test)]
            let observed_process_executable_path = VERIFIED_PROCESS_PATH_LOOKUP.get();
            observed_process_executable_path(process).map(Cow::Owned)
        })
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

type DisplayAccounts = BTreeMap<Box<[u8]>, (Arc<str>, bool)>;

fn process_identity_from_handle(
    process: &WinHandle,
    accounts: &mut DisplayAccounts,
) -> (Option<Arc<str>>, Option<bool>) {
    let mut storage = TokenUserStorage::default();
    let Some(sid) = process_token_user_sid(process, &mut storage) else {
        return (None, None);
    };
    let native_sid = sid.as_ptr().cast_mut().cast();
    let (name, is_service) = cached_display_account(accounts, sid, || {
        (
            process_user_name_from_sid(native_sid),
            sid_is_service_account(native_sid),
        )
    });
    (name, Some(is_service))
}

fn cached_display_account(
    accounts: &mut DisplayAccounts,
    sid: &[u8],
    lookup: impl FnOnce() -> (Option<String>, bool),
) -> (Option<Arc<str>>, bool) {
    if let Some((name, is_service)) = accounts.get(sid) {
        return (Some(Arc::clone(name)), *is_service);
    }
    let (name, is_service) = lookup();
    let name = name.map(Arc::from);
    // A failed display lookup is retryable and does not invalidate the service check.
    if let Some(name) = &name {
        accounts.insert(Box::from(sid), (Arc::clone(name), is_service));
    }
    (name, is_service)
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
mod tests;
