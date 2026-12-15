pub mod addon_update;
pub mod autostart;
pub mod chatlog;
pub mod commands;
pub mod game_folder;
pub mod game_running;
pub mod inbox;
pub mod key;
pub mod notify;
pub mod problems;
pub mod queue;
pub mod raids;
pub mod reserves;
pub mod savedvars;
pub mod site_link;
pub mod throttle;
pub mod tray;
pub mod updater;
pub mod upload;

use tauri::{Emitter, Manager, WindowEvent};

use chatlog::follower::{self, Follower, Tail, CHAT_LOG_EVENT};
use commands::Engine;
use key::{KeyEngine, SiteClient, SystemStore, SETTINGS_FILE};
use queue::Queue;
use raids::{Poller, Timing as RaidsTiming, RAIDS_EVENT};
use reserves::{Inputs, Reserves, RESERVES_EVENT};
use savedvars::choice::{Choices, RAID_CHOICE_EVENT};
use savedvars::watcher::{Event, Timing, Watcher};
use std::sync::{Arc, Mutex};
use upload::{Runner, SYNC_STATUS_EVENT};

pub fn run() {
    tauri::Builder::default()
        .plugin(
            tauri_plugin_autostart::Builder::new()
                .args([autostart::LOGIN_ARG])
                .build(),
        )
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(updater::Updates::default())
        .manage(Arc::new(addon_update::AddonUpdates::new(
            addon_update::GitHub::default(),
        )))
        .setup(|app| {
            // A missing folder only means the staging setting can't be saved later, which
            // `set_staging_site` reports; the window still opens.
            let data_dir = app.path().app_data_dir()?;
            let _ = std::fs::create_dir_all(&data_dir);
            let folders = Arc::new(game_folder::GameFolderStore::new(
                data_dir.join(SETTINGS_FILE),
            ));
            app.manage(Arc::clone(&folders));
            app.manage(autostart::SettingsPath(data_dir.join(SETTINGS_FILE)));
            let engine = Engine::new(KeyEngine::open(
                data_dir.join(SETTINGS_FILE),
                SystemStore::default(),
                SiteClient::default(),
            ));
            // One waiting list for the whole app; the add-on reader and chat log follower
            // add to it through this same lock. A damaged file shows in the status.
            let queue = Arc::new(Mutex::new(Queue::open(data_dir.join(queue::FILE_NAME))));
            let handle = app.handle().clone();
            let runner = Runner::start(
                engine.clone(),
                Arc::clone(&queue),
                SiteClient::default(),
                move |status| {
                    let _ = handle.emit(SYNC_STATUS_EVENT, status);
                },
            );
            app.manage(runner.clone());
            // The upcoming raids, kept fresh while the window is hidden. #61 shows them;
            // the inbox and chat log work read `Poller::view`.
            let handle = app.handle().clone();
            let raids = Poller::start(
                engine.clone(),
                SiteClient::default(),
                RaidsTiming::default(),
                move |view| {
                    let _ = handle.emit(RAIDS_EVENT, view);
                },
            );
            app.manage(raids.clone());
            // The reserves for those raids, written into the add-on's inbox when they change.
            // The game saving its variables (at `/reload`) tells it the officer reloaded.
            let (handle, remembered) = (app.handle().clone(), Arc::clone(&folders));
            let reserves_raids = raids.clone();
            let running_in = Arc::clone(&folders);
            let sent = Arc::clone(&queue);
            let reserves = Reserves::start(
                engine.clone(),
                Inputs {
                    source: SiteClient::default(),
                    raids: move || reserves_raids.view(),
                    target: move || match remembered.remembered() {
                        game_folder::FolderOutcome::Found(install) => Some(inbox::path_in(
                            std::path::Path::new(&install.version_folder),
                        )),
                        _ => None,
                    },
                    now: || chrono::Utc::now().timestamp(),
                    game: move || match running_in.remembered() {
                        game_folder::FolderOutcome::Found(install) => {
                            game_running::check(std::path::Path::new(&install.version_folder))
                        }
                        _ => game_running::GameStatus::Unknown,
                    },
                    // A void this helper sent asks for no reload (ADDON-SPEC 7.3).
                    voided_here: move |key: &str| {
                        sent.lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .voided_here(key)
                    },
                    timing: reserves::Timing::default(),
                },
                move |view| {
                    let _ = handle.emit(RESERVES_EVENT, view);
                },
            );
            app.manage(reserves.clone());
            // The chat log, followed for the add-on's award lines, with the raids and bosses
            // of the snapshots the reserves fetched.
            let (handle, remembered, known) =
                (app.handle().clone(), Arc::clone(&folders), reserves.clone());
            app.manage(Tail::start(
                Follower::open(data_dir.join(follower::FILE_NAME)),
                move || match remembered.remembered() {
                    game_folder::FolderOutcome::Found(install) => {
                        Some(install.version_folder.into())
                    }
                    _ => None,
                },
                move || known.known_raids(),
                Arc::clone(&queue),
                follower::POLL,
                move |event| {
                    let _ = handle.emit(CHAT_LOG_EVENT, event);
                },
            ));
            // The add-on's saved file, read when the game saves it. The status and error
            // display come with the sync window. How the raid was chosen goes to the window.
            let (handle, choices) = (app.handle().clone(), Arc::new(Choices::default()));
            app.manage(choices.clone());
            let watcher = Watcher::start(
                move || match folders.remembered() {
                    game_folder::FolderOutcome::Found(install) => {
                        Some(install.version_folder.into())
                    }
                    _ => None,
                },
                Arc::clone(&queue),
                Timing::default(),
                move |event| {
                    if let Event::Read(reading) = event {
                        reserves.game_saved(reading.saved_at);
                        if let Some(choice) = choices.record(&reading) {
                            let _ = handle.emit(RAID_CHOICE_EVENT, choice);
                        }
                    }
                },
            );
            let problems_readings = watcher.latest_reader();
            app.manage(watcher);
            // Problems are deliberately read only while the window is open. The poller
            // retains raid details while they are upcoming so the last awarded raid remains
            // available through the next morning.
            let (problems_raids, problems_runner) = (raids.clone(), runner.clone());
            let handle = app.handle().clone();
            let problems = problems::poller::Poller::start(
                engine.clone(),
                problems::poller::Inputs {
                    source: SiteClient::default(),
                    raids: move || problems_raids.view(),
                    readings: problems_readings,
                    own_refusals: move |readings: &[savedvars::Reading]| {
                        problems::poller::own_refusals(readings, &problems_runner.status())
                    },
                    now: || chrono::Utc::now().timestamp(),
                    history_path: data_dir.join("problems-raids.json"),
                },
                problems::poller::Timing::default(),
                move |view| {
                    let _ = handle.emit(problems::poller::PROBLEMS_EVENT, view);
                },
            );
            runner.on_problem({
                let problems = problems.clone();
                move || problems.upload_answered()
            });
            app.manage(problems);
            app.manage(engine);
            app.manage(queue);
            tray::build(app.handle())?;
            notify::open_window_on_click(app.handle())?;
            // The window starts hidden (tauri.conf.json). Opened by the officer it shows;
            // started by the login item, only the tray is visible.
            if !autostart::started_at_login(std::env::args()) {
                if let Some(window) = app.get_webview_window("main") {
                    let _ = window.show();
                    app.state::<problems::poller::Poller>().set_visible(true);
                }
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::connect_key,
            commands::check_stored_key,
            commands::remove_stored_key,
            commands::get_staging,
            commands::set_staging_site,
            commands::search_game_folder,
            commands::check_picked_game_folder,
            commands::remember_game_version,
            commands::get_remembered_game_folder,
            commands::get_sync_status,
            commands::clear_refused,
            commands::get_raids,
            commands::get_reserves,
            commands::get_problems,
            commands::get_raid_choice,
            commands::check_for_update,
            commands::install_update,
            commands::restart_after_update,
            updater::open_update_notes,
            commands::check_addon_update,
            commands::install_addon,
            addon_update::open_addon_notes,
            site_link::open_loot_log,
            site_link::open_officer_area,
            tray::set_tray_status,
            notify::raise_notification,
            notify::is_window_visible,
            autostart::get_start_at_login,
            autostart::set_start_at_login,
            autostart::finish_login_setup,
        ])
        .on_window_event(|window, event| {
            match event {
                WindowEvent::CloseRequested { api, .. } => {
                    api.prevent_close();
                    let _ = window.hide();
                    window
                        .app_handle()
                        .state::<problems::poller::Poller>()
                        .set_visible(false);
                    let _ = window.emit(notify::WINDOW_VISIBLE_EVENT, false);
                }
                // The menu bar's brightness follows the system theme, so the icon is redrawn.
                WindowEvent::ThemeChanged(_) => tray::refresh(window.app_handle()),
                _ => {}
            }
        })
        .run(tauri::generate_context!())
        .expect("error while running the Bureaucracy Forever Helper");
}
