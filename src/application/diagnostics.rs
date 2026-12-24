//! Desktop can report events and consume the one-shot write warning.
//! Host supplies the process-lifetime sink and retains the writer and flush handle.
use std::{fmt, sync::OnceLock};

pub(crate) struct Reporter {
    pub(crate) error: fn(&'static str, fmt::Arguments<'_>),
    pub(crate) shutdown_warning: fn(&'static str, fmt::Arguments<'_>),
    pub(crate) event: fn(&'static str, &'static str),
    pub(crate) take_write_warning: fn() -> bool,
}

static REPORTER: OnceLock<Reporter> = OnceLock::new();

pub(crate) fn install(reporter: Reporter) -> bool {
    REPORTER.set(reporter).is_ok()
}

pub(crate) fn error(name: &'static str, message: impl fmt::Display) {
    if let Some(reporter) = REPORTER.get() {
        (reporter.error)(name, format_args!("{message}"));
    }
}

/// Only for shutdown paths where a best-effort queue submission is insufficient.
pub(crate) fn shutdown_warning(name: &'static str, message: impl fmt::Display) {
    if let Some(reporter) = REPORTER.get() {
        (reporter.shutdown_warning)(name, format_args!("{message}"));
    }
}

pub(crate) fn event(name: &'static str, message: &'static str) {
    if let Some(reporter) = REPORTER.get() {
        (reporter.event)(name, message);
    }
}

pub(crate) fn take_write_warning() -> bool {
    REPORTER
        .get()
        .is_some_and(|reporter| (reporter.take_write_warning)())
}
