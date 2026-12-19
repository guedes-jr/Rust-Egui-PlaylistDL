use crate::debug::Debug;
use crate::player::{self, mmss, Now, Player};
use crate::style::{self, Theme, BLUE, GRAY, GREEN, RED, YELLOW};
use eframe::egui::{self, vec2, Color32, RichText};
use egui_extras::{Column, TableBuilder};
use playlist_core::{AudioFormat, Batch, Choice, Event, Override, RunOptions, Settings, Summary, Track, TrackStatus};
use std::collections::HashMap;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{mpsc, Arc};
use tokio_util::sync::CancellationToken;

const SETTINGS_KEY: &str = "settings";
const PREFS_KEY: &str = "prefs";
const QUALITIES: [u32; 4] = [128, 192, 256, 320];
const MAX_RECENT: usize = 10;

/// Preferências só da interface (as de download ficam em `Settings`).
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Prefs {
    theme: Theme,
    recent: Vec<Recent>,
    /// Download começado e não terminado (para continuar depois).
    pending: Option<PendingQueue>,
}

/// O que é preciso para retomar um download interrompido.
#[derive(Clone, Serialize, Deserialize)]
struct PendingQueue {
    url: String,
    title: String,
    total: usize,
    /// Segundos desde 1970 em que o download começou.
    started: u64,
    only: Option<HashSet<String>>,
    overrides: HashMap<String, Override>,
}

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// "há 5 min", "há 2 h", "há 3 dias".
fn ago(secs: u64) -> String {
    let d = now_secs().saturating_sub(secs);
    match d {
        0..=59 => "agora há pouco".into(),
        60..=3599 => format!("há {} min", d / 60),
        3600..=86399 => format!("há {} h", d / 3600),
        _ => format!("há {} dias", d / 86400),
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Recent {
    url: String,
    title: String,
}

/// Mensagens das tarefas em segundo plano para a tela.
enum Msg {
    Core(Event),
    /// A tarefa terminou com erro (link inválido, sem yt-dlp...).
    Error(String),
    YtDlpVersion(Result<String, String>),
    YtDlpUpdated(Result<String, String>),
    YtDlpInstalled(Result<PathBuf, String>),
    FolderPicked(PathBuf),
    /// Eventos de um "refazer" (faixa com vídeo trocado), separados da tarefa principal.
    Redo(Event),
    /// Candidatos buscados sob demanda para a janela "Trocar vídeo".
    CandidatesFetched { index: usize, result: Result<Vec<Choice>, String> },
}

/// Janela "Trocar vídeo" aberta para uma faixa.
struct SwapDialog {
    index: usize,
    loading: bool,
    error: Option<String>,
    manual_url: String,
}

/// O que o botão principal vai fazer.
#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Load,
    Simulate,
    Download,
}

#[derive(Clone, Copy, PartialEq)]
enum Filter {
    All,
    Pending,
    Ok,
    Failed,
}

/// Vídeo escolhido para uma faixa.
#[derive(Clone)]
struct Chosen {
    title: String,
    url: String,
    /// None = vídeo indicado pelo próprio link (YouTube), sem busca.
    score: Option<f64>,
}

/// Uma playlist em andamento ou terminada.
struct Job {
    url: String,
    mode: Mode,
    dry_run: bool,
    kind: Option<String>,
    title: Option<String>,
    creator: Option<String>,
    cover: Option<String>,
    folder: Option<PathBuf>,
    /// Nomes das listas da fila (mais de um = vários links de playlists).
    groups: Vec<String>,
    /// Links que não puderam ser lidos.
    warnings: Vec<String>,
    /// Leitura dos links em andamento: (lidos, total).
    loading: Option<(usize, usize)>,
    /// O YouTube pediu uma pausa: até quando, e qual pausa (1ª, 2ª...).
    cooldown: Option<(std::time::Instant, u32)>,
    /// Disco quase cheio (MB livres).
    disk_low: Option<u64>,
    tracks: Vec<Track>,
    status: Vec<TrackStatus>,
    chosen: Vec<Option<Chosen>>,
    /// Vídeos encontrados na busca de cada faixa (para trocar).
    candidates: Vec<Option<Vec<Choice>>>,
    /// O lote carregado e as configurações usadas (para refazer faixas).
    batch: Option<Batch>,
    settings: Settings,
    /// Faixas sendo baixadas de novo com outro vídeo.
    redoing: HashSet<usize>,
    summary: Option<Summary>,
    cancel: CancellationToken,
}

impl Job {
    fn running(&self) -> bool {
        self.summary.is_none()
    }
    fn count(&self, f: impl Fn(&TrackStatus) -> bool) -> usize {
        self.status.iter().filter(|s| f(s)).count()
    }
}

fn is_ok(s: &TrackStatus) -> bool {
    matches!(
        s,
        TrackStatus::Done | TrackStatus::Copied { .. } | TrackStatus::Found { .. } | TrackStatus::Skipped | TrackStatus::Tagged
    )
}

fn is_failed(s: &TrackStatus) -> bool {
    matches!(s, TrackStatus::Failed(_))
}

pub struct App {
    rt: tokio::runtime::Runtime,
    tx: mpsc::Sender<Msg>,
    rx: mpsc::Receiver<Msg>,
    settings: Settings,
    prefs: Prefs,
    url: String,
    job: Option<Job>,
    error: Option<String>,
    yt_dlp: Option<Result<String, String>>,
    show_settings: bool,
    filter: Filter,
    search: String,
    /// Mostrar só uma lista da fila.
    group_filter: Option<usize>,
    /// Campo de links com várias linhas (um link por linha).
    multiline: bool,
    /// Faixas marcadas da lista carregada de `selection_url`.
    selection: HashSet<String>,
    selection_url: String,
    /// Vídeos escolhidos à mão ainda não baixados (simulação/lista), por ID da faixa.
    overrides: HashMap<String, Override>,
    swap: Option<SwapDialog>,
    /// Seleção a usar no próximo início (vinda de uma fila retomada).
    resume_only: Option<HashSet<String>>,
    /// Preferências mudaram e precisam ser gravadas já (ex.: fila pendente).
    prefs_dirty: bool,
    player: Player,
    /// A faixa acabou e a próxima ainda está baixando: espera por ela.
    player_waiting: Option<usize>,
    player_checked: f64,
    yt_dlp_update: Option<Option<Result<String, String>>>,
    installing: bool,
    debug: Debug,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        egui_extras::install_image_loaders(&cc.egui_ctx);
        let settings: Settings = cc
            .storage
            .and_then(|s| eframe::get_value(s, SETTINGS_KEY))
            .unwrap_or_default();
        let prefs: Prefs = cc.storage.and_then(|s| eframe::get_value(s, PREFS_KEY)).unwrap_or_default();
        style::apply(&cc.egui_ctx, prefs.theme);

        let (tx, rx) = mpsc::channel();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("não consegui iniciar o runtime");
        let mut app = Self {
            rt,
            tx,
            rx,
            settings,
            prefs,
            url: String::new(),
            job: None,
            error: None,
            yt_dlp: None,
            show_settings: false,
            filter: Filter::All,
            search: String::new(),
            group_filter: None,
            multiline: false,
            selection: HashSet::new(),
            selection_url: String::new(),
            overrides: HashMap::new(),
            swap: None,
            resume_only: None,
            prefs_dirty: false,
            player: Player::default(),
            player_waiting: None,
            player_checked: 0.0,
            yt_dlp_update: None,
            installing: false,
            debug: Debug::from_env(),
        };
        if let Some(out) = app.debug.output.clone() {
            app.settings.output = out;
        }
        app.check_yt_dlp(&cc.egui_ctx);
        if let Some(url) = app.debug.autostart.clone() {
            app.multiline = url.contains('\n');
            app.url = url;
            let mode = match std::env::var("PLAYLIST_DL_MODE").as_deref() {
                Ok("load") => Mode::Load,
                Ok("download") => Mode::Download,
                _ if app.debug.download => Mode::Download,
                _ => Mode::Simulate,
            };
            app.start(&cc.egui_ctx, mode);
        }
        app
    }

    fn sender(&self, ctx: &egui::Context) -> impl Fn(Msg) + Send + Sync + Clone + 'static {
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        move |msg| {
            let _ = tx.send(msg);
            ctx.request_repaint();
        }
    }

    fn check_yt_dlp(&mut self, ctx: &egui::Context) {
        self.yt_dlp = None;
        let send = self.sender(ctx);
        let yt = self.settings.yt_dlp();
        self.rt.spawn(async move {
            let r = yt.check().await.map_err(|e| e.to_string());
            send(Msg::YtDlpVersion(r));
        });
    }

    /// A lista carregada é deste link e só parte das faixas está marcada?
    fn partial_selection(&self) -> Option<HashSet<String>> {
        let job = self.job.as_ref()?;
        let same = self.selection_url == self.url.trim() && !job.tracks.is_empty();
        (same && self.selection.len() < job.tracks.len()).then(|| self.selection.clone())
    }

    fn start(&mut self, ctx: &egui::Context, mode: Mode) {
        let url = self.url.trim().to_string();
        if url.is_empty() {
            self.error = Some("Cole o link de uma playlist, álbum ou faixa (Deezer, Spotify ou YouTube).".into());
            return;
        }
        let only = match self.resume_only.take() {
            Some(o) if mode != Mode::Load => Some(o),
            _ if mode == Mode::Load => None,
            _ => self.partial_selection(),
        };
        if only.as_ref().is_some_and(|o| o.is_empty()) {
            self.error = Some("Nenhuma faixa marcada. Marque as faixas que deseja na lista.".into());
            return;
        }
        self.error = None;
        self.filter = Filter::All;
        self.group_filter = None;
        let dry_run = mode == Mode::Simulate;
        // Escolhas feitas à mão nesta lista: a simulação mostra, o download usa (e consome).
        let same_list = self.selection_url == url;
        let overrides = match mode {
            Mode::Load => HashMap::new(),
            Mode::Simulate if same_list => self.overrides.clone(),
            Mode::Download if same_list || self.resume_only.is_some() || !self.overrides.is_empty() && self.selection_url.is_empty() => {
                std::mem::take(&mut self.overrides)
            }
            _ => HashMap::new(),
        };
        self.swap = None;
        self.player.stop();
        self.player_waiting = None;
        if mode == Mode::Download {
            // Guarda a fila já: se o app fechar no meio, dá para continuar depois.
            let title = self.prefs.recent.iter().find(|r| r.url == url).map(|r| r.title.clone()).unwrap_or_default();
            self.prefs.pending = Some(PendingQueue {
                url: url.clone(),
                title,
                total: 0,
                started: now_secs(),
                only: only.clone(),
                overrides: overrides.clone(),
            });
            self.prefs_dirty = true;
        }
        let cancel = CancellationToken::new();
        self.job = Some(Job {
            url: url.clone(),
            mode,
            dry_run,
            kind: None,
            title: None,
            creator: None,
            cover: None,
            folder: None,
            groups: Vec::new(),
            warnings: Vec::new(),
            loading: None,
            cooldown: None,
            disk_low: None,
            tracks: Vec::new(),
            status: Vec::new(),
            chosen: Vec::new(),
            candidates: Vec::new(),
            batch: None,
            settings: self.settings.clone(),
            redoing: HashSet::new(),
            summary: None,
            cancel: cancel.clone(),
        });
        let send = self.sender(ctx);
        let settings = self.settings.clone();
        self.rt.spawn(async move {
            let sink: playlist_core::Sink = {
                let send = send.clone();
                Arc::new(move |e| send(Msg::Core(e)))
            };
            let opts = RunOptions { dry_run, load_only: mode == Mode::Load, only, overrides, ..Default::default() };
            if let Err(e) = playlist_core::run(&settings, &url, opts, sink, cancel).await {
                send(Msg::Error(format!("{e:#}")));
            }
        });
    }

    fn update_yt_dlp(&mut self, ctx: &egui::Context) {
        self.yt_dlp_update = Some(None);
        let send = self.sender(ctx);
        let program = self.settings.yt_dlp.clone();
        self.rt.spawn(async move {
            let mut cmd = tokio::process::Command::new(&program);
            playlist_core::youtube::hide_console(&mut cmd);
            let r = cmd.arg("-U").output().await;
            let r = match r {
                Ok(out) => {
                    let text = String::from_utf8_lossy(&out.stdout).to_string()
                        + &String::from_utf8_lossy(&out.stderr);
                    let last = text.lines().filter(|l| !l.trim().is_empty()).last().unwrap_or("").to_string();
                    if out.status.success() { Ok(last) } else { Err(last) }
                }
                Err(e) => Err(e.to_string()),
            };
            send(Msg::YtDlpUpdated(r));
        });
    }

    fn install_yt_dlp(&mut self, ctx: &egui::Context) {
        self.installing = true;
        let send = self.sender(ctx);
        self.rt.spawn(async move {
            let r = playlist_core::youtube::install_latest().await.map_err(|e| format!("{e:#}"));
            send(Msg::YtDlpInstalled(r));
        });
    }

    fn notify_finished(&self, ctx: &egui::Context) {
        let Some(job) = &self.job else { return };
        if job.mode == Mode::Load || ctx.input(|i| i.viewport().focused).unwrap_or(true) {
            return; // só avisa se a janela não estiver em foco
        }
        let ok = job.count(|s| matches!(s, TrackStatus::Done | TrackStatus::Copied { .. } | TrackStatus::Found { .. }));
        let fail = job.count(is_failed);
        let title = job.title.clone().unwrap_or_default();
        let body = if job.dry_run {
            format!("Simulação: {ok} encontradas, {fail} sem vídeo")
        } else {
            format!("{ok} baixadas, {fail} falharam")
        };
        #[cfg(target_os = "macos")]
        {
            let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
            let script = format!(
                "display notification \"{}\" with title \"Playlist DL\" subtitle \"{}\"",
                esc(&body),
                esc(&title)
            );
            let _ = std::process::Command::new("osascript").args(["-e", &script]).spawn();
        }
        #[cfg(not(any(target_os = "macos", windows)))]
        let _ = std::process::Command::new("notify-send")
            .args(["--app-name=Playlist DL", "--icon=playlist-dl", &title, &body])
            .spawn();
    }

    fn pick_folder(&self, ctx: &egui::Context) {
        let send = self.sender(ctx);
        let start = self.settings.output.clone();
        self.rt.spawn(async move {
            let picked = rfd::AsyncFileDialog::new()
                .set_title("Pasta das playlists")
                .set_directory(&start)
                .pick_folder()
                .await;
            if let Some(dir) = picked {
                send(Msg::FolderPicked(dir.path().to_path_buf()));
            }
        });
    }

    fn remember(&mut self, url: &str, title: &str) {
        self.prefs.recent.retain(|r| r.url != url);
        self.prefs.recent.insert(0, Recent { url: url.into(), title: title.into() });
        self.prefs.recent.truncate(MAX_RECENT);
    }

    fn handle_messages(&mut self, ctx: &egui::Context) {
        let mut recheck = false;
        let mut finished = false;
        while let Ok(msg) = self.rx.try_recv() {
            if matches!(msg, Msg::Core(Event::Finished(_))) {
                finished = true;
            }
            match msg {
                Msg::YtDlpVersion(r) => self.yt_dlp = Some(r),
                Msg::YtDlpInstalled(r) => {
                    self.installing = false;
                    match r {
                        Ok(path) => {
                            self.settings.yt_dlp = path.to_string_lossy().into_owned();
                            self.error = None;
                        }
                        Err(e) => self.error = Some(format!("Não consegui instalar o yt-dlp: {e}")),
                    }
                    recheck = true;
                }
                Msg::YtDlpUpdated(r) => {
                    self.yt_dlp_update = Some(Some(r));
                    recheck = true;
                }
                Msg::FolderPicked(p) => self.settings.output = p,
                Msg::Error(e) => {
                    self.error = Some(e);
                    if self.job.as_ref().is_some_and(|j| j.tracks.is_empty()) {
                        self.job = None;
                    } else if let Some(job) = &mut self.job {
                        job.summary.get_or_insert_with(Summary::default);
                    }
                }
                Msg::Core(event) => self.handle_event(event),
                Msg::Redo(event) => self.handle_redo(event),
                Msg::CandidatesFetched { index, result } => {
                    let is_open = self.swap.as_ref().is_some_and(|d| d.index == index);
                    match result {
                        Ok(list) => {
                            if let Some(c) = self.job.as_mut().and_then(|j| j.candidates.get_mut(index)) {
                                *c = Some(list);
                            }
                            if is_open {
                                if let Some(d) = &mut self.swap {
                                    d.loading = false;
                                    d.error = None;
                                }
                            }
                        }
                        Err(e) => {
                            if let Some(d) = self.swap.as_mut().filter(|_| is_open) {
                                d.loading = false;
                                d.error = Some(e);
                            }
                        }
                    }
                }
            }
        }
        if recheck {
            self.check_yt_dlp(ctx);
        }
        if finished {
            self.notify_finished(ctx);
        }
    }

    fn handle_event(&mut self, event: Event) {
        let Some(job) = &mut self.job else { return };
        match event {
            Event::Info(_) => {}
            Event::Loading { done, total } => job.loading = Some((done, total)),
            Event::Cooldown { seconds, attempt } => {
                job.cooldown = Some((std::time::Instant::now() + std::time::Duration::from_secs(seconds), attempt));
            }
            Event::DiskLow { free_mb } => job.disk_low = free_mb,
            Event::Warning(w) => job.warnings.push(w),
            Event::Candidates { index, list } => {
                if let Some(c) = job.candidates.get_mut(index) {
                    *c = Some(list);
                }
            }
            Event::Loaded { kind, title, creator, cover, folder, groups, tracks, batch } => {
                job.kind = kind;
                job.batch = Some(batch);
                job.candidates = vec![None; tracks.len()];
                job.groups = groups;
                // Lista nova: marca tudo. Mesma lista de antes: mantém a seleção.
                if self.selection_url != job.url {
                    self.selection = tracks.iter().map(|t| t.key()).collect();
                    self.selection_url = job.url.clone();
                    self.overrides.clear();
                } else {
                    self.selection.retain(|id| tracks.iter().any(|t| t.key() == *id));
                }
                job.status = vec![TrackStatus::Waiting; tracks.len()];
                job.chosen = tracks
                    .iter()
                    .map(|t| {
                        self.overrides.get(&t.key()).map(|o| Chosen { title: o.title.clone(), url: o.url.clone(), score: o.score })
                    })
                    .collect();
                job.title = Some(title.clone());
                job.creator = creator;
                job.cover = cover;
                job.folder = Some(folder);
                job.tracks = tracks;
                let url = job.url.clone();
                if job.mode == Mode::Download {
                    if let Some(p) = self.prefs.pending.as_mut().filter(|p| p.url == url) {
                        p.title = title.clone();
                        p.total = match &p.only {
                            Some(o) => o.len(),
                            None => job.tracks.len(),
                        };
                        self.prefs_dirty = true;
                    }
                }
                self.remember(&url, &title);
            }
            Event::Track { index, status } => {
                if let TrackStatus::Found { title, url, score } | TrackStatus::Downloading { title, url, score, .. } =
                    &status
                {
                    if let Some(c) = job.chosen.get_mut(index) {
                        *c = Some(Chosen { title: title.clone(), url: url.clone(), score: *score });
                    }
                }
                if let Some(s) = job.status.get_mut(index) {
                    *s = status;
                }
            }
            Event::Finished(s) => {
                // Terminou sem cancelar: não há mais o que retomar.
                if job.mode == Mode::Download && !s.cancelled && self.prefs.pending.as_ref().is_some_and(|p| p.url == job.url) {
                    self.prefs.pending = None;
                    self.prefs_dirty = true;
                }
                job.summary = Some(s);
            }
        }
    }

    // ---------- player ----------

    /// Arquivo da faixa `i`, se já existir.
    fn playable(&self, i: usize) -> Option<PathBuf> {
        let job = self.job.as_ref()?;
        let batch = job.batch.as_ref()?;
        let track = job.tracks.get(i)?;
        if matches!(job.status.get(i), Some(TrackStatus::Downloading { .. } | TrackStatus::Tagging)) {
            return None; // ainda sendo escrito
        }
        let path = playlist_core::track_file(&job.settings, batch, track);
        path.exists().then_some(path)
    }

    fn play_index(&mut self, i: usize) {
        let Some(path) = self.playable(i) else { return };
        let Some(t) = self.job.as_ref().and_then(|j| j.tracks.get(i)).cloned() else { return };
        let duration = player::file_duration(&path).unwrap_or(t.duration as f64);
        self.player_waiting = None;
        self.player.play(
            Now { index: i, path, title: t.title, artist: t.artist, cover: t.cover_small.or(t.cover_url), duration },
            0.0,
        );
    }

    /// Próxima (ou anterior) faixa já baixada a partir de `from`.
    fn neighbor(&self, from: usize, forward: bool) -> Option<usize> {
        let n = self.job.as_ref()?.tracks.len();
        if forward {
            (from + 1..n).find(|&i| self.playable(i).is_some())
        } else {
            (0..from).rev().find(|&i| self.playable(i).is_some())
        }
    }

    /// Chamado a cada quadro: avança quando a faixa termina e espera a
    /// próxima se ela ainda estiver baixando.
    fn player_tick(&mut self, ctx: &egui::Context) {
        if self.player.finished() {
            let cur = self.player.now.as_ref().map(|n| n.index).unwrap_or(0);
            match self.neighbor(cur, true) {
                Some(next) => self.play_index(next),
                None => {
                    let running = self.job.as_ref().is_some_and(|j| j.running());
                    self.player.now = None;
                    // Ainda baixando: toca a próxima assim que ela ficar pronta.
                    if running && cur + 1 < self.job.as_ref().map(|j| j.tracks.len()).unwrap_or(0) {
                        self.player_waiting = Some(cur);
                    }
                }
            }
        }
        if let Some(cur) = self.player_waiting {
            let now = ctx.input(|i| i.time);
            if now - self.player_checked > 1.0 {
                self.player_checked = now;
                if let Some(next) = self.neighbor(cur, true) {
                    self.play_index(next);
                } else if !self.job.as_ref().is_some_and(|j| j.running()) {
                    self.player_waiting = None;
                }
            }
        }
        if self.player.is_active() || self.player_waiting.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }
    }

    fn player_bar(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        if let Some(e) = &self.player.error {
            ui.colored_label(RED, format!("⚠  {e}"));
        }
        let Some(now) = self.player.now.clone() else {
            if self.player_waiting.is_some() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Esperando a próxima faixa terminar de baixar…");
                    if ui.button("⏹").on_hover_text("Parar").clicked() {
                        self.player_waiting = None;
                    }
                });
                ui.add_space(6.0);
            }
            return;
        };
        let mut action: Option<&str> = None;
        let mut seek_to: Option<f64> = None;
        let mut volume = self.player.volume as f32;
        ui.horizontal(|ui| {
            if let Some(cover) = &now.cover {
                ui.add(egui::Image::new(cover).fit_to_exact_size(vec2(44.0, 44.0)).corner_radius(4.0));
            }
            ui.vertical(|ui| {
                ui.set_width(220.0);
                ui.label(RichText::new(&now.title).strong()).on_hover_text(now.path.display().to_string());
                ui.label(RichText::new(&now.artist).color(GRAY));
            });
            let big = |t: &str| egui::Button::new(RichText::new(t).size(18.0)).frame(false);
            if ui.add(big("⏮")).on_hover_text("Anterior").clicked() {
                action = Some("prev");
            }
            let pp = if self.player.is_paused() { "▶" } else { "⏸" };
            if ui.add(big(pp)).on_hover_text("Tocar / pausar").clicked() {
                action = Some("pause");
            }
            if ui.add(big("⏭")).on_hover_text("Próxima").clicked() {
                action = Some("next");
            }
            if ui.add(big("⏹")).on_hover_text("Parar").clicked() {
                action = Some("stop");
            }
            ui.label(RichText::new(mmss(self.player.position())).monospace());
            let mut pos = self.player.position() as f32;
            let slider_w = (ui.available_width() - 230.0).max(120.0);
            ui.spacing_mut().slider_width = slider_w;
            let resp = ui.add(egui::Slider::new(&mut pos, 0.0..=now.duration as f32).show_value(false));
            if resp.drag_stopped() || (resp.clicked() && !resp.dragged()) {
                seek_to = Some(pos as f64);
            }
            ui.label(RichText::new(mmss(now.duration)).monospace().color(GRAY));
            ui.spacing_mut().slider_width = 90.0;
            ui.label("🔊");
            let vresp = ui.add(egui::Slider::new(&mut volume, 0.0..=100.0).show_value(false));
            if vresp.drag_stopped() || (vresp.clicked() && !vresp.dragged()) {
                action = Some("volume");
            }
        });
        ui.add_space(6.0);
        if let Some(to) = seek_to {
            self.player.seek(to);
        }
        match action {
            Some("pause") => self.player.toggle_pause(),
            Some("stop") => self.player.stop(),
            Some("next") => {
                if let Some(i) = self.neighbor(now.index, true) {
                    self.play_index(i);
                }
            }
            Some("prev") => {
                // Mais de 3 s tocados: volta ao começo; senão, faixa anterior.
                if self.player.position() > 3.0 {
                    self.player.seek(0.0);
                } else if let Some(i) = self.neighbor(now.index, false) {
                    self.play_index(i);
                }
            }
            Some("volume") => self.player.set_volume(volume as u8),
            _ => {}
        }
    }

    /// Eventos de um "refazer": só as faixas refeitas mudam.
    fn handle_redo(&mut self, event: Event) {
        let Some(job) = &mut self.job else { return };
        match event {
            Event::Track { status: TrackStatus::NotSelected, .. } => {}
            Event::Track { index, status } => {
                if let TrackStatus::Downloading { title, url, score, .. } = &status {
                    if let Some(c) = job.chosen.get_mut(index) {
                        *c = Some(Chosen { title: title.clone(), url: url.clone(), score: *score });
                    }
                }
                if status.is_finished() {
                    job.redoing.remove(&index);
                }
                if let Some(s) = job.status.get_mut(index) {
                    *s = status;
                }
            }
            Event::Warning(w) => job.warnings.push(w),
            _ => {}
        }
    }

    /// Abre a janela "Trocar vídeo"; busca candidatos se a faixa não tiver.
    fn open_swap(&mut self, ctx: &egui::Context, index: usize) {
        let Some(job) = &self.job else { return };
        let has = job.candidates.get(index).is_some_and(|c| c.is_some());
        self.swap = Some(SwapDialog { index, loading: !has, error: None, manual_url: String::new() });
        if !has {
            self.fetch_candidates(ctx, index);
        }
    }

    fn fetch_candidates(&mut self, ctx: &egui::Context, index: usize) {
        let Some(job) = &self.job else { return };
        let Some(track) = job.tracks.get(index).cloned() else { return };
        if let Some(d) = &mut self.swap {
            d.loading = true;
            d.error = None;
        }
        let settings = job.settings.clone();
        let send = self.sender(ctx);
        self.rt.spawn(async move {
            let result = playlist_core::search_candidates(&settings, &track).await.map_err(|e| format!("{e:#}"));
            send(Msg::CandidatesFetched { index, result });
        });
    }

    /// Usa outro vídeo para a faixa. Depois de um download, baixa de novo só ela;
    /// na simulação ou na lista, guarda a escolha para o próximo "Baixar".
    fn choose_video(&mut self, ctx: &egui::Context, index: usize, ov: Override) {
        let Some(job) = &mut self.job else { return };
        let Some(track) = job.tracks.get(index).cloned() else { return };
        job.chosen[index] = Some(Chosen { title: ov.title.clone(), url: ov.url.clone(), score: ov.score });
        self.swap = None;
        if job.mode != Mode::Download {
            if job.dry_run {
                job.status[index] = TrackStatus::Found { title: ov.title.clone(), url: ov.url.clone(), score: ov.score };
            }
            self.overrides.insert(track.key(), ov);
            return;
        }
        let Some(batch) = job.batch.clone() else { return };
        job.redoing.insert(index);
        job.status[index] = TrackStatus::Waiting;
        let settings = job.settings.clone();
        let opts = RunOptions {
            only: Some([track.key()].into_iter().collect()),
            overrides: [(track.key(), ov)].into_iter().collect(),
            ..Default::default()
        };
        let cancel = job.cancel.clone();
        let send = self.sender(ctx);
        self.rt.spawn(async move {
            let sink: playlist_core::Sink = {
                let send = send.clone();
                Arc::new(move |e| send(Msg::Redo(e)))
            };
            if let Err(e) = playlist_core::run_batch(&settings, batch, opts, sink, cancel).await {
                send(Msg::Redo(Event::Track { index, status: TrackStatus::Failed(format!("{e:#}")) }));
            }
        });
    }

    fn swap_window(&mut self, ctx: &egui::Context) {
        let Some(d) = &self.swap else { return };
        let Some(job) = &self.job else {
            self.swap = None;
            return;
        };
        let index = d.index;
        let Some(track) = job.tracks.get(index) else {
            self.swap = None;
            return;
        };
        let current = job.chosen.get(index).cloned().flatten();
        let list = job.candidates.get(index).cloned().flatten().unwrap_or_default();
        let (loading, error) = (d.loading, d.error.clone());
        let busy = job.running() && job.mode == Mode::Download || job.redoing.contains(&index);
        let target = track.duration as f64;
        let title = format!("Trocar vídeo — {} - {}", track.artist, track.title);

        let mut open = true;
        let mut picked: Option<Override> = None;
        let mut research = false;
        let mut manual = self.swap.as_ref().map(|d| d.manual_url.clone()).unwrap_or_default();
        egui::Window::new(title)
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_size(vec2(760.0, 460.0))
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("Duração da faixa: {}:{:02}", track.duration / 60, track.duration % 60))
                            .color(GRAY),
                    );
                    if let Some(c) = &current {
                        ui.label(RichText::new("·  atual:").color(GRAY));
                        ui.hyperlink_to(&c.title, &c.url);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add_enabled(!loading, egui::Button::new("🔍  Buscar de novo")).clicked() {
                            research = true;
                        }
                    });
                });
                if busy {
                    style::banner(ui, YELLOW, "⏳  Aguarde o download desta lista terminar para trocar.");
                }
                ui.separator();
                if loading {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Procurando vídeos no YouTube…");
                    });
                } else if let Some(e) = &error {
                    style::banner(ui, RED, &format!("⚠  {e}"));
                } else if list.is_empty() {
                    ui.label(RichText::new("Sem candidatos guardados. Clique em Buscar de novo.").color(GRAY));
                }
                egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                    egui::Grid::new("swap_grid").num_columns(6).striped(true).spacing([12.0, 8.0]).show(ui, |ui| {
                        if !list.is_empty() {
                            for h in ["Nota", "Vídeo", "Canal / artista", "Fonte", "Duração", ""] {
                                ui.label(RichText::new(h).small().strong().color(GRAY));
                            }
                            ui.end_row();
                        }
                        for c in &list {
                            let is_current = current.as_ref().is_some_and(|x| x.url == c.url);
                            style::score_badge(ui, c.score);
                            ui.hyperlink_to(RichText::new(&c.title).strong(), &c.url)
                                .on_hover_text(format!("{}\n\n{}", c.url, c.reasons.join("\n")));
                            ui.label(RichText::new(&c.channel).color(GRAY));
                            let source_color = match c.source.as_str() {
                                "YouTube Music" => style::ACCENT,
                                "SoundCloud" => YELLOW,
                                _ => GRAY,
                            };
                            ui.label(RichText::new(&c.source).small().color(source_color));
                            match c.duration {
                                Some(dur) => {
                                    let diff = dur - target;
                                    let color = if diff.abs() <= 6.0 { GREEN } else if diff.abs() <= 20.0 { YELLOW } else { RED };
                                    ui.label(RichText::new(format!("{}:{:02}  ({diff:+.0}s)", dur as u32 / 60, dur as u32 % 60)).color(color));
                                }
                                None => {
                                    ui.label("—");
                                }
                            }
                            if is_current {
                                ui.label(RichText::new("✔ atual").color(GREEN));
                            } else if ui.add_enabled(!busy, egui::Button::new("Usar este")).clicked() {
                                picked = Some(Override { url: c.url.clone(), title: c.title.clone(), score: Some(c.score) });
                            }
                            ui.end_row();
                        }
                    });
                });
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label("Ou cole um link do YouTube:");
                    ui.add(
                        egui::TextEdit::singleline(&mut manual)
                            .hint_text("https://www.youtube.com/watch?v=…")
                            .desired_width(360.0),
                    );
                    let valid = manual.contains("youtube.com/") || manual.contains("youtu.be/");
                    if ui.add_enabled(valid && !busy, egui::Button::new("Usar link")).clicked() {
                        let url = manual.trim().to_string();
                        picked = Some(Override { title: url.clone(), url, score: None });
                    }
                });
                ui.label(
                    RichText::new(match job.mode {
                        Mode::Download => "A faixa será baixada de novo com o vídeo escolhido (o arquivo atual é substituído).",
                        _ => "A escolha fica guardada e será usada quando você clicar em Baixar.",
                    })
                    .small()
                    .color(GRAY),
                );
            });
        // Teste: PLAYLIST_DL_SWAP_PICK=<k> escolhe o candidato k sozinho.
        if picked.is_none() && !busy && !self.debug.swap_picked {
            if let Some(k) = std::env::var("PLAYLIST_DL_SWAP_PICK").ok().and_then(|v| v.parse::<usize>().ok()) {
                if let Some(c) = list.get(k) {
                    self.debug.swap_picked = true;
                    picked = Some(Override { url: c.url.clone(), title: c.title.clone(), score: Some(c.score) });
                }
            }
        }
        if let Some(d) = &mut self.swap {
            d.manual_url = manual;
        }
        if !open {
            self.swap = None;
        } else if research {
            self.fetch_candidates(ctx, index);
        } else if let Some(ov) = picked {
            self.choose_video(ctx, index, ov);
        }
    }

    // ---------- barra de cima ----------

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let running = self.job.as_ref().is_some_and(|j| j.running());
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("♫").size(26.0).color(style::ACCENT));
            ui.label(RichText::new("Playlist DL").size(22.0).strong());
            ui.label(RichText::new("Deezer · Spotify · YouTube").color(GRAY));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("⚙  Configurações").clicked() {
                    self.show_settings = !self.show_settings;
                }
                self.yt_dlp_badge(ui);
            });
        });
        ui.add_space(8.0);

        ui.horizontal(|ui| {
            let buttons_w = 420.0;
            let width = ui.available_width() - buttons_w - 40.0;
            let edit = if self.multiline {
                egui::TextEdit::multiline(&mut self.url)
                    .hint_text("Um link por linha: playlists, álbuns ou faixas do Deezer, Spotify ou YouTube.\nCada playlist vai para a sua própria pasta. Linhas com # são ignoradas.")
                    .desired_rows(5)
            } else {
                egui::TextEdit::singleline(&mut self.url)
                    .hint_text("Cole um link do Deezer, Spotify ou YouTube (playlist, álbum ou faixa)")
            }
            .margin(vec2(10.0, 7.0))
            .desired_width(width);
            // A lista pode ter centenas de linhas: o campo rola em vez de crescer
            // e empurrar o resto da tela para fora.
            let resp = if self.multiline {
                egui::ScrollArea::vertical()
                    .id_salt("links_scroll")
                    .max_height(130.0)
                    .max_width(width + 12.0)
                    .show(ui, |ui| ui.add_enabled(!running, edit))
                    .inner
            } else {
                ui.add_enabled(!running, edit)
            };
            let enter = !self.multiline && resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));

            // Alterna entre uma linha e lista de links.
            let toggle = ui
                .selectable_label(self.multiline, RichText::new("☰").size(16.0))
                .on_hover_text("Lista de links: um por linha (cada playlist vai para sua pasta)");
            if toggle.clicked() {
                self.multiline = !self.multiline;
                if !self.multiline {
                    // Volta para uma linha mantendo os links separados por espaço.
                    self.url = playlist_core::sources::parse_list(&self.url).join(" ");
                } else {
                    self.url = playlist_core::sources::parse_list(&self.url).join("\n");
                }
            }

            // Playlists recentes.
            ui.add_enabled_ui(!running && !self.prefs.recent.is_empty(), |ui| {
                ui.menu_button("🕘", |ui| {
                    ui.label(RichText::new("Recentes").strong());
                    ui.separator();
                    let mut picked = None;
                    for r in &self.prefs.recent {
                        if ui.button(&r.title).on_hover_text(&r.url).clicked() {
                            picked = Some(r.url.clone());
                        }
                    }
                    ui.separator();
                    if ui.button("Limpar lista").clicked() {
                        self.prefs.recent.clear();
                    }
                    if let Some(url) = picked {
                        self.url = url;
                    }
                })
                .response
                .on_hover_text("Playlists recentes");
            });

            if running {
                let cancel = egui::Button::new(RichText::new("⏹  Cancelar").color(Color32::WHITE)).fill(RED);
                if ui.add_sized([buttons_w - 50.0, 32.0], cancel).clicked() {
                    if let Some(job) = &self.job {
                        job.cancel.cancel();
                    }
                }
            } else {
                let partial = self.partial_selection().map(|s| s.len());
                let dl_text = match partial {
                    Some(n) => format!("⬇  Baixar {n}"),
                    None => "⬇  Baixar".into(),
                };
                let dl = egui::Button::new(RichText::new(dl_text).strong().color(Color32::WHITE)).fill(style::ACCENT);
                let dl = ui.add_sized([130.0, 32.0], dl).on_hover_text(match partial {
                    Some(_) => "Baixa só as faixas marcadas na lista",
                    None => "Baixa todas as faixas",
                });
                let sim = ui
                    .add_sized([110.0, 32.0], egui::Button::new("🔍  Simular"))
                    .on_hover_text("Mostra qual vídeo seria escolhido para cada faixa, sem baixar");
                let load = ui
                    .add_sized([110.0, 32.0], egui::Button::new("📋  Ver lista"))
                    .on_hover_text("Só carrega as faixas, para você escolher quais baixar");
                if dl.clicked() {
                    self.start(&ctx, Mode::Download);
                } else if sim.clicked() {
                    self.start(&ctx, Mode::Simulate);
                } else if load.clicked() || enter {
                    self.start(&ctx, Mode::Load);
                }
            }
        });
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("📁 Salvar em").color(GRAY));
            ui.label(RichText::new(self.settings.output.display().to_string()).monospace());
            if ui.add_enabled(!running, egui::Button::new("Alterar…").small()).clicked() {
                self.pick_folder(&ctx);
            }
            // Formato direto na tela principal.
            ui.label(RichText::new("·  Formato").color(GRAY));
            ui.add_enabled_ui(!running, |ui| {
                egui::ComboBox::from_id_salt("format_quick")
                    .selected_text(self.settings.format.label())
                    .width(110.0)
                    .show_ui(ui, |ui| {
                        for f in AudioFormat::ALL {
                            ui.selectable_value(&mut self.settings.format, f, f.label());
                        }
                    });
            });
            let fmt = self.settings.format;
            let quality = if fmt.uses_bitrate() { format!("{} kbps", self.settings.quality) } else { "sem perdas".into() };
            let extras = [
                (self.settings.lyrics, " · letras"),
                (self.settings.normalize, " · volume uniforme"),
                (self.settings.only_audio(), " · só áudio"),
            ]
            .iter()
            .filter(|(on, _)| *on)
            .map(|(_, t)| *t)
            .collect::<String>();
            ui.label(RichText::new(format!("{quality}{extras}")).color(GRAY));
            if self.multiline {
                let n = playlist_core::sources::parse_list(&self.url).len();
                ui.label(RichText::new(format!("·  {n} links")).color(BLUE));
            }
        });
        if let Some(err) = &self.error {
            ui.add_space(6.0);
            style::banner(ui, RED, &format!("⚠  {err}"));
        }
        let idle = self.job.as_ref().is_none_or(|j| !j.running());
        if let Some(p) = self.prefs.pending.clone().filter(|_| idle) {
            ui.add_space(6.0);
            let name = if p.title.is_empty() { "fila sem nome".to_string() } else { p.title.clone() };
            let count = if p.total > 0 { format!(", {} faixas", p.total) } else { String::new() };
            style::banner(
                ui,
                BLUE,
                &format!("⏸  Há um download que não terminou: \"{name}\"{count}, começado {}.", ago(p.started)),
            );
            ui.horizontal(|ui| {
                let cont = egui::Button::new(RichText::new("▶  Continuar a fila").color(Color32::WHITE)).fill(style::ACCENT);
                // Teste: PLAYLIST_DL_RESUME=1 clica em "Continuar" sozinho.
                let auto = std::env::var_os("PLAYLIST_DL_RESUME").is_some() && !self.debug.resumed;
                if auto {
                    self.debug.resumed = true;
                }
                if ui.add(cont).on_hover_text("Baixa o que falta; o que já foi baixado é pulado").clicked() || auto {
                    self.url = p.url.clone();
                    self.multiline = p.url.contains('\n');
                    // Seleção salva; sem ela, a lista carrega com tudo marcado.
                    match &p.only {
                        Some(only) => {
                            self.selection = only.clone();
                            self.selection_url = p.url.clone();
                        }
                        None => self.selection_url.clear(),
                    }
                    self.overrides = p.overrides.clone();
                    self.resume_only = p.only.clone();
                    self.start(&ctx, Mode::Download);
                }
                if ui.button("Descartar").clicked() {
                    self.prefs.pending = None;
                    self.prefs_dirty = true;
                }
            });
        }
        if let Some(job) = self.job.as_ref().filter(|j| j.running()) {
            if let Some((until, attempt)) = job.cooldown.filter(|(t, _)| *t > std::time::Instant::now()) {
                let left = until.saturating_duration_since(std::time::Instant::now()).as_secs_f64();
                ui.add_space(6.0);
                style::banner(
                    ui,
                    YELLOW,
                    &format!(
                        "⏸  O YouTube pediu uma pausa (muitos downloads seguidos). Retomando em {} — pausa nº {attempt}. As faixas serão tentadas de novo, não contam como falha.",
                        player::mmss(left)
                    ),
                );
                ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));
            }
            if let Some(mb) = job.disk_low {
                ui.add_space(6.0);
                style::banner(
                    ui,
                    RED,
                    &format!("⏸  Disco quase cheio ({mb} MB livres). Os downloads continuam sozinhos quando houver pelo menos 1 GB livre."),
                );
            }
        }
        if let Some(job) = self.job.as_ref().filter(|j| !j.warnings.is_empty()) {
            ui.add_space(6.0);
            let text = format!(
                "⚠  {} link(s) não puderam ser lidos (os outros seguem):\n{}",
                job.warnings.len(),
                job.warnings.join("\n")
            );
            style::banner(ui, YELLOW, &text);
        }
        if let Some(Err(e)) = &self.yt_dlp {
            ui.add_space(6.0);
            style::banner(
                ui,
                YELLOW,
                &format!("⚠  O yt-dlp, usado para baixar do YouTube, não foi encontrado ({e})."),
            );
            ui.horizontal(|ui| {
                if self.installing {
                    ui.spinner();
                    ui.label("Baixando o yt-dlp oficial…");
                } else if ui
                    .add(egui::Button::new(RichText::new("⬇  Instalar yt-dlp agora").color(Color32::WHITE)).fill(style::ACCENT))
                    .on_hover_text("Baixa a versão oficial mais recente (GitHub do yt-dlp) para a pasta do app")
                    .clicked()
                {
                    self.install_yt_dlp(&ctx);
                }
                ui.label(RichText::new("ou informe o caminho em Configurações").color(GRAY));
            });
        }
        ui.add_space(8.0);
    }

    fn yt_dlp_badge(&self, ui: &mut egui::Ui) {
        match &self.yt_dlp {
            Some(Ok(v)) => {
                ui.label(RichText::new(format!("yt-dlp {v}")).small().color(GRAY));
            }
            Some(Err(_)) => {
                ui.label(RichText::new("yt-dlp ausente").small().color(RED));
            }
            None => {
                ui.spinner();
            }
        }
    }

    // ---------- barra de baixo ----------

    fn bottom_bar(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let mut action: Option<Mode> = None; // iniciar de novo com este modo
        {
            let Some(job) = &self.job else {
                ui.add_space(6.0);
                ui.label(RichText::new("Nenhuma playlist carregada.").color(GRAY));
                ui.add_space(6.0);
                return;
            };
            ui.add_space(8.0);
            let total = job.tracks.len();
            let finished = job.count(|s| s.is_finished());
            if total > 0 && job.mode != Mode::Load {
                let p = finished as f32 / total as f32;
                ui.add(
                    egui::ProgressBar::new(p)
                        .desired_height(18.0)
                        .corner_radius(9.0)
                        .fill(if job.running() { style::ACCENT } else { GREEN })
                        .text(RichText::new(format!("{finished} de {total}  ({:.0}%)", p * 100.0)).color(Color32::WHITE)),
                );
            } else if job.running() {
                match job.loading {
                    Some((done, total)) if total > 1 => {
                        let p = done as f32 / total as f32;
                        ui.add(
                            egui::ProgressBar::new(p)
                                .desired_height(18.0)
                                .corner_radius(9.0)
                                .fill(BLUE)
                                .animate(true)
                                .text(RichText::new(format!("Lendo links: {done} de {total}")).color(Color32::WHITE)),
                        );
                    }
                    _ => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("Lendo os links…");
                        });
                    }
                }
            } else if job.summary.as_ref().is_some_and(|s| s.cancelled) {
                ui.colored_label(RED, "Leitura cancelada.");
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let ok = job.count(|s| matches!(s, TrackStatus::Done | TrackStatus::Copied { .. } | TrackStatus::Found { .. }));
                let copied = job.count(|s| matches!(s, TrackStatus::Copied { .. }));
                let skip = job.count(|s| matches!(s, TrackStatus::Skipped | TrackStatus::Tagged));
                let fail = job.count(is_failed);
                let ok_label = if job.dry_run { "encontradas" } else { "baixadas" };
                if job.mode == Mode::Load {
                    ui.label(format!("{} de {total} faixas marcadas", self.selection.len()));
                } else {
                ui.colored_label(GREEN, format!("✔ {ok} {ok_label}"));
                if copied > 0 {
                    ui.colored_label(GREEN, format!("({copied} copiadas de outra lista)"))
                        .on_hover_text("A mesma música estava em mais de uma lista: foi baixada uma vez e copiada");
                }
                ui.colored_label(GRAY, format!("●  {skip} já existiam"));
                ui.colored_label(if fail > 0 { RED } else { GRAY }, format!("✖ {fail} falharam"));
                }
                if let Some(s) = job.summary.as_ref().filter(|_| job.mode != Mode::Load) {
                    if s.cancelled {
                        ui.colored_label(RED, "— cancelado");
                    } else if total > 0 {
                        ui.colored_label(GREEN, "— concluído");
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if let Some(folder) = job.folder.as_ref().filter(|f| f.exists()) {
                        if ui.button("📂  Abrir pasta").clicked() {
                            let opener = if cfg!(target_os = "macos") {
                                "open"
                            } else if cfg!(windows) {
                                "explorer"
                            } else {
                                "xdg-open"
                            };
                            let _ = std::process::Command::new(opener).arg(folder).spawn();
                        }
                    }
                    if !job.running() && total > 0 {
                        if job.mode == Mode::Load {
                            // os botões de cima já cuidam disso
                        } else if job.dry_run {
                            let b = egui::Button::new(RichText::new("⬇  Baixar agora").color(Color32::WHITE))
                                .fill(style::ACCENT);
                            if ui.add(b).on_hover_text("Baixa as faixas marcadas desta simulação").clicked() {
                                action = Some(Mode::Download);
                            }
                        } else if fail > 0 {
                            if ui
                                .button("↻  Tentar falhas de novo")
                                .on_hover_text("Roda de novo; as faixas já baixadas são puladas")
                                .clicked()
                            {
                                action = Some(Mode::Download);
                            }
                        }
                    }
                });
            });
            ui.add_space(6.0);
        }
        if let Some(mode) = action {
            if let Some(job) = &self.job {
                self.url = job.url.clone();
            }
            self.start(&ctx, mode);
        }
    }

    // ---------- conteúdo ----------

    fn empty_state(ui: &mut egui::Ui) {
        ui.vertical_centered(|ui| {
            ui.add_space(ui.available_height() / 5.0);
            ui.label(RichText::new("♫").size(72.0).color(style::ACCENT));
            ui.add_space(8.0);
            ui.label(RichText::new("Cole um link do Deezer, Spotify ou YouTube").size(22.0).strong());
            ui.add_space(4.0);
            ui.label(
                RichText::new("Playlist, álbum ou faixa — o serviço é reconhecido pelo link. Cada música é salva com título, artista, álbum, capa e letra.")
                    .color(GRAY),
            );
            ui.add_space(22.0);
            for (n, text) in [
                ("1", "No app de música, use Compartilhar → Copiar link."),
                ("2", "Cole no campo acima. Para várias playlists, clique em ☰ e cole um link por linha."),
                ("3", "Ver lista para escolher as faixas, Simular para conferir, Baixar para salvar."),
            ] {
                ui.label(RichText::new(format!("{n}.  {text}")).size(14.0));
                ui.add_space(4.0);
            }
        });
    }

    fn header(job: &Job, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if let Some(cover) = &job.cover {
                ui.add(egui::Image::new(cover).fit_to_exact_size(vec2(84.0, 84.0)).corner_radius(8.0));
            }
            ui.vertical(|ui| {
                ui.add_space(4.0);
                let kind = job.kind.clone().unwrap_or_else(|| "Seleção".into()).to_uppercase();
                ui.label(RichText::new(kind).small().color(GRAY));
                ui.label(RichText::new(job.title.as_deref().unwrap_or("")).size(22.0).strong());
                let total_secs: u32 = job.tracks.iter().map(|t| t.duration).sum();
                let n = job.tracks.len();
                let mut info = format!(
                    "{n} {} · {}h{:02}min",
                    if n == 1 { "faixa" } else { "faixas" },
                    total_secs / 3600,
                    (total_secs % 3600) / 60
                );
                if let Some(c) = &job.creator {
                    info = format!("por {c} · {info}");
                }
                ui.label(RichText::new(info).color(GRAY));
                match job.mode {
                    Mode::Simulate => {
                        ui.label(RichText::new("Simulação — nada é baixado").color(BLUE));
                    }
                    Mode::Load => {
                        ui.label(
                            RichText::new("Marque as faixas que quer e clique em Baixar (ou Simular)").color(BLUE),
                        );
                    }
                    Mode::Download => {}
                }
            });
        });
    }

    fn filter_bar(&mut self, ui: &mut egui::Ui) {
        let Some(job) = &self.job else { return };
        let all = job.tracks.len();
        let pending = job.count(|s| !s.is_finished());
        let ok = job.count(is_ok);
        let failed = job.count(is_failed);
        ui.horizontal(|ui| {
            for (f, label) in [
                (Filter::All, format!("Todas  {all}")),
                (Filter::Pending, format!("Pendentes  {pending}")),
                (Filter::Ok, format!("Prontas  {ok}")),
                (Filter::Failed, format!("Falhas  {failed}")),
            ] {
                ui.selectable_value(&mut self.filter, f, label);
            }
            if job.groups.len() > 1 {
                ui.separator();
                let current = match self.group_filter {
                    Some(g) => job.groups.get(g).cloned().unwrap_or_default(),
                    None => format!("Todas as {} listas", job.groups.len()),
                };
                egui::ComboBox::from_id_salt("group_filter")
                    .selected_text(current)
                    .width(240.0)
                    .truncate()
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.group_filter, None, "Todas as listas");
                        for (i, g) in job.groups.iter().enumerate() {
                            let n = job.tracks.iter().filter(|t| t.group == i).count();
                            ui.selectable_value(&mut self.group_filter, Some(i), format!("{g}  ({n})"));
                        }
                    });
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.search)
                        .hint_text("🔎 Filtrar por artista, título ou álbum")
                        .desired_width(260.0),
                );
            });
        });
    }

    fn track_table(&mut self, ui: &mut egui::Ui) {
        let Some(job) = &self.job else {
            Self::empty_state(ui);
            return;
        };
        if job.title.is_some() {
            Self::header(job, ui);
            ui.add_space(10.0);
        }
        if job.tracks.is_empty() {
            return;
        }
        self.filter_bar(ui);
        ui.add_space(4.0);
        let Some(job) = &self.job else { return };

        let needle = self.search.trim().to_lowercase();
        let rows: Vec<usize> = (0..job.tracks.len())
            .filter(|&i| match self.filter {
                Filter::All => true,
                Filter::Pending => !job.status[i].is_finished(),
                Filter::Ok => is_ok(&job.status[i]),
                Filter::Failed => is_failed(&job.status[i]),
            })
            .filter(|&i| self.group_filter.is_none_or(|g| job.tracks[i].group == g))
            .filter(|&i| {
                let t = &job.tracks[i];
                needle.is_empty()
                    || format!("{} {} {}", t.artist, t.title, t.album).to_lowercase().contains(&needle)
            })
            .collect();
        // Seleção de faixas.
        let running = job.running();
        ui.horizontal(|ui| {
            ui.add_enabled_ui(!running, |ui| {
                ui.label(RichText::new("Marcar:").color(GRAY));
                if ui.small_button("Todas").clicked() {
                    self.selection = job.tracks.iter().map(|t| t.key()).collect();
                }
                if ui.small_button("Nenhuma").clicked() {
                    self.selection.clear();
                }
                if ui.small_button("Só as visíveis").on_hover_text("As que aparecem com o filtro atual").clicked() {
                    self.selection = rows.iter().map(|&i| job.tracks[i].key()).collect();
                }
                if ui.small_button("Só as falhas").clicked() {
                    self.selection =
                        (0..job.tracks.len()).filter(|&i| is_failed(&job.status[i])).map(|i| job.tracks[i].key()).collect();
                }
                ui.label(
                    RichText::new(format!("{} de {} marcadas", self.selection.len(), job.tracks.len())).color(GRAY),
                );
            });
        });
        ui.add_space(2.0);
        if self.selection_url != job.url {
            // seleção de outra lista: não se aplica
            self.selection_url = job.url.clone();
            self.selection = job.tracks.iter().map(|t| t.key()).collect();
        }

        if rows.is_empty() {
            ui.add_space(20.0);
            ui.vertical_centered(|ui| ui.label(RichText::new("Nenhuma faixa neste filtro.").color(GRAY)));
            return;
        }

        let row_h = 46.0;
        let multi = job.groups.len() > 1;
        let mut open_swap: Option<usize> = None;
        let mut play_row: Option<usize> = None;
        let playing = self.player.now.as_ref().map(|n| n.index);
        // Só as linhas visíveis são verificadas (a lista pode ter milhares).
        let is_playable = |i: usize| -> bool {
            job.batch.as_ref().is_some_and(|b| {
                !matches!(job.status[i], TrackStatus::Downloading { .. } | TrackStatus::Tagging)
                    && playlist_core::track_file(&job.settings, b, &job.tracks[i]).exists()
            })
        };
        TableBuilder::new(ui)
            .striped(true)
            .resizable(true)
            .sense(egui::Sense::click())
            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
            .column(Column::exact(28.0)) // marcar
            .column(Column::exact(44.0)) // capa
            .column(Column::exact(30.0)) // #
            .column(Column::initial(290.0).at_least(120.0).clip(true)) // título/artista
            .column(Column::initial(180.0).at_least(60.0).clip(true)) // álbum
            .column(Column::exact(50.0)) // duração
            .column(Column::exact(52.0)) // nota
            .column(Column::remainder().at_least(180.0).clip(true)) // situação
            .header(24.0, |mut h| {
                let album_header = if multi { "Lista / Álbum" } else { "Álbum" };
                for name in ["", "", "#", "Título", album_header, "Tempo", "Nota", "Situação"] {
                    h.col(|ui| {
                        ui.label(RichText::new(name).small().strong().color(GRAY));
                    });
                }
            })
            .body(|body| {
                body.rows(row_h, rows.len(), |mut row| {
                    let i = rows[row.index()];
                    let t = &job.tracks[i];
                    let status = &job.status[i];
                    let chosen = job.chosen[i].as_ref();
                    let can_play = is_playable(i);
                    let selected = self.selection.contains(&t.key());
                    row.col(|ui| {
                        let mut checked = selected;
                        if ui.add_enabled(!running, egui::Checkbox::without_text(&mut checked)).changed() {
                            if checked {
                                self.selection.insert(t.key());
                            } else {
                                self.selection.remove(&t.key());
                            }
                        }
                    });
                    row.col(|ui| match &t.cover_small {
                        Some(url) => {
                            ui.add(egui::Image::new(url).fit_to_exact_size(vec2(36.0, 36.0)).corner_radius(4.0));
                        }
                        None => {
                            ui.label("♪");
                        }
                    });
                    row.col(|ui| {
                        if playing == Some(i) {
                            ui.label(RichText::new("🔊").color(style::ACCENT)).on_hover_text("Tocando");
                        } else if can_play {
                            if ui
                                .add(egui::Button::new(RichText::new("▶").color(style::ACCENT)).small().frame(false))
                                .on_hover_text(format!("Tocar (faixa {})", t.position))
                                .clicked()
                            {
                                play_row = Some(i);
                            }
                        } else {
                            ui.label(RichText::new(t.position.to_string()).color(GRAY));
                        }
                    });
                    row.col(|ui| {
                        ui.vertical(|ui| {
                            ui.add_space(2.0);
                            ui.label(RichText::new(&t.title).strong()).on_hover_text(&t.title);
                            ui.label(RichText::new(&t.artist).color(GRAY));
                        });
                    });
                    row.col(|ui| {
                        if multi {
                            ui.vertical(|ui| {
                                ui.add_space(2.0);
                                let g = job.groups.get(t.group).map(String::as_str).unwrap_or("");
                                ui.label(RichText::new(g).small().color(style::ACCENT)).on_hover_text(g);
                                ui.label(RichText::new(&t.album).color(GRAY)).on_hover_text(&t.album);
                            });
                        } else {
                            ui.label(RichText::new(&t.album).color(GRAY)).on_hover_text(&t.album);
                        }
                    });
                    row.col(|ui| {
                        ui.label(RichText::new(format!("{}:{:02}", t.duration / 60, t.duration % 60)).color(GRAY));
                    });
                    row.col(|ui| {
                        let manual = self.overrides.contains_key(&t.key());
                        match chosen.map(|c| c.score) {
                            Some(Some(score)) => style::score_badge(ui, score),
                            Some(None) => {
                                ui.label(RichText::new(if manual { " à mão " } else { " link " }).small().color(GRAY))
                                    .on_hover_text("Vídeo indicado pelo link ou escolhido por você; não houve busca");
                            }
                            None => {}
                        }
                        let can_swap = !(job.running() && job.mode == Mode::Download) && !job.redoing.contains(&i);
                        if can_swap
                            && ui
                                .add(egui::Button::new(RichText::new("⇄").small()).small().frame(false))
                                .on_hover_text("Trocar o vídeo desta faixa")
                                .clicked()
                        {
                            open_swap = Some(i);
                        }
                    });
                    row.col(|ui| {
                        if !(job.mode == Mode::Load && *status == TrackStatus::Waiting) {
                            status_cell(ui, status, chosen);
                        }
                    });

                    if row.response().double_clicked() && can_play {
                        play_row = Some(i);
                    }
                    row.response().context_menu(|ui| {
                        if ui.button("⇄  Trocar vídeo…").clicked() {
                            open_swap = Some(i);
                        }
                        if let Some(c) = chosen {
                            if ui.button("▶  Abrir vídeo no YouTube").clicked() {
                                ui.ctx().open_url(egui::OpenUrl::new_tab(&c.url));
                            }
                            if ui.button("📋  Copiar link do vídeo").clicked() {
                                ui.ctx().copy_text(c.url.clone());
                            }
                        }
                        if let Some(link) = &t.link {
                            if ui.button("🎵  Abrir página da faixa").clicked() {
                                ui.ctx().open_url(egui::OpenUrl::new_tab(link));
                            }
                        }
                        if ui.button("📋  Copiar \"artista - título\"").clicked() {
                            ui.ctx().copy_text(format!("{} - {}", t.artist, t.title));
                        }
                        if let TrackStatus::Failed(e) = status {
                            if ui.button("📋  Copiar mensagem de erro").clicked() {
                                ui.ctx().copy_text(e.clone());
                            }
                        }
                    });
                });
            });
        if let Some(i) = open_swap {
            let ctx = ui.ctx().clone();
            self.open_swap(&ctx, i);
        }
        if let Some(i) = play_row {
            self.play_index(i);
        }
    }

    // ---------- configurações ----------

    fn settings_window(&mut self, ctx: &egui::Context) {
        let mut open = self.show_settings;
        let mut recheck = false;
        let mut update = false;
        let mut install = false;
        let mut theme = self.prefs.theme;
        egui::Window::new("Configurações")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(440.0)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.label(RichText::new("Download").strong());
                egui::Grid::new("settings_dl").num_columns(2).spacing([16.0, 10.0]).show(ui, |ui| {
                    ui.label("Formato");
                    egui::ComboBox::from_id_salt("format")
                        .selected_text(self.settings.format.label())
                        .show_ui(ui, |ui| {
                            for f in AudioFormat::ALL {
                                ui.selectable_value(&mut self.settings.format, f, f.label());
                            }
                        });
                    ui.end_row();

                    ui.label("Qualidade");
                    ui.add_enabled_ui(self.settings.format.uses_bitrate(), |ui| {
                        egui::ComboBox::from_id_salt("quality")
                            .selected_text(format!("{} kbps", self.settings.quality))
                            .show_ui(ui, |ui| {
                                for q in QUALITIES {
                                    ui.selectable_value(&mut self.settings.quality, q, format!("{q} kbps"));
                                }
                            });
                    })
                    .response
                    .on_disabled_hover_text("O FLAC não usa kbps");
                    ui.end_row();

                    ui.label("Letras");
                    ui.checkbox(&mut self.settings.lyrics, "Procurar letra (LRCLIB)")
                        .on_hover_text("Grava a letra no arquivo e salva um .lrc sincronizado ao lado, quando houver");
                    ui.end_row();

                    ui.label("Volume");
                    ui.checkbox(&mut self.settings.normalize, "Deixar todas as faixas com volume parecido")
                        .on_hover_text("Aplica o filtro loudnorm do ffmpeg na conversão");
                    ui.end_row();

                    ui.label("Downloads simultâneos");
                    ui.add(egui::Slider::new(&mut self.settings.jobs, 1..=8))
                        .on_hover_text("Mais downloads ao mesmo tempo terminam antes, mas o YouTube bloqueia mais rápido");
                    ui.end_row();

                    ui.label("Pausa entre downloads");
                    ui.add(egui::Slider::new(&mut self.settings.pause_between, 0..=30).suffix(" s"))
                        .on_hover_text("Uma pausa curta depois de cada faixa ajuda a evitar o bloqueio do YouTube em listas grandes");
                    ui.end_row();
                });
                ui.add_space(8.0);
                ui.label(RichText::new("Arquivos salvos").strong());
                let mut only_audio = self.settings.only_audio();
                if ui
                    .checkbox(&mut only_audio, "Só os arquivos de áudio")
                    .on_hover_text("Nenhum arquivo extra na pasta: só as músicas (a letra continua dentro do arquivo, se ligada)")
                    .changed()
                {
                    self.settings.set_only_audio(only_audio);
                }
                ui.indent("extras", |ui| {
                    ui.checkbox(&mut self.settings.save_lrc, "Letra sincronizada em arquivo .lrc");
                    ui.checkbox(&mut self.settings.save_m3u, "Playlist .m3u8 em cada pasta");
                    ui.checkbox(&mut self.settings.save_logs, "Relatórios busca.log e falhas.txt");
                });
                ui.add_space(8.0);
                ui.label(RichText::new("Fontes de busca").strong());
                ui.checkbox(&mut self.settings.use_ytmusic, "YouTube Music primeiro (áudio oficial, com álbum)")
                    .on_hover_text("Procura a música no YouTube Music antes do YouTube; costuma acertar a versão de estúdio");
                ui.label(RichText::new("YouTube (sempre usado quando o YouTube Music não encontra algo muito bom)").small().color(GRAY));
                ui.checkbox(&mut self.settings.use_soundcloud, "SoundCloud como último recurso")
                    .on_hover_text("Quando nada no YouTube passa da nota mínima, e também quando o YouTube bloqueia os downloads");
                ui.horizontal(|ui| {
                    ui.label("Sessão do navegador para o YouTube:");
                    let label = |b: &str| match b {
                        "" => "Não usar".to_string(),
                        other => other.to_string(),
                    };
                    egui::ComboBox::from_id_salt("cookies_browser")
                        .selected_text(label(&self.settings.cookies_browser))
                        .show_ui(ui, |ui| {
                            for b in ["", "chrome", "firefox", "chromium", "brave", "edge"] {
                                ui.selectable_value(&mut self.settings.cookies_browser, b.to_string(), label(b));
                            }
                        });
                })
                .response
                .on_hover_text(
                    "Usa o login do YouTube que já está no navegador. Ajuda quando o YouTube pede \"confirme que você não é um robô\". \
                     Os cookies ficam só no seu computador, mas o YouTube pode notar downloads automáticos na sua conta.",
                );
                if !self.settings.cookies_browser.is_empty() {
                    ui.label(
                        RichText::new("Feche o navegador escolhido se o download reclamar que não consegue ler os cookies.")
                            .small()
                            .color(GRAY),
                    );
                }
                ui.add_space(8.0);
                ui.label(RichText::new("Busca no YouTube").strong());
                egui::Grid::new("settings_search").num_columns(2).spacing([16.0, 10.0]).show(ui, |ui| {
                    ui.label("Resultados avaliados por faixa");
                    ui.add(egui::Slider::new(&mut self.settings.candidates, 3..=20));
                    ui.end_row();

                    ui.label("Nota mínima para aceitar")
                        .on_hover_text("Vídeos com nota menor são recusados (a faixa fica como falha)");
                    ui.add(egui::Slider::new(&mut self.settings.min_score, 0.0..=100.0).step_by(5.0));
                    ui.end_row();

                    ui.label("Idioma dos títulos")
                        .on_hover_text("Evita que o YouTube devolva títulos traduzidos automaticamente");
                    ui.add(egui::TextEdit::singleline(&mut self.settings.lang).desired_width(60.0));
                    ui.end_row();

                    ui.label("Programa yt-dlp");
                    ui.horizontal(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut self.settings.yt_dlp).desired_width(220.0));
                        if ui.button("Testar").clicked() {
                            recheck = true;
                        }
                        if ui.add_enabled(!self.installing, egui::Button::new("Instalar"))
                            .on_hover_text("Baixa o yt-dlp oficial mais recente para a pasta do app")
                            .clicked()
                        {
                            install = true;
                        }
                        if ui.button("Atualizar").on_hover_text("Roda \"yt-dlp -U\" (o YouTube muda sempre; manter atualizado evita falhas)").clicked() {
                            update = true;
                        }
                    });
                    ui.end_row();
                    if let Some(u) = &self.yt_dlp_update {
                        ui.label("");
                        match u {
                            None => ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label("atualizando…");
                            }),
                            Some(Ok(m)) => ui.horizontal(|ui| {
                                ui.colored_label(GREEN, format!("✔ {m}"));
                            }),
                            Some(Err(m)) => ui.horizontal(|ui| {
                                ui.colored_label(RED, format!("✖ {m}"));
                            }),
                        };
                        ui.end_row();
                    }

                    ui.label("");
                    match &self.yt_dlp {
                        None => ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("verificando…");
                        }),
                        Some(Ok(v)) => ui.horizontal(|ui| {
                            ui.colored_label(GREEN, format!("✔ yt-dlp {v}"));
                        }),
                        Some(Err(e)) => ui.horizontal(|ui| {
                            ui.colored_label(RED, format!("✖ {e}"));
                        }),
                    };
                    ui.end_row();
                });
                ui.add_space(8.0);
                ui.label(RichText::new("Aparência").strong());
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut theme, Theme::System, "Sistema");
                    ui.selectable_value(&mut theme, Theme::Dark, "Escuro");
                    ui.selectable_value(&mut theme, Theme::Light, "Claro");
                });
                ui.add_space(10.0);
                ui.separator();
                if ui.button("Restaurar padrões").clicked() {
                    let output = self.settings.output.clone();
                    self.settings = Settings { output, ..Settings::default() };
                    recheck = true;
                }
            });
        self.show_settings = open;
        if theme != self.prefs.theme {
            self.prefs.theme = theme;
            style::apply(ctx, theme);
        }
        if recheck {
            self.check_yt_dlp(ctx);
        }
        if update {
            self.update_yt_dlp(ctx);
        }
        if install {
            self.install_yt_dlp(ctx);
        }
    }
}

fn status_cell(ui: &mut egui::Ui, status: &TrackStatus, chosen: Option<&Chosen>) {
    let video_link = |ui: &mut egui::Ui| {
        if let Some(c) = chosen {
            ui.hyperlink_to(RichText::new(&c.title).small(), &c.url).on_hover_text(&c.url);
        }
    };
    match status {
        TrackStatus::Waiting => {
            ui.label(RichText::new("Na fila").color(GRAY));
        }
        TrackStatus::Paused(reason) => {
            ui.label(RichText::new(format!("⏸ Pausa: {reason}")).color(YELLOW));
        }
        TrackStatus::Searching => {
            ui.spinner();
            ui.label("Procurando no YouTube…");
        }
        TrackStatus::Downloading { progress, .. } => {
            ui.vertical(|ui| {
                ui.add_space(3.0);
                let text = if *progress >= 1.0 {
                    "Convertendo…".to_string()
                } else {
                    format!("Baixando {:.0}%", progress * 100.0)
                };
                ui.add(
                    egui::ProgressBar::new(*progress)
                        .desired_width(200.0)
                        .desired_height(14.0)
                        .fill(BLUE)
                        .animate(*progress >= 1.0)
                        .text(RichText::new(text).small().color(Color32::WHITE)),
                );
                video_link(ui);
            });
        }
        TrackStatus::Tagging => {
            ui.spinner();
            ui.label("Gravando tags e capa…");
        }
        TrackStatus::Done => {
            ui.vertical(|ui| {
                ui.add_space(3.0);
                ui.colored_label(GREEN, "✔ Baixada");
                video_link(ui);
            });
        }
        TrackStatus::Found { .. } => {
            ui.vertical(|ui| {
                ui.add_space(3.0);
                ui.colored_label(GREEN, "✔ Encontrada");
                video_link(ui);
            });
        }
        TrackStatus::Skipped => {
            ui.label(RichText::new("● Já existia").color(GRAY));
        }
        TrackStatus::Tagged => {
            ui.label(RichText::new("● Já existia (tags gravadas)").color(GRAY));
        }
        TrackStatus::Copied { from } => {
            ui.vertical(|ui| {
                ui.add_space(3.0);
                ui.colored_label(GREEN, "✔ Copiada").on_hover_text(format!("Mesma música de \"{from}\": copiada em vez de baixar de novo"));
                ui.label(RichText::new(format!("de {from}")).small().color(GRAY));
            });
        }
        TrackStatus::NotSelected => {
            ui.label(RichText::new("— fora da seleção").color(GRAY));
        }
        TrackStatus::Failed(e) => {
            ui.vertical(|ui| {
                ui.add_space(3.0);
                ui.colored_label(RED, "✖ Falhou").on_hover_text(e);
                ui.label(RichText::new(e).small().color(GRAY)).on_hover_text(e);
            });
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        self.handle_messages(ui.ctx());
        if self.prefs_dirty {
            self.prefs_dirty = false;
            if let Some(storage) = frame.storage_mut() {
                eframe::App::save(self, storage);
                storage.flush();
            }
        }
        let ctx = ui.ctx().clone();

        egui::Panel::top("top")
            .frame(style::panel_frame(&ctx, 16.0))
            .show(ui, |ui| self.top_bar(ui));
        egui::Panel::bottom("bottom")
            .frame(style::panel_frame(&ctx, 16.0))
            .show(ui, |ui| self.bottom_bar(ui));
        self.player_tick(&ctx);
        if self.player.now.is_some() || self.player_waiting.is_some() || self.player.error.is_some() {
            egui::Panel::bottom("player")
                .frame(style::panel_frame(&ctx, 16.0).fill(ctx.global_style().visuals.faint_bg_color))
                .show(ui, |ui| self.player_bar(ui));
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::central_panel(&ctx.global_style()).inner_margin(16.0))
            .show(ui, |ui| self.track_table(ui));
        if self.show_settings {
            self.settings_window(&ctx);
        }
        if self.swap.is_some() {
            self.swap_window(&ctx);
        }

        let ready = self.job.as_ref().is_some_and(|j| j.summary.is_some());
        // Teste: PLAYLIST_DL_PLAY=<n> toca a faixa n ao terminar; PLAYLIST_DL_VOLUME=<0-100>.
        if ready && !self.debug.played {
            if let Some(i) = std::env::var("PLAYLIST_DL_PLAY").ok().and_then(|v| v.parse::<usize>().ok()) {
                self.debug.played = true;
                if let Some(v) = std::env::var("PLAYLIST_DL_VOLUME").ok().and_then(|v| v.parse::<u8>().ok()) {
                    self.player.volume = v;
                }
                self.play_index(i);
                // PLAYLIST_DL_SEEK_END=<s>: pula para s segundos antes do fim.
                if let Some(left) = std::env::var("PLAYLIST_DL_SEEK_END").ok().and_then(|v| v.parse::<f64>().ok()) {
                    if let Some(d) = self.player.now.as_ref().map(|n| n.duration) {
                        self.player.seek(d - left);
                    }
                }
            }
        }
        // Teste: PLAYLIST_DL_SWAP=<n> abre "Trocar vídeo" da faixa n ao terminar.
        if ready && self.swap.is_none() && !self.debug.swap_opened {
            if let Some(i) = std::env::var("PLAYLIST_DL_SWAP").ok().and_then(|v| v.parse::<usize>().ok()) {
                self.debug.swap_opened = true;
                self.open_swap(&ctx, i);
            }
        }
        self.debug.tick(&ctx, ready);
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        if self.debug.output.is_some() {
            return; // modo de teste: não mexe nas preferências reais
        }
        eframe::set_value(storage, SETTINGS_KEY, &self.settings);
        eframe::set_value(storage, PREFS_KEY, &self.prefs);
    }

    fn on_exit(&mut self) {
        self.player.stop();
        if let Some(job) = &self.job {
            job.cancel.cancel();
        }
    }
}
