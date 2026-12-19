#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TimerResolutionInfo {
    pub(crate) maximum_100ns: u32,
    pub(crate) minimum_100ns: u32,
}

pub(crate) trait TimerResolutionPlatform {
    fn query(&self) -> Result<TimerResolutionInfo, String>;
    fn request(&self, desired_100ns: u32) -> Result<u32, String>;
    fn release(&self, active_100ns: u32) -> Result<(), String>;
}

#[cfg(test)]
#[derive(Debug, Default)]
pub(crate) struct SimulatedTimerCalls {
    pub(crate) requests: Vec<u32>,
    pub(crate) release_attempts: Vec<u32>,
    pub(crate) successful_releases: Vec<u32>,
    pub(crate) fail_next_release: bool,
}

#[derive(Debug, Default, Clone)]
#[cfg_attr(not(test), derive(Copy))]
pub(crate) struct WindowsTimerResolutionPlatform {
    // Exercise the scheduler and real controller without changing this test process's period.
    #[cfg(test)]
    pub(crate) simulated_bounds: Option<TimerResolutionInfo>,
    #[cfg(test)]
    pub(crate) simulated_calls: Option<std::sync::Arc<std::sync::Mutex<SimulatedTimerCalls>>>,
}

impl TimerResolutionPlatform for WindowsTimerResolutionPlatform {
    fn query(&self) -> Result<TimerResolutionInfo, String> {
        #[cfg(test)]
        if let Some(bounds) = self.simulated_bounds {
            return Ok(bounds);
        }
        let mut caps = TimeCaps::default();
        // SAFETY: caps is writable for exactly the supplied TimeCaps size and the FFI declaration
        // matches timeGetDevCaps.
        let result = unsafe {
            time_get_dev_caps(
                std::ptr::from_mut(&mut caps),
                std::mem::size_of::<TimeCaps>() as u32,
            )
        };
        mm_result("timeGetDevCaps", result)?;

        let min_period_ms = caps.period_min.max(1);
        let max_period_ms = caps.period_max.max(min_period_ms);
        Ok(TimerResolutionInfo {
            maximum_100ns: period_ms_to_100ns(max_period_ms),
            minimum_100ns: period_ms_to_100ns(min_period_ms),
        })
    }

    fn request(&self, desired_100ns: u32) -> Result<u32, String> {
        #[cfg(test)]
        if self.simulated_bounds.is_some() {
            if let Some(calls) = &self.simulated_calls {
                calls.lock().unwrap().requests.push(desired_100ns);
            }
            return Ok(desired_100ns);
        }
        let period_ms = resolution_100ns_to_period_ms(desired_100ns);
        // SAFETY: period_ms is normalized to a positive millisecond period accepted by winmm.
        let result = unsafe { time_begin_period(period_ms) };
        mm_result("timeBeginPeriod", result).map(|()| period_ms_to_100ns(period_ms))
    }

    fn release(&self, active_100ns: u32) -> Result<(), String> {
        #[cfg(test)]
        if self.simulated_bounds.is_some() {
            if let Some(calls) = &self.simulated_calls {
                let mut calls = calls.lock().unwrap();
                calls.release_attempts.push(active_100ns);
                if std::mem::take(&mut calls.fail_next_release) {
                    return Err("simulated release failure".into());
                }
                calls.successful_releases.push(active_100ns);
            }
            return Ok(());
        }
        let period_ms = resolution_100ns_to_period_ms(active_100ns);
        // SAFETY: period_ms is the same normalized value used for the matching begin request.
        let result = unsafe { time_end_period(period_ms) };
        mm_result("timeEndPeriod", result)
    }
}

fn resolution_100ns_to_period_ms(value_100ns: u32) -> u32 {
    value_100ns.div_ceil(10_000).max(1)
}

fn period_ms_to_100ns(period_ms: u32) -> u32 {
    period_ms.saturating_mul(10_000)
}

fn mm_result(operation: &str, result: u32) -> Result<(), String> {
    if result == MMSYSERR_NOERROR {
        Ok(())
    } else {
        Err(format!("{operation} failed with MMRESULT {result}."))
    }
}

const MMSYSERR_NOERROR: u32 = 0;

#[repr(C)]
#[derive(Default)]
struct TimeCaps {
    period_min: u32,
    period_max: u32,
}

#[link(name = "winmm")]
unsafe extern "system" {
    #[link_name = "timeGetDevCaps"]
    fn time_get_dev_caps(ptc: *mut TimeCaps, cbtc: u32) -> u32;
    #[link_name = "timeBeginPeriod"]
    fn time_begin_period(u_period: u32) -> u32;
    #[link_name = "timeEndPeriod"]
    fn time_end_period(u_period: u32) -> u32;
}
