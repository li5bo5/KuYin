use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use crate::audio::DeviceManager;
use crate::platform::smtc::SmtcManager;
use crate::storage::{log_debug, log_error, log_info, log_warn};

use super::super::model::{PlaybackMode, Track};
use super::PlaybackCoordinator;

impl PlaybackCoordinator {
    /// 恢复播放或首次按需换链续播
    pub async fn resume_or_play(&self) -> Result<(), String> {
        self.paused_by_zero_volume.store(false, Ordering::SeqCst);
        self.clear_external_auto_pause(true);
        self.set_desired_playing(true);
        if self.has_active_source.load(Ordering::SeqCst) {
            let target_vol = self.engine.get_user_volume().await;
            let _ = self.engine.set_volume(target_vol).await;
            self.engine.play().await?;
            #[cfg(windows)]
            SmtcManager::update_playback_status(self.engine.raw_player(), true);
            return Ok(());
        }

        let current = {
            let q = self.queue.lock().await;
            q.get_current_track()
        };

        if let Some(track) = current {
            let resume_ms = self.pending_resume_ms.swap(0, Ordering::SeqCst);
            self.load_and_play_internal(track, resume_ms, true).await
        } else {
            self.set_desired_playing(false);
            Ok(())
        }
    }

    pub async fn pause(&self) -> Result<(), String> {
        self.paused_by_zero_volume.store(false, Ordering::SeqCst);
        self.clear_external_auto_pause(false);
        self.set_desired_playing(false);
        let progress = self.engine.get_progress().await;
        self.last_known_pos_ms
            .store(progress.position_ms, Ordering::SeqCst);
        self.engine.pause().await?;
        let target_vol = self.engine.get_user_volume().await;
        let _ = self.engine.set_volume(target_vol).await;
        #[cfg(windows)]
        SmtcManager::update_playback_status(self.engine.raw_player(), false);
        self.persist_snapshot_now().await;
        Ok(())
    }

    /// 统一播放/暂停切换（结合播放意图，避免换链缓冲空窗期误判为继续播放）
    pub async fn toggle_play_pause(&self) -> Result<(), String> {
        if self.desired_playing.load(Ordering::SeqCst) || self.engine.get_progress().await.is_playing {
            self.pause().await
        } else {
            self.resume_or_play().await
        }
    }

    pub async fn seek(&self, position_ms: u64) -> Result<(), String> {
        if !self.has_active_source.load(Ordering::SeqCst) {
            self.pending_resume_ms.store(position_ms, Ordering::SeqCst);
            self.last_known_pos_ms.store(position_ms, Ordering::SeqCst);
            return Ok(());
        }
        self.engine.seek(position_ms).await?;
        self.last_known_pos_ms.store(position_ms, Ordering::SeqCst);
        Ok(())
    }

    /// 调整音量/静音（精准音量联动：仅由播放态拉至 0 触发的自动暂停，在拉高音量时自动恢复；手动暂停或音频避让暂停期不误播）
    pub async fn set_volume(&self, volume: f64) -> Result<(), String> {
        let prev_vol = self.engine.get_user_volume().await;
        let clamped = volume.clamp(0.0, 1.0);
        self.engine.set_volume(clamped).await?;
        if clamped <= 0.0001 {
            let was_actively_playing = self.desired_playing.load(Ordering::SeqCst)
                || self.engine.get_progress().await.is_playing;
            let was_ext_auto_paused = self.external_audio_ctrl.auto_paused.load(Ordering::SeqCst);
            if was_actively_playing || was_ext_auto_paused {
                let _ = self.pause().await;
                if was_actively_playing && !was_ext_auto_paused {
                    self.paused_by_zero_volume.store(true, Ordering::SeqCst);
                }
            }
        } else if prev_vol <= 0.0001
            && self.paused_by_zero_volume.swap(false, Ordering::SeqCst)
        {
            let _ = self.resume_or_play().await;
        }
        Ok(())
    }

    pub async fn set_quality(&self, quality: &str) -> Result<(), String> {
        let normalized = match quality {
            "128" | "320" | "flac" => quality.to_string(),
            _ => "320".to_string(),
        };
        let prev = {
            let mut q = self.current_quality.lock().await;
            let old = q.clone();
            *q = normalized.clone();
            old
        };
        self.db.set_setting("audio_quality", &normalized)?;

        // 若当前已有激活音频源且切换了新音质，立即以新音质重新换链并无缝 Seek 到原进度
        if prev != normalized && self.has_active_source.load(Ordering::SeqCst) {
            let current_opt = {
                let q = self.queue.lock().await;
                q.get_current_track()
            };
            if let Some(track) = current_opt {
                let progress = self.engine.get_progress().await;
                let keep_playing = progress.is_playing || self.desired_playing.load(Ordering::SeqCst);
                self.load_and_play_internal(track, progress.position_ms, keep_playing)
                    .await?;
            }
        }
        Ok(())
    }

    /// 播放单曲（显式触发播放动作：退出 FM 模式，若不在队列则插入队列并立即开始播放）
    pub async fn play_track(&self, track: Track) -> Result<(), String> {
        {
            let mut fm = self.fm.lock().await;
            fm.active = false;
        }
        {
            let mut q = self.queue.lock().await;
            q.select_or_insert(track.clone());
        }
        self.queue_dirty.store(true, Ordering::SeqCst);
        self.paused_by_zero_volume.store(false, Ordering::SeqCst);
        self.clear_external_auto_pause(true);
        self.set_desired_playing(true);
        self.consecutive_failures.store(0, Ordering::SeqCst);
        self.load_and_play_internal(track, 0, true).await
    }

    /// 按队列索引跳转（显式触发播放动作：立即开始播放选中曲目）
    pub async fn play_at_index(&self, index: usize) -> Result<(), String> {
        let target = {
            let mut q = self.queue.lock().await;
            q.set_current_index(Some(index));
            q.get_current_track()
        };
        if let Some(track) = target {
            self.paused_by_zero_volume.store(false, Ordering::SeqCst);
            self.clear_external_auto_pause(true);
            self.set_desired_playing(true);
            self.consecutive_failures.store(0, Ordering::SeqCst);
            self.load_and_play_internal(track, 0, true).await
        } else {
            Err("无效的队列索引".to_string())
        }
    }

    fn build_quality_rotation(preferred: &str) -> [&'static str; 3] {
        match preferred {
            "flac" => ["flac", "320", "128"],
            "320" => ["320", "128", "flac"],
            _ => ["128", "320", "flac"],
        }
    }

    /// 核心非递归切歌、三级音质 × 各重试 2 次自动轮转与连续 5 首熔断循环（需求 #11, #12 + 架构红线六.1 ~ 六.3）
    pub(super) async fn load_and_play_internal(
        &self,
        initial_track: Track,
        initial_seek_ms: u64,
        keep_playing: bool,
    ) -> Result<(), String> {
        let cancel_token = self.next_switch_token().await;
        let mut candidate = initial_track;
        let mut seek_after_load = initial_seek_ms;
        self.set_desired_playing(keep_playing);

        loop {
            if cancel_token.is_cancelled() {
                return Ok(());
            }

            let preferred_quality = self.current_quality.lock().await.clone();
            let quality_chain = Self::build_quality_rotation(&preferred_quality);

            log_debug(&format!(
                "按需实时换链曲目: {} - {} ({}, 首选音质: {})",
                candidate.name, candidate.singer, candidate.hash, preferred_quality
            ));

            // 先查询 `/v2/get_res_privilege/lite` 提取 128K MP3 / 320K MP3 / FLAC 各自独立的音源 hash
            let priv_hashes = self
                .kugou
                .get_privilege_hash_map(
                    &candidate.hash,
                    candidate.album_id.as_deref(),
                    Some(cancel_token.clone()),
                )
                .await;

            if cancel_token.is_cancelled() {
                return Ok(());
            }

            let target_vol = self.engine.get_user_volume().await;
            let want_play_before = self.desired_playing.load(Ordering::SeqCst);

            if !want_play_before {
                self.engine.ramp_raw_volume(0.0, 0.0, 10).await;
            } else if self.has_active_source.load(Ordering::SeqCst) {
                self.engine.ramp_raw_volume(target_vol, 0.0, 140).await;
            }

            let mut loaded = false;
            let mut active_stream_url = None;
            let mut remaining_backups = VecDeque::new();

            // 外层遍历全部 3 种歌曲品质；内层每个品质执行「初次尝试 + 失败重试 2 次」
            'quality_loop: for (q_idx, &q) in quality_chain.iter().enumerate() {
                if cancel_token.is_cancelled() {
                    return Ok(());
                }

                if q_idx > 0 {
                    log_warn(&format!(
                        "曲目《{}》前一音质重试未果，自动切换至品质 {} 继续尝试",
                        candidate.name, q
                    ));
                }

                let target_hash = priv_hashes
                    .get(q)
                    .cloned()
                    .unwrap_or_else(|| candidate.hash.clone());

                for retry in 0..=2usize {
                    if cancel_token.is_cancelled() {
                        return Ok(());
                    }

                    if retry > 0 {
                        log_warn(&format!(
                            "曲目《{}》品质 {} 播放失败，正在进行第 {retry}/2 次重试...",
                            candidate.name, q
                        ));
                        if retry == 2 {
                            self.kugou.set_verify_auth("").await;
                        }
                        tokio::select! {
                            _ = tokio::time::sleep(Duration::from_millis(200)) => {}
                            _ = cancel_token.cancelled() => {
                                return Ok(());
                            }
                        }
                    }

                    let urls_res = self
                        .kugou
                        .get_song_urls_for_quality(
                            &target_hash,
                            candidate.album_id.as_deref(),
                            candidate.album_audio_id,
                            q,
                            Some(cancel_token.clone()),
                        )
                        .await;

                    if cancel_token.is_cancelled() {
                        return Ok(());
                    }

                    if let Ok(url_list) = urls_res {
                        let mut deque: VecDeque<String> = url_list.into_iter().collect();
                        while let Some(stream_url) = deque.pop_front() {
                            let cur_should_play = self.desired_playing.load(Ordering::SeqCst);
                            if self
                                .engine
                                .load_uri_and_verify(&stream_url, cur_should_play, Some(&cancel_token))
                                .await
                                .is_ok()
                            {
                                loaded = true;
                                active_stream_url = Some(stream_url);
                                remaining_backups = deque;
                                break 'quality_loop;
                            }
                            if cancel_token.is_cancelled() {
                                return Ok(());
                            }
                        }
                    }
                }
            }

            if loaded {
                if cancel_token.is_cancelled() {
                    return Ok(());
                }
                let final_should_play = self.desired_playing.load(Ordering::SeqCst);
                if !final_should_play {
                    let _ = self.engine.pause().await;
                }
                if seek_after_load > 0 || !final_should_play {
                    let _ = self.engine.seek(seek_after_load).await;
                }

                if final_should_play {
                    self.engine.ramp_raw_volume(0.0, target_vol, 180).await;
                } else {
                    let _ = self.engine.set_volume(target_vol).await;
                }

                self.has_active_source.store(true, Ordering::SeqCst);
                self.consecutive_failures.store(0, Ordering::SeqCst);
                self.pending_resume_ms.store(0, Ordering::SeqCst);
                self.last_known_pos_ms
                    .store(seek_after_load, Ordering::SeqCst);

                {
                    let mut rt = self.runtime.lock().await;
                    rt.track = Some(candidate.clone());
                    rt.active_url = active_stream_url;
                    rt.backup_urls = remaining_backups;
                    rt.reauth_attempted = false;
                }

                // 若当前处于 FM 模式，更新预览曲目并记录已播哈希
                {
                    let mut fm = self.fm.lock().await;
                    if fm.active {
                        fm.preview_track = Some(candidate.clone());
                        fm.remember_hash(&candidate.hash);
                    }
                }

                #[cfg(windows)]
                {
                    let _ = SmtcManager::update_metadata(
                        self.engine.raw_player(),
                        &candidate.name,
                        &candidate.singer,
                        candidate.cover_url.as_deref(),
                    );
                    SmtcManager::update_playback_status(
                        self.engine.raw_player(),
                        final_should_play,
                    );
                }

                // 异步写入历史、补齐缺失封面、缓存托盘 40x40 缩略图、上报云端听歌记录与低频快照
                let db = Arc::clone(&self.db);
                let kugou_meta = Arc::clone(&self.kugou);
                let queue_meta = Arc::clone(&self.queue);
                let queue_dirty_meta = Arc::clone(&self.queue_dirty);
                let engine_meta = Arc::clone(&self.engine);
                let tray_cover_meta = Arc::clone(&self.tray_cover_bgra);
                let hist_track = candidate.clone();
                tokio::spawn(async move {
                    let mut final_cover = hist_track.cover_url.clone();
                    if final_cover.as_deref().unwrap_or("").is_empty() {
                        if let Ok(Some(fetched_cover)) =
                            kugou_meta.get_audio_metadata(&hist_track.hash).await
                        {
                            {
                                let mut q = queue_meta.lock().await;
                                q.update_track_cover(&hist_track.hash, &fetched_cover);
                                queue_dirty_meta.store(true, Ordering::SeqCst);
                            }
                            #[cfg(windows)]
                            {
                                let _ = SmtcManager::update_metadata(
                                    engine_meta.raw_player(),
                                    &hist_track.name,
                                    &hist_track.singer,
                                    Some(fetched_cover.as_str()),
                                );
                            }
                            final_cover = Some(fetched_cover);
                        }
                    }

                    if let Some(ref url) = final_cover {
                        if !url.is_empty() {
                            if let Some(bgra) = kugou_meta.fetch_cover_bgra_thumb(url, 40).await {
                                let mut cg = tray_cover_meta.lock().await;
                                *cg = Some((hist_track.hash.clone(), bgra));
                            }
                        }
                    } else {
                        let mut cg = tray_cover_meta.lock().await;
                        *cg = None;
                    }

                    let _ = db.record_history(
                        &hist_track.hash,
                        &hist_track.name,
                        &hist_track.singer,
                        hist_track.album_id.as_deref(),
                        hist_track.album_audio_id,
                        hist_track.duration,
                        final_cover.as_deref(),
                    );

                    if let Some(mxid) = hist_track.album_audio_id {
                        if mxid > 0 {
                            let _ = kugou_meta.upload_play_history(mxid).await;
                        }
                    }
                });
                self.persist_snapshot_now().await;
                return Ok(());
            }

            // 全部 3 种品质均重试 2 次后仍不能播放：先检查是否已被暂停，若仍在播放意图内则递增失败计数并检查 5 次熔断红线
            let _ = self.engine.set_volume(target_vol).await;
            if !self.desired_playing.load(Ordering::SeqCst) {
                return Ok(());
            }
            let fails = self.consecutive_failures.fetch_add(1, Ordering::SeqCst) + 1;
            if fails >= 5 {
                let msg = "已连续 5 首歌曲全部品质重试均失败，已触发熔断停止自动切歌";
                log_error(msg);
                self.emit_toast(msg).await;
                self.set_desired_playing(false);
                let _ = self.engine.pause().await;
                #[cfg(windows)]
                SmtcManager::update_playback_status(self.engine.raw_player(), false);
                return Err(msg.to_string());
            }

            self.emit_toast(&format!(
                "《{}》各音质重试均不可播，已自动跳过 ({fails}/5)",
                candidate.name
            ))
            .await;

            // FM 模式下临近队尾先自动续拉，确保跳过不可播曲目时不回绕重播
            let fm_active = self.fm.lock().await.active;
            if fm_active {
                let _ = self.replenish_fm_if_needed(true, Some(&candidate.hash), 0, false).await;
            }

            // 根据当前播放规则取下一首继续循环尝试（无异步递归）
            let next_opt = {
                let mut q = self.queue.lock().await;
                if fm_active {
                    let next_idx = q.get_current_index().map(|i| i + 1).unwrap_or(0);
                    if next_idx < q.len() {
                        q.set_current_index(Some(next_idx));
                        q.get_current_track()
                    } else {
                        q.next_on_skip()
                    }
                } else {
                    q.next_on_skip()
                }
            };

            match next_opt {
                Some(next_t) if next_t.hash != candidate.hash => {
                    candidate = next_t;
                    seek_after_load = 0;
                }
                _ => {
                    self.set_desired_playing(false);
                    let _ = self.engine.pause().await;
                    return Err("当前曲目无法播放且队列无更多可切换歌曲".to_string());
                }
            }
        }
    }

    pub(super) async fn handle_media_ended(&self) {
        let fm_active = self.fm.lock().await.active;
        let ended_track = {
            let q = self.queue.lock().await;
            q.get_current_track()
        };

        if fm_active {
            let (curr_idx, len, mode) = {
                let q = self.queue.lock().await;
                (q.get_current_index(), q.len(), q.get_mode())
            };

            if mode == PlaybackMode::Single {
                if let Some(track) = ended_track {
                    let _ = self.load_and_play_internal(track, 0, true).await;
                }
                return;
            }

            let at_tail = match curr_idx {
                Some(i) => i + 1 >= len,
                None => true,
            };
            let remain = match curr_idx {
                Some(i) if len > i + 1 => (len - 1 - i) as u32,
                _ => 0,
            };

            if at_tail {
                // 已播完本批最后一首：同步拉取下一批新歌并追加，杜绝循环重播这 5 首
                let _ = self
                    .replenish_fm_if_needed(
                        true,
                        ended_track.as_ref().map(|t| t.hash.as_str()),
                        ended_track.as_ref().map(|t| t.duration as u64).unwrap_or(0),
                        true,
                    )
                    .await;
            } else if remain <= 2 {
                // 临近队尾：提前追加下一批新歌，保证无缝续播
                let _ = self
                    .replenish_fm_if_needed(
                        false,
                        ended_track.as_ref().map(|t| t.hash.as_str()),
                        ended_track.as_ref().map(|t| t.duration as u64).unwrap_or(0),
                        true,
                    )
                    .await;
            }

            let next_track = {
                let mut q = self.queue.lock().await;
                let target_idx = curr_idx.map(|i| i + 1).unwrap_or(0);
                if target_idx < q.len() {
                    q.set_current_index(Some(target_idx));
                    q.get_current_track()
                } else {
                    q.next_on_ended()
                }
            };

            if let Some(track) = next_track {
                let _ = self.load_and_play_internal(track, 0, true).await;
            } else {
                self.set_desired_playing(false);
                let _ = self.engine.pause().await;
                #[cfg(windows)]
                SmtcManager::update_playback_status(self.engine.raw_player(), false);
                self.persist_snapshot_now().await;
            }
            return;
        }

        let next_track = {
            let mut q = self.queue.lock().await;
            q.next_on_ended()
        };

        if let Some(track) = next_track {
            let _ = self.load_and_play_internal(track, 0, true).await;
        } else {
            log_info("顺序播放队列已到达末尾");
            self.set_desired_playing(false);
            let _ = self.engine.pause().await;
            #[cfg(windows)]
            SmtcManager::update_playback_status(self.engine.raw_player(), false);
            self.persist_snapshot_now().await;
        }
    }

    /// 架构红线（六.3）：主链失败切 backup_url + Seek；403 签名过期自动重签换链 + Seek 断点续播；严格尊重用户暂停意图
    pub(super) async fn handle_media_failed(&self, reason: String) {
        // 若用户指定了音频输出设备，先检查该设备是否已断开/离线；若是硬件断开导致的流中断，立即暂停并释放失效拓扑等待重连
        if let Some(target_id) = self.watched_device_id.lock().await.clone() {
            if !self.watched_device_online.load(Ordering::SeqCst)
                || !DeviceManager::is_device_online(&target_id).await
            {
                self.watched_device_online.store(false, Ordering::SeqCst);
                log_info(&format!(
                    "媒体流中断源于指定输出设备已断开 ({target_id})，立即暂停播放并等待重连"
                ));
                self.invalidate_device_topology_and_pause().await;
                return;
            }
        }

        let resume_ms = self.last_known_pos_ms.load(Ordering::SeqCst);
        if !self.desired_playing.load(Ordering::SeqCst) {
            // 用户已手动暂停或休眠前处于暂停态：仅保存断点并标记当前源失效，绝不擅自起播
            self.pending_resume_ms.store(resume_ms, Ordering::SeqCst);
            self.has_active_source.store(false, Ordering::SeqCst);
            log_warn(&format!(
                "暂停态收到延迟媒体流中断 ({reason})，已保留断点 {resume_ms}ms 等待下次手动恢复"
            ));
            return;
        }

        log_warn(&format!(
            "检测到媒体流中断 ({reason})，尝试在 {resume_ms}ms 处执行无缝容灾恢复..."
        ));

        // 第 1 级容灾：绑定取消令牌依次尝试全部备用 CDN 地址，并定位到中断进度
        let cancel_token = self.next_switch_token().await;
        loop {
            if cancel_token.is_cancelled() || !self.desired_playing.load(Ordering::SeqCst) {
                return;
            }
            let backup_opt = {
                let mut rt = self.runtime.lock().await;
                rt.backup_urls.pop_front()
            };
            let Some(backup_url) = backup_opt else {
                break;
            };
            let want_play = self.desired_playing.load(Ordering::SeqCst);
            if self
                .engine
                .load_uri_and_verify(&backup_url, want_play, Some(&cancel_token))
                .await
                .is_ok()
            {
                if cancel_token.is_cancelled() {
                    return;
                }
                if resume_ms > 0 {
                    let _ = self.engine.seek(resume_ms).await;
                }
                let final_play = self.desired_playing.load(Ordering::SeqCst);
                if !final_play {
                    let _ = self.engine.pause().await;
                }
                let target_vol = self.engine.get_user_volume().await;
                let _ = self.engine.set_volume(target_vol).await;
                {
                    let mut rt = self.runtime.lock().await;
                    rt.active_url = Some(backup_url);
                }
                #[cfg(windows)]
                SmtcManager::update_playback_status(self.engine.raw_player(), final_play);
                log_info("已无缝切换至备用 backup_url 恢复播放");
                return;
            }
        }

        if cancel_token.is_cancelled() || !self.desired_playing.load(Ordering::SeqCst) {
            return;
        }

        // 第 2 级容灾：主链与全部备链均失败（如暂停过久同批次 URL 403 签名过期），清空短期授权并重新换链断点续播
        let need_reauth_track = {
            let mut rt = self.runtime.lock().await;
            if !rt.reauth_attempted {
                rt.reauth_attempted = true;
                rt.track.clone()
            } else {
                None
            }
        };

        if let Some(track) = need_reauth_track {
            self.kugou.set_verify_auth("").await;
            let want_play = self.desired_playing.load(Ordering::SeqCst);
            if !want_play {
                self.pending_resume_ms.store(resume_ms, Ordering::SeqCst);
                self.has_active_source.store(false, Ordering::SeqCst);
                return;
            }
            if self
                .load_and_play_internal(track, resume_ms, want_play)
                .await
                .is_ok()
            {
                log_info("已通过重新签名换链从断点恢复播放");
            }
            return;
        }

        // 第 3 级容灾：该曲目彻底不可用，计入连续失败并按播放规则跳到下一首（满 5 次熔断）
        let fails = self.consecutive_failures.fetch_add(1, Ordering::SeqCst) + 1;
        if fails >= 5 {
            let msg = "连续 5 首歌曲播放失败，已触发熔断停止自动切歌";
            log_error(msg);
            self.emit_toast(msg).await;
            self.set_desired_playing(false);
            let _ = self.engine.pause().await;
            #[cfg(windows)]
            SmtcManager::update_playback_status(self.engine.raw_player(), false);
            return;
        }

        let fm_active = self.fm.lock().await.active;
        if fm_active {
            let curr_hash = self.queue.lock().await.get_current_track().map(|t| t.hash);
            let _ = self
                .replenish_fm_if_needed(true, curr_hash.as_deref(), resume_ms / 1000, false)
                .await;
        }

        let next_opt = {
            let mut q = self.queue.lock().await;
            q.next_on_skip()
        };
        let want_play = self.desired_playing.load(Ordering::SeqCst);
        if let Some(next_t) = next_opt {
            if want_play {
                let _ = self.load_and_play_internal(next_t, 0, true).await;
            }
        }
    }

    pub async fn next(&self) -> Result<(), String> {
        let should_play = self.desired_playing.load(Ordering::SeqCst)
            || self.engine.get_progress().await.is_playing;
        self.clear_external_auto_pause(should_play);

        let fm_active = self.fm.lock().await.active;
        if fm_active {
            let (curr_idx, len, curr_track) = {
                let q = self.queue.lock().await;
                (q.get_current_index(), q.len(), q.get_current_track())
            };
            let at_tail = match curr_idx {
                Some(i) => i + 1 >= len,
                None => true,
            };
            let remain = match curr_idx {
                Some(i) if len > i + 1 => (len - 1 - i) as u32,
                _ => 0,
            };
            let pos_sec = self.engine.get_progress().await.position_ms / 1000;
            if at_tail || remain <= 2 {
                let _ = self
                    .replenish_fm_if_needed(
                        at_tail,
                        curr_track.as_ref().map(|t| t.hash.as_str()),
                        pos_sec,
                        false,
                    )
                    .await;
            }
            let next_track = {
                let mut q = self.queue.lock().await;
                let target_idx = curr_idx.map(|i| i + 1).unwrap_or(0);
                if target_idx < q.len() {
                    q.set_current_index(Some(target_idx));
                    q.get_current_track()
                } else {
                    q.next_manual()
                }
            };
            return if let Some(track) = next_track {
                self.load_and_play_internal(track, 0, should_play).await
            } else {
                self.pause().await
            };
        }

        let next_track = {
            let mut q = self.queue.lock().await;
            q.next_manual()
        };

        if let Some(track) = next_track {
            self.load_and_play_internal(track, 0, should_play).await
        } else {
            self.pause().await
        }
    }

    pub async fn previous(&self) -> Result<(), String> {
        let should_play = self.desired_playing.load(Ordering::SeqCst)
            || self.engine.get_progress().await.is_playing;
        self.clear_external_auto_pause(should_play);
        let prev_track = {
            let mut q = self.queue.lock().await;
            q.previous_track()
        };

        if let Some(track) = prev_track {
            self.load_and_play_internal(track, 0, should_play).await
        } else {
            Ok(())
        }
    }

}
