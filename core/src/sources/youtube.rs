//! YouTube e YouTube Music: vídeos, playlists e álbuns. A lista é lida pelo
//! yt-dlp e cada vídeo é baixado direto (sem busca, o link já diz qual é).

use super::{Collection, Kind, Source, Track};
use crate::youtube::YtDlp;
use anyhow::{bail, Result};
use serde_json::Value;

/// O link aponta para uma lista (playlist/álbum) e não para um vídeo?
fn is_list(link: &str) -> bool {
    link.contains("list=") && (link.contains("/playlist") || !link.contains("v="))
}

fn s(v: &Value, key: &str) -> Option<String> {
    v.get(key)?.as_str().map(|x| x.trim().to_string()).filter(|x| !x.is_empty())
}

/// Tira do título trechos como "(Official Video)", "[Lyric Video]", "(Clipe Oficial)".
fn clean_title(title: &str) -> String {
    const NOISE: &[&str] = &["official", "oficial", "video", "vídeo", "clipe", "lyric", "letra", "audio", "áudio", "visualizer", "hd", "4k", "remaster"];
    let mut t = title.to_string();
    for (open, close) in [('(', ')'), ('[', ']')] {
        let mut from = 0;
        while let Some(a) = t[from..].find(open).map(|i| i + from) {
            let Some(b) = t[a..].find(close).map(|i| i + a) else { break };
            let inner = t[a + 1..b].to_lowercase();
            if NOISE.iter().any(|w| inner.contains(w)) {
                t.replace_range(a..=b, "");
                from = a;
            } else {
                from = b + 1;
            }
        }
    }
    t.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Descobre artista e título a partir do título do vídeo e do canal.
fn artist_and_title(title: &str, channel: &str) -> (String, String) {
    let title = clean_title(title);
    if let Some(artist) = channel.strip_suffix(" - Topic") {
        return (artist.to_string(), title);
    }
    for sep in [" - ", " – ", " — ", " | "] {
        if let Some((a, t)) = title.split_once(sep) {
            return (a.trim().to_string(), t.trim().to_string());
        }
    }
    let channel = channel.trim_end_matches("VEVO").trim_end_matches(" Official").trim();
    (channel.to_string(), title)
}

fn thumb(id: &str, size: &str) -> String {
    format!("https://i.ytimg.com/vi/{id}/{size}.jpg")
}

fn make_track(id: &str, artist: String, title: String, album: String, duration: u32) -> Track {
    let url = format!("https://www.youtube.com/watch?v={id}");
    Track {
        id: format!("yt:{id}"),
        position: 0,
        title,
        artist,
        album,
        duration,
        cover_url: Some(thumb(id, "hqdefault")),
        cover_small: Some(thumb(id, "default")),
        link: Some(url.clone()),
        source_url: Some(url),
        group: 0,
    }
}

fn duration(v: &Value) -> u32 {
    v.get("duration").and_then(Value::as_f64).unwrap_or(0.0) as u32
}

pub async fn fetch_link(client: &reqwest::Client, yt: &YtDlp, link: &str) -> Result<Collection> {
    if !is_list(link) {
        let v = yt.info(link, false).await?;
        let Some(id) = s(&v, "id") else { bail!("o YouTube não devolveu o vídeo") };
        let channel = s(&v, "channel").or_else(|| s(&v, "uploader")).unwrap_or_default();
        // Vídeos de música costumam trazer artista/faixa/álbum prontos.
        let (artist, title) = match (s(&v, "artist").or_else(|| s(&v, "creator")), s(&v, "track")) {
            (Some(a), Some(t)) => (a, t),
            _ => artist_and_title(&s(&v, "title").unwrap_or_default(), &channel),
        };
        let album = s(&v, "album").unwrap_or_default();
        let mut t = make_track(&id, artist, title, album, duration(&v));
        super::enrich(client, std::slice::from_mut(&mut t), true).await;
        return Ok(Collection::single(Source::YouTube, t));
    }

    let v = yt.info(link, true).await?;
    let list_title = s(&v, "title").unwrap_or_else(|| "Playlist do YouTube".into());
    // Álbuns do YouTube Music vêm como playlists com título "Album - Nome".
    let (kind, name) = match list_title.strip_prefix("Album - ") {
        Some(name) => (Kind::Album, name.to_string()),
        None => (Kind::Playlist, list_title),
    };
    let owner = s(&v, "channel").or_else(|| s(&v, "uploader"));
    let album = if kind == Kind::Album { name.clone() } else { String::new() };
    let mut tracks: Vec<Track> = v
        .get("entries")
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(|e| {
                    let id = s(e, "id")?;
                    let title = s(e, "title")?;
                    // Vídeos removidos ou privados aparecem com estes títulos.
                    if title == "[Deleted video]" || title == "[Private video]" {
                        return None;
                    }
                    let channel = s(e, "channel").or_else(|| s(e, "uploader")).unwrap_or_default();
                    let (artist, title) = artist_and_title(&title, &channel);
                    Some(make_track(&id, artist, title, album.clone(), duration(e)))
                })
                .collect()
        })
        .unwrap_or_default();
    let thumb_cover = tracks.first().and_then(|t| t.link.as_deref()).and_then(|l| l.rsplit('=').next()).map(|id| thumb(id, "hqdefault"));
    super::enrich(client, &mut tracks, true).await;
    // Para álbuns, a capa do álbum (vinda do Deezer) é melhor que a miniatura.
    let cover = match kind {
        Kind::Album => tracks.first().and_then(|t| t.cover_url.clone()).or(thumb_cover),
        _ => thumb_cover,
    };

    Ok(Collection {
        source: Some(Source::YouTube),
        kind: Some(kind),
        folder_name: match (kind, owner.as_deref()) {
            (Kind::Album, Some(o)) => format!("{} - {name}", o.trim_end_matches(" - Topic")),
            _ => format!("YouTube - {name}"),
        },
        numbered: true,
        title: name,
        creator: owner.map(|o| o.trim_end_matches(" - Topic").to_string()),
        cover,
        tracks,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_lists_from_videos() {
        assert!(is_list("https://www.youtube.com/playlist?list=PL123"));
        assert!(is_list("https://music.youtube.com/playlist?list=OLAK5uy"));
        assert!(!is_list("https://www.youtube.com/watch?v=abc&list=PL123"));
        assert!(!is_list("https://youtu.be/abc"));
    }

    #[test]
    fn splits_artist_and_title() {
        assert_eq!(
            artist_and_title("Daft Punk - One More Time (Official Video)", "Daft Punk"),
            ("Daft Punk".into(), "One More Time".into())
        );
        assert_eq!(artist_and_title("One More Time", "Daft Punk - Topic"), ("Daft Punk".into(), "One More Time".into()));
        assert_eq!(artist_and_title("Believe [Lyric Video]", "CherVEVO"), ("Cher".into(), "Believe".into()));
    }
}
