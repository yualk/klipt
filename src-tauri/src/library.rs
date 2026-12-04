//! Watched-folder scanning: walk the clips folder (recursing into per-game
//! subfolders) and surface media files newest-first for the library grid.
//! Everything Klipt can produce shows back up here — videos, the GIF/WebP
//! exports, and audio-only exports — each tagged with a media kind so the
//! frontend can render and open it appropriately.

use std::cmp::Reverse;
use std::collections::HashSet;
use std::path::Path;

use serde::Serialize;

pub(crate) const VIDEO_EXTS: [&str; 6] = ["mp4", "mov", "mkv", "avi", "webm", "m4v"];
/// Animated-image outputs (Klipt's own GIF/WebP exports). Rendered natively by
/// the webview, so the grid shows them without any ffmpeg work.
pub(crate) const ANIM_EXTS: [&str; 2] = ["gif", "webp"];
/// Audio-only files (Klipt's M4A/MP3 exports first, plus common lossless/open
/// formats so a stray recording still shows up).
pub(crate) const AUDIO_EXTS: [&str; 6] = ["m4a", "mp3", "wav", "ogg", "flac", "opus"];

/// Whether an extension belongs to any media kind Klipt lists. The folder
/// watcher uses this to ignore filesystem noise (logs, temp files).
pub(crate) fn is_media_ext(ext: &str) -> bool {
    media_kind(ext).is_some()
}

/// Classify a file extension into the media kind the frontend keys its card
/// rendering and open behaviour on. `None` = not a media file Klipt lists.
fn media_kind(ext: &str) -> Option<&'static str> {
    if VIDEO_EXTS.iter().any(|v| ext.eq_ignore_ascii_case(v)) {
        return Some("video");
    }
    if ANIM_EXTS.iter().any(|v| ext.eq_ignore_ascii_case(v)) {
        return Some("anim");
    }
    if AUDIO_EXTS.iter().any(|v| ext.eq_ignore_ascii_case(v)) {
        return Some("audio");
    }
    None
}

/// Safety ceiling on how many Clips `list_recent_clips` returns. The frontend
/// virtualizes the grid, so this isn't about render cost — it bounds the scan's
/// payload/memory if a watched folder is pointed somewhere pathological. Far
/// above any realistic game-clip library.
const MAX_CLIPS: usize = 50_000;

/// A Clip surfaced in the recent-clips list.
#[derive(Serialize)]
pub(crate) struct ClipEntry {
    path: String,
    name: String,
    /// Parent folder name — ShadowPlay stores per-game, so this is the game.
    game: String,
    modified: u64,
    size_bytes: u64,
    /// Media kind: "video" | "anim" (GIF/WebP) | "audio". Drives card rendering
    /// and what opening the entry does (editor vs viewer).
    kind: &'static str,
}

/// List recent media from the watched folder and the configured output folder.
#[tauri::command]
pub(crate) async fn list_recent_clips(
    folder: String,
    output_dir: Option<String>,
) -> Result<Vec<ClipEntry>, String> {
    // The walk is blocking (synchronous `read_dir` + `metadata`), so run it on a
    // blocking thread rather than tying up an async-runtime worker for the whole
    // scan — keeps the runtime free to service thumbnail/probe commands meanwhile.
    tauri::async_runtime::spawn_blocking(move || scan_library(&folder, output_dir.as_deref()))
        .await
        .map_err(|e| e.to_string())
}

const MAX_DEPTH: usize = 3;

fn scan_library(folder: &str, output_dir: Option<&str>) -> Vec<ClipEntry> {
    let mut scan = Scan {
        output: output_dir
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(Path::new),
        ..Scan::default()
    };
    scan.walk(Path::new(folder), 0, MAX_DEPTH, false);
    if let Some(output) = scan.output.take() {
        scan.walk(output, 0, MAX_DEPTH, true);
        if !scan.extra.is_empty() {
            let seen: HashSet<_> = scan.watched.iter().map(|e| e.path.as_str()).collect();
            scan.extra.retain(|e| !seen.contains(e.path.as_str()));
        }
    }
    scan.watched.append(&mut scan.extra);
    scan.watched.sort_by_key(|e| Reverse(e.modified));
    scan.watched.truncate(MAX_CLIPS);
    scan.watched
}

#[derive(Default)]
struct Scan<'a> {
    output: Option<&'a Path>,
    watched: Vec<ClipEntry>,
    extra: Vec<ClipEntry>,
}

impl Scan<'_> {
    fn walk(&mut self, dir: &Path, depth: usize, mut limit: usize, separate: bool) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        // Reuse this walk only on an exact spelling match. Path equality can
        // normalize separators and dots, but dedup uses the returned strings.
        if self
            .output
            .is_some_and(|out| out.as_os_str() == dir.as_os_str())
        {
            self.output = None;
            limit = depth + MAX_DEPTH;
        }
        // Preserve watched entries first on equal timestamps, even when the
        // output root extends a nested branch beyond the watched depth limit.
        let extra = separate || depth > MAX_DEPTH;
        for entry in rd.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_symlink() {
                continue;
            }
            if file_type.is_dir() {
                if depth < limit {
                    self.walk(&entry.path(), depth + 1, limit, separate);
                }
                continue;
            }
            let path = entry.path();
            let Some(kind) = path
                .extension()
                .and_then(|s| s.to_str())
                .and_then(media_kind)
            else {
                continue;
            };
            let Ok(meta) = entry.metadata() else { continue };
            let modified = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let parent = path.parent();
            let game = if separate && depth == 0 && parent == Some(dir) {
                "Exports".into()
            } else {
                parent
                    .and_then(Path::file_name)
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            };
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let path = path
                .into_os_string()
                .into_string()
                .unwrap_or_else(|s| s.to_string_lossy().into_owned());
            let clips = if extra {
                &mut self.extra
            } else {
                &mut self.watched
            };
            clips.push(ClipEntry {
                path,
                name,
                game,
                modified,
                size_bytes: meta.len(),
                kind,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    // A fresh, collision-free temp dir per call: tests in this crate run
    // concurrently and have re-run, so a fixed name races against itself.
    fn unique_temp_dir(label: &str) -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("klipt_test_{label}_{}_{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn collect_clips_finds_videos_recursively_and_skips_non_videos() {
        let root = unique_temp_dir("collect_clips");
        let game = root.join("Apex Legends");
        std::fs::create_dir_all(&game).unwrap();
        // two videos in a per-game subfolder + one non-video, one video at root
        std::fs::write(game.join("clip1.mp4"), b"x").unwrap();
        std::fs::write(game.join("clip2.MKV"), b"x").unwrap(); // case-insensitive ext
        std::fs::write(game.join("notes.txt"), b"x").unwrap();
        std::fs::write(root.join("loose.webm"), b"x").unwrap();

        let out = scan_library(&root.to_string_lossy(), None);

        assert_eq!(out.len(), 3, "should find 3 videos, skip the .txt");
        let names: std::collections::HashSet<_> = out.iter().map(|e| e.name.clone()).collect();
        assert!(names.contains("clip1.mp4"));
        assert!(names.contains("clip2.MKV"));
        assert!(names.contains("loose.webm"));
        assert!(!names.contains("notes.txt"));
        // the per-game subfolder name is recorded as the game
        let apex = out.iter().find(|e| e.name == "clip1.mp4").unwrap();
        assert_eq!(apex.game, "Apex Legends");
        assert_eq!(apex.kind, "video");

        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn media_kind_classifies_all_supported_extensions() {
        assert_eq!(media_kind("mp4"), Some("video"));
        assert_eq!(media_kind("MKV"), Some("video")); // case-insensitive
        assert_eq!(media_kind("gif"), Some("anim"));
        assert_eq!(media_kind("WebP"), Some("anim"));
        assert_eq!(media_kind("m4a"), Some("audio"));
        assert_eq!(media_kind("MP3"), Some("audio"));
        assert_eq!(media_kind("txt"), None);
        assert_eq!(media_kind(""), None);
    }

    #[test]
    fn collect_clips_surfaces_gif_and_audio_exports_with_their_kind() {
        let root = unique_temp_dir("collect_kinds");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("moment.gif"), b"x").unwrap();
        std::fs::write(root.join("loop.webp"), b"x").unwrap();
        std::fs::write(root.join("callout.m4a"), b"x").unwrap();
        std::fs::write(root.join("song.mp3"), b"x").unwrap();

        let out = scan_library(&root.to_string_lossy(), None);

        let kind_of = |n: &str| out.iter().find(|e| e.name == n).map(|e| e.kind);
        assert_eq!(kind_of("moment.gif"), Some("anim"));
        assert_eq!(kind_of("loop.webp"), Some("anim"));
        assert_eq!(kind_of("callout.m4a"), Some("audio"));
        assert_eq!(kind_of("song.mp3"), Some("audio"));

        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn scan_library_merges_a_separate_output_dir_and_labels_root_exports() {
        let watched = unique_temp_dir("scan_watched");
        let out = unique_temp_dir("scan_out");
        let game = watched.join("Apex Legends");
        std::fs::create_dir_all(&game).unwrap();
        std::fs::create_dir_all(out.join("older")).unwrap();
        std::fs::write(game.join("clip.mp4"), b"x").unwrap();
        std::fs::write(out.join("clip_trim.mp4"), b"x").unwrap();
        std::fs::write(out.join("clip_gif.gif"), b"x").unwrap();
        // A file in a subfolder of the output dir keeps its folder name as game.
        std::fs::write(out.join("older").join("old_trim.mp4"), b"x").unwrap();

        let entries = scan_library(&watched.to_string_lossy(), Some(&out.to_string_lossy()));

        let names: Vec<_> = entries.iter().map(|e| e.name.as_str()).collect();
        assert!(names.contains(&"clip.mp4"));
        assert!(names.contains(&"clip_trim.mp4"));
        assert!(names.contains(&"clip_gif.gif"));
        assert!(names.contains(&"old_trim.mp4"));
        // Root-level exports group under "Exports"; nested keep their folder.
        let game_of = |n: &str| {
            entries
                .iter()
                .find(|e| e.name == n)
                .map(|e| e.game.clone())
                .unwrap()
        };
        assert_eq!(game_of("clip_trim.mp4"), "Exports");
        assert_eq!(game_of("clip_gif.gif"), "Exports");
        assert_eq!(game_of("old_trim.mp4"), "older");
        assert_eq!(game_of("clip.mp4"), "Apex Legends");

        std::fs::remove_dir_all(&watched).unwrap();
        std::fs::remove_dir_all(&out).unwrap();
    }

    #[test]
    fn scan_library_dedupes_an_output_dir_nested_inside_the_watched_folder() {
        let watched = unique_temp_dir("scan_nested");
        let out = watched.join("exports");
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(out.join("clip_trim.mp4"), b"x").unwrap();

        let entries = scan_library(&watched.to_string_lossy(), Some(&out.to_string_lossy()));

        // Found by both roots, listed once (the watched-tree walk wins, so the
        // game label stays the folder name rather than "Exports").
        assert_eq!(entries.len(), 1, "nested output dir must not duplicate");
        assert_eq!(entries[0].name, "clip_trim.mp4");

        std::fs::remove_dir_all(&watched).unwrap();
    }

    #[test]
    fn scan_library_respects_each_roots_depth_and_keeps_watched_ties_first() {
        let watched = unique_temp_dir("scan_depth");
        let mut dirs = vec![watched.clone()];
        for depth in 0..=7 {
            let dir = &dirs[depth];
            std::fs::create_dir_all(dir).unwrap();
            std::fs::File::create(dir.join(format!("{depth}.mp4")))
                .unwrap()
                .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000))
                .unwrap();
            dirs.push(dir.join("sub"));
        }

        let folder = watched.to_str().unwrap();
        let plain = scan_library(folder, None);
        assert_eq!(plain.len(), 4);
        for (depth, output) in dirs.iter().enumerate().take(5) {
            let entries = scan_library(folder, Some(output.to_str().unwrap()));
            assert_eq!(entries.len(), depth + 4);
            for (entry, watched_entry) in entries.iter().zip(&plain) {
                assert_eq!(entry.path, watched_entry.path);
                assert_eq!(entry.game, watched_entry.game);
            }
            for (level, dir) in dirs.iter().enumerate().skip(4).take(depth) {
                let expected_path = dir.join(format!("{level}.mp4"));
                let entry = entries
                    .iter()
                    .find(|e| e.path == expected_path.to_str().unwrap())
                    .unwrap();
                assert_eq!(
                    entry.game,
                    if depth == 4 && level == 4 {
                        "Exports"
                    } else {
                        "sub"
                    }
                );
            }
        }

        std::fs::remove_dir_all(&watched).unwrap();
    }

    #[test]
    fn scan_library_without_output_dir_matches_plain_walk() {
        let watched = unique_temp_dir("scan_plain");
        std::fs::create_dir_all(&watched).unwrap();
        std::fs::write(watched.join("a.mp4"), b"x").unwrap();

        // None and blank both mean "no second root".
        assert_eq!(scan_library(&watched.to_string_lossy(), None).len(), 1);
        assert_eq!(
            scan_library(&watched.to_string_lossy(), Some("  ")).len(),
            1
        );

        std::fs::remove_dir_all(&watched).unwrap();
    }

    // Symlink creation is portable enough on Unix (CI) to assert the reparse-point
    // skip directly; on Windows it needs privilege, so we rely on the same
    // `is_symlink()` guard there without a dedicated test.
    #[cfg(unix)]
    #[test]
    fn collect_clips_does_not_follow_a_symlink_loop() {
        let root = unique_temp_dir("collect_symlink_loop");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("real.mp4"), b"x").unwrap();
        // A child that links back to its own parent — a classic walk loop.
        std::os::unix::fs::symlink(&root, root.join("loop")).unwrap();

        let out = scan_library(&root.to_string_lossy(), None);

        // The loop is skipped, so the single real video is found exactly once
        // (and the walk terminates instead of re-entering via the link).
        assert_eq!(
            out.len(),
            1,
            "symlink loop must not be followed or double-counted"
        );
        assert_eq!(out[0].name, "real.mp4");

        std::fs::remove_dir_all(&root).unwrap();
    }
}
