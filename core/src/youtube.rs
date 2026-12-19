//! Busca e download pelo yt-dlp (chamado como programa externo).

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

/// Formato do arquivo final.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AudioFormat {
    #[default]
    Mp3,
    M4a,
    Opus,
    Flac,
}

impl AudioFormat {
    pub const ALL: [AudioFormat; 4] = [Self::Mp3, Self::M4a, Self::Opus, Self::Flac];

    pub fn ext(self) -> &'static str {
        match self {
            Self::Mp3 => "mp3",
            Self::M4a => "m4a",
            Self::Opus => "opus",
            Self::Flac => "flac",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Mp3 => "MP3",
            Self::M4a => "M4A (AAC)",
            Self::Opus => "Opus",
            Self::Flac => "FLAC",
        }
    }

    /// Com perda e taxa ajustável (o FLAC não usa kbps).
    pub fn uses_bitrate(self) -> bool {
        self != Self::Flac
    }
}

impl std::str::FromStr for AudioFormat {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        Self::ALL
            .into_iter()
            .find(|f| f.ext() == s.to_lowercase())
            .ok_or_else(|| format!("formato desconhecido: {s} (use mp3, m4a, opus ou flac)"))
    }
}

/// Opções do arquivo final.
#[derive(Debug, Clone, Copy)]
pub struct Output {
    pub format: AudioFormat,
    pub kbps: u32,
    /// Normaliza o volume (filtro loudnorm do ffmpeg).
    pub normalize: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Candidate {
    pub id: String,
    pub title: String,
    pub channel: Option<String>,
    pub uploader: Option<String>,
    pub duration: Option<f64>,
    /// O yt-dlp manda `true` ou `null` (nunca omite), por isso é Option.
    pub channel_is_verified: Option<bool>,
    /// Página do resultado (usada no SoundCloud).
    #[serde(default, rename = "webpage_url")]
    pub page_url: Option<String>,
    /// Álbum, quando a fonte informa (YouTube Music).
    #[serde(skip)]
    pub album: Option<String>,
    #[serde(skip)]
    pub source: SearchSource,
}

/// Onde o candidato foi encontrado.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SearchSource {
    #[default]
    YouTube,
    YouTubeMusic,
    SoundCloud,
}

impl SearchSource {
    pub fn label(self) -> &'static str {
        match self {
            Self::YouTube => "YouTube",
            Self::YouTubeMusic => "YouTube Music",
            Self::SoundCloud => "SoundCloud",
        }
    }
}

impl Candidate {
    pub fn verified(&self) -> bool {
        self.channel_is_verified.unwrap_or(false)
    }

    /// Nome do canal (o yt-dlp pode mandar `channel`, `uploader` ou os dois).
    pub fn channel_name(&self) -> &str {
        self.channel.as_deref().or(self.uploader.as_deref()).unwrap_or("")
    }

    pub fn url(&self) -> String {
        match (self.source, &self.page_url) {
            (SearchSource::SoundCloud, Some(u)) => u.clone(),
            _ => format!("https://www.youtube.com/watch?v={}", self.id),
        }
    }
}

/// Tentativas de download, cada uma com um cliente diferente do YouTube.
/// `None` = padrão do yt-dlp.
const CLIENTS: &[Option<&str>] = &[None, Some("web_embedded"), Some("android_vr"), Some("tv")];

#[derive(Clone)]
pub struct YtDlp {
    pub program: String,
    /// Idioma dos títulos (sem isso o YouTube pode devolver títulos traduzidos).
    pub lang: String,
    /// Usa a sessão do YouTube deste navegador ("chrome", "firefox"...).
    pub cookies_from: Option<String>,
}

impl YtDlp {
    pub fn new(program: &str, lang: &str, cookies_from: Option<&str>) -> Self {
        Self {
            program: program.to_string(),
            lang: lang.to_string(),
            cookies_from: cookies_from.filter(|b| !b.is_empty()).map(str::to_string),
        }
    }
}

impl YtDlp {
    /// Comando do yt-dlp que é encerrado se a tarefa for cancelada.
    fn cmd(&self) -> Command {
        let mut c = Command::new(&self.program);
        c.kill_on_drop(true);
        hide_console(&mut c);
        if let Some(browser) = &self.cookies_from {
            c.args(["--cookies-from-browser", browser]);
        }
        c
    }

    pub async fn check(&self) -> Result<String> {
        let out = self.cmd()
            .arg("--version")
            .output()
            .await
            .with_context(|| {
                format!("programa '{}' não encontrado", self.program)
            })?;
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    /// Metadados de um vídeo ou lista (`yt-dlp -J`). `flat` = só a lista,
    /// sem abrir cada vídeo (rápido para playlists).
    pub async fn info(&self, url: &str, flat: bool) -> Result<serde_json::Value> {
        let mut cmd = self.cmd();
        cmd.args(["-J", "--no-warnings"])
            .args(["--extractor-args", &format!("youtube:lang={}", self.lang)]);
        if flat {
            cmd.arg("--flat-playlist");
        } else {
            cmd.arg("--no-playlist");
        }
        let out = cmd.arg(url).output().await?;
        if !out.status.success() {
            bail!("o YouTube recusou o link: {}", last_line(&out.stderr));
        }
        serde_json::from_slice(&out.stdout).context("resposta ilegível do yt-dlp")
    }

    /// Busca no YouTube.
    pub async fn search(&self, query: &str, max: usize) -> Result<Vec<Candidate>> {
        self.search_with("ytsearch", query, max, SearchSource::YouTube).await
    }

    /// Busca no SoundCloud (pelo yt-dlp, sem conta).
    pub async fn search_soundcloud(&self, query: &str, max: usize) -> Result<Vec<Candidate>> {
        self.search_with("scsearch", query, max, SearchSource::SoundCloud).await
    }

    async fn search_with(&self, prefix: &str, query: &str, max: usize, source: SearchSource) -> Result<Vec<Candidate>> {
        let out = self.cmd()
            .args(["--flat-playlist", "--dump-json", "--no-warnings", "--ignore-errors"])
            .args(["--extractor-args", &format!("youtube:lang={}", self.lang)])
            .arg(format!("{prefix}{max}:{query}"))
            .output()
            .await?;
        if !out.status.success() && out.stdout.is_empty() {
            bail!("busca falhou: {}", last_line(&out.stderr));
        }
        let mut found = Vec::new();
        let mut bad = Vec::new();
        for line in String::from_utf8_lossy(&out.stdout).lines().filter(|l| !l.trim().is_empty()) {
            match serde_json::from_str::<Candidate>(line) {
                Ok(c) => found.push(Candidate { source, ..c }),
                Err(e) => bad.push(e.to_string()),
            }
        }
        // Resultado ilegível nunca é descartado em silêncio.
        if found.is_empty() && !bad.is_empty() {
            bail!("não consegui ler os resultados da busca: {}", bad[0]);
        }
        Ok(found)
    }

    /// Baixa o áudio e converte para o formato pedido. Devolve o caminho do
    /// arquivo criado. `progress` recebe de 0.0 a 1.0 (1.0 = convertendo).
    pub async fn download_audio(
        &self,
        url: &str,
        dest_no_ext: &Path,
        out: Output,
        progress: &(dyn Fn(f32) + Send + Sync),
    ) -> Result<PathBuf> {
        // Baixa e converte com nome temporário e só renomeia no fim: se o app
        // for fechado no meio, não sobra um arquivo final pela metade.
        let tmp_base = with_suffix(dest_no_ext, ".part-dl");
        let template = format!("{}.%(ext)s", tmp_base.display());
        let tmp_audio = audio_path(&tmp_base, out.format);
        let final_audio = audio_path(dest_no_ext, out.format);
        let mut errors: Vec<String> = Vec::new();
        for client in CLIENTS {
            let _ = tokio::fs::remove_file(&tmp_audio).await;
            let mut cmd = self.cmd();
            cmd.args(["--no-playlist", "--no-warnings", "--quiet", "--progress", "--newline"])
                .args(["--progress-template", "download:PCT %(progress._percent_str)s"])
                .args(["-f", "bestaudio/best", "-x"])
                .args(["--audio-format", out.format.ext()])
                .args(["-o", &template])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            if out.format.uses_bitrate() {
                cmd.args(["--audio-quality", &format!("{}K", out.kbps)]);
            }
            if out.normalize {
                cmd.args(["--postprocessor-args", "ExtractAudio:-af loudnorm=I=-14:TP=-1.5:LRA=11"]);
            }
            if let Some(c) = client {
                cmd.args(["--extractor-args", &format!("youtube:player_client={c}")]);
            }
            let mut child = cmd.arg(url).spawn()?;
            let mut stdout = BufReader::new(child.stdout.take().expect("stdout")).lines();
            let mut stderr = BufReader::new(child.stderr.take().expect("stderr")).lines();
            let mut err_lines = Vec::new();
            let (mut out_open, mut err_open) = (true, true);
            while out_open || err_open {
                tokio::select! {
                    line = stdout.next_line(), if out_open => match line {
                        Ok(Some(l)) => report_progress(&l, progress),
                        _ => out_open = false,
                    },
                    line = stderr.next_line(), if err_open => match line {
                        Ok(Some(l)) => {
                            report_progress(&l, progress);
                            if !l.contains("PCT") && !l.trim().is_empty() {
                                err_lines.push(l);
                            }
                        }
                        _ => err_open = false,
                    },
                }
            }
            let status = child.wait().await?;
            if status.success() && tmp_audio.exists() {
                tokio::fs::rename(&tmp_audio, &final_audio).await?;
                return Ok(final_audio);
            }
            let msg = err_lines.last().cloned().unwrap_or_else(|| "sem mensagem".into());
            let msg = msg.trim_start_matches("ERROR: ").to_string();
            progress(0.0);
            if is_rate_limited(&msg) {
                // Insistir com outros clientes só piora o bloqueio.
                let _ = tokio::fs::remove_file(&tmp_audio).await;
                return Err(RateLimited(msg).into());
            }
            errors.push(format!("[{}] {msg}", client.unwrap_or("padrão")));
        }
        let _ = tokio::fs::remove_file(&tmp_audio).await;
        bail!("download falhou em todas as tentativas: {}", errors.join(" | "))
    }
}

/// No macOS, apps abertos pelo Finder recebem um PATH mínimo, sem as pastas
/// do Homebrew. Acrescenta essas pastas para achar ffmpeg, ffplay, yt-dlp e
/// node (o yt-dlp procura o ffmpeg pelo PATH). Chamar no início do `main`.
pub fn extend_path() {
    // No Windows, o instalador põe ffmpeg, ffplay, yt-dlp e deno na pasta
    // do programa: ela entra no PATH para o yt-dlp achar o ffmpeg e o deno.
    #[cfg(windows)]
    if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.to_path_buf())) {
        let mut dirs = vec![dir];
        if let Some(p) = std::env::var_os("PATH") {
            dirs.extend(std::env::split_paths(&p));
        }
        if let Ok(joined) = std::env::join_paths(dirs) {
            std::env::set_var("PATH", joined);
        }
    }
    #[cfg(target_os = "macos")]
    {
        let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
            .map(|p| std::env::split_paths(&p).collect())
            .unwrap_or_default();
        for extra in ["/opt/homebrew/bin", "/usr/local/bin"] {
            let p = PathBuf::from(extra);
            if p.is_dir() && !dirs.contains(&p) {
                dirs.push(p);
            }
        }
        if let Ok(joined) = std::env::join_paths(dirs) {
            std::env::set_var("PATH", joined);
        }
    }
}

/// Nome do executável do yt-dlp neste sistema.
#[cfg(windows)]
const YT_DLP_BIN: &str = "yt-dlp.exe";
#[cfg(not(windows))]
const YT_DLP_BIN: &str = "yt-dlp";

/// No Windows, programas de linha de comando abertos por um app com janela
/// mostram um console preto. Esta opção esconde o console.
pub fn hide_console(cmd: &mut Command) {
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = cmd;
}

/// Onde o app guarda o yt-dlp que ele mesmo instala.
pub fn managed_path() -> Option<PathBuf> {
    dirs::data_dir().map(|d| d.join("playlist-dl").join("bin").join(YT_DLP_BIN))
}

/// Procura o yt-dlp: primeiro o instalado pelo app, depois o PATH e
/// ~/.local/bin (que nem sempre está no PATH de apps abertos pelo menu).
pub fn find_yt_dlp() -> String {
    if let Some(p) = managed_path().filter(|p| p.is_file()) {
        return p.to_string_lossy().into_owned();
    }
    let in_path = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(YT_DLP_BIN).is_file()))
        .unwrap_or(false);
    if in_path {
        return "yt-dlp".into();
    }
    if let Some(home) = dirs::home_dir() {
        let local = home.join(".local/bin/yt-dlp");
        if local.is_file() {
            return local.to_string_lossy().into_owned();
        }
    }
    "yt-dlp".into()
}

/// Baixa a versão oficial mais recente do yt-dlp (página de releases do
/// projeto no GitHub) para `managed_path()`. Devolve o caminho.
pub async fn install_latest() -> Result<PathBuf> {
    #[cfg(target_os = "macos")]
    const URL: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_macos";
    #[cfg(windows)]
    const URL: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp.exe";
    #[cfg(not(any(target_os = "macos", windows)))]
    const URL: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_linux";
    let dest = managed_path().context("não achei a pasta de dados do usuário")?;
    let dir = dest.parent().expect("caminho com pasta");
    tokio::fs::create_dir_all(dir).await?;
    let client = reqwest::Client::builder().user_agent("playlist-dl").build()?;
    let resp = client.get(URL).send().await?.error_for_status()?;
    let bytes = resp.bytes().await?;
    if bytes.len() < 1_000_000 {
        bail!("o arquivo baixado é pequeno demais ({} bytes)", bytes.len());
    }
    let tmp = dest.with_extension("download");
    tokio::fs::write(&tmp, &bytes).await?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tokio::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).await?;
    }
    tokio::fs::rename(&tmp, &dest).await?;
    Ok(dest)
}

/// Acrescenta a extensão ao nome. Não usa `with_extension`, que cortaria
/// nomes com ponto ("Mr. President - Coco Jamboo" virava "Mr.mp3").
pub fn audio_path(base: &Path, format: AudioFormat) -> PathBuf {
    with_suffix(base, &format!(".{}", format.ext()))
}

pub fn with_suffix(base: &Path, suffix: &str) -> PathBuf {
    let mut s = base.as_os_str().to_os_string();
    s.push(suffix);
    PathBuf::from(s)
}

/// O YouTube está limitando este IP (muitos downloads seguidos).
#[derive(Debug)]
pub struct RateLimited(pub String);

impl std::fmt::Display for RateLimited {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "o YouTube pediu uma pausa ({})", self.0)
    }
}

impl std::error::Error for RateLimited {}

/// A mensagem do yt-dlp indica bloqueio temporário por excesso de pedidos?
pub fn is_rate_limited(msg: &str) -> bool {
    let m = msg.to_lowercase();
    [
        "page needs to be reloaded",
        "not a bot",
        "sign in to confirm",
        "http error 429",
        "too many requests",
        "rate-limit",
        "rate limit",
        "try again later",
    ]
    .iter()
    .any(|p| m.contains(p))
}

/// Lê linhas "PCT  42.3%" e repassa como 0.423.
fn report_progress(line: &str, progress: &(dyn Fn(f32) + Send + Sync)) {
    if let Some(rest) = line.split("PCT").nth(1) {
        if let Ok(p) = rest.trim().trim_end_matches('%').trim().parse::<f32>() {
            progress((p / 100.0).clamp(0.0, 1.0));
        }
    }
}

fn last_line(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("sem mensagem")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_search_line_with_channel_and_uploader() {
        let line = r#"{"id":"M4uG1MmZVl0","title":"Tempo Perdido","duration":303,"channel":"Legião Urbana","uploader":"Legião Urbana","channel_is_verified":true}"#;
        let c: Candidate = serde_json::from_str(line).unwrap();
        assert_eq!(c.channel_name(), "Legião Urbana");
        assert!(c.verified());
    }

    #[test]
    fn detects_rate_limit_messages() {
        assert!(is_rate_limited("ERROR: [youtube] abc: The page needs to be reloaded."));
        assert!(is_rate_limited("Sign in to confirm you’re not a bot"));
        assert!(is_rate_limited("HTTP Error 429: Too Many Requests"));
        assert!(!is_rate_limited("Requested format is not available"));
    }

    #[test]
    fn mp3_path_keeps_dots_in_name() {
        let p = audio_path(Path::new("musicas/23 - Mr. President - Coco Jamboo"), AudioFormat::Mp3);
        assert_eq!(p, PathBuf::from("musicas/23 - Mr. President - Coco Jamboo.mp3"));
    }

    #[test]
    fn parses_null_verified_flag() {
        let line = r#"{"id":"c-uDDzsgeKA","title":"Eruption - One Way Ticket","duration":211,"channel":"MASTER RJ","uploader":"MASTER RJ","channel_is_verified":null}"#;
        let c: Candidate = serde_json::from_str(line).unwrap();
        assert!(!c.verified());
    }
}
