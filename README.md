# MARS

MARS is a native Windows desktop island based on [Ada Notch](README.upstream.md). The current foundation runs Ada's interactive island and tray under a separate MARS identity, with its own startup entry and settings directories.

## Run from source

On x64 Windows with stable Rust and the Visual Studio C++ build tools installed, run the following commands.

```powershell
cargo build --release --locked
cargo test --locked
.\target\release\mars.exe
```

Click the island to open it, then click outside or press Escape to close it. Turn on **Expand on hover** in Settings if you prefer hover. Right-click the MARS tray icon for monitor, appearance, startup and exit options. Settings are stored in `%APPDATA%\MARS`, and machine-local data uses `%LOCALAPPDATA%\MARS`.

In Settings, choose top-left, top-center or top-right placement. You can adjust the top margin and collapsed size, disable always-on-top, or keep the island visible during fullscreen. Choose the display from **Notch monitor** in the tray menu.

Choose **Glass** for an acrylic backdrop where Windows supports it, **Translucent** for tint and transparency, or **Solid** for an opaque surface. **Glass effects** controls transparency and glow across those styles. Settings also offers accent color, opacity and reduced motion.

The [development roadmap](docs/mars-roadmap.md) tracks the MARS island, media and dashboard work. See [LICENSE](LICENSE) and [NOTICE](NOTICE) for Ada and third-party attribution.
