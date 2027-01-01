//! Human-readable sizes and dates for terminal output.

pub use steamcli_core::format::size;

const SECONDS_PER_DAY: u64 = 86_400;

/// `1 file`, `2 files`.
pub fn files(n: impl Into<u64>) -> String {
    match n.into() {
        1 => "1 file".to_string(),
        n => format!("{n} files"),
    }
}

/// Unix time → `YYYY-MM-DD` (UTC).
pub fn date(unix: u64) -> String {
    let (y, m, d) = civil_from_days((unix / SECONDS_PER_DAY) as i64);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Unix time → `YYYY-MM-DD HH:MM UTC`.
pub fn time(unix: u64) -> String {
    let minutes = unix % SECONDS_PER_DAY / 60;
    format!("{} {:02}:{:02} UTC", date(unix), minutes / 60, minutes % 60)
}

/// Days since 1970-01-01 → (year, month, day); Howard Hinnant's algorithm.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// Text from Steam or other computers (names, messages), made safe for
/// the terminal: no control characters, which could move the cursor or
/// recolour it, and no bidirectional overrides, which could make a name
/// read as something else.
pub fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() && !is_bidi_control(*c))
        .collect()
}

/// Invisible formatting: bidirectional controls, zero-width characters,
/// line separators, tags.
fn is_bidi_control(c: char) -> bool {
    matches!(
        c,
        '\u{061c}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{2069}'
            | '\u{feff}'
            | '\u{e0000}'..='\u{e007f}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_files() {
        assert_eq!(files(0u32), "0 files");
        assert_eq!(files(1u32), "1 file");
        assert_eq!(files(2u64), "2 files");
    }

    #[test]
    fn times() {
        assert_eq!(time(1_700_000_000), "2023-11-14 22:13 UTC");
        assert_eq!(time(0), "1970-01-01 00:00 UTC");
    }

    #[test]
    fn cleans_terminal_text() {
        assert_eq!(clean("a\u{1b}[31mb\nc"), "a[31mbc");
        assert_eq!(clean("save\u{202e}vas.exe"), "savevas.exe");
        assert_eq!(clean("\u{2066}x\u{2069}\u{200f}"), "x");
        assert_eq!(clean("a\u{200b}\u{feff}\u{2028}\u{e0041}\u{061c}b"), "ab");
        assert_eq!(clean("Café 東京"), "Café 東京");
    }

    #[test]
    fn dates() {
        assert_eq!(date(0), "1970-01-01");
        assert_eq!(date(951_782_400), "2000-02-29");
        assert_eq!(date(1_700_000_000), "2023-11-14");
        assert_eq!(date(4_102_444_800), "2100-01-01");
    }
}
