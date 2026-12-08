//! QR codes for the login challenge URL: Unicode blocks for the terminal,
//! SVG for the web page, PNG for programs (`--json`).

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

/// Quiet zone around a PNG code, in modules (the standard's minimum).
const PNG_QUIET: usize = 4;
/// Pixels per module in a PNG code.
const PNG_SCALE: usize = 8;

/// A PNG image: black modules on white, with the quiet zone, 8 px per
/// module (about 330 px for a login code).
pub fn png(data: &str) -> Option<Vec<u8>> {
    let code = QrCode::new(data.as_bytes()).ok()?;
    let modules = code.width();
    let colors = code.to_colors();
    let size = (modules + 2 * PNG_QUIET) * PNG_SCALE;
    let dark = |x: usize, y: usize| {
        let (mx, my) = (x / PNG_SCALE, y / PNG_SCALE);
        let inside = (PNG_QUIET..PNG_QUIET + modules).contains(&mx)
            && (PNG_QUIET..PNG_QUIET + modules).contains(&my);
        inside && colors[(my - PNG_QUIET) * modules + (mx - PNG_QUIET)] == qrcode::Color::Dark
    };
    let pixels: Vec<u8> = (0..size * size)
        .map(|i| if dark(i % size, i / size) { 0 } else { 255 })
        .collect();
    let side = u32::try_from(size).ok()?;
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, side, side);
    encoder.set_color(png::ColorType::Grayscale);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().ok()?;
    writer.write_image_data(&pixels).ok()?;
    writer.finish().ok()?;
    Some(out)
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

    #[test]
    fn renders_png() {
        let bytes = png(URL).unwrap();
        let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
        let mut reader = decoder.read_info().unwrap();
        let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut pixels).unwrap();
        let modules = QrCode::new(URL.as_bytes()).unwrap().width();
        let side = (modules + 2 * PNG_QUIET) * PNG_SCALE;
        assert_eq!((info.width as usize, info.height as usize), (side, side));
        let at = |x: usize, y: usize| pixels[y * side + x];
        assert_eq!(at(0, 0), 255, "quiet zone is white");
        let corner = PNG_QUIET * PNG_SCALE;
        assert_eq!(at(corner, corner), 0, "finder pattern is black");
    }
}
