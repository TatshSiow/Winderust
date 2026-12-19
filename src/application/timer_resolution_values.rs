use crate::features::advanced_controls::timer_resolution::normalize_desired_resolution;

pub(crate) struct ParsedResolution {
    pub(crate) entered_ms: f64,
    pub(crate) bounded_ms: f64,
    pub(crate) desired_100ns: u32,
}

pub(crate) fn parse_resolution(value: &str, min: u32, max: u32) -> Option<ParsedResolution> {
    let value = value.trim();
    let value = value
        .strip_suffix("ms")
        .or_else(|| value.strip_suffix("MS"))
        .or_else(|| value.strip_suffix("Ms"))
        .or_else(|| value.strip_suffix("mS"))
        .unwrap_or(value)
        .trim();
    if !value.bytes().any(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let entered_ms = value.parse::<f64>().ok()?;
    let lower = min.min(max).max(1);
    let upper = min.max(max).max(lower);
    let to_ms = |units| f64::from(units) / 10_000.0;
    let bounded_ms = entered_ms.clamp(
        to_ms(1_000_u32.clamp(lower, upper)),
        to_ms(10_000_000_u32.clamp(lower, upper)),
    );
    let desired_100ns =
        normalize_desired_resolution((bounded_ms * 10_000.0).round() as u32, min, max);
    Some(ParsedResolution {
        entered_ms,
        bounded_ms,
        desired_100ns,
    })
}
