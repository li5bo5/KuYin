use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use crate::storage::log_info;

use super::super::model::{FmConfigPayload, FmStyleItem, Track};
use super::mapper::extract_tracks_from_kugou_value;
use super::PlaybackCoordinator;

fn fixed_fm_styles() -> Vec<FmStyleItem> {
    vec![
        FmStyleItem {
            id: "normal".to_string(),
            name: "红心Radio".to_string(),
            category: "私人FM".to_string(),
        },
        FmStyleItem {
            id: "small".to_string(),
            name: "小众Radio".to_string(),
            category: "私人FM".to_string(),
        },
        FmStyleItem {
            id: "fm:1:2".to_string(),
            name: "热门".to_string(),
            category: "热门电台".to_string(),
        },
    ]
}

fn preset_scene_fm_styles() -> Vec<FmStyleItem> {
    vec![
        FmStyleItem {
            id: "fm:1320:2".to_string(),
            name: "专注".to_string(),
            category: "推荐场景".to_string(),
        },
        FmStyleItem {
            id: "fm:392:2".to_string(),
            name: "运动".to_string(),
            category: "推荐场景".to_string(),
        },
        FmStyleItem {
            id: "fm:342:2".to_string(),
            name: "出行".to_string(),
            category: "推荐场景".to_string(),
        },
        FmStyleItem {
            id: "fm:301:2".to_string(),
            name: "睡前".to_string(),
            category: "推荐场景".to_string(),
        },
        FmStyleItem {
            id: "fm:1330:2".to_string(),
            name: "宅家".to_string(),
            category: "推荐场景".to_string(),
        },
        FmStyleItem {
            id: "fm:293:2".to_string(),
            name: "欢聚".to_string(),
            category: "推荐场景".to_string(),
        },
    ]
}

pub(super) fn is_fixed_fm_style(style_id: &str) -> bool {
    matches!(style_id, "normal" | "small" | "fm:1:2")
}

fn parse_fm_class_id(style_id: &str) -> Option<(String, u32)> {
    let rest = style_id.strip_prefix("fm:")?;
    let mut parts = rest.split(':');
    let fmid = parts.next()?.trim();
    if fmid.is_empty() {
        return None;
    }
    let fmtype = parts
        .next()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(2);
    Some((fmid.to_string(), fmtype))
}


impl PlaybackCoordinator {
    /// 获取完整 FM 风格配置（固定 3 项 + 动态第 4 槽 + 更多菜单中的常用场景与服务端动态电台 + 预览曲目）
    pub async fn get_fm_config(&self, include_preview: bool) -> FmConfigPayload {
        let fixed = fixed_fm_styles();
        let mut more = preset_scene_fm_styles();

        if let Ok(res) = self.kugou.get_fm_classes().await {
            if let Some(class_list) = res
                .get("data")
                .and_then(|d| d.get("class_list"))
                .and_then(|v| v.as_array())
            {
                for cls in class_list {
                    let cat_name = cls
                        .get("classname")
                        .or_else(|| cls.get("name"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("电台")
                        .trim()
                        .to_string();
                    let Some(fmlist) = cls.get("fmlist").and_then(|v| v.as_array()) else {
                        continue;
                    };
                    for item in fmlist.iter().take(12) {
                        let fmid = item
                            .get("fmid")
                            .map(|v| match v {
                                Value::String(s) => s.clone(),
                                Value::Number(n) => n.to_string(),
                                _ => String::new(),
                            })
                            .unwrap_or_default();
                        let fmname = item
                            .get("fmname")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .trim()
                            .to_string();
                        if fmid.is_empty() || fmname.is_empty() {
                            continue;
                        }
                        let fmtype = item.get("fmtype").and_then(|v| v.as_u64()).unwrap_or(2) as u32;
                        let id = format!("fm:{fmid}:{fmtype}");
                        if is_fixed_fm_style(&id)
                            || more.iter().any(|m| m.id == id || m.name == fmname)
                        {
                            continue;
                        }
                        more.push(FmStyleItem {
                            id,
                            name: fmname,
                            category: cat_name.clone(),
                        });
                        if more.len() >= 48 {
                            break;
                        }
                    }
                    if more.len() >= 48 {
                        break;
                    }
                }
            }
        }

        let (slot4_style, selected_style_id, mut preview_track, active) = {
            let fm = self.fm.lock().await;
            (
                fm.slot4_style.clone(),
                fm.style_id.clone(),
                fm.preview_track.clone(),
                fm.active,
            )
        };

        if active {
            if let Some(curr) = self.queue.lock().await.get_current_track() {
                preview_track = Some(curr);
            }
        } else if include_preview && preview_track.is_none() {
            if let Ok(tracks) = self
                .fetch_fm_batch_raw(&selected_style_id, "play", None, None, false, 0, -1)
                .await
            {
                if let Some(first) = tracks.into_iter().next() {
                    let mut fm = self.fm.lock().await;
                    fm.preview_track = Some(first.clone());
                    preview_track = Some(first);
                }
            }
        }

        FmConfigPayload {
            fixed_styles: fixed,
            slot4_style,
            more_styles: more,
            selected_style_id,
            preview_track,
        }
    }

    /// 切换 FM 风格（若来自“更多”菜单且非前 3 固定项，自动更新第 4 槽并持久化至 SQLite）
    pub async fn select_fm_style(
        &self,
        style_id: String,
        style_name: String,
        from_more: bool,
        auto_play: bool,
    ) -> Result<FmConfigPayload, String> {
        let clean_id = style_id.trim().to_string();
        let clean_name = style_name.trim().to_string();
        if clean_id.is_empty() || clean_name.is_empty() {
            return Err("FM 风格参数无效".to_string());
        }

        let chosen = FmStyleItem {
            id: clean_id.clone(),
            name: clean_name.clone(),
            category: if clean_id == "normal" || clean_id == "small" {
                "私人FM".to_string()
            } else {
                "场景电台".to_string()
            },
        };

        {
            let mut fm = self.fm.lock().await;
            fm.style_id = clean_id.clone();
            fm.style_name = clean_name.clone();
            fm.fm_offset = -1;
            fm.seen_hashes.clear();
            fm.preview_track = None;
            if from_more && !is_fixed_fm_style(&clean_id) {
                fm.slot4_style = chosen.clone();
                if let Ok(json_str) = serde_json::to_string(&chosen) {
                    let _ = self.db.set_setting("fm_slot4_style", &json_str);
                }
            }
            if let Ok(json_str) = serde_json::to_string(&chosen) {
                let _ = self.db.set_setting("fm_selected_style", &json_str);
            }
        }

        if auto_play {
            self.start_fm_with_current_style().await?;
        }

        Ok(self.get_fm_config(!auto_play).await)
    }

    /// 开始或暂停/恢复当前所选风格的 FM 漫游
    pub async fn start_or_toggle_fm(&self) -> Result<(), String> {
        let is_fm_active = self.fm.lock().await.active;
        if is_fm_active {
            let is_playing =
                self.engine.get_progress().await.is_playing || self.desired_playing.load(Ordering::SeqCst);
            if is_playing {
                return self.pause().await;
            }
            return self.resume_or_play().await;
        }
        self.start_fm_with_current_style().await
    }

    /// 启动当前风格的 FM 漫游（拉取首批曲目并替换播放队列，后台全程托管续拉）
    async fn start_fm_with_current_style(&self) -> Result<(), String> {
        let (style_id, style_name) = {
            let fm = self.fm.lock().await;
            (fm.style_id.clone(), fm.style_name.clone())
        };

        let tracks = self
            .fetch_fm_batch_raw(&style_id, "login", None, None, false, 0, -1)
            .await?;
        if tracks.is_empty() {
            return Err(format!("暂未获取到「{style_name}」推荐曲目，请稍后重试"));
        }

        let first = tracks[0].clone();
        {
            let mut fm = self.fm.lock().await;
            fm.active = true;
            fm.fm_offset = if parse_fm_class_id(&style_id).is_some() {
                tracks.len() as i64
            } else {
                -1
            };
            fm.seen_hashes.clear();
            for t in &tracks {
                fm.remember_hash(&t.hash);
            }
            fm.preview_track = Some(first.clone());
        }

        {
            let mut q = self.queue.lock().await;
            q.set_queue(tracks, Some(0));
        }
        self.queue_dirty.store(true, Ordering::SeqCst);

        self.consecutive_failures.store(0, Ordering::SeqCst);
        self.paused_by_zero_volume.store(false, Ordering::SeqCst);
        self.clear_external_auto_pause(true);
        self.set_desired_playing(true);
        self.load_and_play_internal(first, 0, true).await
    }

    /// FM 不喜欢当前曲目：若是私人 FM 则上报 garbage 反馈，随后切换至下一首（自动续拉）
    pub async fn fm_dislike_next(&self) -> Result<(), String> {
        let (fm_active, style_id) = {
            let fm = self.fm.lock().await;
            (fm.active, fm.style_id.clone())
        };
        let curr_track = {
            let q = self.queue.lock().await;
            q.get_current_track()
        };

        if fm_active && parse_fm_class_id(&style_id).is_none() {
            if let Some(ref tr) = curr_track {
                let kugou = Arc::clone(&self.kugou);
                let hash = tr.hash.clone();
                let mode = style_id.clone();
                let pos_sec = self.engine.get_progress().await.position_ms / 1000;
                tokio::spawn(async move {
                    let _ = kugou
                        .get_personal_fm_opts(&mode, "garbage", Some(&hash), Some(pos_sec), false, 0)
                        .await;
                });
            }
        }

        if !fm_active {
            return self.start_fm_with_current_style().await;
        }
        self.clear_external_auto_pause(true);
        self.set_desired_playing(true);
        self.next().await
    }

    /// FM 队尾自动续拉：去重追加新批次，确保最小化或关闭窗口销毁 WebView2 后依然无限续播
    pub(super) async fn replenish_fm_if_needed(
        &self,
        force: bool,
        last_hash: Option<&str>,
        playtime_sec: u64,
        is_overplay: bool,
    ) -> usize {
        let (style_id, cur_offset) = {
            let mut fm = self.fm.lock().await;
            if !fm.active {
                return 0;
            }
            if fm.fetching {
                if !force {
                    return 0;
                }
                // 若正在预拉且强制等待队尾，短暂让出等待
                drop(fm);
                tokio::time::sleep(Duration::from_millis(250)).await;
                let mut fm2 = self.fm.lock().await;
                if !fm2.active || fm2.fetching {
                    return 0;
                }
                fm2.fetching = true;
                (fm2.style_id.clone(), fm2.fm_offset)
            } else {
                fm.fetching = true;
                (fm.style_id.clone(), fm.fm_offset)
            }
        };

        let mut added_count = 0usize;
        // 私人 FM 最多尝试 2 次以过滤重复曲目，分类电台按 offset 推进
        for attempt in 0..2 {
            let req_offset = if parse_fm_class_id(&style_id).is_some() {
                if attempt == 0 { cur_offset } else { -1 }
            } else {
                -1
            };
            if let Ok(raw_batch) = self
                .fetch_fm_batch_raw(
                    &style_id,
                    "play",
                    last_hash,
                    Some(playtime_sec),
                    is_overplay,
                    0,
                    req_offset,
                )
                .await
            {
                let mut fresh = Vec::new();
                {
                    let mut fm = self.fm.lock().await;
                    for t in &raw_batch {
                        if !fm.has_seen(&t.hash) {
                            fm.remember_hash(&t.hash);
                            fresh.push(t.clone());
                        }
                    }
                    // 若全部与近期已播重合，则至少保底取未与当前曲相同的曲目，避免停播
                    if fresh.is_empty() && attempt == 1 {
                        for t in raw_batch {
                            if last_hash
                                .map(|lh| !t.hash.eq_ignore_ascii_case(lh))
                                .unwrap_or(true)
                            {
                                fm.remember_hash(&t.hash);
                                fresh.push(t);
                            }
                        }
                    }
                    if parse_fm_class_id(&style_id).is_some() {
                        fm.fm_offset = if req_offset < 0 {
                            fresh.len() as i64
                        } else {
                            req_offset + (fresh.len().max(1) as i64)
                        };
                    }
                }

                if !fresh.is_empty() {
                    let (added, trimmed) = {
                        let mut q = self.queue.lock().await;
                        let a = q.append_tracks(fresh);
                        // 架构红线（低内存）：FM 无限续播时超过 150 首自动裁剪最旧已播曲目，保留最近 50 首历史
                        let t = q.trim_played_head(150, 50);
                        (a, t)
                    };
                    added_count = added;
                    if added > 0 || trimmed > 0 {
                        self.queue_dirty.store(true, Ordering::SeqCst);
                        self.persist_snapshot_now().await;
                    }
                    log_info(&format!(
                        "FM ({style_id}) 后台自动续拉成功，新增 {added_count} 首曲目（已裁剪旧历史 {trimmed} 首）"
                    ));
                    break;
                }
            }
        }

        {
            let mut fm = self.fm.lock().await;
            fm.fetching = false;
        }
        added_count
    }

    #[allow(clippy::too_many_arguments)]
    async fn fetch_fm_batch_raw(
        &self,
        style_id: &str,
        action: &str,
        hash: Option<&str>,
        playtime: Option<u64>,
        is_overplay: bool,
        remain_songcnt: u32,
        offset: i64,
    ) -> Result<Vec<Track>, String> {
        let res = if let Some((fmid, fmtype)) = parse_fm_class_id(style_id) {
            self.kugou.get_fm_class_songs(&fmid, fmtype, offset, 15).await?
        } else {
            self.kugou
                .get_personal_fm_opts(style_id, action, hash, playtime, is_overplay, remain_songcnt)
                .await?
        };
        Ok(extract_tracks_from_kugou_value(&res))
    }

}
