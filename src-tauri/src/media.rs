//! Pure media-encoding building blocks: the FFmpeg argument vectors for GIF /
//! WebP / filmstrip / waveform exports, plus the bitrate / scale / NVENC math
//! the compress path leans on. Everything here is pure (no process spawning) so
//! it can be unit-tested without ffmpeg.

use std::fmt::Write;
use std::sync::atomic::AtomicBool;

/// Options for a GIF / animated-WebP export.
pub(crate) struct GifOpts {
    pub(crate) fps: u32,
    pub(crate) width: u32,
    /// true → animated WebP (true-colour), false → GIF (palette).
    pub(crate) webp: bool,
}

/// Build the FFmpeg args to render the Region `[start, start+dur]` of `input`
/// to a looping GIF or animated WebP at `output`. GIF uses a single-pass
/// `split → palettegen → paletteuse` graph so each clip gets an optimal palette
/// (far better than the default 256-colour quantizer); WebP is a true-colour
/// single pass via libwebp. `fps`/`width` are clamped to sane bounds; the scale
/// keeps aspect ratio (`-1`). Pure — collision-safe naming happens in the caller.
pub(crate) fn gif_args(
    input: &str,
    start: f64,
    dur: f64,
    speed: f64,
    opts: &GifOpts,
    output: &str,
) -> Vec<String> {
    let fps = opts.fps.clamp(1, 50);
    let width = opts.width.clamp(64, 1920);
    // Retime first (when not 1x) so `fps` resamples the already-stretched
    // timeline. The input-side `-t {dur}` below still reads the same source
    // region, so the output simply plays it over `dur / speed` seconds.
    let setpts = speed_setpts_filter(speed)
        .map(|s| format!("{s},"))
        .unwrap_or_default();
    let mut filter = format!("{setpts}fps={fps},scale={width}:-1:flags=lanczos");
    let (filter_flag, codec_flags): (&str, &[&str]) = if opts.webp {
        ("-vf", &["-c:v", "libwebp", "-lossless", "0", "-q:v", "75"])
    } else {
        filter.push_str(
            ",split[s0][s1];[s0]palettegen=stats_mode=diff[p];\
             [s1][p]paletteuse=dither=bayer:bayer_scale=5:diff_mode=rectangle",
        );
        ("-filter_complex", &[])
    };
    let tail = codec_flags
        .iter()
        .copied()
        .chain(["-loop", "0", "-an", "-y", output]);
    // -ss before -i: fast keyframe seek, consistent with Trim/Compress.
    [
        "-ss".into(),
        format!("{start}"),
        "-t".into(),
        format!("{dur}"),
        "-i".into(),
        input.to_string(),
        filter_flag.into(),
        filter,
    ]
    .into_iter()
    .chain(tail.map(str::to_owned))
    .collect()
}

/// Shared Trim/Compress input prefix. `dur` is an output cap (for a retimed
/// compress, pass the post-retime length). `0:v?` keeps all video streams;
/// `0:v:0` selects the first. Omitting the audio map drops audio losslessly.
pub(crate) fn input_segment(
    path: &str,
    start: f64,
    dur: f64,
    video_map: &str,
    include_audio: bool,
) -> Vec<String> {
    let mut a = vec![
        "-ss".into(),
        format!("{start}"),
        "-i".into(),
        path.to_string(),
        "-t".into(),
        format!("{dur}"),
        "-map".into(),
        video_map.to_string(),
    ];
    if include_audio {
        a.extend(["-map".into(), "0:a?".into()]);
    }
    a
}

/// Build FFmpeg args to export just the Region's audio (video dropped via
/// `-vn`). `mp3` selects MP3 (libmp3lame, always a re-encode); otherwise M4A,
/// where `copy` chooses a lossless `-c:a copy` (valid because ShadowPlay records
/// AAC) and `copy == false` falls back to an AAC re-encode for non-AAC sources.
/// `+faststart` keeps the m4a web/Discord-friendly. Pure.
pub(crate) fn audio_args(
    input: &str,
    start: f64,
    dur: f64,
    speed: f64,
    mp3: bool,
    copy: bool,
    output: &str,
) -> Vec<String> {
    let mut a = vec![
        "-ss".into(),
        format!("{start}"),
        "-t".into(),
        format!("{dur}"),
        "-i".into(),
        input.to_string(),
        "-vn".into(),
        "-map".into(),
        "0:a:0".into(),
    ];
    // A speed change time-stretches the audio (pitch preserved). This forces a
    // re-encode — `-c:a copy` can't retime — so the copy branch is disabled
    // whenever a tempo filter is present. The input-side `-t {dur}` reads the
    // same source region; atempo plays it over `dur / speed` seconds.
    let atempo = atempo_chain(speed);
    let copy = copy && atempo.is_none();
    if let Some(af) = atempo {
        a.extend(["-filter:a".into(), af]);
    }
    let codec: &[&str] = if mp3 {
        &["libmp3lame", "-q:a", "2"]
    } else if copy {
        &["copy"]
    } else {
        &["aac", "-b:a", "192k"]
    };
    a.push("-c:a".into());
    a.extend(codec.iter().map(|&flag| flag.to_owned()));
    if !mp3 {
        a.extend(["-movflags", "+faststart"].map(str::to_owned));
    }
    a.extend(["-y".into(), output.to_string()]);
    a
}

/// Decode mono PCM at 4 kHz to stdout for the Timeline waveform.
pub(crate) fn waveform_args(input: &str) -> Vec<String> {
    [
        "-i", input, "-vn", "-ac", "1", "-ar", "4000", "-f", "s16le", "pipe:1",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

/// Reduce little-endian s16le PCM to RMS buckets, normalized to the loudest
/// bucket. Read FFmpeg's bytes directly instead of allocating a PCM copy.
pub(crate) fn peaks(pcm: &[u8], buckets: usize) -> Vec<f32> {
    let mut out = vec![0f32; buckets];
    let (samples, _) = pcm.as_chunks::<2>();
    let n = samples.len();
    if n == 0 {
        return out;
    }
    for (i, bucket) in out.iter_mut().enumerate() {
        let start = i * n / buckets;
        let end = ((i + 1) * n / buckets).max(start + 1);
        let sum_sq: u64 = samples[start..end]
            .iter()
            .map(|&sample| {
                let sample = i32::from(i16::from_le_bytes(sample));
                (sample * sample) as u64
            })
            .sum();
        *bucket = (sum_sq as f64 / (end - start) as f64).sqrt() as f32;
    }
    let max = out.iter().copied().fold(0f32, f32::max);
    if max > 0.0 {
        for b in out.iter_mut() {
            *b /= max;
        }
    }
    out
}

/// Options for a filmstrip sprite.
pub(crate) struct FilmstripOpts {
    /// Number of evenly-spaced frames to sample (tiled into one row).
    pub(crate) cols: u32,
    /// Width of each frame cell in px (height keeps aspect).
    pub(crate) frame_width: u32,
    /// Clip duration in seconds, used to space the samples across the whole Clip.
    pub(crate) duration: f64,
}

/// Build the FFmpeg args to render a horizontal filmstrip sprite of `input`:
/// `cols` frames sampled evenly across the Clip, scaled to `frame_width`, tiled
/// into a single 1-row image at `output`. `gpu` selects NVIDIA NVDEC hardware
/// decode. Pure.
///
/// One input, decoder set to `-skip_frame nokey` so it emits *only keyframes* —
/// then `fps=cols/duration` resamples that sparse keyframe stream to exactly
/// `cols` frames evenly spaced across the whole Clip, which `tile` stitches into
/// one row. `-frames:v 1` stops after the single tiled output.
///
/// Why this shape (it was measured against the alternatives):
///   * `fps=cols/duration` WITHOUT `-skip_frame` is the original slow path — it
///     decodes *every* frame just to keep `cols` (~90 s on a 5-min Clip). The
///     `-skip_frame nokey` is what makes it cheap: only keyframes are decoded.
///   * One input-side `-ss`/`-i` per cell (an earlier approach) re-opens and
///     re-inits the demuxer once *per cell*; that per-open overhead dominates and
///     scales linearly with `cols`. A single open plus keyframe-only decode wins.
///   * **CPU keyframe-only is still slow on short-GOP clips.** ShadowPlay records
///     ~2 keyframes/s, so a 5-min Clip has ~600 keyframes — the CPU path decodes
///     *all* of them just to keep `cols` (~8 s measured on a 1440p clip). NVDEC
///     (`gpu = true`) decodes those keyframes on the GPU (~6x faster, measured);
///     the decoded frames land in CUDA memory, so `hwdownload,format=nv12` brings
///     them back before the CPU `scale`/`tile` filters. The caller falls back to
///     the CPU args on any GPU failure (see `clip_filmstrip`).
///
/// Frames snap to the keyframe at/just before each sample point rather than the
/// exact timestamp — invisible for a decorative scrub strip, and the frontend's
/// hover preview still shows the precise hovered time as text. Even spacing is
/// preserved (the frontend maps hover x → cell assuming even spacing).
///
/// Without a known duration we can't set the resample rate, so fall back to
/// sampling one keyframe per second from the head (still keyframe-only).
pub(crate) fn filmstrip_args(
    input: &str,
    opts: &FilmstripOpts,
    output: &str,
    gpu: bool,
) -> Vec<String> {
    let cols = opts.cols.max(1);
    let w = opts.frame_width;

    // cols frames spread across the whole Clip; unknown duration can't place the
    // samples, so fall back to one keyframe per second from the head.
    let fps = if opts.duration > 0.0 {
        cols as f64 / opts.duration
    } else {
        1.0
    };
    // GPU-decoded frames live in CUDA memory — download them (as nv12) before the
    // CPU scale/tile filters. The `fps` selection runs first, so only the kept
    // frames are downloaded.
    let dl = if gpu { "hwdownload,format=nv12," } else { "" };
    let vf = format!("fps={fps:.6},{dl}scale={w}:-2:flags=lanczos,tile={cols}x1");

    let mut a: Vec<String> = Vec::new();
    if gpu {
        // Decode keyframes on the NVIDIA GPU (NVDEC), keeping frames in CUDA
        // memory (`-hwaccel_output_format cuda`) so the download is deferred to
        // the filtergraph above.
        a.extend([
            "-hwaccel".into(),
            "cuda".into(),
            "-hwaccel_output_format".into(),
            "cuda".into(),
        ]);
    } else {
        // Bound decoder threads when several hover previews run concurrently.
        a.extend(["-threads".into(), "1".into()]);
    }
    // `-skip_frame nokey` is a decoder option (emit only keyframes — the speed
    // win): place it before `-i` so it applies to the input's decoder.
    a.extend([
        "-skip_frame".into(),
        "nokey".into(),
        "-i".into(),
        input.to_string(),
        "-frames:v".into(),
        "1".into(),
        "-vf".into(),
        vf,
        "-an".into(),
        "-q:v".into(),
        "4".into(),
        "-y".into(),
        output.to_string(),
    ]);
    a
}

/// Compute the video bitrate ladder (kbps) for a size-targeted encode.
/// Returns (video_kbps, maxrate_kbps, bufsize_kbps). `dur` is the Region length
/// in seconds and must be > 0 (callers guarantee this via the end > start guard).
pub(crate) fn size_target_bitrate(target_mb: f64, dur: f64, audio_kbps: f64) -> (f64, f64, f64) {
    let target = target_mb.max(1.0);
    // Aim under target to leave headroom for container overhead + VBR variance.
    let total_kbps = (target * 1024.0 * 8.0 / dur) * 0.90;
    let v_kbps = (total_kbps - audio_kbps).max(300.0);
    // Cap the peak close to the average so two-pass can't blow the budget.
    (v_kbps, v_kbps * 1.10, v_kbps * 1.5)
}

/// The ffmpeg scale filter for a quality-mode resolution preset (e.g. "720"),
/// or None to keep the source resolution ("source" / unrecognised). Downscales
/// to the target height but never upscales (`min(ih, H)`); width auto-keeps the
/// aspect ratio and stays even (`-2`). Pure.
pub(crate) fn quality_scale_filter(token: &str) -> Option<String> {
    let h = match token {
        "480" => 480,
        "720" => 720,
        "1080" => 1080,
        _ => return None,
    };
    Some(format!("scale=-2:'min(ih,{h})'"))
}

/// Compose the optional crop, scale and retime filters into the single `-vf`.
/// Crop uses source-pixel coordinates, so it precedes scale; retime comes last.
pub(crate) fn compose_vf(
    crop: Option<(u32, u32, u32, u32)>,
    scale: Option<String>,
    setpts: Option<String>,
) -> Option<String> {
    // FFmpeg takes the crop size before the top-left offset.
    let crop = crop.map(|(x, y, w, h)| format!("crop={w}:{h}:{x}:{y}"));
    let mut filters = [crop, scale, setpts].into_iter().flatten();
    let mut vf = filters.next()?;
    for filter in filters {
        vf.reserve(1 + filter.len());
        vf.push(',');
        vf.push_str(&filter);
    }
    Some(vf)
}

/// True when `speed` is effectively 1x (no retime needed). The speed helpers all
/// short-circuit on this so the 1x path stays byte-identical to the old args.
pub(crate) fn is_unit_speed(speed: f64) -> bool {
    (speed - 1.0).abs() < 1e-6
}

/// FFmpeg video `setpts` filter that retimes a clip to play at `speed`× (2.0 →
/// half the timestamps → twice as fast; 0.5 → double the timestamps → half
/// speed). None at 1x.
pub(crate) fn speed_setpts_filter(speed: f64) -> Option<String> {
    if is_unit_speed(speed) {
        return None;
    }
    Some(format!("setpts={:.6}*PTS", 1.0 / speed))
}

/// FFmpeg audio `atempo` chain that changes tempo to `speed`× while preserving
/// pitch. A single `atempo` only accepts a 0.5..=2.0 factor, so out-of-range
/// speeds are decomposed into a chain of 2.0 / 0.5 stages plus a remainder
/// (4x → `atempo=2.0,atempo=2.0`; 0.25x → `atempo=0.5,atempo=0.5`). None at 1x.
/// Pure. Note: this forces an audio re-encode (incompatible with `-c:a copy`).
pub(crate) fn atempo_chain(speed: f64) -> Option<String> {
    if is_unit_speed(speed) {
        return None;
    }
    let mut remaining = speed;
    let mut chain = String::new();
    while remaining > 2.0 + 1e-9 {
        chain.push_str("atempo=2.0,");
        remaining /= 2.0;
    }
    while remaining < 0.5 - 1e-9 {
        chain.push_str("atempo=0.5,");
        remaining *= 2.0;
    }
    let _ = write!(chain, "atempo={remaining:.6}");
    Some(chain)
}

/// Set once NVENC has proven unsupported on this machine, so later compresses
/// skip the doomed GPU attempt. Process-global; resets on app restart.
pub(crate) static NVENC_DISABLED: AtomicBool = AtomicBool::new(false);

/// True when ffmpeg's stderr indicates NVENC is unsupported on this system
/// (no NVIDIA GPU / driver / encoder), as opposed to a transient or
/// clip-specific encode error. Conservative on purpose: an unrecognized
/// failure is NOT treated as "unavailable", so a one-off hiccup never
/// permanently disables the GPU path.
pub(crate) fn nvenc_unavailable(stderr: &str) -> bool {
    const MARKERS: [&str; 6] = [
        "Cannot load nvcuda",  // Windows: nvcuda.dll missing (no NVIDIA driver)
        "Cannot load libcuda", // Linux: libcuda.so / libcuda.so.1 missing
        "No NVENC capable devices found",
        "Cannot init CUDA",
        "Unknown encoder 'h264_nvenc'",
        "Cannot open encoder",
    ];
    MARKERS.iter().any(|m| stderr.contains(m))
}

/// Set once NVDEC (CUDA) hardware *decode* has proven unavailable on this
/// machine, so later filmstrips skip the doomed `-hwaccel cuda` attempt and go
/// straight to the CPU args. Process-global; resets on app restart. The decode
/// twin of [`NVENC_DISABLED`].
pub(crate) static NVDEC_DISABLED: AtomicBool = AtomicBool::new(false);

/// True when ffmpeg's stderr indicates CUDA/NVDEC hardware *decode* is
/// unavailable on this system (no NVIDIA GPU / driver / hwaccel support), as
/// opposed to a transient or clip-specific decode error. Conservative like
/// [`nvenc_unavailable`]: an unrecognized failure is NOT treated as
/// "unavailable", so the GPU path is only abandoned on a clear signal —
/// `"Failed setup for format cuda"` is ffmpeg's message when the hwaccel can't
/// initialise at all.
pub(crate) fn cuda_unavailable(stderr: &str) -> bool {
    const MARKERS: [&str; 6] = [
        "Cannot load nvcuda",  // Windows: nvcuda.dll missing (no NVIDIA driver)
        "Cannot load libcuda", // Linux: libcuda.so / libcuda.so.1 missing
        "Cannot init CUDA",
        "Failed setup for format cuda",
        "Device creation failed",
        "No capable devices found",
    ];
    MARKERS.iter().any(|m| stderr.contains(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Find the value passed to a single-occurrence flag in an arg vector.
    fn flag_val<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
        args.iter()
            .position(|a| a == flag)
            .and_then(|i| args.get(i + 1))
            .map(|s| s.as_str())
    }

    #[test]
    fn nvenc_unavailable_detects_unsupported_but_not_transient() {
        // Signatures that mean "no usable NVENC on this machine".
        assert!(nvenc_unavailable(
            "[h264_nvenc @ ...] Cannot load nvcuda.dll"
        ));
        // Linux spelling of the same missing-driver failure.
        assert!(nvenc_unavailable(
            "[h264_nvenc @ ...] Cannot load libcuda.so.1"
        ));
        assert!(nvenc_unavailable("No NVENC capable devices found"));
        assert!(nvenc_unavailable("Unknown encoder 'h264_nvenc'"));
        // A generic / transient failure must NOT disable the GPU path.
        assert!(!nvenc_unavailable(
            "Error while opening encoder - maybe incorrect parameters"
        ));
        assert!(!nvenc_unavailable("Conversion failed!"));
        assert!(!nvenc_unavailable(""));
    }

    #[test]
    fn cuda_unavailable_detects_unsupported_but_not_transient() {
        // Signatures that mean "no usable NVDEC/CUDA decode on this machine".
        assert!(cuda_unavailable(
            "[h264 @ ...] Failed setup for format cuda: hwaccel initialisation returned error."
        ));
        assert!(cuda_unavailable("Cannot load nvcuda.dll"));
        // Linux spelling of the same missing-driver failure.
        assert!(cuda_unavailable("Cannot load libcuda.so.1"));
        assert!(cuda_unavailable("Cannot init CUDA"));
        // A generic / transient decode failure must NOT disable the GPU path.
        assert!(!cuda_unavailable("Error while decoding stream #0:0"));
        assert!(!cuda_unavailable(
            "Invalid data found when processing input"
        ));
        assert!(!cuda_unavailable(""));
    }

    #[test]
    fn quality_scale_filter_downscales_without_upscaling() {
        assert_eq!(
            quality_scale_filter("720"),
            Some("scale=-2:'min(ih,720)'".to_string())
        );
        assert_eq!(
            quality_scale_filter("1080"),
            Some("scale=-2:'min(ih,1080)'".to_string())
        );
        assert_eq!(
            quality_scale_filter("480"),
            Some("scale=-2:'min(ih,480)'".to_string())
        );
        // "source" and legacy low/medium/high values keep the native resolution.
        assert_eq!(quality_scale_filter("source"), None);
        assert_eq!(quality_scale_filter("medium"), None);
    }

    #[test]
    fn size_target_bitrate_subtracts_audio_and_scales() {
        // 25 MB over 10 s: total = 25*1024*8/10 * 0.90 = 18432 kbps;
        // video = 18432 - 128 = 18304 kbps.
        let (v, maxrate, bufsize) = size_target_bitrate(25.0, 10.0, 128.0);
        assert!((v - 18304.0).abs() < 1.0, "v_kbps was {v}");
        assert!((maxrate - v * 1.10).abs() < 1.0);
        assert!((bufsize - v * 1.5).abs() < 1.0);
    }

    #[test]
    fn size_target_bitrate_peak_stays_near_average() {
        let (v, maxrate, _) = size_target_bitrate(10.0, 30.0, 128.0);
        assert!(
            maxrate <= v * 1.2,
            "maxrate {maxrate} too far above avg {v}"
        );
    }

    #[test]
    fn size_target_bitrate_clamps_floor_and_target() {
        // Tiny target over a long clip hits the 300 kbps video floor.
        let (v, _, _) = size_target_bitrate(1.0, 600.0, 128.0);
        assert_eq!(v, 300.0);
        // target below 1 MB is clamped up to 1 MB internally.
        let (a, _, _) = size_target_bitrate(0.0, 10.0, 128.0);
        let (b, _, _) = size_target_bitrate(1.0, 10.0, 128.0);
        assert_eq!(a, b);
    }

    #[test]
    fn gif_args_builds_palette_graph_with_region_and_defaults() {
        let opts = GifOpts {
            fps: 15,
            width: 640,
            webp: false,
        };
        let a = gif_args("in.mp4", 2.5, 4.0, 1.0, &opts, "out.gif");
        // Region seek + duration.
        assert_eq!(flag_val(&a, "-ss"), Some("2.5"));
        assert_eq!(flag_val(&a, "-t"), Some("4"));
        assert_eq!(flag_val(&a, "-i"), Some("in.mp4"));
        // Single-pass palette graph for quality.
        let filter = flag_val(&a, "-filter_complex").unwrap();
        assert!(filter.contains("fps=15"), "filter: {filter}");
        assert!(
            filter.contains("scale=640:-1:flags=lanczos"),
            "filter: {filter}"
        );
        assert!(filter.contains("palettegen"), "filter: {filter}");
        assert!(filter.contains("paletteuse"), "filter: {filter}");
        // Loops forever, no audio, writes the gif.
        assert_eq!(flag_val(&a, "-loop"), Some("0"));
        assert!(a.contains(&"-an".to_string()));
        assert_eq!(a.last().unwrap(), "out.gif");
    }

    #[test]
    fn gif_args_webp_is_truecolour_single_pass() {
        let opts = GifOpts {
            fps: 24,
            width: 800,
            webp: true,
        };
        let a = gif_args("in.mp4", 0.0, 3.0, 1.0, &opts, "out.webp");
        // WebP uses a plain -vf scale chain via libwebp, no palette.
        let vf = flag_val(&a, "-vf").unwrap();
        assert!(vf.contains("fps=24"), "vf: {vf}");
        assert!(vf.contains("scale=800:-1:flags=lanczos"), "vf: {vf}");
        assert!(!a.iter().any(|s| s.contains("palettegen")));
        assert_eq!(flag_val(&a, "-c:v"), Some("libwebp"));
        assert_eq!(flag_val(&a, "-loop"), Some("0"));
        assert_eq!(a.last().unwrap(), "out.webp");
    }

    #[test]
    fn gif_args_clamps_fps_and_width() {
        // fps 0 → floor 1; absurd width → ceiling 1920.
        let opts = GifOpts {
            fps: 0,
            width: 9999,
            webp: false,
        };
        let a = gif_args("in.mp4", 0.0, 1.0, 1.0, &opts, "out.gif");
        let filter = flag_val(&a, "-filter_complex").unwrap();
        assert!(filter.contains("fps=1"), "filter: {filter}");
        assert!(filter.contains("scale=1920:-1"), "filter: {filter}");
    }

    #[test]
    fn filmstrip_args_resamples_keyframes_evenly() {
        let opts = FilmstripOpts {
            cols: 10,
            frame_width: 160,
            duration: 20.0,
        };
        let a = filmstrip_args("in.mp4", &opts, "out.jpg", false);
        // One input open, decoder restricted to keyframes (the speed win).
        assert_eq!(a.iter().filter(|s| *s == "-i").count(), 1);
        assert_eq!(flag_val(&a, "-i"), Some("in.mp4"));
        assert_eq!(flag_val(&a, "-skip_frame"), Some("nokey"));
        assert_eq!(flag_val(&a, "-threads"), Some("1"));
        assert_eq!(flag_val(&a, "-frames:v"), Some("1"));
        // No per-cell seeks any more.
        assert_eq!(a.iter().filter(|s| *s == "-ss").count(), 0);
        // Resample to cols frames over the whole clip (10/20 = 0.5 fps), then tile.
        let f = flag_val(&a, "-vf").unwrap();
        assert!(f.contains("fps=0.500000"), "vf: {f}");
        assert!(f.contains("scale=160:-2:flags=lanczos"), "vf: {f}");
        assert!(f.contains("tile=10x1"), "vf: {f}");
        // CPU path does not download from GPU memory.
        assert!(!f.contains("hwdownload"), "vf: {f}");
        assert!(!a.iter().any(|s| s == "-hwaccel"), "no hwaccel on CPU path");
        assert_eq!(a.last().unwrap(), "out.jpg");
    }

    #[test]
    fn filmstrip_args_gpu_uses_nvdec_and_downloads_frames() {
        let opts = FilmstripOpts {
            cols: 24,
            frame_width: 160,
            duration: 300.0,
        };
        let a = filmstrip_args("in.mp4", &opts, "out.jpg", true);
        // NVIDIA CUDA decode, frames kept in GPU memory until the filtergraph.
        assert_eq!(flag_val(&a, "-hwaccel"), Some("cuda"));
        assert_eq!(flag_val(&a, "-hwaccel_output_format"), Some("cuda"));
        // Still keyframe-only, one open, one tiled output.
        assert_eq!(flag_val(&a, "-skip_frame"), Some("nokey"));
        assert_eq!(a.iter().filter(|s| *s == "-i").count(), 1);
        assert_eq!(flag_val(&a, "-frames:v"), Some("1"));
        // GPU path drops -threads (decode is on the GPU) and downloads before scale.
        assert!(
            !a.iter().any(|s| s == "-threads"),
            "no -threads on GPU path"
        );
        let f = flag_val(&a, "-vf").unwrap();
        assert!(f.contains("fps=0.080000"), "vf: {f}"); // 24/300
                                                        // hwdownload,format=nv12 must precede the CPU scale.
        let dl = f.find("hwdownload").expect("hwdownload present");
        let sc = f.find("scale=").expect("scale present");
        assert!(dl < sc, "hwdownload must precede scale: {f}");
        assert!(f.contains("format=nv12"), "vf: {f}");
        assert!(f.contains("tile=24x1"), "vf: {f}");
        assert_eq!(a.last().unwrap(), "out.jpg");
    }

    #[test]
    fn filmstrip_args_falls_back_when_duration_unknown() {
        // duration 0 can't set the resample rate → sample 1 keyframe/sec from head.
        let opts = FilmstripOpts {
            cols: 8,
            frame_width: 120,
            duration: 0.0,
        };
        let a = filmstrip_args("in.mp4", &opts, "out.jpg", false);
        assert_eq!(flag_val(&a, "-skip_frame"), Some("nokey"));
        assert_eq!(flag_val(&a, "-threads"), Some("1"));
        assert_eq!(a.iter().filter(|s| *s == "-i").count(), 1);
        let vf = flag_val(&a, "-vf").unwrap();
        assert!(vf.contains("fps=1.000000"), "vf: {vf}");
        assert!(vf.contains("tile=8x1"), "vf: {vf}");
    }

    #[test]
    fn input_segment_builds_seek_input_duration_and_maps() {
        // Copy-all-streams Trim with audio kept.
        let a = input_segment("in.mp4", 2.5, 4.0, "0:v?", true);
        assert_eq!(flag_val(&a, "-ss"), Some("2.5"));
        assert_eq!(flag_val(&a, "-i"), Some("in.mp4"));
        assert_eq!(flag_val(&a, "-t"), Some("4"));
        // -ss precedes -i (fast keyframe input seek).
        let ss = a.iter().position(|s| s == "-ss").unwrap();
        let i = a.iter().position(|s| s == "-i").unwrap();
        assert!(ss < i, "-ss must come before -i");
        let maps: Vec<&String> = a
            .iter()
            .enumerate()
            .filter(|(idx, s)| *s == "-map" && a.get(idx + 1).is_some())
            .map(|(idx, _)| &a[idx + 1])
            .collect();
        assert_eq!(maps, vec!["0:v?", "0:a?"]);
    }

    #[test]
    fn input_segment_omits_audio_map_when_excluded() {
        // Dropping audio = omit the 0:a? map entirely (no -an needed for copy).
        let a = input_segment("in.mp4", 0.0, 1.0, "0:v:0", false);
        assert_eq!(flag_val(&a, "-map"), Some("0:v:0"));
        assert_eq!(a.iter().filter(|s| *s == "-map").count(), 1, "no audio map");
        assert!(!a.iter().any(|s| s == "0:a?"));
    }

    #[test]
    fn audio_args_m4a_copies_then_falls_back_to_aac() {
        let copy = audio_args("in.mp4", 1.0, 3.0, 1.0, false, true, "out.m4a");
        assert!(copy.contains(&"-vn".to_string()), "drops video");
        assert_eq!(flag_val(&copy, "-map"), Some("0:a:0"));
        assert_eq!(flag_val(&copy, "-c:a"), Some("copy"));
        assert_eq!(flag_val(&copy, "-movflags"), Some("+faststart"));
        assert_eq!(copy.last().unwrap(), "out.m4a");
        // copy=false → AAC re-encode for a non-AAC source.
        let aac = audio_args("in.mp4", 1.0, 3.0, 1.0, false, false, "out.m4a");
        assert_eq!(flag_val(&aac, "-c:a"), Some("aac"));
        assert_eq!(flag_val(&aac, "-b:a"), Some("192k"));
    }

    #[test]
    fn audio_args_mp3_always_reencodes() {
        let a = audio_args("in.mp4", 0.0, 2.0, 1.0, true, true, "out.mp3");
        assert!(a.contains(&"-vn".to_string()));
        assert_eq!(flag_val(&a, "-c:a"), Some("libmp3lame"));
        assert_eq!(flag_val(&a, "-q:a"), Some("2"));
        // MP3 never stream-copies even if copy=true was passed.
        assert!(!a.iter().any(|s| s == "copy"));
        assert_eq!(a.last().unwrap(), "out.mp3");
    }

    #[test]
    fn crop_filter_uses_ffmpeg_size_then_offset_order() {
        // ffmpeg order is crop=out_w:out_h:x:y, NOT x:y:w:h.
        assert_eq!(
            compose_vf(Some((320, 180, 1280, 720)), None, None),
            Some("crop=1280:720:320:180".to_string())
        );
        assert_eq!(compose_vf(None, None, None), None);
    }

    #[test]
    fn compose_vf_puts_crop_before_scale() {
        let crop = Some((0, 0, 1280, 720));
        let scale = Some("scale=-2:'min(ih,720)'".to_string());
        assert_eq!(
            compose_vf(crop, scale.clone(), None),
            Some("crop=1280:720:0:0,scale=-2:'min(ih,720)'".to_string())
        );
        assert_eq!(
            compose_vf(crop, None, None).as_deref(),
            Some("crop=1280:720:0:0")
        );
        assert_eq!(compose_vf(None, scale.clone(), None), scale);
        assert_eq!(compose_vf(None, None, None), None);
    }

    #[test]
    fn gif_args_injects_setpts_for_speed_keeping_input_t() {
        let opts = GifOpts {
            fps: 15,
            width: 640,
            webp: false,
        };
        // 2x GIF: setpts leads the palette graph; -t stays an input-side read
        // of the source region (output naturally plays over dur/speed).
        let a = gif_args("in.mp4", 0.0, 4.0, 2.0, &opts, "out.gif");
        let filter = flag_val(&a, "-filter_complex").unwrap();
        assert!(
            filter.starts_with("setpts=0.500000*PTS,fps=15"),
            "filter: {filter}"
        );
        assert_eq!(flag_val(&a, "-t"), Some("4"));
        // 1x adds no setpts (byte-identical to the old graph).
        let b = gif_args("in.mp4", 0.0, 4.0, 1.0, &opts, "out.gif");
        assert!(!flag_val(&b, "-filter_complex").unwrap().contains("setpts"));
        // WebP path retimes too.
        let w = gif_args(
            "in.mp4",
            0.0,
            4.0,
            0.5,
            &GifOpts {
                fps: 24,
                width: 480,
                webp: true,
            },
            "out.webp",
        );
        assert!(flag_val(&w, "-vf")
            .unwrap()
            .starts_with("setpts=2.000000*PTS,fps=24"));
    }

    #[test]
    fn audio_args_speed_forces_reencode_with_atempo() {
        // 0.5x M4A: even with copy=true, atempo forces an AAC re-encode.
        let a = audio_args("in.mp4", 0.0, 4.0, 0.5, false, true, "out.m4a");
        assert_eq!(flag_val(&a, "-filter:a"), Some("atempo=0.500000"));
        assert_eq!(flag_val(&a, "-c:a"), Some("aac"));
        assert!(!a.iter().any(|s| s == "copy"), "speed must not stream-copy");
        // 4x chains atempo; MP3 keeps libmp3lame plus the filter.
        let m = audio_args("in.mp4", 0.0, 4.0, 4.0, true, true, "out.mp3");
        assert_eq!(
            flag_val(&m, "-filter:a"),
            Some("atempo=2.0,atempo=2.000000")
        );
        assert_eq!(flag_val(&m, "-c:a"), Some("libmp3lame"));
        // 1x is unchanged: copy still allowed, no audio filter.
        let c = audio_args("in.mp4", 0.0, 4.0, 1.0, false, true, "out.m4a");
        assert_eq!(flag_val(&c, "-c:a"), Some("copy"));
        assert!(!c.iter().any(|s| s == "-filter:a"));
    }

    #[test]
    fn speed_setpts_filter_inverts_speed_and_skips_unit() {
        // 2x faster → halve the timestamps.
        assert_eq!(
            speed_setpts_filter(2.0),
            Some("setpts=0.500000*PTS".to_string())
        );
        // 0.5x slower → double the timestamps.
        assert_eq!(
            speed_setpts_filter(0.5),
            Some("setpts=2.000000*PTS".to_string())
        );
        assert_eq!(
            speed_setpts_filter(4.0),
            Some("setpts=0.250000*PTS".to_string())
        );
        // 1x is a no-op so the lossless/normal path is untouched.
        assert_eq!(speed_setpts_filter(1.0), None);
    }

    #[test]
    fn atempo_chain_stays_within_per_stage_limits() {
        // In-range speeds are a single stage.
        assert_eq!(atempo_chain(1.5), Some("atempo=1.500000".to_string()));
        assert_eq!(atempo_chain(2.0), Some("atempo=2.000000".to_string()));
        assert_eq!(atempo_chain(0.5), Some("atempo=0.500000".to_string()));
        // Out-of-range speeds chain 2.0 / 0.5 stages plus the remainder.
        assert_eq!(
            atempo_chain(4.0),
            Some("atempo=2.0,atempo=2.000000".to_string())
        );
        assert_eq!(
            atempo_chain(0.25),
            Some("atempo=0.5,atempo=0.500000".to_string())
        );
        // Every stage stays within ffmpeg's 0.5..=2.0 atempo window.
        for &s in &[0.25_f64, 0.5, 0.75, 1.5, 2.0, 3.0, 4.0] {
            let chain = atempo_chain(s).unwrap();
            for stage in chain.split(',') {
                let v: f64 = stage.trim_start_matches("atempo=").parse().unwrap();
                assert!(
                    (0.5..=2.0).contains(&v),
                    "stage {stage} out of range for {s}x"
                );
            }
        }
        assert_eq!(atempo_chain(1.0), None);
    }

    #[test]
    fn input_segment_caps_output_at_retimed_duration() {
        // 0.5x of a 4 s region → 8 s of output; -ss/-i still cover the source.
        let a = input_segment("in.mp4", 2.0, 8.0, "0:v:0", true);
        assert_eq!(flag_val(&a, "-ss"), Some("2"));
        assert_eq!(flag_val(&a, "-i"), Some("in.mp4"));
        assert_eq!(flag_val(&a, "-t"), Some("8"));
        // -t stays AFTER -i (an output cap, not an input window).
        let i = a.iter().position(|s| s == "-i").unwrap();
        let t = a.iter().position(|s| s == "-t").unwrap();
        assert!(i < t, "-t must remain an output cap (after -i)");
        let maps: Vec<&String> = a
            .iter()
            .enumerate()
            .filter(|(idx, s)| *s == "-map" && a.get(idx + 1).is_some())
            .map(|(idx, _)| &a[idx + 1])
            .collect();
        assert_eq!(maps, vec!["0:v:0", "0:a?"]);
    }

    #[test]
    fn compose_vf_speed_appends_setpts_last() {
        let crop = Some((0, 0, 1280, 720));
        let scale = Some("scale=-2:'min(ih,720)'".to_string());
        let setpts = Some("setpts=0.500000*PTS".to_string());
        // crop, then scale, then setpts — pixel order preserved, retime last.
        assert_eq!(
            compose_vf(crop, scale.clone(), setpts.clone()),
            Some("crop=1280:720:0:0,scale=-2:'min(ih,720)',setpts=0.500000*PTS".to_string())
        );
        // setpts alone (no crop/scale).
        assert_eq!(compose_vf(None, None, setpts.clone()), setpts);
        // No retime leaves the crop and scale filters unchanged.
        assert_eq!(
            compose_vf(crop, scale, None).as_deref(),
            Some("crop=1280:720:0:0,scale=-2:'min(ih,720)'")
        );
        assert_eq!(compose_vf(None, None, None), None);
    }

    #[test]
    fn waveform_args_decodes_mono_pcm_to_stdout() {
        let a = waveform_args("in.mp4");
        assert_eq!(flag_val(&a, "-i"), Some("in.mp4"));
        assert!(a.contains(&"-vn".to_string()), "should drop video");
        assert_eq!(flag_val(&a, "-ac"), Some("1"));
        assert_eq!(flag_val(&a, "-ar"), Some("4000"));
        assert_eq!(flag_val(&a, "-f"), Some("s16le"));
        assert_eq!(a.last().unwrap(), "pipe:1");
    }

    fn pcm(samples: &[i16]) -> Vec<u8> {
        samples.iter().flat_map(|s| s.to_le_bytes()).collect()
    }

    #[test]
    fn peaks_buckets_and_normalises_to_loudest() {
        // 4 buckets of 2 equal samples → RMS 0, 100, 0, 32767 → normalise to 32767.
        let bytes = pcm(&[0, 0, 100, 100, 0, 0, 32767, 32767]);
        let p = peaks(&bytes, 4);
        assert_eq!(p.len(), 4);
        assert_eq!(p[0], 0.0);
        assert_eq!(p[2], 0.0);
        assert!((p[3] - 1.0).abs() < 1e-6, "loudest bucket fills: {}", p[3]);
        assert!(
            (p[1] - 100.0 / 32767.0).abs() < 1e-4,
            "quiet bucket: {}",
            p[1]
        );
    }

    #[test]
    fn peaks_handles_silence_and_clipping_edges() {
        // Silence → all zeros (no divide-by-zero).
        assert_eq!(peaks(&pcm(&[0, 0, 0, 0]), 4), vec![0.0; 4]);
        // No samples (audio-less Clip) → flat waveform of the requested length.
        assert_eq!(peaks(&[], 3), vec![0.0, 0.0, 0.0]);
        // Negative clip is treated by magnitude; full-scale → 1.0.
        let p = peaks(&pcm(&[i16::MIN, i16::MIN, 0, 0]), 2);
        assert!(
            (p[0] - 1.0).abs() < 1e-6,
            "clipped negative fills: {}",
            p[0]
        );
        assert_eq!(p[1], 0.0);
        // With fewer samples than buckets, use the nearest sample; a dangling
        // byte from a partial s16le sample isn't read.
        let mut short = pcm(&[10_000, -10_000]);
        short.push(0xff);
        assert_eq!(peaks(&short, 5), vec![1.0; 5]);
    }
}
