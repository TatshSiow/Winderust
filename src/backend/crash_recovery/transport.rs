//! One ordered recovery pipe with a bounded caller wait and fail-closed delivery.
use std::{
    io::{BufRead, Write},
    sync::{
        atomic::{AtomicBool, AtomicU8, Ordering},
        mpsc, Arc,
    },
    time::Duration,
};

use super::{RecoveryCommand, RecoveryDiagnostic, Report};
use crate::action_log::MUTATION_RECOVERY_BLOCKED;

#[derive(Debug)]
pub(super) enum RecoveryTransportError {
    Rejected(String),
    Uncertain(String),
}

impl RecoveryCommand {
    // Keep only the operation and a numeric correlation ID. Full commands may
    // contain executable paths, job names and process settings.
    fn diagnostic_key(&self) -> (&'static str, Option<u64>) {
        match self {
            Self::Begin { id, .. } => ("Begin intent", Some(*id)),
            Self::Commit { id } => ("Commit intent", Some(*id)),
            Self::Cancel { id } => ("Cancel intent", Some(*id)),
            Self::ForgetProcess { process_id, .. } => {
                ("Forget process PID", Some((*process_id).into()))
            }
            Self::ForgetThreadPriority { thread_id, .. } => {
                ("Forget Thread Priority TID", Some((*thread_id).into()))
            }
            Self::ForgetThreadSuspension { thread_id, .. } => {
                ("Forget thread suspension TID", Some((*thread_id).into()))
            }
            Self::ForgetPowerPlan => ("Forget power plan", None),
            Self::ForgetJob { .. } => ("Forget job", None),
        }
    }
}

// One in-flight command per connection. This observation never decides
// whether a command succeeded or whether a later command may proceed.
#[derive(Debug, Default)]
struct TransportProgress(AtomicU8);

impl TransportProgress {
    const QUEUED: u8 = 0;
    const ENCODING: u8 = 1;
    const WRITING: u8 = 2;
    const READING: u8 = 3;
    const RETURNING: u8 = 4;

    fn mark(&self, stage: u8) {
        self.0.store(stage, Ordering::Relaxed);
    }

    fn last_stage(&self) -> &'static str {
        match self.0.load(Ordering::Relaxed) {
            Self::QUEUED => "queued for transport",
            Self::ENCODING => "encoding command",
            Self::WRITING => "writing command to helper",
            Self::READING => "reading helper reply",
            Self::RETURNING => "returning result to caller",
            _ => "unknown transport stage",
        }
    }
}

pub(super) type RecoveryRequest = (
    RecoveryCommand,
    mpsc::SyncSender<Result<(), RecoveryTransportError>>,
);

#[derive(Debug)]
pub(super) struct RecoveryTransport {
    requests: mpsc::Sender<RecoveryRequest>,
    pub(super) report: Report,
    progress: Arc<TransportProgress>,
    pub(super) failed: Option<String>,
    // Only the installed runtime publishes failures. Isolated helpers own
    // independent transports and must never pause the application.
    pub(super) blocked: Option<&'static AtomicBool>,
    timeout: Duration,
}

impl RecoveryTransport {
    #[cfg(test)]
    pub(super) fn with_test_channel(
        requests: mpsc::Sender<RecoveryRequest>,
        timeout: Duration,
    ) -> Self {
        Self {
            requests,
            progress: Arc::default(),
            report: |_| {},
            failed: None,
            blocked: None,
            timeout,
        }
    }

    pub(super) fn start(
        mut stdin: impl Write + Send + 'static,
        mut stdout: impl BufRead + Send + 'static,
        timeout: Duration,
        report: Report,
    ) -> Result<Self, String> {
        let (requests, incoming) = mpsc::channel::<RecoveryRequest>();
        let mut buffers = RecoveryBuffers::default();
        let progress = Arc::clone(&buffers.progress);
        std::thread::Builder::new()
            .name("recovery-transport".into())
            .spawn(move || {
                for (command, response) in incoming {
                    let result = buffers.send_command(&mut stdin, &mut stdout, &command);
                    buffers.progress.mark(TransportProgress::RETURNING);
                    if let Err(mpsc::SendError(late)) = response.send(result) {
                        let message = match late {
                            Ok(()) => {
                                "Caller stopped waiting before delivery of a successful reply."
                            }
                            Err(RecoveryTransportError::Rejected(_)) => {
                                "Caller stopped waiting before delivery of a rejection."
                            }
                            Err(RecoveryTransportError::Uncertain(_)) => {
                                "Caller stopped waiting before delivery of a transport error."
                            }
                        };
                        report(RecoveryDiagnostic::LateResult(message));
                    }
                }
                // Keep the pipes open after an uncertain reply until the runtime ends.
                // Closing stdin earlier could start recovery while controllers still own changes.
            })
            .map_err(|error| format!("Failed to start recovery transport: {error}"))?;
        Ok(Self {
            requests,
            progress,
            report,
            failed: None,
            blocked: None,
            timeout,
        })
    }

    pub(super) fn block(&mut self, reason: impl FnOnce() -> String) -> &String {
        self.failed.get_or_insert_with(|| {
            if let Some(blocked) = self.blocked {
                blocked.store(true, Ordering::Relaxed);
            }
            reason()
        })
    }

    pub(super) fn send(&mut self, command: RecoveryCommand) -> Result<(), String> {
        if self.failed.is_some() {
            // The first command reports the cause. Subsequent attempts never
            // reach the helper and share the log's deduplicated blocked reason.
            return Err(MUTATION_RECOVERY_BLOCKED.to_owned());
        }
        let (operation, id) = command.diagnostic_key();
        self.progress.mark(TransportProgress::QUEUED);
        let (response, received) = mpsc::sync_channel(1);
        let result = if self.requests.send((command, response)).is_err() {
            Err(RecoveryTransportError::Uncertain(
                "Recovery transport stopped.".into(),
            ))
        } else {
            match received.recv_timeout(self.timeout) {
                Ok(result) => result,
                Err(error) => {
                    let stage = self.progress.last_stage();
                    drop(received);
                    let id = id.map_or_else(String::new, |id| format!(" {id}"));
                    Err(RecoveryTransportError::Uncertain(format!(
                        "Recovery watchdog acknowledgement unavailable for {operation}{id}: {error}. Last observed stage: {stage}. Reply limit: {} ms.",
                        self.timeout.as_millis()
                    )))
                }
            }
        };
        match result {
            Ok(()) => Ok(()),
            Err(RecoveryTransportError::Rejected(error)) => Err(error),
            Err(RecoveryTransportError::Uncertain(error)) => {
                let error = format!("{error} Command outcome is unknown; further recovery commands are blocked and outstanding recovery ownership is retained.");
                self.block(|| error.clone());
                (self.report)(RecoveryDiagnostic::Uncertain(&error));
                Err(error)
            }
        }
    }
}

#[derive(Default)]
pub(super) struct RecoveryBuffers {
    progress: Arc<TransportProgress>,
    frame: Vec<u8>,
    reply: String,
}

impl RecoveryBuffers {
    pub(super) fn send_command(
        &mut self,
        stdin: &mut impl Write,
        stdout: &mut impl BufRead,
        command: &RecoveryCommand,
    ) -> Result<(), RecoveryTransportError> {
        // Finish serialization before touching the pipe. One frame still requires one acknowledgement.
        self.progress.mark(TransportProgress::ENCODING);
        self.frame.clear();
        serde_json::to_writer(&mut self.frame, command).map_err(|error| {
            RecoveryTransportError::Rejected(format!(
                "Failed to serialize crash recovery state: {error}"
            ))
        })?;
        self.frame.push(b'\n');
        self.progress.mark(TransportProgress::WRITING);
        stdin
            .write_all(&self.frame)
            .and_then(|()| stdin.flush())
            .map_err(|error| {
                RecoveryTransportError::Uncertain(format!(
                    "Failed to update the recovery watchdog: {error}"
                ))
            })?;
        self.reply.clear();
        self.progress.mark(TransportProgress::READING);
        stdout.read_line(&mut self.reply).map_err(|error| {
            RecoveryTransportError::Uncertain(format!(
                "Failed to read the recovery watchdog response: {error}"
            ))
        })?;
        match self.reply.trim_end() {
            "ok" => Ok(()),
            response if response.starts_with("error:") => {
                Err(RecoveryTransportError::Rejected(response[6..].to_owned()))
            }
            response => Err(RecoveryTransportError::Uncertain(format!(
                "Invalid recovery watchdog response: {response}"
            ))),
        }
    }
}
