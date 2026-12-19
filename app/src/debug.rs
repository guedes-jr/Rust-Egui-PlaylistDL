//! Modo de teste automático, ligado por variáveis de ambiente:
//!
//! - `PLAYLIST_DL_AUTOSTART=<link>`: começa uma simulação com esse link ao abrir.
//! - `PLAYLIST_DL_SCREENSHOT=<arquivo.png>`: salva um print da janela quando a
//!   tarefa termina (ou após 4 s, se não houver tarefa) e fecha o app.

use eframe::egui;
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

pub struct Debug {
    pub autostart: Option<String>,
    /// `PLAYLIST_DL_OUTPUT=<pasta>`: usa outra pasta e não salva as configurações.
    pub output: Option<PathBuf>,
    /// `PLAYLIST_DL_DOWNLOAD=1`: o autostart baixa de verdade em vez de simular.
    pub download: bool,
    pub swap_opened: bool,
    pub swap_picked: bool,
    pub resumed: bool,
    pub played: bool,
    screenshot: Option<PathBuf>,
    requested: bool,
    saved: Arc<AtomicBool>,
    ready_since: Option<f64>,
}

impl Debug {
    pub fn from_env() -> Self {
        Self {
            autostart: std::env::var("PLAYLIST_DL_AUTOSTART").ok(),
            output: std::env::var_os("PLAYLIST_DL_OUTPUT").map(PathBuf::from),
            download: std::env::var_os("PLAYLIST_DL_DOWNLOAD").is_some(),
            swap_opened: false,
            swap_picked: false,
            resumed: false,
            played: false,
            screenshot: std::env::var_os("PLAYLIST_DL_SCREENSHOT").map(PathBuf::from),
            requested: false,
            saved: Arc::new(AtomicBool::new(false)),
            ready_since: None,
        }
    }

    /// Chamado a cada quadro. `ready` = a tela já mostra o que queremos fotografar.
    pub fn tick(&mut self, ctx: &egui::Context, ready: bool) {
        let Some(path) = self.screenshot.clone() else { return };
        if self.saved.load(Ordering::SeqCst) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        let timed_out = self.autostart.is_none() && ctx.input(|i| i.time) > 2.0;
        let now = ctx.input(|i| i.time);
        // PLAYLIST_DL_SCREENSHOT_AT=<segundos>: tira o print nesse momento.
        let ready = match std::env::var("PLAYLIST_DL_SCREENSHOT_AT").ok().and_then(|v| v.parse::<f64>().ok()) {
            Some(at) => now > at - 2.5,
            None => ready,
        };
        if (ready || timed_out) && self.ready_since.is_none() {
            self.ready_since = Some(now);
        }
        // Espera 2,5 s para o layout assentar e as capas carregarem.
        let settled = self.ready_since.is_some_and(|t| now - t > 2.5);
        if !self.requested && settled {
            self.requested = true;
            let saved = self.saved.clone();
            let ctx2 = ctx.clone();
            ctx.request_screenshot(move |img| {
                let [w, h] = img.resolution();
                let bytes: Vec<u8> = img.pixels().iter().flat_map(|c| c.to_array()).collect();
                if let Err(e) = image::save_buffer(&path, &bytes, w as u32, h as u32, image::ColorType::Rgba8) {
                    eprintln!("falha ao salvar print: {e}");
                }
                saved.store(true, Ordering::SeqCst);
                ctx2.request_repaint();
            });
        }
        ctx.request_repaint();
    }
}
