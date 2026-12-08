//! QR codes for the login challenge URL: Unicode blocks for the terminal,
//! SVG for the web page.

use qrcode::QrCode;
use qrcode::render::{svg, unicode};

/// Two modules per character cell. Colors are inverted so the code reads
/// correctly on the usual dark terminal background (like `qrencode -t UTF8`).
pub fn terminal(data: &str) -> Option<String> {
    let code = QrCode::new(data.as_bytes()).ok()?;
    Some(
        code.render::<unicode::Dense1x2>()
            .dark_color(unicode::Dense1x2::Light)
            .light_color(unicode::Dense1x2::Dark)
            .quiet_zone(true)
            .build(),
    )
}

/// A standalone SVG image, at least 256 px wide.
pub fn svg(data: &str) -> Option<String> {
    let code = QrCode::new(data.as_bytes()).ok()?;
    Some(
        code.render::<svg::Color<'_>>()
            .min_dimensions(256, 256)
            .quiet_zone(true)
            .build(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const URL: &str = "https://s.team/q/1/1234567890123456789";

    #[test]
    fn renders_terminal_blocks() {
        let text = terminal(URL).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert!(lines.len() > 10);
        assert!(text.contains('█') || text.contains('▀') || text.contains('▄'));
        let width = lines[0].chars().count();
        assert!(
            lines.iter().all(|l| l.chars().count() == width),
            "square output"
        );
    }

    #[test]
    fn renders_svg() {
        let svg = svg(URL).unwrap();
        assert!(svg.contains("<svg") && svg.contains("</svg>"));
    }

    #[test]
    fn rejects_data_too_large_for_a_qr_code() {
        let huge = "x".repeat(8000);
        assert!(terminal(&huge).is_none());
        assert!(svg(&huge).is_none());
    }
}
