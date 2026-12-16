mod auth;
mod discover;
mod media;
mod playlist;

use serde_json::Value;

use super::client::KugouClient;

impl KugouClient {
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
