use rusqlite::Connection;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use super::logger::{log_error, log_info, log_warn};

pub struct BackupManager;

impl BackupManager {
    fn is_db_healthy_and_checkpoint(path: &Path, checkpoint: bool) -> bool {
        if !path.exists() {
            return false;
        }
        match Connection::open(path) {
            Ok(conn) => {
                let check_res: Result<String, _> =
                    conn.query_row("PRAGMA integrity_check;", [], |row| row.get(0));
                let healthy = matches!(check_res, Ok(ref s) if s == "ok");
                if healthy && checkpoint {
                    let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
                }
                healthy
            }
            Err(_) => false,
        }
    }

    fn rotate_backup(db_path: &Path) -> Result<PathBuf, String> {
        let bak_path = PathBuf::from(format!("{}.bak", db_path.display()));
        let prev_bak_path = PathBuf::from(format!("{}.bak.1", db_path.display()));
        if bak_path.exists() {
            let _ = fs::copy(&bak_path, &prev_bak_path);
        }
        fs::copy(db_path, &bak_path).map_err(|e| format!("生成数据库 .bak 备份失败: {e:?}"))?;
        Ok(bak_path)
    }

    pub fn verify_and_auto_heal<P: AsRef<Path>>(db_path: P) -> Result<(), String> {
        let db_path = db_path.as_ref();
        let bak_path = PathBuf::from(format!("{}.bak", db_path.display()));
        let prev_bak_path = PathBuf::from(format!("{}.bak.1", db_path.display()));

        if !db_path.exists() {
            return Ok(());
        }

        if Self::is_db_healthy_and_checkpoint(db_path, true) {
            if let Err(e) = Self::rotate_backup(db_path) {
                log_warn(&format!("自动生成数据库滚动备份失败: {e}"));
            } else {
                log_info("SQLite 数据库完整性检查通过，已滚动更新 .bak/.bak.1 备份");
            }
            Ok(())
        } else {
            log_error("检测到 SQLite 数据库损坏，启动 .bak/.bak.1 双代自愈恢复流程...");
            // 先清理残留的损坏/错位 -wal 与 -shm 临时日志，杜绝新恢复的数据库打开瞬间被旧 WAL 二次污染
            let wal_path = PathBuf::from(format!("{}-wal", db_path.display()));
            let shm_path = PathBuf::from(format!("{}-shm", db_path.display()));
            let _ = fs::remove_file(&wal_path);
            let _ = fs::remove_file(&shm_path);

            for (label, candidate) in [(".bak", &bak_path), (".bak.1", &prev_bak_path)] {
                if Self::is_db_healthy_and_checkpoint(candidate, false) {
                    fs::copy(candidate, db_path)
                        .map_err(|e| format!("从 {label} 自愈恢复数据库失败: {e:?}"))?;
                    log_info(&format!("成功从 {label} 备份恢复数据库"));
                    return Ok(());
                }
            }

            log_warn("未发现可用的健康备份，隔离损坏文件并重建数据库");
            let ts = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let corrupted_path = format!("{}.corrupted.{ts}", db_path.display());
            let _ = fs::rename(db_path, corrupted_path);
            Ok(())
        }
    }

    pub fn manual_backup_now<P: AsRef<Path>>(db_path: P) -> Result<String, String> {
        let db_path = db_path.as_ref();
        if !db_path.exists() {
            return Err("数据库文件尚未生成".to_string());
        }
        let bak_path = Self::rotate_backup(db_path)?;
        log_info(&format!("已完成手动数据库双代备份: {}", bak_path.display()));
        Ok(bak_path.display().to_string())
    }
}
