use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use tokio::sync::{mpsc::UnboundedSender, Notify};

use crate::storage::log_warn;

const POLL_INTERVAL_MS: u64 = 250;
const PAUSE_HOLD_MS: u64 = 2000;
const RESUME_HOLD_MS: u64 = 1500;
const SUPPRESS_RELEASE_MS: u64 = 750;
const PEAK_THRESHOLD: f32 = 0.005;

#[derive(Clone, Debug)]
pub enum ExternalAudioEvent {
    ExternalAudioStarted,
    ExternalAudioStopped,
}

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

                let pid = unsafe { control2.GetProcessId() }.unwrap_or(0);
                if pid == 0 || pid == self_pid {
                    continue;
                }

                if unsafe { control2.IsSystemSoundsSession() } == S_OK {
                    continue;
                }

                let Ok(state) = (unsafe { control2.GetState() }) else {
                    continue;
                };
                if state != AudioSessionStateActive {
                    continue;
                }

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
            } else if !is_auto_paused {
                active_streak_ms = active_streak_ms.saturating_add(POLL_INTERVAL_MS);
                if active_streak_ms >= PAUSE_HOLD_MS {
                    active_streak_ms = 0;
                    let _ = tx.send(ExternalAudioEvent::ExternalAudioStarted);
                }
            }
        } else {
            active_streak_ms = 0;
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
