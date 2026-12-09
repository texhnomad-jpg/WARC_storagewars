mod app;
mod media;
mod types;
mod warc;

use std::path::PathBuf;

use eframe::egui;

use crate::app::StorageWarsApp;

fn main() -> eframe::Result<()> {
    let initial_path = std::env::args_os().nth(1).map(PathBuf::from);

    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1600.0, 940.0])
            .with_min_inner_size([900.0, 600.0])
            .with_title("Storage Wars — Archive.org WARC Loot Triage")
            .with_drag_and_drop(true),
        ..Default::default()
    };

    eframe::run_native(
        "storagewars-rs",
        native_options,
        Box::new(move |cc| {
            cc.egui_ctx.set_visuals(egui::Visuals::dark());
            Ok(Box::new(StorageWarsApp::new(initial_path)))
        }),
    )
}
