//! Sizes as text.

const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
/// The smallest value `{:.1}` prints as `1024.0`.
const ROUNDS_UP: f64 = 1023.95;

/// `1536` → `1.5 KiB`; bytes stay whole (`512 B`).
pub fn size(bytes: u64) -> String {
    let mut value = bytes as f64;
    let mut unit = 0;
    // Move up a unit before rounding would show "1024.0 KiB".
    while value >= ROUNDS_UP && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(size(0), "0 B");
        assert_eq!(size(1023), "1023 B");
        assert_eq!(size(1536), "1.5 KiB");
        assert_eq!(size(1024 * 1024 - 1), "1.0 MiB");
        assert_eq!(size(5 * 1024 * 1024 * 1024), "5.0 GiB");
        assert_eq!(size(u64::MAX), "16777216.0 TiB");
    }
}
