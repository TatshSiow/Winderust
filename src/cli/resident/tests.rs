use super::*;
use std::{
    os::windows::process::CommandExt,
    process::{self, Command},
    time::Duration,
};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

mod security;

#[test]
fn accepts_only_one_versioned_read_per_request() {
    let runtime = RuntimeHandle::idle_for_report_test();
    for message in [
        r#"[2,1,"status"]"#,
        r#"[1,2,"status"]"#,
        r#"[1,1,{"explain":{"pid":0}}]"#,
        r#"[1,1,{"explain":{"pid":7,"extra":2}}]"#,
        r#"[1,1,{"status":{"extra":true}}]"#,
        r#"[1,1,"stop"]"#,
        r#"[1,1,"status"] []"#,
    ] {
        assert_eq!(
            reply(&runtime, message.as_bytes())["outcome"],
            "invalid_input",
            "{message}"
        );
    }
    assert_eq!(
        reply(&runtime, &Query::Status.encode().unwrap())["outcome"],
        "ok"
    );
}

#[test]
fn rejects_missing_or_misdirected_success_responses() {
    let runtime = RuntimeHandle::idle_for_report_test();
    let mut status = reply(&runtime, &Query::Status.encode().unwrap());
    assert!(valid_response(&Query::Status, &status));
    for malformed in [
        json!([false, 0, null]),
        json!({"enabled":false, "adjusted_processes":0}),
    ] {
        let mut result = status.clone();
        result["status"]["app_suspension"] = malformed;
        assert!(!valid_response(&Query::Status, &result));
    }
    status["status"]["app_suspension"]["path"] = json!("private.exe");
    assert!(!valid_response(&Query::Status, &status));
    status["status"] = json!({"generation":2, "automation_enabled":true, "observed_age_ms":null});
    assert!(!valid_response(&Query::Status, &status));

    let query = Query::Explain {
        pid: NonZeroU32::new(7).unwrap(),
    };
    runtime.publish_suspension_for_report_test(7, 1234);
    let mut result = reply(&runtime, &query.encode().unwrap());
    assert!(valid_response(&query, &result));
    assert!(!valid_response(&Query::Status, &result));
    result["process"]["evidence"]["app_suspension_claim"] = json!(false);
    assert!(!valid_response(&query, &result));
    result["process"]["evidence"]["adaptive_restraint"] = json!("unknown");
    assert!(!valid_response(&query, &result));
    result["process"]["evidence"]["adaptive_restraint"] = json!("restoration_pending");
    assert!(valid_response(&query, &result));
    result["process"]["pid"] = json!(8);
    assert!(!valid_response(&query, &result));
    result["process"] = json!({"pid":7, "generation":2, "observed_age_ms":null, "evidence":{"state":"observed","creation_time_100ns":"1234"}});
    assert!(!valid_response(&query, &result));
}

#[test]
fn failed_queries_cannot_carry_unrelated_or_stale_evidence() {
    let query = Query::Explain {
        pid: NonZeroU32::new(7).unwrap(),
    };
    for outcome in [
        "busy",
        "runtime_failed",
        "invalid_input",
        "unavailable",
        "ambiguous",
        "limit_exceeded",
    ] {
        let mut reply = json!({"protocol_version":1, "request_id":1, "outcome":outcome});
        let bare = !matches!(outcome, "ambiguous" | "limit_exceeded");
        assert_eq!(valid_response(&query, &reply), bare);
        assert_eq!(valid_response(&Query::Status, &reply), bare);
        reply["status"] = json!({"generation":1, "automation_enabled":true});
        assert!(!valid_response(&Query::Status, &reply));
        reply.as_object_mut().unwrap().remove("status");
        reply["process"] =
            json!({"pid":7, "generation":2, "observed_age_ms":null, "evidence":{"state":outcome}});
        assert_eq!(
            valid_response(&query, &reply),
            matches!(outcome, "unavailable" | "ambiguous" | "limit_exceeded")
        );
        assert!(!valid_response(&Query::Status, &reply));
        for (field, wrong) in [
            ("pid", json!(8)),
            ("generation", Value::Null),
            ("observed_age_ms", json!(0)),
            (
                "evidence",
                json!({"state":"observed","creation_time_100ns":"1234"}),
            ),
            (
                "evidence",
                json!({"state":outcome,"creation_time_100ns":"1234"}),
            ),
        ] {
            let mut invalid = reply.clone();
            invalid["process"][field] = wrong;
            assert!(!valid_response(&query, &invalid));
        }
    }
}

#[test]
fn local_reader_connects_across_processes_and_shutdown_cancels_idle_input() {
    const PARENT: &str = "WINDERUST_TEST_REPORT_SERVER_PID";
    const CASE: &str = "WINDERUST_TEST_REPORT_PEER";
    const CREATED: u64 = 134_123_456_789_012_345;
    if let Some(pid) = std::env::var_os(PARENT) {
        let pid = pid.to_str().unwrap().parse().unwrap();
        match std::env::var(CASE).unwrap().as_str() {
            "other-image" => security::verify_server_refusal(pid),
            "lower-integrity" => {
                // Connect as an authorized peer. The server reads the request before
                // checking the client's current token, so no timing race is needed.
                let pipe = Endpoint::test(pid).open().unwrap();
                security::lower_child_integrity();
                security::assert_status_refused(&pipe);
            }
            "observed" => {
                let query = Query::Explain {
                    pid: NonZeroU32::new(42).unwrap(),
                };
                let response = exchange(&Endpoint::test(pid), query).unwrap();
                assert_eq!(response["outcome"], "ok");
                assert_eq!(response["process"]["pid"], 42);
                assert_eq!(
                    response["process"]["evidence"],
                    json!({
                        "state": "observed",
                        "creation_time_100ns": CREATED.to_string(),
                        "app_suspension_claim": true,
                        "adaptive_restraint": null
                    })
                );
                println!("generation confirmed");
                return;
            }
            "same" => {
                let server = Endpoint::test(pid);
                let status = exchange(&server, Query::Status).unwrap();
                assert_eq!(status["outcome"], "ok");
                assert!(status["status"]["generation"].is_number());
                assert_eq!(status["status"]["observed_age_ms"], Value::Null);
                println!("status received");
                return;
            }
            _ => panic!("unknown test peer"),
        }
        assert_eq!(
            Endpoint::test(pid).open().unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        println!("peer denied");
        return;
    }

    let runtime = Arc::new(RuntimeHandle::idle_for_report_test());
    let endpoint = || Endpoint::test(process::id());
    let listener = Listener::bind(endpoint(), Arc::downgrade(&runtime)).unwrap();
    assert!(endpoint().bind().is_err());
    security::verify_descriptor(&listener.server.upgrade().unwrap().pipe);
    let exe = std::env::current_exe().unwrap();
    let peer = |path: &std::path::Path, case: &str| {
        Command::new(path)
        .args(["--exact", "cli::resident::tests::local_reader_connects_across_processes_and_shutdown_cancels_idle_input", "--nocapture"])
        .env(PARENT, process::id().to_string())
        .env(CASE, case)
        .creation_flags(CREATE_NO_WINDOW)
        .output().unwrap()
    };
    let other = exe.with_file_name(format!("winderust-cli-peer-{}.exe", process::id()));
    std::fs::hard_link(&exe, &other).unwrap();
    let different_image = peer(&other, "other-image");
    std::fs::remove_file(other).unwrap();
    for denied in [different_image, peer(&exe, "lower-integrity")] {
        assert!(
            denied.status.success()
                && String::from_utf8_lossy(&denied.stdout).contains("peer denied"),
            "{denied:?}"
        );
    }
    runtime.publish_suspension_for_report_test(42, CREATED);
    for (case, marker) in [
        ("same", "status received"),
        ("observed", "generation confirmed"),
    ] {
        let result = peer(&exe, case);
        assert!(
            result.status.success() && String::from_utf8_lossy(&result.stdout).contains(marker),
            "{result:?}"
        );
    }
    let connect = || {
        let deadline = Instant::now() + DEADLINE;
        loop {
            match endpoint().open() {
                Err(e)
                    if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32)
                        && Instant::now() < deadline =>
                {
                    thread::sleep(Duration::from_millis(5))
                }
                result => break result.unwrap(),
            }
        }
    };
    drop(connect());
    let oversized = connect();
    pipe::transfer(
        &oversized,
        None,
        Some(Instant::now() + DEADLINE),
        Operation::Write(&[0; 129]),
    )
    .unwrap();
    drop(oversized);
    let read = |client: OwnedHandle, query: Query| -> Value {
        let deadline = Some(Instant::now() + DEADLINE);
        let request = query.encode().unwrap();
        pipe::transfer(&client, None, deadline, Operation::Write(&request)).unwrap();
        let mut data = [0; MAX_REPLY];
        let n = pipe::transfer(&client, None, deadline, Operation::Read(&mut data)).unwrap();
        let reply = serde_json::from_slice(&data[..n]).unwrap();
        assert!(valid_response(&query, &reply));
        reply
    };
    let explain = |pid| Query::Explain {
        pid: NonZeroU32::new(pid).unwrap(),
    };
    let report = read(connect(), explain(1));
    assert_eq!(report["outcome"], "unavailable");
    assert_eq!(report["process"]["pid"], 1);
    // A silent client cannot reserve the only slot indefinitely.
    let silent = connect();
    let error = pipe::transfer(
        &silent,
        None,
        Some(Instant::now() + DEADLINE * 2),
        Operation::Read(&mut [0; 1]),
    )
    .unwrap_err();
    assert!(
        error.kind() == io::ErrorKind::BrokenPipe
            || error.raw_os_error()
                == Some(windows_sys::Win32::Foundation::ERROR_PIPE_NOT_CONNECTED as i32),
        "{error}"
    );
    drop(silent);
    // Intake may close after a client connects but before it asks for published evidence.
    let connected = connect();
    assert_rejected_writes_leave_pipe_unused(&connected);
    runtime.request_session_end();
    for response in [read(connected, Query::Status), read(connect(), explain(42))] {
        assert_eq!(
            response,
            json!({"protocol_version":1,"request_id":1,"outcome":"unavailable"})
        );
    }
    let idle = connect();
    assert_eq!(
        endpoint().open().unwrap_err().raw_os_error(),
        Some(ERROR_PIPE_BUSY as i32)
    );
    listener.finish().unwrap();
    assert!(endpoint().open().is_err());
    drop(idle);
    let waiting = Listener::bind(endpoint(), Arc::downgrade(&runtime)).unwrap();
    waiting.finish().unwrap();
    writeln!(io::stdout().lock(), "cli-native elevated={} dacl=verified image=denied lower-integrity=denied same=accepted idle=expired shutdown=confirmed generation=exact changed-integrity=denied", security::elevated()).unwrap();
}

fn assert_rejected_writes_leave_pipe_unused(client: &OwnedHandle) {
    let stopped = AtomicBool::new(true);
    let write = |stop, deadline| {
        pipe::transfer(client, stop, deadline, Operation::Write(b"not a query"))
            .unwrap_err()
            .kind()
    };
    assert_eq!(write(Some(&stopped), None), io::ErrorKind::Interrupted);
    assert_eq!(write(None, Some(Instant::now())), io::ErrorKind::TimedOut);
}

#[test]
#[ignore = "freezes only a disposable child in an interactive Windows test session"]
fn native_explain_tracks_manual_suspension() {
    use crate::{application::settings::RuntimeSettingsSnapshot, foreground};
    use std::{fs, io::Read, path::PathBuf, process::Stdio};

    struct Image(PathBuf);
    impl Drop for Image {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }
    struct Worker(process::Child);
    impl Drop for Worker {
        fn drop(&mut self) {
            if !matches!(self.0.try_wait(), Ok(Some(_))) {
                let _ = self.0.kill();
                let deadline = Instant::now() + DEADLINE;
                while Instant::now() < deadline && matches!(self.0.try_wait(), Ok(None)) {
                    thread::sleep(Duration::from_millis(10));
                }
            }
        }
    }

    const CASE: &str = "control::instance_limits::tests::native_worker";
    let exe = std::env::current_exe().unwrap();
    let path = exe.with_file_name(format!("cli-suspension-{}.exe", process::id()));
    fs::hard_link(exe, &path).unwrap();
    let image = Image(path);
    let mut child = Worker(
        Command::new(&image.0)
            .args(["--ignored", "--exact", CASE])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let target = foreground::capture_process_action_target(child.0.id(), &image.0, false).unwrap();
    let mut settings = crate::config::Settings::default();
    settings.general.allow_cross_session_process_control = false;
    let runtime = Arc::new(RuntimeHandle::start(&RuntimeSettingsSnapshot {
        value: Arc::new(settings),
        runtime_revision: Default::default(),
        persisted_revision: Default::default(),
    }));
    let endpoint = Endpoint::test(process::id());
    let listener = Listener::bind(Endpoint::test(process::id()), Arc::downgrade(&runtime)).unwrap();
    let change = |suspend| {
        let batch = runtime
            .request_app_suspension_process_action(vec![Ok(target.clone())], suspend)
            .unwrap()
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        assert_eq!(batch.results, [Ok(())]);
    };
    let explain = |expected: &str| {
        // The controller can acknowledge the command before the snapshot is published.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let query = Query::Explain {
                pid: NonZeroU32::new(target.id).unwrap(),
            };
            match exchange(&endpoint, query) {
                Ok(mut reply) if reply["outcome"] == expected => return reply["process"].take(),
                Err(e) if e.raw_os_error() != Some(ERROR_PIPE_BUSY as i32) => panic!("{e}"),
                other => assert!(
                    Instant::now() < deadline,
                    "Expected {expected}, got {other:?}"
                ),
            }
            thread::sleep(Duration::from_millis(20));
        }
    };

    change(true);
    let held = explain("ok");
    assert_eq!(held["pid"], target.id);
    assert_eq!(held["evidence"]["app_suspension_claim"], true);
    assert_eq!(
        held["evidence"]["creation_time_100ns"],
        target.creation_time.to_string()
    );
    assert_eq!(held["evidence"]["adaptive_restraint"], Value::Null);

    // This worker exits on EOF. It must remain alive until the job is thawed.
    drop(child.0.stdin.take());
    thread::sleep(Duration::from_millis(200));
    assert!(child.0.try_wait().unwrap().is_none());
    change(false);
    let released = explain("unavailable");
    assert_eq!(released["pid"], target.id);
    assert_eq!(released["evidence"], json!({"state":"unavailable"}));
    assert!(released["generation"].as_u64().unwrap() > held["generation"].as_u64().unwrap());
    let deadline = Instant::now() + Duration::from_secs(5);
    while child.0.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "Child did not resume");
        thread::sleep(Duration::from_millis(20));
    }
    assert!(child.0.try_wait().unwrap().unwrap().success());
    let mut output = String::new();
    child
        .0
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut output)
        .unwrap();
    assert!(output.contains(&format!("{CASE} ... ok")), "{output}");
    listener.finish().unwrap();
    runtime.shutdown().unwrap();
    println!("cli-claim manual=verified generation=exact release=unavailable child=exited");
}
