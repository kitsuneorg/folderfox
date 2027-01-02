//! Audio waveform peak extraction (PCM WAV) and RGBA colour/luma histogram.
//!
//! Pure standard-library implementation with strict read bounds and zero extra
//! dependencies so preview workers and inspectors stay fast and predictable.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// Hard upper bound on total bytes read while extracting a WAV waveform (64 MiB).
const MAX_WAV_BYTES: u64 = 64 * 1024 * 1024;
/// Up to this `data` size every frame is read exactly; larger files stride-sample.
const MAX_DIRECT_READ_BYTES: u64 = 4 * 1024 * 1024;
/// Maximum number of frames sampled in stride mode on very large WAV files.
const MAX_STRIDE_FRAMES: u64 = 262_144;
/// Reusable streaming buffer size for direct WAV reads.
const READ_BUF_BYTES: usize = 64 * 1024;
/// Upper bound on RIFF subchunks walked before rejecting the file.
const MAX_CHUNKS: usize = 256;
/// Maximum supported PCM channel count.
const MAX_CHANNELS: u16 = 32;
/// Maximum requested waveform bucket count.
const MAX_BUCKETS: usize = 16_384;

/// `KSDATAFORMAT_SUBTYPE_PCM` GUID bytes as stored in `WAVE_FORMAT_EXTENSIBLE`.
const PCM_SUBFORMAT_GUID: [u8; 16] = [
    0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71,
];

/// RGB and Rec.709 luminance histogram (256 bins per channel).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Histogram {
    pub r: [u32; 256],
    pub g: [u32; 256],
    pub b: [u32; 256],
    pub luma: [u32; 256],
    pub max_bin: u32,
}

impl Default for Histogram {
    fn default() -> Self {
        Self {
            r: [0; 256],
            g: [0; 256],
            b: [0; 256],
            luma: [0; 256],
            max_bin: 0,
        }
    }
}

/// Normalizes an absolute 16-bit PCM amplitude (`0..=32768`) into `0..=255`.
fn normalize_peak(max_abs: u16) -> u8 {
    ((u32::from(max_abs) * 255) / 32_767).min(255) as u8
}

/// Computes normalized `0..=255` peak amplitude buckets from interleaved `i16` PCM.
///
/// Returns an empty vector if `samples` is empty, `channels == 0`, `buckets == 0`,
/// or `samples` does not contain a single complete frame.
pub fn compute_peaks_i16(samples: &[i16], channels: usize, buckets: usize) -> Vec<u8> {
    if samples.is_empty() || channels == 0 || buckets == 0 {
        return Vec::new();
    }
    let frames = samples.len() / channels;
    if frames == 0 {
        return Vec::new();
    }

    let mut out = Vec::with_capacity(buckets);
    let frames_u128 = frames as u128;
    let buckets_u128 = buckets as u128;

    for b in 0..buckets {
        let start = ((b as u128) * frames_u128) / buckets_u128;
        let mut end = (((b as u128) + 1) * frames_u128) / buckets_u128;
        if end <= start {
            end = (start + 1).min(frames_u128);
        }
        let start_frame = start as usize;
        let end_frame = end as usize;

        let mut max_abs = 0u16;
        for frame in start_frame..end_frame {
            let base = frame.saturating_mul(channels);
            if let Some(frame_slice) = samples.get(base..base.saturating_add(channels)) {
                for &sample in frame_slice {
                    let abs = sample.unsigned_abs();
                    if abs > max_abs {
                        max_abs = abs;
                    }
                }
            }
        }
        out.push(normalize_peak(max_abs));
    }

    out
}

/// Typed error returned by [`extract_wav_waveform`].
#[derive(Debug)]
pub enum WaveformError {
    Io(std::io::Error),
    InvalidHeader,
    Truncated,
    UnsupportedFormat,
    LimitExceeded,
}

impl std::fmt::Display for WaveformError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "{e}"),
            Self::InvalidHeader => f.write_str("WAV: invalid header"),
            Self::Truncated => f.write_str("WAV: truncated"),
            Self::UnsupportedFormat => f.write_str("WAV: unsupported format"),
            Self::LimitExceeded => f.write_str("WAV: limit exceeded"),
        }
    }
}

impl std::error::Error for WaveformError {}

impl From<std::io::Error> for WaveformError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

#[derive(Clone, Copy)]
struct WavFormat {
    channels: u16,
    bits_per_sample: u16,
    block_align: u16,
}

fn read_exact_bounded(
    file: &mut File,
    buf: &mut [u8],
    bytes_read: &mut u64,
) -> Result<(), WaveformError> {
    let next = bytes_read
        .checked_add(buf.len() as u64)
        .ok_or(WaveformError::LimitExceeded)?;
    if next > MAX_WAV_BYTES {
        return Err(WaveformError::LimitExceeded);
    }
    file.read_exact(buf)?;
    *bytes_read = next;
    Ok(())
}

fn parse_fmt_chunk(
    file: &mut File,
    chunk_size: u64,
    bytes_read: &mut u64,
) -> Result<WavFormat, WaveformError> {
    if chunk_size < 16 {
        return Err(WaveformError::Truncated);
    }
    let to_read = chunk_size.min(40) as usize;
    let mut buf = [0u8; 40];
    let slice = buf
        .get_mut(..to_read)
        .ok_or(WaveformError::LimitExceeded)?;
    read_exact_bounded(file, slice, bytes_read)?;

    let audio_format = u16::from_le_bytes([buf[0], buf[1]]);
    let channels = u16::from_le_bytes([buf[2], buf[3]]);
    let block_align = u16::from_le_bytes([buf[12], buf[13]]);
    let bits_per_sample = u16::from_le_bytes([buf[14], buf[15]]);

    let is_pcm = match audio_format {
        1 => true,
        0xFFFE => chunk_size >= 40 && buf.get(24..40) == Some(PCM_SUBFORMAT_GUID.as_slice()),
        _ => false,
    };
    if !is_pcm {
        return Err(WaveformError::UnsupportedFormat);
    }
    if channels == 0 || channels > MAX_CHANNELS {
        return Err(WaveformError::UnsupportedFormat);
    }
    if !matches!(bits_per_sample, 8 | 16 | 24) {
        return Err(WaveformError::UnsupportedFormat);
    }
    let bytes_per_sample = bits_per_sample / 8;
    let expected_align = channels.saturating_mul(bytes_per_sample);
    if block_align == 0 || block_align != expected_align {
        return Err(WaveformError::InvalidHeader);
    }

    Ok(WavFormat { channels, bits_per_sample, block_align })
}

fn frame_peak_abs(frame: &[u8], fmt: WavFormat) -> u16 {
    let mut max_abs = 0u16;
    let channels = usize::from(fmt.channels);
    match fmt.bits_per_sample {
        8 => {
            for &b in frame.iter().take(channels) {
                let abs = (i16::from(b) - 128).saturating_mul(256).unsigned_abs();
                if abs > max_abs {
                    max_abs = abs;
                }
            }
        }
        16 => {
            for sample in frame.chunks_exact(2).take(channels) {
                let abs = i16::from_le_bytes([sample[0], sample[1]]).unsigned_abs();
                if abs > max_abs {
                    max_abs = abs;
                }
            }
        }
        24 => {
            for sample in frame.chunks_exact(3).take(channels) {
                // High 16 bits of a 24-bit signed LE sample equal `sample_i24 >> 8`.
                let abs = i16::from_le_bytes([sample[1], sample[2]]).unsigned_abs();
                if abs > max_abs {
                    max_abs = abs;
                }
            }
        }
        _ => {}
    }
    max_abs
}

fn extract_direct(
    file: &mut File,
    data_offset: u64,
    total_frames: u64,
    fmt: WavFormat,
    buckets: usize,
    bytes_read: &mut u64,
) -> Result<Vec<u8>, WaveformError> {
    file.seek(SeekFrom::Start(data_offset))?;

    let frame_size = usize::from(fmt.block_align);
    let data_bytes = total_frames
        .checked_mul(frame_size as u64)
        .ok_or(WaveformError::LimitExceeded)?;
    if bytes_read.saturating_add(data_bytes) > MAX_WAV_BYTES {
        return Err(WaveformError::LimitExceeded);
    }

    let aligned_cap = (READ_BUF_BYTES / frame_size).max(1) * frame_size;
    let mut buf = vec![0u8; aligned_cap];
    let mut remaining_frames = total_frames;

    if total_frames < buckets as u64 {
        let mut frame_peaks = Vec::with_capacity(total_frames as usize);
        while remaining_frames > 0 {
            let chunk_frames = remaining_frames.min((aligned_cap / frame_size) as u64) as usize;
            let chunk_bytes = chunk_frames * frame_size;
            let slice = buf
                .get_mut(..chunk_bytes)
                .ok_or(WaveformError::LimitExceeded)?;
            read_exact_bounded(file, slice, bytes_read)?;
            for frame in slice.chunks_exact(frame_size) {
                frame_peaks.push(frame_peak_abs(frame, fmt));
            }
            remaining_frames -= chunk_frames as u64;
        }
        let mut out = Vec::with_capacity(buckets);
        let frames_u128 = frame_peaks.len() as u128;
        let buckets_u128 = buckets as u128;
        for b in 0..buckets {
            let idx = (((b as u128) * frames_u128) / buckets_u128) as usize;
            let peak = frame_peaks.get(idx).copied().unwrap_or(0);
            out.push(normalize_peak(peak));
        }
        return Ok(out);
    }

    let mut bucket_peaks = vec![0u16; buckets];
    let mut frame_idx = 0u64;
    let total_u128 = total_frames as u128;
    let buckets_u128 = buckets as u128;

    while remaining_frames > 0 {
        let chunk_frames = remaining_frames.min((aligned_cap / frame_size) as u64) as usize;
        let chunk_bytes = chunk_frames * frame_size;
        let slice = buf
            .get_mut(..chunk_bytes)
            .ok_or(WaveformError::LimitExceeded)?;
        read_exact_bounded(file, slice, bytes_read)?;
        for frame in slice.chunks_exact(frame_size) {
            let bucket = (((frame_idx as u128) * buckets_u128) / total_u128) as usize;
            let peak = frame_peak_abs(frame, fmt);
            if let Some(slot) = bucket_peaks.get_mut(bucket)
                && peak > *slot
            {
                *slot = peak;
            }
            frame_idx += 1;
        }
        remaining_frames -= chunk_frames as u64;
    }

    Ok(bucket_peaks.into_iter().map(normalize_peak).collect())
}

fn extract_strided(
    file: &mut File,
    data_offset: u64,
    total_frames: u64,
    fmt: WavFormat,
    buckets: usize,
    bytes_read: &mut u64,
) -> Result<Vec<u8>, WaveformError> {
    let frame_size = u64::from(fmt.block_align);
    let remaining_budget = MAX_WAV_BYTES.saturating_sub(*bytes_read);
    let max_by_budget = remaining_budget / frame_size;
    let target_samples = max_by_budget
        .min(MAX_STRIDE_FRAMES)
        .min(total_frames)
        .max(buckets as u64);
    if target_samples == 0 || target_samples > max_by_budget {
        return Err(WaveformError::LimitExceeded);
    }

    let mut frame_buf = vec![0u8; frame_size as usize];
    let mut bucket_peaks = vec![0u16; buckets];
    let total_u128 = total_frames as u128;
    let samples_u128 = target_samples as u128;
    let buckets_u128 = buckets as u128;

    for s in 0..target_samples {
        let frame_idx = (((s as u128) * total_u128) / samples_u128) as u64;
        let offset = data_offset
            .checked_add(
                frame_idx
                    .checked_mul(frame_size)
                    .ok_or(WaveformError::LimitExceeded)?,
            )
            .ok_or(WaveformError::LimitExceeded)?;
        file.seek(SeekFrom::Start(offset))?;
        read_exact_bounded(file, &mut frame_buf, bytes_read)?;

        let bucket = (((frame_idx as u128) * buckets_u128) / total_u128) as usize;
        let peak = frame_peak_abs(&frame_buf, fmt);
        if let Some(slot) = bucket_peaks.get_mut(bucket)
            && peak > *slot
        {
            *slot = peak;
        }
    }

    Ok(bucket_peaks.into_iter().map(normalize_peak).collect())
}

/// Extracts normalized `0..=255` waveform peaks from a PCM WAV file (8/16/24-bit).
///
/// Streams small/medium files directly and stride-samples large files so total
/// bytes read never exceed `MAX_WAV_BYTES` (64 MiB).
pub fn extract_wav_waveform(path: &Path, buckets: usize) -> Result<Vec<u8>, WaveformError> {
    if buckets == 0 {
        return Ok(Vec::new());
    }
    if buckets > MAX_BUCKETS {
        return Err(WaveformError::LimitExceeded);
    }

    let mut file = File::open(path)?;
    let file_len = file.metadata()?.len();
    if file_len < 12 {
        return Err(WaveformError::Truncated);
    }

    let mut bytes_read = 0u64;
    let mut header = [0u8; 12];
    read_exact_bounded(&mut file, &mut header, &mut bytes_read)?;
    if header.get(0..4) != Some(b"RIFF") || header.get(8..12) != Some(b"WAVE") {
        return Err(WaveformError::InvalidHeader);
    }

    let mut pos = 12u64;
    let mut fmt: Option<WavFormat> = None;
    let mut data_span: Option<(u64, u64)> = None;

    for _ in 0..MAX_CHUNKS {
        if pos.saturating_add(8) > file_len {
            break;
        }
        file.seek(SeekFrom::Start(pos))?;
        let mut chunk_hdr = [0u8; 8];
        read_exact_bounded(&mut file, &mut chunk_hdr, &mut bytes_read)?;
        let chunk_id = [chunk_hdr[0], chunk_hdr[1], chunk_hdr[2], chunk_hdr[3]];
        let chunk_size =
            u64::from(u32::from_le_bytes([chunk_hdr[4], chunk_hdr[5], chunk_hdr[6], chunk_hdr[7]]));
        let payload_start = pos.checked_add(8).ok_or(WaveformError::InvalidHeader)?;
        let payload_end = payload_start
            .checked_add(chunk_size)
            .ok_or(WaveformError::InvalidHeader)?;

        match &chunk_id {
            b"fmt " => {
                if payload_end > file_len {
                    return Err(WaveformError::Truncated);
                }
                fmt = Some(parse_fmt_chunk(&mut file, chunk_size, &mut bytes_read)?);
            }
            b"data" => {
                if payload_end > file_len {
                    return Err(WaveformError::Truncated);
                }
                data_span = Some((payload_start, chunk_size));
            }
            _ => {}
        }

        if fmt.is_some() && data_span.is_some() {
            break;
        }

        let padded = chunk_size
            .checked_add(chunk_size & 1)
            .ok_or(WaveformError::InvalidHeader)?;
        pos = payload_start
            .checked_add(padded)
            .ok_or(WaveformError::InvalidHeader)?;
    }

    let fmt = fmt.ok_or(WaveformError::InvalidHeader)?;
    let (data_offset, data_len) = data_span.ok_or(WaveformError::InvalidHeader)?;
    let total_frames = data_len / u64::from(fmt.block_align);
    if total_frames == 0 {
        return Err(WaveformError::Truncated);
    }

    if data_len <= MAX_DIRECT_READ_BYTES {
        extract_direct(&mut file, data_offset, total_frames, fmt, buckets, &mut bytes_read)
    } else {
        extract_strided(&mut file, data_offset, total_frames, fmt, buckets, &mut bytes_read)
    }
}

/// Computes an RGB and Rec.709 luminance histogram from packed RGBA8 pixels.
///
/// Incomplete trailing bytes (`rgba.len() % 4 != 0`) are ignored safely.
pub fn compute_rgba_histogram(rgba: &[u8]) -> Histogram {
    let mut hist = Histogram::default();
    for px in rgba.chunks_exact(4) {
        let r = px[0];
        let g = px[1];
        let b = px[2];
        // Fixed-point Rec.709 luma: 0.2126*R + 0.7152*G + 0.0722*B.
        let luma = ((2126 * u32::from(r) + 7152 * u32::from(g) + 722 * u32::from(b) + 5000)
            / 10_000)
            .min(255) as usize;

        hist.r[usize::from(r)] = hist.r[usize::from(r)].saturating_add(1);
        hist.g[usize::from(g)] = hist.g[usize::from(g)].saturating_add(1);
        hist.b[usize::from(b)] = hist.b[usize::from(b)].saturating_add(1);
        hist.luma[luma] = hist.luma[luma].saturating_add(1);
    }

    let mut max_bin = 0u32;
    for i in 0..256 {
        max_bin = max_bin
            .max(hist.r[i])
            .max(hist.g[i])
            .max(hist.b[i])
            .max(hist.luma[i]);
    }
    hist.max_bin = max_bin;
    hist
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn build_wav(channels: u16, sample_rate: u32, bits_per_sample: u16, pcm_data: &[u8]) -> Vec<u8> {
        let block_align = channels * (bits_per_sample / 8);
        let byte_rate = sample_rate * u32::from(block_align);
        let data_len = pcm_data.len() as u32;
        let pad = (data_len & 1) as usize;
        let riff_size = 4 + (8 + 16) + (8 + data_len + pad as u32);

        let mut buf = Vec::with_capacity(8 + riff_size as usize);
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&riff_size.to_le_bytes());
        buf.extend_from_slice(b"WAVE");

        buf.extend_from_slice(b"fmt ");
        buf.extend_from_slice(&16u32.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&channels.to_le_bytes());
        buf.extend_from_slice(&sample_rate.to_le_bytes());
        buf.extend_from_slice(&byte_rate.to_le_bytes());
        buf.extend_from_slice(&block_align.to_le_bytes());
        buf.extend_from_slice(&bits_per_sample.to_le_bytes());

        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&data_len.to_le_bytes());
        buf.extend_from_slice(pcm_data);
        if pad == 1 {
            buf.push(0);
        }
        buf
    }

    fn write_temp_wav(bytes: &[u8]) -> tempfile::NamedTempFile {
        let mut file = tempfile::NamedTempFile::new().expect("create temp wav");
        file.write_all(bytes).expect("write temp wav");
        file.flush().expect("flush temp wav");
        file
    }

    #[test]
    fn peaks_handle_empty_and_zero_params() {
        assert!(compute_peaks_i16(&[], 1, 8).is_empty());
        assert!(compute_peaks_i16(&[100, 200], 0, 8).is_empty());
        assert!(compute_peaks_i16(&[100, 200], 1, 0).is_empty());
        // Single sample with 2 channels has 0 complete frames.
        assert!(compute_peaks_i16(&[100], 2, 4).is_empty());
    }

    #[test]
    fn peaks_normalize_i16_min_and_stereo() {
        let samples = [0i16, 0, i16::MIN, 0, 0, 16_384, 0, 0];
        let peaks = compute_peaks_i16(&samples, 2, 4);
        assert_eq!(peaks.len(), 4);
        assert_eq!(peaks[0], 0);
        assert_eq!(peaks[1], 255);
        assert_eq!(peaks[2], 127);
        assert_eq!(peaks[3], 0);
    }

    #[test]
    fn extract_wav_16bit_mono_and_24bit_and_8bit() {
        // 16-bit mono: quiet, full negative, silence, half positive.
        let mut pcm16 = Vec::new();
        for s in [0i16, i16::MIN, 0, 16_384] {
            pcm16.extend_from_slice(&s.to_le_bytes());
        }
        let wav16 = write_temp_wav(&build_wav(1, 44_100, 16, &pcm16));
        let peaks16 = extract_wav_waveform(wav16.path(), 4).expect("16-bit wav");
        assert_eq!(peaks16, vec![0, 255, 0, 127]);

        // 8-bit mono: 128=silence, 0=full negative, 255=near full positive.
        let wav8 = write_temp_wav(&build_wav(1, 22_050, 8, &[128, 0, 255]));
        let peaks8 = extract_wav_waveform(wav8.path(), 3).expect("8-bit wav");
        assert_eq!(peaks8[0], 0);
        assert_eq!(peaks8[1], 255);
        assert!(peaks8[2] >= 250);

        // 24-bit mono: 0, +0x7FFFFF (max), -0x800000 (min).
        let pcm24 = [0x00, 0x00, 0x00, 0xff, 0xff, 0x7f, 0x00, 0x00, 0x80];
        let wav24 = write_temp_wav(&build_wav(1, 48_000, 24, &pcm24));
        let peaks24 = extract_wav_waveform(wav24.path(), 3).expect("24-bit wav");
        assert_eq!(peaks24, vec![0, 255, 255]);
    }

    #[test]
    fn extract_wav_more_buckets_than_frames() {
        let mut pcm16 = Vec::new();
        for s in [0i16, i16::MAX] {
            pcm16.extend_from_slice(&s.to_le_bytes());
        }
        let wav = write_temp_wav(&build_wav(1, 44_100, 16, &pcm16));
        let peaks = extract_wav_waveform(wav.path(), 4).expect("upsampled buckets");
        assert_eq!(peaks, vec![0, 0, 255, 255]);
    }

    #[test]
    fn extract_wav_rejects_truncated_and_corrupt_inputs() {
        let tiny = write_temp_wav(b"RIFF\x04\x00");
        assert!(extract_wav_waveform(tiny.path(), 8).is_err());

        let not_wav = write_temp_wav(b"OggS\x00\x02\x00\x00\x00\x00\x00\x00\x00\x00");
        assert!(extract_wav_waveform(not_wav.path(), 8).is_err());

        // Header claims 100 bytes of PCM data, file only contains 4.
        let mut trunc = build_wav(1, 44_100, 16, &[0; 100]);
        trunc.truncate(48);
        let trunc_file = write_temp_wav(&trunc);
        assert!(extract_wav_waveform(trunc_file.path(), 8).is_err());

        // Missing data chunk.
        let mut no_data = build_wav(1, 44_100, 16, &[0; 4]);
        no_data.truncate(36);
        let no_data_file = write_temp_wav(&no_data);
        assert!(extract_wav_waveform(no_data_file.path(), 8).is_err());
    }

    #[test]
    fn histogram_rec709_and_skips_trailing_bytes() {
        // Red, Green, Blue, White + 3 trailing incomplete bytes.
        let rgba = [
            255, 0, 0, 255, // red -> luma 54
            0, 255, 0, 255, // green -> luma 182
            0, 0, 255, 255, // blue -> luma 18
            255, 255, 255, 255, // white -> luma 255
            123, 45, 67, // incomplete trailing pixel (ignored)
        ];
        let hist = compute_rgba_histogram(&rgba);
        assert_eq!(hist.r[255], 2);
        assert_eq!(hist.r[0], 2);
        assert_eq!(hist.g[255], 2);
        assert_eq!(hist.b[255], 2);
        assert_eq!(hist.r[123], 0);
        assert_eq!(hist.luma[54], 1);
        assert_eq!(hist.luma[182], 1);
        assert_eq!(hist.luma[18], 1);
        assert_eq!(hist.luma[255], 1);
        assert_eq!(hist.max_bin, 2);

        let empty = compute_rgba_histogram(&[1, 2]);
        assert_eq!(empty.max_bin, 0);
    }
}
