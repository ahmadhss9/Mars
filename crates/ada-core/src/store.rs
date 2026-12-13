//! Plain-text persistence under %APPDATA%\<app> (settings and lists) and
//! %LOCALAPPDATA%\<app> (caches and the file shelf). `<app>` is "Ada" unless
//! the application calls [`init`].

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::OnceLock;

const DEFAULT_APP_NAME: &str = "Ada";
pub const SETTINGS_FILE: &str = "settings.txt";

static APP_NAME: OnceLock<&'static str> = OnceLock::new();

#[cfg(test)]
thread_local! {
    static TEST_DATA_DIR: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// Sets the application folder name used under %APPDATA% / %LOCALAPPDATA%.
/// Call once at startup, before any other `store` function; later calls are
/// ignored. Defaults to "Ada" when never called.
pub fn init(app_name: &'static str) {
    let _ = APP_NAME.set(app_name);
}

fn app_name() -> &'static str {
    APP_NAME.get().copied().unwrap_or(DEFAULT_APP_NAME)
}

fn dir_from_env(var: &str) -> PathBuf {
    let base = std::env::var_os(var).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    let dir = base.join(app_name());
    // One-time migration from Ada's old app name (only relevant to Ada itself).
    if !dir.exists() && app_name() == DEFAULT_APP_NAME {
        let old = base.join("YESDEV");
        if old.exists() {
            let _ = fs::rename(&old, &dir);
        }
    }
    let _ = fs::create_dir_all(&dir);
    dir
}

/// Roaming data: settings, todo list, calendar events.
pub fn data_dir() -> PathBuf {
    #[cfg(test)]
    if let Some(dir) = TEST_DATA_DIR.with(|dir| dir.borrow().clone()) {
        return dir;
    }
    dir_from_env("APPDATA")
}

/// Machine-local data: caches and the shelf folder.
pub fn local_dir() -> PathBuf {
    dir_from_env("LOCALAPPDATA")
}

pub fn read_text(name: &str) -> Option<String> {
    fs::read_to_string(data_dir().join(name)).ok()
}

/// Writes through a temporary file so a crash never leaves a half-written file.
pub fn write_text(name: &str, contents: &str) -> io::Result<()> {
    let path = data_dir().join(name);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, contents)?;
    if let Err(err) = fs::rename(&tmp, &path) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

/// Reads `key=value` lines; blank lines and lines starting with `#` are ignored.
pub fn read_kv(name: &str) -> BTreeMap<String, String> {
    try_read_kv(name).unwrap_or_default()
}

/// Reads `key=value` lines, treating only a missing file as empty.
pub fn try_read_kv(name: &str) -> io::Result<BTreeMap<String, String>> {
    let contents = match fs::read_to_string(data_dir().join(name)) {
        Ok(contents) => contents,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(err) => return Err(err),
    };
    Ok(contents.lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect())
}

/// Updates `key=value` lines only after a successful read or when the file is missing.
pub fn update_kv(name: &str, f: impl FnOnce(&mut BTreeMap<String, String>)) -> io::Result<()> {
    let mut map = try_read_kv(name)?;
    f(&mut map);
    write_kv(name, &map)
}

pub fn write_kv(name: &str, map: &BTreeMap<String, String>) -> io::Result<()> {
    let body: String = map.iter().map(|(k, v)| format!("{k}={v}\n")).collect();
    write_text(name, &body)
}

pub fn read_lines(name: &str) -> Vec<String> {
    read_text(name).unwrap_or_default().lines().map(str::to_string).collect()
}

pub fn write_lines(name: &str, lines: &[String]) -> io::Result<()> {
    let mut body = lines.join("\n");
    body.push('\n');
    write_text(name, &body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    const FILE: &str = "settings.txt";

    struct TestDataDir(PathBuf);

    impl TestDataDir {
        fn new(test: &str) -> Self {
            let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
            let dir = std::env::temp_dir().join(format!("ada-store-{}-{stamp}-{test}", std::process::id()));
            fs::create_dir(&dir).unwrap();
            TEST_DATA_DIR.with(|slot| *slot.borrow_mut() = Some(dir.clone()));
            Self(dir)
        }
    }

    impl Drop for TestDataDir {
        fn drop(&mut self) {
            TEST_DATA_DIR.with(|slot| *slot.borrow_mut() = None);
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn missing_file_is_empty() {
        let _dir = TestDataDir::new("missing");
        assert!(try_read_kv(FILE).unwrap().is_empty());
    }

    #[test]
    fn invalid_utf8_is_left_untouched() {
        let dir = TestDataDir::new("invalid");
        let path = dir.0.join(FILE);
        let contents = b"mascot=1\n\xff";
        fs::write(&path, contents).unwrap();

        assert_eq!(try_read_kv(FILE).unwrap_err().kind(), io::ErrorKind::InvalidData);
        let err = update_kv(FILE, |_| panic!("update ran after a failed read")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert_eq!(fs::read(path).unwrap(), contents);
    }

    #[test]
    fn update_keeps_other_keys() {
        let _dir = TestDataDir::new("update");
        write_text(FILE, "mascot=1\nminimal=0\n").unwrap();

        update_kv(FILE, |map| {
            map.insert("mascot".to_string(), "0".to_string());
        }).unwrap();

        let map = try_read_kv(FILE).unwrap();
        assert_eq!(map["mascot"], "0");
        assert_eq!(map["minimal"], "0");
    }
}
