# Bundle FFmpeg as a Tauri sidecar

Klipt bundles FFmpeg as a Tauri **sidecar** for re-encoding and inputs the
linked libav path cannot process. Users do not need to install FFmpeg or put
it on PATH.

Why: zero-config for the user (it Just Works on a clean machine), and a pinned version
means predictable behaviour. The cost is a larger installer (FFmpeg is tens of MB) — a
deliberate trade of install size for reliability and a frictionless first run. We accept
the size hit because "drop a clip, trim, done" with no setup is the core promise.
