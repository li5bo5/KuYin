use std::sync::atomic::Ordering;
use std::time::Duration;

use crate::audio::{DeviceManager, DeviceWatchEvent};
use crate::platform::smtc::SmtcManager;
use crate::storage::log_info;

use super::PlaybackCoordinator;

impl PlaybackCoordinator {
    /// 根据播放意图与自动避让态同步外部音频监控的活跃状态（非活跃时彻底休眠，0% CPU）
    pub(super) fn sync_external_audio_monitor(&self) {
        let should = self.desired_playing.load(Ordering::SeqCst)
            || self.external_audio_ctrl.auto_paused.load(Ordering::SeqCst);
        let prev = self
            .external_audio_ctrl
            .should_monitor
            .swap(should, Ordering::SeqCst);
        if should && !prev {
            self.external_audio_ctrl.wake();
        }
    }

    pub(super) fn set_desired_playing(&self, playing: bool) {
        self.desired_playing.store(playing, Ordering::SeqCst);
        self.sync_external_audio_monitor();
    }

    /// 清除外部音频自动暂停标记；若用户是在自动暂停期间主动按播放，则本轮外部发声结束前不再抢暂停
    pub(super) fn clear_external_auto_pause(&self, suppress_if_was_auto_paused: bool) {
        let was_auto = self
            .external_audio_ctrl
            .auto_paused
            .swap(false, Ordering::SeqCst);
        if suppress_if_was_auto_paused {
            if was_auto {
                self.external_audio_ctrl
                    .suppress_until_silent
                    .store(true, Ordering::SeqCst);
            }
        } else {
            self.external_audio_ctrl
                .suppress_until_silent
                .store(false, Ordering::SeqCst);
        }
        self.sync_external_audio_monitor();
    }

    /// 切换「其他软件发声时自动暂停并延迟恢复」开关并持久化至 SQLite
    pub fn set_auto_pause_on_other_audio(&self, enabled: bool) -> Result<(), String> {
        self.db
            .set_setting("auto_pause_on_other_audio", if enabled { "1" } else { "0" })?;
        self.external_audio_ctrl
            .enabled
            .store(enabled, Ordering::SeqCst);
        if !enabled {
            self.external_audio_ctrl
                .auto_paused
                .store(false, Ordering::SeqCst);
            self.external_audio_ctrl
                .suppress_until_silent
                .store(false, Ordering::SeqCst);
        }
        self.sync_external_audio_monitor();
        if enabled {
            self.external_audio_ctrl.wake();
        }
        log_info(&format!(
            "已{}「其他软件发声自动暂停与延迟恢复」",
            if enabled { "开启" } else { "关闭" }
        ));
        Ok(())
    }

    /// 其他软件持续发声超过防抖阈值：平滑淡出暂停，并保留恢复标记等待对方静音后自动续播
    pub(super) async fn handle_external_audio_started(&self) {
        if !self.external_audio_ctrl.enabled.load(Ordering::SeqCst)
            || self.external_audio_ctrl.auto_paused.load(Ordering::SeqCst)
            || !self.desired_playing.load(Ordering::SeqCst)
        {
            return;
        }
        let progress = self.engine.get_progress().await;

        // 先置 auto_paused 再置 desired_playing，确保 should_monitor 无缝保持为 true 不中断监控线程
        self.external_audio_ctrl
            .auto_paused
            .store(true, Ordering::SeqCst);
        self.set_desired_playing(false);
        if progress.position_ms > 0 {
            self.last_known_pos_ms
                .store(progress.position_ms, Ordering::SeqCst);
        }

        let target_vol = self.engine.get_user_volume().await;
        if progress.is_playing {
            self.engine.ramp_raw_volume(target_vol, 0.0, 100).await;

            // 淡出期间若用户主动恢复或关闭了开关，立即还原音量并放弃自动暂停
            if !self.external_audio_ctrl.auto_paused.load(Ordering::SeqCst)
                || self.desired_playing.load(Ordering::SeqCst)
            {
                let _ = self.engine.set_volume(target_vol).await;
                return;
            }
        }

        if self.has_active_source.load(Ordering::SeqCst) {
            let _ = self.engine.pause().await;
        }
        // 暂停后立即恢复底层 MediaPlayer 音量设定，确保后续任意恢复路径音量准确无损
        let _ = self.engine.set_volume(target_vol).await;
        #[cfg(windows)]
        SmtcManager::update_playback_status(self.engine.raw_player(), false);
        self.persist_snapshot_now().await;
        log_info("检测到其他软件持续播放音频，已自动淡出暂停并在对方停止后恢复");
    }

    /// 其他软件彻底安静达到延迟恢复门槛：若仍由自动避让暂停，则平滑淡入自动恢复播放
    pub(super) async fn handle_external_audio_stopped(&self) {
        if !self.external_audio_ctrl.enabled.load(Ordering::SeqCst) {
            self.external_audio_ctrl
                .auto_paused
                .store(false, Ordering::SeqCst);
            self.sync_external_audio_monitor();
            return;
        }
        if !self
            .external_audio_ctrl
            .auto_paused
            .swap(false, Ordering::SeqCst)
        {
            return;
        }

        // 若用户绑定了指定输出设备且该设备当前处于离线态，则不强行恢复
        let has_watched = self.watched_device_id.lock().await.is_some();
        if has_watched && !self.watched_device_online.load(Ordering::SeqCst) {
            self.sync_external_audio_monitor();
            return;
        }

        if self.has_active_source.load(Ordering::SeqCst) {
            self.set_desired_playing(true);
            let target_vol = self.engine.get_user_volume().await;
            self.engine.ramp_raw_volume(0.0, 0.0, 10).await;
            if self.engine.play().await.is_ok() {
                #[cfg(windows)]
                SmtcManager::update_playback_status(self.engine.raw_player(), true);
                self.engine.ramp_raw_volume(0.0, target_vol, 160).await;
                log_info("其他软件音频已停止，已自动淡入恢复播放");
            } else {
                let _ = self.engine.set_volume(target_vol).await;
                self.set_desired_playing(false);
            }
        } else if self.resume_or_play().await.is_ok() {
            log_info("其他软件音频已停止，已自动恢复播放");
        }
        self.sync_external_audio_monitor();
    }

    /// 更新当前绑定的指定输出设备（非空时自动开启断开暂停/重连恢复；为空即跟随系统默认时自动关闭）
    pub async fn update_watched_device(&self, device_id: Option<String>) {
        let norm = device_id
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        if let Some(ref id) = norm {
            let online = DeviceManager::is_device_online(id).await;
            self.watched_device_online.store(online, Ordering::SeqCst);
        }
        if let Ok(mut dev_guard) = self.external_audio_ctrl.target_device_id.lock() {
            *dev_guard = norm.clone();
        }
        self.external_audio_ctrl
            .device_dirty
            .store(true, Ordering::SeqCst);
        let mut guard = self.watched_device_id.lock().await;
        *guard = norm;
    }

    pub(super) async fn handle_device_change(&self, events: &[DeviceWatchEvent]) {
        // 无论是否绑定特定设备，系统默认播放设备变更或插拔均需通知外部音频监控重绑 IMMDevice
        self.external_audio_ctrl
            .device_dirty
            .store(true, Ordering::SeqCst);

        let target_opt = self.watched_device_id.lock().await.clone();
        let Some(target_id) = target_opt else {
            return;
        };

        let removed_explicit = events.iter().any(|ev| match ev {
            DeviceWatchEvent::Removed(id) => id.eq_ignore_ascii_case(&target_id),
            _ => false,
        });
        let now_online = if removed_explicit {
            false
        } else {
            DeviceManager::is_device_online(&target_id).await
        };
        let was_online = self.watched_device_online.swap(now_online, Ordering::SeqCst);

        if was_online && !now_online {
            log_info(&format!(
                "检测到指定音频输出设备已断开 ({target_id})，立即暂停播放并释放旧设备拓扑"
            ));
            self.invalidate_device_topology_and_pause().await;
        } else if !was_online && now_online {
            let resume_playing = self
                .was_playing_before_disconnect
                .swap(false, Ordering::SeqCst);
            log_info(&format!(
                "检测到指定音频输出设备已重新连接 ({target_id})，等待 200ms 后重建音频拓扑 (恢复播放: {resume_playing})"
            ));
            tokio::time::sleep(Duration::from_millis(200)).await;
            #[cfg(windows)]
            {
                let _ = DeviceManager::set_audio_device(
                    self.engine.raw_player(),
                    Some(target_id),
                )
                .await;
            }
            let _ = self.rebind_stream_to_current_device(resume_playing).await;
        }
    }

    /// 设备断开时记录原播放状态、保存当前毫秒进度、暂停播放并标记旧 WASAPI 拓扑失效
    pub(super) async fn invalidate_device_topology_and_pause(&self) {
        let progress = self.engine.get_progress().await;
        let was_playing = progress.is_playing
            || self.desired_playing.load(Ordering::SeqCst)
            || self.external_audio_ctrl.auto_paused.load(Ordering::SeqCst);
        self.was_playing_before_disconnect
            .store(was_playing, Ordering::SeqCst);
        self.clear_external_auto_pause(false);
        self.set_desired_playing(false);
        let pos_ms = if self.has_active_source.load(Ordering::SeqCst) && progress.position_ms > 0 {
            progress.position_ms
        } else {
            self.last_known_pos_ms.load(Ordering::SeqCst)
        };
        self.last_known_pos_ms.store(pos_ms, Ordering::SeqCst);
        self.pending_resume_ms.store(pos_ms, Ordering::SeqCst);
        let _ = self.engine.pause().await;
        self.has_active_source.store(false, Ordering::SeqCst);
        #[cfg(windows)]
        SmtcManager::update_playback_status(self.engine.raw_player(), false);
        self.persist_snapshot_now().await;
    }

    /// 通过重新调用 SetSource (load_uri_and_verify) 强制 Media Foundation 在新输出设备上重建音频渲染拓扑，并恢复至原毫秒进度
    pub(super) async fn rebind_stream_to_current_device(&self, should_play: bool) -> Result<(), String> {
        let current = {
            let q = self.queue.lock().await;
            q.get_current_track()
        };
        let Some(track) = current else {
            return Ok(());
        };

        let resume_ms = if self.has_active_source.load(Ordering::SeqCst) {
            let p = self.engine.get_progress().await.position_ms;
            if p > 0 {
                p
            } else {
                self.last_known_pos_ms.load(Ordering::SeqCst)
            }
        } else {
            let p = self.last_known_pos_ms.load(Ordering::SeqCst);
            if p > 0 {
                p
            } else {
                self.pending_resume_ms.load(Ordering::SeqCst)
            }
        };

        let cached_url = {
            let rt = self.runtime.lock().await;
            if rt
                .track
                .as_ref()
                .map(|t| t.hash.eq_ignore_ascii_case(&track.hash))
                .unwrap_or(false)
            {
                rt.active_url.clone()
            } else {
                None
            }
        };

        if let Some(url) = cached_url {
            let target_vol = self.engine.get_user_volume().await;
            if self
                .engine
                .load_uri_and_verify(&url, should_play, None)
                .await
                .is_ok()
            {
                if resume_ms > 0 || !should_play {
                    let _ = self.engine.seek(resume_ms).await;
                }
                let _ = self.engine.set_volume(target_vol).await;
                self.has_active_source.store(true, Ordering::SeqCst);
                self.set_desired_playing(should_play);
                self.pending_resume_ms.store(0, Ordering::SeqCst);
                self.last_known_pos_ms.store(resume_ms, Ordering::SeqCst);
                #[cfg(windows)]
                SmtcManager::update_playback_status(self.engine.raw_player(), should_play);
                log_info(&format!(
                    "已在新音频输出设备上重建 MediaSource 拓扑并恢复至 {resume_ms}ms"
                ));
                return Ok(());
            }
            let _ = self.engine.set_volume(target_vol).await;
        }

        self.load_and_play_internal(track, resume_ms, should_play)
            .await
    }

    /// 用户在设置页手动切换输出设备后，若当前已有打开的音频源，立即在新设备上重建拓扑以实时切换声音输出
    pub async fn rebind_stream_after_device_switch(&self) {
        if self.has_active_source.load(Ordering::SeqCst) {
            let is_playing =
                self.engine.get_progress().await.is_playing || self.desired_playing.load(Ordering::SeqCst);
            let _ = self.rebind_stream_to_current_device(is_playing).await;
        }
    }

}
