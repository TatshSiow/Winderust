use std::{
    fs,
    hint::black_box,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{self, Child, Command, Stdio},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

use super::{runtime_settings, ActionLogFeature, ActionLogResult, RuntimeHandle, Settings};
use crate::{
    control::{memory_trim::MemoryTrimController, process::ProcessControlTarget},
    foreground::capture_process_action_target,
};

const PAYLOAD_BYTES: usize = 32 * 1024 * 1024;
const PAGE_STRIDE: usize = 4096;
const POLL: Duration = Duration::from_millis(25);

struct Fixture {
    directory: PathBuf,
    workers: Vec<Child>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for child in &mut self.workers {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Ok(entries) = fs::read_dir(&self.directory) {
            for entry in entries.flatten() {
                let _ = fs::remove_file(entry.path());
            }
        }
        let _ = fs::remove_dir(&self.directory);
    }
}

fn marker(directory: &Path, name: &str, id: u32) -> PathBuf {
    directory.join(format!("{name}-{id}"))
}

fn await_evidence(name: &str, mut observed: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !observed() {
        assert!(Instant::now() < deadline, "Timed out waiting for {name}");
        thread::sleep(POLL);
    }
}

#[test]
#[ignore = "Private child entry point for the native Process List Memory Trim check"]
fn worker() {
    let executable = std::env::current_exe().unwrap();
    let directory = std::env::current_dir().unwrap();
    assert_eq!(executable.parent(), Some(directory.as_path()));
    let mut memory = vec![0; PAYLOAD_BYTES];
    for (index, byte) in memory.iter_mut().step_by(PAGE_STRIDE).enumerate() {
        *byte = (index % 251) as u8 + 1;
    }
    let id = process::id();
    black_box(&mut memory);
    fs::write(marker(&directory, "ready", id), []).unwrap();
    await_evidence("refill request", || {
        marker(&directory, "refill", id).is_file()
    });
    for (index, &byte) in black_box(&memory).iter().step_by(PAGE_STRIDE).enumerate() {
        assert_eq!(byte, (index % 251) as u8 + 1);
    }
    fs::write(marker(&directory, "verified", id), []).unwrap();
    thread::sleep(Duration::from_secs(10));
    black_box(memory);
}

fn private_workers(count: usize) -> (Fixture, PathBuf) {
    let unique = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let name = format!("memory-trim-{}-{}", process::id(), unique.as_nanos());
    let target = std::env::current_dir().unwrap().join("target");
    fs::create_dir_all(&target).unwrap();
    let directory = target.join(&name);
    fs::create_dir(&directory).unwrap();
    let mut fixture = Fixture {
        directory,
        workers: Vec::new(),
    };
    let executable = fixture.directory.join(format!("{name}.exe"));
    fs::hard_link(std::env::current_exe().unwrap(), &executable).unwrap();
    let module = module_path!().split_once("::").unwrap().1;
    let entry = format!("{module}::worker");
    for _ in 0..count {
        let child = Command::new(&executable)
            .args(["--ignored", "--exact", &entry])
            .current_dir(&fixture.directory)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .unwrap();
        fixture.workers.push(child);
    }
    await_evidence("private worker allocations", || {
        fixture
            .workers
            .iter()
            .all(|child| marker(&fixture.directory, "ready", child.id()).is_file())
    });
    (fixture, executable)
}

#[test]
#[ignore = "Requires a Windows desktop session and trims only one private worker"]
fn native_bulk_trim_completes_once_with_an_automatic_deadline_due() {
    use super::{
        run_scheduled_memory_trim, shared_automation_state, sync_channel, CycleObservations,
        ProcessControlCommand, RefreshDomain, RefreshSchedule, RefreshScheduler, RuntimeCore,
        MEMORY_TRIM_REFRESH_INTERVAL,
    };
    use crate::{foreground::list_processes_with_paths, memory_trim_values::MemoryTrimStatus};

    let (fixture, executable) = private_workers(1);
    let selected = fixture.workers[0].id();
    let target = capture_process_action_target(selected, &executable, false).unwrap();
    // Restrict even the bulk pass to a single verified child from this fixture.
    let row = list_processes_with_paths()
        .unwrap()
        .into_iter()
        .find(|row| row.id == selected)
        .unwrap();
    assert_eq!(row.creation_time, Some(target.creation_time));
    assert_eq!(row.image_path.as_ref(), Some(&target.executable_path));
    let mut observations = CycleObservations::with_processes(vec![row]);
    let mut settings = Settings::default();
    settings.general.enabled = true;
    settings.general.allow_cross_session_process_control = false;
    settings.memory_trim.enabled = true;
    settings.memory_trim.exclude_foreground = false;
    settings.memory_trim.exclude_visible_windows = false;
    settings.memory_trim.process_working_set_threshold_mb = 1;
    let shared = shared_automation_state(settings);
    let mut runner = RuntimeCore::default();
    let now = Instant::now();
    let mut scheduler = RefreshScheduler::new(now);
    let mut schedule = RefreshSchedule::default();
    schedule.set(
        RefreshDomain::MemoryTrim,
        true,
        MEMORY_TRIM_REFRESH_INTERVAL,
    );
    assert!(schedule.is_due(&scheduler, RefreshDomain::MemoryTrim, now));
    let (result, reply) = sync_channel(2);
    let commands = runner.run_process_control_commands(
        &shared,
        [ProcessControlCommand::MemoryTrim { result }].into(),
        &mut observations,
    );
    let status = reply.try_recv().unwrap().unwrap();
    assert_eq!(status.status, MemoryTrimStatus::ManualCompleted);
    assert_eq!((status.scanned_processes, status.trimmed_processes), (1, 1));
    assert_eq!(commands.memory_trim.as_ref(), Some(&status));
    assert_eq!(
        reply.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Disconnected)
    );
    run_scheduled_memory_trim(
        &shared,
        &schedule,
        &mut scheduler,
        now,
        commands.memory_trim.is_some(),
        || panic!("the successful manual pass already handled this deadline"),
    );
    let log = runner.action_log.entries();
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].feature, ActionLogFeature::MemoryTrim);
    assert_eq!(log[0].process_id, Some(selected));
    assert_eq!(log[0].result, ActionLogResult::Applied);
}

#[test]
#[ignore = "Spawns and trims only private workers; requires ordinary Windows process access"]
fn native_process_list_trim_releases_resident_pages_and_refills() {
    let (fixture, executable) = private_workers(2);
    let selected = fixture.workers[0].id();
    let unselected = fixture.workers[1].id();
    let selected_target = capture_process_action_target(selected, &executable, false).unwrap();
    let unselected_target = capture_process_action_target(unselected, &executable, false).unwrap();
    let mut controller = MemoryTrimController::default();
    let mut working_set = |target| {
        controller
            .sample(
                &ProcessControlTarget::from_action_target(target),
                false,
                false,
            )
            .unwrap()
            .working_set_bytes
    };
    let before = working_set(&selected_target);
    let unselected_before = working_set(&unselected_target);
    assert!(before >= PAYLOAD_BYTES as u64 && unselected_before >= PAYLOAD_BYTES as u64);

    let mut settings = Settings::default();
    settings.general.enabled = false;
    settings.general.allow_cross_session_process_control = false;
    let runtime = RuntimeHandle::start(&runtime_settings(settings));
    runtime
        .request_process_memory_trim(vec![Ok(selected_target.clone())])
        .unwrap()
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .unwrap()
        .into_process_list_result()
        .unwrap();
    let after = working_set(&selected_target);
    let unselected_after = working_set(&unselected_target);
    let measurable_drop = PAYLOAD_BYTES as u64 / 2;
    assert!(before.saturating_sub(after) >= measurable_drop);
    assert!(unselected_before.saturating_sub(unselected_after) < measurable_drop);

    await_evidence("Memory Trim Action Log entry", || {
        runtime.status_snapshot_since(0).is_some_and(|status| {
            let entries = status.action_log_entries.iter().filter(|entry| entry.feature == ActionLogFeature::MemoryTrim).collect::<Vec<_>>();
            matches!(entries.as_slice(), [entry] if entry.process_id == Some(selected) && entry.result == ActionLogResult::Applied)
        })
    });
    fs::write(marker(&fixture.directory, "refill", selected), []).unwrap();
    await_evidence("verified worker contents after trim", || {
        marker(&fixture.directory, "verified", selected).is_file()
    });
    let refilled = working_set(&selected_target);
    assert!(refilled.saturating_sub(after) >= measurable_drop);
    println!("Selected PID {selected} working-set bytes {before} -> {after} -> {refilled}; unselected PID {unselected} {unselected_before} -> {unselected_after}");
    runtime.shutdown().unwrap();
}
