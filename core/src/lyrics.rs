//! Letras pelo LRCLIB (lrclib.net): serviço gratuito e aberto, sem chave.

use crate::sources::Track;
use serde::Deserialize;

#[derive(Debug, Clone, Default)]
pub struct Lyrics {
    /// Letra simples (vai dentro do arquivo de áudio).
    pub plain: Option<String>,
    /// Letra com tempos "[mm:ss.xx]" (vai num arquivo .lrc ao lado).
    pub synced: Option<String>,
}

impl Lyrics {
    pub fn is_empty(&self) -> bool {
        self.plain.is_none() && self.synced.is_none()
    }

    /// Texto para gravar dentro do arquivo: a simples ou, sem ela, a sincronizada.
    pub fn for_tag(&self) -> Option<&str> {
        self.plain.as_deref().or(self.synced.as_deref())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiLyrics {
    plain_lyrics: Option<String>,
    synced_lyrics: Option<String>,
    #[serde(default)]
    instrumental: bool,
}

fn non_empty(s: Option<String>) -> Option<String> {
    s.map(|x| x.trim().to_string()).filter(|x| !x.is_empty())
}

/// Procura a letra da faixa. `None` se não houver (ou se for instrumental).
pub async fn fetch(client: &reqwest::Client, track: &Track) -> Option<Lyrics> {
    let duration = track.duration.to_string();
    let mut query = vec![
        ("artist_name", track.main_artist()),
        ("track_name", track.title.as_str()),
        ("duration", duration.as_str()),
    ];
    if !track.album.is_empty() {
        query.push(("album_name", track.album.as_str()));
    }
    // A busca exata (/api/get) falha se o álbum não bater; tenta sem ele depois.
    for q in [query.clone(), query[..3].to_vec()] {
        let Ok(resp) = client.get("https://lrclib.net/api/get").query(&q).send().await else { continue };
        if !resp.status().is_success() {
            continue;
        }
        let Ok(api) = resp.json::<ApiLyrics>().await else { continue };
        if api.instrumental {
            return None;
        }
        let l = Lyrics { plain: non_empty(api.plain_lyrics), synced: non_empty(api.synced_lyrics) };
        if !l.is_empty() {
            return Some(l);
        }
    }
    None
}
