use reqwest::Method;
use serde_json::{json, Value};

use crate::storage::log_warn;

use super::super::client::{KugouClient, RequestBody, RequestOptions};
use super::super::config::{LITE_APPID, LITE_CLIENTVER};
use super::super::crypto::sign_params_key;

impl KugouClient {
    /// 13. 全曲库防抖取消搜索 (`/v2/search/song` / `/v1/search/album` / `/v1/search/{type}`)
    pub async fn search_music(
        &self,
        keyword: &str,
        page: u32,
        pagesize: u32,
        search_type: &str,
    ) -> Result<Value, String> {
        let cancel_token = self.next_search_token().await;
        let kind = match search_type {
            "song" | "album" | "author" | "special" => search_type,
            _ => "song",
        };

        let path = match kind {
            "song" => "/v2/search/song".to_string(),
            "album" => "/v1/search/album".to_string(),
            other => format!("/v1/search/{other}"),
        };

        let mut opts = RequestOptions::new(Method::GET, "https://gateway.kugou.com", &path);
        opts.cancel_token = Some(cancel_token);
        opts.use_cache = true;
        opts.headers
            .push(("x-router", "complexsearch.kugou.com".to_string()));
        opts.params
            .insert("keyword".to_string(), keyword.trim().to_string());
        opts.params.insert("page".to_string(), page.max(1).to_string());
        opts.params
            .insert("pagesize".to_string(), pagesize.clamp(1, 60).to_string());
        opts.params
            .insert("platform".to_string(), "AndroidFilter".to_string());
        opts.params
            .insert("iscorrection".to_string(), "1".to_string());

        if kind == "song" {
            opts.params
                .insert("privilegefilter".to_string(), "0".to_string());
            opts.params.insert("area_code".to_string(), "1".to_string());
            opts.params.insert("dopicfull".to_string(), "1".to_string());
            opts.params
                .insert("clientver".to_string(), "201".to_string());
        } else if kind == "album" {
            opts.params.insert("category".to_string(), "1".to_string());
            opts.params.insert("sorttype".to_string(), "0".to_string());
            opts.params
                .insert("searchsong".to_string(), "0".to_string());
            opts.params
                .insert("clientver".to_string(), "201".to_string());
        } else {
            opts.params.insert("albumhide".to_string(), "0".to_string());
            opts.params.insert("nocollect".to_string(), "0".to_string());
        }

        self.request_json(opts).await
    }

    /// 14. 每日推荐歌曲 (`/everyday_song_recommend`)；未登录或为空时回退至概念版私人专属好歌卡片 (`card_id=3001`)
    pub async fn get_daily_recommend(&self, refresh: bool) -> Result<Value, String> {
        let (_, userid, _) = self.get_auth_pair().await;
        let uid_num = userid.parse::<u64>().unwrap_or(0);

        let mut opts = RequestOptions::new(
            Method::POST,
            "https://gateway.kugou.com",
            "/everyday_song_recommend",
        );
        opts.use_cache = true;
        opts.cache_key_override = Some(format!("daily_rec:{uid_num}"));
        opts.bypass_cache_read = refresh;
        opts.params
            .insert("platform".to_string(), "android".to_string());
        opts.headers
            .push(("x-router", "everydayrec.service.kugou.com".to_string()));
        opts.body = RequestBody::Json(json!({
            "platform": "android",
            "userid": uid_num
        }));

        if let Ok(res) = self.request_json(opts).await {
            let has_songs = res
                .get("data")
                .and_then(|d| d.get("song_list").or_else(|| d.get("list")))
                .and_then(|l| l.as_array())
                .map(|arr| !arr.is_empty())
                .unwrap_or(false);
            if has_songs {
                return Ok(res);
            }
        }

        log_warn("个性化每日推荐为空（可能未登录），自动回退至概念版私人专属好歌推荐卡片");
        self.get_youth_card_recommend(3001, None, 30, refresh).await
    }

    /// 14b. 历史每日推荐 (`/everyday/api/v1/get_history`)
    ///      mode = "list" 获取往期推荐日期列表；mode = "song" 传 history_name + date 获取指定日期完整曲单
    pub async fn get_daily_history(
        &self,
        mode: &str,
        history_name: Option<&str>,
        date: Option<&str>,
    ) -> Result<Value, String> {
        let (_, userid, _) = self.get_auth_pair().await;
        let uid_num = userid.parse::<u64>().unwrap_or(0);
        let norm_mode = if mode == "song" { "song" } else { "list" };
        let h_name = history_name.unwrap_or("").trim();
        let d_str = date.unwrap_or("").trim();

        let mut opts = RequestOptions::new(
            Method::POST,
            "https://gateway.kugou.com",
            "/everyday/api/v1/get_history",
        );
        opts.use_cache = true;
        opts.cache_key_override = Some(format!(
            "daily_history:{uid_num}:{norm_mode}:{d_str}:{h_name}"
        ));
        opts.headers
            .push(("x-router", "everydayrec.service.kugou.com".to_string()));
        opts.params
            .insert("mode".to_string(), norm_mode.to_string());
        opts.params
            .insert("platform".to_string(), "ios".to_string());
        if !h_name.is_empty() {
            opts.params
                .insert("history_name".to_string(), h_name.to_string());
        }
        if !d_str.is_empty() {
            opts.params.insert("date".to_string(), d_str.to_string());
        }

        self.request_json(opts).await
    }

    /// 15. 概念版专属推荐卡片 (`/youth/v1/song/single_card_recommend` 与曲风盲盒 `/youth/v1/song/tag_card_recommend`)
    ///     3001=私人专属, 3004=小众宝藏佳作, 3005=潮流尝鲜, 3006=VIP专属推荐, 3014=TA也喜欢, 3103=曲风盲盒
    pub async fn get_youth_card_recommend(
        &self,
        card_id: u32,
        tagid: Option<&str>,
        pagesize: u32,
        refresh: bool,
    ) -> Result<Value, String> {
        let tag_str = tagid.unwrap_or("").trim();
        let is_blindbox_tags = card_id == 3103 && tag_str.is_empty();
        let path = if is_blindbox_tags {
            "/youth/v1/song/tag_card_recommend"
        } else {
            "/youth/v1/song/single_card_recommend"
        };
        let psize = pagesize.clamp(1, 50);

        let mut opts = RequestOptions::new(Method::POST, "https://gateway.kugou.com", path);
        opts.use_cache = true;
        opts.cache_key_override = Some(format!("youth_card:{card_id}:{tag_str}:{psize}"));
        opts.bypass_cache_read = refresh;
        opts.params
            .insert("card_id".to_string(), card_id.to_string());
        opts.params
            .insert("area_code".to_string(), "1".to_string());
        opts.params
            .insert("platform".to_string(), "ios".to_string());
        opts.params
            .insert("module_id".to_string(), "1".to_string());
        opts.params.insert("ver".to_string(), "v2".to_string());
        opts.params
            .insert("pagesize".to_string(), psize.to_string());
        opts.params
            .insert("clientver".to_string(), "12500".to_string());
        opts.body = RequestBody::Json(json!({
            "tagid": tag_str,
            "u_info": "",
            "source_mixsong": ""
        }));

        self.request_json(opts).await
    }

    /// 15b. 概念版免费听 AI 推荐曲单 (`/concepts/v1/ai/recommend_song`)
    pub async fn get_free_listen_songs(&self, refresh: bool) -> Result<Value, String> {
        let mut opts = RequestOptions::new(
            Method::POST,
            "https://gateway.kugou.com",
            "/concepts/v1/ai/recommend_song",
        );
        opts.use_cache = true;
        opts.cache_key_override = Some("free_listen:1:30".to_string());
        opts.bypass_cache_read = refresh;
        opts.body = RequestBody::Json(json!({
            "apiver": 2,
            "source": 2,
            "pagesize": 30,
            "page": 1
        }));
        self.request_json(opts).await
    }

    /// 16. 精选歌单广场推荐 (`/v2/special_recommend`)
    pub async fn get_top_playlists(
        &self,
        page: u32,
        pagesize: u32,
        refresh: bool,
    ) -> Result<Value, String> {
        let (_, userid, _) = self.get_auth_pair().await;
        let uid_num = userid.parse::<u64>().unwrap_or(0);
        let now_sec = Self::unix_secs().to_string();
        let norm_page = page.max(1);
        let norm_size = pagesize.clamp(1, 30);

        let mut opts = RequestOptions::new(
            Method::POST,
            "https://gateway.kugou.com",
            "/v2/special_recommend",
        );
        opts.use_cache = true;
        opts.cache_key_override = Some(format!("top_playlists:{uid_num}:{norm_page}:{norm_size}"));
        opts.bypass_cache_read = refresh;
        opts.headers
            .push(("x-router", "specialrec.service.kugou.com".to_string()));
        opts.body = RequestBody::Json(json!({
            "appid": LITE_APPID,
            "mid": self.mid(),
            "clientver": LITE_CLIENTVER,
            "platform": "android",
            "clienttime": now_sec,
            "userid": uid_num,
            "module_id": 1,
            "page": norm_page,
            "pagesize": norm_size,
            "key": sign_params_key(&now_sec),
            "special_recommend": {
                "withtag": 1,
                "withsong": 1,
                "sort": 1,
                "ugc": 1,
                "is_selected": 0,
                "withrecommend": 1,
                "area_code": 1,
                "categoryid": 0
            },
            "req_multi": 1,
            "retrun_min": 5,
            "return_special_falg": 1
        }));

        self.request_json(opts).await
    }

    /// 17. 私人 FM 电台推荐 (`/v2/personal_recommend`)，支持多模式、不喜欢上报与续播去重参数
    pub async fn get_personal_fm_opts(
        &self,
        mode: &str,
        action: &str,
        hash: Option<&str>,
        playtime: Option<u64>,
        is_overplay: bool,
        remain_songcnt: u32,
    ) -> Result<Value, String> {
        let (token, userid, _) = self.get_auth_pair().await;
        let uid_num = userid.parse::<u64>().unwrap_or(0);
        let now_ms = Self::unix_millis();
        let norm_mode = match mode {
            "small" | "peak" | "radio" => mode,
            _ => "normal",
        };
        let norm_action = if action.trim().is_empty() {
            "play"
        } else {
            action.trim()
        };

        let mut body = json!({
            "appid": LITE_APPID,
            "clienttime": now_ms,
            "mid": self.mid(),
            "action": norm_action,
            "recommend_source_locked": 0,
            "song_pool_id": 0,
            "callerid": 0,
            "m_type": 1,
            "platform": "ios",
            "area_code": 1,
            "remain_songcnt": remain_songcnt,
            "clientver": LITE_CLIENTVER,
            "is_overplay": if is_overplay { 1 } else { 0 },
            "mode": norm_mode,
            "fakem": "ca981cfc583a4c37f28d2d49000013c16a0a",
            "key": sign_params_key(&now_ms.to_string())
        });

        if let Some(map) = body.as_object_mut() {
            if uid_num > 0 {
                map.insert("userid".to_string(), json!(uid_num));
                map.insert("kguid".to_string(), json!(uid_num));
            }
            if !token.is_empty() {
                map.insert("token".to_string(), json!(token));
            }
            if let Some(h) = hash.map(str::trim).filter(|s| !s.is_empty()) {
                map.insert("hash".to_string(), json!(h));
            }
            if let Some(pt) = playtime {
                map.insert("playtime".to_string(), json!(pt));
            }
        }

        let mut opts = RequestOptions::new(
            Method::POST,
            "https://gateway.kugou.com",
            "/v2/personal_recommend",
        );
        opts.headers
            .push(("x-router", "persnfm.service.kugou.com".to_string()));
        opts.body = RequestBody::Json(body);

        self.request_json(opts).await
    }

    /// 17b. 分类/场景电台频道全量列表 (`/v1/class_fm_song`)
    pub async fn get_fm_classes(&self) -> Result<Value, String> {
        let (_, userid, _) = self.get_auth_pair().await;
        let uid_num = userid.parse::<u64>().unwrap_or(0);
        let now_ms = Self::unix_millis();

        let mut opts = RequestOptions::new(
            Method::POST,
            "https://gateway.kugou.com",
            "/v1/class_fm_song",
        );
        opts.use_cache = true;
        opts.cache_key_override = Some("fm_classes:all".to_string());
        opts.headers
            .push(("x-router", "fm.service.kugou.com".to_string()));
        opts.body = RequestBody::Json(json!({
            "kguid": uid_num,
            "clienttime": now_ms,
            "mid": self.mid(),
            "platform": "android",
            "clientver": LITE_CLIENTVER,
            "uid": uid_num,
            "get_tracker": 1,
            "key": sign_params_key(&now_ms.to_string()),
            "appid": LITE_APPID
        }));
        self.request_json(opts).await
    }

    /// 17c. 指定分类/场景电台的曲目分页续拉 (`/v1/app_song_list_offset`)
    pub async fn get_fm_class_songs(
        &self,
        fmid: &str,
        fmtype: u32,
        offset: i64,
        size: u32,
    ) -> Result<Value, String> {
        let (_, userid, _) = self.get_auth_pair().await;
        let uid_num = userid.parse::<u64>().unwrap_or(0);
        let now_ms = Self::unix_millis();

        let mut opts = RequestOptions::new(
            Method::POST,
            "https://gateway.kugou.com",
            "/v1/app_song_list_offset",
        );
        opts.headers
            .push(("x-router", "fm.service.kugou.com".to_string()));
        opts.body = RequestBody::Json(json!({
            "appid": LITE_APPID,
            "area_code": 1,
            "clienttime": now_ms,
            "clientver": LITE_CLIENTVER,
            "data": [{
                "fmid": fmid,
                "fmtype": fmtype,
                "offset": offset,
                "size": size.clamp(5, 30),
                "singername": ""
            }],
            "get_tracker": 1,
            "key": sign_params_key(&now_ms.to_string()),
            "mid": self.mid(),
            "uid": uid_num
        }));
        self.request_json(opts).await
    }

    /// 18. 排行榜列表 (`/ocean/v6/rank/list`) 与榜单曲目 (`/openapi/kmr/v2/rank/audio`)
    pub async fn get_rankings(&self, refresh: bool) -> Result<Value, String> {
        let mut opts = RequestOptions::new(
            Method::GET,
            "https://gateway.kugou.com",
            "/ocean/v6/rank/list",
        );
        opts.use_cache = true;
        opts.cache_key_override = Some("rankings:list".to_string());
        opts.bypass_cache_read = refresh;
        opts.params.insert("plat".to_string(), "2".to_string());
        opts.params.insert("withsong".to_string(), "1".to_string());
        opts.params.insert("parentid".to_string(), "0".to_string());
        self.request_json(opts).await
    }

    pub async fn get_ranking_songs(
        &self,
        rank_id: &str,
        page: u32,
        pagesize: u32,
    ) -> Result<Value, String> {
        let rank_num = rank_id.parse::<u64>().unwrap_or(8888);
        let mut opts = RequestOptions::new(
            Method::POST,
            "https://gateway.kugou.com",
            "/openapi/kmr/v2/rank/audio",
        );
        opts.use_cache = true;
        opts.headers.push(("kg-tid", "369".to_string()));
        opts.body = RequestBody::Json(json!({
            "show_portrait_mv": 1,
            "show_type_total": 1,
            "filter_original_remarks": 1,
            "area_code": 1,
            "pagesize": pagesize.clamp(1, 100),
            "rank_cid": 0,
            "type": 1,
            "page": page.max(1),
            "rank_id": rank_num
        }));

        self.request_json(opts).await
    }


    /// 搜索实时联想建议 (`/v2/getSearchTip`，绑定独立 CancellationToken 取消旧输入请求)
    pub async fn get_search_suggest(&self, keyword: &str) -> Result<Value, String> {
        let kw = keyword.trim();
        if kw.is_empty() {
            return Ok(json!({ "data": [] }));
        }
        let cancel_token = self.next_suggest_token().await;
        let mut opts = RequestOptions::new(Method::GET, "https://gateway.kugou.com", "/v2/getSearchTip");
        opts.cancel_token = Some(cancel_token);
        opts.use_cache = true;
        opts.headers
            .push(("x-router", "searchtip.kugou.com".to_string()));
        opts.params.insert("keyword".to_string(), kw.to_string());
        opts.params.insert("AlbumTipCount".to_string(), "4".to_string());
        opts.params.insert("CorrectTipCount".to_string(), "2".to_string());
        opts.params.insert("MVTipCount".to_string(), "0".to_string());
        opts.params.insert("MusicTipCount".to_string(), "8".to_string());
        opts.params.insert("radiotip".to_string(), "1".to_string());
        self.request_json(opts).await
    }

}
