//! In-process libav: read Clip metadata, copy packets for compatible MP4
//! Trims, and seek-decode just the frames needed by a filmstrip. The bundled
//! FFmpeg sidecar still handles re-encoding and paths libav declines.

use std::ffi::CString;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use ffmpeg::format::Pixel;
use ffmpeg::media::Type;
use ffmpeg::software::scaling::{context::Context as Scaler, flag::Flags};
use ffmpeg::{Rational, Rescale};
use ffmpeg_the_third as ffmpeg;

/// Set once libav proves globally unusable (its one-time `init` failed) so we
/// stop trying it and go straight to the sidecar. Per-clip decode errors do NOT
/// trip this — a single bad Clip must not disable the fast path for good ones
/// (cf. `NVDEC_DISABLED`). Process-global; resets on app restart.
pub(crate) static LIBAV_DISABLED: AtomicBool = AtomicBool::new(false);

/// FFmpeg's internal timestamp base for stream-independent seeks (microseconds).
const AV_TIME_BASE: f64 = 1_000_000.0;

/// Read the metadata FFmpeg's input banner reports without starting a process.
/// Partial or unusual metadata falls back to the sidecar.
pub(crate) fn probe(input: &str) -> Option<(f64, u32, u32, f64)> {
    ffmpeg::init().ok()?;
    let mut options = ffmpeg::Dictionary::new();
    options.set("protocol_whitelist", "file");
    let ctx = ffmpeg::format::input_with_dictionary(input, options).ok()?;
    // Keep the banner's centisecond precision so this and the thumbnail cache
    // agree on the Region bounds.
    let duration = (ctx.duration() as f64 / (AV_TIME_BASE / 100.0)).round() / 100.0;
    if duration <= 0.0 {
        return None;
    }
    if let Some(video) = ctx
        .streams()
        .find(|s| s.parameters().medium() == Type::Video)
    {
        let parameters = video.parameters();
        let (width, height) = (parameters.width(), parameters.height());
        let fps = f64::from(video.avg_frame_rate());
        if width >= 16 && height >= 16 && (1.0..1000.0).contains(&fps) {
            return Some((duration, width, height, (fps * 100.0).round() / 100.0));
        }
    } else if ctx
        .streams()
        .any(|s| s.parameters().medium() == Type::Audio)
    {
        return Some((duration, 0, 0, 0.0));
    }
    None
}

/// Try a cache-free stream-copy Trim of an H.264/HEVC MP4. Unhandled streams,
/// chapters, demux/mux failures and unsupported filesystems use the sidecar.
pub(crate) fn trim_mp4(
    input: &str,
    output: &Path,
    start: f64,
    length: f64,
    include_audio: bool,
) -> Option<()> {
    ffmpeg::init().ok()?;
    let start = export_micros(start)?;
    let length = export_micros(length)?;
    if start < 0 || length <= 0 {
        return None;
    }
    let mut options = ffmpeg::Dictionary::new();
    options.set("protocol_whitelist", "file");
    options.set("format_whitelist", "mov");
    let mut source = ffmpeg::format::input_with_dictionary(input, options).ok()?;
    if source.nb_chapters() != 0
        || source.streams().any(|stream| {
            use ffmpeg::codec::Id;
            use ffmpeg::format::stream::Disposition;
            let codec = stream.parameters().id();
            match stream.parameters().medium() {
                Type::Video => {
                    !matches!(codec, Id::H264 | Id::HEVC)
                        || stream.disposition().contains(Disposition::ATTACHED_PIC)
                }
                Type::Audio => include_audio && codec != Id::AAC,
                _ => true,
            }
        })
    {
        return None;
    }
    // The CLI applies -ss relative to the container start, not absolute PTS.
    let offset = unsafe { (*source.as_ptr()).start_time };
    let origin = if offset == ffmpeg::ffi::AV_NOPTS_VALUE {
        start
    } else {
        start.checked_add(offset)?
    };
    source.seek(origin, ..=origin).ok()?;

    // Only publish a fully muxed file, without overwriting a name another
    // process could have taken. Keep partial files out of the watched library.
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let temp = output.with_file_name(format!(
        ".klipt-trim-{}-{}.tmp",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
        .ok()?;
    let result = remux_mp4(source, &temp, origin, length, include_audio)
        .ok()
        .and_then(|()| publish_trim(&temp, output));
    if result.is_none() {
        let _ = std::fs::remove_file(temp);
    }
    result
}

#[cfg(windows)]
fn publish_trim(temp: &Path, output: &Path) -> Option<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::{core::PCWSTR, Win32::Storage::FileSystem::MoveFileW};

    // MoveFileW refuses an occupied destination and doesn't require hard links
    // (which aren't supported on FAT/exFAT recording drives).
    let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    let (from, to) = (wide(temp), wide(output));
    // Both UTF-16 strings are NUL-terminated and live through the call.
    unsafe { MoveFileW(PCWSTR(from.as_ptr()), PCWSTR(to.as_ptr())) }.ok()
}

#[cfg(not(windows))]
fn publish_trim(temp: &Path, output: &Path) -> Option<()> {
    std::fs::hard_link(temp, output).ok()?;
    let _ = std::fs::remove_file(temp);
    Some(())
}

fn export_micros(seconds: f64) -> Option<i64> {
    // Parse the same seconds string the sidecar receives, including its
    // truncation to microseconds at fractional frame boundaries.
    let text = CString::new(seconds.to_string()).ok()?;
    let mut time = 0;
    (unsafe { ffmpeg::ffi::av_parse_time(&mut time, text.as_ptr(), 1) } >= 0).then_some(time)
}

fn remux_mp4(
    mut source: ffmpeg::format::context::Input,
    output: &Path,
    origin: i64,
    length: i64,
    include_audio: bool,
) -> Result<(), ffmpeg::Error> {
    let mut target = ffmpeg::format::output_as(output, "mp4")?;
    for (key, value) in source.metadata().iter() {
        target.metadata_mut().set(key, value);
    }
    let mut routes = vec![None; source.nb_streams() as usize];
    // Preserve the CLI's map order: all video streams, then audio.
    for kind in [Type::Video, Type::Audio] {
        if kind == Type::Audio && !include_audio {
            break;
        }
        for stream in source.streams().filter(|s| s.parameters().medium() == kind) {
            let mut out = target.add_stream(ffmpeg::encoder::find(ffmpeg::codec::Id::None))?;
            out.set_parameters(stream.parameters());
            out.set_time_base(stream.time_base());
            for (key, value) in stream.metadata().iter() {
                out.metadata_mut().set(key, value);
            }
            // Both stream pointers live for the duration of this borrow.
            unsafe { (*out.as_mut_ptr()).disposition = (*stream.as_ptr()).disposition };
            routes[stream.index()] = Some((out.index(), kind, false));
        }
    }
    let mut options = ffmpeg::Dictionary::new();
    options.set("avoid_negative_ts", "make_zero");
    target.write_header_with(options)?;

    let micros = Rational(1, ffmpeg::ffi::AV_TIME_BASE);
    let mut remaining = routes.iter().flatten().count();
    let mut has_video = false;
    for item in source.packets() {
        let (stream, mut packet) = item?;
        let slot = &mut routes[stream.index()];
        let Some((index, kind, started)) = slot else {
            continue;
        };
        let input_base = stream.time_base();
        let shift = origin.rescale(micros, input_base);
        let dts = packet
            .dts()
            .and_then(|t| t.checked_sub(shift))
            .ok_or(ffmpeg::Error::InvalidData)?;
        if dts.rescale(input_base, micros) >= length {
            *slot = None;
            remaining -= 1;
            if remaining == 0 {
                break;
            }
            continue;
        }
        if !*started && !packet.is_key() {
            continue;
        }
        if packet.is_corrupt() {
            return Err(ffmpeg::Error::InvalidData);
        }
        let pts = if *kind == Type::Audio {
            Some(dts)
        } else {
            packet.pts().and_then(|t| t.checked_sub(shift))
        };
        packet.set_pts(pts);
        packet.set_dts(Some(dts));
        packet.rescale_ts(input_base, target.stream(*index).unwrap().time_base());
        packet.set_position(-1);
        packet.set_stream(*index);
        packet.write_interleaved(&mut target)?;
        *started = true;
        has_video |= *kind == Type::Video;
    }
    if !has_video {
        return Err(ffmpeg::Error::InvalidData);
    }
    target.write_trailer()
}

/// The presentation time (seconds) of filmstrip cell `i` of `cols`, sampled
/// evenly across `duration`. Matches the sidecar's `fps=cols/duration` filter
/// (frames at 0, d/cols, 2d/cols, …) so the libav strip lines up cell-for-cell
/// with the CPU/GPU sprite the frontend's `frameIndexAt` mapping expects. Pure.
fn sample_time(i: u32, cols: u32, duration: f64) -> f64 {
    (i as f64) * duration / (cols.max(1) as f64)
}

fn avc_nal_width(parameters: &ffmpeg::codec::ParametersRef<'_>) -> Option<usize> {
    // The stream owns the AVC configuration record for this borrow.
    let raw = unsafe { &*parameters.as_ptr() };
    if raw.extradata_size < 5 || raw.extradata.is_null() {
        return None;
    }
    let config = unsafe { std::slice::from_raw_parts(raw.extradata, 5) };
    let width = usize::from(config[4] & 3) + 1;
    (config[0] == 1 && width != 3).then_some(width)
}

fn avc_starts_with_idr(mut data: &[u8], width: usize) -> bool {
    while let Some((size, tail)) = data.split_at_checked(width) {
        let length = size.iter().fold(0, |n, byte| (n << 8) | usize::from(*byte));
        let Some((nal, rest)) = tail.split_at_checked(length) else {
            return false;
        };
        match nal.first().map(|byte| byte & 0x1f) {
            Some(5) => return true,
            Some(1..=4) | None => return false,
            _ => data = rest,
        }
    }
    false
}

enum StripOutcome {
    Rendered,
    RetryFullDecode,
}

/// Render a `cols`-cell filmstrip sprite for `input` to `output` (JPEG), each
/// cell `frame_width` wide, sampled evenly across `duration` seconds. Opens the
/// file once and seeks to the keyframe at/just before each sample point, so the
/// cost scales with `cols` (~24) rather than the Clip's keyframe count (~600).
///
/// Sample points match the sidecar's `fps=cols/duration` filter (`t = i *
/// duration / cols`) so the sprite lines up cell-for-cell with the CPU/GPU
/// output the frontend's `frameIndexAt` mapping expects.
pub(crate) fn filmstrip_libav(
    input: &str,
    cols: u32,
    frame_width: u32,
    duration: f64,
    output: &str,
) -> Result<(), String> {
    match render_filmstrip(input, cols, frame_width, duration, output, true)? {
        StripOutcome::Rendered => Ok(()),
        StripOutcome::RetryFullDecode => {
            render_filmstrip(input, cols, frame_width, duration, output, false).map(|_| ())
        }
    }
}

fn render_filmstrip(
    input: &str,
    cols: u32,
    frame_width: u32,
    duration: f64,
    output: &str,
    allow_isolated: bool,
) -> Result<StripOutcome, String> {
    if LIBAV_DISABLED.load(Ordering::Relaxed) {
        return Err("libav disabled".into());
    }
    if duration <= 0.0 {
        // No duration -> can't place samples evenly; let the sidecar handle it.
        return Err("libav: unknown duration".into());
    }
    ffmpeg::init().map_err(|e| {
        LIBAV_DISABLED.store(true, Ordering::Relaxed);
        format!("libav init failed: {e}")
    })?;

    let cols = cols.max(1);
    let mut ictx =
        ffmpeg::format::input(Path::new(input)).map_err(|e| format!("libav open: {e}"))?;
    // MOV/MP4 seeks revisit indexed samples with stable file positions.
    let indexed_samples = ictx.format().name().starts_with("mov,");

    // Extract the video stream's index + a decoder, then drop the stream borrow
    // so `ictx` is free for the mutable seek/read loop below.
    let (stream_index, mut decoder, src_w, src_h, pix, nal_width) = {
        let stream = ictx
            .streams()
            .best(Type::Video)
            .ok_or("libav: no video stream")?;
        let idx = stream.index();
        let parameters = stream.parameters();
        let nal_width = if allow_isolated
            && indexed_samples
            && parameters.id() == ffmpeg::codec::Id::H264
            && parameters.field_order() == ffmpeg::FieldOrder::Progressive
        {
            avc_nal_width(&parameters)
        } else {
            None
        };
        let decoder = ffmpeg::codec::context::Context::from_parameters(parameters)
            .map_err(|e| format!("libav decoder ctx: {e}"))?
            .decoder()
            .video()
            .map_err(|e| format!("libav decoder: {e}"))?;
        let (w, h, p) = (decoder.width(), decoder.height(), decoder.format());
        (idx, decoder, w, h, p, nal_width)
    };
    if src_w == 0 || src_h == 0 {
        return Err("libav: zero dimensions".into());
    }

    // scale=frame_width:-2 -> keep aspect, snap height to even (mjpeg/yuv420-safe).
    let out_w = frame_width;
    let mut out_h = ((frame_width as f64) * (src_h as f64) / (src_w as f64)).round() as u32;
    out_h = (out_h / 2) * 2;
    if out_h < 2 {
        out_h = 2;
    }

    let mut scaler = Scaler::get(
        pix,
        src_w,
        src_h,
        Pixel::RGB24,
        out_w,
        out_h,
        Flags::LANCZOS,
    )
    .map_err(|e| format!("libav scaler: {e}"))?;

    let tile_w = out_w * cols;
    let row_bytes = (tile_w * 3) as usize; // packed RGB24, no padding in our canvas
    let cell_bytes = (out_w * 3) as usize;
    let mut canvas = vec![0u8; row_bytes * out_h as usize];
    let mut rgb = ffmpeg::frame::Video::empty();
    let mut cached = None;
    let mut isolated_cursor = false;

    for i in 0..cols {
        let t = sample_time(i, cols, duration);
        let ts = (t * AV_TIME_BASE) as i64;
        // Seek to the keyframe at/just before `t` (max_ts = ts -> never overshoot).
        let seek_ok = ictx.seek(ts, ..=ts).is_ok();
        if !seek_ok && isolated_cursor {
            // Full decode reads ahead. A failed seek must resume from the
            // original cursor rather than the one left after an isolated IDR.
            return Ok(StripOutcome::RetryFullDecode);
        }
        let mut packets = ictx
            .packets()
            .map_while(Result::ok)
            .filter_map(|(stream, packet)| (stream.index() == stream_index).then_some(packet));
        let Some(first) = packets.next() else {
            cached = None;
            continue; // leave this cell black rather than fail the whole strip
        };
        let key = if indexed_samples
            && seek_ok
            && first.is_key()
            && !first.is_corrupt()
            && first.position() >= 0
        {
            first.dts().map(|dts| (first.position(), dts))
        } else {
            None
        };
        if let Some((_, decode_offset)) = cached.filter(|&(previous, _)| Some(previous) == key) {
            // Read as far as decoding did. A later failed seek can resume from
            // this cursor, so stopping at the first packet would change its cell.
            if std::iter::once(first)
                .chain(packets)
                .nth(decode_offset)
                .is_none()
            {
                cached = None;
                continue;
            }
        } else {
            cached = None;
            decoder.flush();
            let mut frame = ffmpeg::frame::Video::empty();
            let try_idr = key.is_some()
                && nal_width.is_some_and(|width| {
                    first
                        .data()
                        .is_some_and(|data| avc_starts_with_idr(data, width))
                });
            // An IDR has no references into its preceding GOP. Drain just
            // that frame instead of decoding ahead to fill the reorder queue.
            isolated_cursor = try_idr
                && decoder.send_packet(&first).is_ok()
                && (decoder.receive_frame(&mut frame).is_ok()
                    || (decoder.send_eof().is_ok() && decoder.receive_frame(&mut frame).is_ok()))
                // The decoded frame is live; the wrapper omits this flag on FFmpeg 8.
                && unsafe { (*frame.as_ptr()).flags & ffmpeg::ffi::AV_FRAME_FLAG_INTERLACED == 0 }
                && !frame.is_corrupt();
            let decode_offset = if isolated_cursor {
                0
            } else {
                if try_idr {
                    decoder.flush();
                }
                let Some(offset) = std::iter::once(first).chain(packets).position(|packet| {
                    decoder.send_packet(&packet).is_ok()
                        && decoder.receive_frame(&mut frame).is_ok()
                }) else {
                    continue;
                };
                offset
            };
            scaler
                .run(&frame, &mut rgb)
                .map_err(|e| format!("libav scale: {e}"))?;
            cached = key.map(|key| (key, decode_offset));
        }

        // Blit the scaled cell into the canvas at column `i`, skipping swscale's
        // row padding (stride may exceed the packed cell width).
        let stride = rgb.stride(0);
        let data = rgb.data(0);
        let x_off = (i * out_w * 3) as usize;
        for y in 0..out_h as usize {
            let src = &data[y * stride..y * stride + cell_bytes];
            let dst = x_off + y * row_bytes;
            canvas[dst..dst + cell_bytes].copy_from_slice(src);
        }
    }

    // Encode the assembled strip to JPEG (quality ~ the sidecar's -q:v 4).
    jpeg_encoder::Encoder::new_file(output, 88)
        .map_err(|e| format!("libav jpeg: {e}"))?
        .encode(
            &canvas,
            tile_w as u16,
            out_h as u16,
            jpeg_encoder::ColorType::Rgb,
        )
        .map_err(|e| format!("libav jpeg encode: {e}"))?;

    Ok(StripOutcome::Rendered)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, path::PathBuf, process::Command, time::SystemTime};

    struct ScratchDir(PathBuf);

    impl Drop for ScratchDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    type Payloads = Vec<Vec<u8>>;

    fn encoded_streams(path: &Path) -> Vec<(ffmpeg::codec::Id, Payloads)> {
        let mut input = ffmpeg::format::input(path).expect("open MP4 to inspect encoded packets");
        let mut streams: Vec<_> = input
            .streams()
            .map(|stream| (stream.parameters().id(), Vec::new()))
            .collect();
        for item in input.packets() {
            let (stream, packet) = item.expect("read encoded MP4 packet");
            streams[stream.index()]
                .1
                .push(packet.data().expect("packet payload").to_vec());
        }
        streams
    }

    #[test]
    fn mp4_trim_copies_video_and_both_audio_tracks_without_overwriting_source() {
        use ffmpeg::codec::Id::{AAC, H264};

        let nonce = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("klipt-trim-{}-{nonce}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let dir = ScratchDir(dir);
        let clip = dir.0.join("clip.mp4");
        let trimmed = dir.0.join("clip_trim.mp4");

        let sidecar = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
            "binaries/klipt-ffmpeg-{}{}",
            env!("TAURI_ENV_TARGET_TRIPLE"),
            std::env::consts::EXE_SUFFIX
        ));
        let generated = Command::new(&sidecar)
            .args([
                "-nostdin",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=64x48:rate=8",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=16000",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=880:sample_rate=16000",
                "-map",
                "0:v",
                "-map",
                "1:a",
                "-map",
                "2:a",
                "-t",
                "3",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-threads:v",
                "1",
                "-g",
                "8",
                "-sc_threshold",
                "0",
                "-bf",
                "0",
                "-c:a",
                "aac",
            ])
            .arg(&clip)
            .output()
            .unwrap_or_else(|err| panic!("run staged sidecar {}: {err}", sidecar.display()));
        assert!(
            generated.status.success(),
            "generate MP4 fixture: {}",
            String::from_utf8_lossy(&generated.stderr)
        );

        let original = fs::read(&clip).unwrap();
        let input = clip.to_str().unwrap();
        trim_mp4(input, &trimmed, 1.25, 0.5, true).expect("lossless MP4 Trim");

        let source = encoded_streams(&clip);
        let output = encoded_streams(&trimmed);
        assert_eq!(
            output.iter().map(|(codec, _)| *codec).collect::<Vec<_>>(),
            [H264, AAC, AAC]
        );

        // At 8 fps with one keyframe per second and no reordered frames, the
        // 1.25–1.75 s Region copies from the 1 s keyframe up to (not including) 1.75 s.
        assert!(
            output[0].1 == source[0].1[8..14],
            "Trim must preserve exactly the expected encoded video packets"
        );
        for (index, ((_, source), (_, output))) in source.iter().zip(&output).enumerate().skip(1) {
            // Seven complete 1024-sample AAC packets fit inside the requested half-second.
            assert!(
                (7..source.len()).contains(&output.len()),
                "Trim did not keep the Region's audio in stream {index}"
            );
            assert!(
                source
                    .windows(output.len())
                    .any(|packets| packets == output),
                "Trim changed the encoded payloads of audio stream {index}"
            );
        }

        assert!(trim_mp4(input, &clip, 1.25, 0.5, true).is_none());
        assert!(
            fs::read(&clip).unwrap() == original,
            "Trim changed the Clip"
        );
    }

    #[test]
    fn isolated_decode_requires_a_complete_idr_slice() {
        assert!(avc_starts_with_idr(
            &[0, 2, 0x06, 0x55, 0, 2, 0x65, 0x20],
            2
        ));
        assert!(!avc_starts_with_idr(
            &[0, 2, 0x41, 0x20, 0, 2, 0x65, 0x20],
            2
        ));
        assert!(!avc_starts_with_idr(&[0, 5, 0x65, 0x20], 2));
        assert!(!avc_starts_with_idr(&[0, 0, 0, 2, 0x65, 0x20], 2));
    }

    #[test]
    fn sample_time_spreads_cells_across_the_clip() {
        let (cols, dur) = (24, 180.0);
        // First cell at the head, evenly spaced by duration/cols, last before the end.
        assert_eq!(sample_time(0, cols, dur), 0.0);
        assert!((sample_time(1, cols, dur) - 7.5).abs() < 1e-9);
        assert!((sample_time(12, cols, dur) - 90.0).abs() < 1e-9);
        assert!(sample_time(cols - 1, cols, dur) < dur);
    }

    #[test]
    fn sample_time_survives_degenerate_cols() {
        // cols == 0 must not divide by zero (clamped to 1).
        assert_eq!(sample_time(0, 0, 120.0), 0.0);
    }
}
