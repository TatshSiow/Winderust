#![windows_subsystem = "windows"]
#![warn(unsafe_op_in_unsafe_fn)]

#[cfg(not(windows))]
compile_error!("Winderust is a Windows-only application.");

mod action_log;
mod activity;
mod application;
mod backend;
#[cfg(feature = "runtime-benchmark")]
mod benchmark;
mod bottleneck_classifier;
mod cli;
mod config;
mod control;
mod cpu;
mod cpu_topology;
mod features;
mod foreground;
mod memory_trim_values;
mod memory_units;
mod metric_values;
mod platform;
mod power;
mod process_values;
#[cfg(feature = "recovery-smoke")]
mod recovery_smoke_driver;
mod rules;
mod runtime;
mod ui;
mod windows_settings;

use application::SettingsEditor;
use backend::{
    audio_activity, crash_recovery, dashboard_metrics, power_source, privilege, process_icon,
    self_power, tray, win_util, windows_events,
};

rust_i18n::i18n!("locales", fallback = "en");

fn runtime_startup(
    settings: &application::settings::RuntimeSettingsSnapshot,
) -> runtime::automation::RuntimeStartup<'_> {
    runtime::automation::RuntimeStartup {
        settings,
        report_active_plan_read_error,
        report_suspension_cleanup_error,
        diagnostics: runtime::RuntimeDiagnostics {
            error: |name, text| backend::diagnostics::error(name, text),
            native_error: backend::diagnostics::native_error,
        },
        tray: runtime::automation::TrayDelivery {
            is_hidden: tray::is_hidden_to_tray,
            watch: tray::watch_visibility,
            notify: |title, body, critical| {
                tray::show_notification(title, body, critical)
                    .map_err(tray::NotificationError::localized)
            },
        },
    }
}

impl application::shutdown::FinishRecovery for std::sync::Mutex<crash_recovery::RecoveryClient> {
    fn finish(&self) -> Result<(), String> {
        self.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .finish()
    }
}

fn report_recovery(event: crash_recovery::RecoveryDiagnostic<'_>) {
    use crash_recovery::RecoveryDiagnostic::*;
    match event {
        StartupFailed(message) => {
            backend::diagnostics::error("recovery.watchdog.start_failed", message)
        }
        Unresolved(message) => backend::diagnostics::error("recovery.mutation.unresolved", message),
        Rejected(message) => backend::diagnostics::error("recovery.protocol.rejected", message),
        Uncertain(message) => backend::diagnostics::error("recovery.transport.uncertain", message),
        LateResult(message) => {
            backend::diagnostics::event("recovery.transport.late_result", message)
        }
    }
}

fn report_suspension_cleanup_error(pid: u32, error: &process_values::SuspensionError) {
    backend::diagnostics::error(
        "process.suspension.cleanup_failed",
        format_args!("Suspension cleanup failed for process {pid}: {error}"),
    );
}

fn report_active_plan_read_error(error: &str) {
    backend::diagnostics::error("power.managed_plan.recovery_failed", error);
}

fn start_interrupt_timing() -> Result<
    application::interrupt_timing::InterruptTimingCapture,
    metric_values::interrupt_timing::InterruptTimingError,
> {
    application::interrupt_timing::InterruptTimingCapture::start(|cancel, outcome| {
        backend::interrupt_timing::start_capture(cancel, outcome, report_unobserved_capture)
    })
}

fn report_unobserved_capture(error: &metric_values::interrupt_timing::InterruptTimingError) {
    backend::diagnostics::error(
        "interrupt_timing.capture.result_unobserved",
        format_args!("Interrupt Timing failed with {error}"),
    );
}

fn report_effective_mode_unregister_error(code: u32) {
    backend::diagnostics::native_error(
        "power.effective_mode.unregister_failed",
        "Windows could not unregister the effective power mode callback.",
        code,
    );
}

fn main() -> std::process::ExitCode {
    if let Some(status) = cli::run_if_requested() {
        return status;
    }
    run();
    if backend::diagnostics::shutdown_warnings_confirmed() {
        std::process::ExitCode::SUCCESS
    } else {
        std::process::ExitCode::FAILURE
    }
}

fn run() {
    if backend::interrupt_timing::run_worker_if_requested() {
        return;
    }
    #[cfg(feature = "recovery-smoke")]
    if recovery_smoke_driver::run_if_requested() {
        return;
    }
    if let Some(recovery) = crash_recovery::run_watchdog_if_requested(|| {
        backend::diagnostics::initialize("winderust-recovery");
        report_recovery
    }) {
        if let Err(error) = recovery {
            backend::diagnostics::shutdown_warning(
                "recovery.watchdog.failed",
                format_args!("Crash recovery failed: {error}"),
            );
            backend::diagnostics::finish();
            std::process::exit(2);
        }
        backend::diagnostics::event(
            "recovery.watchdog.finished",
            "Recovery helper finished restoration.",
        );
        backend::diagnostics::finish();
        return;
    }
    #[cfg(feature = "runtime-benchmark")]
    if benchmark::run_if_requested() {
        return;
    }
    if std::env::args_os().any(|argument| argument == "--cpui-preview") {
        if let Err(error) = ui::run_preview() {
            show_workspace_start_error(&error);
        }
        return;
    }

    let wait_for_previous_instance = privilege::elevated_relaunch_requested();
    let enable_cli = std::env::args_os()
        .skip(1 + usize::from(wait_for_previous_instance))
        .eq([privilege::ENABLE_CLI]);
    let wait_ms = if wait_for_previous_instance {
        windows_sys::Win32::System::Threading::INFINITE
    } else {
        0
    };
    let single_instance_guard = match acquire_single_instance(wait_ms) {
        Ok(Some(guard)) => guard,
        Ok(None) => {
            if !wait_for_previous_instance {
                SingleInstanceRestoreEvent::signal_existing();
            }
            return;
        }
        Err(error) => {
            show_startup_error(&rust_i18n::t!(
                "status.single_instance_failed",
                locale = SettingsEditor::saved_language().locale(),
                error = error
            ));
            return;
        }
    };
    if !privilege::is_running_as_admin() {
        if let Err(error) = privilege::relaunch_as_admin(enable_cli) {
            drop(single_instance_guard);
            show_startup_error(&rust_i18n::t!(
                "admin_rights.relaunch_failed",
                locale = SettingsEditor::saved_language().locale(),
                error = error
            ));
        }
        return;
    }
    let restore_event = SingleInstanceRestoreEvent::create();
    backend::diagnostics::initialize("winderust-diagnostics");
    let startup = crash_recovery::with_watchdog_handoff(|| {
        if let Err(error) = backend::interrupt_timing::recover_at_startup() {
            backend::diagnostics::error(
                "interrupt_timing.startup.cleanup_failed",
                format_args!("Interrupt Timing startup cleanup failed: {error}"),
            );
        }

        let (settings, outcome) = SettingsEditor::load(windows_settings::SystemWindowsSettings);
        let settings_warning = settings.load_error().map(str::to_owned).or_else(|| {
            outcome
                .startup_registration_error()
                .map(|error| format!("Startup registration reconciliation failed: {error}"))
        });
        let adaptive_plan_recovery_error = power::powercfg::restore_stale_adaptive_plans()
            .err()
            .map(|error| format!("Adaptive power plan recovery failed: {error}"));
        let launch_priority_warning =
            outcome.launch_priority_warning(settings.persisted().general.language.locale());
        (
            settings,
            [
                settings_warning,
                launch_priority_warning,
                adaptive_plan_recovery_error,
            ],
        )
    });
    let (mut settings, recovered_warnings) = match startup {
        Ok(recovered) => recovered,
        Err(error) => {
            let locale = SettingsEditor::saved_language().locale();
            let message = if error.kind() == std::io::ErrorKind::TimedOut {
                rust_i18n::t!("status.previous_recovery_running", locale = locale)
            } else {
                rust_i18n::t!(
                    "status.previous_recovery_wait_failed",
                    locale = locale,
                    error = error
                )
            };
            backend::diagnostics::error("recovery.handoff.wait_failed", &message);
            backend::diagnostics::finish();
            let _ = rfd::MessageDialog::new()
                .set_title("Winderust")
                .set_description(message)
                .set_level(rfd::MessageLevel::Warning)
                .show();
            return;
        }
    };
    let recovery_client = std::sync::Arc::new(std::sync::Mutex::new(
        crash_recovery::RecoveryClient::start(report_recovery),
    ));
    let mut startup_warnings = Vec::new();
    for warning in recovered_warnings.into_iter().flatten() {
        backend::diagnostics::error("application.startup.warning", &warning);
        startup_warnings.push(warning);
    }
    startup_warnings.extend(crash_recovery::startup_error());
    let runtime_settings = settings.runtime_settings_snapshot();
    let runtime = std::sync::Arc::new(runtime::automation::RuntimeHandle::start(runtime_startup(
        &runtime_settings,
    )));

    let listener = if enable_cli {
        cli::Listener::start(&runtime)
            .map_err(|error| {
                let warning = rust_i18n::t!(
                    "status.cli_start_failed",
                    locale = settings.persisted().general.language.locale(),
                    error = error
                );
                backend::diagnostics::error("cli.start_failed", &warning);
                startup_warnings.push(warning.into_owned());
            })
            .ok()
    } else {
        None
    };
    let session = application::workspace::Session::new(runtime, recovery_client);
    let workspace_error = ui::run_workspace(
        settings,
        startup_warnings,
        session.clone(),
        || restore_event.and_then(SingleInstanceRestoreEvent::listen),
        ui::AdvancedEditors::new(
            application::Win32PrioritySeparationService::with_store(
                control::win32_priority_separation::WindowsWin32PrioritySeparationStore,
            ),
            application::AdvancedPowerPlanTuningService::with_store(
                control::power_plan_tuning::WindowsAdvancedPowerPlanTuningStore,
            ),
            report_effective_mode_unregister_error,
        ),
        start_interrupt_timing,
    )
    .err();
    if let Some(error) = &workspace_error {
        backend::diagnostics::error("ui.workspace.failed", error);
    }
    if let Err(error) = listener.map(cli::Listener::finish).transpose() {
        backend::diagnostics::error("cli.shutdown_failed", error);
    }
    if let Err(error) = session.shutdown() {
        backend::diagnostics::shutdown_warning("recovery.watchdog.shutdown_failed", &error);
    }
    backend::diagnostics::event("application.exit.completed", "Application exit completed.");
    backend::diagnostics::finish();
    if let Some(error) = workspace_error {
        show_workspace_start_error(&error);
    }
}

fn show_workspace_start_error(error: &cpui::Error) {
    show_startup_error(&rust_i18n::t!(
        "status.workspace_start_failed",
        locale = SettingsEditor::saved_language().locale(),
        error = error
    ));
}

fn show_startup_error(message: &str) {
    let _ = rfd::MessageDialog::new()
        .set_title("Winderust")
        .set_description(message)
        .set_level(rfd::MessageLevel::Error)
        .show();
}

struct SingleInstanceRestoreEvent {
    handle: win_util::WinHandle,
}

// SAFETY: Win32 event handles may be waited on and closed from a different thread.
unsafe impl Send for SingleInstanceRestoreEvent {}

impl SingleInstanceRestoreEvent {
    fn create() -> std::io::Result<Self> {
        Self::create_named(&single_instance_object_name("RestoreWindow"))
    }

    fn create_named(name: &str) -> std::io::Result<Self> {
        use windows_sys::Win32::System::Threading::CreateEventW;

        let name = win_util::wide_null(name);
        // SAFETY: name is terminated UTF-16 and the returned auto-reset event handle is owned by
        // this process.
        let handle = unsafe { CreateEventW(std::ptr::null(), 0, 0, name.as_ptr()) };
        if handle.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self {
            handle: win_util::WinHandle::new(handle),
        })
    }

    fn signal_existing() {
        Self::signal_named(&single_instance_object_name("RestoreWindow"));
    }

    fn signal_named(name: &str) -> bool {
        use windows_sys::Win32::System::Threading::{OpenEventW, SetEvent, EVENT_MODIFY_STATE};

        let name = win_util::wide_null(name);
        // SAFETY: name is terminated UTF-16 and the requested access is limited to signaling.
        let handle = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr()) };
        if handle.is_null() {
            return false;
        }
        let handle = win_util::WinHandle::new(handle);
        // SAFETY: handle owns a live event opened with EVENT_MODIFY_STATE access.
        unsafe { SetEvent(handle.raw()) != 0 }
    }

    fn wait(&self, wait_milliseconds: u32) -> std::io::Result<bool> {
        use windows_sys::Win32::{
            Foundation::{WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT},
            System::Threading::WaitForSingleObject,
        };

        // SAFETY: handle owns a live event and the wait does not retain pointers.
        match unsafe { WaitForSingleObject(self.handle.raw(), wait_milliseconds) } {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => Ok(false),
            WAIT_FAILED => Err(std::io::Error::last_os_error()),
            status => Err(std::io::Error::other(format!(
                "Unexpected restore event wait status {status}."
            ))),
        }
    }

    fn listen(self) -> std::io::Result<()> {
        std::thread::Builder::new()
            .name("single-instance-restore".to_owned())
            .spawn(move || loop {
                match self.wait(windows_sys::Win32::System::Threading::INFINITE) {
                    Ok(true) => tray::request_restore(),
                    Ok(false) => break,
                    Err(error) => {
                        backend::diagnostics::error(
                            "ui.restore_listener.wait_failed",
                            format_args!("Single-instance restore listener stopped. {error}"),
                        );
                        break;
                    }
                }
            })
            .map(drop)
    }
}

fn single_instance_object_name(kind: &str) -> String {
    // All builds and portable copies share one automation instance per Windows session.
    format!("Local\\Winderust.{kind}")
}

fn acquire_single_instance(wait_ms: u32) -> std::io::Result<Option<win_util::NamedMutexGuard>> {
    win_util::NamedMutexGuard::acquire(&single_instance_object_name("SingleInstance"), wait_ms)
}

#[cfg(test)]
mod tests {
    use super::*;
    mod automation_order;
    mod power_plan_tuning;

    #[test]
    fn recovery_client_finish_repeats_the_exact_worker_outcome_on_fallback() {
        use application::shutdown::FinishRecovery;
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc, Mutex,
        };

        for outcome in [
            Ok(()),
            Err("Crash recovery helper shutdown timed out; recovery is unconfirmed. The helper has been left running with its recovery journal."),
            Err("Failed to wait for crash recovery helper: simulated I/O failure"),
            Err("Crash recovery helper exited unexpectedly with status code 11."),
        ] {
            let waits = Arc::new(AtomicUsize::new(0));
            let calls = Arc::clone(&waits);
            let client = Mutex::new(crash_recovery::RecoveryClient::with_test_wait(move || {
                calls.fetch_add(1, Ordering::Relaxed);
                outcome.map_err(String::from)
            }));
            let expected = outcome.map_err(String::from);
            let worker = std::thread::scope(|scope| scope.spawn(|| client.finish()).join().unwrap());
            assert_eq!(worker, expected);
            assert_eq!(client.finish(), worker, "Host fallback lost the worker result");
            assert_eq!(client.finish(), worker);
            drop(client);
            assert_eq!(waits.load(Ordering::Relaxed), 1);
        }
    }

    #[test]
    fn recovery_client_finish_preserves_an_interrupted_wait() {
        use application::shutdown::FinishRecovery;
        use std::sync::Mutex;
        let client = Mutex::new(crash_recovery::RecoveryClient::with_test_wait(|| {
            panic!("interrupted wait")
        }));
        std::thread::scope(|scope| {
            assert!(scope.spawn(|| client.finish()).join().is_err());
            let fallback = client.finish().unwrap_err();
            assert!(fallback.contains("unconfirmed"));
            assert_eq!(
                scope.spawn(|| client.finish()).join().unwrap(),
                Err(fallback)
            );
        });
    }

    #[test]
    fn recovery_client_finish_serializes_concurrent_worker_and_fallback() {
        use application::shutdown::FinishRecovery;
        use std::sync::{mpsc, Mutex};
        use std::time::Duration;

        let (began, waiting) = mpsc::channel();
        let (resume, gated) = mpsc::channel();
        let client = Mutex::new(crash_recovery::RecoveryClient::with_test_wait(move || {
            began.send(()).unwrap();
            gated.recv_timeout(Duration::from_secs(5)).unwrap();
            Err("recovery is unconfirmed".into())
        }));
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| client.finish());
            waiting.recv_timeout(Duration::from_secs(5)).unwrap();
            assert!(client.try_lock().is_err());
            let (started, ready) = mpsc::channel();
            let shared = &client;
            let fallback = scope.spawn(move || {
                started.send(()).unwrap();
                shared.finish()
            });
            ready.recv_timeout(Duration::from_secs(5)).unwrap();
            resume.send(()).unwrap();
            let expected = Err(String::from("recovery is unconfirmed"));
            assert_eq!(worker.join().unwrap(), expected);
            assert_eq!(fallback.join().unwrap(), expected);
        });
        assert_eq!(client.finish(), Err("recovery is unconfirmed".into()));
    }

    #[test]
    fn translations_support_language_switching_and_interpolation() {
        const CHILD: &str = "WINDERUST_TEST_LOCALE_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "tests::translations_support_language_switching_and_interpolation",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        for (locale, dashboard, unavailable) in [
            ("en", "Dashboard", "Unavailable"),
            ("zh-TW", "\u{5100}\u{8868}\u{677f}", "無法使用"),
            ("en", "Dashboard", "Unavailable"),
        ] {
            rust_i18n::set_locale(locale);
            assert_eq!(rust_i18n::t!("nav.dashboard"), dashboard);
            assert_eq!(rust_i18n::t!("common.unavailable"), unavailable);
        }
        assert_eq!(rust_i18n::t!("common.rule", number = 7), "Rule 7");
        assert_eq!(
            rust_i18n::t!("nav.dashboard", locale = "unknown-locale"),
            "Dashboard"
        );
    }

    #[test]
    fn locales_have_matching_keys_placeholders_and_complete_labels() {
        use std::collections::{BTreeMap, BTreeSet};

        fn placeholders(value: &str) -> BTreeSet<&str> {
            value
                .split("%{")
                .skip(1)
                .map(|part| {
                    let (name, _) = part.split_once('}').expect("Unclosed locale placeholder");
                    assert!(!name.is_empty(), "Empty locale placeholder");
                    name
                })
                .collect()
        }

        let backend = _rust_i18n_backend();
        let english = backend
            .messages_for_locale("en")
            .expect("English locale must exist")
            .into_iter()
            .collect::<BTreeMap<_, _>>();
        let chinese = backend
            .messages_for_locale("zh-TW")
            .expect("Traditional Chinese locale must exist")
            .into_iter()
            .collect::<BTreeMap<_, _>>();
        assert!(!english.is_empty(), "Locale catalog must not be empty");
        assert_eq!(
            english.keys().collect::<Vec<_>>(),
            chinese.keys().collect::<Vec<_>>(),
            "Locales must contain the same keys without relying on fallback"
        );

        for (locale, messages) in [("en", &english), ("zh-TW", &chinese)] {
            for (key, value) in messages {
                assert!(
                    !value.trim().is_empty()
                        && !value.chars().all(|c| c == '?')
                        && !value.contains("??")
                        && !value.contains('\u{fffd}'),
                    "{locale}:{key} contains an empty or corrupted label: {value}"
                );
                assert_eq!(
                    placeholders(value),
                    placeholders(&english[key]),
                    "{locale}:{key} must preserve interpolation parameters"
                );
            }
        }
    }

    #[test]
    fn instance_names_are_session_scoped_and_independent_of_executable_path() {
        assert_eq!(
            single_instance_object_name("SingleInstance"),
            r"Local\Winderust.SingleInstance"
        );
        assert_eq!(
            single_instance_object_name("RestoreWindow"),
            r"Local\Winderust.RestoreWindow"
        );
    }

    #[test]
    fn elevated_relaunch_waits_for_the_previous_instance_mutex() {
        use std::{sync::mpsc, thread};

        let name = format!(
            "Local\\Winderust.SingleInstance.Test.{}",
            std::process::id()
        );
        let (owned_tx, owned_rx) = mpsc::sync_channel(1);
        let (release_tx, release_rx) = mpsc::sync_channel(1);
        let owner_name = name.clone();
        let owner = thread::spawn(move || {
            let guard = win_util::NamedMutexGuard::acquire(&owner_name, 0)
                .expect("open mutex")
                .expect("test owner acquires mutex");
            owned_tx.send(()).expect("report mutex ownership");
            release_rx.recv().expect("wait for handoff");
            drop(guard);
        });

        owned_rx.recv().expect("wait for mutex ownership");
        assert!(win_util::NamedMutexGuard::acquire(&name, 0)
            .expect("wait for occupied mutex")
            .is_none());
        let (waiting_tx, waiting_rx) = mpsc::sync_channel(1);
        let waiter = thread::spawn(move || {
            waiting_tx.send(()).expect("report handoff wait");
            win_util::NamedMutexGuard::acquire(&name, 1_000)
                .expect("wait for previous owner")
                .is_some()
        });
        waiting_rx.recv().expect("wait for elevated handoff");
        release_tx.send(()).expect("release previous instance");
        assert!(waiter.join().expect("handoff waiter exits cleanly"));
        owner.join().expect("test owner exits cleanly");
    }

    #[test]
    fn duplicate_launch_signal_wakes_restore_event() {
        let name = format!("Local\\Winderust.RestoreWindow.Test.{}", std::process::id());
        let event = SingleInstanceRestoreEvent::create_named(&name).expect("create restore event");

        assert!(SingleInstanceRestoreEvent::signal_named(&name));
        assert!(event.wait(0).expect("wait for restore event"));
        assert!(!event.wait(0).expect("wait for auto-reset event"));

        let Err(error) = SingleInstanceRestoreEvent::create_named(r"Local\Winderust\InvalidEvent")
        else {
            panic!("Windows should reject a nested event name");
        };
        assert!(error.raw_os_error().is_some());
    }

    // These checks cover ordering across startup, worker dispatch and shutdown.
    pub(crate) fn source_scope<'a>(source: &'a str, start: &str, end: &str) -> &'a str {
        let offset = source
            .find(start)
            .unwrap_or_else(|| panic!("missing {start}"));
        source[offset..]
            .split_once(end)
            .unwrap_or_else(|| panic!("missing {end} after {start}"))
            .0
    }

    #[track_caller]
    pub(crate) fn assert_source_call_order(source: &str, start: &str, end: &str, calls: &[&str]) {
        let body = source_scope(source, start, end);
        let mut previous_end = 0;
        for call in calls {
            let index = body
                .find(call)
                .unwrap_or_else(|| panic!("missing {call} in {start}"));
            assert!(index >= previous_end, "{call} out of order in {start}");
            previous_end = index + call.len();
        }
    }

    #[test]
    fn application_startup_orders_helper_instance_and_runtime() {
        assert_source_call_order(
            include_str!("main.rs"),
            "fn main()",
            "struct SingleInstanceRestoreEvent",
            &[
                "cli::run_if_requested",
                "interrupt_timing::run_worker_if_requested",
                "recovery_smoke_driver::run_if_requested",
                "run_watchdog_if_requested",
                "benchmark::run_if_requested",
                "--cpui-preview",
                "elevated_relaunch_requested",
                "acquire_single_instance",
                "is_running_as_admin",
                "relaunch_as_admin",
                "SingleInstanceRestoreEvent::create",
                "with_watchdog_handoff",
                "RecoveryClient::start",
                "RuntimeHandle::start",
                "ui::run_workspace(",
            ],
        );
    }
}
