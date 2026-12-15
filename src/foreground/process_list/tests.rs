use super::*;
use crate::config::builtin_process_name;
use windows_sys::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_USER};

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
    observe_process_metadata(&mut process).expect("current-process metadata should be readable");
    let sample =
        |sampling| sample_process_resources(std::slice::from_ref(&process), sampling)[&process_id];
    let cpu = sample(ProcessResourceSampling::CpuOnly);
    let usage = sample(ProcessResourceSampling::CpuAndMemory);
    let (processes, full) = list_processes_with_resources().expect("process snapshot is available");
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

#[test]
fn shared_process_exclusions_preserve_the_previous_lists() {
    for &builtin in BUILT_IN_PROCESS_EXCLUSIONS {
        assert_eq!(builtin, builtin.trim());
        let padded = format!("  {}\t", builtin.to_ascii_uppercase());
        assert_eq!(builtin_process_name(&padded), Some(builtin));
    }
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
        ProtectedProcesses::capture(&processes, Some(42), BTreeSet::from([77]), None, None);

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

    let unprotected = ProtectedProcesses::capture(&processes, None, BTreeSet::new(), None, None);
    assert!(!unprotected.contains(42, Path::new(r"C:\Apps\Foreground\app.exe")));
}

#[test]
fn visible_path_changes_ignore_order_and_duplicate_owners_but_keep_raw_spelling() {
    let windows = |paths: &[&str]| ProtectedProcesses {
        executable_paths: paths.iter().map(PathBuf::from).collect(),
        ..Default::default()
    };
    let a = r"C:\Apps\a.exe";
    let b = r"C:\Apps\b.exe";
    let old = windows(&[a, b, a]);
    assert_eq!(old.added_window_paths(&old), (vec![], false));
    assert_eq!(windows(&[b, a]).added_window_paths(&old), (vec![], false));
    assert_eq!(windows(&[a]).added_window_paths(&old), (vec![], true));

    let c = r"C:\Apps\c.exe";
    let next = windows(&[b, c, c, a]);
    let (added, removed) = next.added_window_paths(&old);
    assert!(!removed);
    assert_eq!(added, [1]);
    assert_eq!(
        next.window_path_match(Path::new(a), Some(&added)),
        (false, true)
    );
    assert_eq!(
        next.window_path_match(Path::new(c), Some(&added)),
        (true, true)
    );
    let respelled = windows(&["C:/Apps/a.exe", r"C:\Apps\B.exe"]);
    assert_eq!(respelled.added_window_paths(&old), (vec![0, 1], true));
}

#[test]
fn visible_path_matches_recheck_filesystem_dependent_comparisons() {
    // The invalid directory keeps canonicalization failures deterministic.
    let mut windows = ProtectedProcesses {
        executable_paths: vec![r"C:\<missing>\ä.exe".into(), r"C:\<missing>\b.exe".into()],
        ..Default::default()
    };
    for (path, expected, stable) in [
        (r"C:\<missing>\ä.exe", true, true),
        ("C:/<missing>/b.exe", true, true),
        (r"C:\Other\b.exe", false, true),
        (r"C:\<missing>\b.exe ", false, true),
        (r"C:\<missing>\B.exe", true, false),
        (r"C:\<missing>\Ä.exe", false, false),
    ] {
        let path = Path::new(path);
        assert_eq!(windows.contains(1, path), expected);
        assert_eq!(windows.window_path_match(path, None), (expected, stable));
    }
    let exact = Path::new(r"C:\<missing>\B.exe");
    windows.executable_paths.push(exact.into());
    // The first positive ends the search even when a later match would be stable.
    assert_eq!(windows.window_path_match(exact, None), (true, false));
    let exact = Path::new(r"C:\<missing>\Ä.exe");
    windows.executable_paths.push(exact.into());
    assert_eq!(windows.window_path_match(exact, None), (true, true));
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
    let observed = process_token_user_sid(&process, &mut storage).expect("read stack token SID");

    let mut token = std::ptr::null_mut();
    // SAFETY: process is live, the output is writable, and token access is query-only.
    let opened = unsafe { OpenProcessToken(process.raw(), TOKEN_QUERY, &mut token) };
    assert_ne!(opened, 0);
    let token = WinHandle::new(token);
    let mut bytes = 0;
    // SAFETY: a null output and zero capacity request the required TokenUser size.
    let result =
        unsafe { GetTokenInformation(token.raw(), TokenUser, std::ptr::null_mut(), 0, &mut bytes) };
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
fn account_cache_retries_unresolved_names_without_losing_service_status() {
    let mut accounts = BTreeMap::new();
    let missing = cached_display_account(&mut accounts, &[1], || (None, true));
    assert_eq!(missing, (None, true));
    let (name, service) =
        cached_display_account(&mut accounts, &[1], || (Some("Alice".into()), true));
    assert_eq!(name.as_deref(), Some("Alice"));
    assert!(service);
}

#[test]
fn account_cache_resolves_name_and_service_status_once_per_full_sid() {
    let mut accounts = BTreeMap::new();
    let mut lookups = 0;
    for _ in 0..128 {
        for (sid, service) in [([1, 2], false), ([1, 3], true)] {
            let (name, is_service) = cached_display_account(&mut accounts, &sid, || {
                lookups += 1;
                (Some("same name".into()), service)
            });
            let name = name.expect("resolved name");
            assert_eq!(&*name, "same name");
            assert_eq!(is_service, service);
            assert!(Arc::ptr_eq(&accounts[sid.as_slice()].0, &name));
        }
    }
    assert_eq!(lookups, 2);
}

#[test]
fn account_names_are_independent_for_new_process_generations() {
    let mut accounts = BTreeMap::new();
    let mut previous = ProcessInfo::from_entry(42, 0, "example.exe".into());
    previous.creation_time = Some(100);
    previous.user_name =
        cached_display_account(&mut accounts, &[1], || (Some("Alice".into()), false)).0;

    let mut accounts = BTreeMap::new();
    let mut replacement = ProcessInfo::from_entry(42, 0, "example.exe".into());
    replacement.creation_time = Some(101);
    replacement.user_name =
        cached_display_account(&mut accounts, &[2], || (Some("Bob".into()), false)).0;
    let (after_rename, _) =
        cached_display_account(&mut accounts, &[1], || (Some("Alice2".into()), false));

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
            read_process_ids(&mut ids, |_, bytes| Ok(bytes.saturating_add_signed(offset))).is_err()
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
    let Some(entries) = basic_process_entries() else {
        return;
    };
    let basic = process_ancestry(entries, id);
    let toolhelp = process_ancestry(list_process_entries().unwrap(), id);
    let root = |rows: Vec<ProcessInfo>| rows.into_iter().find(|row| row.id == id).unwrap();
    assert_eq!(root(basic), root(toolhelp));
}

#[test]
fn catalog_uses_available_entries_and_falls_back_for_empty_or_missing_snapshots() {
    let entry = ProcessInfo::from_entry(42, 1, "sample.exe".into());
    assert_eq!(catalog_entries(Some(vec![entry.clone()])).unwrap(), [entry]);
    for snapshot in [None, Some(Vec::new())] {
        let rows = catalog_entries(snapshot).expect("Toolhelp fallback is available");
        assert!(rows.iter().any(|row| row.id == std::process::id()));
    }
}

#[test]
fn process_snapshot_captures_the_current_process_creation_time() {
    let process_id = std::process::id();
    let processes = list_processes_for_display().expect("process snapshot is available");
    let current = processes
        .iter()
        .find(|process| process.id == process_id)
        .expect("current process is present in its own snapshot");

    assert!(current.creation_time.is_some());
    let toolhelp = list_processes_with_paths().expect("Toolhelp snapshot is available");
    assert_eq!(
        toolhelp.iter().find(|entry| entry.id == process_id),
        Some(current)
    );
}

#[test]
fn observed_image_and_visible_siblings_require_the_captured_generation() {
    let id = std::process::id();
    let handle = open_process_for_query(id).expect("current process should be queryable");
    let (creation_time, initial_cpu_time) = handle
        .process_times()
        .expect("current process times should be readable");
    let path = query_process_image_path(&handle).expect("current image path should be readable");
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
            None,
            BTreeSet::from([id]),
            None,
            None,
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
        let mut sid =
            vec![0usize; (SECURITY_MAX_SID_SIZE as usize).div_ceil(std::mem::size_of::<usize>())];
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

    assert!(ensure_process_action_target_access(&target, ProcessActionAccess::SafetyOnly).is_err());

    let current_process_id = std::process::id();
    let target = ProcessActionTarget {
        id: current_process_id,
        name: "editor.exe".to_owned(),
        ..target
    };
    assert!(
        ensure_process_action_target_access(&target, ProcessActionAccess::SetInformation).is_ok()
    );
}

fn process_candidates_from_processes(
    processes: impl IntoIterator<Item = ProcessInfo>,
    allow_guard_path: impl Fn(&str) -> bool,
) -> BTreeMap<OsString, ProcessCandidateInfo> {
    let mut candidates = BTreeMap::new();
    for process in processes {
        let can_observe_instance = can_observe_candidate_instance(&process, 99, true);
        let guard_path_allowed = !has_candidate_access(&process) && allow_guard_path(&process.name);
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
