use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::OnceLock;

use tauri::image::Image;
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, WebviewWindowBuilder};

use crate::player::PlaybackMode;
use crate::storage::{log_info, log_warn};
use crate::AppState;

use super::WindowManager;

const MAIN_TRAY_ID: &str = "kuyin-main-tray";

static WM_TASKBAR_CREATED_ID: AtomicU32 = AtomicU32::new(0);
static WATCHER_APP_HANDLE: OnceLock<AppHandle> = OnceLock::new();

pub struct TrayManager;

impl TrayManager {
    pub fn setup_tray(app: &AppHandle) -> Result<(), String> {
        Self::build_or_rebuild_tray(app)?;
        Self::start_taskbar_restart_watcher(app);
        Ok(())
    }

    pub fn build_or_rebuild_tray(app: &AppHandle) -> Result<(), String> {
        let _ = app.remove_tray_by_id(MAIN_TRAY_ID);

        let mut builder =
            TrayIconBuilder::with_id(MAIN_TRAY_ID).tooltip("酷音 KuYin - 超低内存音乐播放器");

        if let Ok(tray_img) = Image::from_bytes(include_bytes!("../../icons/tray-icon.png")) {
            builder = builder.icon(tray_img);
        } else if let Some(icon) = app.default_window_icon().cloned() {
            builder = builder.icon(icon);
        }

        builder
            .on_tray_icon_event(|tray, event| {
                if let TrayIconEvent::Click {
                    button,
                    button_state: MouseButtonState::Up,
                    ..
                } = event
                {
                    match button {
                        MouseButton::Left => Self::restore_or_create_window(tray.app_handle()),
                        MouseButton::Right => Self::popup_fluent_menu(tray.app_handle()),
                        _ => {}
                    }
                }
            })
            .build(app)
            .map_err(|e| format!("构建系统托盘图标失败: {e:?}"))?;

        log_info("系统托盘初始化就绪");
        Ok(())
    }

    fn popup_fluent_menu(app: &AppHandle) {
        if super::tray_menu::is_tray_menu_open() {
            return;
        }
        let handle = app.clone();
        tauri::async_runtime::spawn(async move {
            let state = handle.state::<AppState>();
            let snap = state.coordinator.get_snapshot().await;
            let cover_bgra = state.coordinator.peek_tray_cover_bgra().await;
            let is_dark = crate::resolve_is_dark(&state.db);
            let params = super::tray_menu::TrayMenuParams {
                is_dark,
                title: snap.current_track.as_ref().map(|t| t.name.clone()),
                subtitle: snap.current_track.as_ref().map(|t| t.singer.clone()),
                is_playing: snap.is_playing,
                mode: snap.mode.as_str().to_string(),
                cover_bgra,
            };
            let menu_handle = handle.clone();
            std::thread::spawn(move || {
                if let Some(action) = super::tray_menu::show_tray_menu(params) {
                    let h = menu_handle.clone();
                    let _ = menu_handle.run_on_main_thread(move || {
                        Self::handle_menu_action(&h, action);
                    });
                }
            });
        });
    }

    fn handle_menu_action(app: &AppHandle, action: &str) {
        match action {
            "show" => {
                Self::restore_or_create_window(app);
            }
            "settings" => {
                if app.get_webview_window("main").is_some() {
                    Self::restore_or_create_window(app);
                    let _ = app.emit("tray-navigate", "settings");
                } else {
                    {
                        let state = app.state::<AppState>();
                        if let Ok(mut guard) = state.pending_nav_tab.lock() {
                            *guard = Some("settings".to_string());
                        };
                    }
                    Self::restore_or_create_window(app);
                }
            }
            "play_pause" => {
                let handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    let state = handle.state::<AppState>();
                    let _ = state.coordinator.toggle_play_pause().await;
                });
            }
            "prev" => {
                let handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    let state = handle.state::<AppState>();
                    let _ = state.coordinator.previous().await;
                });
            }
            "next" => {
                let handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    let state = handle.state::<AppState>();
                    let _ = state.coordinator.next().await;
                });
            }
            "mode_sequence" | "mode_loop" | "mode_single" | "mode_shuffle" => {
                let mode = match action {
                    "mode_loop" => PlaybackMode::Loop,
                    "mode_single" => PlaybackMode::Single,
                    "mode_shuffle" => PlaybackMode::Shuffle,
                    _ => PlaybackMode::Sequence,
                };
                let handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    let state = handle.state::<AppState>();
                    state.coordinator.set_mode(mode).await;
                });
            }
            "quit" => {
                let handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    crate::graceful_exit_app(handle).await;
                });
            }
            _ => {}
        }
    }

    pub fn restore_or_create_window(app: &AppHandle) {
        let state = app.state::<AppState>();

        if let Some(win) = app.get_webview_window("main") {
            let is_dark = crate::resolve_is_dark(&state.db);
            crate::mark_window_revealed();
            WindowManager::resume_webview(&win);
            let _ = win.show();
            let _ = win.unminimize();
            let _ = win.set_focus();
            WindowManager::apply_win11_window_style(&win, is_dark);
        } else {
            log_info("从第 2 级托盘休眠状态重建 WebView2 主窗口...");
            if let Some(win_cfg) = app.config().app.windows.first() {
                if let Ok(builder) = WebviewWindowBuilder::from_config(app, win_cfg) {
                    if let Ok(win) = builder.build() {
                        WindowManager::setup_main_window(&win, app, &state.db);
                    }
                }
            }
        }
    }

    fn start_taskbar_restart_watcher(app: &AppHandle) {
        if WATCHER_APP_HANDLE.set(app.clone()).is_err() {
            return;
        }

        std::thread::spawn(|| unsafe {
            use windows::core::w;
            use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
            use windows::Win32::System::LibraryLoader::GetModuleHandleW;
            use windows::Win32::UI::WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, RegisterClassW,
                RegisterWindowMessageW, TranslateMessage, MSG, WINDOW_EX_STYLE, WINDOW_STYLE,
                WNDCLASSW, WS_EX_TOOLWINDOW,
            };

            unsafe extern "system" fn taskbar_wnd_proc(
                hwnd: HWND,
                msg: u32,
                wparam: WPARAM,
                lparam: LPARAM,
            ) -> LRESULT {
                let target_msg = WM_TASKBAR_CREATED_ID.load(Ordering::Relaxed);
                if target_msg != 0 && msg == target_msg {
                    log_warn("检测到资源管理器 explorer.exe 重启 (WM_TASKBARCREATED)，正在自动重建系统托盘...");
                    if let Some(app_handle) = WATCHER_APP_HANDLE.get() {
                        let h = app_handle.clone();
                        let _ = app_handle.run_on_main_thread(move || {
                            let _ = TrayManager::build_or_rebuild_tray(&h);
                        });
                    }
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }

            let wm_id = RegisterWindowMessageW(w!("TaskbarCreated"));
            WM_TASKBAR_CREATED_ID.store(wm_id, Ordering::Relaxed);

            let hinstance = GetModuleHandleW(None).unwrap_or_default();
            let class_name = w!("KuYinTaskbarCreatedWatcher");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(taskbar_wnd_proc),
                hInstance: hinstance.into(),
                lpszClassName: class_name,
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);

            // 顶层 0x0 隐藏工具窗口用于接收 HWND_BROADCAST 消息（不可改为 HWND_MESSAGE）
            let _hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW | WINDOW_EX_STYLE(0),
                class_name,
                w!(""),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                None,
                None,
                hinstance,
                None,
            );

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        });
    }
}
