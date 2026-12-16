use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
use tokio::sync::mpsc::UnboundedSender;
use tokio_util::sync::CancellationToken;

use windows::core::{IInspectable, HSTRING};
use windows::Foundation::{TimeSpan, TypedEventHandler, Uri};
use windows::Media::Core::{MediaSource, MediaSourceOpenOperationCompletedEventArgs};
use windows::Media::Playback::{MediaPlaybackState, MediaPlayer, MediaPlayerFailedEventArgs};

#[derive(Clone, Debug)]
pub enum EngineEvent {
    MediaEnded,
    MediaFailed(String),
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct PlaybackProgress {
    pub position_ms: u64,
    pub duration_ms: u64,
    pub is_playing: bool,
    pub is_buffering: bool,
    pub volume: f64,
}

pub struct WindowsPlaybackEngine {
    player: MediaPlayer,
    active_source: StdMutex<Option<MediaSource>>,
    current_volume_bits: AtomicU64,
    fade_generation: AtomicU64,
    load_generation: AtomicU64,
    active_load_gen: Arc<AtomicU64>,
    opened_gen: Arc<AtomicU64>,
    load_failed_msg: Arc<StdMutex<Option<(u64, String)>>>,
}

struct LoadingFlagGuard<'a> {
    active_load_gen: &'a AtomicU64,
    my_gen: u64,
}

impl Drop for LoadingFlagGuard<'_> {
    fn drop(&mut self) {
        let _ = self.active_load_gen.compare_exchange(
            self.my_gen,
            0,
            Ordering::SeqCst,
            Ordering::SeqCst,
        );
    }
}

impl WindowsPlaybackEngine {
    pub fn new() -> Result<Self, String> {
        let player =
            MediaPlayer::new().map_err(|e| format!("创建原生 MediaPlayer 失败: {e:?}"))?;
        // 禁用内置 CommandManager 自动覆盖，以便由 SmtcManager 完全接管上一首/下一首状态
        if let Ok(cmd_mgr) = player.CommandManager() {
            let _ = cmd_mgr.SetIsEnabled(false);
        }
        player
            .SetAutoPlay(true)
            .map_err(|e| format!("设置 AutoPlay 失败: {e:?}"))?;
        player
            .SetVolume(1.0)
            .map_err(|e| format!("设置初始音量失败: {e:?}"))?;

        Ok(Self {
            player,
            active_source: StdMutex::new(None),
            current_volume_bits: AtomicU64::new(1.0_f64.to_bits()),
            fade_generation: AtomicU64::new(0),
            load_generation: AtomicU64::new(0),
            active_load_gen: Arc::new(AtomicU64::new(0)),
            opened_gen: Arc::new(AtomicU64::new(0)),
            load_failed_msg: Arc::new(StdMutex::new(None)),
        })
    }

    pub fn raw_player(&self) -> &MediaPlayer {
        &self.player
    }

    pub fn bind_events(&self, tx: UnboundedSender<EngineEvent>) -> Result<(), String> {
        let tx_ended = tx.clone();
        self.player
            .MediaEnded(&TypedEventHandler::<MediaPlayer, IInspectable>::new(
                move |_sender, _args| {
                    let _ = tx_ended.send(EngineEvent::MediaEnded);
                    Ok(())
                },
            ))
            .map_err(|e| format!("绑定 MediaEnded 事件失败: {e:?}"))?;

        let tx_failed = tx;
        let active_gen = Arc::clone(&self.active_load_gen);
        let opened_gen_fail = Arc::clone(&self.opened_gen);
        let failed_slot = Arc::clone(&self.load_failed_msg);
        self.player
            .MediaFailed(
                &TypedEventHandler::<MediaPlayer, MediaPlayerFailedEventArgs>::new(
                    move |_sender, args| {
                        let msg = args
                            .as_ref()
                            .and_then(|a| a.ErrorMessage().ok())
                            .map(|h| h.to_string())
                            .unwrap_or_else(|| "音频流加载或解码失败".to_string());
                        let gen = active_gen.load(Ordering::SeqCst);
                        if gen != 0 {
                            // 仅当当前代次的 MediaSource 已成功打开后的解码期失败才归属本代次，
                            // 彻底阻断旧源被 SetSource 替换瞬间异步抛出的连接中止事件跨代污染
                            if opened_gen_fail.load(Ordering::SeqCst) == gen {
                                if let Ok(mut slot) = failed_slot.lock() {
                                    *slot = Some((gen, msg));
                                }
                            }
                        } else {
                            let _ = tx_failed.send(EngineEvent::MediaFailed(msg));
                        }
                        Ok(())
                    },
                ),
            )
            .map_err(|e| format!("绑定 MediaFailed 事件失败: {e:?}"))?;

        Ok(())
    }

    pub async fn load_uri_and_verify(
        &self,
        url: &str,
        auto_play: bool,
        cancel_token: Option<&CancellationToken>,
    ) -> Result<(), String> {
        if let Ok(mut prev_guard) = self.active_source.lock() {
            if let Some(old_src) = prev_guard.take() {
                let _ = old_src.Close();
            }
        }

        let my_gen = self.load_generation.fetch_add(1, Ordering::SeqCst) + 1;
        self.active_load_gen.store(my_gen, Ordering::SeqCst);
        self.opened_gen.store(0, Ordering::SeqCst);
        let _guard = LoadingFlagGuard {
            active_load_gen: &self.active_load_gen,
            my_gen,
        };

        let win_uri = Uri::CreateUri(&HSTRING::from(url))
            .map_err(|e| format!("创建音频流 Uri 失败: {e:?}"))?;
        let source = MediaSource::CreateFromUri(&win_uri)
            .map_err(|e| format!("创建 MediaSource 失败: {e:?}"))?;

        let open_gen_cb = Arc::clone(&self.opened_gen);
        let fail_slot_cb = Arc::clone(&self.load_failed_msg);
        let _ = source.OpenOperationCompleted(
            &TypedEventHandler::<MediaSource, MediaSourceOpenOperationCompletedEventArgs>::new(
                move |_src, args| {
                    let open_err = args.as_ref().and_then(|a| a.Error().ok());
                    if let Some(err) = open_err {
                        let hr = err
                            .ExtendedError()
                            .map(|h| format!("0x{:08X}", h.0 as u32))
                            .unwrap_or_else(|_| "unknown".to_string());
                        if let Ok(mut slot) = fail_slot_cb.lock() {
                            *slot = Some((my_gen, format!("音频源打开失败 (HRESULT {hr})")));
                        }
                    } else {
                        open_gen_cb.store(my_gen, Ordering::SeqCst);
                    }
                    Ok(())
                },
            ),
        );

        let _ = self.player.SetAutoPlay(auto_play);
        if !auto_play {
            self.fade_generation.fetch_add(1, Ordering::SeqCst);
            let _ = self.player.SetVolume(0.0);
        }

        if let Ok(mut slot) = self.load_failed_msg.lock() {
            *slot = None;
        }
        if let Ok(mut guard) = self.active_source.lock() {
            *guard = Some(source.clone());
        }

        self.player
            .SetSource(&source)
            .map_err(|e| format!("设置音频源失败: {e:?}"))?;

        if auto_play {
            self.play().await?;
        }

        let mut buffering_ticks = 0u32;
        for _ in 0..100 {
            if let Some(ct) = cancel_token {
                if ct.is_cancelled() {
                    return Err("切歌加载已被取消".to_string());
                }
            }

            if let Ok(mut slot) = self.load_failed_msg.lock() {
                if matches!(slot.as_ref(), Some((g, _)) if *g == my_gen) {
                    if let Some((_, err_msg)) = slot.take() {
                        return Err(err_msg);
                    }
                }
            }

            let is_this_opened = self.opened_gen.load(Ordering::SeqCst) == my_gen;
            if !auto_play && is_this_opened {
                let _ = self.player.Pause();
                return Ok(());
            }

            if let Ok(session) = self.player.PlaybackSession() {
                let state = session.PlaybackState().unwrap_or(MediaPlaybackState::None);
                match state {
                    MediaPlaybackState::Playing => {
                        if !auto_play {
                            let _ = self.player.Pause();
                        }
                        return Ok(());
                    }
                    MediaPlaybackState::Paused if is_this_opened => {
                        if !auto_play {
                            let _ = self.player.Pause();
                        }
                        return Ok(());
                    }
                    MediaPlaybackState::Buffering => {
                        buffering_ticks += 1;
                        if buffering_ticks >= 24 {
                            if !auto_play {
                                let _ = self.player.Pause();
                            }
                            return Ok(());
                        }
                    }
                    _ => {}
                }
            }

            if let Some(ct) = cancel_token {
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_millis(45)) => {}
                    _ = ct.cancelled() => return Err("切歌加载已被取消".to_string()),
                }
            } else {
                tokio::time::sleep(Duration::from_millis(45)).await;
            }
        }

        if let Ok(mut slot) = self.load_failed_msg.lock() {
            if matches!(slot.as_ref(), Some((g, _)) if *g == my_gen) {
                if let Some((_, err_msg)) = slot.take() {
                    return Err(err_msg);
                }
            }
        }
        Err("音频流连接打开超时".to_string())
    }

    pub async fn play(&self) -> Result<(), String> {
        self.player
            .Play()
            .map_err(|e| format!("播放失败: {e:?}"))?;
        Ok(())
    }

    pub async fn pause(&self) -> Result<(), String> {
        self.player
            .Pause()
            .map_err(|e| format!("暂停失败: {e:?}"))?;
        Ok(())
    }

    pub async fn seek(&self, position_ms: u64) -> Result<(), String> {
        let session = self
            .player
            .PlaybackSession()
            .map_err(|e| format!("获取 PlaybackSession 失败: {e:?}"))?;

        let time_span = TimeSpan {
            Duration: (position_ms as i64) * 10_000,
        };
        session
            .SetPosition(time_span)
            .map_err(|e| format!("Seek 失败: {e:?}"))?;
        Ok(())
    }

    pub async fn get_progress(&self) -> PlaybackProgress {
        let user_vol = f64::from_bits(self.current_volume_bits.load(Ordering::Relaxed));
        let Ok(session) = self.player.PlaybackSession() else {
            return PlaybackProgress {
                position_ms: 0,
                duration_ms: 0,
                is_playing: false,
                is_buffering: false,
                volume: user_vol,
            };
        };

        let pos = session
            .Position()
            .map(|t| (t.Duration.max(0) / 10_000) as u64)
            .unwrap_or(0);
        let dur = session
            .NaturalDuration()
            .map(|t| (t.Duration.max(0) / 10_000) as u64)
            .unwrap_or(0);
        let state = session.PlaybackState().unwrap_or(MediaPlaybackState::None);
        let is_buffering = matches!(
            state,
            MediaPlaybackState::Opening | MediaPlaybackState::Buffering
        );

        PlaybackProgress {
            position_ms: pos,
            duration_ms: dur,
            is_playing: matches!(state, MediaPlaybackState::Playing),
            is_buffering,
            volume: user_vol,
        }
    }

    pub async fn get_user_volume(&self) -> f64 {
        f64::from_bits(self.current_volume_bits.load(Ordering::Relaxed))
    }

    pub async fn set_volume(&self, target_volume: f64) -> Result<(), String> {
        let clamped = target_volume.clamp(0.0, 1.0);
        self.fade_generation.fetch_add(1, Ordering::SeqCst);
        self.player
            .SetVolume(clamped)
            .map_err(|e| format!("设置音量失败: {e:?}"))?;
        self.current_volume_bits
            .store(clamped.to_bits(), Ordering::Relaxed);
        Ok(())
    }

    pub fn mute_raw_volume(&self) {
        self.fade_generation.fetch_add(1, Ordering::SeqCst);
        let _ = self.player.SetVolume(0.0);
    }

    pub fn unload(&self) {
        self.fade_generation.fetch_add(1, Ordering::SeqCst);
        self.load_generation.fetch_add(1, Ordering::SeqCst);
        self.active_load_gen.store(0, Ordering::SeqCst);
        self.opened_gen.store(0, Ordering::SeqCst);
        if let Ok(mut slot) = self.load_failed_msg.lock() {
            *slot = None;
        }
        let _ = self.player.Pause();
        let _ = self.player.SetSource(None);
        if let Ok(mut prev_guard) = self.active_source.lock() {
            if let Some(old_src) = prev_guard.take() {
                let _ = old_src.Close();
            }
        }
    }

    pub async fn ramp_raw_volume(&self, from: f64, to: f64, duration_ms: u64) {
        let my_fade = self.fade_generation.fetch_add(1, Ordering::SeqCst) + 1;
        let steps = 10u64;
        let step_dur = Duration::from_millis((duration_ms / steps).max(10));
        let diff = to - from;
        for i in 1..=steps {
            if self.fade_generation.load(Ordering::SeqCst) != my_fade {
                return;
            }
            let v = (from + diff * (i as f64 / steps as f64)).clamp(0.0, 1.0);
            let _ = self.player.SetVolume(v);
            tokio::time::sleep(step_dur).await;
        }
    }
}
