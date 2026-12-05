//! Checks the scrubbed Claude Code / agy `.vt` byte captures the benches replay (#373).

use std::path::PathBuf;

use owo_mux_app::GhosttyTerminalBackend;
use owo_mux_core::{CoreError, TerminalBackend, TerminalSize};

/// Capture files under `benches/fixtures/`, one per recorded agent scenario.
const CAPTURES: [&str; 4] = [
    "claude_reply.vt",
    "claude_redraw.vt",
    "agy_session.vt",
    "agy_redraw.vt",
];

/// Markers of unscrubbed personal data: home and volume paths, mail addresses, `file://` URLs.
const PERSONAL_MARKERS: [&str; 5] = ["/Users/", "/Volumes/", "@gmail.", "@icloud.", "file://"];

fn read_capture(name: &str) -> Result<Vec<u8>, CoreError> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("benches/fixtures")
        .join(name);
    std::fs::read(&path)
        .map_err(|err| CoreError::backend("read capture", format!("{path:?}: {err}")))
}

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
fn captures_carry_no_personal_data() -> Result<(), CoreError> {
    for name in CAPTURES {
        let bytes = read_capture(name)?;
        let text = String::from_utf8_lossy(&bytes);
        for marker in PERSONAL_MARKERS {
            assert!(!text.contains(marker), "{name} still contains {marker:?}");
        }
        assert!(!has_unscrubbed_uuid(&bytes), "{name} still contains a UUID");
    }
    Ok(())
}

#[test]
fn captures_render_visible_agent_text() -> Result<(), CoreError> {
    for name in CAPTURES {
        let bytes = read_capture(name)?;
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
