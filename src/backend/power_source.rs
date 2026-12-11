use windows_sys::Win32::System::{
    Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS},
    WindowsProgramming::{BATTERY_FLAG_CHARGING, BATTERY_FLAG_NO_BATTERY, BATTERY_FLAG_UNKNOWN},
};

#[derive(Clone, Copy, Default)]
pub(crate) struct PowerSourceStatus {
    pub(crate) plugged_in: Option<bool>,
    pub(crate) no_system_battery: bool,
    pub(crate) charging: bool,
}

impl From<SYSTEM_POWER_STATUS> for PowerSourceStatus {
    fn from(status: SYSTEM_POWER_STATUS) -> Self {
        let flags = u32::from(status.BatteryFlag);
        let battery_status_known = flags != BATTERY_FLAG_UNKNOWN;
        let no_system_battery = battery_status_known && flags & BATTERY_FLAG_NO_BATTERY != 0;
        Self {
            plugged_in: plugged_in_from_ac_line_status(status.ACLineStatus),
            no_system_battery,
            charging: battery_status_known
                && !no_system_battery
                && flags & BATTERY_FLAG_CHARGING != 0,
        }
    }
}

pub fn is_plugged_in() -> Option<bool> {
    read().plugged_in
}

pub(crate) fn read() -> PowerSourceStatus {
    let mut status = SYSTEM_POWER_STATUS::default();
    // SAFETY: status is valid writable storage for the duration of the call.
    let ok = unsafe { GetSystemPowerStatus(&mut status) };
    if ok == 0 {
        return PowerSourceStatus::default();
    }
    status.into()
}

fn plugged_in_from_ac_line_status(status: u8) -> Option<bool> {
    match status {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_ac_line_status_has_no_power_source() {
        assert_eq!(plugged_in_from_ac_line_status(0), Some(false));
        assert_eq!(plugged_in_from_ac_line_status(1), Some(true));
        assert_eq!(plugged_in_from_ac_line_status(255), None);
    }

    #[test]
    fn charging_requires_known_flags_and_a_battery() {
        for (flags, no_battery, charging) in [
            (0, false, false),
            (8, false, true),
            (1 | 8, false, true),
            (128, true, false),
            (128 | 8, true, false),
            (255, false, false),
        ] {
            let status = PowerSourceStatus::from(SYSTEM_POWER_STATUS {
                BatteryFlag: flags,
                ..SYSTEM_POWER_STATUS::default()
            });
            assert_eq!(status.no_system_battery, no_battery, "flags {flags}");
            assert_eq!(status.charging, charging, "flags {flags}");
        }
    }
}
