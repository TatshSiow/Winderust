use std::{
    ffi::c_void,
    ptr::null_mut,
    sync::{
        atomic::{AtomicI32, Ordering},
        Arc,
    },
};

use windows_sys::Win32::System::Power::{
    PowerRegisterForEffectivePowerModeNotifications,
    PowerUnregisterFromEffectivePowerModeNotifications, EFFECTIVE_POWER_MODE,
    EFFECTIVE_POWER_MODE_V2,
};

use crate::power::EffectivePowerMode;

const EFFECTIVE_POWER_MODE_UNKNOWN: i32 = -1;

#[derive(Debug)]
pub(crate) struct EffectivePowerModeRegistration {
    report_unregister_error: fn(u32),
    mode: Arc<AtomicI32>,
    registration: *mut c_void,
}

impl EffectivePowerModeRegistration {
    pub(crate) fn new(report_unregister_error: fn(u32)) -> Result<Self, String> {
        let mode = Arc::new(AtomicI32::new(EFFECTIVE_POWER_MODE_UNKNOWN));
        let mut registration = null_mut();
        // SAFETY: mode remains alive in self for the full registration lifetime, registration is
        // writable, and the callback has the required static ABI.
        let result = unsafe {
            PowerRegisterForEffectivePowerModeNotifications(
                EFFECTIVE_POWER_MODE_V2,
                Some(effective_power_mode_callback),
                Arc::as_ptr(&mode).cast(),
                &mut registration,
            )
        };

        if result == 0 {
            Ok(Self {
                mode,
                registration,
                report_unregister_error,
            })
        } else {
            Err(format!(
                "PowerRegisterForEffectivePowerModeNotifications failed with HRESULT {result:#x}."
            ))
        }
    }

    pub(crate) fn snapshot(&self) -> EffectivePowerMode {
        EffectivePowerMode::from_raw(self.mode.load(Ordering::Relaxed))
    }

    fn finish_unregister(&self, result: i32, retain: impl FnOnce(Arc<AtomicI32>)) {
        if result != 0 {
            // A callback may still run, even if the reporter unwinds. Keep its context first.
            retain(Arc::clone(&self.mode));
            (self.report_unregister_error)(result as u32);
        }
    }
}

impl Drop for EffectivePowerModeRegistration {
    fn drop(&mut self) {
        if self.registration.is_null() {
            return;
        }

        // SAFETY: registration was returned by the successful registration call and is
        // unregistered exactly once; successful cleanup waits for callbacks to finish.
        let result = unsafe {
            PowerUnregisterFromEffectivePowerModeNotifications(self.registration.cast_const())
        };
        self.finish_unregister(result, std::mem::forget);
    }
}

unsafe extern "system" fn effective_power_mode_callback(
    mode: EFFECTIVE_POWER_MODE,
    context: *const c_void,
) {
    if !context.is_null() {
        // SAFETY: context is the Arc-owned AtomicI32 pointer registered by new and remains alive
        // until after the callback is unregistered.
        unsafe {
            (*(context as *const AtomicI32)).store(mode, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_unregister_keeps_the_live_context_even_if_the_reporter_unwinds() {
        let registration = EffectivePowerModeRegistration {
            mode: Arc::new(AtomicI32::new(EFFECTIVE_POWER_MODE_UNKNOWN)),
            registration: null_mut(),
            report_unregister_error: |code| std::panic::panic_any(code),
        };
        registration.finish_unregister(0, |_| panic!("successful unregister retained context"));
        let mut retained = None;
        let failure = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            registration.finish_unregister(-1, |mode| retained = Some(mode));
        }));
        assert_eq!(failure.unwrap_err().downcast_ref::<u32>(), Some(&u32::MAX));
        assert!(Arc::ptr_eq(&registration.mode, &retained.unwrap()));
    }
}
