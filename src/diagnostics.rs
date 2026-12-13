use std::fs::{self, OpenOptions};
use std::io::Write;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use ada_core::store;
use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

pub const LOG_FILE: &str = "mars.log";

#[derive(Default)]
pub struct Monitor {
    previous: Option<(Instant, u64)>,
}

pub struct Sample {
    pub working_mib: Option<f64>,
    pub peak_mib: Option<f64>,
    pub cpu_percent: Option<f64>,
}

impl Monitor {
    pub fn sample(&mut self) -> Sample {
        let mut memory = PROCESS_MEMORY_COUNTERS { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
        let mut creation = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        let (memory_ok, times_ok) = unsafe {
            let process = GetCurrentProcess();
            (K32GetProcessMemoryInfo(process, &mut memory, std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32).as_bool(),
                GetProcessTimes(process, &mut creation, &mut exit, &mut kernel, &mut user).is_ok())
        };
        let cpu_percent = if times_ok {
            let ticks = |time: FILETIME| (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
            let now = Instant::now();
            let used = ticks(kernel) + ticks(user);
            self.previous.replace((now, used)).and_then(|(when, before)| {
                let elapsed = now.duration_since(when).as_secs_f64();
                (elapsed > 0.0).then(|| used.saturating_sub(before) as f64 / 100_000.0 / elapsed)
            })
        } else { None };
        let mib = |bytes| bytes as f64 / (1024.0 * 1024.0);
        Sample {
            working_mib: memory_ok.then(|| mib(memory.WorkingSetSize)),
            peak_mib: memory_ok.then(|| mib(memory.PeakWorkingSetSize)),
            cpu_percent,
        }
    }
}

pub fn log(event: &str) {
    if !crate::settings::Settings::load().logging { return; }
    let path = store::local_dir().join(LOG_FILE);
    let rotate = fs::metadata(&path).is_ok_and(|info| info.len() >= 256 * 1024);
    let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_secs());
    if let Ok(mut file) = OpenOptions::new().write(true).create(true).append(!rotate).truncate(rotate).open(path) {
        let _ = writeln!(file, "{timestamp} {event}");
    }
}
