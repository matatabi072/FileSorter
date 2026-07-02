//! FileSorter GUI - eframe/egui。初心者向けの既定の入口。
//! CLI (`file_sorter.exe`) は自動化/タスクスケジューラ用途で引き続き使える。

// リリースビルドではコンソール窓を出さない。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod fonts;
mod window_state;

use crate::app::App;
use crate::window_state::WindowState;

fn main() -> eframe::Result<()> {
    let win = WindowState::load();
    let viewport = egui::ViewportBuilder::default()
        .with_inner_size([win.w, win.h])
        .with_position([win.x, win.y])
        .with_min_inner_size([720.0, 480.0])
        .with_title(format!("FileSorter v{}", file_sorter::VERSION));

    let options = eframe::NativeOptions { viewport, ..Default::default() };
    eframe::run_native("FileSorter", options, Box::new(|cc| Ok(Box::new(App::new(cc)))))
}
