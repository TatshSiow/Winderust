//! Read-only Host commands. Invoking the CLI never enters workspace or helper startup.
mod pipe;
mod resident;

pub(super) use resident::Listener;
use resident::Query;
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::windows::io::AsRawHandle,
    process::ExitCode,
};

const COMMANDS: [&str; 5] = [
    "help",
    "version",
    "capabilities --json",
    "status --json",
    "explain --pid <pid> --json",
];
const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Help,
    Version,
    Capabilities,
    Resident(Query),
    Invalid,
}

fn parse(mut args: impl Iterator<Item = OsString>) -> Option<Command> {
    // Only the first argument selects the mode. A helper argument or path may itself be "cli".
    if !args.next()?.eq_ignore_ascii_case("cli") {
        return None;
    }
    let name = args.next();
    Some(
        match (name.as_deref().and_then(OsStr::to_str), args.next()) {
            (Some("help"), None) => Command::Help,
            (Some("version"), None) => Command::Version,
            (Some("capabilities"), Some(flag)) if flag == "--json" && args.next().is_none() => {
                Command::Capabilities
            }
            (Some("status"), Some(flag)) if flag == "--json" && args.next().is_none() => {
                Command::Resident(Query::Status)
            }
            (Some("explain"), Some(flag)) if flag == "--pid" => {
                let pid = args.next().and_then(|value| {
                    let raw = value.to_str()?;
                    if raw.len() > 10 || !raw.bytes().all(|b| b.is_ascii_digit()) {
                        return None;
                    }
                    raw.parse().ok()
                });
                match (pid, args.next(), args.next()) {
                    (Some(pid), Some(json), None) if json == "--json" => {
                        Command::Resident(Query::Explain { pid })
                    }
                    _ => Command::Invalid,
                }
            }
            _ => Command::Invalid,
        },
    )
}

pub(super) fn run_if_requested() -> Option<ExitCode> {
    let command = parse(std::env::args_os().skip(1))?;
    // A GUI-subsystem process may have no stdout. Rust can discard writes to that stream.
    let stdout = io::stdout();
    let handle = stdout.as_raw_handle();
    let available = !handle.is_null() && handle as isize != -1;
    Some(respond(
        command,
        available.then(|| stdout.lock()),
        io::stderr().lock(),
    ))
}

fn respond(command: Command, out: Option<impl Write>, mut err: impl Write) -> ExitCode {
    if command == Command::Invalid {
        let _ = writeln!(err, "invalid_input: use winderust.exe cli help");
        return ExitCode::from(2);
    }
    if let Some(mut out) = out {
        match command {
            Command::Resident(query) => {
                return resident::query(query, &mut out, &mut err);
            }
            _ if write_reply(&command, &mut out).is_ok() => return ExitCode::SUCCESS,
            _ => {}
        }
    }
    let _ = writeln!(err, "output_failed: redirect stdout to a writable stream");
    ExitCode::from(7)
}

fn write_reply(command: &Command, out: &mut impl Write) -> io::Result<()> {
    match command {
        Command::Help => {
            writeln!(out, "Winderust read-only commands")?;
            for usage in COMMANDS {
                writeln!(out, "  winderust.exe cli {usage}")?;
            }
            writeln!(out, "Status and explain require a running workspace started with --enable-read-only-cli at the same integrity level.")?;
        }
        Command::Version => writeln!(out, "Winderust {VERSION}")?,
        Command::Capabilities => {
            let capabilities = serde_json::json!({
                "protocol_version": 1,
                "request_id": 1,
                "version": VERSION,
                "commands": COMMANDS,
                "commands_per_invocation": 1,
                "resident_queries": true,
                "resident_opt_in": "--enable-read-only-cli",
                "observed_claims": ["app_suspension", "adaptive_restraint"],
                "max_restraint_rows": crate::runtime::automation::reports::MAX_RESTRAINT_ROWS,
                "mutations": false,
            });
            writeln!(out, "{capabilities}")?;
        }
        Command::Invalid | Command::Resident(_) => return Err(io::ErrorKind::InvalidInput.into()),
    }
    out.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::ffi::OsStringExt;

    fn request(args: &[&str]) -> Option<Command> {
        parse(args.iter().map(OsString::from))
    }

    #[test]
    fn only_the_leading_cli_word_selects_offline_dispatch() {
        assert_eq!(
            request(&["cli", "status", "--json"]),
            Some(Command::Resident(Query::Status))
        );
        for (input, pid) in [("7", 7), ("0000000007", 7), ("4294967295", u32::MAX)] {
            assert_eq!(
                request(&["cli", "explain", "--pid", input, "--json"]),
                Some(Command::Resident(Query::Explain {
                    pid: std::num::NonZeroU32::new(pid).unwrap()
                }))
            );
        }
        assert_eq!(request(&[]), None);
        assert_eq!(request(&["CLI"]), Some(Command::Invalid));
        assert_eq!(request(&["Cli", "version"]), Some(Command::Version));
        for mode in [
            "--winderust-interrupt-timing-worker",
            "--winderust-recovery-watchdog",
            "--winderust-elevated-relaunch",
            "--recovery-smoke-helper",
            "--recovery-smoke-parent",
            "--runtime-benchmark",
            "--runtime-benchmark-settings",
            "--cpu-limiter-benchmark",
            "--cpu-limiter-benchmark-worker",
            "--cpui-preview",
        ] {
            assert_eq!(request(&[mode, "cli"]), None);
            assert_eq!(request(&["cli", mode]), Some(Command::Invalid));
            assert_eq!(
                request(&["cli", "capabilities", "--json", mode]),
                Some(Command::Invalid)
            );
        }
        for args in [
            &["cli"][..],
            &["cli", "status"],
            &["cli", "status", "--json", "extra"],
            &["cli", "explain", "--pid", "0", "--json"],
            &["cli", "explain", "--pid", "+7", "--json"],
            &["cli", "explain", "--pid", "７", "--json"],
            &["cli", "explain", "--pid", "00000000007", "--json"],
            &["cli", "explain", "--pid", "4294967296", "--json"],
            &["cli", "explain", "--pid", "11", "--json", "extra"],
            &["cli", "capabilities"],
            &["cli", "capabilities", "--JSON"],
            &["cli", "version", ""],
            &["cli", "help", "version"],
        ] {
            assert_eq!(request(args), Some(Command::Invalid));
        }
        let invalid = OsString::from_wide(&[0xd800]);
        assert_eq!(
            parse(["cli".into(), "help".into(), invalid].into_iter()),
            Some(Command::Invalid)
        );
    }

    #[test]
    fn offline_replies_describe_supported_commands_without_connecting() {
        let mut stderr = Vec::new();
        let mut reply = |args: &[&str]| {
            let mut out = Vec::new();
            assert_eq!(
                respond(request(args).unwrap(), Some(&mut out), &mut stderr),
                ExitCode::SUCCESS
            );
            String::from_utf8(out).unwrap()
        };
        let help = reply(&["cli", "help"]);
        for usage in COMMANDS {
            assert!(help.contains(&format!("winderust.exe cli {usage}\n")));
        }
        assert_eq!(reply(&["cli", "version"]), format!("Winderust {VERSION}\n"));
        let data: serde_json::Value =
            serde_json::from_str(&reply(&["cli", "capabilities", "--json"])).unwrap();
        assert_eq!(data["protocol_version"], 1);
        assert_eq!(data["request_id"], 1);
        assert_eq!(data["commands_per_invocation"], 1);
        assert_eq!(data["version"], VERSION);
        assert_eq!(data["commands"], serde_json::json!(COMMANDS));
        assert_eq!(data["resident_queries"], true);
        assert_eq!(data["resident_opt_in"], "--enable-read-only-cli");
        assert_eq!(data["mutations"], false);
        assert!(stderr.is_empty());
    }

    #[test]
    fn invalid_input_and_unwritable_stdout_fail_separately() {
        let mut out = Vec::new();
        let mut err = Vec::new();
        assert_eq!(
            respond(Command::Invalid, Some(&mut out), &mut err),
            ExitCode::from(2)
        );
        assert!(out.is_empty() && err.starts_with(b"invalid_input:"));
        for writer in [None, Some(&mut [0u8; 0][..])] {
            err.clear();
            assert_eq!(
                respond(Command::Version, writer, &mut err),
                ExitCode::from(7)
            );
            assert!(err.starts_with(b"output_failed:"));
        }
    }
}
