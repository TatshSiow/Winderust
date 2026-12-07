use std::{
    backtrace::Backtrace,
    fmt::{self, Display},
    fs::{self, OpenOptions},
    io::{self, Write},
    path::Path,
    sync::{
        mpsc::{self, SyncSender},
        OnceLock,
    },
    time::Duration,
};

use jiff::{tz::Offset, Timestamp};

use crate::platform::windows::local_clock::rfc3339_fraction_digits;

const MAX_LOG_BYTES: u64 = 1024 * 1024;
const MAX_RECORD_BYTES: usize = 64 * 1024;
const QUEUE_CAPACITY: usize = 32;
const FLUSH_TIMEOUT: Duration = Duration::from_millis(200);
static LOG: OnceLock<SyncSender<Command>> = OnceLock::new();

enum Command {
    Record(Record),
    Flush(SyncSender<()>),
}

struct Record {
    captured_at: Timestamp,
    level: &'static str,
    name: &'static str,
    message: String,
    native_code: Option<u32>,
    truncated: bool,
}

impl Record {
    fn new(level: &'static str, name: &'static str, message: impl Display) -> Self {
        let mut text = BoundedMessage(String::new());
        let truncated = fmt::write(&mut text, format_args!("{message}")).is_err();
        Self {
            captured_at: Timestamp::now(),
            level,
            name,
            message: text.0,
            native_code: None,
            truncated,
        }
    }
}

struct BoundedMessage(String);

impl fmt::Write for BoundedMessage {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let remaining = MAX_RECORD_BYTES - self.0.len();
        let end = text.floor_char_boundary(remaining);
        self.0.push_str(&text[..end]);
        if end < text.len() {
            return Err(fmt::Error);
        }
        Ok(())
    }
}

pub(crate) fn initialize(name: &str) {
    let path = match std::env::current_exe() {
        Ok(path) => path.with_file_name(format!("{name}.log")),
        Err(error) => {
            eprintln!("Cannot locate diagnostic log: {error}");
            return;
        }
    };
    let writer = match start_writer(move |record| append_record(&path, record)) {
        Ok(writer) => writer,
        Err(error) => {
            eprintln!("Cannot start diagnostic writer: {error}");
            return;
        }
    };
    if LOG.set(writer).is_err() {
        return;
    }
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic| {
        record(
            "PANIC",
            "application.runtime.panicked",
            format_args!("{panic}\n{}", Backtrace::force_capture()),
            None,
        );
        // Best effort only: a stalled writer must not prevent panic handling.
        finish();
        previous(panic);
    }));
    record(
        "START",
        "application.lifecycle.started",
        format_args!(
            "Winderust {} ({}, {})",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS,
            std::env::consts::ARCH
        ),
        None,
    );
}

fn start_writer(
    mut write: impl FnMut(&Record) -> io::Result<()> + Send + 'static,
) -> io::Result<SyncSender<Command>> {
    let (sender, receiver) = mpsc::sync_channel(QUEUE_CAPACITY);
    std::thread::Builder::new()
        .name("winderust-diagnostics".into())
        .spawn(move || {
            while let Ok(command) = receiver.recv() {
                match command {
                    Command::Record(record) => {
                        if let Err(error) = write(&record) {
                            eprintln!("Cannot write diagnostic log: {error}");
                        }
                    }
                    Command::Flush(done) => {
                        let _ = done.try_send(());
                    }
                }
            }
        })?;
    Ok(sender)
}

pub(crate) fn error(name: &'static str, message: impl Display) {
    record("ERROR", name, message, None);
}

pub(crate) fn event(name: &'static str, message: &'static str) {
    record("INFO", name, message, None);
}

pub(crate) fn native_error(name: &'static str, message: &'static str, code: u32) {
    record("ERROR", name, message, Some(code));
}

fn record(level: &'static str, name: &'static str, message: impl Display, code: Option<u32>) {
    let Some(log) = LOG.get() else { return };
    let mut record = Record::new(level, name, message);
    record.native_code = code;
    // Drop new records when full/disconnected; never wait for capacity or disk I/O.
    let _ = log.try_send(Command::Record(record));
}

/// Called only at process exit or panic, never on recovery/UI submission paths.
/// No writer join: disk stalls must not hold the process open indefinitely.
pub(crate) fn finish() {
    if let Some(log) = LOG.get() {
        flush(log);
    }
}

fn flush(log: &SyncSender<Command>) {
    let (done, received) = mpsc::sync_channel(1);
    if log.try_send(Command::Flush(done)).is_ok() {
        let _ = received.recv_timeout(FLUSH_TIMEOUT);
    }
}

fn append_record(path: &Path, record: &Record) -> io::Result<()> {
    let suffix = if record.truncated {
        "\n[truncated]\n"
    } else {
        "\n"
    };
    let timestamp = record.captured_at.display_with_offset(Offset::UTC);
    let precision = rfc3339_fraction_digits(record.captured_at);
    let mut line = format!(
        "{timestamp:.precision$} [{}] pid={} event={}",
        record.level,
        std::process::id(),
        record.name,
    );
    if let Some(code) = record.native_code {
        use fmt::Write;
        write!(line, " error.code={code:#010x}").expect("writing to String cannot fail");
    }
    line.push(' ');
    line.push_str(&record.message);
    line.push_str(suffix);
    let size = match fs::metadata(path) {
        Ok(metadata) => metadata.len(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => 0,
        Err(error) => return Err(error),
    };
    if size + line.len() as u64 > MAX_LOG_BYTES {
        let backup = path.with_extension("previous.log");
        match fs::remove_file(&backup) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        fs::rename(path, backup)?;
    }
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(line.as_bytes())?;
    file.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stalled_writer_keeps_submission_bounded_and_flush_has_a_deadline() {
        let (started, observed) = mpsc::sync_channel(1);
        let (release, blocked) = mpsc::sync_channel(1);
        let writer = start_writer(move |_| {
            let _ = started.try_send(());
            let _ = blocked.recv_timeout(Duration::from_secs(5));
            Ok(())
        })
        .unwrap();
        writer
            .try_send(Command::Record(Record::new("INFO", "test.queued", "first")))
            .unwrap();
        observed.recv_timeout(Duration::from_secs(2)).unwrap();
        // Even a queued flush returns while the sink remains blocked.
        let before = std::time::Instant::now();
        flush(&writer);
        assert!(before.elapsed() < Duration::from_secs(2));
        for _ in 1..QUEUE_CAPACITY {
            writer
                .try_send(Command::Record(Record::new(
                    "INFO",
                    "test.queued",
                    "queued",
                )))
                .unwrap();
        }
        assert!(matches!(
            writer.try_send(Command::Record(Record::new(
                "INFO",
                "test.queued",
                "overflow"
            ))),
            Err(mpsc::TrySendError::Full(_))
        ));
        flush(&writer); // A full queue is also nonblocking.
        release.send(()).unwrap();
        drop(release);
        drop(writer);
    }

    #[test]
    fn write_failures_do_not_prevent_later_records_or_flush() {
        let (seen, records) = mpsc::channel();
        let writer = start_writer(move |record| {
            seen.send(record.message.clone()).unwrap();
            Err(io::Error::new(io::ErrorKind::PermissionDenied, "fixture"))
        })
        .unwrap();
        for message in ["first", "second"] {
            writer
                .try_send(Command::Record(Record::new("INFO", "test.write", message)))
                .unwrap();
        }
        flush(&writer);
        assert_eq!(
            records.recv_timeout(Duration::from_secs(2)).unwrap(),
            "first"
        );
        assert_eq!(
            records.recv_timeout(Duration::from_secs(2)).unwrap(),
            "second"
        );
    }

    #[test]
    fn panic_hook_persists_a_report_in_a_disposable_test_process() {
        const CHILD: &str = "WINDERUST_DIAGNOSTIC_TEST";
        if let Ok(name) = std::env::var(CHILD) {
            initialize(&name);
            panic!("diagnostic panic fixture");
        }
        let name = format!("winderust-panic-test-{}", std::process::id());
        let executable = std::env::current_exe().unwrap();
        let output = std::process::Command::new(&executable)
            .args(["--exact", "backend::diagnostics::tests::panic_hook_persists_a_report_in_a_disposable_test_process", "--nocapture"])
            .env(CHILD, &name)
            .output()
            .unwrap();
        assert!(!output.status.success());
        let path = executable.with_file_name(format!("{name}.log"));
        let log = fs::read_to_string(&path).unwrap();
        assert!(log.contains(env!("CARGO_PKG_VERSION")));
        assert!(log.contains("[PANIC]"));
        assert!(log.contains("event=application.runtime.panicked"));
        assert!(log.contains("diagnostic panic fixture"));
        assert!(log.contains("diagnostics.rs"));
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn diagnostics_bound_unicode_records_and_retain_one_backup() {
        let dir =
            std::env::temp_dir().join(format!("winderust-diagnostics-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("test.log");
        fs::write(&path, vec![b'x'; MAX_LOG_BYTES as usize]).unwrap();
        let backup = path.with_extension("previous.log");
        fs::write(&backup, "old backup").unwrap();
        let message = format!("a{}", "\u{1f980}".repeat(MAX_RECORD_BYTES / 4));
        let record = Record::new("ERROR", "test.record", &message);
        assert_eq!(record.message.len(), MAX_RECORD_BYTES - 3);
        append_record(&path, &record).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.starts_with(&format!(
            "{:.precision$} [ERROR] pid={} event=test.record ",
            record.captured_at.display_with_offset(Offset::UTC),
            std::process::id(),
            precision = rfc3339_fraction_digits(record.captured_at),
        )));
        assert!(text.ends_with("[truncated]\n"));
        assert!(text.len() < MAX_RECORD_BYTES + 100);
        assert_eq!(fs::metadata(&backup).unwrap().len(), MAX_LOG_BYTES);
        let mut next = Record::new("ERROR", "test.native_error", "next entry");
        next.native_code = Some(0x8007_0005);
        append_record(&path, &next).unwrap();
        assert!(fs::read_to_string(&path)
            .unwrap()
            .ends_with(" event=test.native_error error.code=0x80070005 next entry\n"));
        fs::remove_file(path).unwrap();
        fs::remove_file(backup).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
