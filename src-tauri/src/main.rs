// No console window in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod commands;
#[cfg(test)]
mod config_tests;
#[cfg(test)]
mod danmaku_fix_tests;
#[cfg(test)]
mod danmaku_recheck_tests;
#[cfg(test)]
mod danmaku_smooth_tests;
mod downgrade;
#[cfg(test)]
mod fix3_tests;
#[cfg(test)]
mod fix4_tests;
#[cfg(test)]
mod fix5_tests;
#[cfg(test)]
mod flow_tests;
#[cfg(test)]
mod installer_tests;
mod media_cmds;
mod member_cmds;
#[cfg(test)]
mod member_tests;
mod osc;
#[cfg(test)]
mod osc_fix1_tests;
#[cfg(test)]
mod osc_fix2_tests;
#[cfg(test)]
mod osc_tests;
#[cfg(test)]
mod phase3a_fix1_tests;
#[cfg(test)]
mod phase3a_tests;
#[cfg(test)]
mod phase3b_tests;
mod plays;
mod single;
mod state;
mod stats_cmds;
#[cfg(test)]
mod testkit;
mod theater;
#[cfg(test)]
mod theater_tests;
mod updates;

use aniwhale_mpv::embed;
use tauri::{Emitter, Manager};

/// What the start says when it does not go on: the database message as it
/// is (fix 4), anything else after 「啟動失敗」.
fn start_failed(e: &anyhow::Error) -> String {
    match e.chain().find_map(|c| c.downcast_ref::<anime_core::db::NotThisVersion>()) {
        Some(n) => n.to_string(),
        None => format!("anime-desktop 啟動失敗：{e:#}"),
    }
}

fn main() {
    // phase 3d part 1 (§7.6): the hidden `--db-downgrade-to-v2`, before
    // anything else and instead of the app (it takes the same lock itself)
    if downgrade::requested(std::env::args_os()) {
        #[cfg(windows)]
        let lock = || -> std::io::Result<Option<single::AppLocks>> {
            Ok(match single::acquire_app()? {
                Ok(l) if single::refusal(&single::others()).is_none() => Some(l),
                _ => None,
            })
        };
        #[cfg(not(windows))]
        let lock = || -> std::io::Result<Option<()>> { Ok(Some(())) };
        let out = downgrade::run(lock, state::data_dir_before_start().as_deref());
        let text = match &out {
            Ok(t) | Err(t) => t.clone(),
        };
        eprintln!("{text}");
        #[cfg(windows)]
        single::message(&text);
        std::process::exit(if out.is_ok() { 0 } else { 1 });
    }
    // one app at a time (owner 2026-11-28): one per Windows user, in every
    // logon session (fix 3, R3-01). A second start brings the open window to
    // the front (or says it is open in another session) and quits; an older
    // version still open stops this start before the database is touched.
    // The installer and the uninstaller hold the same lock while they change
    // the app's files (they never close the app): a start then says so
    #[cfg(windows)]
    let _one = match single::acquire_app() {
        Ok(Ok(locks)) => locks,
        Ok(Err(single::Taken::Running)) => {
            match single::others().first() {
                Some(o) => single::focus(o),
                None if single::installing() => single::message(single::INSTALLER_RUNNING),
                None => single::message(single::IN_ANOTHER_SESSION),
            }
            return;
        }
        Ok(Err(single::Taken::Older)) => {
            single::message(single::OLDER_RUNNING);
            return;
        }
        Err(e) => {
            single::message(&format!("anime-desktop 啟動失敗：{e}"));
            return;
        }
    };
    #[cfg(windows)]
    if let Some(why) = single::refusal(&single::others()) {
        single::message(&why);
        return;
    }
    // fix 4 (owner 2026-11-29): a database that is not this version's (a
    // test version's, a newer one) stops the start here, before the window
    // opens, and nothing is touched; the message names what to move aside.
    // (`AppState::new` checks again with the folder Tauri gives.)
    if let Some(dir) = state::data_dir_before_start() {
        if let Err(e) = anime_core::db::check_at_start(&dir.join(state::DB_FILE), &dir.join(state::JOURNAL_DIR)) {
            #[cfg(windows)]
            single::message(&start_failed(&e));
            #[cfg(not(windows))]
            eprintln!("{}", start_failed(&e));
            std::process::exit(1);
        }
    }
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .setup(|app| {
            // ANIME_DESKTOP_DATA_DIR: a separate data folder (testing a new
            // version without touching the owner's database); unset = the normal one
            let (dir, update_dir) = match state::data_dir_override() {
                Some(d) => (d.clone(), d.join("updates")),
                None => (app.path().app_data_dir()?, app.path().app_local_data_dir()?.join("updates")),
            };
            // a database that is not this version's stops here, nothing changed (fix 4)
            let st = match state::AppState::new(dir) {
                Ok(st) => st,
                Err(e) => {
                    #[cfg(windows)]
                    single::message(&start_failed(&e));
                    std::process::exit(1);
                }
            };
            let handle = app.handle().clone();
            st.set_events(move |event, payload| {
                let _ = handle.emit(event, payload);
            });
            // phase 3a: the player's host, a child window of the main window
            // (made here, on the main thread; mpv is started with --wid on it)
            #[cfg(windows)]
            if let Some(w) = app.get_webview_window("main") {
                match w.hwnd().map_err(anyhow::Error::from).and_then(|h| embed::win::create_host(h.0 as isize)) {
                    Ok(host) => st.embed.attach(Box::new(embed::win::WinHost::new(app.handle().clone(), host))),
                    Err(e) => eprintln!("播放器無法嵌進 app 視窗，改用 mpv 自己的視窗：{e:#}"),
                }
            }
            app.manage(st.clone());
            let eps = updates::endpoints(app.handle());
            app.manage(updates::Updates::new(update_dir, &app.package_info().version.to_string(), updates::configured(&eps)));
            updates::start(app.handle().clone(), st.clone());
            // phase 3c: 觀看通知 left from the last run are sent in the background
            member_cmds::start(st.clone());
            // phase 3d (review H3): 放映廳 last positions the last run could not write
            theater::flush_pending_later(&st);
            // issue #52: the 放映廳 operations 0.1.1 kept (their ack had no
            // purchase number) go before anything reads them
            if let Ok(db) = st.db() {
                let _ = theater::drop_unsound_pending_plans(&db);
            }
            // plays the last run left were ended as local events at start-up;
            // a watched one gets its reviewed diff prepared like any other (it
            // waits for the owner's confirmation; nothing is sent)
            std::thread::spawn(move || {
                let works: std::collections::BTreeSet<i64> = st
                    .recovered
                    .lock()
                    .unwrap()
                    .iter()
                    .filter_map(|r| match r.end {
                        anime_core::store::PlayEnd::Recorded { work_id, watched: true, .. } => Some(work_id),
                        _ => None,
                    })
                    .collect();
                for w in works {
                    let _ = st.db().and_then(|db| {
                        let trakt = st.trakt(&db)?;
                        anime_core::sync::prepare_plan(&db, &trakt, w)
                    });
                }
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::app_status,
            commands::app_info,
            commands::settings_get,
            commands::settings_set,
            commands::set_live_write,
            commands::set_show_rating_write,
            commands::trakt_status,
            commands::trakt_login,
            commands::trakt_login_cancel,
            commands::trakt_login_reopen,
            commands::trakt_logout,
            commands::calendar,
            commands::work_art,
            commands::bangumi_subject,
            commands::add_work,
            commands::shelf,
            commands::work_detail,
            commands::set_shelf,
            commands::remove_work,
            commands::rate_work,
            commands::mark_watched,
            commands::pick_folder,
            commands::add_folder,
            commands::folders,
            commands::work_titles,
            commands::rescan_folder,
            commands::set_folder_work,
            commands::remove_folder,
            commands::play_file,
            commands::compute_mapping,
            commands::trakt_search,
            commands::set_manual_mapping,
            commands::confirm_mapping,
            commands::skip_mapping,
            commands::refresh_tables,
            commands::prepare_plan,
            commands::plans,
            commands::confirm_plan_dry_run,
            commands::confirm_plan_live,
            commands::abort_send,
            commands::discard_plan,
            commands::holds,
            commands::release_hold,
            commands::write_log,
            media_cmds::media_settings,
            media_cmds::set_media_flag,
            media_cmds::save_danmaku_site,
            media_cmds::remove_device_token,
            media_cmds::set_scoring,
            media_cmds::add_source_feed,
            media_cmds::remove_source_feed,
            media_cmds::set_danmaku_style,
            media_cmds::find_sources,
            media_cmds::bt_play,
            media_cmds::cache_play,
            media_cmds::cache_list,
            media_cmds::cache_delete,
            media_cmds::now_playing,
            media_cmds::danmaku_status,
            media_cmds::danmaku_set_offset,
            media_cmds::danmaku_set_enabled,
            media_cmds::danmaku_pick,
            media_cmds::danmaku_recheck,
            media_cmds::work_media,
            media_cmds::shelf_media,
            media_cmds::player_view,
            media_cmds::player_stop,
            media_cmds::player_fullscreen,
            // phase 3b: the 統計 page (reads only; the refresh writes the cache table)
            stats_cmds::stats_dashboard,
            stats_cmds::stats_refresh,
            stats_cmds::stats_open_moviehub,
            // phase 3c: member mode
            member_cmds::member_status,
            member_cmds::member_login,
            member_cmds::member_login_browser,
            member_cmds::member_login_cancel,
            member_cmds::member_login_reopen,
            member_cmds::member_logout,
            member_cmds::member_set_admin_base,
            member_cmds::member_calendar,
            member_cmds::member_statistics,
            member_cmds::member_picks,
            member_cmds::member_draw,
            member_cmds::member_pick_progress,
            member_cmds::member_watch_queue,
            member_cmds::member_flush_watches,
            // phase 3d: 放映廳 (member mode only; theater-not-member otherwise)
            theater::theater_identity,
            theater::theater_status,
            theater::theater_lookup,
            theater::theater_search,
            theater::theater_item,
            theater::theater_play,
            theater::theater_mapping,
            theater::theater_set_link,
            theater::theater_set_episode,
            theater::theater_open_site,
            updates::update_status,
            updates::update_check,
            updates::update_install,
            updates::set_auto_update,
        ])
        .build(tauri::generate_context!())
        .expect("error while building anime-desktop");
    app.run(|handle, event| {
        // phase 3a: the window moved to a display with another scale: the
        // player's host is placed again at the new scale
        if let tauri::RunEvent::WindowEvent { event: tauri::WindowEvent::ScaleFactorChanged { .. }, .. } = &event {
            if let Some(st) = handle.try_state::<state::AppState>() {
                st.embed.replace();
            }
        }
        // closing the app: BT stops for good (every torrent leaves the
        // session, DHT and the port close), BT and cache players close, then
        // every play is ended with its last progress (H06, H07)
        if let tauri::RunEvent::Exit = event {
            if let Some(st) = handle.try_state::<state::AppState>() {
                let was_playing = !st.plays.all().is_empty();
                plays::end_all_at_exit(&st);
                // 自動更新: a downloaded new version is installed now (not
                // when something played or Trakt is being written to)
                updates::at_exit(handle, &st, was_playing);
            }
        }
    });
}
