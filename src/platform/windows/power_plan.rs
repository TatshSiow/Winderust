use std::{
    ffi::c_void,
    ptr::null_mut,
    sync::{
        atomic::{AtomicI32, Ordering},
        Arc,
    },
};

use windows_sys::{
    core::GUID,
    Win32::{
        Foundation::{LocalFree, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS},
        System::Power::{
            PowerDeleteScheme, PowerDuplicateScheme, PowerReadACValueIndex, PowerReadDCValueIndex,
            PowerRegisterForEffectivePowerModeNotifications, PowerSetActiveScheme,
            PowerUnregisterFromEffectivePowerModeNotifications, PowerWriteACValueIndex,
            PowerWriteDCValueIndex, PowerWriteDescription, PowerWriteFriendlyName,
            EFFECTIVE_POWER_MODE, EFFECTIVE_POWER_MODE_V2,
        },
        System::SystemServices::{
            GUID_PROCESSOR_CORE_PARKING_MIN_CORES_1,
            GUID_PROCESSOR_PERF_ENERGY_PERFORMANCE_PREFERENCE,
            GUID_PROCESSOR_SHORT_THREAD_SCHEDULING_POLICY, GUID_PROCESSOR_THREAD_SCHEDULING_POLICY,
        },
    },
};

use super::power_plan_catalog::{format_guid, list_schemes, parse_guid};

const EFFECTIVE_POWER_MODE_UNKNOWN: i32 = -1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PowerSetting {
    Personality,
    CoreParkingMinimum,
    Class1CoreParkingMinimum,
    PerformanceMinimum,
    PerformanceMaximum,
    EnergyPerformancePreference,
    BoostPolicy,
    BoostMode,
    SchedulingPolicy,
    ShortSchedulingPolicy,
    IdleDisable,
}

#[derive(Debug)]
pub(crate) struct EffectivePowerModeRegistration {
    report_unregister_error: fn(u32),
    mode: Arc<AtomicI32>,
    registration: *mut c_void,
}

pub(crate) fn set_active(guid: &str) -> Result<(), String> {
    let guid = parse_guid(guid).ok_or_else(|| "Invalid power plan GUID.".to_owned())?;
    // SAFETY: guid is a fully parsed GUID and a null root key selects the current user.
    let result = unsafe { PowerSetActiveScheme(null_mut(), &guid) };
    if result == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(format!(
            "PowerSetActiveScheme failed with error code {result}."
        ))
    }
}

pub(crate) fn duplicate_scheme(source_guid: &str) -> Result<String, String> {
    let source = parse_guid(source_guid).ok_or_else(|| "Invalid power plan GUID.".to_owned())?;
    let mut duplicate_ptr: *mut GUID = null_mut();
    // SAFETY: source is a valid GUID and duplicate_ptr is a writable out-pointer owned by
    // LocalFree on success.
    let result = unsafe { PowerDuplicateScheme(null_mut(), &source, &mut duplicate_ptr) };
    if result != ERROR_SUCCESS {
        return Err(format!(
            "PowerDuplicateScheme failed with error code {result}."
        ));
    }
    if duplicate_ptr.is_null() {
        return Err("PowerDuplicateScheme returned no power plan.".to_owned());
    }

    // SAFETY: PowerDuplicateScheme succeeded and returned a non-null GUID allocation.
    let duplicate = unsafe { *duplicate_ptr };
    // SAFETY: duplicate_ptr was allocated by PowerDuplicateScheme and is freed exactly once.
    unsafe {
        LocalFree(duplicate_ptr.cast());
    }
    Ok(format_guid(&duplicate))
}

pub(crate) fn delete_scheme(guid: &str) -> Result<(), String> {
    let guid = parse_guid(guid).ok_or_else(|| "Invalid power plan GUID.".to_owned())?;
    // SAFETY: guid is fully parsed and the reserved root key must be null.
    let result = unsafe { PowerDeleteScheme(null_mut(), &guid) };
    finish_scheme_deletion(result, || {
        let target = format_guid(&guid);
        Ok(list_schemes()?.iter().any(|plan| plan.guid == target))
    })
}

fn finish_scheme_deletion(
    result: u32,
    exists: impl FnOnce() -> Result<bool, String>,
) -> Result<(), String> {
    if result == ERROR_SUCCESS || (result == ERROR_FILE_NOT_FOUND && !exists()?) {
        Ok(())
    } else {
        Err(format!(
            "PowerDeleteScheme failed with error code {result}."
        ))
    }
}

pub(crate) fn write_scheme_name(guid: &str, name: &str) -> Result<(), String> {
    let guid = parse_guid(guid).ok_or_else(|| "Invalid power plan GUID.".to_owned())?;
    let buffer = encode_power_string(name);
    // SAFETY: buffer is a terminated UTF-16 byte sequence and all GUID references remain live.
    let result = unsafe {
        PowerWriteFriendlyName(
            null_mut(),
            &guid,
            null_mut(),
            null_mut(),
            buffer.as_ptr(),
            buffer.len() as u32,
        )
    };
    if result == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(format!(
            "PowerWriteFriendlyName failed with error code {result}."
        ))
    }
}

pub(crate) fn write_scheme_description(guid: &str, description: &str) -> Result<(), String> {
    let guid = parse_guid(guid).ok_or_else(|| "Invalid power plan GUID.".to_owned())?;
    let buffer = encode_power_string(description);
    // SAFETY: buffer is a terminated UTF-16 byte sequence and all GUID references remain live.
    let result = unsafe {
        PowerWriteDescription(
            null_mut(),
            &guid,
            null_mut(),
            null_mut(),
            buffer.as_ptr(),
            buffer.len() as u32,
        )
    };
    if result == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(format!(
            "PowerWriteDescription failed with error code {result}."
        ))
    }
}

pub(crate) fn read_ac_value(guid: &str, setting: PowerSetting) -> Result<u32, String> {
    read_optional_value(guid, setting, false)?
        .ok_or_else(|| "A/C power setting is unavailable.".to_owned())
}

pub(crate) fn read_dc_value(guid: &str, setting: PowerSetting) -> Result<u32, String> {
    read_optional_value(guid, setting, true)?
        .ok_or_else(|| "Battery power setting is unavailable.".to_owned())
}

pub(crate) fn read_optional_value(
    guid: &str,
    setting: PowerSetting,
    battery: bool,
) -> Result<Option<u32>, String> {
    let scheme = parse_guid(guid).ok_or_else(|| "Invalid power plan GUID.".to_owned())?;
    let (subgroup, setting) = setting_guids(setting);
    let mut value = 0;
    let result = if battery {
        // SAFETY: GUID references remain live and value is writable for the synchronous call.
        unsafe { PowerReadDCValueIndex(null_mut(), &scheme, &subgroup, &setting, &mut value) }
    } else {
        // SAFETY: GUID references remain live and value is writable for the synchronous call.
        unsafe { PowerReadACValueIndex(null_mut(), &scheme, &subgroup, &setting, &mut value) }
    };
    if result == ERROR_SUCCESS {
        Ok(Some(value))
    } else if result == ERROR_FILE_NOT_FOUND {
        Ok(None)
    } else {
        Err(format!(
            "PowerRead{}ValueIndex({}) failed with error code {result}.",
            if battery { "DC" } else { "AC" },
            format_guid(&setting)
        ))
    }
}

pub(crate) fn write_ac_value(guid: &str, setting: PowerSetting, value: u32) -> Result<(), String> {
    let scheme = parse_guid(guid).ok_or_else(|| "Invalid power plan GUID.".to_owned())?;
    let (subgroup, setting) = setting_guids(setting);
    // SAFETY: scheme, subgroup, and setting are valid GUID references for the synchronous call.
    let result = unsafe { PowerWriteACValueIndex(null_mut(), &scheme, &subgroup, &setting, value) };
    if result == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(format!(
            "PowerWriteACValueIndex({}) failed with error code {result}.",
            format_guid(&setting)
        ))
    }
}

pub(crate) fn write_dc_value(guid: &str, setting: PowerSetting, value: u32) -> Result<(), String> {
    let scheme = parse_guid(guid).ok_or_else(|| "Invalid power plan GUID.".to_owned())?;
    let (subgroup, setting) = setting_guids(setting);
    // SAFETY: scheme, subgroup, and setting are valid GUID references for the synchronous call.
    let result = unsafe { PowerWriteDCValueIndex(null_mut(), &scheme, &subgroup, &setting, value) };
    if result == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(format!(
            "PowerWriteDCValueIndex({}) failed with error code {result}.",
            format_guid(&setting)
        ))
    }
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

    pub(crate) fn snapshot_raw(&self) -> i32 {
        self.mode.load(Ordering::Relaxed)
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

fn setting_guids(setting: PowerSetting) -> (GUID, GUID) {
    match setting {
        PowerSetting::Personality => (GUID_NO_SUBGROUP, GUID_POWERSCHEME_PERSONALITY),
        PowerSetting::CoreParkingMinimum => (
            GUID_PROCESSOR_SETTINGS_SUBGROUP,
            GUID_CORE_PARKING_MIN_CORES,
        ),
        PowerSetting::Class1CoreParkingMinimum => (
            GUID_PROCESSOR_SETTINGS_SUBGROUP,
            GUID_PROCESSOR_CORE_PARKING_MIN_CORES_1,
        ),
        PowerSetting::PerformanceMinimum => (
            GUID_PROCESSOR_SETTINGS_SUBGROUP,
            GUID_PROCESSOR_PERFORMANCE_MIN,
        ),
        PowerSetting::PerformanceMaximum => (
            GUID_PROCESSOR_SETTINGS_SUBGROUP,
            GUID_PROCESSOR_PERFORMANCE_MAX,
        ),
        PowerSetting::EnergyPerformancePreference => (
            GUID_PROCESSOR_SETTINGS_SUBGROUP,
            GUID_PROCESSOR_PERF_ENERGY_PERFORMANCE_PREFERENCE,
        ),
        PowerSetting::BoostPolicy => (
            GUID_PROCESSOR_SETTINGS_SUBGROUP,
            GUID_PROCESSOR_PERFORMANCE_BOOST_POLICY,
        ),
        PowerSetting::IdleDisable => (
            GUID_PROCESSOR_SETTINGS_SUBGROUP,
            GUID_PROCESSOR_IDLE_DISABLE,
        ),
        PowerSetting::BoostMode => (
            GUID_PROCESSOR_SETTINGS_SUBGROUP,
            GUID_PROCESSOR_PERFORMANCE_BOOST_MODE,
        ),
        PowerSetting::SchedulingPolicy => (
            GUID_PROCESSOR_SETTINGS_SUBGROUP,
            GUID_PROCESSOR_THREAD_SCHEDULING_POLICY,
        ),
        PowerSetting::ShortSchedulingPolicy => (
            GUID_PROCESSOR_SETTINGS_SUBGROUP,
            GUID_PROCESSOR_SHORT_THREAD_SCHEDULING_POLICY,
        ),
    }
}

fn encode_power_string(value: &str) -> Vec<u8> {
    value
        .encode_utf16()
        .chain(std::iter::once(0))
        .flat_map(u16::to_le_bytes)
        .collect()
}

const GUID_NO_SUBGROUP: GUID = GUID {
    data1: 0xfea3413e,
    data2: 0x7e05,
    data3: 0x4911,
    data4: [0x9a, 0x71, 0x70, 0x03, 0x31, 0xf1, 0xc2, 0x94],
};

const GUID_POWERSCHEME_PERSONALITY: GUID = GUID {
    data1: 0x245d8541,
    data2: 0x3943,
    data3: 0x4422,
    data4: [0xb0, 0x25, 0x13, 0xa7, 0x84, 0xf6, 0x79, 0xb7],
};

const GUID_PROCESSOR_SETTINGS_SUBGROUP: GUID = GUID {
    data1: 0x54533251,
    data2: 0x82be,
    data3: 0x4824,
    data4: [0x96, 0xc1, 0x47, 0xb6, 0x0b, 0x74, 0x0d, 0x00],
};

const GUID_CORE_PARKING_MIN_CORES: GUID = GUID {
    data1: 0x0cc5b647,
    data2: 0xc1df,
    data3: 0x4637,
    data4: [0x89, 0x1a, 0xde, 0xc3, 0x5c, 0x31, 0x85, 0x83],
};

const GUID_PROCESSOR_PERFORMANCE_MIN: GUID = GUID {
    data1: 0x893dee8e,
    data2: 0x2bef,
    data3: 0x41e0,
    data4: [0x89, 0xc6, 0xb5, 0x5d, 0x09, 0x29, 0x96, 0x4c],
};

const GUID_PROCESSOR_PERFORMANCE_MAX: GUID = GUID {
    data1: 0xbc5038f7,
    data2: 0x23e0,
    data3: 0x4960,
    data4: [0x96, 0xda, 0x33, 0xab, 0xaf, 0x59, 0x35, 0xec],
};

const GUID_PROCESSOR_PERFORMANCE_BOOST_POLICY: GUID = GUID {
    data1: 0x45bcc044,
    data2: 0xd885,
    data3: 0x43e2,
    data4: [0x86, 0x05, 0xee, 0x0e, 0xc6, 0xe9, 0x6b, 0x59],
};

const GUID_PROCESSOR_PERFORMANCE_BOOST_MODE: GUID = GUID {
    data1: 0xbe337238,
    data2: 0x0d82,
    data3: 0x4146,
    data4: [0xa9, 0x60, 0x4f, 0x37, 0x49, 0xd4, 0x70, 0xc7],
};

const GUID_PROCESSOR_IDLE_DISABLE: GUID = GUID {
    data1: 0x5d76a2ca,
    data2: 0xe8c0,
    data3: 0x402f,
    data4: [0xa1, 0x33, 0x21, 0x58, 0x49, 0x2d, 0x58, 0xad],
};

#[cfg(test)]
mod tests {
    use super::super::power_plan_catalog::decode_power_string;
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

    #[test]
    fn deletion_accepts_only_success_or_verified_absence() {
        assert!(finish_scheme_deletion(ERROR_SUCCESS, || panic!("unexpected query")).is_ok());
        assert!(finish_scheme_deletion(ERROR_FILE_NOT_FOUND, || Ok(false)).is_ok());
        assert!(finish_scheme_deletion(ERROR_FILE_NOT_FOUND, || Ok(true)).is_err());
        assert_eq!(
            finish_scheme_deletion(ERROR_FILE_NOT_FOUND, || Err("enumeration failed".into())),
            Err("enumeration failed".into()),
        );
        assert!(finish_scheme_deletion(
            windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED,
            || panic!("unexpected query"),
        )
        .is_err());
    }

    #[test]
    fn power_strings_round_trip() {
        let encoded = encode_power_string("Winderust Adaptive 計畫");

        assert_eq!(decode_power_string(&encoded), "Winderust Adaptive 計畫");
    }
}
