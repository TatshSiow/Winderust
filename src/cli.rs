//! Host-only queries about this executable. Never enter workspace or helper startup.
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::windows::io::AsRawHandle,
    process::ExitCode,
};

const COMMANDS: [&str; 3] = ["help", "version", "capabilities --json"];
const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Help,
    Version,
    Capabilities,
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
    if out.is_some_and(|mut out| write_reply(command, &mut out).is_ok()) {
        return ExitCode::SUCCESS;
    }
    let _ = writeln!(err, "output_failed: redirect stdout to a writable stream");
    ExitCode::from(7)
}

fn write_reply(command: Command, out: &mut impl Write) -> io::Result<()> {
    match command {
        Command::Help => {
            writeln!(out, "Winderust offline commands")?;
            for usage in COMMANDS {
                writeln!(out, "  winderust.exe cli {usage}")?;
            }
        }
        Command::Version => writeln!(out, "Winderust {VERSION}")?,
        Command::Capabilities => {
            let capabilities = serde_json::json!({
                "protocol_version": 1,
                "request_id": 1,
                "version": VERSION,
                "commands": COMMANDS,
                "commands_per_invocation": 1,
                "resident_queries": false,
                "mutations": false,
            });
            writeln!(out, "{capabilities}")?;
        }
        Command::Invalid => return Err(io::ErrorKind::InvalidInput.into()),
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
            &["cli", "status", "--json"],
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
    fn replies_describe_only_the_available_offline_commands() {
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
        assert_eq!(data["resident_queries"], false);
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
