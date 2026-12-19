//! O processo completo: lê a playlist, escolhe o vídeo de cada faixa, baixa,
//! converte e grava as tags. Avisa o andamento por eventos, para a CLI
//! imprimir e o app atualizar a tela.

use crate::sources::{self, Batch, Track};
use crate::score::{self, Scored};
use crate::tags;
use crate::lyrics;
use crate::ytmusic;
use crate::youtube::{self, AudioFormat, Output, YtDlp};
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio::sync::{watch, Semaphore};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

/// Nota a partir da qual a segunda busca (com o nome do álbum) é dispensada.
const GOOD_ENOUGH: f64 = 90.0;

/// Preferências do usuário (o app salva entre uma abertura e outra).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub output: PathBuf,
    pub format: AudioFormat,
    /// kbps (ignorado no FLAC).
    pub quality: u32,
    /// Procura a letra (LRCLIB): grava no arquivo e salva um .lrc ao lado.
    pub lyrics: bool,
    /// Deixa todas as faixas com volume parecido.
    pub normalize: bool,
    /// Salva a letra sincronizada num arquivo .lrc ao lado do áudio.
    pub save_lrc: bool,
    /// Cria a playlist .m3u8 em cada pasta.
    pub save_m3u: bool,
    /// Grava busca.log e falhas.txt em cada pasta.
    pub save_logs: bool,
    /// Segundos de pausa depois de cada download (evita o bloqueio do YouTube).
    pub pause_between: u32,
    /// Procura primeiro no YouTube Music (áudio oficial).
    pub use_ytmusic: bool,
    /// Se nada servir, procura também no SoundCloud.
    pub use_soundcloud: bool,
    /// Navegador cuja sessão do YouTube o yt-dlp usa ("" = nenhum).
    pub cookies_browser: String,
    pub jobs: usize,
    pub candidates: usize,
    pub min_score: f64,
    pub lang: String,
    pub yt_dlp: String,
}

impl Settings {
    pub fn yt_dlp(&self) -> YtDlp {
        YtDlp::new(&self.yt_dlp, &self.lang, Some(&self.cookies_browser))
    }

    /// Nenhum arquivo além do áudio (sem .lrc, .m3u8 e logs)?
    pub fn only_audio(&self) -> bool {
        !self.save_lrc && !self.save_m3u && !self.save_logs
    }

    pub fn set_only_audio(&mut self, on: bool) {
        self.save_lrc = !on;
        self.save_m3u = !on;
        self.save_logs = !on;
    }
}

impl Default for Settings {
    fn default() -> Self {
        let base = dirs::audio_dir()
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("."));
        Self {
            output: base.join("Playlists"),
            format: AudioFormat::Mp3,
            quality: 320,
            lyrics: true,
            normalize: false,
            save_lrc: true,
            save_m3u: true,
            save_logs: true,
            pause_between: 3,
            use_ytmusic: true,
            use_soundcloud: true,
            cookies_browser: String::new(),
            jobs: 3,
            candidates: 8,
            min_score: 40.0,
            lang: "pt".into(),
            yt_dlp: youtube::find_yt_dlp(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct RunOptions {
    /// Só escolhe os vídeos, sem baixar.
    pub dry_run: bool,
    /// Só carrega a lista de faixas (nem busca no YouTube).
    pub load_only: bool,
    /// Processa só as N primeiras faixas.
    pub limit: Option<usize>,
    /// Processa só estas faixas (`Track::key`). `None` = todas.
    pub only: Option<HashSet<String>>,
    /// Processa só estas posições na lista (começam em 1). `None` = todas.
    pub only_positions: Option<HashSet<usize>>,
    /// Vídeo escolhido à mão para uma faixa (`Track::key` → vídeo). Substitui
    /// o arquivo que já existir.
    pub overrides: HashMap<String, Override>,
}

/// Vídeo escolhido pelo usuário no lugar do automático.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Override {
    pub url: String,
    pub title: String,
    /// Nota, se veio da lista de candidatos; `None` para link colado.
    pub score: Option<f64>,
}

/// Um vídeo encontrado na busca, com a nota e os motivos.
#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    /// "YouTube Music", "YouTube" ou "SoundCloud".
    pub source: String,
    pub title: String,
    pub url: String,
    pub channel: String,
    pub duration: Option<f64>,
    pub score: f64,
    pub reasons: Vec<String>,
}

impl From<&Scored> for Choice {
    fn from(s: &Scored) -> Self {
        Choice {
            source: s.candidate.source.label().to_string(),
            title: s.candidate.title.clone(),
            url: s.candidate.url(),
            channel: s.candidate.channel_name().to_string(),
            duration: s.candidate.duration,
            score: s.score,
            reasons: s.reasons.clone(),
        }
    }
}

/// Lê "1,3,5-7" como {1, 3, 5, 6, 7}.
pub fn parse_positions(text: &str) -> anyhow::Result<HashSet<usize>> {
    let mut set = HashSet::new();
    for part in text.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        match part.split_once('-') {
            Some((a, b)) => {
                let (a, b): (usize, usize) = (a.trim().parse()?, b.trim().parse()?);
                if a > b {
                    bail!("intervalo invertido: {part}");
                }
                set.extend(a..=b);
            }
            None => {
                set.insert(part.parse()?);
            }
        }
    }
    Ok(set)
}

#[derive(Clone, Debug, PartialEq)]
pub enum TrackStatus {
    Waiting,
    Searching,
    /// Vídeo escolhido (fim da linha no modo simulação).
    /// `score` = None quando o link já indicava o vídeo (YouTube).
    Found { title: String, url: String, score: Option<f64> },
    /// `progress`: 0.0 a 1.0 do download; 1.0 = convertendo para MP3.
    Downloading { title: String, url: String, score: Option<f64>, progress: f32 },
    /// Esperando: o YouTube pediu uma pausa ou o disco está quase cheio.
    Paused(String),
    Tagging,
    Done,
    /// O MP3 já existia, completo.
    Skipped,
    /// O MP3 já existia sem tags; as tags foram gravadas.
    Tagged,
    /// Fora da seleção do usuário.
    NotSelected,
    /// A mesma música já foi baixada em outra lista desta fila: o arquivo foi
    /// copiado de lá (sem baixar de novo). `from` = nome da outra lista.
    Copied { from: String },
    Failed(String),
}

impl TrackStatus {
    pub fn is_finished(&self) -> bool {
        matches!(
            self,
            Self::Done
                | Self::Copied { .. }
                | Self::Skipped
                | Self::Tagged
                | Self::Failed(_)
                | Self::Found { .. }
                | Self::NotSelected
        )
    }
}

#[derive(Clone, Debug, Default)]
pub struct Summary {
    pub done: usize,
    /// Faixas repetidas entre listas, copiadas em vez de baixadas (contam em `done`).
    pub copied: usize,
    pub skipped: usize,
    pub failed: usize,
    pub cancelled: bool,
    pub folder: PathBuf,
}

#[derive(Clone, Debug)]
pub enum Event {
    Info(String),
    Loaded {
        /// Ex.: "Playlist do Spotify", "Álbum do Deezer", "Seleção".
        kind: Option<String>,
        title: String,
        creator: Option<String>,
        cover: Option<String>,
        folder: PathBuf,
        /// Título de cada grupo (playlist/álbum); `Track::group` indexa aqui.
        groups: Vec<String>,
        tracks: Vec<Track>,
        /// O lote completo, para refazer faixas depois sem ler os links de novo.
        batch: Batch,
    },
    /// Vídeos encontrados na busca de uma faixa, do melhor para o pior.
    Candidates { index: usize, list: Vec<Choice> },
    /// O YouTube limitou os downloads: todos esperam `seconds` e tentam de novo.
    Cooldown { seconds: u64, attempt: u32 },
    /// Pouco espaço livre: os downloads esperam até liberar (`None` = voltou ao normal).
    DiskLow { free_mb: Option<u64> },
    /// Andamento da leitura dos links (antes de `Loaded`).
    Loading { done: usize, total: usize },
    /// Aviso que não interrompe (ex.: um dos links não pôde ser lido).
    Warning(String),
    /// `index` é a posição em `tracks` (começa em 0).
    Track { index: usize, status: TrackStatus },
    Finished(Summary),
}

pub type Sink = Arc<dyn Fn(Event) + Send + Sync>;

pub async fn run(
    settings: &Settings,
    input: &str,
    opts: RunOptions,
    sink: Sink,
    cancel: CancellationToken,
) -> Result<Summary> {
    let client = http_client()?;
    let yt = settings.yt_dlp();
    let on_progress = |done: usize, total: usize| sink(Event::Loading { done, total });
    let mut batch = tokio::select! {
        b = sources::fetch_all(&client, &yt, input, &on_progress) => b?,
        _ = cancel.cancelled() => {
            let summary = Summary { cancelled: true, folder: settings.output.clone(), ..Default::default() };
            sink(Event::Finished(summary.clone()));
            return Ok(summary);
        }
    };
    for w in &batch.warnings {
        sink(Event::Warning(w.clone()));
    }
    if let Some(n) = opts.limit {
        batch.tracks.truncate(n);
    }
    if batch.tracks.is_empty() {
        bail!("\"{}\" não tem faixas", batch.title());
    }
    let folder = match batch.groups.as_slice() {
        [g] => settings.output.join(sanitize(&g.folder_name)),
        _ => settings.output.clone(),
    };
    sink(Event::Loaded {
        kind: Some(batch.description()),
        title: batch.title(),
        creator: batch.creator(),
        cover: batch.cover(),
        folder: folder.clone(),
        groups: batch
            .groups
            .iter()
            .map(|g| if g.description == g.title { g.title.clone() } else { format!("{} ({})", g.title, g.description) })
            .collect(),
        tracks: batch.tracks.clone(),
        batch: batch.clone(),
    });
    if opts.load_only {
        let summary = Summary { folder, ..Default::default() };
        sink(Event::Finished(summary.clone()));
        return Ok(summary);
    }
    run_batch(settings, batch, opts, sink, cancel).await
}

/// Processa um lote já carregado (sem emitir `Loaded`). Usado por `run` e
/// para refazer faixas escolhidas (ex.: depois de trocar o vídeo).
pub async fn run_batch(
    settings: &Settings,
    batch: Batch,
    opts: RunOptions,
    sink: Sink,
    cancel: CancellationToken,
) -> Result<Summary> {
    let client = http_client()?;
    let yt = settings.yt_dlp();
    let version = yt.check().await?;
    sink(Event::Info(format!("yt-dlp {version}")));

    let groups: Vec<GroupCtx> = batch
        .groups
        .iter()
        .enumerate()
        .map(|(i, g)| {
            let count = batch.tracks.iter().filter(|t| t.group == i).count();
            GroupCtx {
                title: g.title.clone(),
                folder: settings.output.join(sanitize(&g.folder_name)),
                numbered: g.numbered,
                width: count.to_string().len().max(2),
            }
        })
        .collect();
    let folder = match groups.as_slice() {
        [g] => g.folder.clone(),
        _ => settings.output.clone(),
    };

    let selected = |t: &Track| {
        !(opts.only.as_ref().is_some_and(|only| !only.contains(&t.key()))
            || opts.only_positions.as_ref().is_some_and(|only| !only.contains(&t.position)))
    };
    // Só cria as pastas dos grupos que têm alguma faixa marcada (e limpa
    // restos de downloads interrompidos em execuções anteriores).
    for (i, g) in groups.iter().enumerate() {
        if batch.tracks.iter().any(|t| t.group == i && selected(t)) {
            tokio::fs::create_dir_all(&g.folder).await?;
            if opts.only.is_none() {
                remove_partial_files(&g.folder).await;
            }
        }
    }

    let summary = Arc::new(Mutex::new(Summary { folder: folder.clone(), ..Default::default() }));
    let ctx = Arc::new(Ctx {
        yt,
        client,
        groups,
        settings: settings.clone(),
        opts: opts.clone(),
        log: Mutex::new(Vec::new()),
        failures: Mutex::new(Vec::new()),
        sink: sink.clone(),
        cooldown: Mutex::new(None),
        strikes: AtomicU32::new(0),
        disk_low: AtomicBool::new(false),
    });

    // A mesma música (mesmo ID no serviço) em várias listas: só a primeira é
    // baixada; as outras esperam por ela e copiam o arquivo. Faixas com vídeo
    // trocado à mão ficam de fora (são independentes).
    let has_override = |t: &Track| {
        opts.overrides.contains_key(&t.key()) || opts.overrides.contains_key(&format!("#{}", t.position))
    };
    let mut primary_of: HashMap<String, usize> = HashMap::new();
    let mut channels: HashMap<usize, watch::Sender<Option<PrimaryResult>>> = HashMap::new();

    // Uma tarefa por faixa; o semáforo limita quantas baixam ao mesmo tempo.
    let permits = Arc::new(Semaphore::new(settings.jobs.max(1)));
    let mut tasks = JoinSet::new();
    for (index, track) in batch.tracks.iter().cloned().enumerate() {
        if !selected(&track) {
            sink(Event::Track { index, status: TrackStatus::NotSelected });
            continue;
        }
        let (ctx, sink, summary, permits) = (ctx.clone(), sink.clone(), summary.clone(), permits.clone());
        let dup_of = if has_override(&track) { None } else { primary_of.get(&track.id).copied() };
        let role = match dup_of {
            Some(p) => Role::Copy {
                from: batch.tracks[p].clone(),
                rx: channels.get(&p).expect("canal da primeira cópia").subscribe(),
            },
            None => {
                if !has_override(&track) {
                    primary_of.insert(track.id.clone(), index);
                }
                let (tx, _rx) = watch::channel(None);
                channels.insert(index, tx.clone());
                Role::Primary(tx)
            }
        };
        tasks.spawn(async move {
            let emit = |status: TrackStatus| sink(Event::Track { index, status });
            let status = match role {
                Role::Primary(tx) => {
                    let status = match permits.acquire_owned().await {
                        Ok(_permit) => {
                            let cands = |list: Vec<Choice>| sink(Event::Candidates { index, list });
                            process(&ctx, &track, &emit, &cands).await
                        }
                        Err(_) => TrackStatus::Failed("interrompido".into()),
                    };
                    let file = youtube::audio_path(&ctx.file_base(&track), ctx.settings.format);
                    let file = file.exists().then_some(file);
                    let _ = tx.send(Some(PrimaryResult { status: status.clone(), file }));
                    status
                }
                Role::Copy { from, mut rx } => {
                    let primary = match rx.wait_for(|r| r.is_some()).await {
                        Ok(r) => r.clone().expect("resultado da primeira cópia"),
                        Err(_) => PrimaryResult { status: TrackStatus::Failed("interrompido".into()), file: None },
                    };
                    copy_duplicate(&ctx, &track, &from, primary, &emit).await
                }
            };
            {
                let mut s = summary.lock().unwrap();
                match &status {
                    TrackStatus::Skipped | TrackStatus::Tagged => s.skipped += 1,
                    TrackStatus::Failed(e) => {
                        s.failed += 1;
                        ctx.failures
                            .lock()
                            .unwrap()
                            .push((track.group, format!("{} - {} :: {e}", track.artist, track.title)));
                    }
                    TrackStatus::Copied { .. } => {
                        s.done += 1;
                        s.copied += 1;
                    }
                    _ => s.done += 1,
                }
            }
            emit(status);
        });
    }
    drop(channels);

    // Cancelar aborta as tarefas; os processos do yt-dlp morrem junto
    // (kill_on_drop).
    let cancelled = tokio::select! {
        _ = async { while tasks.join_next().await.is_some() {} } => false,
        _ = cancel.cancelled() => true,
    };
    if cancelled {
        tasks.abort_all();
        while tasks.join_next().await.is_some() {}
    }

    // Arquivos de cada pasta: busca.log, falhas.txt e a playlist .m3u8.
    for (i, g) in ctx.groups.iter().enumerate() {
        if !g.folder.exists() {
            continue;
        }
        if cancelled {
            remove_partial_files(&g.folder).await;
        }
        if !cancelled && !opts.dry_run && g.numbered && settings.save_m3u {
            let tracks: Vec<&Track> = batch.tracks.iter().filter(|t| t.group == i).collect();
            write_m3u(&ctx, g, &tracks).await;
        }
        let pick = |v: &Mutex<Vec<(usize, String)>>| -> Vec<String> {
            v.lock().unwrap().iter().filter(|(gi, _)| *gi == i).map(|(_, l)| l.clone()).collect()
        };
        if !settings.save_logs {
            continue;
        }
        let log = pick(&ctx.log);
        if !log.is_empty() {
            let text = log.join("\n") + "\n";
            let path = g.folder.join("busca.log");
            if opts.only.is_some() || !opts.overrides.is_empty() {
                // Execução parcial (ex.: vídeo trocado): acrescenta ao log existente.
                use tokio::io::AsyncWriteExt;
                let mut f = tokio::fs::OpenOptions::new().create(true).append(true).open(&path).await?;
                f.write_all(text.as_bytes()).await?;
            } else {
                tokio::fs::write(&path, text).await?;
            }
        }
        let failed = pick(&ctx.failures);
        if failed.is_empty() {
            let _ = tokio::fs::remove_file(g.folder.join("falhas.txt")).await;
        } else {
            tokio::fs::write(g.folder.join("falhas.txt"), failed.join("\n") + "\n").await?;
        }
    }

    let mut result = summary.lock().unwrap().clone();
    result.cancelled = cancelled;
    sink(Event::Finished(result.clone()));
    Ok(result)
}

/// Caminho do arquivo de áudio de uma faixa do lote (mesma regra do download).
pub fn track_file(settings: &Settings, batch: &Batch, track: &Track) -> PathBuf {
    let Some(g) = batch.groups.get(track.group).or(batch.groups.last()) else {
        return PathBuf::new();
    };
    let name = if g.numbered {
        let count = batch.tracks.iter().filter(|t| t.group == track.group).count();
        let width = count.to_string().len().max(2);
        format!("{:0w$} - {} - {}", track.position, track.main_artist(), track.title, w = width)
    } else {
        format!("{} - {}", track.main_artist(), track.title)
    };
    let base = settings.output.join(sanitize(&g.folder_name)).join(sanitize(&name));
    youtube::audio_path(&base, settings.format)
}

fn http_client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .user_agent(concat!("playlist-dl/", env!("CARGO_PKG_VERSION")))
        .timeout(std::time::Duration::from_secs(60))
        .build()?)
}

/// Busca os vídeos candidatos de uma faixa (as duas buscas), do melhor para o pior.
pub async fn search_candidates(settings: &Settings, track: &Track) -> Result<Vec<Choice>> {
    let yt = settings.yt_dlp();
    let mut lines = Vec::new();
    let client = http_client()?;
    let found = gather(&yt, &client, settings, track, true, &mut lines).await;
    if found.is_empty() {
        bail!("a busca não retornou resultados");
    }
    Ok(found.iter().map(Choice::from).collect())
}

/// Melhor resultado do SoundCloud para a faixa, se passar da nota mínima.
async fn soundcloud_alternative(ctx: &Ctx, track: &Track) -> Option<Scored> {
    let q = format!("{} {}", track.main_artist(), score::core_title(&track.title));
    let found = ctx.yt.search_soundcloud(&q, ctx.settings.candidates).await.ok()?;
    found
        .iter()
        .map(|c| score::score(track, c))
        .filter(|s| s.score >= ctx.settings.min_score)
        .max_by(|a, b| a.score.total_cmp(&b.score))
}

/// Faz as buscas e devolve os candidatos com nota, do melhor para o pior,
/// sem repetir vídeo. Sem `all`, para na primeira busca com resultado ótimo.
async fn gather(
    yt: &YtDlp,
    client: &reqwest::Client,
    settings: &Settings,
    track: &Track,
    all: bool,
    lines: &mut Vec<String>,
) -> Vec<Scored> {
    let max = settings.candidates;
    let title = score::core_title(&track.title);
    let mut scored: Vec<Scored> = Vec::new();
    let good = |scored: &[Scored]| !all && scored.iter().any(|s| s.score >= GOOD_ENOUGH);

    // 1) YouTube Music: áudio oficial, com artista, álbum e duração.
    if settings.use_ytmusic {
        let q = format!("{} {}", track.main_artist(), title);
        lines.push(format!("  BUSCA YouTube Music '{q}'"));
        match ytmusic::search_songs(client, &q, max, &settings.lang).await {
            Ok(found) => add_scored(track, found, &mut scored, lines),
            Err(e) => lines.push(format!("  ERRO {e}")),
        }
    }
    // 2) YouTube: clipes, áudios enviados por canais, ao vivo...
    if !good(&scored) {
        let queries = [
            format!("{} - {}", track.main_artist(), title),
            format!("{} {} {}", track.main_artist(), title, track.album),
        ];
        for q in &queries {
            lines.push(format!("  BUSCA YouTube '{q}'"));
            match yt.search(q, max).await {
                Ok(found) => add_scored(track, found, &mut scored, lines),
                Err(e) => lines.push(format!("  ERRO {e}")),
            }
            if good(&scored) {
                break;
            }
        }
    }
    // 3) SoundCloud: último recurso, quando nada passou da nota mínima.
    if settings.use_soundcloud && (all || !scored.iter().any(|s| s.score >= settings.min_score)) {
        let q = format!("{} {}", track.main_artist(), title);
        lines.push(format!("  BUSCA SoundCloud '{q}'"));
        match yt.search_soundcloud(&q, max).await {
            Ok(found) => add_scored(track, found, &mut scored, lines),
            Err(e) => lines.push(format!("  ERRO {e}")),
        }
    }
    scored.sort_by(|a, b| b.score.total_cmp(&a.score));
    scored
}

/// Dá nota aos resultados e guarda os que ainda não estavam (mesmo vídeo
/// achado no YouTube Music e no YouTube conta uma vez só).
fn add_scored(track: &Track, found: Vec<youtube::Candidate>, scored: &mut Vec<Scored>, lines: &mut Vec<String>) {
    for c in found {
        if scored.iter().any(|s| s.candidate.id == c.id) {
            continue;
        }
        let s = score::score(track, &c);
        lines.push(format!(
            "    {:>7.1}  {} [{}] {}s ({}) | {}",
            s.score,
            c.title,
            c.channel_name(),
            c.duration.map(|d| d as i64).unwrap_or(-1),
            c.source.label(),
            s.reasons.join(", ")
        ));
        scored.push(s);
    }
}

/// Papel de cada tarefa quando a mesma música aparece em várias listas.
enum Role {
    Primary(watch::Sender<Option<PrimaryResult>>),
    Copy { from: Track, rx: watch::Receiver<Option<PrimaryResult>> },
}

/// Como terminou a primeira cópia de uma música repetida.
#[derive(Clone)]
struct PrimaryResult {
    status: TrackStatus,
    /// Arquivo de áudio dela, se existir.
    file: Option<PathBuf>,
}

/// Faixa repetida: copia o arquivo da primeira cópia em vez de baixar de novo.
async fn copy_duplicate(
    ctx: &Ctx,
    track: &Track,
    from: &Track,
    primary: PrimaryResult,
    emit: &(impl Fn(TrackStatus) + Send + Sync),
) -> TrackStatus {
    let base = ctx.file_base(track);
    let dest = youtube::audio_path(&base, ctx.settings.format);
    let from_list = ctx.group(from).title.clone();
    if dest.exists() && !ctx.opts.dry_run && !is_complete(&dest, track.duration) {
        let _ = tokio::fs::remove_file(&dest).await;
    }
    if dest.exists() {
        return TrackStatus::Skipped;
    }
    if ctx.opts.dry_run {
        // Simulação: mesmo vídeo da primeira cópia.
        return primary.status;
    }
    let Some(src) = primary.file else {
        return match primary.status {
            TrackStatus::Failed(e) => TrackStatus::Failed(format!("falhou também em \"{from_list}\": {e}")),
            _ => TrackStatus::Failed(format!("não foi baixada em \"{from_list}\"")),
        };
    };
    emit(TrackStatus::Tagging);
    if let Err(e) = tokio::fs::copy(&src, &dest).await {
        return TrackStatus::Failed(format!("não consegui copiar de \"{from_list}\": {e}"));
    }
    let src_lrc = youtube::with_suffix(&ctx.file_base(from), ".lrc");
    if src_lrc.exists() && ctx.settings.save_lrc {
        let _ = tokio::fs::copy(&src_lrc, youtube::with_suffix(&base, ".lrc")).await;
    }
    if let Err(e) = tags::retag_copy(&dest, track.position, &ctx.group(track).title).await {
        return TrackStatus::Failed(format!("copiou, mas falhou ao ajustar as tags: {e}"));
    }
    ctx.log(track, format!("FAIXA {} - {} | COPIADA de \"{from_list}\"", track.artist, track.title));
    TrackStatus::Copied { from: from_list }
}

/// Pasta e numeração de um grupo (playlist/álbum) do lote.
struct GroupCtx {
    title: String,
    folder: PathBuf,
    numbered: bool,
    width: usize,
}

struct Ctx {
    yt: YtDlp,
    client: reqwest::Client,
    groups: Vec<GroupCtx>,
    settings: Settings,
    opts: RunOptions,
    /// Linhas de log e falhas, com o índice do grupo.
    log: Mutex<Vec<(usize, String)>>,
    failures: Mutex<Vec<(usize, String)>>,
    sink: Sink,
    /// Até quando todos esperam (bloqueio do YouTube) e quantas vezes já houve.
    cooldown: Mutex<Option<Instant>>,
    strikes: AtomicU32,
    disk_low: AtomicBool,
}

/// Abaixo disto, os downloads esperam liberar espaço.
const MIN_FREE_BYTES: u64 = 1024 * 1024 * 1024;
/// Pausas seguidas quando o YouTube bloqueia: 3, 10 e 20 minutos.
const COOLDOWNS: [u64; 3] = [180, 600, 1200];
/// Quantas vezes uma faixa espera o bloqueio passar antes de desistir.
const MAX_COOLDOWN_RETRIES: u32 = 4;

/// Espaço livre (bytes) no disco da pasta.
#[cfg(windows)]
fn free_space(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    let mut p = path.to_path_buf();
    while !p.exists() {
        p = p.parent()?.to_path_buf();
    }
    let wide: Vec<u16> = p.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let mut free: u64 = 0;
    // SAFETY: `wide` termina em zero; os ponteiros nulos são permitidos pela API.
    let ok = unsafe {
        windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(free)
}

/// Espaço livre (bytes) no disco da pasta.
#[cfg(unix)]
fn free_space(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let mut p = path.to_path_buf();
    while !p.exists() {
        p = p.parent()?.to_path_buf();
    }
    let c = std::ffi::CString::new(p.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c` é um caminho C válido e `st` um buffer do tamanho certo.
    let r = unsafe { libc::statvfs(c.as_ptr(), &mut st) };
    (r == 0).then(|| st.f_bavail as u64 * st.f_frsize as u64)
}

/// O arquivo parece completo? Ilegível ou com menos de 60% da duração
/// esperada = cortado (ex.: o app foi fechado no meio da conversão).
pub fn is_complete(path: &Path, expected_secs: u32) -> bool {
    use lofty::prelude::AudioFile;
    let Ok(f) = lofty::read_from_path(path) else { return false };
    let props = f.properties();
    let got = props.duration().as_secs_f64();
    if got < 1.0 {
        return false;
    }
    if expected_secs >= 30 && got < expected_secs as f64 * 0.6 {
        return false;
    }
    // O cabeçalho do MP3 guarda a duração total mesmo se o arquivo foi
    // cortado: confere também o tamanho (duração × taxa ÷ 8).
    let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0) as f64;
    match props.audio_bitrate().or(props.overall_bitrate()) {
        Some(kbps) if kbps > 0 => size >= got * kbps as f64 * 1000.0 / 8.0 * 0.6,
        _ => true,
    }
}

impl Ctx {
    /// Espera enquanto o YouTube estiver bloqueando ou o disco estiver cheio.
    async fn wait_ready(&self, emit: &(impl Fn(TrackStatus) + Send + Sync)) {
        loop {
            let until = *self.cooldown.lock().unwrap();
            if let Some(t) = until.filter(|t| *t > Instant::now()) {
                emit(TrackStatus::Paused("o YouTube pediu uma pausa".into()));
                tokio::time::sleep(t - Instant::now()).await;
                continue;
            }
            match free_space(&self.settings.output) {
                Some(free) if free < MIN_FREE_BYTES => {
                    if !self.disk_low.swap(true, Ordering::SeqCst) {
                        (self.sink)(Event::DiskLow { free_mb: Some(free / 1024 / 1024) });
                    }
                    emit(TrackStatus::Paused("disco quase cheio".into()));
                    tokio::time::sleep(std::time::Duration::from_secs(15)).await;
                    continue;
                }
                _ => {
                    if self.disk_low.swap(false, Ordering::SeqCst) {
                        (self.sink)(Event::DiskLow { free_mb: None });
                    }
                }
            }
            return;
        }
    }

    /// O YouTube bloqueou: todos param. Vários downloads batendo no mesmo
    /// bloqueio contam uma vez só.
    fn start_cooldown(&self) {
        let mut c = self.cooldown.lock().unwrap();
        if c.is_some_and(|t| t > Instant::now()) {
            return;
        }
        let n = self.strikes.fetch_add(1, Ordering::SeqCst);
        // PLAYLIST_DL_COOLDOWN_SECS: pausa curta, só para testes.
        let secs = std::env::var("PLAYLIST_DL_COOLDOWN_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(COOLDOWNS[(n as usize).min(COOLDOWNS.len() - 1)]);
        *c = Some(Instant::now() + std::time::Duration::from_secs(secs));
        (self.sink)(Event::Cooldown { seconds: secs, attempt: n + 1 });
    }

    fn group(&self, track: &Track) -> &GroupCtx {
        &self.groups[track.group.min(self.groups.len() - 1)]
    }

    /// Caminho do arquivo da faixa, sem a extensão.
    fn file_base(&self, track: &Track) -> PathBuf {
        let g = self.group(track);
        let name = if g.numbered {
            format!("{:0w$} - {} - {}", track.position, track.main_artist(), track.title, w = g.width)
        } else {
            format!("{} - {}", track.main_artist(), track.title)
        };
        g.folder.join(sanitize(&name))
    }

    fn log(&self, track: &Track, line: String) {
        self.log.lock().unwrap().push((track.group, line));
    }
}

/// Grava "<playlist>.m3u8" com as faixas que existem na pasta, na ordem da lista.
async fn write_m3u(ctx: &Ctx, g: &GroupCtx, tracks: &[&Track]) {
    let mut text = String::from("#EXTM3U\n");
    for t in tracks {
        let file = youtube::audio_path(&ctx.file_base(t), ctx.settings.format);
        if let Some(name) = file.file_name().filter(|_| file.exists()) {
            text.push_str(&format!("#EXTINF:{},{} - {}\n{}\n", t.duration, t.artist, t.title, name.to_string_lossy()));
        }
    }
    let path = g.folder.join(format!("{}.m3u8", sanitize(&g.title)));
    let _ = tokio::fs::write(path, text).await;
}

async fn process(
    ctx: &Ctx,
    track: &Track,
    emit: &(impl Fn(TrackStatus) + Send + Sync),
    on_candidates: &(impl Fn(Vec<Choice>) + Send + Sync),
) -> TrackStatus {
    let base = ctx.file_base(track);
    let existing = youtube::audio_path(&base, ctx.settings.format);
    // Chave: ID da faixa ou "#<posição>" (usado pela linha de comando).
    let chosen = ctx.opts.overrides.get(&track.key()).or_else(|| ctx.opts.overrides.get(&format!("#{}", track.position)));
    if chosen.is_some() && !ctx.opts.dry_run {
        // Vídeo trocado à mão: o arquivo antigo (e a letra) dão lugar ao novo.
        let _ = tokio::fs::remove_file(&existing).await;
        let _ = tokio::fs::remove_file(youtube::with_suffix(&base, ".lrc")).await;
    }
    if existing.exists() && !ctx.opts.dry_run && !is_complete(&existing, track.duration) {
        // Arquivo cortado (app fechado no meio, disco cheio...): baixa de novo.
        ctx.log(track, format!("FAIXA {} - {} | ARQUIVO INCOMPLETO, baixando de novo", track.artist, track.title));
        let _ = tokio::fs::remove_file(&existing).await;
        let _ = tokio::fs::remove_file(youtube::with_suffix(&base, ".lrc")).await;
    }
    if existing.exists() {
        // Arquivo de uma execução anterior que parou antes das tags: completa.
        if !ctx.opts.dry_run && !tags::has_tag(&existing) {
            emit(TrackStatus::Tagging);
            return match finish_file(ctx, &existing, &base, track).await {
                Ok(()) => TrackStatus::Tagged,
                Err(e) => TrackStatus::Failed(format!("falhou ao gravar tags: {e}")),
            };
        }
        return TrackStatus::Skipped;
    }

    let (title, url, score) = match (chosen, &track.source_url) {
        (Some(ov), _) => {
            ctx.log(track, format!("FAIXA {} - {} | ESCOLHIDO À MÃO {}", track.artist, track.title, ov.url));
            (ov.title.clone(), ov.url.clone(), ov.score)
        }
        // O link já dizia qual vídeo (YouTube): sem busca.
        (None, Some(url)) => {
            ctx.log(track, format!("FAIXA {} - {} | LINK DIRETO {url}", track.artist, track.title));
            (format!("{} - {}", track.artist, track.title), url.clone(), None)
        }
        (None, None) => {
            ctx.wait_ready(emit).await;
            emit(TrackStatus::Searching);
            match find_best(ctx, track, on_candidates).await {
                Ok(b) => (b.candidate.title.clone(), b.candidate.url(), Some(b.score)),
                Err(e) => return TrackStatus::Failed(e.to_string()),
            }
        }
    };
    if ctx.opts.dry_run {
        return TrackStatus::Found { title, url, score };
    }

    emit(TrackStatus::Downloading { title: title.clone(), url: url.clone(), score, progress: 0.0 });
    // Repassa o progresso só quando muda pelo menos 2% (evita inundar a tela).
    let last = Mutex::new(-1.0f32);
    // O vídeo sendo baixado (muda se o YouTube bloquear e o SoundCloud entrar).
    let current = Mutex::new((title.clone(), url.clone(), score));
    let on_progress = |p: f32| {
        let mut l = last.lock().unwrap();
        if (p - *l).abs() >= 0.02 || (p >= 1.0 && *l < 1.0) {
            *l = p;
            let (t, u, sc) = current.lock().unwrap().clone();
            emit(TrackStatus::Downloading { title: t, url: u, score: sc, progress: p });
        }
    };
    let out = Output {
        format: ctx.settings.format,
        kbps: ctx.settings.quality,
        normalize: ctx.settings.normalize,
    };
    let mut waits = 0;
    let mp3 = loop {
        ctx.wait_ready(emit).await;
        *current.lock().unwrap() = (title.clone(), url.clone(), score);
        emit(TrackStatus::Downloading { title: title.clone(), url: url.clone(), score, progress: 0.0 });
        match ctx.yt.download_audio(&url, &base, out, &on_progress).await {
            Ok(p) => break p,
            Err(e) if e.downcast_ref::<youtube::RateLimited>().is_some() && waits < MAX_COOLDOWN_RETRIES => {
                waits += 1;
                // Durante o bloqueio, tenta a mesma faixa no SoundCloud antes de esperar.
                if waits == 1 && ctx.settings.use_soundcloud && !url.contains("soundcloud.com") {
                    if let Some(alt) = soundcloud_alternative(ctx, track).await {
                        ctx.log(track, format!(
                            "FAIXA {} - {} | YOUTUBE BLOQUEADO, usando SoundCloud: {} ({:.1})",
                            track.artist, track.title, alt.candidate.url(), alt.score
                        ));
                        let (t2, u2, s2) = (alt.candidate.title.clone(), alt.candidate.url(), Some(alt.score));
                        *current.lock().unwrap() = (t2.clone(), u2.clone(), s2);
                        emit(TrackStatus::Downloading { title: t2.clone(), url: u2.clone(), score: s2, progress: 0.0 });
                        if let Ok(p) = ctx.yt.download_audio(&u2, &base, out, &on_progress).await {
                            break p;
                        }
                    }
                }
                ctx.log(track, format!("FAIXA {} - {} | BLOQUEIO DO YOUTUBE ({e}), esperando", track.artist, track.title));
                ctx.start_cooldown();
            }
            Err(e) => return TrackStatus::Failed(e.to_string()),
        }
    };
    // Deu certo: o bloqueio passou. Uma pausa curta evita o próximo.
    ctx.strikes.store(0, Ordering::SeqCst);
    if ctx.settings.pause_between > 0 {
        let jitter = (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_millis()).unwrap_or(0) % 1500) as u64;
        tokio::time::sleep(std::time::Duration::from_millis(ctx.settings.pause_between as u64 * 1000 + jitter)).await;
    }
    emit(TrackStatus::Tagging);
    match finish_file(ctx, &mp3, &base, track).await {
        Ok(()) => TrackStatus::Done,
        Err(e) => TrackStatus::Failed(format!("baixou, mas falhou ao gravar tags: {e}")),
    }
}

/// Letra (se ligada) e tags. A letra sincronizada vira "<nome>.lrc".
async fn finish_file(ctx: &Ctx, audio: &Path, base: &Path, track: &Track) -> Result<()> {
    let lyrics = if ctx.settings.lyrics { lyrics::fetch(&ctx.client, track).await } else { None };
    if let Some(synced) = lyrics.as_ref().and_then(|l| l.synced.as_deref()).filter(|_| ctx.settings.save_lrc) {
        let _ = tokio::fs::write(youtube::with_suffix(base, ".lrc"), synced).await;
    }
    ctx.log(track, format!(
        "LETRA {} - {}: {}",
        track.artist,
        track.title,
        match &lyrics {
            Some(l) if l.synced.is_some() => "sincronizada",
            Some(_) => "simples",
            None => "não encontrada",
        }
    ));
    tags::write(&ctx.client, audio, track, &ctx.group(track).title, lyrics.as_ref().and_then(|l| l.for_tag())).await
}

async fn find_best(
    ctx: &Ctx,
    track: &Track,
    on_candidates: &(impl Fn(Vec<Choice>) + Send + Sync),
) -> Result<Scored> {
    let mut lines = vec![format!(
        "FAIXA {} - {} | álbum={} | duração={}s",
        track.artist, track.title, track.album, track.duration
    )];
    let scored = gather(&ctx.yt, &ctx.client, &ctx.settings, track, false, &mut lines).await;
    on_candidates(scored.iter().map(Choice::from).collect());

    let min = ctx.settings.min_score;
    let result = match scored.first() {
        Some(b) if b.score >= min => {
            lines.push(format!("  ESCOLHIDO {} ({:.1})", b.candidate.url(), b.score));
            Ok(b.clone())
        }
        Some(b) => Err(anyhow::anyhow!(
            "nenhum vídeo confiável (melhor nota {:.1}: \"{}\")",
            b.score,
            b.candidate.title
        )),
        None => Err(anyhow::anyhow!("a busca não retornou resultados")),
    };
    if let Err(e) = &result {
        lines.push(format!("  FALHA {e}"));
    }
    ctx.log(track, lines.join("\n"));
    result
}

/// Apaga restos de downloads interrompidos (só extensões temporárias do yt-dlp).
async fn remove_partial_files(folder: &Path) {
    let Ok(mut dir) = tokio::fs::read_dir(folder).await else { return };
    while let Ok(Some(entry)) = dir.next_entry().await {
        let name = entry.file_name().to_string_lossy().to_string();
        // Só os intermediários do download (todos levam ".part-dl." no nome).
        // Nunca por extensão: .m4a/.opus podem ser músicas prontas.
        let partial = name.contains(".part-dl.");
        if partial {
            let _ = tokio::fs::remove_file(entry.path()).await;
        }
    }
}

/// Troca caracteres proibidos em nomes de arquivo (Windows e Linux).
pub fn sanitize(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let s = s.trim().trim_end_matches('.').to_string();
    s.chars().take(150).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_position_ranges() {
        let set = parse_positions("1, 3,5-7").unwrap();
        assert_eq!(set, [1, 3, 5, 6, 7].into_iter().collect());
        assert!(parse_positions("4-2").is_err());
    }

    #[test]
    fn sanitize_replaces_forbidden_chars() {
        assert_eq!(sanitize("AC/DC: Back?"), "AC_DC_ Back_");
        assert_eq!(sanitize("Fim..."), "Fim");
    }
}
