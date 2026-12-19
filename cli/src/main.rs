use anyhow::{bail, Context, Result};
use clap::Parser;
use playlist_core::{parse_positions, run, AudioFormat, Event, Override, RunOptions, Settings, Track, TrackStatus};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

/// Baixa playlists, álbuns e faixas do Deezer, Spotify e YouTube como áudio.
/// O serviço é reconhecido pelo próprio link.
#[derive(Parser, Debug)]
#[command(version, about)]
struct Args {
    /// Links (Deezer, Spotify ou YouTube): playlist, álbum ou faixa. Pode passar vários.
    links: Vec<String>,

    /// Arquivo com um link por linha (linhas com # são ignoradas). Use "-" para ler da entrada.
    #[arg(short = 'f', long, value_name = "ARQUIVO")]
    file: Option<PathBuf>,

    /// Pasta onde as playlists serão salvas [padrão: ~/Música/Playlists]
    #[arg(short, long)]
    output: Option<PathBuf>,

    /// Formato: mp3, m4a, opus ou flac
    #[arg(long, default_value = "mp3")]
    format: AudioFormat,

    /// Qualidade em kbps (ignorada no FLAC)
    #[arg(short, long, default_value_t = 320)]
    quality: u32,

    /// Não procura letras
    #[arg(long)]
    no_lyrics: bool,

    /// Deixa todas as faixas com volume parecido
    #[arg(long)]
    normalize: bool,

    /// Salva só os arquivos de áudio (sem .lrc, .m3u8, busca.log e falhas.txt)
    #[arg(long)]
    only_audio: bool,

    /// Não salva o arquivo .lrc (a letra continua dentro do áudio)
    #[arg(long)]
    no_lrc: bool,

    /// Não cria a playlist .m3u8
    #[arg(long)]
    no_m3u: bool,

    /// Não grava busca.log e falhas.txt
    #[arg(long)]
    no_logs: bool,

    /// Segundos de pausa depois de cada download (evita o bloqueio do YouTube)
    #[arg(long, default_value_t = 3)]
    pause: u32,

    /// Quantas faixas baixar ao mesmo tempo
    #[arg(short, long, default_value_t = 3)]
    jobs: usize,

    /// Só mostra qual vídeo seria escolhido para cada faixa, sem baixar
    #[arg(long)]
    dry_run: bool,

    /// Só lista as faixas, sem buscar nem baixar
    #[arg(long)]
    list: bool,

    /// Processa só estas faixas (posição em cada lista), ex.: 1,3,5-7
    #[arg(long, value_name = "FAIXAS")]
    only: Option<String>,

    /// Mostra todos os vídeos candidatos de cada faixa, com nota
    #[arg(long)]
    alternatives: bool,

    /// Usa este vídeo para a faixa N (substitui o arquivo), ex.: --use 3=https://youtu.be/xxx
    #[arg(long = "use", value_name = "N=LINK")]
    use_video: Vec<String>,

    /// Processa só as N primeiras faixas
    #[arg(long)]
    limit: Option<usize>,

    /// Não procura no YouTube Music (só no YouTube)
    #[arg(long)]
    no_ytmusic: bool,

    /// Usa a sessão do YouTube deste navegador (chrome, firefox, chromium, brave, edge…)
    /// para evitar o bloqueio "confirm you're not a bot"
    #[arg(long, value_name = "NAVEGADOR")]
    cookies_from_browser: Option<String>,

    /// Não usa o SoundCloud como último recurso
    #[arg(long)]
    no_soundcloud: bool,

    /// Quantos resultados do YouTube avaliar por faixa
    #[arg(long, default_value_t = 8)]
    candidates: usize,

    /// Nota mínima para aceitar um vídeo
    #[arg(long, default_value_t = 40.0)]
    min_score: f64,

    /// Idioma dos títulos do YouTube (evita títulos traduzidos automaticamente)
    #[arg(long, default_value = "pt")]
    lang: String,

    /// Caminho do programa yt-dlp [padrão: procura automaticamente]
    #[arg(long)]
    yt_dlp: Option<String>,
}

/// Faixas e grupos carregados, para montar as linhas de saída.
#[derive(Default)]
struct View {
    groups: Vec<String>,
    tracks: Vec<Track>,
}

impl View {
    fn label(&self, index: usize) -> String {
        let t = &self.tracks[index];
        let total = self.tracks.iter().filter(|x| x.group == t.group).count();
        let w = total.to_string().len().max(2);
        let group = if self.groups.len() > 1 {
            format!("{} › ", self.groups.get(t.group).map(String::as_str).unwrap_or(""))
        } else {
            String::new()
        };
        format!("{group}[{:>w$}/{total}] {} - {}", t.position, t.artist, t.title)
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    playlist_core::youtube::extend_path();
    let args = Args::parse();
    let mut input = args.links.join("\n");
    if let Some(file) = &args.file {
        let text = if file.as_os_str() == "-" {
            std::io::read_to_string(std::io::stdin())?
        } else {
            std::fs::read_to_string(file).with_context(|| format!("não consegui ler {}", file.display()))?
        };
        input.push('\n');
        input.push_str(&text);
    }
    if playlist_core::sources::parse_list(&input).is_empty() {
        bail!("passe pelo menos um link (ou --file com uma lista de links)");
    }

    let defaults = Settings::default();
    let settings = Settings {
        output: args.output.unwrap_or(defaults.output),
        format: args.format,
        quality: args.quality,
        lyrics: !args.no_lyrics,
        normalize: args.normalize,
        save_lrc: !(args.only_audio || args.no_lrc),
        save_m3u: !(args.only_audio || args.no_m3u),
        save_logs: !(args.only_audio || args.no_logs),
        pause_between: args.pause,
        use_ytmusic: !args.no_ytmusic,
        use_soundcloud: !args.no_soundcloud,
        cookies_browser: args.cookies_from_browser.clone().unwrap_or_default(),
        jobs: args.jobs,
        candidates: args.candidates,
        min_score: args.min_score,
        lang: args.lang,
        yt_dlp: args.yt_dlp.unwrap_or(defaults.yt_dlp),
    };
    let mut overrides = HashMap::new();
    for spec in &args.use_video {
        let Some((pos, url)) = spec.split_once('=') else {
            bail!("use --use N=LINK (ex.: --use 3=https://youtu.be/xxx)");
        };
        let pos: usize = pos.trim().parse().with_context(|| format!("posição inválida em --use {spec}"))?;
        let ov = Override { url: url.trim().to_string(), title: url.trim().to_string(), score: None };
        overrides.insert(format!("#{pos}"), ov);
    }
    let alternatives = args.alternatives;
    let opts = RunOptions {
        overrides,
        dry_run: args.dry_run,
        load_only: args.list,
        limit: args.limit,
        only_positions: args.only.as_deref().map(parse_positions).transpose()?,
        ..Default::default()
    };
    let (list_only, dry_run) = (args.list, args.dry_run);
    let save_logs = settings.save_logs;

    let cancel = CancellationToken::new();
    {
        let cancel = cancel.clone();
        tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                eprintln!("\nCancelando...");
                cancel.cancel();
            }
        });
    }

    let view = Arc::new(Mutex::new(View::default()));
    let sink = {
        let view = view.clone();
        Arc::new(move |event: Event| match event {
            Event::Info(msg) => println!("{msg}"),
            Event::Warning(msg) => eprintln!("⚠ {msg}"),
            Event::Loading { done, total } if total > 1 => {
                use std::io::Write;
                eprint!("\rLendo links: {done} de {total}");
                if done == total {
                    eprintln!();
                }
                let _ = std::io::stderr().flush();
            }
            Event::Loading { .. } => {}
            Event::Cooldown { seconds, attempt } => {
                let wait = if seconds >= 60 { format!("{} min", seconds / 60) } else { format!("{seconds} s") };
                eprintln!("⏸ O YouTube pediu uma pausa (muitos downloads seguidos). Esperando {wait} e continuando… (pausa nº {attempt})")
            }
            Event::DiskLow { free_mb: Some(mb) } => {
                eprintln!("⏸ Disco quase cheio ({mb} MB livres). Downloads pausados até liberar pelo menos 1 GB.")
            }
            Event::DiskLow { free_mb: None } => eprintln!("▶ Espaço liberado, continuando."),
            Event::Candidates { index, list } if alternatives => {
                let label = view.lock().unwrap().label(index);
                let mut out = format!("{label}  — candidatos:");
                for c in &list {
                    let dur = c.duration.map(|d| format!("{}:{:02}", d as u32 / 60, d as u32 % 60)).unwrap_or_default();
                    out.push_str(&format!("\n      {:>6.1}  {} [{}] {dur}  ({})  {}", c.score, c.title, c.channel, c.source, c.url));
                }
                println!("{out}");
            }
            Event::Candidates { .. } => {}
            Event::Loaded { kind, title, groups, tracks, .. } => {
                let kind = kind.unwrap_or_else(|| "Seleção".into());
                let n = tracks.len();
                println!("{kind}: {title} ({n} {})", if n == 1 { "faixa" } else { "faixas" });
                if groups.len() > 1 {
                    for (i, g) in groups.iter().enumerate() {
                        let n = tracks.iter().filter(|t| t.group == i).count();
                        println!("  • {g} ({n} faixas)");
                    }
                }
                println!();
                let mut v = view.lock().unwrap();
                *v = View { groups, tracks };
                if list_only {
                    for i in 0..v.tracks.len() {
                        let t = &v.tracks[i];
                        let (m, s) = (t.duration / 60, t.duration % 60);
                        println!("{}  [{}]  {m}:{s:02}", v.label(i), t.album);
                    }
                }
            }
            Event::Track { index, status } => {
                let label = view.lock().unwrap().label(index);
                match status {
                    TrackStatus::Done => println!("{label}  ✓"),
                    TrackStatus::Skipped => println!("{label}  (já existe)"),
                    TrackStatus::Copied { from } => println!("{label}  ✓ (copiada de \"{from}\")"),
                    TrackStatus::Tagged => println!("{label}  (já existia, tags gravadas)"),
                    TrackStatus::Failed(e) => println!("{label}  ✗ {e}"),
                    TrackStatus::Found { title, url, score } => {
                        let nota = score.map(|n| format!("nota {n:.1}")).unwrap_or_else(|| "link direto".into());
                        println!("{label}  ✓\n      → {title} — {nota} {url}")
                    }
                    _ => {} // etapas intermediárias não aparecem na CLI
                }
            }
            Event::Finished(_) if list_only => {}
            Event::Finished(s) => {
                let verb = if dry_run { "Encontradas" } else { "Baixadas" };
                println!(
                    "\n{}{verb} {}, já existiam {}, falharam {}. Pasta: {}",
                    if s.cancelled { "CANCELADO. " } else { "" },
                    s.done,
                    s.skipped,
                    s.failed,
                    s.folder.display()
                );
                if s.copied > 0 {
                    println!("{} faixas repetidas entre listas foram copiadas em vez de baixadas.", s.copied);
                }
                if s.failed > 0 && save_logs {
                    println!("Lista das falhas em falhas.txt de cada pasta; detalhes em busca.log");
                }
            }
        })
    };

    run(&settings, &input, opts, sink, cancel).await?;
    Ok(())
}
