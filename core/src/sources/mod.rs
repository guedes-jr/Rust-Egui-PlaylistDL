//! De onde vêm as faixas: Deezer, Spotify ou YouTube. O serviço é
//! identificado pelo próprio link.

pub mod deezer;
pub mod spotify;
pub mod youtube;

use crate::youtube::YtDlp;
use anyhow::{bail, Result};
use std::sync::Arc;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

#[derive(Debug, Clone, PartialEq)]
pub struct Track {
    /// Identificador único entre recarregamentos, com prefixo do serviço
    /// ("dz:123", "sp:abc", "yt:xyz").
    pub id: String,
    /// Número da faixa na lista (começa em 1).
    pub position: usize,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration: u32,
    /// Capa grande (vai para a tag do MP3).
    pub cover_url: Option<String>,
    /// Capa pequena (para a lista na tela).
    pub cover_small: Option<String>,
    /// Página da faixa no serviço de origem.
    pub link: Option<String>,
    /// Vídeo a baixar direto, sem busca (links do YouTube).
    pub source_url: Option<String>,
    /// Índice do grupo (playlist/álbum) a que a faixa pertence no lote.
    pub group: usize,
}

impl Track {
    /// Identifica a linha no lote: a mesma música pode estar em várias listas.
    pub fn key(&self) -> String {
        format!("{}/{}", self.group, self.id)
    }

    /// Primeiro artista ("A, B feat. C" → "A"): usado na busca, na nota e no
    /// nome do arquivo. A lista completa fica na tag do MP3.
    pub fn main_artist(&self) -> &str {
        let a = self.artist.as_str();
        // " & " fica de fora: costuma ser o nome de uma dupla.
        [", ", " feat. ", " ft. ", " featuring "]
            .iter()
            .filter_map(|sep| a.find(sep))
            .min()
            .map(|i| a[..i].trim())
            .filter(|s| !s.is_empty())
            .unwrap_or(a)
    }
}

/// Serviço de origem.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Deezer,
    Spotify,
    YouTube,
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Source::Deezer => "Deezer",
            Source::Spotify => "Spotify",
            Source::YouTube => "YouTube",
        }
    }
}

/// O que o link aponta.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Playlist,
    Album,
    Track,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Playlist => "Playlist",
            Kind::Album => "Álbum",
            Kind::Track => "Faixa",
        }
    }
}

/// Uma lista de faixas: playlist, álbum, faixa ou vários links juntos.
#[derive(Debug, Clone)]
pub struct Collection {
    pub source: Option<Source>,
    pub kind: Option<Kind>,
    pub title: String,
    pub creator: Option<String>,
    pub cover: Option<String>,
    /// Nome da pasta onde as faixas serão salvas.
    pub folder_name: String,
    /// Arquivos com número na frente ("01 - ...")? Não para faixas avulsas.
    pub numbered: bool,
    pub tracks: Vec<Track>,
}

impl Collection {
    /// Ex.: "Playlist do Spotify", "Álbum do Deezer", "Vídeo do YouTube".
    pub fn description(&self) -> String {
        match (self.kind, self.source) {
            (Some(Kind::Track), Some(Source::YouTube)) => "Vídeo do YouTube".into(),
            (Some(k), Some(s)) => format!("{} do {}", k.label(), s.label()),
            _ => "Seleção".into(),
        }
    }

    /// Coleção de uma única faixa avulsa.
    pub fn single(source: Source, track: Track) -> Self {
        Collection {
            source: Some(source),
            kind: Some(Kind::Track),
            title: format!("{} - {}", track.artist, track.title),
            creator: Some(track.artist.clone()),
            cover: track.cover_url.clone(),
            folder_name: "Faixas avulsas".into(),
            numbered: false,
            tracks: vec![track],
        }
    }
}

/// Identifica o serviço de um link pelo endereço.
pub fn detect(link: &str) -> Option<Source> {
    let l = link.to_lowercase();
    if l.contains("deezer.com") || l.contains("deezer.page.link") || l.chars().all(|c| c.is_ascii_digit()) {
        Some(Source::Deezer)
    } else if l.contains("spotify.com") || l.contains("spotify.link") || l.starts_with("spotify:") {
        Some(Source::Spotify)
    } else if l.contains("youtube.com") || l.contains("youtu.be") {
        Some(Source::YouTube)
    } else {
        None
    }
}

/// Separa o texto colado em links (aceita vários, um por linha ou separados por espaço).
pub fn split_inputs(input: &str) -> Vec<String> {
    input
        .split(|c: char| c.is_whitespace() || c == ',' || c == ';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Carrega um único link, do serviço que ele indicar.
pub async fn fetch_one(client: &reqwest::Client, yt: &YtDlp, link: &str) -> Result<Collection> {
    match detect(link) {
        Some(Source::Deezer) => deezer::fetch_link(client, link).await,
        Some(Source::Spotify) => spotify::fetch_link(client, link).await,
        Some(Source::YouTube) => youtube::fetch_link(client, yt, link).await,
        None => bail!("link não reconhecido (use Deezer, Spotify ou YouTube): {link}"),
    }
}

/// Destino de uma parte do lote: uma playlist/álbum, ou as faixas avulsas.
#[derive(Debug, Clone)]
pub struct Group {
    pub title: String,
    /// Ex.: "Playlist do Spotify".
    pub description: String,
    pub creator: Option<String>,
    pub cover: Option<String>,
    pub folder_name: String,
    pub numbered: bool,
}

impl From<&Collection> for Group {
    fn from(c: &Collection) -> Self {
        Group {
            title: c.title.clone(),
            description: c.description(),
            creator: c.creator.clone(),
            cover: c.cover.clone(),
            folder_name: c.folder_name.clone(),
            numbered: c.numbered,
        }
    }
}

/// Tudo o que foi colado: um ou mais grupos e as faixas de todos eles.
#[derive(Debug, Clone)]
pub struct Batch {
    pub groups: Vec<Group>,
    /// Faixas de todos os grupos, em ordem; `Track::group` diz de qual.
    pub tracks: Vec<Track>,
    /// Links que não puderam ser lidos (os outros seguem).
    pub warnings: Vec<String>,
}

impl Batch {
    pub fn title(&self) -> String {
        match self.groups.as_slice() {
            [g] => g.title.clone(),
            gs => format!("{} listas", gs.len()),
        }
    }

    pub fn description(&self) -> String {
        match self.groups.as_slice() {
            [g] => g.description.clone(),
            _ => "Fila".into(),
        }
    }

    pub fn creator(&self) -> Option<String> {
        match self.groups.as_slice() {
            [g] => g.creator.clone(),
            _ => None,
        }
    }

    pub fn cover(&self) -> Option<String> {
        self.groups.iter().find_map(|g| g.cover.clone())
    }
}

/// Parece um link (ou ID) que sabemos abrir? Palavras soltas como "OK" ou
/// "Baixando" ao lado do link não são.
fn looks_like_link(token: &str) -> bool {
    let t = token.to_lowercase();
    t.starts_with("http://")
        || t.starts_with("https://")
        || t.starts_with("www.")
        || t.starts_with("spotify:")
        || ["deezer.com", "deezer.page.link", "spotify.com", "spotify.link", "youtube.com", "youtu.be"]
            .iter()
            .any(|d| t.contains(d))
}

/// Separa o texto em links: um por linha (ou separados por espaço/vírgula).
/// Linhas começando com "#" são comentários; anotações ao lado do link
/// ("OK", "Baixando"...) são ignoradas; links repetidos entram uma vez só.
/// Um número sozinho na linha é entendido como ID de playlist do Deezer.
pub fn parse_list(text: &str) -> Vec<String> {
    let mut links: Vec<String> = Vec::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let tokens = split_inputs(line);
        let only_number = tokens.len() == 1 && tokens[0].chars().all(|c| c.is_ascii_digit());
        for t in tokens {
            if (looks_like_link(&t) || only_number) && !links.contains(&t) {
                links.push(t);
            }
        }
    }
    links
}

/// Carrega um ou vários links. Cada playlist/álbum vira um grupo com sua
/// própria pasta; links de faixas avulsas vão juntos para "Faixas avulsas".
/// Um link com problema não impede os outros.
pub async fn fetch_all(
    client: &reqwest::Client,
    yt: &YtDlp,
    input: &str,
    on_progress: &(dyn Fn(usize, usize) + Send + Sync),
) -> Result<Batch> {
    let links = parse_list(input);
    if links.is_empty() {
        bail!("cole pelo menos um link do Deezer, Spotify ou YouTube");
    }
    // Lê até 6 links ao mesmo tempo; o resultado mantém a ordem da lista.
    let total = links.len();
    on_progress(0, total);
    let permits = Arc::new(Semaphore::new(6));
    let mut set = JoinSet::new();
    for (i, link) in links.iter().enumerate() {
        let (client, yt, link, permits) = (client.clone(), yt.clone(), link.clone(), permits.clone());
        set.spawn(async move {
            let _p = permits.acquire_owned().await.ok();
            (i, fetch_one(&client, &yt, &link).await)
        });
    }
    let mut results: Vec<Option<Result<Collection>>> = (0..total).map(|_| None).collect();
    let mut done = 0;
    while let Some(res) = set.join_next().await {
        if let Ok((i, r)) = res {
            results[i] = Some(r);
        }
        done += 1;
        on_progress(done, total);
    }

    let mut parts = Vec::new();
    let mut warnings = Vec::new();
    for (link, r) in links.iter().zip(results) {
        match r {
            Some(Ok(c)) if c.tracks.is_empty() => warnings.push(format!("{link}: nenhuma faixa")),
            Some(Ok(c)) => parts.push(c),
            Some(Err(e)) if total == 1 => return Err(e),
            Some(Err(e)) => warnings.push(format!("{link}: {e:#}")),
            None => warnings.push(format!("{link}: a leitura foi interrompida")),
        }
    }
    if parts.is_empty() {
        bail!("nenhum link pôde ser lido:\n{}", warnings.join("\n"));
    }

    let mut groups: Vec<Group> = Vec::new();
    let mut tracks: Vec<Track> = Vec::new();
    let mut loose: Option<usize> = None; // grupo das faixas avulsas
    let several = parts.len() > 1;
    for part in &parts {
        let g = if part.kind == Some(Kind::Track) && several {
            *loose.get_or_insert_with(|| {
                groups.push(Group {
                    title: "Faixas avulsas".into(),
                    description: "Faixas avulsas".into(),
                    creator: None,
                    cover: part.cover.clone(),
                    folder_name: "Faixas avulsas".into(),
                    numbered: false,
                });
                groups.len() - 1
            })
        } else {
            groups.push(Group::from(part));
            groups.len() - 1
        };
        for t in &part.tracks {
            // Sem repetir a mesma faixa dentro do mesmo grupo.
            if !tracks.iter().any(|x| x.group == g && x.id == t.id) {
                tracks.push(Track { group: g, ..t.clone() });
            }
        }
    }
    // Duas listas com o mesmo nome de pasta (ex.: o mesmo álbum no Spotify e
    // no Deezer) não podem gravar no mesmo lugar.
    for i in 1..groups.len() {
        let base = groups[i].folder_name.clone();
        let mut n = 2;
        while groups[..i].iter().any(|g| g.folder_name == groups[i].folder_name) {
            groups[i].folder_name = format!("{base} ({n})");
            n += 1;
        }
    }
    // Numeração por grupo, na ordem em que as faixas aparecem.
    for g in 0..groups.len() {
        for (i, t) in tracks.iter_mut().filter(|t| t.group == g).enumerate() {
            t.position = i + 1;
        }
    }
    Ok(Batch { groups, tracks, warnings })
}

/// Completa álbum e capa pela busca do Deezer (até 4 consultas ao mesmo
/// tempo). `replace_cover`: troca a capa existente (ex.: miniatura do vídeo).
pub(crate) async fn enrich(client: &reqwest::Client, tracks: &mut [Track], replace_cover: bool) {
    let permits = Arc::new(Semaphore::new(4));
    let mut set = JoinSet::new();
    for (i, t) in tracks.iter().enumerate() {
        let (client, permits) = (client.clone(), permits.clone());
        let (artist, title, duration) = (t.main_artist().to_string(), t.title.clone(), t.duration);
        set.spawn(async move {
            let _p = permits.acquire_owned().await.ok()?;
            deezer::find_match(&client, &artist, &title, duration).await.map(|m| (i, m))
        });
    }
    while let Some(res) = set.join_next().await {
        if let Ok(Some((i, m))) = res {
            let t = &mut tracks[i];
            if t.album.is_empty() {
                t.album = m.album;
            }
            if replace_cover || t.cover_url.is_none() {
                t.cover_url = m.cover_url.or(t.cover_url.take());
                t.cover_small = m.cover_small.or(t.cover_small.take());
            }
        }
    }
}

/// Pega o trecho de dígitos/letras logo depois de `key` (ex.: o ID após "playlist/").
pub(crate) fn id_after(text: &str, key: &str) -> Option<String> {
    let idx = text.find(key)?;
    let id: String = text[idx + key.len()..]
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    (!id.is_empty()).then_some(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_service_from_link() {
        assert_eq!(detect("https://link.deezer.com/s/abc"), Some(Source::Deezer));
        assert_eq!(detect("https://open.spotify.com/intl-pt/playlist/37i9"), Some(Source::Spotify));
        assert_eq!(detect("spotify:album:2noRn2"), Some(Source::Spotify));
        assert_eq!(detect("https://music.youtube.com/playlist?list=OLAK5"), Some(Source::YouTube));
        assert_eq!(detect("https://youtu.be/dQw4w9WgXcQ"), Some(Source::YouTube));
        assert_eq!(detect("https://soundcloud.com/x"), None);
    }

    #[test]
    fn main_artist_keeps_duos() {
        let mut t = Track {
            id: "x".into(),
            position: 1,
            title: "t".into(),
            artist: "Justice, Tame Impala, SZA".into(),
            album: String::new(),
            duration: 0,
            cover_url: None,
            cover_small: None,
            link: None,
            source_url: None,
            group: 0,
        };
        assert_eq!(t.main_artist(), "Justice");
        t.artist = "Henrique & Juliano".into();
        assert_eq!(t.main_artist(), "Henrique & Juliano");
        t.artist = "Anitta feat. Pedro Sampaio".into();
        assert_eq!(t.main_artist(), "Anitta");
    }

    #[test]
    fn ignores_notes_and_duplicates() {
        let v = parse_list(
            "https://link.deezer.com/s/a OK\nhttps://link.deezer.com/s/b Baixando\n\nhttps://link.deezer.com/s/a ok\n123456\n",
        );
        assert_eq!(v, vec!["https://link.deezer.com/s/a", "https://link.deezer.com/s/b", "123456"]);
    }

    #[test]
    fn parses_link_list_with_comments() {
        let v = parse_list("# minhas playlists\nhttps://a/playlist/1\n\n  https://b/album/2  \n# fim");
        assert_eq!(v, vec!["https://a/playlist/1", "https://b/album/2"]);
    }

    #[test]
    fn splits_multiple_links() {
        let v = split_inputs("https://a/track/1\n https://a/track/2, https://a/album/3");
        assert_eq!(v.len(), 3);
    }
}
