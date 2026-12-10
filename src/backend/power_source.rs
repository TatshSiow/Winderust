use windows_sys::Win32::System::{
    Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS},
    WindowsProgramming::{BATTERY_FLAG_NO_BATTERY, BATTERY_FLAG_UNKNOWN},
};

#[derive(Clone, Copy, Default)]
pub(crate) struct PowerSourceStatus {
    pub(crate) plugged_in: Option<bool>,
    pub(crate) no_system_battery: bool,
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
    PowerSourceStatus {
        plugged_in: plugged_in_from_ac_line_status(status.ACLineStatus),
        no_system_battery: no_system_battery(status.BatteryFlag),
    }
}

fn no_system_battery(flags: u8) -> bool {
    let flags = u32::from(flags);
    flags != BATTERY_FLAG_UNKNOWN && flags & BATTERY_FLAG_NO_BATTERY != 0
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
    fn only_a_known_no_battery_flag_disables_the_battery_profile() {
        assert!(no_system_battery(128));
        assert!(no_system_battery(128 | 8));
        for flags in [0, 8, 255] {
            assert!(!no_system_battery(flags));
        }
    }
}
