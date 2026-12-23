use super::*;

fn warning() -> Record {
    Record::new(
        "ERROR",
        "interrupt_timing.capture.finish_unconfirmed",
        "pending",
    )
}

fn confirm(record: Arc<Record>, done: SyncSender<io::Result<()>>) -> io::Result<()> {
    assert_eq!(record.name, warning().name);
    assert_eq!(record.message, "pending");
    done.try_send(Ok(())).unwrap();
    Ok(())
}

#[test]
fn failed_write_is_not_acknowledged_by_a_successful_barrier() {
    let writer = start_writer(
        |_, critical| {
            assert!(critical);
            Err(io::ErrorKind::PermissionDenied.into())
        },
        || {},
    )
    .unwrap();
    assert_eq!(
        deliver(Some(&writer), warning(), confirm),
        Delivery::Fallback(Failure::Write(io::ErrorKind::PermissionDenied))
    );
    assert_eq!(flush(&writer), Ok(()));
    let success = start_writer(|_, _| Ok(()), || {}).unwrap();
    assert_eq!(
        deliver(Some(&success), warning(), |_, _| panic!(
            "unexpected fallback"
        )),
        Delivery::Primary
    );
}

#[test]
fn full_and_disconnected_queues_still_use_the_independent_sink() {
    let (writer, reader) = mpsc::sync_channel(1);
    writer.try_send(Command::Record(warning())).unwrap();
    assert_eq!(
        deliver(Some(&writer), warning(), confirm),
        Delivery::Fallback(Failure::Full)
    );
    drop(reader);
    assert_eq!(flush(&writer), Err(Failure::Disconnected));
    assert_eq!(
        deliver(Some(&writer), warning(), confirm),
        Delivery::Fallback(Failure::Disconnected)
    );
    assert_eq!(
        deliver(None, warning(), confirm),
        Delivery::Fallback(Failure::Disconnected)
    );
}

#[test]
fn missing_receipt_and_failed_fallback_remain_unconfirmed() {
    let (writer, reader) = mpsc::sync_channel(1);
    let thread = std::thread::spawn(move || drop(reader.recv().unwrap()));
    assert_eq!(
        deliver(Some(&writer), warning(), |_, _| Err(
            io::ErrorKind::Other.into()
        )),
        Delivery::Unconfirmed {
            primary: Failure::Disconnected,
            fallback: Failure::Spawn(io::ErrorKind::Other)
        }
    );
    thread.join().unwrap();
    assert_eq!(
        deliver(None, warning(), |_, _| Ok(())),
        Delivery::Unconfirmed {
            primary: Failure::Disconnected,
            fallback: Failure::Disconnected
        }
    );
    assert_eq!(
        deliver(None, warning(), |_, done| {
            done.try_send(Err(io::ErrorKind::PermissionDenied.into()))
                .unwrap();
            Ok(())
        }),
        Delivery::Unconfirmed {
            primary: Failure::Disconnected,
            fallback: Failure::Write(io::ErrorKind::PermissionDenied)
        }
    );
}

#[test]
fn blocked_sinks_share_a_deadline_and_late_receipts_cannot_confirm_a_different_warning() {
    let (writer, reader) = mpsc::sync_channel(2);
    let (keep, late) = mpsc::sync_channel(1);
    let start = Instant::now();
    assert_eq!(
        deliver(Some(&writer), warning(), |_, done| {
            keep.try_send(done).unwrap();
            Ok(())
        }),
        Delivery::Unconfirmed {
            primary: Failure::Timeout,
            fallback: Failure::Timeout
        }
    );
    assert!(start.elapsed() < Duration::from_secs(2));
    let Command::Critical(_, ack) = reader.try_recv().unwrap() else {
        panic!("wrong command")
    };
    assert!(ack.try_send(Ok(())).is_err());
    assert!(late.try_recv().unwrap().try_send(Ok(())).is_err());
    assert_eq!(
        deliver(Some(&writer), warning(), confirm),
        Delivery::Fallback(Failure::Timeout)
    );
}

#[test]
fn success_cannot_mask_an_in_flight_or_failed_warning() {
    let pending = AtomicUsize::new(0);
    track_confirmation(&pending, || {
        track_confirmation(&pending, || true);
        assert_eq!(pending.load(Ordering::Acquire), 1);
        true
    });
    assert_eq!(pending.load(Ordering::Acquire), 0);
    track_confirmation(&pending, || false);
    track_confirmation(&pending, || true);
    assert_eq!(pending.load(Ordering::Acquire), 1);
}

#[test]
fn exclusive_locks_preserve_shutdown_warning_or_report_uncertainty() {
    use crate::application::diagnostics as client;
    use std::os::windows::fs::OpenOptionsExt;

    const CHILD: &str = "WINDERUST_TEST_SHUTDOWN_DELIVERY";
    let executable = std::env::current_exe().unwrap();
    let name = format!("winderust-shutdown-test-{}", std::process::id());
    let primary = executable.with_file_name(format!("{name}.log"));
    let fallback = primary.with_extension("shutdown.log");
    if std::env::var_os(CHILD).is_none() {
        let child = std::process::Command::new(&executable)
            .args([
                "--exact",
                std::thread::current().name().unwrap(),
                "--nocapture",
            ])
            .env(CHILD, "1")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let path = executable.with_file_name(format!("winderust-shutdown-test-{}.log", child.id()));
        let output = child.wait_with_output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let fallback = path.with_extension("shutdown.log");
        let persisted = fs::read_to_string(&fallback).unwrap();
        assert_eq!(
            persisted
                .matches("event=interrupt_timing.capture.finish_unconfirmed unverified cleanup")
                .count(),
            1
        );
        assert!(!persisted.contains("both locked"));
        fs::remove_file(path).unwrap();
        fs::remove_file(fallback).unwrap();
        return;
    }
    let lock = |path: &Path| {
        OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(path)
            .unwrap()
    };
    assert!(!primary.exists() && !fallback.exists());
    initialize(&name);
    finish();
    let locked = lock(&primary);
    client::event("test.ordinary", "ordinary");
    client::shutdown_warning(warning().name, "unverified cleanup");
    assert!(shutdown_warnings_confirmed());
    assert!(client::take_write_warning());
    let persisted = fs::read_to_string(&fallback).unwrap();
    assert_eq!(
        persisted
            .matches("event=interrupt_timing.capture.finish_unconfirmed unverified cleanup")
            .count(),
        1
    );
    assert!(!persisted.contains("test.ordinary"));
    let second_lock = lock(&fallback);
    client::shutdown_warning("interrupt_timing.capture.finish_failed", "both locked");
    finish();
    assert!(!shutdown_warnings_confirmed());
    assert!(client::take_write_warning());
    drop((locked, second_lock));
    client::shutdown_warning("test.recovered", "primary writable");
    finish();
    assert!(
        !shutdown_warnings_confirmed(),
        "lost warning must remain unconfirmed"
    );
    // A slow successful primary sync may also leave test.recovered in the fallback.
    assert!(fs::read_to_string(&fallback)
        .unwrap()
        .starts_with(&persisted));
    let log = fs::read_to_string(&primary).unwrap();
    assert!(log.contains("event=test.recovered primary writable"));
    assert!(!log.contains("both locked"));
}
