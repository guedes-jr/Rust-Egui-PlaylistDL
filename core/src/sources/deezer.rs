//! Deezer: playlists, álbuns e faixas pela API pública (sem login). Também
//! usado para completar álbum e capa de faixas que vêm de outros serviços.

use super::{id_after, Collection, Kind, Source, Track};
use anyhow::{bail, Context, Result};
use serde::Deserialize;

#[derive(Deserialize)]
struct ApiError {
    message: String,
}

#[derive(Deserialize)]
struct ApiName {
    name: String,
}

#[derive(Deserialize, Clone)]
pub(crate) struct ApiAlbumRef {
    title: String,
    cover_xl: Option<String>,
    cover_small: Option<String>,
}

#[derive(Deserialize)]
struct ApiTrack {
    id: u64,
    title: String,
    duration: u32,
    link: Option<String>,
    artist: ApiName,
    album: Option<ApiAlbumRef>,
    error: Option<ApiError>,
}

#[derive(Deserialize)]
struct ApiHeader {
    title: Option<String>,
    picture_medium: Option<String>,
    cover_medium: Option<String>,
    cover_small: Option<String>,
    cover_xl: Option<String>,
    creator: Option<ApiName>,
    artist: Option<ApiName>,
    error: Option<ApiError>,
}

#[derive(Deserialize)]
struct TracksPage {
    data: Option<Vec<ApiTrack>>,
    next: Option<String>,
    error: Option<ApiError>,
}

/// Descobre o tipo e o ID de um link (ou só o número, entendido como playlist).
/// Links curtos (link.deezer.com / deezer.page.link) são seguidos até o destino.
pub async fn resolve(client: &reqwest::Client, input: &str) -> Result<(Kind, u64)> {
    let input = input.trim();
    if let Ok(id) = input.parse::<u64>() {
        return Ok((Kind::Playlist, id));
    }
    if let Some(found) = parse_url(input) {
        return Ok(found);
    }
    if input.starts_with("http") {
        let resp = client
            .get(input)
            .send()
            .await
            .with_context(|| format!("não consegui abrir o link {input}"))?;
        if let Some(found) = parse_url(resp.url().as_str()) {
            return Ok(found);
        }
        // Alguns links curtos devolvem HTML com o link real dentro.
        let body = resp.text().await.unwrap_or_default();
        if let Some(found) = parse_url(&body) {
            return Ok(found);
        }
    }
    bail!("não reconheci um link do Deezer em: {input}")
}

fn parse_url(text: &str) -> Option<(Kind, u64)> {
    // Usa a primeira ocorrência de qualquer um dos tipos.
    [("playlist/", Kind::Playlist), ("album/", Kind::Album), ("track/", Kind::Track)]
        .iter()
        .filter_map(|(key, kind)| {
            let idx = text.find(key)?;
            let id = id_after(&text[idx..], key)?;
            Some((idx, *kind, id.parse().ok()?))
        })
        .min_by_key(|(idx, _, _)| *idx)
        .map(|(_, kind, id)| (kind, id))
}

/// GET na API do Deezer. Se o Deezer recusar por excesso de consultas
/// (erro 4, "Quota limit exceeded": ~50 por 5 s), espera e tenta de novo.
async fn get<T: for<'de> Deserialize<'de>>(client: &reqwest::Client, url: &str) -> Result<T> {
    for attempt in 1..=8u64 {
        let value: serde_json::Value = client
            .get(url)
            .send()
            .await
            .with_context(|| format!("sem resposta do Deezer ({url})"))?
            .json()
            .await
            .context("resposta inválida da API do Deezer")?;
        let quota = value.pointer("/error/code").and_then(|c| c.as_u64()) == Some(4);
        if quota && attempt < 8 {
            tokio::time::sleep(std::time::Duration::from_millis(800 * attempt)).await;
            continue;
        }
        return serde_json::from_value(value).context("resposta inesperada da API do Deezer");
    }
    unreachable!()
}

fn convert(t: ApiTrack, album_fallback: Option<&ApiAlbumRef>) -> Track {
    let album = t.album.as_ref().or(album_fallback);
    Track {
        id: format!("dz:{}", t.id),
        position: 0,
        title: t.title,
        artist: t.artist.name,
        album: album.map(|a| a.title.clone()).unwrap_or_default(),
        duration: t.duration,
        cover_url: album.and_then(|a| a.cover_xl.clone()),
        cover_small: album.and_then(|a| a.cover_small.clone()),
        link: t.link,
        source_url: None,
        group: 0,
    }
}

async fn fetch_tracks(client: &reqwest::Client, first: String, album: Option<&ApiAlbumRef>) -> Result<Vec<Track>> {
    let mut tracks = Vec::new();
    let mut next = Some(first);
    while let Some(url) = next {
        let page: TracksPage = get(client, &url).await?;
        if let Some(err) = page.error {
            bail!("erro ao listar faixas: {}", err.message);
        }
        tracks.extend(page.data.unwrap_or_default().into_iter().map(|t| convert(t, album)));
        next = page.next;
    }
    Ok(tracks)
}

pub async fn fetch_link(client: &reqwest::Client, link: &str) -> Result<Collection> {
    let (kind, id) = resolve(client, link).await?;
    fetch(client, kind, id).await
}

pub async fn fetch(client: &reqwest::Client, kind: Kind, id: u64) -> Result<Collection> {
    Ok(match kind {
        Kind::Playlist => {
            let h: ApiHeader = get(client, &format!("https://api.deezer.com/playlist/{id}")).await?;
            if let Some(err) = h.error {
                bail!("o Deezer recusou a playlist {id}: {} (ela é pública?)", err.message);
            }
            let title = h.title.unwrap_or_else(|| format!("Playlist {id}"));
            let tracks = fetch_tracks(
                client,
                format!("https://api.deezer.com/playlist/{id}/tracks?limit=100&index=0"),
                None,
            )
            .await?;
            Collection {
                source: Some(Source::Deezer),
                kind: Some(kind),
                folder_name: format!("Deezer - {title}"),
                numbered: true,
                title,
                creator: h.creator.map(|c| c.name),
                cover: h.picture_medium,
                tracks,
            }
        }
        Kind::Album => {
            let h: ApiHeader = get(client, &format!("https://api.deezer.com/album/{id}")).await?;
            if let Some(err) = h.error {
                bail!("o Deezer recusou o álbum {id}: {}", err.message);
            }
            let title = h.title.unwrap_or_else(|| format!("Álbum {id}"));
            let artist = h.artist.map(|a| a.name);
            let album_ref = ApiAlbumRef { title: title.clone(), cover_xl: h.cover_xl, cover_small: h.cover_small };
            let tracks = fetch_tracks(
                client,
                format!("https://api.deezer.com/album/{id}/tracks?limit=100&index=0"),
                Some(&album_ref),
            )
            .await?;
            Collection {
                source: Some(Source::Deezer),
                kind: Some(kind),
                numbered: true,
                folder_name: match &artist {
                    Some(a) => format!("{a} - {title}"),
                    None => title.clone(),
                },
                title,
                creator: artist,
                cover: h.cover_medium,
                tracks,
            }
        }
        Kind::Track => {
            let t: ApiTrack = get(client, &format!("https://api.deezer.com/track/{id}")).await?;
            if let Some(err) = &t.error {
                bail!("o Deezer recusou a faixa {id}: {}", err.message);
            }
            Collection::single(Source::Deezer, convert(t, None))
        }
    })
}

#[derive(Deserialize)]
struct SearchResult {
    data: Option<Vec<ApiTrack>>,
}

/// Procura a faixa no Deezer para descobrir álbum e capa. Só aceita um
/// resultado do mesmo artista com duração parecida (até 5 s de diferença).
pub async fn find_match(client: &reqwest::Client, artist: &str, title: &str, duration: u32) -> Option<Track> {
    let q = format!("artist:\"{artist}\" track:\"{title}\"");
    let resp = client
        .get("https://api.deezer.com/search")
        .query(&[("q", q.as_str()), ("limit", "5")])
        .send()
        .await
        .ok()?;
    let result: SearchResult = resp.json().await.ok()?;
    let want = crate::score::normalize(artist);
    result
        .data?
        .into_iter()
        .filter(|t| t.duration.abs_diff(duration) <= 5)
        .find(|t| {
            let got = crate::score::normalize(&t.artist.name);
            got.contains(&want) || want.contains(&got)
        })
        .map(|t| convert(t, None))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_each_link_kind() {
        assert_eq!(parse_url("https://www.deezer.com/br/playlist/1234567?utm=x"), Some((Kind::Playlist, 1234567)));
        assert_eq!(parse_url("https://www.deezer.com/album/302127"), Some((Kind::Album, 302127)));
        assert_eq!(parse_url("https://www.deezer.com/en/track/3135556"), Some((Kind::Track, 3135556)));
        assert_eq!(parse_url("https://www.deezer.com/artist/27"), None);
    }
}
