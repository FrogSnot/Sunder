mod audio;
pub mod config;
mod db;
pub mod discord;
mod downloads;
mod error;
mod extraction;
mod ipc;
pub mod models;
mod process;
pub mod scrobbling;

use tauri::{Emitter, Manager};
use crate::config::ConfigManager;
use audio::AudioHandle;
use db::SearchCache;
use downloads::DownloadManager;
use extraction::Extractor;

#[cfg(mobile)]
#[tauri::mobile_entry_point]
fn run_mobile() {
    run(None);
}

/// The token supplied through the environment at startup. Kept in memory so a
/// live settings change can keep outranking a token stored in config.json,
/// even though the value was removed from the environment for child process
/// safety.
pub struct EnvListenBrainzToken(pub Option<String>);

pub fn run(listenbrainz_token: Option<String>) {
    tauri::Builder::default()
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_window_state::Builder::default().build())
        .setup(move |app| {
            let data_dir = app
                .path()
                .app_data_dir()
                .unwrap_or_else(|_| std::env::current_dir().unwrap().join("sunder_data"));

            app.manage(SearchCache::new(&data_dir).expect("failed to init database"));

            let config_mgr = ConfigManager::new(&data_dir);
            let scrobbling_env_token = listenbrainz_token.clone();
            app.manage(AudioHandle::new(
                app.handle().clone(),
                scrobbling::Scrobbler::new(config_mgr.get().scrobbling, listenbrainz_token),
            ));
            app.manage(Extractor::new(&data_dir));
            app.manage(DownloadManager::new(&data_dir));

            let drpc = discord::DiscordPresence::new();
            drpc.set_enabled(config_mgr.get().discord_rpc_enabled);
            app.manage(config_mgr);
            app.manage(drpc);
            app.manage(EnvListenBrainzToken(scrobbling_env_token));

            // System Tray Setup
            use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
            use tauri::tray::{TrayIconBuilder, TrayIconEvent, MouseButton};

            let play_pause = MenuItem::with_id(app, "play_pause", "Play / Pause", true, None::<&str>)?;
            let next = MenuItem::with_id(app, "next", "Next Track", true, None::<&str>)?;
            let prev = MenuItem::with_id(app, "prev", "Previous Track", true, None::<&str>)?;
            let show = MenuItem::with_id(app, "show", "Show Window", true, None::<&str>)?;
            let restart = MenuItem::with_id(app, "restart", "Restart App", true, None::<&str>)?;
            let exit = MenuItem::with_id(app, "exit", "Exit Sunder", true, None::<&str>)?;

            let tray_menu = Menu::with_items(
                app,
                &[
                    &play_pause,
                    &next,
                    &prev,
                    &PredefinedMenuItem::separator(app)?,
                    &show,
                    &restart,
                    &exit,
                ],
            )?;

            let _tray = TrayIconBuilder::new()
                .icon(app.default_window_icon().unwrap().clone())
                .on_menu_event(|app: &tauri::AppHandle, event| {
                    match event.id.as_ref() {
                        "play_pause" => {
                            let _ = app.emit("media-toggle", ());
                        }
                        "next" => {
                            let _ = app.emit("media-next", ());
                        }
                        "prev" => {
                            let _ = app.emit("media-previous", ());
                        }
                        "show" => {
                            if let Some(window) = app.get_webview_window("main") {
                                let _ = window.show();
                                let _ = window.set_focus();
                            }
                        }
                        "restart" => {
                            app.restart();
                        }
                        "exit" => {
                            app.exit(0);
                        }
                        _ => {}
                    }
                })
                .on_tray_icon_event(|tray: &tauri::tray::TrayIcon, event| {
                    if let TrayIconEvent::Click { button: MouseButton::Left, .. } = event {
                        if let Some(window) = tray.app_handle().get_webview_window("main") {
                            let _ = window.show();
                            let _ = window.set_focus();
                        }
                    }
                })
                .menu(&tray_menu)
                .show_menu_on_left_click(false) // This is key for Tauri v2 to prevent menu on left click
                .build(app)?;

            // Wayland Icon Fix & Window Decoration
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.set_icon(app.default_window_icon().unwrap().clone());
            }

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            ipc::commands::search,
            ipc::commands::search_local,
            ipc::commands::play_track,
            ipc::commands::get_subtitles,
            ipc::commands::get_lyrics_cache,
            ipc::commands::save_lyrics_cache,
            ipc::commands::get_lyric_offset,
            ipc::commands::set_lyric_offset,
            ipc::commands::import_yt_playlist,
            ipc::commands::pause,
            ipc::commands::resume,
            ipc::commands::stop,
            ipc::commands::set_volume,
            ipc::commands::seek,
            ipc::commands::get_playback_state,
            ipc::commands::create_playlist,
            ipc::commands::list_playlists,
            ipc::commands::delete_playlist,
            ipc::commands::rename_playlist,
            ipc::commands::add_to_playlist,
            ipc::commands::remove_from_playlist,
            ipc::commands::playlists_containing_track,
            ipc::commands::get_playlist_tracks,
            ipc::commands::reorder_playlist_tracks,
            ipc::commands::get_recently_played,
            ipc::commands::get_explore,
            ipc::commands::prefetch_track,
            ipc::commands::set_eq_gains,
            ipc::commands::set_eq_enabled,
            ipc::commands::get_eq_settings,
            ipc::commands::get_config,
            ipc::commands::set_config,
            ipc::commands::set_repeat_mode,
            ipc::commands::set_speed,
            ipc::commands::export_playlist_json,
            ipc::commands::import_playlist_json,
            ipc::commands::get_tracks_by_ids,
            ipc::commands::open_url,
            ipc::commands::refresh_yt_playlist,
            ipc::commands::download_track,
            ipc::commands::download_tracks,
            ipc::commands::download_playlist,
            ipc::commands::delete_download,
            ipc::commands::is_track_downloaded,
            ipc::commands::list_downloaded_ids,
            ipc::commands::get_downloads,
            ipc::commands::get_downloads_size,
            ipc::commands::get_download_sizes,
            ipc::commands::retry_audio_device,
            ipc::commands::ytdlp_status,
            ipc::commands::ytdlp_update,
            ipc::commands::set_cookie_source,
        ])
        .run(tauri::generate_context!())
        .expect("failed to run Sunder");
}
