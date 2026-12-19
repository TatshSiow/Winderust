#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TimerResolutionSnapshot {
    pub enabled: bool,
    pub requested_100ns: Option<u32>,
    pub maximum_100ns: Option<u32>,
    pub minimum_100ns: Option<u32>,
    pub observation_paused: bool,
    pub waiting_for_power_source: bool,
    pub last_error: Option<String>,
}

pub fn format_resolution_ms(value_100ns: u32) -> String {
    let milliseconds = value_100ns as f64 / 10_000.0;
    if milliseconds >= 10.0 {
        format!("{milliseconds:.3} ms")
    } else if milliseconds >= 1.0 {
        format!("{milliseconds:.2} ms")
    } else {
        format!("{milliseconds:.3} ms")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolution_format_uses_milliseconds() {
        assert_eq!(format_resolution_ms(160_000), "16.000 ms");
        assert_eq!(format_resolution_ms(20_000), "2.00 ms");
        assert_eq!(format_resolution_ms(10_000), "1.00 ms");
    }
}
