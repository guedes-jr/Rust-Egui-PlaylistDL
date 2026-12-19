//! Playlist DL — app com interface (egui).
// No Windows, abre sem a janela de console.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod app;
mod debug;
mod player;
mod style;

fn main() -> eframe::Result<()> {
    playlist_core::youtube::extend_path();
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("Playlist DL")
            // Tem que bater com o nome do arquivo .desktop (ícone no GNOME/Wayland).
            .with_app_id("playlist-dl")
            .with_inner_size([1180.0, 820.0])
            .with_min_inner_size([720.0, 480.0])
            .with_icon(
                eframe::icon_data::from_png_bytes(include_bytes!("../../packaging/playlist-dl-256.png"))
                    .unwrap_or_default(),
            ),
        ..Default::default()
    };
    eframe::run_native(
        "Playlist DL",
        options,
        Box::new(|cc| Ok(Box::new(app::App::new(cc)))),
    )
}
