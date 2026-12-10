pub(crate) const KIBIBYTE: u64 = 1024;
pub(crate) const MEBIBYTE: u64 = KIBIBYTE * 1024;
const GIBIBYTE: u64 = MEBIBYTE * 1024;
const TEBIBYTE: u64 = GIBIBYTE * 1024;

pub(crate) fn capacity_label(bytes: u64) -> String {
    let (value, unit) = capacity_parts(bytes);
    if unit == "B" {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {unit}")
    }
}

pub(crate) fn capacity_parts(bytes: u64) -> (f64, &'static str) {
    for (scale, unit) in [
        (TEBIBYTE, "TiB"),
        (GIBIBYTE, "GiB"),
        (MEBIBYTE, "MiB"),
        (KIBIBYTE, "KiB"),
    ] {
        if bytes >= scale {
            return (bytes as f64 / scale as f64, unit);
        }
    }
    (bytes as f64, "B")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capacity_switches_units_at_binary_boundaries() {
        for (bytes, label) in [
            (KIBIBYTE - 1, "1023 B"),
            (KIBIBYTE, "1.0 KiB"),
            (1_000_000, "976.6 KiB"),
            (MEBIBYTE, "1.0 MiB"),
            (GIBIBYTE, "1.0 GiB"),
            (TEBIBYTE, "1.0 TiB"),
        ] {
            assert_eq!(capacity_label(bytes), label);
        }
    }
}
