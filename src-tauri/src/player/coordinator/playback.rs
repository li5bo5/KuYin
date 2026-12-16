use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use crate::audio::DeviceManager;
use crate::platform::smtc::SmtcManager;
use crate::storage::{log_debug, log_error, log_info, log_warn};

use super::super::model::{PlaybackMode, Track};
use super::PlaybackCoordinator;

enum FmAdvanceKind {
    Ended,
    Manual,
    Skip,
}

impl PlaybackCoordinator {
    pub async fn resume_or_play(&self) -> Result<(), String> {
        self.paused_by_zero_volume.store(false, Ordering::SeqCst);
        self.clear_external_auto_pause(true);
        self.set_desired_playing(true);
        if self.has_active_source.load(Ordering::SeqCst) {
            let target_vol = self.engine.get_user_volume().await;
            let _ = self.engine.set_volume(target_vol).await;
            self.engine.play().await?;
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
        SmtcManager::update_playback_status(self.engine.raw_player(), false);
        self.persist_snapshot_now().await;
        Ok(())
    }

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

    pub(super) fn prepare_fresh_playback(&self) {
        self.consecutive_failures.store(0, Ordering::SeqCst);
        self.paused_by_zero_volume.store(false, Ordering::SeqCst);
        self.clear_external_auto_pause(true);
        self.set_desired_playing(true);
    }

    async fn record_failure_or_trip(&self, trip_msg: &str) -> Option<u32> {
        let fails = self.consecutive_failures.fetch_add(1, Ordering::SeqCst) + 1;
        if fails >= 5 {
            log_error(trip_msg);
            self.emit_toast(trip_msg);
            self.set_desired_playing(false);
            let _ = self.engine.pause().await;
            SmtcManager::update_playback_status(self.engine.raw_player(), false);
            return None;
        }
        Some(fails)
    }

    async fn resolve_next_track(
        &self,
        kind: FmAdvanceKind,
        last_hash_override: Option<&str>,
        playtime_sec: Option<u64>,
        is_overplay: bool,
    ) -> Option<Track> {
        let fm_active = self.fm.lock().await.active;
        if fm_active {
            let (curr_idx, len, mode, curr_track) = {
                let q = self.queue.lock().await;
                (
                    q.get_current_index(),
                    q.len(),
                    q.get_mode(),
                    q.get_current_track(),
                )
            };

            if matches!(kind, FmAdvanceKind::Ended) && mode == PlaybackMode::Single {
                return curr_track;
            }

            let hash_owned = last_hash_override
                .map(str::to_string)
                .or_else(|| curr_track.as_ref().map(|t| t.hash.clone()));

            let pt_sec = match playtime_sec {
                Some(s) => s,
                None => match kind {
                    FmAdvanceKind::Ended => {
                        curr_track.as_ref().map(|t| t.duration as u64).unwrap_or(0)
                    }
                    FmAdvanceKind::Manual => self.engine.get_progress().await.position_ms / 1000,
                    FmAdvanceKind::Skip => 0,
                },
            };

            if matches!(kind, FmAdvanceKind::Skip) {
                let _ = self
                    .replenish_fm_if_needed(true, hash_owned.as_deref(), pt_sec, is_overplay)
                    .await;
            } else {
                let at_tail = match curr_idx {
                    Some(i) => i + 1 >= len,
                    None => true,
                };
                let remain = match curr_idx {
                    Some(i) if len > i + 1 => (len - 1 - i) as u32,
                    _ => 0,
                };
                if at_tail || remain <= 2 {
                    let _ = self
                        .replenish_fm_if_needed(
                            at_tail,
                            hash_owned.as_deref(),
                            pt_sec,
                            is_overplay,
                        )
                        .await;
                }
            }

            return self.advance_fm_next_track(kind).await;
        }

        let mut q = self.queue.lock().await;
        match kind {
            FmAdvanceKind::Ended => q.next_on_ended(),
            FmAdvanceKind::Manual => q.next_manual(),
            FmAdvanceKind::Skip => q.next_on_skip(),
        }
    }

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
        self.prepare_fresh_playback();
        self.load_and_play_internal(track, 0, true).await
    }

    pub async fn play_at_index(&self, index: usize) -> Result<(), String> {
        let target = {
            let mut q = self.queue.lock().await;
            q.set_current_index(Some(index));
            q.get_current_track()
        };
        if let Some(track) = target {
            self.prepare_fresh_playback();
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
                self.engine.mute_raw_volume();
            } else if self.has_active_source.load(Ordering::SeqCst) {
                self.engine.ramp_raw_volume(target_vol, 0.0, 140).await;
            }

            let mut loaded = false;
            let mut active_stream_url = None;
            let mut remaining_backups = VecDeque::new();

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

                {
                    let mut fm = self.fm.lock().await;
                    if fm.active {
                        fm.preview_track = Some(candidate.clone());
                        fm.remember_hash(&candidate.hash);
                    }
                }

                let _ = SmtcManager::update_metadata(
                    self.engine.raw_player(),
                    &candidate.name,
                    &candidate.singer,
                    candidate.cover_url.as_deref(),
                );
                SmtcManager::update_playback_status(self.engine.raw_player(), final_should_play);

                let db = Arc::clone(&self.db);
                let kugou_meta = Arc::clone(&self.kugou);
                let queue_meta = Arc::clone(&self.queue);
                let queue_dirty_meta = Arc::clone(&self.queue_dirty);
                let engine_meta = Arc::clone(&self.engine);
                let tray_cover_meta = Arc::clone(&self.tray_cover_bgra);
                let meta_cancel = cancel_token.clone();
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
                            if !meta_cancel.is_cancelled() {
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

                    if !meta_cancel.is_cancelled() {
                        if let Some(ref url) = final_cover {
                            if !url.is_empty() {
                                if let Some(bgra) = kugou_meta.fetch_cover_bgra_thumb(url, 40).await
                                {
                                    if !meta_cancel.is_cancelled() {
                                        let mut cg = tray_cover_meta.lock().await;
                                        *cg = Some((hist_track.hash.clone(), bgra));
                                    }
                                }
                            }
                        } else {
                            let mut cg = tray_cover_meta.lock().await;
                            *cg = None;
                        }
                    }

                    let _ = db.record_history(&hist_track, final_cover.as_deref());

                    if let Some(mxid) = hist_track.album_audio_id {
                        if mxid > 0 {
                            let _ = kugou_meta.upload_play_history(mxid).await;
                        }
                    }
                });
                self.persist_snapshot_now().await;
                return Ok(());
            }

            let _ = self.engine.set_volume(target_vol).await;
            if !self.desired_playing.load(Ordering::SeqCst) {
                return Ok(());
            }
            let trip_msg = "已连续 5 首歌曲全部品质重试均失败，已触发熔断停止自动切歌";
            let Some(fails) = self.record_failure_or_trip(trip_msg).await else {
                return Err(trip_msg.to_string());
            };

            self.emit_toast(&format!(
                "《{}》各音质重试均不可播，已自动跳过 ({fails}/5)",
                candidate.name
            ));

            let next_opt = self
                .resolve_next_track(FmAdvanceKind::Skip, Some(&candidate.hash), Some(0), false)
                .await;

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
        let next_track = self
            .resolve_next_track(FmAdvanceKind::Ended, None, None, true)
            .await;

        if let Some(track) = next_track {
            let _ = self.load_and_play_internal(track, 0, true).await;
        } else {
            if !self.fm.lock().await.active {
                log_info("顺序播放队列已到达末尾");
            }
            self.set_desired_playing(false);
            let _ = self.engine.pause().await;
            SmtcManager::update_playback_status(self.engine.raw_player(), false);
            self.persist_snapshot_now().await;
        }
    }

    pub(super) async fn handle_media_failed(&self, reason: String) {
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
                SmtcManager::update_playback_status(self.engine.raw_player(), final_play);
                log_info("已无缝切换至备用 backup_url 恢复播放");
                return;
            }
        }

        if cancel_token.is_cancelled() || !self.desired_playing.load(Ordering::SeqCst) {
            return;
        }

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

        if self
            .record_failure_or_trip("连续 5 首歌曲播放失败，已触发熔断停止自动切歌")
            .await
            .is_none()
        {
            return;
        }

        let next_opt = self
            .resolve_next_track(FmAdvanceKind::Skip, None, Some(resume_ms / 1000), false)
            .await;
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

        let next_track = self
            .resolve_next_track(FmAdvanceKind::Manual, None, None, false)
            .await;

        if let Some(track) = next_track {
            self.load_and_play_internal(track, 0, should_play).await
        } else {
            self.pause().await
        }
    }

    async fn advance_fm_next_track(&self, kind: FmAdvanceKind) -> Option<Track> {
        let mut q = self.queue.lock().await;
        // 必须在 replenish_fm_if_needed / trim_played_head 完成后读取最新 current_index
        let target_idx = q.get_current_index().map(|i| i + 1).unwrap_or(0);
        if target_idx < q.len() {
            q.set_current_index(Some(target_idx));
            q.get_current_track()
        } else {
            match kind {
                FmAdvanceKind::Ended => q.next_on_ended(),
                FmAdvanceKind::Manual => q.next_manual(),
                FmAdvanceKind::Skip => q.next_on_skip(),
            }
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
