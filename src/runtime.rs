#[cfg(test)]
mod action_log_tests;
pub(crate) mod automation;
mod bottleneck;
#[cfg(test)]
mod observation_tests;
pub(crate) mod observations;
#[cfg(feature = "runtime-benchmark")]
pub(crate) mod pressure_trace;
pub(crate) mod scheduler;

#[derive(Clone, Copy)]
pub(crate) struct RuntimeDiagnostics {
    pub(crate) error: fn(&'static str, std::fmt::Arguments<'_>),
    pub(crate) native_error: fn(&'static str, &'static str, u32),
}

#[cfg(test)]
impl RuntimeDiagnostics {
    pub(crate) const SILENT: Self = Self {
        error: |_, _| {},
        native_error: |_, _, _| {},
    };
}
