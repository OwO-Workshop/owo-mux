//! Checks the scrubbed Claude Code / agy `.vt` byte captures the benches replay (#373).

#[allow(dead_code)]
#[path = "../benches/common/mod.rs"]
mod common;

use std::error::Error;

use common::{AGENT_CAPTURES, load_capture};
use owo_mux_app::GhosttyTerminalBackend;
use owo_mux_core::{TerminalBackend, TerminalSize};

/// Markers of unscrubbed personal data: home and volume paths, mail addresses, `file://` URLs.
const PERSONAL_MARKERS: [&str; 5] = ["/Users/", "/Volumes/", "@gmail.", "@icloud.", "file://"];

/// True when `bytes` holds a UUID other than the all-zero one the scrubber writes.
fn has_unscrubbed_uuid(bytes: &[u8]) -> bool {
    const SHAPE: &[u8] = b"xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx";
    bytes.windows(SHAPE.len()).any(|window| {
        window.iter().zip(SHAPE).all(|(&byte, &shape)| match shape {
            b'-' => byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        }) && window.iter().any(|&byte| byte != b'0' && byte != b'-')
    })
}

#[test]
fn captures_carry_no_personal_data() -> Result<(), Box<dyn Error>> {
    for name in AGENT_CAPTURES {
        let bytes = load_capture(name)?;
        let text = String::from_utf8_lossy(&bytes);
        for marker in PERSONAL_MARKERS {
            assert!(!text.contains(marker), "{name} still contains {marker:?}");
        }
        assert!(!has_unscrubbed_uuid(&bytes), "{name} still contains a UUID");
    }
    Ok(())
}

#[test]
fn captures_render_visible_agent_text() -> Result<(), Box<dyn Error>> {
    for name in AGENT_CAPTURES {
        let bytes = load_capture(name)?;
        assert!(
            bytes.len() > 4 * 1024,
            "{name} is too small to be a real capture"
        );
        let mut terminal = GhosttyTerminalBackend::new(TerminalSize::new(120, 40, 8, 16)?)?;
        terminal.feed_bytes(&bytes)?;
        let visible = terminal
            .snapshot()?
            .cells
            .iter()
            .filter(|cell| !cell.glyph.is_empty())
            .count();
        assert!(
            visible > 100,
            "{name} rendered only {visible} non-blank cells"
        );
    }
    Ok(())
}
