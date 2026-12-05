//! BiliMusic Tauri 2 应用入口(P0 桥接脚手架)。
//!
//! P0 不引入任何插件、托盘、悬浮窗或登录窗;窗口行为只用 tauri.conf.json 的默认配置。

mod commands;
pub mod disguise;
pub mod downloads;
pub mod float;
pub mod migrate;
pub mod song_detail;
pub mod weblogin;
pub mod store;
pub mod update;

pub mod audio_capture;
pub mod api;
pub mod backup;
pub mod media;

use commands::*;
use tauri::Manager;

/// 供集成测试调用的图片登记助手(命令本体需要对话框,不可测)。
pub use commands::pick_image_from;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        // 单实例必须在最前注册:第二实例启动时聚焦已有窗口后退出
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            use tauri::Manager;
            if let Some(win) = app.get_webview_window("main") {
                let _ = win.show();
                let _ = win.unminimize();
                let _ = win.set_focus();
            }
        }))
        .invoke_handler(tauri::generate_handler![
            // api (34)
            api_artist_detail,
            api_artist_songs,
            api_bili_search,
            api_bili_suggest,
            api_chart_catalog,
            api_chart_songs,
            api_comments,
            api_desktop_sources,
            api_find_artist,
            api_get_recognize_token,
            api_kugou_artist_songs,
            api_kugou_search,
            api_kugou_search_artists,
            api_kugou_search_playlists,
            api_netease_artist_detail,
            api_netease_artist_songs,
            api_netease_find_artist,
            api_netease_personalized,
            api_netease_playlist_meta,
            api_netease_playlist_songs,
            api_netease_search,
            api_netease_search_artists,
            api_netease_search_playlists,
            api_qq_artist_songs,
            api_qq_search,
            api_qq_search_artists,
            api_qq_search_playlists,
            api_recognize_audio,
            api_set_recognize_token,
            api_song_climax,
            api_song_detail,
            api_song_hot,
            api_song_wiki,
            api_source_playlist_songs,
            // app (13)
            app_backup_create,
            app_check_update,
            app_clear_cache,
            app_copy,
            app_factory_reset,
            app_open_cache_dir,
            app_open_external,
            app_pick_local_audio,
            app_pick_lyric_file,
            app_relaunch,
            app_restore_backup,
            app_set_window_effect,
            app_version,
            // audio (1)
            audio_prepare,
            // auth (17)
            auth_bili_cookie_login,
            auth_bili_logout,
            auth_bili_qrpoll,
            auth_bili_qrstart,
            auth_bili_web_login,
            auth_kg_logout,
            auth_kg_qrpoll,
            auth_kg_qrstart,
            auth_ne_captcha,
            auth_ne_login_captcha,
            auth_ne_login_password,
            auth_ne_logout,
            auth_ne_qrpoll,
            auth_ne_qrstart,
            auth_ne_web_login,
            auth_qq_logout,
            auth_qq_web_login,
            // bili (6)
            bili_fav_folders,
            bili_fav_page,
            bili_history_page,
            bili_import_fav,
            bili_import_history,
            bili_report_watch,
            // disguise (3)
            disguise_create,
            disguise_icon,
            disguise_presets,
            // download (7)
            download_add,
            download_cancel,
            download_choose_dir,
            download_clear,
            download_open_dir,
            download_open_file,
            download_remove_record,
            // float (11)
            float_control,
            float_fit_width,
            float_menu_close,
            float_menu_get,
            float_menu_open,
            float_menu_set,
            float_open_main,
            float_reset_bounds,
            float_set_bounds,
            float_show,
            float_state,
            // kugou (2)
            kugou_import_playlist,
            kugou_user_playlists,
            // library (20)
            library_add_listen_time,
            library_add_recent,
            library_add_search_history,
            library_add_song,
            library_add_to_playlist,
            library_clear_recent,
            library_clear_search_history,
            library_create_playlist,
            library_dedupe_favorites,
            library_delete_playlist,
            library_get,
            library_get_favorites,
            library_import_source_playlist,
            library_remove_from_playlist,
            library_remove_search_history,
            library_reset_settings,
            library_set_setting,
            library_sync_playlist,
            library_toggle_favorite,
            library_update_playlist,
            // lyrics (2)
            lyrics_get,
            lyrics_set_song_offset,
            // netease (4)
            netease_import_playlist,
            netease_play_record,
            netease_scrobble,
            netease_user_playlists,
            // pages (1)
            pages_get,
            // playback (1)
            playback_save_resume,
            // playlist (1)
            playlist_import_by_link,
            // qishui (7)
            qishui_account,
            qishui_import_playlist,
            qishui_logout,
            qishui_playlist_tracks,
            qishui_request,
            qishui_search,
            qishui_user_playlists,
            // qq (4)
            qq_import_playlist,
            qq_recent_play,
            qq_report_recently,
            qq_user_playlists,
            // search (1)
            search_suggest,
            // settings (1)
            settings_pick_image,
            // window (7)
            window_close,
            window_close_decide,
            window_is_fullscreen,
            window_maximize_toggle,
            window_minimize,
            window_set_fullscreen,
            window_toggle_fullscreen,
        ])
        // bmedia:// 自定义协议(封面代理/本地文件/远程流代理)。
        // 异步注册:handler 内部走 async(远程抓取),用 responder 回填响应。
        .register_asynchronous_uri_scheme_protocol("bmedia", |_ctx, request, responder| {
            tauri::async_runtime::spawn(async move {
                responder.respond(media::protocol::handle_bmedia(request).await);
            });
        })
        .setup(|app| {
            // 注册 B站字幕 hook 给歌词聚合层(避免 lyrics 模块静态依赖 bilibili)
            crate::api::lyrics::install_bili_subtitle_hook(crate::api::bilibili::bili_subtitle_hook);
            // 网易云风控验证窗需要 AppHandle(API 层拿不到),启动时登记一次
            crate::weblogin::install_app_handle(app.handle().clone());
            // QQ 播放记录上报需要登录 cookie:注入 store 读取实现
            crate::api::qq_search::set_cookie_provider(|| {
                crate::store::get_library()
                    .pointer("/qqAuth/cookie")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string()
            });
            // 应用数据目录(由 tauri.conf.json 的 identifier 决定:
            // 现在是 %APPDATA%/BiliMusicNova;更名前是 %APPDATA%/BiliMusic)。
            let data_dir = app.path().app_data_dir()?;
            // 更名后旧目录数据仍在原处 —— 首次启动时搬过来(只搬一次,不覆盖)。
            // 必须在 store::init 之前,否则会以空曲库初始化再被覆盖。
            migrate::migrate_and_log(&data_dir);
            // 曲库持久化初始化(library.json 读写)
            store::init(data_dir.clone())?;
            media::cache::init(data_dir)?;
            // 登录态恢复(必须在 store 初始化之后):
            // 1) Electron 遗留的 enc:* DPAPI 密文 → 无损搬进系统凭据管理器(需重新登录);
            // 2) 凭据管理器里的可用凭据 → 注入各平台客户端的内存态。
            crate::api::auth::restore_credentials_at_startup();
            // 启动应用窗口材质(Mica/Acrylic)
            if let Some(win) = app.get_webview_window("main") {
                let effect = crate::store::get_settings()
                    .get("windowEffect")
                    .and_then(|v| v.as_str())
                    .unwrap_or("acrylic")
                    .to_string();
                crate::commands::apply_window_effect(&win, &effect);
            }
            // 托盘(隐藏到后台后可唤回)
            // 上次未完成的下载标错
            crate::downloads::finalize_stale();
            setup_tray(app.handle())?;
            // 恢复上次悬浮歌词窗状态
            let float_on = crate::store::get_settings()
                .get("floatLyric")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let float_locked = crate::store::get_settings()
                .get("floatLyricLocked")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            crate::float::set_locked(float_locked);
            if float_on {
                crate::float::show(app.handle(), true);
            }
            Ok(())
        })
        // 关闭拦截(对齐 Electron closeBehavior: ask / tray / quit)
        .on_window_event(|window, ev| {
            match ev {
                tauri::WindowEvent::CloseRequested { api, .. } => {
                    let behavior = crate::store::get_settings()
                        .get("closeBehavior")
                        .and_then(|v| v.as_str())
                        .unwrap_or("ask")
                        .to_string();
                    match behavior.as_str() {
                        "quit" => {
                            crate::commands::flush_store();
                        }
                        "tray" => {
                            api.prevent_close();
                            let _ = window.hide();
                        }
                        _ => {
                            // ask:阻止关闭,通知渲染层弹窗决定
                            api.prevent_close();
                            use tauri::Emitter;
                            let _ = window.emit("window:closeAsk", ());
                        }
                    }
                }
                tauri::WindowEvent::Destroyed => {
                    crate::commands::flush_store();
                }
                _ => {}
            }
        })
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

/// 托盘图标 + 菜单(打开主窗口 / 退出),与 Electron 版一致。
fn setup_tray(app: &tauri::AppHandle) -> tauri::Result<()> {
    use tauri::menu::{Menu, MenuItem};
    use tauri::tray::TrayIconBuilder;
    use tauri::Manager;

    let open = MenuItem::with_id(app, "open", "打开主窗口", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open, &quit])?;
    let icon = app
        .default_window_icon()
        .cloned()
        .ok_or_else(|| tauri::Error::AssetNotFound("default window icon".into()))?;
    TrayIconBuilder::with_id("main-tray")
        .icon(icon)
        .tooltip("BiliMusic Nova 正在后台运行")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "open" => {
                if let Some(win) = app.get_webview_window("main") {
                    let _ = win.show();
                    let _ = win.set_focus();
                }
            }
            "quit" => {
                crate::commands::flush_store();
                app.exit(0);
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let tauri::tray::TrayIconEvent::Click {
                button: tauri::tray::MouseButton::Left,
                ..
            } = event
            {
                let app = tray.app_handle();
                if let Some(win) = app.get_webview_window("main") {
                    let _ = win.show();
                    let _ = win.set_focus();
                }
            }
        })
        .build(app)?;
    Ok(())
}
