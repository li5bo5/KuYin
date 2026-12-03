use reqwest::Method;
use serde_json::{json, Value};

use crate::storage::{log_info, log_warn};

use super::super::client::{EncryptType, KugouClient, RequestBody, RequestOptions};
use super::super::config::{
    random_alnum_lower, LITE_APPID, SERVER_DEV, SRCAPPID, WX_LITE_APPID, WX_LITE_SECRET,
};
use super::super::crypto::{
    aes256_cbc_encrypt_hex, crypto_aes_decrypt, crypto_aes_encrypt_auto, crypto_rsa_encrypt_lite,
    md5_hex, playlist_aes_decrypt_bytes, playlist_aes_encrypt, rsa_encrypt_pkcs1_v15_lite,
    sha1_hex, sign_params_key,
};
use super::current_cn_date_string;

const LITE_T1_KEY: &[u8] = b"5e4ef500e9597fe004bd09a46d8add98";
const LITE_T1_IV: &[u8] = b"04bd09a46d8add98";
const LITE_T2_KEY: &[u8] = b"fd14b35e3f81af3817a20ae7adae7020";
const LITE_T2_IV: &[u8] = b"17a20ae7adae7020";
const LITE_TOKEN_KEY: &[u8] = b"c24f74ca2820225badc01946dba4fdf7";
const LITE_TOKEN_IV: &[u8] = b"adc01946dba4fdf7";

impl KugouClient {
    /// 1. 注册虚拟设备获取持久化 24 位 `dfid`（升级至上游最新 `/risk/v3/r_register_dev`）
    pub async fn register_dev(&self) -> Result<String, String> {
        let (token, userid, _) = self.get_auth_pair().await;
        let uid_num = userid.parse::<u64>().unwrap_or(0);

        let device_map = json!({
            "availableRamSize": 4983533568u64,
            "availableRomSize": 48114719u64,
            "availableSDSize": 48114717u64,
            "basebandVer": "",
            "batteryLevel": 100,
            "batteryStatus": 3,
            "brand": "Redmi",
            "buildSerial": "unknown",
            "device": "marble",
            "imei": self.guid(),
            "imsi": "",
            "manufacturer": "Xiaomi",
            "uuid": self.guid(),
            "accelerometer": false,
            "accelerometerValue": "",
            "gravity": false,
            "gravityValue": "",
            "gyroscope": false,
            "gyroscopeValue": "",
            "light": false,
            "lightValue": "",
            "magnetic": false,
            "magneticValue": "",
            "orientation": false,
            "orientationValue": "",
            "pressure": false,
            "pressureValue": "",
            "step_counter": false,
            "step_counterValue": "",
            "temperature": false,
            "temperatureValue": ""
        });

        let (aes_b64, aes_key6) = playlist_aes_encrypt(&device_map.to_string())?;
        let p_plain = json!({
            "aes": aes_key6,
            "uid": uid_num,
            "token": token
        })
        .to_string();
        let p_hex = rsa_encrypt_pkcs1_v15_lite(&p_plain)?;

        let mut opts = RequestOptions::new(
            Method::POST,
            "https://userservice.kugou.com",
            "/risk/v3/r_register_dev",
        );
        opts.params.insert("part".to_string(), "1".to_string());
        opts.params.insert("platid".to_string(), "1".to_string());
        opts.params.insert("p".to_string(), p_hex);
        opts.body = RequestBody::RawText(aes_b64);

        let raw_resp = self.request_bytes(opts).await?;
        let decrypted_str = match playlist_aes_decrypt_bytes(&raw_resp, &aes_key6) {
            Ok(s) => s,
            Err(_) => String::from_utf8_lossy(&raw_resp).to_string(),
        };

        if let Ok(val) = serde_json::from_str::<Value>(&decrypted_str) {
            if let Some(dfid) = val
                .get("data")
                .and_then(|d| d.get("dfid"))
                .and_then(|v| v.as_str())
            {
                if !dfid.is_empty() {
                    self.update_dfid(dfid).await;
                    log_info(&format!("成功注册酷狗概念版设备指纹 dfid: {dfid}"));
                    return Ok(dfid.to_string());
                }
            }
        }

        Err("设备注册未返回有效 dfid".to_string())
    }

    /// 2. 扫码登录：获取二维码 key 与官方 `qrcode_img` Base64 图片 (`/v2/qrcode`)
    pub async fn get_qr_key(&self) -> Result<Value, String> {
        let mut opts = RequestOptions::new(Method::GET, "https://login-user.kugou.com", "/v2/qrcode");
        opts.encrypt_type = EncryptType::Web;
        opts.params.insert("appid".to_string(), "1001".to_string());
        opts.params.insert("type".to_string(), "1".to_string());
        opts.params.insert("plat".to_string(), "4".to_string());
        opts.params.insert(
            "qrcode_txt".to_string(),
            format!("https://h5.kugou.com/apps/loginQRCode/html/index.html?appid={LITE_APPID}&"),
        );
        opts.params
            .insert("srcappid".to_string(), SRCAPPID.to_string());

        let mut res = self.request_json(opts).await?;
        // 自动规范化 qrcode_img 为可直接绑定 <img> 的 data URI
        if let Some(data_obj) = res.get_mut("data").and_then(|d| d.as_object_mut()) {
            if let Some(img_str) = data_obj.get("qrcode_img").and_then(|v| v.as_str()) {
                if !img_str.is_empty() && !img_str.starts_with("data:image") {
                    let formatted = format!("data:image/png;base64,{img_str}");
                    data_obj.insert("qrcode_img".to_string(), Value::String(formatted));
                }
            }
        }
        Ok(res)
    }

    /// 3. 扫码登录：轮询扫码状态 (`/v2/get_userinfo_qrcode`)
    ///    status: 0=过期, 1=待扫码, 2=已扫码待确认, 4=授权成功（含 token 与 userid）
    pub async fn check_qr_status(&self, qrcode_key: &str) -> Result<Value, String> {
        let mut opts = RequestOptions::new(
            Method::GET,
            "https://login-user.kugou.com",
            "/v2/get_userinfo_qrcode",
        );
        opts.encrypt_type = EncryptType::Web;
        opts.params.insert("plat".to_string(), "4".to_string());
        opts.params
            .insert("appid".to_string(), LITE_APPID.to_string());
        opts.params
            .insert("srcappid".to_string(), SRCAPPID.to_string());
        opts.params
            .insert("qrcode".to_string(), qrcode_key.to_string());
        opts.params
            .insert("dev".to_string(), SERVER_DEV.to_string());

        self.request_json(opts).await
    }


    async fn fetch_wx_sdk_ticket(&self, force_refresh: bool) -> Result<String, String> {
        if !force_refresh {
            if let Some(cached) = self.get_cached_wx_ticket().await {
                return Ok(cached);
            }
        }

        let token_resp: Value = self
            .http_client()
            .get("https://api.weixin.qq.com/cgi-bin/token")
            .query(&[
                ("appid", WX_LITE_APPID),
                ("secret", WX_LITE_SECRET),
                ("grant_type", "client_credential"),
            ])
            .send()
            .await
            .map_err(|e| {
                log_warn(&format!("获取微信开放平台 token 网络失败: {e}"));
                "连接微信服务失败，请检查网络后重试".to_string()
            })?
            .json()
            .await
            .map_err(|e| {
                log_warn(&format!("解析微信开放平台 token 失败: {e}"));
                "微信登录服务响应异常，请稍后重试".to_string()
            })?;

        let access_token = token_resp
            .get("access_token")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                let code = token_resp
                    .get("errcode")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(-1);
                log_warn(&format!("微信 token 获取失败 (errcode={code})"));
                "获取微信登录凭证失败，请稍后重试或改用酷狗扫码".to_string()
            })?;

        let ticket_resp: Value = self
            .http_client()
            .get("https://api.weixin.qq.com/cgi-bin/ticket/getticket")
            .query(&[("access_token", access_token), ("type", "2")])
            .send()
            .await
            .map_err(|e| {
                log_warn(&format!("获取微信 sdk_ticket 网络失败: {e}"));
                "获取微信二维码票据失败，请检查网络".to_string()
            })?
            .json()
            .await
            .map_err(|e| {
                log_warn(&format!("解析微信 sdk_ticket 失败: {e}"));
                "微信二维码票据响应异常，请稍后重试".to_string()
            })?;

        let ticket = ticket_resp
            .get("ticket")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                let code = ticket_resp
                    .get("errcode")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(-1);
                log_warn(&format!("微信 sdk_ticket 获取失败 (errcode={code})"));
                "微信二维码生成受限，请稍后重试或改用酷狗扫码".to_string()
            })?
            .to_string();

        self.set_cached_wx_ticket(ticket.clone()).await;
        Ok(ticket)
    }

    /// 3b. 微信开放平台扫码登录：创建微信二维码 (`login_wx_create`，进程内 7000s 缓存票据)
    pub async fn create_wx_qr(&self) -> Result<Value, String> {
        let mut last_err = "生成微信登录二维码失败，请稍后重试".to_string();
        for attempt in 0..2 {
            let ticket = self.fetch_wx_sdk_ticket(attempt > 0).await?;
            let timestamp = Self::unix_millis().to_string();
            let noncestr = md5_hex(random_alnum_lower(16).as_bytes());
            let sig_plain = format!(
                "appid={WX_LITE_APPID}&noncestr={noncestr}&sdk_ticket={ticket}&timestamp={timestamp}"
            );
            let signature = sha1_hex(sig_plain.as_bytes());

            let mut connect_resp: Value = self
                .http_client()
                .get("https://open.weixin.qq.com/connect/sdk/qrconnect")
                .query(&[
                    ("appid", WX_LITE_APPID),
                    ("noncestr", noncestr.as_str()),
                    ("timestamp", timestamp.as_str()),
                    ("scope", "snsapi_userinfo"),
                    ("signature", signature.as_str()),
                ])
                .send()
                .await
                .map_err(|e| {
                    log_warn(&format!("请求微信登录二维码网络失败: {e}"));
                    "请求微信二维码失败，请检查网络".to_string()
                })?
                .json()
                .await
                .map_err(|e| {
                    log_warn(&format!("解析微信二维码响应失败: {e}"));
                    "微信二维码服务响应异常".to_string()
                })?;

            let errcode = connect_resp
                .get("errcode")
                .and_then(|v| v.as_i64())
                .unwrap_or(-1);
            if errcode != 0 {
                log_warn(&format!("微信 qrconnect 返回错误 (errcode={errcode})"));
                self.clear_cached_wx_ticket().await;
                last_err = format!("微信二维码生成失败 (错误码: {errcode})，请稍后重试");
                continue;
            }

            let b64 = connect_resp
                .get("qrcode")
                .and_then(|q| q.get("qrcodebase64"))
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            if !b64.is_empty() {
                let formatted = if b64.starts_with("data:image") {
                    b64
                } else {
                    format!("data:image/jpeg;base64,{b64}")
                };
                if let Some(obj) = connect_resp.as_object_mut() {
                    obj.insert("qrcode_img".to_string(), Value::String(formatted));
                }
            }

            return Ok(connect_resp);
        }

        Err(last_err)
    }

    /// 3c. 微信开放平台扫码登录：长轮询扫码状态 (`login_wx_check`)
    ///     wx_errcode: 408=等待扫码, 404=已扫码待确认, 405=已确认(含 wx_code), 402/403=过期或取消
    pub async fn check_wx_qr_status(&self, uuid: &str) -> Result<Value, String> {
        let now_ms = Self::unix_millis().to_string();
        let req = self
            .http_client()
            .get("https://long.open.weixin.qq.com/connect/l/qrconnect")
            .query(&[("f", "json"), ("uuid", uuid.trim()), ("_", now_ms.as_str())])
            .timeout(std::time::Duration::from_secs(28));

        match req.send().await {
            Ok(resp) => resp
                .json::<Value>()
                .await
                .map_err(|e| format!("解析微信扫码轮询响应失败: {e}")),
            Err(e) if e.is_timeout() => Ok(json!({ "wx_errcode": 408 })),
            Err(e) => Err(format!("轮询微信扫码状态失败: {e}")),
        }
    }

    /// 3d. 微信开放平台扫码登录：用 `wx_code` 换取酷狗概念版登录态 (`/v6/login_by_openplat`)
    pub async fn login_by_wx_code(&self, code: &str) -> Result<Value, String> {
        let wx_oauth: Value = self
            .http_client()
            .post("https://api.weixin.qq.com/sns/oauth2/access_token")
            .query(&[
                ("secret", WX_LITE_SECRET),
                ("appid", WX_LITE_APPID),
                ("code", code.trim()),
                ("grant_type", "authorization_code"),
            ])
            .send()
            .await
            .map_err(|e| format!("换取微信 OAuth token 失败: {e}"))?
            .json()
            .await
            .map_err(|e| format!("解析微信 OAuth token 失败: {e}"))?;

        let wx_access_token = wx_oauth
            .get("access_token")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                let code = wx_oauth
                    .get("errcode")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(-1);
                log_warn(&format!("微信 OAuth 获取 access_token 失败 (errcode={code})"));
                "微信授权已过期或校验失败，请刷新二维码重试".to_string()
            })?;
        let wx_openid = wx_oauth
            .get("openid")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "微信授权信息不完整，请刷新二维码重试".to_string())?;

        let now_ms = Self::unix_millis();
        let plain_payload = json!({
            "access_token": wx_access_token
        })
        .to_string();
        let (enc_params, temp_key) = crypto_aes_encrypt_auto(&plain_payload)?;
        let pk_plain = json!({
            "clienttime_ms": now_ms,
            "key": temp_key
        })
        .to_string();
        let pk = crypto_rsa_encrypt_lite(&pk_plain)?.to_uppercase();

        let t1_plain = format!("|{now_ms}");
        let t1 = aes256_cbc_encrypt_hex(t1_plain.as_bytes(), LITE_T1_KEY, LITE_T1_IV)?;
        let t2_plain = format!(
            "{}|0f607264fc6318a92b9e13c65db7cd3c|{}|{SERVER_DEV}|{now_ms}",
            self.guid(),
            self.mac()
        );
        let t2 = aes256_cbc_encrypt_hex(t2_plain.as_bytes(), LITE_T2_KEY, LITE_T2_IV)?;

        let mut opts = RequestOptions::new(
            Method::POST,
            "https://gateway.kugou.com",
            "/v6/login_by_openplat",
        );
        opts.headers
            .push(("x-router", "login.user.kugou.com".to_string()));
        opts.body = RequestBody::Json(json!({
            "dev": SERVER_DEV,
            "force_login": 1,
            "partnerid": 36,
            "clienttime_ms": now_ms,
            "t1": t1,
            "t2": t2,
            "t3": "MCwwLDAsMCwwLDAsMCwwLDA=",
            "openid": wx_openid,
            "params": enc_params,
            "pk": pk
        }));

        let mut res = self.request_json(opts).await?;
        Self::merge_decrypted_secu_params(&mut res, &temp_key);
        Ok(res)
    }

    /// 4. 发送手机短信验证码 (`/v7/send_mobile_code`，全链路 HTTPS 网关路由)
    pub async fn send_mobile_code(&self, mobile: &str) -> Result<Value, String> {
        let clean_mobile = mobile.trim();
        if clean_mobile.len() != 11 || !clean_mobile.bytes().all(|b| b.is_ascii_digit()) {
            return Err("请输入正确的 11 位手机号码".to_string());
        }
        let mut opts = RequestOptions::new(
            Method::POST,
            "https://gateway.kugou.com",
            "/v7/send_mobile_code",
        );
        opts.headers
            .push(("x-router", "login.user.kugou.com".to_string()));
        opts.body = RequestBody::Json(json!({
            "businessid": 5,
            "mobile": clean_mobile,
            "plat": 3
        }));
        self.request_json(opts).await
    }

    /// 5. 手机短信验证码登录 (`/v7/login_by_verifycode` + `secu_params` 解密)
    pub async fn login_by_mobile(&self, mobile: &str, code: &str) -> Result<Value, String> {
        let clean_mobile = mobile.trim();
        if clean_mobile.len() != 11 || !clean_mobile.bytes().all(|b| b.is_ascii_digit()) {
            return Err("请输入正确的 11 位手机号码".to_string());
        }
        let now_ms = Self::unix_millis();
        let dfid = self.get_dfid().await;

        let plain_payload = json!({
            "mobile": clean_mobile,
            "code": code.trim()
        })
        .to_string();
        let (enc_params, temp_key) = crypto_aes_encrypt_auto(&plain_payload)?;

        let masked_mobile = format!("{}*****{}", &clean_mobile[0..2], &clean_mobile[10..11]);

        let t1_plain = format!("|{now_ms}");
        let t1 = aes256_cbc_encrypt_hex(t1_plain.as_bytes(), LITE_T1_KEY, LITE_T1_IV)?;
        let t2_plain = format!(
            "{}|0f607264fc6318a92b9e13c65db7cd3c|{}|{SERVER_DEV}|{now_ms}",
            self.guid(),
            self.mac()
        );
        let t2 = aes256_cbc_encrypt_hex(t2_plain.as_bytes(), LITE_T2_KEY, LITE_T2_IV)?;

        let pk_plain = json!({
            "clienttime_ms": now_ms,
            "key": temp_key
        })
        .to_string();
        let pk = crypto_rsa_encrypt_lite(&pk_plain)?.to_uppercase();

        let body = json!({
            "plat": 1,
            "support_multi": 1,
            "t1": t1,
            "t2": t2,
            "clienttime_ms": now_ms,
            "mobile": masked_mobile,
            "key": sign_params_key(&now_ms.to_string()),
            "pk": pk,
            "params": enc_params,
            "dfid": dfid,
            "dev": SERVER_DEV,
            "gitversion": "5f0b7c4"
        });

        let mut opts = RequestOptions::new(
            Method::POST,
            "https://loginserviceretry.kugou.com",
            "/v7/login_by_verifycode",
        );
        opts.body = RequestBody::Json(body);
        opts.headers
            .push(("support-calm", "1".to_string()));
        opts.headers.push((
            "User-Agent",
            "Android16-1070-11440-130-0-LOGIN-wifi".to_string(),
        ));

        let mut res = self.request_json(opts).await?;
        Self::merge_decrypted_secu_params(&mut res, &temp_key);
        Ok(res)
    }

    /// 6. 账号密码登录 (`/v9/login_by_pwd` + `secu_params` 解密)
    pub async fn login_by_password(&self, username: &str, password: &str) -> Result<Value, String> {
        let now_ms = Self::unix_millis();
        // 酷狗密码若非 32 位 MD5 则先计算一次 MD5
        let pwd_md5 = if password.trim().len() == 32 && password.chars().all(|c| c.is_ascii_hexdigit()) {
            password.trim().to_lowercase()
        } else {
            md5_hex(password.trim().as_bytes())
        };

        let plain_payload = json!({
            "pwd": pwd_md5,
            "code": "",
            "clienttime_ms": now_ms
        })
        .to_string();
        let (enc_params, temp_key) = crypto_aes_encrypt_auto(&plain_payload)?;
        let pk_plain = json!({
            "clienttime_ms": now_ms,
            "key": temp_key
        })
        .to_string();
        let pk = crypto_rsa_encrypt_lite(&pk_plain)?.to_uppercase();

        let t1_plain = format!("|{now_ms}");
        let t1 = aes256_cbc_encrypt_hex(t1_plain.as_bytes(), LITE_T1_KEY, LITE_T1_IV)?;
        let t2_plain = format!(
            "{}|0f607264fc6318a92b9e13c65db7cd3c|{}|{SERVER_DEV}|{now_ms}",
            self.guid(),
            self.mac()
        );
        let t2 = aes256_cbc_encrypt_hex(t2_plain.as_bytes(), LITE_T2_KEY, LITE_T2_IV)?;

        let mut opts = RequestOptions::new(
            Method::POST,
            "https://gateway.kugou.com",
            "/v9/login_by_pwd",
        );
        opts.headers
            .push(("x-router", "login.user.kugou.com".to_string()));
        opts.body = RequestBody::Json(json!({
            "plat": 1,
            "support_multi": 1,
            "clienttime_ms": now_ms,
            "t1": t1,
            "t2": t2,
            "t3": "MCwwLDAsMCwwLDAsMCwwLDA=",
            "dev": SERVER_DEV,
            "username": username.trim(),
            "params": enc_params,
            "pk": pk
        }));

        let mut res = self.request_json(opts).await?;
        Self::merge_decrypted_secu_params(&mut res, &temp_key);
        Ok(res)
    }

    /// 7. 刷新登录令牌 (`/v5/login_by_token`)
    pub async fn refresh_login_token(&self) -> Result<Value, String> {
        let (token, userid, saved_t1) = self.get_auth_pair().await;
        if token.is_empty() || userid == "0" {
            return Err("当前未登录，无需刷新 Token".to_string());
        }

        let now_ms = Self::unix_millis();
        let dfid = self.get_dfid().await;

        let p3_plain = json!({
            "clienttime": now_ms / 1000,
            "token": token
        })
        .to_string();
        let p3 = aes256_cbc_encrypt_hex(p3_plain.as_bytes(), LITE_TOKEN_KEY, LITE_TOKEN_IV)?;
        let (enc_params, temp_key) = crypto_aes_encrypt_auto("{}")?;
        let pk_plain = json!({
            "clienttime_ms": now_ms,
            "key": temp_key
        })
        .to_string();
        let pk = crypto_rsa_encrypt_lite(&pk_plain)?;

        let t1_plain = if saved_t1.is_empty() {
            format!("|{now_ms}")
        } else {
            format!("{saved_t1}|{now_ms}")
        };
        let t1 = aes256_cbc_encrypt_hex(t1_plain.as_bytes(), LITE_T1_KEY, LITE_T1_IV)?;
        let t2_plain = format!(
            "{}|0f607264fc6318a92b9e13c65db7cd3c|{}|{SERVER_DEV}|{now_ms}",
            self.guid(),
            self.mac()
        );
        let t2 = aes256_cbc_encrypt_hex(t2_plain.as_bytes(), LITE_T2_KEY, LITE_T2_IV)?;

        let mut opts = RequestOptions::new(
            Method::POST,
            "https://gateway.kugou.com",
            "/v5/login_by_token",
        );
        opts.headers
            .push(("x-router", "login.user.kugou.com".to_string()));
        opts.body = RequestBody::Json(json!({
            "dfid": dfid,
            "p3": p3,
            "plat": 1,
            "t1": t1,
            "t2": t2,
            "t3": "MCwwLDAsMCwwLDAsMCwwLDA=",
            "pk": pk,
            "params": enc_params,
            "userid": userid,
            "clienttime_ms": now_ms,
            "dev": SERVER_DEV
        }));

        let mut res = self.request_json(opts).await?;
        Self::merge_decrypted_secu_params(&mut res, &temp_key);
        Ok(res)
    }

    fn merge_decrypted_secu_params(res: &mut Value, temp_key: &str) {
        let Some(data_obj) = res.get_mut("data").and_then(|d| d.as_object_mut()) else {
            return;
        };
        let Some(secu_hex) = data_obj
            .get("secu_params")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
        else {
            return;
        };

        if let Ok(decrypted) = crypto_aes_decrypt(&secu_hex, temp_key) {
            if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&decrypted) {
                for (k, v) in map {
                    data_obj.insert(k, v);
                }
            } else if !decrypted.is_empty() {
                data_obj.insert("token".to_string(), Value::String(decrypted));
            }
        }
    }

    /// 8. 每日自动签到领取概念版 VIP + 自动升级 VIP 闭环
    pub async fn claim_youth_vip(&self) -> Result<Value, String> {
        let (_, userid, _) = self.get_auth_pair().await;
        let uid_num = userid.parse::<u64>().unwrap_or(0);
        let receive_day = current_cn_date_string();

        // 步骤 1：领取概念版每日畅听 VIP（补齐上游必填的 receive_day）
        let mut opts1 = RequestOptions::new(
            Method::POST,
            "https://gateway.kugou.com",
            "/youth/v1/recharge/receive_vip_listen_song",
        );
        opts1
            .params
            .insert("source_id".to_string(), "90139".to_string());
        opts1
            .params
            .insert("receive_day".to_string(), receive_day);
        opts1.headers.push((
            "content-type",
            "application/x-www-form-urlencoded".to_string(),
        ));
        let res1 = self.request_json(opts1).await?;

        // 步骤 2：升级为概念版全曲库 VIP 奖励
        let mut opts2 = RequestOptions::new(
            Method::POST,
            "https://gateway.kugou.com",
            "/youth/v1/listen_song/upgrade_vip_reward",
        );
        opts2
            .params
            .insert("kugouid".to_string(), uid_num.to_string());
        opts2.params.insert("ad_type".to_string(), "1".to_string());
        let upgrade_res = self.request_json(opts2).await.ok();

        Ok(json!({
            "receive": res1,
            "upgrade": upgrade_res
        }))
    }

    /// 查询概念版 VIP 详情状态 (`/v1/get_union_vip`)
    pub async fn get_vip_detail(&self) -> Result<Value, String> {
        let mut opts = RequestOptions::new(
            Method::GET,
            "https://kugouvip.kugou.com",
            "/v1/get_union_vip",
        );
        opts.params
            .insert("busi_type".to_string(), "concept".to_string());
        self.request_json(opts).await
    }

}
