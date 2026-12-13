# MARS

<img src="assets/icon/mars_256.png" alt="MARS app icon" width="128" height="128">

MARS is a native Windows desktop island that puts media, a quick overview, and everyday tools in a floating panel along the top edge of your display.

## Download

Get the [v0.1.0 release](https://github.com/ahmadhss9/Mars/releases/tag/v0.1.0) for x64 Windows. The installer adds a Start menu shortcut and offers optional startup at sign-in. The portable `mars.exe` runs directly. This release was tested on Windows 11.

## What you can do

- Click the island to open it. Click outside or press Escape to close it. Enable **Expand on hover** if you prefer hover.
- Pick a display from the tray and place the island at the top left, center, or right. Adjust its collapsed size, margin, always-on-top behavior, and fullscreen visibility in Settings.
- Choose a solid, translucent, or glass appearance. Customize opacity, accent color, glow, and motion. Glass can use an acrylic backdrop on supported Windows versions.
- Use the island's media controls, file shelf, calendar, to-do list, and focus timer. Enable or disable individual pages in Settings.
- Right-click the MARS tray icon to manage startup, monitor selection, appearance, and exit.

## Run from source

On x64 Windows with stable Rust and the Visual Studio C++ build tools installed, run the following commands.

```powershell
cargo build --release --locked
cargo test --locked
.\target\release\mars.exe
```

MARS stores settings in `%APPDATA%\MARS` and machine-local data in `%LOCALAPPDATA%\MARS`.

## Smart Media in the current source build

Open **Media** from the island and click **Auto** to choose a playback session. Select **Automatic** to follow Windows again. If the selected session closes, MARS returns to automatic selection. The Media page enables play/pause, previous, next, stop, seeking, shuffle, and repeat as each session exposes them. Drag the progress handle to seek.

To customize automatic selection, add these optional keys to `%APPDATA%\MARS\settings.txt` and restart MARS. Use the app names shown in the source picker or Windows application IDs. Entries are case-insensitive.

```ini
media_preferred_app=Spotify
media_excluded_apps=VLC media player,Microsoft Edge
```

## License

See [LICENSE](LICENSE) and [NOTICE](NOTICE) for licensing and attribution.
