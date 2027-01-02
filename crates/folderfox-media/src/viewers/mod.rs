//! Format readers for the preview pane. Everything here is synchronous,
//! UI-free and runs on background threads; the preview turns the results into
//! GPUI elements. Readers must bound their memory and time on hostile or huge
//! files and return `Err` with a short Russian message instead of panicking.

pub mod audio;
pub(crate) mod av1_pipe;
pub mod code;
pub mod docrender;
pub mod eml;
pub mod epub;
pub mod exe;
pub mod ffmpeg;
pub mod figma;
pub mod font;
pub mod hex;
pub mod numfmt;
pub mod office;
pub mod pdf;
pub mod psd;
pub mod raw;
pub mod regular;
pub mod spreadsheet;
pub mod step;
pub mod textstream;
pub mod svg;
pub mod torrent;
pub mod util;
pub mod xdg;

/// A decoded picture: width, height and top-down BGRA pixels with straight
/// (not premultiplied) alpha, which is what GPUI's `RenderImage` expects.
pub type Bgra = (u32, u32, Vec<u8>);

/// Label/value lines shown under a preview ("Размер", "2480 × 3508").
pub type Info = Vec<(String, String)>;

/// Largest side of pictures handed to the preview; larger ones are scaled down.
pub const MAX_SIDE: u32 = 1600;

/// Largest side of whole pages and drawings rendered again for the loupe.
pub const DETAIL_SIDE: u32 = 4096;

/// Largest side of pictures the readers return. The preview shows them at
/// most `MAX_SIDE` and keeps the rest for the loupe.
pub const FULL_SIDE: u32 = 6144;

/// RGBA8 (straight alpha) to `Bgra`, scaled down to fit `FULL_SIDE`.
pub fn rgba_to_bgra(img: image::RgbaImage) -> Bgra {
    util::rgba_to_bgra(img)
}
