mod auth;
mod discover;
mod media;
mod playlist;

use serde_json::Value;

use super::client::KugouClient;

/// 计算当前东八区日期字符串 `YYYY-MM-DD`（对齐 `youth_day_vip.js` 的 `receive_day` 参数）
pub fn current_cn_date_string() -> String {
    let secs_cn = KugouClient::unix_secs() + 8 * 3600;
    let z = (secs_cn / 86_400) as i64 + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02}")
}

impl KugouClient {
    /// 统一校验酷狗业务响应（status==0 或非零 error_code/errcode 一律返回明确业务错误，杜绝假成功）
    pub(super) fn ensure_kugou_ok(res: Value, action: &str) -> Result<Value, String> {
        let status = res.get("status").and_then(|v| v.as_i64());
        let err_code = res
            .get("error_code")
            .or_else(|| res.get("errcode"))
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        if status == Some(0) || (err_code != 0 && err_code != 200) {
            let reason = res
                .get("error")
                .or_else(|| res.get("errmsg"))
                .or_else(|| res.get("msg"))
                .or_else(|| res.get("message"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("{action}失败 (错误码: {err_code})"));
            return Err(reason);
        }
        Ok(res)
    }
}
