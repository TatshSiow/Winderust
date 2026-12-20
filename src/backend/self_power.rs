use std::{
    sync::{
        mpsc::{self, Receiver, RecvTimeoutError},
        Arc, Condvar, Mutex, MutexGuard,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use crate::platform::windows::self_power::{
    self as windows_self_power, PowerThrottlingState, SelfPowerState, POWER_CURRENT_VERSION,
    POWER_EXECUTION_SPEED, PRIORITY_IDLE,
};

const SELF_POWER_RETRY_INTERVAL: Duration = Duration::from_secs(5);
const SELF_POWER_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);

type SelfPowerReporter = Arc<dyn Fn(Result<(), String>) + Send + Sync>;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct SelfPowerPolicy {
    hidden: bool,
    preserve_priority_in_tray: bool,
}

struct SelfPowerWakeState {
    policy: SelfPowerPolicy,
    stopped: bool,
}

struct SelfPowerMailbox {
    wake: Mutex<SelfPowerWakeState>,
    changed: Condvar,
}

impl SelfPowerMailbox {
    fn wait_for_policy(
        &self,
        current: SelfPowerPolicy,
        retry_at: Option<Instant>,
    ) -> Option<SelfPowerPolicy> {
        let mut wake = lock_unpoisoned(&self.wake);
        while !wake.stopped && wake.policy == current {
            wake = if let Some(retry_at) = retry_at {
                let remaining = retry_at.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                self.changed
                    .wait_timeout(wake, remaining)
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .0
            } else {
                self.changed
                    .wait(wake)
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
            };
        }
        (!wake.stopped).then_some(wake.policy)
    }
}

#[derive(Clone)]
pub(crate) struct SelfPowerRequest {
    mailbox: Arc<SelfPowerMailbox>,
}

impl SelfPowerRequest {
    pub(crate) fn set_hidden_mode(&self, hidden: bool) {
        self.publish(|policy| policy.hidden = hidden);
    }

    pub(crate) fn set_preserve_priority_in_tray(&self, preserve: bool) {
        self.publish(|policy| policy.preserve_priority_in_tray = preserve);
    }

    fn publish(&self, update: impl FnOnce(&mut SelfPowerPolicy)) {
        let mut wake = lock_unpoisoned(&self.mailbox.wake);
        if wake.stopped {
            return;
        }
        let previous = wake.policy;
        update(&mut wake.policy);
        if wake.policy != previous {
            self.mailbox.changed.notify_one();
        }
    }
}

pub(crate) struct SelfPowerRetryWatcher {
    request: SelfPowerRequest,
    thread: Option<JoinHandle<()>>,
    completion: Receiver<Result<(), String>>,
    shutdown_timeout: Duration,
    shutdown_result: Option<Result<(), String>>,
}

impl SelfPowerRetryWatcher {
    pub(crate) fn start(
        preserve_priority_in_tray: bool,
        report: SelfPowerReporter,
    ) -> Result<Self, String> {
        Self::with_controller(
            SelfPowerController {
                policy: SelfPowerPolicy {
                    preserve_priority_in_tray,
                    ..SelfPowerPolicy::default()
                },
                ..SelfPowerController::default()
            },
            report,
            SELF_POWER_SHUTDOWN_TIMEOUT,
        )
    }

    fn with_controller<P: SelfPowerPlatform + Send + 'static>(
        controller: SelfPowerController<P>,
        report: SelfPowerReporter,
        shutdown_timeout: Duration,
    ) -> Result<Self, String> {
        let mailbox = Arc::new(SelfPowerMailbox {
            wake: Mutex::new(SelfPowerWakeState {
                policy: controller.policy,
                stopped: false,
            }),
            changed: Condvar::new(),
        });
        let worker_mailbox = Arc::clone(&mailbox);
        let (completed, completion) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("winderust-self-power".to_owned())
            .spawn(move || {
                let result = run_self_power_retries(&worker_mailbox, controller, &report);
                let _ = completed.send(result);
            })
            .map_err(|error| {
                format!("Winderust self-power retry worker failed to start: {error}")
            })?;
        Ok(Self {
            request: SelfPowerRequest { mailbox },
            thread: Some(thread),
            completion,
            shutdown_timeout,
            shutdown_result: None,
        })
    }

    pub(crate) fn request(&self) -> SelfPowerRequest {
        self.request.clone()
    }

    pub(crate) fn shutdown(&mut self) -> Result<(), String> {
        if let Some(result) = &self.shutdown_result {
            return result.clone();
        }
        {
            let mut wake = lock_unpoisoned(&self.request.mailbox.wake);
            wake.stopped = true;
            self.request.mailbox.changed.notify_one();
        }
        let deadline = Instant::now() + self.shutdown_timeout;
        let mut result = match self.completion.recv_timeout(self.shutdown_timeout) {
            Ok(result) => result,
            Err(RecvTimeoutError::Timeout) => Err(
                "Winderust self-power restoration timed out; completion is unconfirmed.".to_owned(),
            ),
            Err(RecvTimeoutError::Disconnected) => Err(
                "Winderust self-power retry worker stopped without confirming restoration."
                    .to_owned(),
            ),
        };
        if let Some(thread) = self.thread.take() {
            // Completion is sent immediately before return; join only after the thread has exited.
            while !thread.is_finished() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(1));
            }
            if !thread.is_finished() {
                let timeout = "Winderust self-power thread exit timed out and remains unconfirmed.";
                result = Err(match result {
                    Ok(()) => timeout.to_owned(),
                    Err(error) => format!("{error} {timeout}"),
                });
            } else if thread.join().is_err() {
                result = Err(
                    "Winderust self-power retry worker panicked; restoration is unconfirmed."
                        .to_owned(),
                );
            }
            // A stalled native call keeps the controller/baseline alive on its detached thread.
        }
        self.shutdown_result = Some(result.clone());
        result
    }
}

impl Drop for SelfPowerRetryWatcher {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

fn run_self_power_retries<P: SelfPowerPlatform>(
    mailbox: &SelfPowerMailbox,
    mut controller: SelfPowerController<P>,
    report: &SelfPowerReporter,
) -> Result<(), String> {
    while let Some(policy) = mailbox.wait_for_policy(controller.policy, controller.retry_at) {
        controller.policy = policy;
        report(controller.reconcile());
    }
    let result = controller.shutdown();
    report(result.clone());
    result
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[derive(Clone, Copy)]
struct ManagedSelfPowerState {
    baseline: SelfPowerState,
    expected: SelfPowerState,
    preserve_baseline_after_failure: bool,
}

pub(crate) trait SelfPowerPlatform {
    fn query(&mut self) -> Result<SelfPowerState, String>;
    fn set_power_throttling(&mut self, state: PowerThrottlingState) -> Result<(), String>;
    fn set_priority_class(&mut self, priority_class: u32) -> Result<(), String>;
}

#[derive(Default)]
pub(crate) struct WindowsSelfPowerPlatform;

impl SelfPowerPlatform for WindowsSelfPowerPlatform {
    fn query(&mut self) -> Result<SelfPowerState, String> {
        windows_self_power::query()
    }

    fn set_power_throttling(&mut self, state: PowerThrottlingState) -> Result<(), String> {
        windows_self_power::set_power_throttling(state)
    }

    fn set_priority_class(&mut self, priority_class: u32) -> Result<(), String> {
        windows_self_power::set_priority_class(priority_class)
    }
}

pub(crate) struct SelfPowerController<P: SelfPowerPlatform = WindowsSelfPowerPlatform> {
    platform: P,
    state: Option<ManagedSelfPowerState>,
    policy: SelfPowerPolicy,
    retry_at: Option<Instant>,
    retry_interval: Duration,
    shutdown: bool,
}

impl Default for SelfPowerController {
    fn default() -> Self {
        Self::with_platform(WindowsSelfPowerPlatform)
    }
}

impl<P: SelfPowerPlatform> SelfPowerController<P> {
    fn with_platform(platform: P) -> Self {
        Self {
            platform,
            state: None,
            policy: SelfPowerPolicy::default(),
            retry_at: None,
            retry_interval: SELF_POWER_RETRY_INTERVAL,
            shutdown: false,
        }
    }

    #[cfg(test)]
    fn set_hidden_mode(&mut self, enabled: bool) -> Result<(), String> {
        if self.shutdown {
            return Ok(());
        }
        self.policy.hidden = enabled;
        self.reconcile()
    }

    pub(crate) fn shutdown(&mut self) -> Result<(), String> {
        if self.shutdown {
            return Ok(());
        }
        self.policy.hidden = false;
        let result = self.reconcile();
        if result.is_ok() {
            self.shutdown = true;
        }
        result
    }

    fn reconcile(&mut self) -> Result<(), String> {
        let result = self.reconcile_now();
        if result.is_ok() {
            self.retry_at = None;
        } else {
            self.retry_at = Some(Instant::now() + self.retry_interval);
        }
        result
    }

    fn reconcile_now(&mut self) -> Result<(), String> {
        // Foreground software rendering must not inherit an EcoQoS request.
        let enabled = self.policy.hidden;
        let current = if self.state.is_none() {
            if !enabled {
                return Ok(());
            }
            let baseline = self.platform.query()?;
            self.state = Some(ManagedSelfPowerState {
                baseline,
                expected: baseline,
                preserve_baseline_after_failure: false,
            });
            baseline
        } else {
            self.platform.query()?
        };
        let state = self
            .state
            .as_mut()
            .ok_or_else(|| "Winderust self-power state disappeared.".to_owned())?;
        if !same_snapshot(current, state.expected) {
            if !state.preserve_baseline_after_failure {
                if current.priority_class != state.expected.priority_class {
                    state.baseline.priority_class = current.priority_class;
                }
                if !same_power_state(current.power_throttling, state.expected.power_throttling) {
                    state.baseline.power_throttling = rebase_power_throttling(
                        state.baseline.power_throttling,
                        state.expected.power_throttling,
                        current.power_throttling,
                    );
                }
            }
            state.expected = current;
        }
        state.preserve_baseline_after_failure = false;

        let desired = SelfPowerState {
            power_throttling: if enabled {
                power_throttling_enabled_state(state.baseline.power_throttling)
            } else {
                state.baseline.power_throttling
            },
            priority_class: if enabled && !self.policy.preserve_priority_in_tray {
                PRIORITY_IDLE
            } else {
                state.baseline.priority_class
            },
        };

        if let Err(error) = apply_snapshot(&mut self.platform, current, desired) {
            if let Ok(observed) = self.platform.query() {
                state.expected = observed;
            }
            state.preserve_baseline_after_failure = true;
            return Err(error);
        }
        state.expected = desired;
        if !enabled {
            self.state = None;
        }
        Ok(())
    }
}

fn apply_snapshot<P: SelfPowerPlatform>(
    platform: &mut P,
    current: SelfPowerState,
    desired: SelfPowerState,
) -> Result<(), String> {
    let power_changed = !same_power_state(current.power_throttling, desired.power_throttling);
    let priority_changed = current.priority_class != desired.priority_class;
    if power_changed {
        platform.set_power_throttling(desired.power_throttling)?;
    }
    if priority_changed {
        if let Err(error) = platform.set_priority_class(desired.priority_class) {
            let compensation =
                power_changed.then(|| platform.set_power_throttling(current.power_throttling));
            return Err(compensated_error(error, compensation));
        }
    }

    let observed = match platform.query() {
        Ok(observed) => observed,
        Err(error) => {
            return Err(compensate_snapshot(
                platform,
                current,
                priority_changed,
                power_changed,
                format!("Winderust self-power verification failed: {error}"),
            ));
        }
    };
    if same_snapshot(observed, desired) {
        return Ok(());
    }

    Err(compensate_snapshot(
        platform,
        current,
        observed.priority_class != current.priority_class,
        !same_power_state(observed.power_throttling, current.power_throttling),
        "Winderust self-power verification returned an unexpected state.".to_owned(),
    ))
}

fn compensate_snapshot<P: SelfPowerPlatform>(
    platform: &mut P,
    original: SelfPowerState,
    restore_priority: bool,
    restore_power: bool,
    operation_error: String,
) -> String {
    let priority_compensation =
        restore_priority.then(|| platform.set_priority_class(original.priority_class));
    let power_compensation =
        restore_power.then(|| platform.set_power_throttling(original.power_throttling));
    let compensation_error = [priority_compensation, power_compensation]
        .into_iter()
        .flatten()
        .filter_map(Result::err)
        .collect::<Vec<_>>()
        .join(" ");
    let mut error = operation_error;
    if !compensation_error.is_empty() {
        error.push_str(&format!(" Compensation also failed: {compensation_error}"));
    }
    error
}

fn compensated_error(operation_error: String, compensation: Option<Result<(), String>>) -> String {
    match compensation.and_then(Result::err) {
        Some(compensation_error) => {
            format!(
                "{operation_error} Restoring self-power state also failed: {compensation_error}"
            )
        }
        None => operation_error,
    }
}

fn same_snapshot(left: SelfPowerState, right: SelfPowerState) -> bool {
    left.priority_class == right.priority_class
        && same_power_state(left.power_throttling, right.power_throttling)
}

fn same_power_state(left: PowerThrottlingState, right: PowerThrottlingState) -> bool {
    left == right
}

fn rebase_power_throttling(
    baseline: PowerThrottlingState,
    expected: PowerThrottlingState,
    mut observed: PowerThrottlingState,
) -> PowerThrottlingState {
    let changed = (observed.control_mask ^ expected.control_mask)
        | (observed.state_mask ^ expected.state_mask);
    if changed & POWER_EXECUTION_SPEED == 0 {
        // Changes to other flags must not turn the tray's EcoQoS request into the baseline.
        observed.control_mask = (observed.control_mask & !POWER_EXECUTION_SPEED)
            | (baseline.control_mask & POWER_EXECUTION_SPEED);
        observed.state_mask = (observed.state_mask & !POWER_EXECUTION_SPEED)
            | (baseline.state_mask & POWER_EXECUTION_SPEED);
    }
    observed
}

#[cfg(test)]
fn power_throttling_disabled_state() -> PowerThrottlingState {
    PowerThrottlingState {
        version: POWER_CURRENT_VERSION,
        control_mask: POWER_EXECUTION_SPEED,
        state_mask: 0,
    }
}

fn power_throttling_enabled_state(previous: PowerThrottlingState) -> PowerThrottlingState {
    let mut state = previous;
    state.version = POWER_CURRENT_VERSION;
    state.control_mask |= POWER_EXECUTION_SPEED;
    state.state_mask |= POWER_EXECUTION_SPEED;
    state
}

#[cfg(test)]
mod tests;
