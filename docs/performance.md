# MARS v0.2.0 performance

Measured with the x64 Release build on Windows 11 build 26300.10251 with 12 logical processors. Each profile used a fresh settings directory. The benchmark disabled the update check, mascot, and optional widgets. The media profile used a Windows media session test publisher.

| Profile | Launch to visible | Average working set | Peak sampled working set | Average private memory | CPU, one logical core |
| --- | ---: | ---: | ---: | ---: | ---: |
| Background, collapsed island, media disabled | 442 ms | 66.4 MiB | 73.1 MiB | 59.8 MiB | 3.84% |
| Dashboard and expanded island, media session playing | 448 ms | 91.3 MiB | 92.9 MiB | 65.3 MiB | 7.32% |

Startup was measured once per profile from process launch until the expected window or windows became visible, using 50 ms polling. Memory is based on 12 samples taken one second apart after a three-second warmup. CPU is the process CPU time divided by the elapsed sampling time, expressed as a percentage of one logical core.

The active profile met the 100 MB working-set target on this host. The idle profile exceeded the 60 MB working-set target and used 3.84% of one logical core. The local Release executable before icon stamping was 981,504 bytes.

A separate background test opened and fully closed the dashboard 20 times over 131 seconds. The same process kept the island visible and exited cleanly. Across samples at cycles 5, 10, 15, and 20, the working set ranged from 76.3 to 77.4 MiB. The handle count fell from 404 to 394 and the thread count fell from 12 to 7.

The GitHub release runner measured **5,618,404 bytes** in the clean installation directory and **5,622,874 bytes** after upgrading from v0.1.0. Both paths preserved user settings on uninstall. Windows 10 runtime compatibility remains unverified.
