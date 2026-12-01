use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use tokio::sync::{mpsc::UnboundedSender, Notify};

use crate::storage::log_warn;

/// 外部音频探测周期（毫秒）：仅在播放中或等待自动恢复时以低开销运行，其余时间完全休眠（0% CPU）
const POLL_INTERVAL_MS: u64 = 250;
/// 短提示音防抖阈值（毫秒）：外部持续出声满 500ms 才触发自动暂停，屏蔽微信/系统短提示音
const PAUSE_HOLD_MS: u64 = 500;
/// 延迟自动恢复阈值（毫秒）：外部彻底安静满 2500ms 后自动恢复播放，避免视频切条/卡顿闪烁
const RESUME_HOLD_MS: u64 = 2500;
/// 解除用户手动覆盖抑制的安静门槛（毫秒）
const SUPPRESS_RELEASE_MS: u64 = 750;
/// 有效发声电平阈值（过滤静音底噪与微弱直流偏移）
#[cfg(windows)]
const PEAK_THRESHOLD: f32 = 0.005;

#[derive(Clone, Debug)]
pub enum ExternalAudioEvent {
    /// 检测到其他软件持续发声（已通过短提示音防抖）
    ExternalAudioStarted,
    /// 其他软件已停止发声并持续安静达到恢复门槛
    ExternalAudioStopped,
}

/// 跨协程与 COM 探测线程共享的轻量控制句柄
pub struct ExternalAudioMonitorControl {
    pub enabled: AtomicBool,
    pub should_monitor: AtomicBool,
    pub auto_paused: AtomicBool,
    pub suppress_until_silent: AtomicBool,
    pub device_dirty: AtomicBool,
    pub target_device_id: StdMutex<Option<String>>,
    pub notify: Notify,
}

impl ExternalAudioMonitorControl {
    pub fn new(enabled: bool, initial_device_id: Option<String>) -> Self {
        Self {
            enabled: AtomicBool::new(enabled),
            should_monitor: AtomicBool::new(false),
            auto_paused: AtomicBool::new(false),
            suppress_until_silent: AtomicBool::new(false),
            device_dirty: AtomicBool::new(false),
            target_device_id: StdMutex::new(initial_device_id),
            notify: Notify::new(),
        }
    }

    pub fn is_active(&self) -> bool {
        self.enabled.load(Ordering::SeqCst) && self.should_monitor.load(Ordering::SeqCst)
    }

    pub fn wake(&self) {
        self.notify.notify_one();
    }
}

/// 从 WinRT DeviceInformation.Id 提取 Core Audio IMMDevice Endpoint ID
/// 例如 `\\?\SWD#MMDEVAPI#{0.0.0.00000000}.{guid}#{iface}` -> `{0.0.0.00000000}.{guid}`
pub fn extract_mmdevice_endpoint_id(winrt_id: &str) -> Option<String> {
    let trimmed = winrt_id.trim();
    if trimmed.is_empty() {
        return None;
    }

    let upper = trimmed.to_ascii_uppercase();
    if let Some(pos) = upper.find("SWD#MMDEVAPI#") {
        let rest = &trimmed[pos + "SWD#MMDEVAPI#".len()..];
        let endpoint = rest.split('#').next().unwrap_or("").trim();
        if endpoint.starts_with('{') && endpoint.ends_with('}') {
            return Some(endpoint.to_string());
        }
    }

    if trimmed.starts_with('{') && trimmed.ends_with('}') {
        return Some(trimmed.to_string());
    }

    None
}

/// 启动按需休眠的外部音频会话监控守护任务（非活跃时 0% CPU 且不持有任何 COM 句柄）
pub fn spawn_external_audio_monitor(
    control: Arc<ExternalAudioMonitorControl>,
    tx: UnboundedSender<ExternalAudioEvent>,
) {
    tokio::spawn(async move {
        loop {
            while !control.is_active() {
                control.notify.notified().await;
            }

            let ctrl_bg = Arc::clone(&control);
            let tx_bg = tx.clone();
            let res = tokio::task::spawn_blocking(move || {
                run_blocking_probe_session(ctrl_bg, tx_bg);
            })
            .await;

            if let Err(e) = res {
                log_warn(&format!("外部音频会话监控线程异常退出: {e}"));
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    });
}

#[cfg(windows)]
fn run_blocking_probe_session(
    control: Arc<ExternalAudioMonitorControl>,
    tx: UnboundedSender<ExternalAudioEvent>,
) {
    use windows::core::{Interface, HSTRING};
    use windows::Win32::Foundation::{RPC_E_CHANGED_MODE, S_OK};
    use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
    use windows::Win32::Media::Audio::{
        eMultimedia, eRender, AudioSessionStateActive, IAudioSessionControl2,
        IAudioSessionManager2, IMMDevice, IMMDeviceEnumerator, ISimpleAudioVolume,
        MMDeviceEnumerator,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
    };

    struct ComGuard {
        need_uninit: bool,
    }
    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.need_uninit {
                unsafe {
                    CoUninitialize();
                }
            }
        }
    }

    let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let _com_guard = ComGuard {
        need_uninit: hr.is_ok(),
    };
    if hr.is_err() && hr != RPC_E_CHANGED_MODE {
        log_warn(&format!("外部音频监控初始化 COM 失败: {hr:?}"));
        std::thread::sleep(Duration::from_millis(500));
        return;
    }

    let enumerator: IMMDeviceEnumerator =
        match unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) } {
            Ok(e) => e,
            Err(e) => {
                log_warn(&format!("创建 MMDeviceEnumerator 失败: {e:?}"));
                std::thread::sleep(Duration::from_millis(500));
                return;
            }
        };

    let resolve_session_manager = |enumerator: &IMMDeviceEnumerator| -> Option<IAudioSessionManager2> {
        let target_id = control
            .target_device_id
            .lock()
            .ok()
            .and_then(|g| g.clone());

        let device: IMMDevice = if let Some(ref raw_id) = target_id {
            if let Some(endpoint_id) = extract_mmdevice_endpoint_id(raw_id) {
                let h_id = HSTRING::from(endpoint_id.as_str());
                unsafe { enumerator.GetDevice(&h_id) }
                    .or_else(|_| unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eMultimedia) })
                    .ok()?
            } else {
                unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eMultimedia) }.ok()?
            }
        } else {
            unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eMultimedia) }.ok()?
        };

        unsafe { device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) }.ok()
    };

    let has_other_active_audio =
        |mgr: &IAudioSessionManager2, self_pid: u32| -> Result<bool, ()> {
            let session_enum = unsafe { mgr.GetSessionEnumerator() }.map_err(|_| ())?;
            let count = unsafe { session_enum.GetCount() }.map_err(|_| ())?;

            for idx in 0..count {
                let Ok(session) = (unsafe { session_enum.GetSession(idx) }) else {
                    continue;
                };
                let Ok(control2) = session.cast::<IAudioSessionControl2>() else {
                    continue;
                };

                // 1. 排除 KuYin 自身进程
                let pid = unsafe { control2.GetProcessId() }.unwrap_or(0);
                if pid == 0 || pid == self_pid {
                    continue;
                }

                // 2. 排除 Windows 系统提示音会话
                if unsafe { control2.IsSystemSoundsSession() } == S_OK {
                    continue;
                }

                // 3. 仅检测处于活跃态的外部会话
                let Ok(state) = (unsafe { control2.GetState() }) else {
                    continue;
                };
                if state != AudioSessionStateActive {
                    continue;
                }

                // 4. 排除在音量合成器中被静音或音量为 0 的会话，并结合真实电平峰值判断是否真正出声
                let mut session_vol = 1.0f32;
                if let Ok(simple_vol) = session.cast::<ISimpleAudioVolume>() {
                    if unsafe { simple_vol.GetMute() }
                        .map(|b| b.as_bool())
                        .unwrap_or(false)
                    {
                        continue;
                    }
                    session_vol = unsafe { simple_vol.GetMasterVolume() }.unwrap_or(1.0);
                    if session_vol <= 0.001 {
                        continue;
                    }
                }

                if let Ok(meter) = session.cast::<IAudioMeterInformation>() {
                    let peak = unsafe { meter.GetPeakValue() }.unwrap_or(0.0);
                    if peak * session_vol > PEAK_THRESHOLD {
                        return Ok(true);
                    }
                }
            }
            Ok(false)
        };

    let self_pid = std::process::id();
    let mut session_mgr: Option<IAudioSessionManager2> = resolve_session_manager(&enumerator);
    let mut active_streak_ms: u64 = 0;
    let mut silent_streak_ms: u64 = 0;
    let mut pause_signal_sent = false;
    let mut resume_signal_sent = false;

    while control.is_active() {
        if control.device_dirty.swap(false, Ordering::SeqCst) || session_mgr.is_none() {
            session_mgr = resolve_session_manager(&enumerator);
        }

        let is_auto_paused = control.auto_paused.load(Ordering::SeqCst);
        if !is_auto_paused {
            resume_signal_sent = false;
        }

        let has_other = match session_mgr.as_ref() {
            Some(mgr) => match has_other_active_audio(mgr, self_pid) {
                Ok(active) => active,
                Err(_) => {
                    // 设备拓扑失效（如热插拔切换），下轮自动重绑最新 IMMDevice
                    session_mgr = None;
                    false
                }
            },
            None => false,
        };

        if has_other {
            silent_streak_ms = 0;
            resume_signal_sent = false;

            if control.suppress_until_silent.load(Ordering::SeqCst) {
                active_streak_ms = 0;
            } else if !is_auto_paused && !pause_signal_sent {
                active_streak_ms = active_streak_ms.saturating_add(POLL_INTERVAL_MS);
                if active_streak_ms >= PAUSE_HOLD_MS {
                    pause_signal_sent = true;
                    active_streak_ms = 0;
                    let _ = tx.send(ExternalAudioEvent::ExternalAudioStarted);
                }
            }
        } else {
            active_streak_ms = 0;
            pause_signal_sent = false;
            silent_streak_ms = silent_streak_ms.saturating_add(POLL_INTERVAL_MS);

            if silent_streak_ms >= SUPPRESS_RELEASE_MS
                && control.suppress_until_silent.load(Ordering::SeqCst)
            {
                control
                    .suppress_until_silent
                    .store(false, Ordering::SeqCst);
            }

            if is_auto_paused && !resume_signal_sent && silent_streak_ms >= RESUME_HOLD_MS {
                resume_signal_sent = true;
                silent_streak_ms = 0;
                let _ = tx.send(ExternalAudioEvent::ExternalAudioStopped);
            }
        }

        std::thread::sleep(Duration::from_millis(POLL_INTERVAL_MS));
    }
}

#[cfg(not(windows))]
fn run_blocking_probe_session(
    control: Arc<ExternalAudioMonitorControl>,
    _tx: UnboundedSender<ExternalAudioEvent>,
) {
    while control.is_active() {
        std::thread::sleep(Duration::from_millis(POLL_INTERVAL_MS));
    }
}

#[cfg(test)]
mod tests {
    use super::extract_mmdevice_endpoint_id;

    #[test]
    fn test_extract_mmdevice_endpoint_id() {
        let winrt = r"\\?\SWD#MMDEVAPI#{0.0.0.00000000}.{12345678-1234-1234-1234-123456789abc}#{e6327cad-dcec-4949-ae8a-991e976a79d2}";
        assert_eq!(
            extract_mmdevice_endpoint_id(winrt).as_deref(),
            Some("{0.0.0.00000000}.{12345678-1234-1234-1234-123456789abc}")
        );

        let raw = "{0.0.0.00000000}.{abcdef01-2345-6789-abcd-ef0123456789}";
        assert_eq!(extract_mmdevice_endpoint_id(raw).as_deref(), Some(raw));

        assert_eq!(extract_mmdevice_endpoint_id(""), None);
        assert_eq!(extract_mmdevice_endpoint_id("invalid-device"), None);
    }
}
