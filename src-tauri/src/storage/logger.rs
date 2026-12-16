use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_LOG_FILE_BYTES: u64 = 5 * 1024 * 1024;

struct LoggerFileState {
    file: Option<File>,
    current_bytes: u64,
}

struct RollingFileLogger {
    log_dir: PathBuf,
    current_path: PathBuf,
    backup_path: PathBuf,
    debug_enabled: bool,
    state: Mutex<LoggerFileState>,
}

static GLOBAL_LOGGER: OnceLock<RollingFileLogger> = OnceLock::new();

fn cn_civil_datetime_parts() -> (i64, u64, u64, u64, u64, u64) {
    let secs_cn = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
        + 8 * 3600;
    let days = (secs_cn / 86_400) as i64;
    let rem = secs_cn % 86_400;
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let sec = rem % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m, d, hour, min, sec)
}

pub fn current_cn_date_string() -> String {
    let (year, m, d, _, _, _) = cn_civil_datetime_parts();
    format!("{year:04}-{m:02}-{d:02}")
}

fn format_cn_timestamp() -> String {
    let (year, m, d, hour, min, sec) = cn_civil_datetime_parts();
    format!("{year:04}-{m:02}-{d:02} {hour:02}:{min:02}:{sec:02}")
}

impl RollingFileLogger {
    fn new(app_data_dir: PathBuf) -> Result<Self, String> {
        let log_dir = app_data_dir.join("logs");
        fs::create_dir_all(&log_dir).map_err(|e| format!("创建日志目录失败: {e}"))?;
        let current_path = log_dir.join("kuyin.log");
        let backup_path = log_dir.join("kuyin.1.log");

        if let Ok(entries) = fs::read_dir(&log_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p != current_path && p != backup_path {
                    let _ = fs::remove_file(p);
                }
            }
        }

        let current_bytes = fs::metadata(&current_path).map(|m| m.len()).unwrap_or(0);
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&current_path)
            .ok();
        let debug_enabled = std::env::var("KUYIN_LOG_DEBUG")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);

        Ok(Self {
            log_dir,
            current_path,
            backup_path,
            debug_enabled,
            state: Mutex::new(LoggerFileState {
                file,
                current_bytes,
            }),
        })
    }

    fn write_entry(&self, level: &str, message: &str) {
        let Ok(mut st) = self.state.lock() else {
            return;
        };

        if st.current_bytes >= MAX_LOG_FILE_BYTES {
            st.file = None;
            let _ = fs::remove_file(&self.backup_path);
            let _ = fs::rename(&self.current_path, &self.backup_path);
            st.current_bytes = 0;
        }

        if st.file.is_none() {
            st.file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.current_path)
                .ok();
            st.current_bytes = fs::metadata(&self.current_path).map(|m| m.len()).unwrap_or(0);
        }

        let ts = format_cn_timestamp();
        let line = format!("[{ts}] [{level}] {message}\n");
        if let Some(ref mut f) = st.file {
            if f.write_all(line.as_bytes()).is_ok() {
                st.current_bytes = st.current_bytes.saturating_add(line.len() as u64);
            }
        }
    }
}

pub fn init_logger(app_data_dir: PathBuf) -> Result<PathBuf, String> {
    let logger = RollingFileLogger::new(app_data_dir)?;
    let dir = logger.log_dir.clone();
    let _ = GLOBAL_LOGGER.set(logger);
    log_info("酷音 KuYin 滚动日志系统已启动（单文件上限 5MB，最多保留 2 个文件）");
    Ok(dir)
}

pub fn log_debug(msg: &str) {
    if let Some(logger) = GLOBAL_LOGGER.get() {
        if logger.debug_enabled {
            logger.write_entry("DEBUG", msg);
        }
    }
}

pub fn log_info(msg: &str) {
    if let Some(logger) = GLOBAL_LOGGER.get() {
        logger.write_entry("INFO", msg);
    }
}

pub fn log_warn(msg: &str) {
    if let Some(logger) = GLOBAL_LOGGER.get() {
        logger.write_entry("WARN", msg);
    }
}

pub fn log_error(msg: &str) {
    if let Some(logger) = GLOBAL_LOGGER.get() {
        logger.write_entry("ERROR", msg);
    }
}

pub fn get_log_dir() -> Option<&'static Path> {
    GLOBAL_LOGGER.get().map(|l| l.log_dir.as_path())
}
