use std::io;

use jiff::{
    civil::{Date, DateTime},
    tz::Offset,
    Timestamp, ZonedDateTime,
};
use windows_sys::Win32::{
    Foundation::SYSTEMTIME,
    System::Time::{
        GetDynamicTimeZoneInformation, GetTimeZoneInformationForYear,
        SystemTimeToTzSpecificLocalTime, SystemTimeToTzSpecificLocalTimeEx,
        DYNAMIC_TIME_ZONE_INFORMATION, TIME_ZONE_ID_INVALID, TIME_ZONE_INFORMATION,
    },
};

/// One Windows zone and wall-clock sample for selection and its deadline scan.
pub(crate) struct ByTimeClock {
    zone: LocalZone,
    now: ZonedDateTime,
}

impl ByTimeClock {
    pub(crate) fn capture() -> io::Result<Self> {
        let zone = LocalZone::current()?;
        let now = zone.at(Timestamp::now())?;
        Ok(Self { zone, now })
    }

    pub(crate) fn local(&self) -> DateTime {
        self.now.datetime()
    }

    pub(crate) fn timestamp(&self) -> Timestamp {
        self.now.timestamp()
    }

    pub(crate) fn boundary_resolver(
        &self,
    ) -> impl FnMut(DateTime) -> io::Result<Option<Timestamp>> + '_ {
        cached_boundaries(self.timestamp(), move |year| self.zone.year(year))
    }

    #[cfg(test)]
    pub(crate) fn fixture(zone: LocalZone, instant: Timestamp) -> Self {
        let now = zone.at(instant).unwrap();
        Self { zone, now }
    }
}

fn cached_boundaries<'a>(
    now: Timestamp,
    mut load_year: impl FnMut(i16) -> io::Result<LocalYear<'a>> + 'a,
) -> impl FnMut(DateTime) -> io::Result<Option<Timestamp>> + 'a {
    // A scan can cross New Year. Keep even and odd years separately so an
    // overnight rule followed by another rule on the same day reuses both.
    let mut years: [Option<(i16, LocalYear<'a>)>; 2] = [None, None];
    move |civil| {
        let year = civil.year();
        let slot = &mut years[usize::from(year % 2 != 0)];
        let (_, rules) = match slot {
            Some(entry) if entry.0 == year => entry,
            _ => slot.insert((year, load_year(year)?)),
        };
        rules.next_after(civil, now)
    }
}

pub(crate) struct LocalZone(DYNAMIC_TIME_ZONE_INFORMATION);

impl LocalZone {
    pub(crate) fn current() -> io::Result<Self> {
        let mut zone = DYNAMIC_TIME_ZONE_INFORMATION::default();
        // SAFETY: zone is writable and is borrowed only for this call.
        if unsafe { GetDynamicTimeZoneInformation(&mut zone) } == TIME_ZONE_ID_INVALID {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(zone))
    }

    fn static_rules(&self) -> Option<TIME_ZONE_INFORMATION> {
        let zone = &self.0;
        if zone.DynamicDaylightTimeDisabled == 0 && zone.TimeZoneKeyName[0] != 0 {
            return None;
        }
        // Disabling dynamic history can still leave fixed transition dates in this snapshot.
        Some(TIME_ZONE_INFORMATION {
            Bias: zone.Bias,
            StandardName: zone.StandardName,
            StandardDate: zone.StandardDate,
            StandardBias: zone.StandardBias,
            DaylightName: zone.DaylightName,
            DaylightDate: zone.DaylightDate,
            DaylightBias: zone.DaylightBias,
        })
    }

    fn year(&self, year: i16) -> io::Result<LocalYear<'_>> {
        let rules = if let Some(rules) = self.static_rules() {
            rules
        } else {
            let mut rules = TIME_ZONE_INFORMATION::default();
            let year = u16::try_from(year).map_err(io::Error::other)?;
            // SAFETY: the captured zone is initialized, and rules is writable through the call.
            if unsafe { GetTimeZoneInformationForYear(year, &self.0, &mut rules) } == 0 {
                return Err(io::Error::last_os_error());
            }
            rules
        };
        Ok(LocalYear { zone: self, rules })
    }

    pub(crate) fn at(&self, instant: Timestamp) -> io::Result<ZonedDateTime> {
        let utc = Offset::UTC.to_datetime(instant);
        let local = self.civil_at(utc)?;
        let seconds =
            i32::try_from(local.duration_since(utc).as_secs()).map_err(io::Error::other)?;
        let offset = windows_offset(seconds)?;
        // Use the offset at this instant to retain precision below SYSTEMTIME's milliseconds.
        Ok(instant.to_zoned_datetime(offset.to_time_zone()))
    }

    fn civil_at(&self, utc: DateTime) -> io::Result<DateTime> {
        let windows_utc = system_time(utc)?;
        let mut local = SYSTEMTIME::default();
        let success = if let Some(rules) = self.static_rules() {
            // SAFETY: rules and utc are initialized. local is a writable SYSTEMTIME.
            unsafe { SystemTimeToTzSpecificLocalTime(&rules, &windows_utc, &mut local) }
        } else {
            // SAFETY: the zone and utc are initialized. local is a writable SYSTEMTIME.
            unsafe { SystemTimeToTzSpecificLocalTimeEx(&self.0, &windows_utc, &mut local) }
        };
        if success == 0 {
            return Err(io::Error::last_os_error());
        }
        civil_time(&local, utc.subsec_nanosecond())
    }
}

pub(crate) fn local_time(instant: Timestamp) -> io::Result<ZonedDateTime> {
    LocalZone::current()?.at(instant)
}

pub(crate) fn local_date_today() -> Date {
    let now = Timestamp::now();
    local_time(now).map_or_else(
        |_| Offset::UTC.to_datetime(now).date(),
        |local| local.date(),
    )
}

pub(crate) fn rfc3339_fraction_digits(instant: Timestamp) -> usize {
    let nanos = instant.subsec_nanosecond();
    if nanos == 0 {
        0
    } else if nanos % 1_000_000 == 0 {
        3
    } else if nanos % 1_000 == 0 {
        6
    } else {
        9
    }
}

struct LocalYear<'a> {
    zone: &'a LocalZone,
    rules: TIME_ZONE_INFORMATION,
}

impl LocalYear<'_> {
    fn next_after(&self, civil: DateTime, now: Timestamp) -> io::Result<Option<Timestamp>> {
        let rules = &self.rules;
        let bias = |additional: i32| -> io::Result<Timestamp> {
            let seconds = rules
                .Bias
                .checked_add(additional)
                .and_then(|minutes| minutes.checked_mul(-60))
                .ok_or_else(|| io::Error::other("Invalid Windows time zone bias."))?;
            windows_offset(seconds)?
                .to_timestamp(civil)
                .map_err(io::Error::other)
        };
        if rules.StandardDate.wMonth == 0 && rules.DaylightDate.wMonth == 0 {
            let current = bias(0)?;
            return Ok((current > now).then_some(current));
        }
        let mut next = None;
        for phase in [rules.StandardBias, rules.DaylightBias] {
            let candidate = bias(phase)?;
            if candidate <= now || next.is_some_and(|next| candidate >= next) {
                continue;
            }
            // A round trip rejects nonexistent times and admits either instant in a repeated hour.
            if self.zone.civil_at(Offset::UTC.to_datetime(candidate))? == civil {
                next = Some(candidate);
            }
        }
        Ok(next)
    }
}

fn windows_offset(seconds: i32) -> io::Result<Offset> {
    if seconds.unsigned_abs() >= 86_400 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid Windows time zone offset.",
        ));
    }
    Offset::from_seconds(seconds).map_err(io::Error::other)
}

fn system_time(civil: DateTime) -> io::Result<SYSTEMTIME> {
    Ok(SYSTEMTIME {
        wYear: civil.year().try_into().map_err(io::Error::other)?,
        wMonth: civil.month() as u16,
        wDay: civil.day() as u16,
        wHour: civil.hour() as u16,
        wMinute: civil.minute() as u16,
        wSecond: civil.second() as u16,
        wMilliseconds: civil.millisecond() as u16,
        ..Default::default()
    })
}

fn civil_time(native: &SYSTEMTIME, nanos: i32) -> io::Result<DateTime> {
    DateTime::new(
        native.wYear.try_into().map_err(io::Error::other)?,
        native.wMonth.try_into().map_err(io::Error::other)?,
        native.wDay.try_into().map_err(io::Error::other)?,
        native.wHour.try_into().map_err(io::Error::other)?,
        native.wMinute.try_into().map_err(io::Error::other)?,
        native.wSecond.try_into().map_err(io::Error::other)?,
        nanos,
    )
    .map_err(io::Error::other)
}

#[cfg(test)]
pub(crate) fn test_zone(name: &str) -> LocalZone {
    use windows_sys::Win32::{Foundation::NO_ERROR, System::Time::EnumDynamicTimeZoneInformation};

    let name: Vec<_> = name.encode_utf16().chain([0]).collect();
    for index in 0.. {
        let mut zone = DYNAMIC_TIME_ZONE_INFORMATION::default();
        // SAFETY: zone is writable and remains borrowed only for this call.
        if unsafe { EnumDynamicTimeZoneInformation(index, &mut zone) } != NO_ERROR {
            break;
        }
        if zone.TimeZoneKeyName.starts_with(&name) {
            return LocalZone(zone);
        }
    }
    panic!("Test time zone is missing from Windows.");
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::date;

    #[test]
    fn boundary_scan_reads_each_year_only_when_first_needed() {
        let zone = test_zone("UTC");
        let reads = std::cell::Cell::new(0);
        let mut resolve = cached_boundaries(Timestamp::MIN, |year| {
            reads.set(reads.get() + 1);
            zone.year(year)
        });
        assert_eq!(reads.get(), 0);
        for (year, expected) in [(2026, 1), (2026, 1), (2027, 2), (2026, 2), (2027, 2)] {
            let civil = date(year, 1, 1).at(8, 0, 0, 0);
            assert_eq!(
                resolve(civil).unwrap(),
                Some(Offset::UTC.to_timestamp(civil).unwrap())
            );
            assert_eq!(reads.get(), expected);
        }
    }

    #[test]
    fn disabled_daylight_saving_uses_the_captured_fixed_bias() {
        let mut zone = test_zone("Eastern Standard Time");
        zone.0.DynamicDaylightTimeDisabled = 1;
        zone.0.DaylightDate = SYSTEMTIME::default();
        zone.0.StandardDate = SYSTEMTIME::default();
        let local = date(2026, 7, 1).at(8, 0, 0, 123_456_789);
        let instant = "2026-07-01T13:00:00.123456789Z".parse().unwrap();
        assert_eq!(zone.at(instant).unwrap().datetime(), local);
        assert_eq!(
            zone.year(2026)
                .unwrap()
                .next_after(local, Timestamp::MIN)
                .unwrap(),
            Some(instant)
        );
    }

    #[test]
    fn utc_formats_keep_their_fraction_width_and_offset() {
        for (nanos, fraction) in [
            (0, ""),
            (10_000_000, ".010"),
            (100_000, ".000100"),
            (5, ".000000005"),
        ] {
            let instant = Timestamp::new(1_767_225_600, nanos).unwrap();
            let precision = rfc3339_fraction_digits(instant);
            let offset = instant.display_with_offset(Offset::UTC);
            assert_eq!(
                format!("{instant:.precision$}"),
                format!("2026-01-01T00:00:00{fraction}Z")
            );
            assert_eq!(
                format!("{offset:.precision$}"),
                format!("2026-01-01T00:00:00{fraction}+00:00")
            );
        }
    }
}
