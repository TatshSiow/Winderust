//! A single opt-in, same-logon listener, separate from command admission.
use super::pipe::{self, Endpoint, Operation, DEADLINE, MAX_REPLY};
use crate::runtime::automation::{
    reports::{ProcessEvidence, ReportUnavailable, RestraintEvidence, StatusReport},
    RuntimeHandle,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    io::{self, Write},
    num::NonZeroU32,
    os::windows::io::{AsRawHandle, OwnedHandle},
    process::ExitCode,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Weak,
    },
    thread::{self, JoinHandle},
    time::Instant,
};
use windows_sys::Win32::{
    Foundation::{ERROR_NO_DATA, ERROR_PIPE_BUSY, WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::Threading::WaitForSingleObject,
};

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Query {
    Status,
    Explain { pid: NonZeroU32 },
}

impl Query {
    fn encode(&self) -> io::Result<Vec<u8>> {
        serde_json::to_vec(&(1u8, 1u8, self)).map_err(io::Error::other)
    }
}

fn reply(runtime: &RuntimeHandle, message: &[u8]) -> Value {
    let result = match serde_json::from_slice::<(u8, u8, Query)>(message) {
        Ok((1, 1, Query::Status)) => runtime.try_status_report().map(
            |report| json!({"protocol_version":1,"request_id":1,"outcome":"ok","status":report}),
        ),
        Ok((1, 1, Query::Explain { pid })) => {
            runtime.try_explain_process(pid.get()).map(|report| {
                let outcome = match report.evidence {
                    ProcessEvidence::Observed { .. } => "ok",
                    ProcessEvidence::Ambiguous => "ambiguous",
                    ProcessEvidence::Unavailable => "unavailable",
                    ProcessEvidence::LimitExceeded => "limit_exceeded",
                };
                json!({"protocol_version":1,"request_id":1,"outcome":outcome,"process":report})
            })
        }
        _ => return json!({"protocol_version":1,"request_id":1,"outcome":"invalid_input"}),
    };
    result.unwrap_or_else(|error| {
        let outcome = match error {
            ReportUnavailable::Busy => "busy",
            ReportUnavailable::Stopped => "unavailable",
            ReportUnavailable::Poisoned => "runtime_failed",
        };
        json!({"protocol_version":1,"request_id":1,"outcome":outcome})
    })
}

fn exchange(endpoint: &Endpoint, query: Query) -> io::Result<Value> {
    let deadline = Some(Instant::now() + DEADLINE);
    let pipe = endpoint.open()?;
    let request = query.encode()?;
    if pipe::transfer(&pipe, None, deadline, Operation::Write(&request))? != request.len() {
        return Err(io::ErrorKind::WriteZero.into());
    }
    let mut buffer = [0; MAX_REPLY];
    let n = pipe::transfer(&pipe, None, deadline, Operation::Read(&mut buffer))?;
    let result: Value =
        serde_json::from_slice(&buffer[..n]).map_err(|_| io::ErrorKind::InvalidData)?;
    if !valid_response(&query, &result) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(result)
}

fn valid_response(query: &Query, result: &Value) -> bool {
    if result["protocol_version"] != 1 || result["request_id"] != 1 {
        return false;
    }
    let Some(outcome) = result["outcome"].as_str() else {
        return false;
    };
    // Intake failures have only the protocol header. A published result has one payload.
    match result.as_object().map(|fields| fields.len()) {
        Some(3) => {
            return matches!(
                outcome,
                "unavailable" | "busy" | "invalid_input" | "runtime_failed"
            )
        }
        Some(4) => {}
        _ => return false,
    }
    let Query::Explain { pid } = query else {
        let status = &result["status"];
        if outcome != "ok" || status.get("observed_age_ms") != Some(&Value::Null) {
            return false;
        }
        // Serde also accepts positional structs and omitted optional fields on input.
        return StatusReport::deserialize(status)
            .and_then(serde_json::to_value)
            .is_ok_and(|published| published == *status);
    };
    let process = &result["process"];
    if process["pid"] != pid.get()
        || !process["generation"].is_u64()
        || process.get("observed_age_ms") != Some(&Value::Null)
        || process.as_object().is_none_or(|fields| fields.len() != 4)
    {
        return false;
    }
    let evidence = &process["evidence"];
    match outcome {
        "ok" => {
            let Some(suspended) = evidence["app_suspension_claim"].as_bool() else {
                return false;
            };
            evidence.as_object().is_some_and(|fields| fields.len() == 4)
                && evidence["state"] == "observed"
                && match evidence.get("adaptive_restraint") {
                    Some(Value::Null) => suspended,
                    Some(value @ Value::String(_)) => RestraintEvidence::deserialize(value).is_ok(),
                    _ => false,
                }
                && evidence["creation_time_100ns"].as_str().is_some_and(|v| {
                    v.bytes().all(|b| b.is_ascii_digit())
                        && v.parse::<std::num::NonZeroU64>().is_ok()
                })
        }
        "unavailable" | "ambiguous" | "limit_exceeded" => {
            evidence["state"] == outcome
                && evidence.as_object().is_some_and(|fields| fields.len() == 1)
        }
        _ => false,
    }
}

pub(super) fn query(command: Query, out: &mut impl Write, err: &mut impl Write) -> ExitCode {
    let result = Endpoint::local().and_then(|endpoint| exchange(&endpoint, command));
    let (code, reason) = match result {
        Ok(report) => {
            if writeln!(out, "{report}")
                .and_then(|()| out.flush())
                .is_err()
            {
                let _ = writeln!(err, "output_failed: redirect stdout to a writable stream");
                return ExitCode::from(7);
            }
            match report["outcome"].as_str() {
                Some("ok") => return ExitCode::SUCCESS,
                Some("unavailable" | "limit_exceeded") => {
                    (3, "unavailable: no conclusive published evidence")
                }
                Some("ambiguous") => (5, "ambiguous: conflicting published evidence"),
                Some("busy") => (6, "busy: runtime is updating"),
                Some("invalid_input") => (2, "invalid_input: unsupported request"),
                _ => (7, "runtime_failed: no valid result"),
            }
        }
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => (
            4,
            "denied: the workspace must use the same executable, logon and integrity",
        ),
        Err(e)
            if e.kind() == io::ErrorKind::TimedOut
                || e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) =>
        {
            (6, "busy: listener busy or timed out")
        }
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::BrokenPipe
            ) =>
        {
            (
                3,
                "unavailable: start the workspace with --enable-read-only-cli",
            )
        }
        Err(_) => (7, "query_failed: could not verify a complete response"),
    };
    let _ = writeln!(err, "{reason}");
    ExitCode::from(code)
}

pub(crate) struct Listener {
    server: Weak<pipe::Server>,
    worker: JoinHandle<io::Result<()>>,
}

impl Listener {
    pub(crate) fn start(runtime: &Arc<RuntimeHandle>) -> io::Result<Self> {
        Self::bind(Endpoint::local()?, Arc::downgrade(runtime))
    }

    fn bind(endpoint: Endpoint, runtime: Weak<RuntimeHandle>) -> io::Result<Self> {
        let owner = Arc::new(pipe::Server {
            pipe: endpoint.bind()?,
            stop: AtomicBool::new(false),
        });
        let server = Arc::downgrade(&owner);
        let worker = thread::Builder::new()
            .name("cli-read-only".into())
            .spawn(move || listen(&endpoint, &owner, runtime))?;
        Ok(Self { server, worker })
    }

    pub(crate) fn finish(self) -> io::Result<()> {
        if let Some(server) = self.server.upgrade() {
            server.cancel()?;
        }
        // SAFETY: the join handle owns the thread handle throughout this bounded wait.
        match unsafe {
            WaitForSingleObject(self.worker.as_raw_handle(), DEADLINE.as_millis() as u32)
        } {
            WAIT_OBJECT_0 => self
                .worker
                .join()
                .map_err(|_| io::Error::other("CLI listener panicked"))?,
            WAIT_TIMEOUT => Err(io::ErrorKind::TimedOut.into()),
            _ => Err(io::Error::last_os_error()),
        }
    }
}

fn listen(
    endpoint: &Endpoint,
    server: &pipe::Server,
    runtime: Weak<RuntimeHandle>,
) -> io::Result<()> {
    let pipe::Server { pipe, stop } = server;
    while !stop.load(Ordering::SeqCst) {
        let connected = pipe::transfer(pipe, Some(stop), None, Operation::Connect);
        if stop.load(Ordering::SeqCst) {
            break;
        }
        match connected {
            Err(e) if e.raw_os_error() == Some(ERROR_NO_DATA as i32) => {
                pipe::disconnect(pipe)?;
                continue;
            }
            Err(e) => return Err(e),
            Ok(_) => {}
        }
        // A malformed or disconnected client must not terminate the listener.
        let _ = serve(endpoint, pipe, stop, &runtime);
        pipe::disconnect(pipe)?;
    }
    Ok(())
}

fn serve(
    endpoint: &Endpoint,
    pipe: &OwnedHandle,
    stop: &AtomicBool,
    runtime: &Weak<RuntimeHandle>,
) -> io::Result<()> {
    let deadline = Some(Instant::now() + DEADLINE);
    let mut buffer = [0; 128];
    let n = pipe::transfer(pipe, Some(stop), deadline, Operation::Read(&mut buffer))?;
    if !endpoint.trusted_client(pipe) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let Some(runtime) = runtime.upgrade() else {
        return Ok(());
    };
    let result = reply(&runtime, &buffer[..n]);
    drop(runtime);
    let response = serde_json::to_vec(&result).map_err(io::Error::other)?;
    if response.len() > MAX_REPLY {
        return Err(io::ErrorKind::InvalidData.into());
    }
    if pipe::transfer(pipe, Some(stop), deadline, Operation::Write(&response))? != response.len() {
        return Err(io::ErrorKind::WriteZero.into());
    }
    // Disconnect discards unread messages. Wait for the client to close without an unbounded flush.
    let _ = pipe::transfer(pipe, Some(stop), deadline, Operation::Read(&mut buffer));
    Ok(())
}

#[cfg(test)]
mod tests;
