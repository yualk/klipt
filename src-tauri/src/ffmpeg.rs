//! Bundled-FFmpeg sidecar plumbing: running the process (plain + progress-
//! streamed), and parsing the bits of its banner / `-progress` output the rest
//! of the app needs (duration, dimensions, completion fraction).

use std::path::Path;

use tauri::AppHandle;
use tauri_plugin_shell::process::Output;
use tauri_plugin_shell::ShellExt;

pub(crate) async fn run_ffmpeg(app: &AppHandle, args: Vec<String>) -> Result<Output, String> {
    app.shell()
        .sidecar("klipt-ffmpeg")
        .map_err(|e| e.to_string())?
        .args(args)
        .output()
        .await
        .map_err(|e| e.to_string())
}

/// Check that an export succeeded and wrote its file. Remove a partial output
/// on failure so it neither appears in the library nor takes an output name.
pub(crate) async fn run_ffmpeg_checked(
    app: &AppHandle,
    args: Vec<String>,
    label: &str,
    expected: &Path,
) -> Result<(), String> {
    let output = run_ffmpeg(app, args).await?;
    if !output.status.success() || !expected.exists() {
        let _ = std::fs::remove_file(expected);
        return Err(format!(
            "{label} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(())
}

/// Outcome of a streamed ffmpeg run — mirrors the bits of `Output` the encode
/// paths need (success + captured stderr for error reporting).
pub(crate) struct RunResult {
    pub(crate) success: bool,
    pub(crate) stderr: String,
}

/// Run ffmpeg while streaming progress to the frontend. Spawns the sidecar
/// (rather than awaiting `.output()`) so `-progress` lines can be read live;
/// each parsed fraction is mapped into `[base, base+span]` and emitted on the
/// `compress-progress` event. This lets a multi-pass encode map pass 1 → 0–50%
/// and pass 2 → 50–100%. stderr is captured for error messages; stdout carries
/// the machine-readable progress keys (`-progress pipe:1`).
pub(crate) async fn run_ffmpeg_progress(
    app: &AppHandle,
    args: Vec<String>,
    total_secs: f64,
    base: f64,
    span: f64,
) -> Result<RunResult, String> {
    use tauri::Emitter;
    use tauri_plugin_shell::process::CommandEvent;

    // Prepend progress reporting to stdout and silence the periodic stderr
    // stats line so only real diagnostics land in `stderr`.
    let mut full: Vec<String> = vec!["-progress".into(), "pipe:1".into(), "-nostats".into()];
    full.extend(args);

    let (mut rx, _child) = app
        .shell()
        .sidecar("klipt-ffmpeg")
        .map_err(|e| e.to_string())?
        .args(full)
        .spawn()
        .map_err(|e| e.to_string())?;

    let mut stderr = String::new();
    let mut success = false;
    while let Some(event) = rx.recv().await {
        match event {
            CommandEvent::Stdout(bytes) => {
                let chunk = String::from_utf8_lossy(&bytes);
                for line in chunk.lines() {
                    if let Some(frac) = parse_progress(line, total_secs) {
                        let p = (base + frac * span).clamp(0.0, 1.0);
                        let _ = app.emit("compress-progress", p);
                    }
                }
            }
            CommandEvent::Stderr(bytes) => {
                stderr.push_str(&String::from_utf8_lossy(&bytes));
            }
            CommandEvent::Terminated(payload) => {
                success = payload.code == Some(0);
            }
            // The shell plugin emits Error (instead of Terminated) when it can't
            // even wait on the child. Capture it so the caller surfaces a real
            // reason rather than a blank "failed: ".
            CommandEvent::Error(e) => {
                stderr.push_str(&e);
            }
            _ => {}
        }
    }
    // A run that ended without a zero exit and left no diagnostic would otherwise
    // bubble up as an empty error message; give it something actionable.
    if !success && stderr.trim().is_empty() {
        stderr = "ffmpeg ended without reporting an exit code".into();
    }
    Ok(RunResult { success, stderr })
}

/// Parse ffmpeg's `-i` stderr banner for a Clip's duration (seconds) and the
/// first video stream's pixel dimensions. ffmpeg prints these lines in English
/// regardless of system locale. Any field that can't be found stays 0.
pub(crate) fn parse_ffmpeg_probe(stderr: &str) -> (f64, u32, u32, f64) {
    let duration = stderr
        .split_once("Duration:")
        .and_then(|(_, tail)| tail.split(',').next())
        .and_then(|token| parse_hms(token.trim()))
        .unwrap_or(0.0);
    let (mut width, mut height, mut fps) = (0, 0, 0.0);
    // The lower bound rejects codec tags such as `0x31637661`.
    if let Some(line) = stderr.lines().find(|l| l.contains("Video:")) {
        let mut previous = "";
        for token in line.split([' ', ',']).filter(|token| !token.is_empty()) {
            if width == 0 {
                let dimensions = token
                    .split_once('x')
                    .and_then(|(w, h)| Some((w.parse::<u32>().ok()?, h.parse::<u32>().ok()?)))
                    .filter(|&(w, h)| w >= 16 && h >= 16);
                if let Some((w, h)) = dimensions {
                    (width, height) = (w, h);
                }
            }
            if token == "fps" {
                fps = previous.parse().unwrap_or(fps);
            }
            previous = token;
        }
    }

    (duration, width, height, fps)
}

/// Parse "HH:MM:SS.ffff" into seconds. Returns None for "N/A" or malformed input.
fn parse_hms(s: &str) -> Option<f64> {
    let mut parts = s.split(':');
    let h = parts.next()?.parse::<f64>().ok()?;
    let m = parts.next()?.parse::<f64>().ok()?;
    let sec = parts.next()?.parse::<f64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(h * 3600.0 + m * 60.0 + sec)
}

/// Parse one line of ffmpeg's `-progress` output into an overall completion
/// fraction in `[0, 1]`. Recognises `out_time_us=` (microseconds) and the
/// human-readable `out_time=HH:MM:SS.ffff`; every other key returns None. The
/// early negative-sentinel timestamp clamps to 0, an overshoot clamps to 1, and
/// a non-positive `total_secs` yields None (can't compute a fraction). Pure.
fn parse_progress(line: &str, total_secs: f64) -> Option<f64> {
    if total_secs <= 0.0 || total_secs.is_nan() {
        return None;
    }
    let line = line.trim();
    let secs = if let Some(v) = line.strip_prefix("out_time_us=") {
        v.trim().parse::<f64>().ok()? / 1_000_000.0
    } else {
        parse_hms(line.strip_prefix("out_time=")?.trim())?
    };
    Some((secs / total_secs).clamp(0.0, 1.0))
}

/// Probe off the async runtime. Use the sidecar for inputs the linked decoder
/// can't fully describe; that retains the banner's best-effort partial results.
pub(crate) async fn ffmpeg_probe(app: &AppHandle, path: &str) -> (f64, u32, u32, f64) {
    let input = path.to_owned();
    if let Ok(Some(info)) =
        tauri::async_runtime::spawn_blocking(move || crate::libav::probe(&input)).await
    {
        return info;
    }
    match run_ffmpeg(
        app,
        vec!["-hide_banner".into(), "-i".into(), path.to_string()],
    )
    .await
    {
        Ok(out) => parse_ffmpeg_probe(&String::from_utf8_lossy(&out.stderr)),
        Err(_) => (0.0, 0, 0, 0.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_progress_reads_out_time_us_and_clamps() {
        // Half-way through a 10s encode.
        let p = parse_progress("out_time_us=5000000", 10.0).unwrap();
        assert!((p - 0.5).abs() < 1e-9, "p was {p}");
        // Overshoot clamps to 1.0; the early negative sentinel clamps to 0.0.
        assert_eq!(parse_progress("out_time_us=20000000", 10.0), Some(1.0));
        assert_eq!(
            parse_progress("out_time_us=-9223372036854775807", 10.0),
            Some(0.0)
        );
    }

    #[test]
    fn parse_progress_reads_human_out_time() {
        let p = parse_progress("out_time=00:00:05.000000", 10.0).unwrap();
        assert!((p - 0.5).abs() < 1e-9, "p was {p}");
        let p2 = parse_progress("out_time=00:01:00.000000", 120.0).unwrap();
        assert!((p2 - 0.5).abs() < 1e-9, "p2 was {p2}");
    }

    #[test]
    fn parse_progress_ignores_other_keys_and_zero_total() {
        // Non-timestamp keys carry no fraction.
        assert_eq!(parse_progress("frame=42", 10.0), None);
        assert_eq!(parse_progress("progress=continue", 10.0), None);
        assert_eq!(parse_progress("out_time=N/A", 10.0), None);
        // Without a known duration there's no fraction to compute.
        assert_eq!(parse_progress("out_time_us=5000000", 0.0), None);
    }

    #[test]
    fn parse_progress_rejects_nan_and_negative_total() {
        assert_eq!(parse_progress("out_time_us=5000000", f64::NAN), None);
        assert_eq!(parse_progress("out_time_us=5000000", -10.0), None);
    }

    #[test]
    fn parse_ffmpeg_probe_reads_duration_and_dimensions() {
        let stderr = "\
Input #0, mov,mp4,m4a,3gp,3g2,mj2, from 'clip.mp4':
  Metadata:
    major_brand     : isom
  Duration: 00:02:34.56, start: 0.000000, bitrate: 8234 kb/s
  Stream #0:0[0x1](und): Video: h264 (High) (avc1 / 0x31637661), yuv420p(tv), 1920x1080 [SAR 1:1 DAR 16:9], 8000 kb/s, 60 fps
  Stream #0:1[0x2](und): Audio: aac (LC) (mp4a / 0x6134706D), 48000 Hz, stereo, fltp, 234 kb/s
";
        let (d, w, h, fps) = parse_ffmpeg_probe(stderr);
        assert!((d - 154.56).abs() < 0.01, "duration was {d}");
        assert_eq!((w, h), (1920, 1080));
        assert!((fps - 60.0).abs() < 0.01, "fps was {fps}");
    }

    #[test]
    fn parse_ffmpeg_probe_handles_missing_or_na_fields() {
        // No Duration / no Video line -> all zeros, no panic.
        assert_eq!(
            parse_ffmpeg_probe("garbage with no fields"),
            (0.0, 0, 0, 0.0)
        );
        // Duration N/A parses to 0 but dimensions + fps still read.
        let s = "  Duration: N/A, bitrate: N/A\n  Stream #0:0: Video: h264, 1280x720, 30 fps\n";
        let (d, w, h, fps) = parse_ffmpeg_probe(s);
        assert_eq!(d, 0.0);
        assert_eq!((w, h), (1280, 720));
        assert_eq!(fps, 30.0);
    }
}
