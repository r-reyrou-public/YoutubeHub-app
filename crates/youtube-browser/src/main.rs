#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod ai;
mod ai_cli;
mod auth;
mod bookmarks;
mod bridge;
mod category_feed;
mod channel_sort;
mod db;
mod dpapi;
mod gesture;
mod innertube;
mod model;
mod mpv;
mod overlay;
mod page_cache;
mod playback_log;
mod stream;
mod ui;
mod webplaylist;
mod win;

use std::sync::{Arc, Mutex};

use model::parse_youtube_input;
use win::{
    IpcCommand, app_data_dir, load_window_bounds, parse_cli_args, send_to_existing_instance,
    show_error_dialog, start_ipc_server, try_acquire_single_instance,
};

fn app_icon() -> egui::IconData {
    let image = image::load_from_memory(include_bytes!("../assets/icon.png"))
        .expect("assets/icon.png")
        .into_rgba8();
    egui::IconData {
        width: image.width(),
        height: image.height(),
        rgba: image.into_raw(),
    }
}

fn main() -> eframe::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let initial_cmd = parse_cli_args(&args);

    let _instance_guard = match try_acquire_single_instance() {
        Some(guard) => guard,
        None => {
            let cmd = initial_cmd.unwrap_or(IpcCommand::Focus);
            let _ = send_to_existing_instance(&cmd);
            return Ok(());
        }
    };

    let data_dir = app_data_dir();
    let db_path = data_dir.join("browser.db");
    let opened_db = match db::BrowserDb::open(&db_path) {
        Ok(db) => db,
        Err(e) => {
            show_error_dialog(
                "YouTube Hub - 起動エラー",
                &format!(
                    "SQLite データベースの初期化に失敗しました。\nパス: {}\n詳細: {e}",
                    db_path.display()
                ),
            );
            std::process::exit(1);
        }
    };
    let db = Arc::new(Mutex::new(opened_db));

    let initial_target = initial_cmd.and_then(|c| match c {
        IpcCommand::OpenInput(input) => Some(parse_youtube_input(&input)),
        IpcCommand::Focus => None,
    });

    let bounds = load_window_bounds(&data_dir);
    let viewport = egui::ViewportBuilder::default()
        .with_title("YouTube Hub")
        .with_icon(app_icon())
        .with_position(egui::pos2(bounds.x, bounds.y))
        .with_inner_size([bounds.width.max(720.0), bounds.height.max(480.0)])
        .with_min_inner_size([720.0, 480.0])
        .with_maximized(bounds.maximized);

    let options = eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };

    let (ipc_tx, ipc_rx) = std::sync::mpsc::channel();

    let res = eframe::run_native(
        "YouTube Hub",
        options,
        Box::new(move |cc| {
            start_ipc_server(ipc_tx, cc.egui_ctx.clone());
            Ok(Box::new(ui::app::YoutubeBrowserApp::new(
                cc,
                data_dir,
                db,
                initial_target,
                ipc_rx,
            )))
        }),
    );
    if let Err(ref e) = res {
        show_error_dialog(
            "YouTube Hub - 起動エラー",
            &format!("ウィンドウ / 描画コンテキストの初期化に失敗しました。\n詳細: {e}"),
        );
    }
    res
}
