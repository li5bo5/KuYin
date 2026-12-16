mod device_ducking;
mod fm;
mod mapper;
mod playback;
mod queue_ops;

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use tauri::{AppHandle, Emitter};
use tokio::sync::{mpsc, Mutex};
use tokio_util::sync::CancellationToken;

use crate::audio::{
    spawn_external_audio_monitor, DeviceManager, DeviceWatchEvent, EngineEvent, ExternalAudioEvent,
    ExternalAudioMonitorControl, WindowsPlaybackEngine,
};
use crate::kugou::KugouClient;
use crate::platform::smtc::{SmtcAction, SmtcManager};
use crate::storage::{log_info, Database};

use self::fm::is_fixed_fm_style;
use super::model::{FmStyleItem, PlaybackMode, PlayerSnapshot, Track};
use super::queue::PlaybackQueue;

const FM_DEFAULT_STYLE_ID: &str = "normal";
const FM_DEFAULT_STYLE_NAME: &str = "红心Radio";
const FM_DEFAULT_SLOT4_ID: &str = "fm:1320:2";
const FM_DEFAULT_SLOT4_NAME: &str = "专注";

struct ActiveTrackRuntime {
    track: Option<Track>,
    active_url: Option<String>,
    backup_urls: VecDeque<String>,
    reauth_attempted: bool,
}

struct FmSessionState {
    active: bool,
    style_id: String,
    style_name: String,
    slot4_style: FmStyleItem,
    seen_hashes: VecDeque<String>,
    fm_offset: i64,
    fetching: bool,
    preview_track: Option<Track>,
}

impl FmSessionState {
    fn remember_hash(&mut self, hash: &str) {
        let lower = hash.to_ascii_lowercase();
        if self.seen_hashes.iter().any(|h| h == &lower) {
            return;
        }
        self.seen_hashes.push_back(lower);
        while self.seen_hashes.len() > 200 {
            self.seen_hashes.pop_front();
        }
    }

    fn has_seen(&self, hash: &str) -> bool {
        let lower = hash.to_ascii_lowercase();
        self.seen_hashes.iter().any(|h| h == &lower)
    }
}

type TrayCoverCache = Option<(String, Vec<u8>)>;

pub struct PlaybackCoordinator {
    engine: Arc<WindowsPlaybackEngine>,
    kugou: Arc<KugouClient>,
    db: Arc<Database>,
    queue: Arc<Mutex<PlaybackQueue>>,
    runtime: Mutex<ActiveTrackRuntime>,
    fm: Mutex<FmSessionState>,
    switch_cancel: Mutex<Option<CancellationToken>>,
    app_handle: OnceLock<AppHandle>,
    consecutive_failures: AtomicU32,
    has_active_source: AtomicBool,
    desired_playing: AtomicBool,
    paused_by_zero_volume: AtomicBool,
    queue_dirty: Arc<AtomicBool>,
    was_playing_before_disconnect: AtomicBool,
    pending_resume_ms: AtomicU64,
    last_known_pos_ms: AtomicU64,
    current_quality: Mutex<String>,
    watched_device_id: Mutex<Option<String>>,
    watched_device_online: AtomicBool,
    tray_cover_bgra: Arc<Mutex<TrayCoverCache>>,
    external_audio_ctrl: Arc<ExternalAudioMonitorControl>,
}


impl PlaybackCoordinator {
    pub fn new(
        engine: Arc<WindowsPlaybackEngine>,
        kugou: Arc<KugouClient>,
        db: Arc<Database>,
    ) -> Self {
        let quality = db
            .get_setting("audio_quality")
            .unwrap_or_else(|| "320".to_string());
        let initial_dev = db
            .get_setting("audio_device_id")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let auto_pause_enabled = db
            .get_setting("auto_pause_on_other_audio")
            .map(|v| v != "0")
            .unwrap_or(true);

        let slot4_style = db
            .get_setting("fm_slot4_style")
            .and_then(|s| serde_json::from_str::<FmStyleItem>(&s).ok())
            .filter(|item| !item.id.is_empty() && !item.name.is_empty() && !is_fixed_fm_style(&item.id))
            .unwrap_or_else(|| FmStyleItem {
                id: FM_DEFAULT_SLOT4_ID.to_string(),
                name: FM_DEFAULT_SLOT4_NAME.to_string(),
                category: "推荐场景".to_string(),
            });

        let selected_style = db
            .get_setting("fm_selected_style")
            .and_then(|s| serde_json::from_str::<FmStyleItem>(&s).ok())
            .filter(|item| !item.id.is_empty() && !item.name.is_empty())
            .unwrap_or_else(|| FmStyleItem {
                id: FM_DEFAULT_STYLE_ID.to_string(),
                name: FM_DEFAULT_STYLE_NAME.to_string(),
                category: "私人FM".to_string(),
            });

        Self {
            engine,
            kugou,
            db,
            queue: Arc::new(Mutex::new(PlaybackQueue::new())),
            runtime: Mutex::new(ActiveTrackRuntime {
                track: None,
                active_url: None,
                backup_urls: VecDeque::new(),
                reauth_attempted: false,
            }),
            fm: Mutex::new(FmSessionState {
                active: false,
                style_id: selected_style.id,
                style_name: selected_style.name,
                slot4_style,
                seen_hashes: VecDeque::new(),
                fm_offset: -1,
                fetching: false,
                preview_track: None,
            }),
            switch_cancel: Mutex::new(None),
            app_handle: OnceLock::new(),
            consecutive_failures: AtomicU32::new(0),
            has_active_source: AtomicBool::new(false),
            desired_playing: AtomicBool::new(false),
            paused_by_zero_volume: AtomicBool::new(false),
            queue_dirty: Arc::new(AtomicBool::new(true)),
            was_playing_before_disconnect: AtomicBool::new(false),
            pending_resume_ms: AtomicU64::new(0),
            last_known_pos_ms: AtomicU64::new(0),
            current_quality: Mutex::new(quality),
            watched_device_id: Mutex::new(initial_dev.clone()),
            watched_device_online: AtomicBool::new(true),
            tray_cover_bgra: Arc::new(Mutex::new(None)),
            external_audio_ctrl: Arc::new(ExternalAudioMonitorControl::new(
                auto_pause_enabled,
                initial_dev,
            )),
        }
    }

    pub fn raw_engine(&self) -> &WindowsPlaybackEngine {
        &self.engine
    }

    pub async fn restore_from_db(&self) {
        let Some(saved) = self.db.load_playback_snapshot() else {
            return;
        };

        let safe_volume = if saved.volume <= 0.0001 {
            0.2
        } else {
            saved.volume
        };
        let _ = self.engine.set_volume(safe_volume).await;
        let mode = PlaybackMode::from_db_str(&saved.mode);
        let tracks: Vec<Track> = serde_json::from_str(&saved.queue_json).unwrap_or_default();

        if !tracks.is_empty() {
            let start_idx = saved
                .current_track_hash
                .as_ref()
                .and_then(|h| tracks.iter().position(|t| t.hash.eq_ignore_ascii_case(h)))
                .or(Some(0));

            let mut q = self.queue.lock().await;
            q.set_mode(mode);
            q.set_queue(tracks, start_idx);
            if let Some(curr) = q.get_current_track() {
                let _ = SmtcManager::update_metadata(
                    self.engine.raw_player(),
                    &curr.name,
                    &curr.singer,
                    curr.cover_url.as_deref(),
                );
            }
        } else {
            let mut q = self.queue.lock().await;
            q.set_mode(mode);
        }

        self.queue_dirty.store(false, Ordering::SeqCst);
        self.pending_resume_ms
            .store(saved.position_ms, Ordering::SeqCst);
        self.last_known_pos_ms
            .store(saved.position_ms, Ordering::SeqCst);
        log_info(&format!(
            "已从 SQLite 恢复播放断点状态 (进度: {}ms, 模式: {})",
            saved.position_ms,
            mode.as_str()
        ));
    }

    pub async fn attach_background_services(self: &Arc<Self>, app: AppHandle) {
        let _ = self.app_handle.set(app);

        let init_dev = self.watched_device_id.lock().await.clone();
        if let Some(ref dev_id) = init_dev {
            let online = DeviceManager::is_device_online(dev_id).await;
            self.watched_device_online.store(online, Ordering::SeqCst);
            if online {
                let _ = DeviceManager::set_audio_device(
                    self.engine.raw_player(),
                    Some(dev_id.clone()),
                )
                .await;
            }
        }

        let (engine_tx, mut engine_rx) = mpsc::unbounded_channel::<EngineEvent>();
        let _ = self.engine.bind_events(engine_tx);

        let (smtc_tx, mut smtc_rx) = mpsc::unbounded_channel::<SmtcAction>();
        let _ = SmtcManager::setup_smtc(self.engine.raw_player(), smtc_tx);

        let (dev_tx, mut dev_rx) = mpsc::unbounded_channel::<DeviceWatchEvent>();
        DeviceManager::start_device_watcher(dev_tx);

        let (ext_audio_tx, mut ext_audio_rx) = mpsc::unbounded_channel::<ExternalAudioEvent>();
        spawn_external_audio_monitor(Arc::clone(&self.external_audio_ctrl), ext_audio_tx);

        let coord_events = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    Some(ev) = engine_rx.recv() => {
                        let c = Arc::clone(&coord_events);
                        tokio::spawn(async move {
                            match ev {
                                EngineEvent::MediaEnded => {
                                    c.handle_media_ended().await;
                                }
                                EngineEvent::MediaFailed(reason) => {
                                    c.handle_media_failed(reason).await;
                                }
                            }
                        });
                    }
                    Some(action) = smtc_rx.recv() => {
                        let c = Arc::clone(&coord_events);
                        tokio::spawn(async move {
                            match action {
                                SmtcAction::Play => { let _ = c.resume_or_play().await; }
                                SmtcAction::Pause => { let _ = c.pause().await; }
                                SmtcAction::Next => { let _ = c.next().await; }
                                SmtcAction::Previous => { let _ = c.previous().await; }
                            }
                        });
                    }
                    Some(first_ev) = dev_rx.recv() => {
                        let mut events = vec![first_ev];
                        tokio::time::sleep(Duration::from_millis(80)).await;
                        while let Ok(ev) = dev_rx.try_recv() {
                            events.push(ev);
                        }
                        let c = Arc::clone(&coord_events);
                        tokio::spawn(async move {
                            c.handle_device_change(&events).await;
                        });
                    }
                    Some(ext_ev) = ext_audio_rx.recv() => {
                        let c = Arc::clone(&coord_events);
                        tokio::spawn(async move {
                            match ext_ev {
                                ExternalAudioEvent::ExternalAudioStarted => {
                                    c.handle_external_audio_started().await;
                                }
                                ExternalAudioEvent::ExternalAudioStopped => {
                                    c.handle_external_audio_stopped().await;
                                }
                            }
                        });
                    }
                    else => break,
                }
            }
        });

        let coord_persist = Arc::clone(self);
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(6));
            loop {
                ticker.tick().await;
                if !coord_persist.has_active_source.load(Ordering::Relaxed) {
                    continue;
                }
                let progress = coord_persist.engine.get_progress().await;
                if progress.is_playing {
                    coord_persist
                        .last_known_pos_ms
                        .store(progress.position_ms, Ordering::SeqCst);
                    coord_persist.persist_snapshot_now().await;
                }
            }
        });
    }

    pub(super) fn emit_toast(&self, message: &str) {
        if let Some(app) = self.app_handle.get() {
            let _ = app.emit("player-toast", message.to_string());
        }
    }

    pub(super) async fn cancel_pending_switch(&self) {
        let mut guard = self.switch_cancel.lock().await;
        if let Some(prev) = guard.take() {
            prev.cancel();
        }
    }

    pub(super) async fn next_switch_token(&self) -> CancellationToken {
        let mut guard = self.switch_cancel.lock().await;
        if let Some(prev) = guard.take() {
            prev.cancel();
        }
        let token = CancellationToken::new();
        *guard = Some(token.clone());
        token
    }

    pub(super) async fn stop_and_reset_playback(&self) {
        self.cancel_pending_switch().await;
        {
            let mut fm = self.fm.lock().await;
            fm.active = false;
        }
        self.paused_by_zero_volume.store(false, Ordering::SeqCst);
        self.clear_external_auto_pause(false);
        self.set_desired_playing(false);
        self.has_active_source.store(false, Ordering::SeqCst);
        self.pending_resume_ms.store(0, Ordering::SeqCst);
        self.last_known_pos_ms.store(0, Ordering::SeqCst);
        self.engine.unload();
        {
            let mut rt = self.runtime.lock().await;
            rt.track = None;
            rt.active_url = None;
            rt.backup_urls.clear();
            rt.reauth_attempted = false;
        }
        {
            let mut cg = self.tray_cover_bgra.lock().await;
            *cg = None;
        }
        SmtcManager::set_stopped(self.engine.raw_player());
    }

    pub async fn persist_snapshot_now(&self) {
        let progress = self.engine.get_progress().await;
        let pos_ms = if self.has_active_source.load(Ordering::SeqCst) {
            progress.position_ms
        } else {
            self.pending_resume_ms.load(Ordering::SeqCst)
        };

        let need_full_queue = self.queue_dirty.swap(false, Ordering::SeqCst);
        let (track_hash, mode_str, tracks_opt) = {
            let q = self.queue.lock().await;
            let hash = q.get_current_track().map(|t| t.hash);
            let m = q.get_mode().as_str().to_string();
            let tracks = if need_full_queue {
                Some(q.get_tracks().to_vec())
            } else {
                None
            };
            (hash, m, tracks)
        };

        let db = Arc::clone(&self.db);
        let volume = progress.volume;
        let queue_dirty_flag = Arc::clone(&self.queue_dirty);
        let _ = tokio::task::spawn_blocking(move || {
            if let Some(tracks) = tracks_opt {
                let q_json = serde_json::to_string(&tracks).unwrap_or_else(|_| "[]".to_string());
                if db
                    .save_playback_snapshot(
                        track_hash.as_deref(),
                        pos_ms,
                        volume,
                        &mode_str,
                        &q_json,
                    )
                    .is_err()
                {
                    queue_dirty_flag.store(true, Ordering::SeqCst);
                }
            } else {
                match db.update_playback_progress_only(
                    track_hash.as_deref(),
                    pos_ms,
                    volume,
                    &mode_str,
                ) {
                    Ok(true) => {}
                    _ => {
                        queue_dirty_flag.store(true, Ordering::SeqCst);
                    }
                }
            }
        })
        .await;
    }


    pub async fn peek_tray_cover_bgra(&self) -> Option<Vec<u8>> {
        let current = {
            let q = self.queue.lock().await;
            q.get_current_track()
        }?;

        {
            let guard = self.tray_cover_bgra.lock().await;
            if let Some((ref cached_hash, ref bytes)) = *guard {
                if cached_hash.eq_ignore_ascii_case(&current.hash) {
                    return Some(bytes.clone());
                }
            }
        }

        if let Some(cover_url) = current.cover_url.filter(|s| !s.is_empty()) {
            let kugou = Arc::clone(&self.kugou);
            let cache = Arc::clone(&self.tray_cover_bgra);
            let hash = current.hash;
            tokio::spawn(async move {
                if let Some(bgra) = kugou.fetch_cover_bgra_thumb(&cover_url, 40).await {
                    let mut guard = cache.lock().await;
                    *guard = Some((hash, bgra));
                }
            });
        }
        None
    }

    pub async fn get_snapshot(&self) -> PlayerSnapshot {
        let progress = self.engine.get_progress().await;
        if progress.is_playing {
            self.last_known_pos_ms
                .store(progress.position_ms, Ordering::SeqCst);
        }

        let (current_track, mode, queue_count, current_index) = {
            let q = self.queue.lock().await;
            (
                q.get_current_track(),
                q.get_mode(),
                q.len(),
                q.get_current_index(),
            )
        };

        let pos_ms = if self.has_active_source.load(Ordering::SeqCst) {
            progress.position_ms
        } else {
            self.pending_resume_ms.load(Ordering::SeqCst)
        };

        let dur_ms = if progress.duration_ms > 0 {
            progress.duration_ms
        } else {
            current_track
                .as_ref()
                .map(|t| (t.duration as u64) * 1000)
                .unwrap_or(0)
        };

        let quality = self.current_quality.lock().await.clone();
        let (fm_active, fm_style_id, fm_style_name) = {
            let fm = self.fm.lock().await;
            (fm.active, fm.style_id.clone(), fm.style_name.clone())
        };

        let desired = self.desired_playing.load(Ordering::SeqCst);
        let has_track = current_track.is_some();

        PlayerSnapshot {
            current_track,
            is_playing: progress.is_playing || (desired && has_track),
            is_buffering: progress.is_buffering || (desired && !progress.is_playing && has_track),
            position_ms: pos_ms,
            duration_ms: dur_ms,
            volume: progress.volume,
            mode,
            quality,
            queue_count,
            current_index,
            fm_active,
            fm_style_id,
            fm_style_name,
        }
    }
}
