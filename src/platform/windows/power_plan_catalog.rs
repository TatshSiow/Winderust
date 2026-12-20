//! Read-only plan catalog and shared scheme identity for display, control and recovery.
use std::ptr::null_mut;

use windows_sys::{
    core::GUID,
    Win32::{
        Foundation::{LocalFree, ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS},
        System::Power::{
            PowerEnumerate, PowerGetActiveScheme, PowerReadDescription, PowerReadFriendlyName,
            ACCESS_SCHEME,
        },
    },
};

use crate::power::{plan::ADAPTIVE_PLAN_NAME, PowerPlan};

pub(crate) const ADAPTIVE_PLAN_DESCRIPTION_PREFIX: &str =
    "Winderust managed adaptive plan; restore=";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PowerSchemeRecord {
    pub(crate) guid: String,
    pub(crate) name: String,
}

pub(crate) fn list_plans() -> Result<Vec<PowerPlan>, String> {
    let active_guid = active_scheme_guid().ok();
    classify_plans(
        active_guid.as_deref(),
        list_schemes()?,
        read_scheme_description,
    )
}

fn classify_plans(
    active_guid: Option<&str>,
    schemes: Vec<PowerSchemeRecord>,
    mut read_description: impl FnMut(&str) -> Result<String, String>,
) -> Result<Vec<PowerPlan>, String> {
    let plans = schemes
        .into_iter()
        .map(|scheme| {
            let active = active_guid
                .is_some_and(|active_guid| active_guid.eq_ignore_ascii_case(&scheme.guid));
            // The reserved name is selectable only when its description rules out ownership.
            let managed_adaptive = scheme.name == ADAPTIVE_PLAN_NAME
                && read_description(&scheme.guid).map_or(true, |description| {
                    managed_adaptive_restore_guid(&scheme.name, &description).is_some()
                });

            PowerPlan {
                guid: scheme.guid,
                name: scheme.name,
                active,
                managed_adaptive,
            }
        })
        .collect::<Vec<_>>();

    if plans.is_empty() {
        Err("No Windows power plans were detected.".to_owned())
    } else {
        Ok(plans)
    }
}

pub(crate) fn managed_adaptive_restore_guid<'a>(
    plan_name: &str,
    description: &'a str,
) -> Option<&'a str> {
    if plan_name != ADAPTIVE_PLAN_NAME {
        return None;
    }
    let restore_guid = description.strip_prefix(ADAPTIVE_PLAN_DESCRIPTION_PREFIX)?;
    is_valid_guid(restore_guid).then_some(restore_guid)
}

pub(crate) fn list_schemes() -> Result<Vec<PowerSchemeRecord>, String> {
    let mut schemes = Vec::new();
    let mut index = 0;
    while let Some(guid) = enumerate_scheme_guid(index)? {
        let guid_text = format_guid(&guid);
        let name = read_scheme_name_raw(&guid).unwrap_or_else(|_| guid_text.clone());
        schemes.push(PowerSchemeRecord {
            guid: guid_text,
            name,
        });
        index += 1;
    }
    Ok(schemes)
}

pub(crate) fn active_scheme_guid() -> Result<String, String> {
    let mut guid_ptr: *mut GUID = null_mut();
    // SAFETY: guid_ptr is a writable out-pointer whose successful allocation is released with
    // LocalFree below.
    let result = unsafe { PowerGetActiveScheme(null_mut(), &mut guid_ptr) };
    if result != ERROR_SUCCESS {
        return Err(format!(
            "PowerGetActiveScheme failed with error code {result}."
        ));
    }
    if guid_ptr.is_null() {
        return Err("PowerGetActiveScheme returned no active plan.".to_owned());
    }

    // SAFETY: PowerGetActiveScheme succeeded and returned a non-null GUID allocation.
    let guid = unsafe { *guid_ptr };
    // SAFETY: guid_ptr was allocated by PowerGetActiveScheme and is freed exactly once.
    unsafe {
        LocalFree(guid_ptr.cast());
    }
    Ok(format_guid(&guid))
}

pub(crate) fn read_scheme_description(guid: &str) -> Result<String, String> {
    let guid = parse_guid(guid).ok_or_else(|| "Invalid power plan GUID.".to_owned())?;
    let mut buffer_size = 0;
    // SAFETY: guid is valid and buffer_size is writable; a null buffer requests the required size.
    let size_result = unsafe {
        PowerReadDescription(
            null_mut(),
            &guid,
            null_mut(),
            null_mut(),
            null_mut(),
            &mut buffer_size,
        )
    };
    if size_result != ERROR_SUCCESS && size_result != ERROR_MORE_DATA {
        return Err(format!(
            "PowerReadDescription failed to read buffer size with error code {size_result}."
        ));
    }
    if buffer_size == 0 {
        return Ok(String::new());
    }

    let mut buffer = vec![0_u8; buffer_size as usize];
    // SAFETY: buffer has the requested writable size and guid remains live for the call.
    let result = unsafe {
        PowerReadDescription(
            null_mut(),
            &guid,
            null_mut(),
            null_mut(),
            buffer.as_mut_ptr(),
            &mut buffer_size,
        )
    };
    if result != ERROR_SUCCESS {
        return Err(format!(
            "PowerReadDescription failed with error code {result}."
        ));
    }

    Ok(decode_power_string(&buffer))
}

fn enumerate_scheme_guid(index: u32) -> Result<Option<GUID>, String> {
    let mut guid = GUID::default();
    let mut buffer_size = std::mem::size_of::<GUID>() as u32;
    // SAFETY: guid and buffer_size are writable and the buffer is exactly one GUID in size.
    let result = unsafe {
        PowerEnumerate(
            null_mut(),
            null_mut(),
            null_mut(),
            ACCESS_SCHEME,
            index,
            (&mut guid as *mut GUID).cast(),
            &mut buffer_size,
        )
    };

    match result {
        ERROR_SUCCESS => Ok(Some(guid)),
        ERROR_NO_MORE_ITEMS => Ok(None),
        _ => Err(format!(
            "PowerEnumerate failed at index {index} with error code {result}."
        )),
    }
}

fn read_scheme_name_raw(guid: &GUID) -> Result<String, String> {
    let mut buffer_size = 0;
    // SAFETY: guid is valid and buffer_size is writable; a null buffer requests the required size.
    let size_result = unsafe {
        PowerReadFriendlyName(
            null_mut(),
            guid,
            null_mut(),
            null_mut(),
            null_mut(),
            &mut buffer_size,
        )
    };
    if size_result != ERROR_SUCCESS && size_result != ERROR_MORE_DATA {
        return Err(format!(
            "PowerReadFriendlyName failed to read buffer size with error code {size_result}."
        ));
    }
    if buffer_size == 0 {
        return Err("PowerReadFriendlyName returned an empty name.".to_owned());
    }

    let mut buffer = vec![0_u8; buffer_size as usize];
    // SAFETY: buffer has the requested writable size and guid remains live for the call.
    let result = unsafe {
        PowerReadFriendlyName(
            null_mut(),
            guid,
            null_mut(),
            null_mut(),
            buffer.as_mut_ptr(),
            &mut buffer_size,
        )
    };
    if result != ERROR_SUCCESS {
        return Err(format!(
            "PowerReadFriendlyName failed with error code {result}."
        ));
    }

    let name = decode_power_string(&buffer);
    if name.is_empty() {
        Err("PowerReadFriendlyName returned an empty name.".to_owned())
    } else {
        Ok(name)
    }
}

pub(crate) fn is_valid_guid(value: &str) -> bool {
    parse_guid(value).is_some()
}

pub(super) fn decode_power_string(buffer: &[u8]) -> String {
    let utf16 = buffer
        .as_chunks::<2>()
        .0
        .iter()
        .map(|chunk| u16::from_le_bytes(*chunk))
        .take_while(|code| *code != 0)
        .collect::<Vec<_>>();
    String::from_utf16_lossy(&utf16)
}

pub(super) fn parse_guid(value: &str) -> Option<GUID> {
    let value = value.trim().trim_start_matches('{').trim_end_matches('}');
    let parts: Vec<_> = value.split('-').collect();
    if parts.len() != 5
        || parts[0].len() != 8
        || parts[1].len() != 4
        || parts[2].len() != 4
        || parts[3].len() != 4
        || parts[4].len() != 12
    {
        return None;
    }

    let prefix = parse_hex_bytes::<2>(parts[3])?;
    let suffix = parse_hex_bytes::<6>(parts[4])?;
    let mut data4 = [0_u8; 8];
    data4[..2].copy_from_slice(&prefix);
    data4[2..].copy_from_slice(&suffix);

    Some(GUID {
        data1: u32::from_str_radix(parts[0], 16).ok()?,
        data2: u16::from_str_radix(parts[1], 16).ok()?,
        data3: u16::from_str_radix(parts[2], 16).ok()?,
        data4,
    })
}

fn parse_hex_bytes<const N: usize>(value: &str) -> Option<[u8; N]> {
    let bytes = value.as_bytes();
    if bytes.len() != N * 2 {
        return None;
    }

    let mut parsed = [0_u8; N];
    for (index, output) in parsed.iter_mut().enumerate() {
        let high = hex_nibble(bytes[index * 2])?;
        let low = hex_nibble(bytes[index * 2 + 1])?;
        *output = (high << 4) | low;
    }
    Some(parsed)
}

fn hex_nibble(value: u8) -> Option<u8> {
    match value {
        b'0'..=b'9' => Some(value - b'0'),
        b'a'..=b'f' => Some(value - b'a' + 10),
        b'A'..=b'F' => Some(value - b'A' + 10),
        _ => None,
    }
}

pub(super) fn format_guid(guid: &GUID) -> String {
    format!(
        "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        guid.data1,
        guid.data2,
        guid.data3,
        guid.data4[0],
        guid.data4[1],
        guid.data4[2],
        guid.data4[3],
        guid.data4[4],
        guid.data4[5],
        guid.data4[6],
        guid.data4[7],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_checks_only_reserved_names_and_keeps_uncertain_plans_unselectable() {
        let scheme = |guid: &str, name: &str| PowerSchemeRecord {
            guid: guid.to_owned(),
            name: name.to_owned(),
        };
        let original = "381b4222-f694-41f0-9685-ff5bb260df2e";
        let schemes = vec![
            scheme("Normal", "Balanced"),
            scheme("unreadable", ADAPTIVE_PLAN_NAME),
            scheme("custom", ADAPTIVE_PLAN_NAME),
            scheme("managed", ADAPTIVE_PLAN_NAME),
        ];
        let plans = classify_plans(Some("NORMAL"), schemes, |guid| match guid {
            "unreadable" => Err("access denied".to_owned()),
            "custom" => Ok("user scheme".to_owned()),
            "managed" => Ok(format!("{ADAPTIVE_PLAN_DESCRIPTION_PREFIX}{original}")),
            _ => panic!("unnecessary description query"),
        })
        .unwrap();
        assert!(plans[0].active);
        assert_eq!(
            plans.iter().map(|p| p.managed_adaptive).collect::<Vec<_>>(),
            [false, true, false, true]
        );
        assert!(classify_plans(None, vec![], |_| unreachable!()).is_err());
    }

    #[test]
    fn parses_and_formats_guid() {
        let raw = "381b4222-f694-41f0-9685-ff5bb260df2e";
        let guid = parse_guid(raw).unwrap();

        assert_eq!(format_guid(&guid), raw);
    }

    #[test]
    fn rejects_non_ascii_guid_without_panicking() {
        assert!(parse_guid("381b4222-f694-41f0-測a-ff5bb260df2e").is_none());
    }
}
