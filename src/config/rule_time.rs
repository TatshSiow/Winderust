use std::{fmt, str::FromStr};

use jiff::civil::Time;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// A By Time rule's minute-precision local clock time.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RuleTime(Time);

#[derive(Debug, thiserror::Error)]
#[error("Expected a valid local time in HH:MM format.")]
pub struct InvalidRuleTime;

impl RuleTime {
    pub const fn from_hm(hour: u32, minute: u32) -> Option<Self> {
        if hour >= 24 || minute >= 60 {
            return None;
        }
        Some(Self(Time::constant(hour as i8, minute as i8, 0, 0)))
    }

    pub const fn as_time(self) -> Time {
        self.0
    }
}

impl FromStr for RuleTime {
    type Err = InvalidRuleTime;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        fn number(value: &str) -> Option<u32> {
            let value = value.trim_start();
            if !(1..=2).contains(&value.len()) || !value.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            value.parse().ok()
        }
        let parse = || {
            let (hour, minute) = value.split_once(':')?;
            Self::from_hm(number(hour)?, number(minute)?)
        };
        parse().ok_or(InvalidRuleTime)
    }
}

impl fmt::Display for RuleTime {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{:02}:{:02}", self.0.hour(), self.0.minute())
    }
}

impl Serialize for RuleTime {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for RuleTime {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parsing_preserves_clock_bounds_and_canonicalizes_minutes() {
        for (input, expected) in [
            ("00:00", "00:00"),
            ("23:59", "23:59"),
            ("9:5", "09:05"),
            (" 9: 5", "09:05"),
        ] {
            let time: RuleTime = input.parse().unwrap();
            assert_eq!(time.to_string(), expected);
            assert_eq!(time.as_time().strftime("%H:%M").to_string(), expected);
        }
        for input in [
            "",
            "25:00",
            "12:60",
            "12:30:00",
            "not a time",
            "9 :5",
            "9:5 ",
            "+9:05",
            "9:005",
        ] {
            assert!(input.parse::<RuleTime>().is_err(), "{input}");
        }
        assert!(RuleTime::from_hm(24, 0).is_none());
        assert!(RuleTime::from_hm(0, 60).is_none());
    }

    #[test]
    fn serde_keeps_hh_mm_strings_and_rejects_invalid_times() {
        #[derive(Debug, Serialize, Deserialize)]
        struct Clock {
            time: RuleTime,
        }
        let clock: Clock = toml::from_str("time = '9:5'").unwrap();
        let saved = toml::to_string(&clock).unwrap();
        assert_eq!(saved, "time = \"09:05\"\n");
        assert_eq!(toml::from_str::<Clock>(&saved).unwrap().time, clock.time);
        assert!(toml::from_str::<Clock>("time = '25:00'").is_err());
    }
}
