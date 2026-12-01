use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tauri::{AppHandle, Emitter};
use tokio::sync::{mpsc, Mutex};
use tokio_util::sync::CancellationToken;

use crate::audio::{
    spawn_external_audio_monitor, DeviceManager, DeviceWatchEvent, EngineEvent, ExternalAudioEvent,
    ExternalAudioMonitorControl, WindowsPlaybackEngine,
};
use crate::kugou::KugouClient;
use crate::platform::smtc::{SmtcAction, SmtcManager};
use crate::storage::{log_error, log_info, log_warn, Database};

use super::model::{FmConfigPayload, FmStyleItem, PlaybackMode, PlayerSnapshot, Track};
use super::queue::PlaybackQueue;

const FM_DEFAULT_STYLE_ID: &str = "normal";
const FM_DEFAULT_STYLE_NAME: &str = "红心Radio";
const FM_DEFAULT_SLOT4_ID: &str = "fm:1320:2";
const FM_DEFAULT_SLOT4_NAME: &str = "专注";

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

fn is_fixed_fm_style(style_id: &str) -> bool {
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

fn extract_tracks_from_kugou_value(res: &Value) -> Vec<Track> {
    let mut raw_items: Vec<&Value> = Vec::new();
    let data = res.get("data").unwrap_or(res);

    if let Some(arr) = data.as_array() {
        // 兼容 /v1/app_song_list_offset: data: [{ fmid, songs: [...] }]
        for elem in arr {
            if let Some(songs) = elem.get("songs").and_then(|v| v.as_array()) {
                raw_items.extend(songs.iter());
            } else if elem.get("hash").is_some() || elem.get("FileHash").is_some() {
                raw_items.push(elem);
            }
        }
    } else if let Some(arr) = data
        .get("song_list")
        .or_else(|| data.get("songlist"))
        .or_else(|| data.get("songs"))
        .or_else(|| data.get("list"))
        .or_else(|| data.get("info"))
        .and_then(|v| v.as_array())
    {
        raw_items.extend(arr.iter());
    }

    let mut out = Vec::new();
    for item in raw_items {
        let hash = item
            .get("hash")
            .or_else(|| item.get("FileHash"))
            .or_else(|| item.get("320hash"))
            .or_else(|| item.get("hash_320"))
            .or_else(|| item.get("hashflac"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_lowercase();
        if hash.is_empty() {
            continue;
        }

        let mut name = item
            .get("ori_audio_name")
            .or_else(|| item.get("songname"))
            .or_else(|| item.get("SongName"))
            .or_else(|| item.get("audio_name"))
            .or_else(|| item.get("name"))
            .or_else(|| item.get("filename"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();

        let mut singer = item
            .get("author_name")
            .or_else(|| item.get("SingerName"))
            .or_else(|| item.get("singername"))
            .or_else(|| item.get("singer"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();

        if singer.is_empty() {
            if let Some(arr) = item.get("singerinfo").and_then(|v| v.as_array()) {
                let joined: Vec<&str> = arr
                    .iter()
                    .filter_map(|s| s.get("name").and_then(|v| v.as_str()))
                    .filter(|s| !s.is_empty())
                    .collect();
                if !joined.is_empty() {
                    singer = joined.join(" / ");
                }
            }
        }

        if singer.is_empty() {
            if let Some((left, right)) = name.split_once(" - ") {
                singer = left.trim().to_string();
                name = right.trim().to_string();
            }
        }

        let album_id = item
            .get("album_id")
            .or_else(|| item.get("AlbumID"))
            .and_then(|v| match v {
                Value::String(s) if !s.is_empty() => Some(s.clone()),
                Value::Number(n) => Some(n.to_string()),
                _ => None,
            });

        let album_audio_id = item
            .get("album_audio_id")
            .or_else(|| item.get("mixsongid"))
            .or_else(|| item.get("MixSongID"))
            .and_then(|v| match v {
                Value::Number(n) => n.as_i64(),
                Value::String(s) => s.parse::<i64>().ok(),
                _ => None,
            });

        let raw_dur = item
            .get("time_length")
            .or_else(|| item.get("duration"))
            .or_else(|| item.get("timelen"))
            .or_else(|| item.get("time"))
            .and_then(|v| match v {
                Value::Number(n) => n.as_u64(),
                Value::String(s) => s.parse::<u64>().ok(),
                _ => None,
            })
            .unwrap_or(200);
        let duration = if raw_dur > 1500 {
            (raw_dur / 1000) as u32
        } else {
            raw_dur as u32
        };

        let cover_url = item
            .get("sizable_cover")
            .or_else(|| item.get("trans_param").and_then(|tp| tp.get("union_cover")))
            .or_else(|| item.get("album_img"))
            .or_else(|| item.get("imgurl"))
            .or_else(|| item.get("cover"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.replace("{size}", "100").replace("http://", "https://"));

        out.push(Track {
            hash,
            name: if name.is_empty() {
                "未知曲目".to_string()
            } else {
                name
            },
            singer: if singer.is_empty() {
                "未知歌手".to_string()
            } else {
                singer
            },
            album_id,
            album_audio_id,
            duration: duration.max(1),
            cover_url,
            fileid: None,
        });
    }
    out
}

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
    runtime: Arc<Mutex<ActiveTrackRuntime>>,
    fm: Arc<Mutex<FmSessionState>>,
    switch_cancel: Arc<Mutex<Option<CancellationToken>>>,
    app_handle: Arc<Mutex<Option<AppHandle>>>,
    consecutive_failures: AtomicU32,
    has_active_source: AtomicBool,
    desired_playing: AtomicBool,
    was_playing_before_disconnect: AtomicBool,
    pending_resume_ms: AtomicU64,
    last_known_pos_ms: AtomicU64,
    current_quality: Arc<Mutex<String>>,
    watched_device_id: Arc<Mutex<Option<String>>>,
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
            runtime: Arc::new(Mutex::new(ActiveTrackRuntime {
                track: None,
                active_url: None,
                backup_urls: VecDeque::new(),
                reauth_attempted: false,
            })),
            fm: Arc::new(Mutex::new(FmSessionState {
                active: false,
                style_id: selected_style.id,
                style_name: selected_style.name,
                slot4_style,
                seen_hashes: VecDeque::new(),
                fm_offset: -1,
                fetching: false,
                preview_track: None,
            })),
            switch_cancel: Arc::new(Mutex::new(None)),
            app_handle: Arc::new(Mutex::new(None)),
            consecutive_failures: AtomicU32::new(0),
            has_active_source: AtomicBool::new(false),
            desired_playing: AtomicBool::new(false),
            was_playing_before_disconnect: AtomicBool::new(false),
            pending_resume_ms: AtomicU64::new(0),
            last_known_pos_ms: AtomicU64::new(0),
            current_quality: Arc::new(Mutex::new(quality)),
            watched_device_id: Arc::new(Mutex::new(initial_dev.clone())),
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

    /// 从 SQLite 恢复上次退出时的播放队列、曲目、进度、音量与模式（按需延迟换链，启动零流量浪费）
    pub async fn restore_from_db(&self) {
        let Some(saved) = self.db.load_playback_snapshot() else {
            return;
        };

        let _ = self.engine.set_volume(saved.volume).await;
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
                #[cfg(windows)]
                {
                    let _ = SmtcManager::update_metadata(
                        self.engine.raw_player(),
                        &curr.name,
                        &curr.singer,
                        curr.cover_url.as_deref(),
                    );
                }
                if let Some(ref url) = curr.cover_url {
                    if let Some(bgra) = self.kugou.fetch_cover_bgra_thumb(url, 40).await {
                        let mut cover_guard = self.tray_cover_bgra.lock().await;
                        *cover_guard = Some((curr.hash.clone(), bgra));
                    }
                }
            }
        } else {
            let mut q = self.queue.lock().await;
            q.set_mode(mode);
        }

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

    /// 启动独立于 WebView2 的后台事件守护协程与低频（6秒）落盘节流器
    pub async fn attach_background_services(self: &Arc<Self>, app: AppHandle) {
        {
            let mut guard = self.app_handle.lock().await;
            *guard = Some(app);
        }

        // 启动时若用户已配置指定音频设备，尝试绑定并同步在线状态
        let init_dev = self.watched_device_id.lock().await.clone();
        if let Some(ref dev_id) = init_dev {
            let online = DeviceManager::is_device_online(dev_id).await;
            self.watched_device_online.store(online, Ordering::SeqCst);
            #[cfg(windows)]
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
        #[cfg(windows)]
        {
            let _ = SmtcManager::setup_smtc(self.engine.raw_player(), smtc_tx);
        }
        #[cfg(not(windows))]
        {
            let _ = smtc_tx;
        }

        let (dev_tx, mut dev_rx) = mpsc::unbounded_channel::<DeviceWatchEvent>();
        DeviceManager::start_device_watcher(dev_tx);

        let (ext_audio_tx, mut ext_audio_rx) = mpsc::unbounded_channel::<ExternalAudioEvent>();
        spawn_external_audio_monitor(Arc::clone(&self.external_audio_ctrl), ext_audio_tx);

        // 守护协程 1：监听内核 MediaEnded / MediaFailed、硬件 SMTC 按键、指定音频设备断开/重连及外部软件音频会话
        // 耗时换链与容灾任务通过 tokio::spawn 异步派发，确保 SMTC 媒体键与设备事件永不阻塞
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

        // 守护协程 2：低频节流持久化（每 6 秒仅在播放中同步一次进度到 SQLite，严格遵守 ≥ 5s 红线）
        let coord_persist = Arc::clone(self);
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(6));
            loop {
                ticker.tick().await;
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

    /// 根据播放意图与自动避让态同步外部音频监控的活跃状态（非活跃时彻底休眠，0% CPU）
    fn sync_external_audio_monitor(&self) {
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

    fn set_desired_playing(&self, playing: bool) {
        self.desired_playing.store(playing, Ordering::SeqCst);
        self.sync_external_audio_monitor();
    }

    /// 清除外部音频自动暂停标记；若用户是在自动暂停期间主动按播放，则本轮外部发声结束前不再抢暂停
    fn clear_external_auto_pause(&self, suppress_if_was_auto_paused: bool) {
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
    async fn handle_external_audio_started(&self) {
        if !self.external_audio_ctrl.enabled.load(Ordering::SeqCst)
            || self.external_audio_ctrl.auto_paused.load(Ordering::SeqCst)
        {
            return;
        }
        let progress = self.engine.get_progress().await;
        if !self.desired_playing.load(Ordering::SeqCst) || !progress.is_playing {
            return;
        }

        // 先置 auto_paused 再置 desired_playing，确保 should_monitor 无缝保持为 true 不中断监控线程
        self.external_audio_ctrl
            .auto_paused
            .store(true, Ordering::SeqCst);
        self.set_desired_playing(false);
        self.last_known_pos_ms
            .store(progress.position_ms, Ordering::SeqCst);

        let target_vol = self.engine.get_user_volume().await;
        self.engine.ramp_raw_volume(target_vol, 0.0, 100).await;

        // 淡出期间若用户主动恢复或关闭了开关，立即还原音量并放弃自动暂停
        if !self.external_audio_ctrl.auto_paused.load(Ordering::SeqCst)
            || self.desired_playing.load(Ordering::SeqCst)
        {
            let _ = self.engine.set_volume(target_vol).await;
            return;
        }

        let _ = self.engine.pause().await;
        // 暂停后立即恢复底层 MediaPlayer 音量设定，确保后续任意恢复路径音量准确无损
        let _ = self.engine.set_volume(target_vol).await;
        #[cfg(windows)]
        SmtcManager::update_playback_status(self.engine.raw_player(), false);
        self.persist_snapshot_now().await;
        log_info("检测到其他软件持续播放音频，已自动淡出暂停并在对方停止后恢复");
    }

    /// 其他软件彻底安静达到延迟恢复门槛：若仍由自动避让暂停，则平滑淡入自动恢复播放
    async fn handle_external_audio_stopped(&self) {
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

    async fn handle_device_change(&self, events: &[DeviceWatchEvent]) {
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
    async fn invalidate_device_topology_and_pause(&self) {
        let progress = self.engine.get_progress().await;
        let was_playing = progress.is_playing || self.desired_playing.load(Ordering::SeqCst);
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
    async fn rebind_stream_to_current_device(&self, should_play: bool) -> Result<(), String> {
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
            if self
                .engine
                .load_uri_and_verify(&url, should_play, None)
                .await
                .is_ok()
            {
                if resume_ms > 0 || !should_play {
                    let _ = self.engine.seek(resume_ms).await;
                }
                let target_vol = self.engine.get_user_volume().await;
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

    async fn emit_toast(&self, message: &str) {
        let guard = self.app_handle.lock().await;
        if let Some(ref app) = *guard {
            let _ = app.emit("player-toast", message.to_string());
        }
    }

    async fn next_switch_token(&self) -> CancellationToken {
        let mut guard = self.switch_cancel.lock().await;
        if let Some(prev) = guard.take() {
            prev.cancel();
        }
        let token = CancellationToken::new();
        *guard = Some(token.clone());
        token
    }

    /// 持久化当前快照至 SQLite
    pub async fn persist_snapshot_now(&self) {
        let progress = self.engine.get_progress().await;
        let pos_ms = if self.has_active_source.load(Ordering::SeqCst) {
            progress.position_ms
        } else {
            self.pending_resume_ms.load(Ordering::SeqCst)
        };

        let (track_hash, mode_str, queue_json) = {
            let q = self.queue.lock().await;
            let hash = q.get_current_track().map(|t| t.hash);
            let m = q.get_mode().as_str().to_string();
            let q_json = serde_json::to_string(q.get_tracks()).unwrap_or_else(|_| "[]".to_string());
            (hash, m, q_json)
        };

        let _ = self.db.save_playback_snapshot(
            track_hash.as_deref(),
            pos_ms,
            progress.volume,
            &mode_str,
            &queue_json,
        );
    }

    /// 恢复播放或首次按需换链续播
    pub async fn resume_or_play(&self) -> Result<(), String> {
        self.clear_external_auto_pause(true);
        self.set_desired_playing(true);
        if self.has_active_source.load(Ordering::SeqCst) {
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
        self.clear_external_auto_pause(false);
        self.set_desired_playing(false);
        let progress = self.engine.get_progress().await;
        self.last_known_pos_ms
            .store(progress.position_ms, Ordering::SeqCst);
        self.engine.pause().await?;
        #[cfg(windows)]
        SmtcManager::update_playback_status(self.engine.raw_player(), false);
        self.persist_snapshot_now().await;
        Ok(())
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

    /// 调整音量/静音（静音仅调整音量，不与暂停状态耦合）
    pub async fn set_volume(&self, volume: f64) -> Result<(), String> {
        let clamped = volume.clamp(0.0, 1.0);
        self.engine.set_volume(clamped).await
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
    async fn load_and_play_internal(
        &self,
        initial_track: Track,
        initial_seek_ms: u64,
        keep_playing: bool,
    ) -> Result<(), String> {
        let cancel_token = self.next_switch_token().await;
        let mut candidate = initial_track;
        let mut seek_after_load = initial_seek_ms;
        let should_play = keep_playing;
        self.set_desired_playing(should_play);

        loop {
            if cancel_token.is_cancelled() {
                return Ok(());
            }

            let preferred_quality = self.current_quality.lock().await.clone();
            let quality_chain = Self::build_quality_rotation(&preferred_quality);

            log_info(&format!(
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

            if !should_play {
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

                    if let Some(alert) = self.kugou.take_gateway_alert().await {
                        self.emit_toast(&alert).await;
                    }

                    if let Ok(url_list) = urls_res {
                        let mut deque: VecDeque<String> = url_list.into_iter().collect();
                        while let Some(stream_url) = deque.pop_front() {
                            if self
                                .engine
                                .load_uri_and_verify(&stream_url, should_play, Some(&cancel_token))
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
                if seek_after_load > 0 || !should_play {
                    let _ = self.engine.seek(seek_after_load).await;
                }

                if should_play {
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
                    SmtcManager::update_playback_status(self.engine.raw_player(), should_play);
                }

                // 异步写入历史、补齐缺失封面、缓存托盘 40x40 缩略图、上报云端听歌记录与低频快照
                let db = Arc::clone(&self.db);
                let kugou_meta = Arc::clone(&self.kugou);
                let queue_meta = Arc::clone(&self.queue);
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

            // 全部 3 种品质均重试 2 次后仍不能播放：递增连续失败计数并检查 5 次熔断红线
            let _ = self.engine.set_volume(target_vol).await;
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

    async fn handle_media_ended(&self) {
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

    /// 架构红线（六.3）：主链失败切 backup_url + Seek；403 签名过期自动重签换链 + Seek 断点续播
    async fn handle_media_failed(&self, reason: String) {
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
        log_warn(&format!(
            "检测到媒体流中断 ({reason})，尝试在 {resume_ms}ms 处执行无缝容灾恢复..."
        ));

        let (backup_opt, need_reauth_track) = {
            let mut rt = self.runtime.lock().await;
            if let Some(backup) = rt.backup_urls.pop_front() {
                (Some(backup), None)
            } else if !rt.reauth_attempted {
                rt.reauth_attempted = true;
                (None, rt.track.clone())
            } else {
                (None, None)
            }
        };

        // 第 1 级容灾：无缝切换至备用 CDN 地址并定位到中断进度
        if let Some(backup_url) = backup_opt {
            if self
                .engine
                .load_uri_and_verify(&backup_url, true, None)
                .await
                .is_ok()
            {
                if resume_ms > 0 {
                    let _ = self.engine.seek(resume_ms).await;
                }
                {
                    let mut rt = self.runtime.lock().await;
                    rt.active_url = Some(backup_url);
                }
                log_info("已无缝切换至备用 backup_url 恢复播放");
                return;
            }
        }

        // 第 2 级容灾：暂停过久 URL 签名过期（HTTP 403）或流中断，清空短期授权并进入三级音质重试/断点恢复
        if let Some(track) = need_reauth_track {
            self.kugou.set_verify_auth("").await;
            if self.load_and_play_internal(track, resume_ms, true).await.is_ok() {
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
            return;
        }

        let next_opt = {
            let mut q = self.queue.lock().await;
            q.next_on_skip()
        };
        if let Some(next_t) = next_opt {
            let _ = self.load_and_play_internal(next_t, 0, true).await;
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

    pub async fn set_mode(&self, mode: PlaybackMode) {
        {
            let mut q = self.queue.lock().await;
            q.set_mode(mode);
        }
        self.persist_snapshot_now().await;
    }

    pub async fn set_queue(
        &self,
        tracks: Vec<Track>,
        start_index: Option<usize>,
    ) -> Result<(), String> {
        {
            let mut fm = self.fm.lock().await;
            fm.active = false;
        }
        let first_to_play = {
            let mut q = self.queue.lock().await;
            q.set_queue(tracks, start_index);
            q.get_current_track()
        };

        self.consecutive_failures.store(0, Ordering::SeqCst);
        if let Some(track) = first_to_play {
            self.clear_external_auto_pause(true);
            self.set_desired_playing(true);
            self.load_and_play_internal(track, 0, true).await?;
        }
        Ok(())
    }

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

        self.consecutive_failures.store(0, Ordering::SeqCst);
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
    async fn replenish_fm_if_needed(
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
                    added_count = {
                        let mut q = self.queue.lock().await;
                        q.append_tracks(fresh)
                    };
                    self.persist_snapshot_now().await;
                    log_info(&format!(
                        "FM ({style_id}) 后台自动续拉成功，新增 {added_count} 首曲目"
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

    pub async fn insert_next_in_queue(&self, track: Track) {
        {
            let mut q = self.queue.lock().await;
            q.insert_next(track);
        }
        self.persist_snapshot_now().await;
    }

    pub async fn append_one_to_queue(&self, track: Track) {
        {
            let mut q = self.queue.lock().await;
            q.append_one(track);
        }
        self.persist_snapshot_now().await;
    }

    pub async fn append_tracks_to_queue(&self, tracks: Vec<Track>) -> usize {
        let added = {
            let mut q = self.queue.lock().await;
            q.append_tracks(tracks)
        };
        self.persist_snapshot_now().await;
        added
    }

    pub async fn remove_from_queue(&self, index: usize) {
        {
            let mut q = self.queue.lock().await;
            q.remove_at(index);
        }
        self.persist_snapshot_now().await;
    }

    pub async fn move_in_queue(&self, from: usize, to: usize) {
        {
            let mut q = self.queue.lock().await;
            q.move_item(from, to);
        }
        self.persist_snapshot_now().await;
    }

    pub async fn clear_queue(&self) -> Result<(), String> {
        {
            let mut fm = self.fm.lock().await;
            fm.active = false;
        }
        {
            let mut q = self.queue.lock().await;
            q.clear();
        }
        self.clear_external_auto_pause(false);
        self.set_desired_playing(false);
        let _ = self.engine.pause().await;
        self.has_active_source.store(false, Ordering::SeqCst);
        self.persist_snapshot_now().await;
        Ok(())
    }

    pub async fn get_queue_tracks(&self) -> Vec<Track> {
        let q = self.queue.lock().await;
        q.get_tracks().to_vec()
    }

    /// 获取当前曲目的 40x40 托盘封面 BGRA 像素缓存（若尚未解码则实时解码并缓存）
    pub async fn get_tray_cover_bgra(&self) -> Option<Vec<u8>> {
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

        let cover_url = current.cover_url.as_deref()?;
        if cover_url.is_empty() {
            return None;
        }
        let bgra = self.kugou.fetch_cover_bgra_thumb(cover_url, 40).await?;
        {
            let mut guard = self.tray_cover_bgra.lock().await;
            *guard = Some((current.hash, bgra.clone()));
        }
        Some(bgra)
    }

    /// 生成同步给无状态前端视图的完整状态快照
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

        PlayerSnapshot {
            current_track,
            is_playing: progress.is_playing,
            is_buffering: progress.is_buffering,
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
