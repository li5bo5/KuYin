use reqwest::Method;
use serde_json::{json, Value};

use super::super::client::{KugouClient, RequestBody, RequestOptions};
use super::super::crypto::{
    playlist_aes_decrypt_bytes, playlist_aes_encrypt, rsa_encrypt_pkcs1_v15_lite, sign_params_key,
};

impl KugouClient {
    /// 19. 公共歌单详情与曲目分页 (`/v3/get_list_info` + `/pubsongs/v2/get_other_list_file_nofilt`)
    pub async fn get_playlist_detail(
        &self,
        global_collection_id: &str,
        page: u32,
        pagesize: u32,
    ) -> Result<Value, String> {
        let (token, userid, _) = self.get_auth_pair().await;
        let uid_num = userid.parse::<u64>().unwrap_or(0);

        let mut info_opts = RequestOptions::new(
            Method::POST,
            "https://gateway.kugou.com",
            "/v3/get_list_info",
        );
        info_opts.use_cache = true;
        info_opts
            .headers
            .push(("x-router", "pubsongs.kugou.com".to_string()));
        info_opts.body = RequestBody::Json(json!({
            "data": [{ "global_collection_id": global_collection_id }],
            "userid": uid_num,
            "token": token
        }));
        let info = self.request_json(info_opts).await.ok();

        let psize = pagesize.clamp(1, 100);
        let begin_idx = (page.max(1) - 1) * psize;
        let mut song_opts = RequestOptions::new(
            Method::GET,
            "https://gateway.kugou.com",
            "/pubsongs/v2/get_other_list_file_nofilt",
        );
        song_opts.use_cache = true;
        song_opts
            .params
            .insert("area_code".to_string(), "1".to_string());
        song_opts
            .params
            .insert("begin_idx".to_string(), begin_idx.to_string());
        song_opts.params.insert("plat".to_string(), "1".to_string());
        song_opts.params.insert("type".to_string(), "1".to_string());
        song_opts.params.insert("mode".to_string(), "1".to_string());
        song_opts
            .params
            .insert("personal_switch".to_string(), "1".to_string());
        song_opts.params.insert(
            "extend_fields".to_string(),
            "abtags,hot_cmt,popularization".to_string(),
        );
        song_opts
            .params
            .insert("pagesize".to_string(), psize.to_string());
        song_opts.params.insert(
            "global_collection_id".to_string(),
            global_collection_id.to_string(),
        );

        let songs = self.request_json(song_opts).await?;
        Ok(json!({
            "info": info,
            "songs": songs
        }))
    }

    /// 20. 用户自建/收藏云歌单与红心增删、歌手/专辑歌曲
    pub async fn get_user_playlists(&self, page: u32, pagesize: u32) -> Result<Value, String> {
        let (token, userid, _) = self.get_auth_pair().await;
        let uid_num = userid.parse::<u64>().unwrap_or(0);
        if token.is_empty() || uid_num == 0 {
            return Err("请先登录账号".to_string());
        }

        let mut opts = RequestOptions::new(
            Method::POST,
            "https://gateway.kugou.com",
            "/v7/get_all_list",
        );
        opts.headers
            .push(("x-router", "cloudlist.service.kugou.com".to_string()));
        opts.params.insert("plat".to_string(), "1".to_string());
        opts.params
            .insert("userid".to_string(), uid_num.to_string());
        opts.params.insert("token".to_string(), token.clone());
        opts.body = RequestBody::Json(json!({
            "userid": uid_num,
            "token": token,
            "total_ver": 979,
            "type": 2,
            "page": page.max(1),
            "pagesize": pagesize.clamp(1, 50)
        }));

        self.request_json(opts).await
    }

    pub async fn get_user_playlist_tracks(
        &self,
        listid: i64,
        page: u32,
        pagesize: u32,
    ) -> Result<Value, String> {
        let (token, userid, _) = self.get_auth_pair().await;
        let mut opts = RequestOptions::new(
            Method::POST,
            "https://gateway.kugou.com",
            "/v4/get_list_all_file_v3",
        );
        opts.headers
            .push(("x-router", "cloudlist.service.kugou.com".to_string()));
        opts.body = RequestBody::Json(json!({
            "listid": listid,
            "userid": userid,
            "type": 0,
            "page": page.max(1),
            "pagesize": pagesize.clamp(1, 300),
            "area_code": 1,
            "allplatform": 1,
            "show_cover": 1,
            "token": token
        }));
        self.request_json(opts).await
    }

    pub async fn playlist_add_song(
        &self,
        listid: i64,
        song_name: &str,
        hash: &str,
        album_id: Option<&str>,
        album_audio_id: Option<i64>,
    ) -> Result<Value, String> {
        let (token, userid, _) = self.get_auth_pair().await;
        let uid_num = userid.parse::<u64>().unwrap_or(0);
        if token.is_empty() || uid_num == 0 {
            return Err("请先登录后再收藏歌曲".to_string());
        }

        let now_sec = Self::unix_secs();
        let alb_num = album_id.and_then(|s| s.parse::<i64>().ok()).unwrap_or(0);
        let mix_id = album_audio_id.unwrap_or(0);

        let mut opts = RequestOptions::new(
            Method::POST,
            "https://gateway.kugou.com",
            "/cloudlist.service/v6/add_song",
        );
        opts.params
            .insert("last_time".to_string(), now_sec.to_string());
        opts.params
            .insert("last_area".to_string(), "gztx".to_string());
        opts.params
            .insert("userid".to_string(), uid_num.to_string());
        opts.params.insert("token".to_string(), token.clone());
        opts.body = RequestBody::Json(json!({
            "userid": uid_num,
            "token": token,
            "listid": listid,
            "list_ver": 0,
            "type": 0,
            "slow_upload": 1,
            "scene": "false;null",
            "data": [{
                "number": 1,
                "name": song_name,
                "hash": hash,
                "size": 0,
                "sort": 0,
                "timelen": 0,
                "bitrate": 0,
                "album_id": alb_num,
                "mixsongid": mix_id
            }]
        }));
        let res = self.request_json(opts).await?;
        Self::ensure_kugou_ok(res, "收藏歌曲")
    }

    pub async fn playlist_del_song(&self, listid: i64, fileid: i64) -> Result<Value, String> {
        let (token, userid, _) = self.get_auth_pair().await;
        let uid_num = userid.parse::<u64>().unwrap_or(0);
        if token.is_empty() || uid_num == 0 {
            return Err("请先登录账号".to_string());
        }

        let mut opts = RequestOptions::new(
            Method::POST,
            "https://gateway.kugou.com",
            "/v4/delete_songs",
        );
        opts.headers
            .push(("x-router", "cloudlist.service.kugou.com".to_string()));
        opts.body = RequestBody::Json(json!({
            "listid": listid,
            "userid": uid_num,
            "data": [{ "fileid": fileid }],
            "type": 0,
            "token": token,
            "list_ver": 0
        }));
        let res = self.request_json(opts).await?;
        Self::ensure_kugou_ok(res, "移除歌单歌曲")
    }

    pub async fn get_artist_songs(
        &self,
        author_id: &str,
        page: u32,
        pagesize: u32,
    ) -> Result<Value, String> {
        let mut opts = RequestOptions::new(
            Method::GET,
            "https://gateway.kugou.com",
            "/openapi/kmr/v2/audio_group/author",
        );
        opts.use_cache = true;
        opts.headers.push(("kg-tid", "36".to_string()));
        opts.params
            .insert("author_id".to_string(), author_id.to_string());
        opts.params
            .insert("area_code".to_string(), "all".to_string());
        opts.params.insert("sort".to_string(), "1".to_string());
        opts.params.insert("page".to_string(), page.max(1).to_string());
        opts.params
            .insert("pagesize".to_string(), pagesize.clamp(1, 100).to_string());
        opts.params
            .insert("replace_api_version".to_string(), "1".to_string());
        opts.params
            .insert("mvdata_need".to_string(), "1".to_string());
        opts.params
            .insert("show_audio_honor".to_string(), "1".to_string());
        opts.params
            .insert("show_audio_tag".to_string(), "1".to_string());
        opts.params
            .insert("replace_need".to_string(), "1".to_string());
        self.request_json(opts).await
    }

    pub async fn get_album_songs(
        &self,
        album_id: &str,
        page: u32,
        pagesize: u32,
    ) -> Result<Value, String> {
        let mut opts = RequestOptions::new(
            Method::POST,
            "https://gateway.kugou.com",
            "/v1/album_audio/lite",
        );
        opts.use_cache = true;
        opts.headers
            .push(("x-router", "openapi.kugou.com".to_string()));
        opts.headers.push(("kg-tid", "255".to_string()));
        opts.body = RequestBody::Json(json!({
            "album_id": album_id,
            "is_buy": "",
            "page": page.max(1),
            "pagesize": pagesize.clamp(1, 50)
        }));
        self.request_json(opts).await
    }


    /// 新建个人云歌单 (`list_type=0`) 或收藏外部歌单 (`list_type=1`) (`/cloudlist.service/v5/add_list`)
    pub async fn create_or_collect_playlist(
        &self,
        name: &str,
        list_type: u32,
        list_create_userid: Option<u64>,
        list_create_listid: Option<i64>,
        list_create_gid: Option<&str>,
    ) -> Result<Value, String> {
        let (token, userid, _) = self.get_auth_pair().await;
        let uid_num = userid.parse::<u64>().unwrap_or(0);
        if token.is_empty() || uid_num == 0 {
            return Err("请先登录账号".to_string());
        }
        let now_sec = Self::unix_secs();

        let mut opts = RequestOptions::new(
            Method::POST,
            "https://gateway.kugou.com",
            "/cloudlist.service/v5/add_list",
        );
        if list_type == 0 {
            opts.params
                .insert("last_time".to_string(), now_sec.to_string());
            opts.params
                .insert("last_area".to_string(), "gztx".to_string());
            opts.params
                .insert("userid".to_string(), uid_num.to_string());
            opts.params.insert("token".to_string(), token.clone());
        }
        opts.body = RequestBody::Json(json!({
            "userid": uid_num,
            "token": token,
            "total_ver": 0,
            "name": name.trim(),
            "type": list_type,
            "source": 1,
            "is_pri": 0,
            "list_create_userid": list_create_userid.unwrap_or(uid_num),
            "list_create_listid": list_create_listid.unwrap_or(0),
            "list_create_gid": list_create_gid.unwrap_or(""),
            "from_shupinmv": 0
        }));
        let res = self.request_json(opts).await?;
        Self::ensure_kugou_ok(res, if list_type == 0 { "创建歌单" } else { "收藏歌单" })
    }

    /// 删除自建歌单或取消收藏歌单 (`/v2/delete_list`，严格解析 AES 密文并校验业务成功码，严禁伪造成功)
    pub async fn delete_playlist(&self, listid: i64) -> Result<Value, String> {
        use base64::prelude::*;
        let (token, userid, _) = self.get_auth_pair().await;
        let uid_num = userid.parse::<u64>().unwrap_or(0);
        if token.is_empty() || uid_num == 0 {
            return Err("请先登录账号".to_string());
        }
        let now_sec = Self::unix_secs();

        let payload = json!({
            "listid": listid,
            "total_ver": 0,
            "type": 1
        })
        .to_string();
        let (aes_b64, aes_key6) = playlist_aes_encrypt(&payload)?;
        let p_plain = json!({
            "aes": aes_key6,
            "uid": uid_num,
            "token": token
        })
        .to_string();
        let p_hex = rsa_encrypt_pkcs1_v15_lite(&p_plain)?.to_uppercase();

        let mut opts = RequestOptions::new(Method::POST, "https://gateway.kugou.com", "/v2/delete_list");
        opts.headers
            .push(("x-router", "cloudlist.service.kugou.com".to_string()));
        opts.params
            .insert("clienttime".to_string(), now_sec.to_string());
        opts.params
            .insert("key".to_string(), sign_params_key(&now_sec.to_string()));
        opts.params
            .insert("last_area".to_string(), "gztx".to_string());
        opts.params
            .insert("last_time".to_string(), now_sec.to_string());
        opts.params.insert("p".to_string(), p_hex);
        opts.body = RequestBody::RawText(aes_b64);

        let raw_bytes = self.request_bytes(opts).await?;
        let text = playlist_aes_decrypt_bytes(&raw_bytes, &aes_key6)
            .or_else(|_| {
                let raw_str = String::from_utf8_lossy(&raw_bytes);
                let decoded = BASE64_STANDARD
                    .decode(raw_str.trim())
                    .map_err(|e| e.to_string())?;
                playlist_aes_decrypt_bytes(&decoded, &aes_key6)
            })
            .unwrap_or_else(|_| String::from_utf8_lossy(&raw_bytes).to_string());

        let parsed: Value = serde_json::from_str(text.trim().trim_start_matches('\u{feff}'))
            .map_err(|_| "删除歌单失败：服务端返回异常响应".to_string())?;
        Self::ensure_kugou_ok(parsed, "删除歌单")
    }

}
