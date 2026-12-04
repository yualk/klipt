#!/usr/bin/env bash
# Stages the ffmpeg binary as a Tauri sidecar (gitignored, not committed).
# Linux counterpart of fetch-ffmpeg.ps1: downloads a pinned static GPL build
# from BtbN's FFmpeg-Builds autobuilds.
# Run from anywhere: bash scripts/fetch-ffmpeg.sh
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
dest="$root/src-tauri/binaries"
mkdir -p "$dest"

triple="$(rustc --print host-tuple | tr -d '[:space:]')"
echo "Target triple: $triple"

# Use the same retained BtbN month-end build as fetch-libav.sh.
# Encoders include h264_nvenc, libx264, aac, hevc_nvenc, av1_nvenc, and libx265.
url="https://github.com/FFmpeg-Builds/FFmpeg-Builds/releases/download/autobuild-2026-11-30-12-45/ffmpeg-n8.1.3-1018-g945159fc5b-linux64-gpl-8.1.tar.xz"
sha256="3bd3f0fbc19de29dc1ab395ca8539cd4f202d6a95be6a7ff7a8e2ddb966f92da"
tarball="${TMPDIR:-/tmp}/klipt-ffmpeg.tar.xz"

echo "Downloading FFmpeg (8.1 branch, linux64 GPL)..."
curl -fsSL -o "$tarball" "$url"

got="$(sha256sum "$tarball" | cut -d' ' -f1)"
if [ "$got" != "$sha256" ]; then
    echo "ffmpeg checksum mismatch" >&2
    echo "  expected: $sha256" >&2
    echo "  got:      $got" >&2
    exit 1
fi
echo "Checksum verified: $got"

tmp="${TMPDIR:-/tmp}/klipt-ffmpeg"
rm -rf "$tmp"
mkdir -p "$tmp"
tar -xJf "$tarball" -C "$tmp"

exe="$(find "$tmp" -type f -path '*/bin/ffmpeg' | head -n 1)"
if [ -z "$exe" ]; then
    echo "ffmpeg binary not found inside the downloaded archive" >&2
    exit 1
fi

# App-specific sidecar name: Tauri's .deb installs external binaries into
# /usr/bin, so a bare "ffmpeg" would collide with the distro's ffmpeg package.
out="$dest/klipt-ffmpeg-$triple"
cp -f "$exe" "$out"
chmod +x "$out"
echo "Staged ffmpeg sidecar ($(du -m "$out" | cut -f1) MB) -> $out"
