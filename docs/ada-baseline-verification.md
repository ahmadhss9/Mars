# Ada Notch baseline verification

Verified the unmodified upstream Ada 0.2.0 checkout at `12e4819fec541c10c86103fff6c9e8aefe0d22a9` on Windows 11 x64, build `26300.10251`, with Rust and Cargo `1.100.1` targeting `x86_64-pc-windows-msvc`. [Pinned Ada source](https://github.com/Yemresalcan/ada-notch/tree/12e4819fec541c10c86103fff6c9e8aefe0d22a9)

| Check | Observed result |
| --- | --- |
| `cargo build --release --locked` | Passed. The upstream `target/release/ada.exe` was 812,032 bytes before any installer or packaging step. |
| `cargo test --locked --offline` | Passed all 52 tests across the application and `ada-core` after dependencies were cached. |
| Release launch | Windows reported a visible `AdaNotch` window owned by the process just launched. |
| Expand and collapse | Sending the same window message that a tray left-click delivers enlarged the Win32 window region. Sending it again brought the region back to the collapsed height. |
| Single instance | A second launch exited with code 0 while the original process stayed alive. |
| Close and exit | A posted `WM_CLOSE` removed the window, but the process was still present after the 8-second shutdown wait and held the single-instance mutex. The behavior repeated on a fresh launch. The test processes were terminated and the checkout's executable was verified to have no remaining processes. |

The launch checks used a separate temporary Ada profile with optional pages, the mascot and update checks disabled. They exercised the Win32 shell directly. Real playback, the Explorer tray icon and its Exit menu, startup on sign-in, installer behavior, mixed-DPI setups and Windows 10 still need desktop integration tests. The executable size above is a file measurement. Working set, CPU usage, startup time and installed size were outside this check.

Preserve the baseline when importing it. Queue a focused lifecycle fix and regression check early in MARS development. Both normal window teardown and the tray Exit path should release the graphics, window and worker resources and let a fresh process start immediately.
