//! Syntax highlighting for the text preview, delegated out-of-process to
//! `folderfox-preview-worker` (`syntect` + `two-face`, `FEN-011`).

use std::ops::Range;

/// A coloured run of the text: byte range, RGB, bold, italic.
pub type Span = (Range<usize>, [u8; 3], bool, bool);

/// Coloured runs for `text`, or `None` when the language is unknown or the
/// preview worker is unavailable (shown plain then).
pub fn highlight(text: &str, name: &str, ext: &str, dark: bool) -> Option<Vec<Span>> {
    let spans = crate::preview_client::code_highlight(text, name, ext, dark)?;
    Some(
        spans
            .into_iter()
            .filter(|&(start, end, ..)| {
                start <= end
                    && end <= text.len()
                    && text.is_char_boundary(start)
                    && text.is_char_boundary(end)
            })
            .map(|(start, end, rgb, bold, italic)| (start..end, rgb, bold, italic))
            .collect(),
    )
}
