//! `folderfox-preview-worker --av1`: one AV1 picture from stdin, its planes to
//! stdout, then the process ends.
//!
//! The decoder answers damaged data with a panic inside `extern "C"`
//! functions, which ends the whole process. Here that costs one picture.
//!
//! Out: five `u32` (width, height, bits, flags, matrix), then the planes row
//! by row without padding; samples take two bytes above 8 bits. All numbers
//! are little-endian. Flags: 1 colour halved in width, 2 in height, 4 no
//! colour planes, 8 full range.

use std::io::{Read as _, Write as _};
use std::ptr::NonNull;

use rav1d::include::dav1d::data::Dav1dData;
use rav1d::include::dav1d::headers::{DAV1D_PIXEL_LAYOUT_I400, DAV1D_PIXEL_LAYOUT_I420, DAV1D_PIXEL_LAYOUT_I444};
use rav1d::include::dav1d::picture::Dav1dPicture;
use rav1d::src::lib::*;

const MAX_PIXELS: u32 = 100_000_000;
const MAX_INPUT: u64 = 512 << 20;

/// The exit code of the process.
pub fn run() -> i32 {
    // Any panic, on a thread of the decoder too, ends the process at once:
    // no crash report and no wait for a lost thread.
    std::panic::set_hook(Box::new(|_| std::process::exit(1)));
    let mut obu = Vec::new();
    if std::io::stdin().lock().take(MAX_INPUT).read_to_end(&mut obu).is_err() || obu.is_empty() {
        return 1;
    }
    match decode(&obu) {
        Some(out) => {
            let mut stdout = std::io::stdout().lock();
            i32::from(stdout.write_all(&out).and_then(|()| stdout.flush()).is_err())
        }
        None => 1,
    }
}

/// What is not released here goes with the process.
fn decode(obu: &[u8]) -> Option<Vec<u8>> {
    let mut settings = std::mem::MaybeUninit::uninit();
    let mut context = None;
    let mut data = Dav1dData::default();
    let mut pic = Dav1dPicture::default();
    // SAFETY: the calls follow the dav1d protocol: defaults fill the
    // settings, every pointer is to a live local, `obu.len()` bytes are
    // written to the buffer made for them, and the picture is never released.
    unsafe {
        dav1d_default_settings(NonNull::new_unchecked(settings.as_mut_ptr()));
        let mut settings = settings.assume_init();
        settings.n_threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(8)) as _;
        settings.max_frame_delay = 1;
        settings.frame_size_limit = MAX_PIXELS;
        if dav1d_open(Some(NonNull::from(&mut context)), Some(NonNull::from(&mut settings))).0 < 0 || context.is_none() {
            return None;
        }
        let buf = dav1d_data_create(Some(NonNull::from(&mut data)), obu.len());
        if buf.is_null() {
            return None;
        }
        std::ptr::copy_nonoverlapping(obu.as_ptr(), buf, obu.len());
        // Each turn hands over data and asks for the picture.
        for _ in 0..64 {
            if data.sz > 0 {
                let _ = dav1d_send_data(context, Some(NonNull::from(&mut data)));
            }
            if dav1d_get_picture(context, Some(NonNull::from(&mut pic))).0 >= 0 {
                return planes(&pic);
            }
        }
    }
    None
}

/// # Safety
/// `pic` must be a picture the decoder returned and not released yet.
unsafe fn planes(pic: &Dav1dPicture) -> Option<Vec<u8>> {
    let (w, h, bits) = (usize::try_from(pic.p.w).ok()?, usize::try_from(pic.p.h).ok()?, pic.p.bpc as u32);
    let layout = pic.p.layout;
    let mono = layout == DAV1D_PIXEL_LAYOUT_I400;
    let half = (!mono && layout != DAV1D_PIXEL_LAYOUT_I444, layout == DAV1D_PIXEL_LAYOUT_I420);
    // SAFETY: a returned picture has its sequence header.
    let seq = unsafe { pic.seq_hdr?.as_ref() };
    let flags = u32::from(half.0) | u32::from(half.1) << 1 | u32::from(mono) << 2 | u32::from(seq.color_range != 0) << 3;
    let mut out = Vec::new();
    for n in [w as u32, h as u32, bits, flags, seq.mtrx as u32] {
        out.extend(n.to_le_bytes());
    }
    let sample = if bits == 8 { 1 } else { 2 };
    for i in 0..if mono { 1 } else { 3 } {
        let (pw, ph) = if i == 0 { (w, h) } else { (w.div_ceil(1 + half.0 as usize), h.div_ceil(1 + half.1 as usize)) };
        let base = pic.data[i]?.as_ptr().cast::<u8>().cast_const();
        let stride = pic.stride[(i > 0) as usize];
        out.reserve(pw * ph * sample);
        for y in 0..ph {
            // SAFETY: the plane has `ph` rows `stride` bytes apart, each with
            // `pw` samples of `sample` bytes. Both systems are little-endian.
            out.extend_from_slice(unsafe { std::slice::from_raw_parts(base.offset(stride * y as isize), pw * sample) });
        }
    }
    Some(out)
}
