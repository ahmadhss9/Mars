# MARS

<img src="assets/icon/mars_256.png" alt="MARS app icon" width="128" height="128">

MARS is a native Windows desktop island that puts media, a quick overview, and everyday tools in a floating panel along the top edge of your display.

## Download

Get the [latest release](https://github.com/ahmadhss9/Mars/releases/latest) for x64 Windows. The installer adds a Start menu shortcut and offers optional startup at sign-in. The portable `mars.exe` runs directly. Each release includes a SHA-256 checksum manifest.

## What you can do

- Click the island to open it. Click outside or press Escape to close it. Enable **Expand on hover** if you prefer hover.
- Open the **MARS Dashboard** from the Start menu, by launching `mars.exe`, or with **Open MARS** in the tray. Use the sidebar to navigate settings.
- Use **Island** to choose a startup position, size, top margin, expansion, always-on-top, and fullscreen behavior. Drag the collapsed island or the expanded panel’s title to move it while MARS is running. Use **Return to startup position** to put it back, or restart MARS. Pick a startup display from the tray.
- Use **Appearance** to change the backdrop, opacity, accent, and glow.
- The idle mascot writes “Hello” and waves when the collapsed island has no activity to show. Toggle the mascot in **Appearance**.
- Use **Widgets** to enable and reorder island pages, or pause optional widgets. Clipboard, notifications, and camera or microphone status require opt-in.
- Use **Startup & background** to manage sign-in, close-to-tray behavior, and island visibility. Use **Performance** to see CPU and memory usage and reduce motion.
- Use **General** to back up, restore, or reset preferences and enable the local diagnostic log.

## Run from source

On x64 Windows with stable Rust and the Visual Studio C++ build tools installed, run the following commands.

```powershell
cargo build --release --locked
cargo test --locked
.\target\release\mars.exe
```

MARS stores settings in `%APPDATA%\MARS` and machine-local data in `%LOCALAPPDATA%\MARS`.

See the [v0.2.0 performance measurements](docs/performance.md) for the startup and resource-use test conditions.

## Smart Media

Open **Media** from the island and click **Auto** to choose a playback session. Select **Automatic** to follow Windows again. If the selected session closes, MARS returns to automatic selection. The Media page enables play/pause, previous, next, stop, seeking, shuffle, and repeat as each session exposes them. Drag the progress handle to seek.

In the dashboard's **Media** page, enter a preferred app and any apps to exclude, then click **Apply media settings**. Use names from the source picker or Windows app IDs. Enter multiple exclusions separated by commas. Changes apply to the running app.

## License

See [LICENSE](LICENSE) and [NOTICE](NOTICE) for licensing and attribution.
