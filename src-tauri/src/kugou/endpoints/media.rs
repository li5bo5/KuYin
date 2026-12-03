use reqwest::Method;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use super::super::client::{EncryptType, KugouClient, RequestBody, RequestOptions};
use super::super::config::{LITE_APPID, LITE_CLIENTVER};
use super::super::crypto::{decode_krc_lyrics, sign_params_key};

impl KugouClient {
    /// 10. 播放前用户校验 (`/v1/user_verify`)
    pub async fn ensure_user_verify_auth(&self, cancel_token: Option<CancellationToken>) -> String {
        let existing = self.get_verify_auth().await;
        if !existing.is_empty() {
            return existing;
        }

        let mut opts = RequestOptions::new(
            Method::GET,
            "https://gateway.kugou.com",
            "/v1/user_verify",
        );
        opts.params
            .insert("module_id".to_string(), "51".to_string());
        opts.headers
            .push(("x-router", "trackercdngz.kugou.com".to_string()));
        opts.cancel_token = cancel_token;

        if let Ok(res) = self.request_json(opts).await {
            if let Some(auth) = res
                .get("data")
                .and_then(|d| d.get("auth"))
                .and_then(|v| v.as_str())
            {
                if !auth.is_empty() {
                    self.set_verify_auth(auth).await;
                    return auth.to_string();
                }
            }
        }
        String::new()
    }

    /// 11. 查询单曲各音质独立音源 `hash`（对齐 `/v2/get_res_privilege/lite`）
    ///     提取标准容器：level=2 -> 128K MP3、level=4 -> 320K MP3、level=5 -> FLAC（排除 OGG 容器）
    pub async fn get_privilege_hash_map(
        &self,
        hash: &str,
        album_id: Option<&str>,
        cancel_token: Option<CancellationToken>,
    ) -> std::collections::HashMap<String, String> {
        let mut map = std::collections::HashMap::new();
        let clean_hash = hash.trim().to_lowercase();
        if clean_hash.is_empty() {
            return map;
        }
        let alb_id_num = album_id
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(0);

        let mut opts = RequestOptions::new(
            Method::POST,
            "https://gateway.kugou.com",
            "/v2/get_res_privilege/lite",
        );
        opts.headers
            .push(("x-router", "media.store.kugou.com".to_string()));
        opts.cancel_token = cancel_token;
        opts.body = RequestBody::Json(json!({
            "appid": LITE_APPID,
            "area_code": 1,
            "behavior": "play",
            "clientver": LITE_CLIENTVER,
            "need_hash_offset": 1,
            "relate": 1,
            "support_verify": 1,
            "resource": [{
                "type": "audio",
                "page_id": 0,
                "hash": clean_hash,
                "album_id": alb_id_num
            }],
            "qualities": ["128", "320", "flac", "high"]
        }));

        if let Ok(res) = self.request_json(opts).await {
            if let Some(first) = res
                .get("data")
                .and_then(|d| d.as_array())
                .and_then(|arr| arr.first())
            {
                if let Some(goods) = first.get("relate_goods").and_then(|g| g.as_array()) {
                    for (q_key, target_level) in [("128", 2i64), ("320", 4i64), ("flac", 5i64)] {
                        let matched = goods
                            .iter()
                            .find(|item| {
                                item.get("level").and_then(|v| v.as_i64()) == Some(target_level)
                            })
                            .or_else(|| {
                                goods.iter().find(|item| {
                                    let q_match = item.get("quality").and_then(|v| v.as_str())
                                        == Some(q_key);
                                    let lvl = item.get("level").and_then(|v| v.as_i64()).unwrap_or(0);
                                    let ext = item
                                        .get("info")
                                        .and_then(|i| i.get("extname"))
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("");
                                    q_match && lvl != 1 && !ext.eq_ignore_ascii_case("ogg")
                                })
                            });

                        if let Some(item) = matched {
                            if let Some(h) = item.get("hash").and_then(|v| v.as_str()) {
                                let h_clean = h.trim().to_lowercase();
                                if !h_clean.is_empty() {
                                    map.insert(q_key.to_string(), h_clean);
                                }
                            }
                        }
                    }
                }
            }
        }
        map
    }

    /// 获取指定单一品质（`"128"` / `"320"` / `"flac"`）的原生硬解兼容播放直链
    /// （彻底剔除 `need_ogg=1`，双通道互补：概念版授权 `/tracker/v5/url` + 标准 `/v5/url`）
    pub async fn get_song_urls_for_quality(
        &self,
        target_hash: &str,
        album_id: Option<&str>,
        album_audio_id: Option<i64>,
        quality: &str,
        cancel_token: Option<CancellationToken>,
    ) -> Result<Vec<String>, String> {
        let clean_hash = target_hash.trim().to_lowercase();
        if clean_hash.is_empty() {
            return Err("歌曲 hash 为空".to_string());
        }

        if let Some(ref ct) = cancel_token {
            if ct.is_cancelled() {
                return Err("切歌换链已被取消".to_string());
            }
        }

        let verify_auth = self.ensure_user_verify_auth(cancel_token.clone()).await;
        let audio_id = album_audio_id.unwrap_or(0);
        let alb_id_num = album_id
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(0);

        // 通道 1：概念版单曲授权 + `/tracker/v5/url`（不传 need_ogg，确保返回标准 MP3/FLAC 且兼容概念版 VIP）
        let mut auth_opts = RequestOptions::new(
            Method::GET,
            "https://gateway.kugou.com",
            "/v1/authorization",
        );
        auth_opts
            .params
            .insert("authorization".to_string(), verify_auth);
        auth_opts
            .params
            .insert("module_id".to_string(), "51".to_string());
        auth_opts
            .params
            .insert("album_audio_id".to_string(), audio_id.to_string());
        auth_opts
            .params
            .insert("clientver".to_string(), "11561".to_string());
        auth_opts
            .params
            .insert("hash".to_string(), clean_hash.clone());
        auth_opts
            .headers
            .push(("x-router", "trackercdngz.kugou.com".to_string()));
        auth_opts.cancel_token = cancel_token.clone();

        let (song_auth_str, open_time) = match self.request_json(auth_opts).await {
            Ok(val) => {
                let a = val
                    .get("data")
                    .and_then(|d| d.get("auth"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let ot = val
                    .get("data")
                    .and_then(|d| d.get("open_time"))
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0);
                (a, ot)
            }
            Err(_) => (String::new(), 0),
        };

        let mut tracker = RequestOptions::new(
            Method::GET,
            "https://gateway.kugou.com",
            "/tracker/v5/url",
        );
        tracker.encrypt_key = true;
        tracker.cancel_token = cancel_token.clone();
        tracker
            .params
            .insert("album_id".to_string(), alb_id_num.to_string());
        tracker
            .params
            .insert("area_code".to_string(), "1".to_string());
        tracker.params.insert("module".to_string(), String::new());
        tracker
            .params
            .insert("hash".to_string(), clean_hash.clone());
        tracker
            .params
            .insert("need_m".to_string(), "0".to_string());
        tracker
            .params
            .insert("ssa_flag".to_string(), "is_fromtrack".to_string());
        tracker
            .params
            .insert("version".to_string(), "11430".to_string());
        tracker
            .params
            .insert("open_time".to_string(), open_time.to_string());
        tracker.params.insert("ptype".to_string(), "0".to_string());
        tracker
            .params
            .insert("page_id".to_string(), "967177915".to_string());
        tracker
            .params
            .insert("auth".to_string(), song_auth_str);
        tracker.params.insert("mtype".to_string(), "0".to_string());
        tracker
            .params
            .insert("quality".to_string(), quality.to_string());
        tracker
            .params
            .insert("album_audio_id".to_string(), audio_id.to_string());
        tracker
            .params
            .insert("behavior".to_string(), "play".to_string());
        tracker.params.insert("pid".to_string(), "411".to_string());
        tracker
            .params
            .insert("module_id".to_string(), "51".to_string());
        tracker.params.insert("cmd".to_string(), "26".to_string());
        tracker.params.insert(
            "ppage_id".to_string(),
            "356753938,823673182,967485191".to_string(),
        );
        tracker
            .params
            .insert("clientver".to_string(), "11561".to_string());
        tracker
            .params
            .insert("pidversion".to_string(), "3001".to_string());
        tracker
            .params
            .insert("cdnBackup".to_string(), "1".to_string());

        if let Ok(res) = self.request_json(tracker).await {
            let urls = Self::extract_tracker_urls(&res);
            if !urls.is_empty() {
                return Ok(urls);
            }
        }

        if let Some(ref ct) = cancel_token {
            if ct.is_cancelled() {
                return Err("切歌换链已被取消".to_string());
            }
        }

        // 通道 2：标准 `/v5/url`（x-router: trackercdn.kugou.com，对齐上游 song_url.js）
        let mut cdn_opts =
            RequestOptions::new(Method::GET, "https://gateway.kugou.com", "/v5/url");
        cdn_opts.encrypt_key = true;
        cdn_opts.cancel_token = cancel_token;
        cdn_opts
            .headers
            .push(("x-router", "trackercdn.kugou.com".to_string()));
        cdn_opts
            .params
            .insert("album_id".to_string(), alb_id_num.to_string());
        cdn_opts
            .params
            .insert("area_code".to_string(), "1".to_string());
        cdn_opts
            .params
            .insert("hash".to_string(), clean_hash);
        cdn_opts
            .params
            .insert("ssa_flag".to_string(), "is_fromtrack".to_string());
        cdn_opts
            .params
            .insert("version".to_string(), "11430".to_string());
        cdn_opts
            .params
            .insert("page_id".to_string(), "967177915".to_string());
        cdn_opts
            .params
            .insert("quality".to_string(), quality.to_string());
        cdn_opts
            .params
            .insert("album_audio_id".to_string(), audio_id.to_string());
        cdn_opts
            .params
            .insert("behavior".to_string(), "play".to_string());
        cdn_opts.params.insert("pid".to_string(), "411".to_string());
        cdn_opts.params.insert("cmd".to_string(), "26".to_string());
        cdn_opts
            .params
            .insert("pidversion".to_string(), "3001".to_string());
        cdn_opts
            .params
            .insert("IsFreePart".to_string(), "0".to_string());
        cdn_opts.params.insert(
            "ppage_id".to_string(),
            "356753938,823673182,967485191".to_string(),
        );
        cdn_opts
            .params
            .insert("cdnBackup".to_string(), "1".to_string());
        cdn_opts.params.insert("module".to_string(), String::new());
        cdn_opts
            .params
            .insert("clientver".to_string(), "11430".to_string());

        if let Ok(res) = self.request_json(cdn_opts).await {
            let urls = Self::extract_tracker_urls(&res);
            if !urls.is_empty() {
                return Ok(urls);
            }
        }

        Err(format!("音质 {quality} 暂无可用音源直链"))
    }

    fn is_supported_stream_url(url: &str) -> bool {
        if !url.starts_with("http") {
            return false;
        }
        let path_part = url.split('?').next().unwrap_or(url).to_ascii_lowercase();
        // 排除 Windows 原生 MediaPlayer 默认不支持的 .ogg 容器以及酷狗加密试听壳 .mp4
        !path_part.ends_with(".ogg") && !path_part.ends_with(".mp4")
    }

    fn extract_tracker_urls(res: &Value) -> Vec<String> {
        let mut urls = Vec::new();
        let target = res.get("data").unwrap_or(res);

        let ext_name = target
            .get("extName")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if ext_name == "ogg" || ext_name == "mp4" {
            return urls;
        }

        if let Some(arr) = target.get("url").and_then(|u| u.as_array()) {
            for item in arr {
                if let Some(s) = item.as_str() {
                    if Self::is_supported_stream_url(s) {
                        urls.push(s.to_string());
                    }
                }
            }
        } else if let Some(s) = target.get("url").and_then(|u| u.as_str()) {
            if Self::is_supported_stream_url(s) {
                urls.push(s.to_string());
            }
        }

        if let Some(arr) = target
            .get("backupUrl")
            .or_else(|| target.get("backup_url"))
            .and_then(|u| u.as_array())
        {
            for item in arr {
                if let Some(s) = item.as_str() {
                    if Self::is_supported_stream_url(s) && !urls.contains(&s.to_string()) {
                        urls.push(s.to_string());
                    }
                }
            }
        }

        urls
    }

    async fn search_lyric_candidates(
        &self,
        hash: &str,
        duration_ms: u64,
        keyword: &str,
        album_audio_id: i64,
        man: &str,
    ) -> Vec<Value> {
        let mut search_opts =
            RequestOptions::new(Method::GET, "https://lyrics.kugou.com", "/v1/search");
        search_opts.clear_default_params = true;
        search_opts.encrypt_type = EncryptType::Android;
        search_opts.use_cache = true;
        search_opts
            .params
            .insert("album_audio_id".to_string(), album_audio_id.to_string());
        search_opts
            .params
            .insert("appid".to_string(), LITE_APPID.to_string());
        search_opts
            .params
            .insert("clientver".to_string(), LITE_CLIENTVER.to_string());
        search_opts
            .params
            .insert("duration".to_string(), duration_ms.to_string());
        search_opts
            .params
            .insert("hash".to_string(), hash.to_string());
        search_opts
            .params
            .insert("keyword".to_string(), keyword.to_string());
        search_opts
            .params
            .insert("lrctxt".to_string(), "1".to_string());
        search_opts
            .params
            .insert("man".to_string(), man.to_string());

        let Ok(search_res) = self.request_json(search_opts).await else {
            return Vec::new();
        };

        search_res
            .get("candidates")
            .or_else(|| search_res.get("info"))
            .and_then(|c| c.as_array())
            .cloned()
            .unwrap_or_default()
    }

    /// 12. 歌词检索与 KRC/LRC 解密转换（双阶段检索：先 hash 精准匹配，无候选时自动以 keyword + man=yes 模糊回退）
    pub async fn get_song_lyric(
        &self,
        hash: &str,
        duration_ms: u64,
        keyword: Option<&str>,
        album_audio_id: Option<i64>,
    ) -> Result<String, String> {
        use base64::prelude::*;

        let clean_hash = hash.trim().to_lowercase();
        let kw = keyword.unwrap_or("").trim().to_string();
        let audio_id = album_audio_id.unwrap_or(0);

        // 第一阶段：使用 hash + album_audio_id 精准检索（keyword 置空避免干扰 hash 索引）
        let mut candidates = if !clean_hash.is_empty() {
            self.search_lyric_candidates(&clean_hash, duration_ms, "", audio_id, "no")
                .await
        } else {
            Vec::new()
        };

        // 第二阶段：若精准 hash 未命中且有歌名关键词，使用 keyword + man=yes 二次回退检索
        if candidates.is_empty() && !kw.is_empty() {
            candidates = self
                .search_lyric_candidates("", duration_ms, &kw, 0, "yes")
                .await;
        }

        if candidates.is_empty() {
            return Err("未找到匹配的歌词候选".to_string());
        }

        for cand in candidates.iter().take(3) {
            let id = cand
                .get("id")
                .map(|v| match v {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                })
                .unwrap_or_default();
            let accesskey = cand
                .get("accesskey")
                .and_then(|v| v.as_str())
                .unwrap_or("");

            if id.is_empty() || accesskey.is_empty() {
                continue;
            }

            for fmt in ["krc", "lrc"] {
                let mut dl_opts =
                    RequestOptions::new(Method::GET, "https://lyrics.kugou.com", "/download");
                dl_opts.clear_default_params = true;
                dl_opts.use_cache = true;
                dl_opts.params.insert("ver".to_string(), "1".to_string());
                dl_opts
                    .params
                    .insert("client".to_string(), "android".to_string());
                dl_opts.params.insert("id".to_string(), id.clone());
                dl_opts
                    .params
                    .insert("accesskey".to_string(), accesskey.to_string());
                dl_opts.params.insert("fmt".to_string(), fmt.to_string());
                dl_opts
                    .params
                    .insert("charset".to_string(), "utf8".to_string());

                if let Ok(dl_res) = self.request_json(dl_opts).await {
                    let content_type = dl_res
                        .get("contenttype")
                        .and_then(|v| v.as_i64())
                        .unwrap_or(0);
                    if let Some(content) = dl_res.get("content").and_then(|v| v.as_str()) {
                        let trimmed_content = content.trim();
                        if trimmed_content.is_empty() {
                            continue;
                        }
                        if fmt == "lrc" || content_type != 0 {
                            if let Ok(bytes) = BASE64_STANDARD.decode(trimmed_content) {
                                let text = String::from_utf8_lossy(&bytes).to_string();
                                if text.contains('[') {
                                    return Ok(text);
                                }
                            }
                        } else if let Ok(decoded) = decode_krc_lyrics(trimmed_content) {
                            if decoded.contains('[') {
                                return Ok(decoded);
                            }
                        }
                    }
                }
            }
        }

        Err("歌词内容为空".to_string())
    }


    /// 听歌历史云端上报 (`/playhistory/v1/upload_songs`)
    pub async fn upload_play_history(&self, mxid: i64) -> Result<Value, String> {
        let (token, userid, _) = self.get_auth_pair().await;
        let uid_num = userid.parse::<u64>().unwrap_or(0);
        if token.is_empty() || uid_num == 0 || mxid <= 0 {
            return Ok(json!({ "skipped": true }));
        }
        let now_sec = Self::unix_secs();
        let mut opts = RequestOptions::new(
            Method::POST,
            "https://gateway.kugou.com",
            "/playhistory/v1/upload_songs",
        );
        opts.params.insert("plat".to_string(), "3".to_string());
        opts.body = RequestBody::Json(json!({
            "songs": [{ "mxid": mxid, "op": 1, "ot": now_sec, "pc": 1 }],
            "token": token,
            "userid": uid_num
        }));
        self.request_json(opts).await
    }

    /// 歌曲元数据与 `{size}` 缩放封面兜底查询 (`/v1/audio/audio`)
    pub async fn get_audio_metadata(&self, hash: &str) -> Result<Option<String>, String> {
        let clean_hash = hash.trim().to_lowercase();
        if clean_hash.is_empty() {
            return Ok(None);
        }
        let (token, userid, _) = self.get_auth_pair().await;
        let uid_num = userid.parse::<u64>().unwrap_or(0);
        let dfid = self.get_dfid().await;
        let now_ms = Self::unix_millis();

        let mut body = json!({
            "appid": LITE_APPID,
            "clienttime": now_ms,
            "clientver": LITE_CLIENTVER,
            "data": [{ "hash": clean_hash, "audio_id": 0 }],
            "dfid": dfid,
            "key": sign_params_key(&now_ms.to_string()),
            "mid": self.mid()
        });
        if let Some(map) = body.as_object_mut() {
            if !token.is_empty() {
                map.insert("token".to_string(), json!(token));
            }
            if uid_num > 0 {
                map.insert("userid".to_string(), json!(uid_num));
            }
        }

        let mut opts = RequestOptions::new(
            Method::POST,
            "https://gateway.kugou.com",
            "/v1/audio/audio",
        );
        opts.use_cache = true;
        opts.cache_key_override = Some(format!("audio_meta:{clean_hash}"));
        opts.headers
            .push(("x-router", "kmr.service.kugou.com".to_string()));
        opts.body = RequestBody::Json(body);

        let res = self.request_json(opts).await?;
        let cover = res
            .get("data")
            .and_then(|d| d.as_array())
            .and_then(|arr| arr.first())
            .and_then(|first| {
                if let Some(sub) = first.as_array() {
                    sub.first()
                } else {
                    Some(first)
                }
            })
            .and_then(|item| {
                item.get("trans_param")
                    .and_then(|tp| tp.get("union_cover"))
                    .or_else(|| item.get("album_img"))
                    .or_else(|| item.get("sizable_cover"))
                    .and_then(|v| v.as_str())
            })
            .filter(|s| !s.is_empty())
            .map(|s| s.replace("{size}", "100").replace("http://", "https://"));

        Ok(cover)
    }
}
