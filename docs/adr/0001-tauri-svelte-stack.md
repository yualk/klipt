# Tauri and Svelte for a lightweight desktop shell

Choose Tauri over Electron to use the system webview instead of bundling Chromium.
Use Svelte for the UI. This trades a heavier development toolchain, including Rust
and MSVC on Windows, for a smaller desktop shell.

Windows is the current CI and installer target. The repo also has Linux build
configuration and staging scripts.
