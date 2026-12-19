//! Busca de músicas no YouTube Music pela API interna do site (a mesma que o
//! site usa; sem login). Uma requisição traz título, artistas, álbum e
//! duração — dados que a busca do yt-dlp não traz para o YouTube Music.

use crate::youtube::{Candidate, SearchSource};
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};

const URL: &str = "https://music.youtube.com/youtubei/v1/search?prettyPrint=false";
const CLIENT_VERSION: &str = "1.20251201.01.00";
/// Filtro "Músicas" da busca (só faixas de áudio, sem clipes).
const SONGS_FILTER: &str = "EgWKAQIIAWoKEAkQBRAKEAMQBA==";

/// Procura músicas. `lang` = idioma dos títulos (ex.: "pt").
pub async fn search_songs(client: &reqwest::Client, query: &str, max: usize, lang: &str) -> Result<Vec<Candidate>> {
    let body = json!({
        "context": { "client": { "clientName": "WEB_REMIX", "clientVersion": CLIENT_VERSION, "hl": lang } },
        "query": query,
        "params": SONGS_FILTER,
    });
    let resp = client
        .post(URL)
        .header("Origin", "https://music.youtube.com")
        .header("Referer", "https://music.youtube.com/")
        .header("User-Agent", "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140 Safari/537.36")
        .json(&body)
        .send()
        .await
        .context("sem resposta do YouTube Music")?;
    let status = resp.status();
    if !status.is_success() {
        bail!("o YouTube Music recusou a busca (HTTP {status})");
    }
    let data: Value = resp.json().await.context("resposta ilegível do YouTube Music")?;
    let mut items = Vec::new();
    collect(&data, "musicResponsiveListItemRenderer", &mut items);
    Ok(items.into_iter().filter_map(parse_item).take(max).collect())
}

/// Junta todos os objetos com a chave `key`, em qualquer profundidade.
fn collect<'a>(v: &'a Value, key: &str, out: &mut Vec<&'a Value>) {
    match v {
        Value::Object(map) => {
            for (k, val) in map {
                if k == key {
                    out.push(val);
                }
                collect(val, key, out);
            }
        }
        Value::Array(list) => list.iter().for_each(|x| collect(x, key, out)),
        _ => {}
    }
}

/// Textos de uma coluna da linha de resultado.
fn column_runs(item: &Value, col: usize) -> Vec<String> {
    item.pointer(&format!("/flexColumns/{col}/musicResponsiveListItemFlexColumnRenderer/text/runs"))
        .and_then(Value::as_array)
        .map(|runs| runs.iter().filter_map(|r| r.get("text")?.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

fn first_video_id(v: &Value) -> Option<String> {
    let mut found = Vec::new();
    collect(v, "watchEndpoint", &mut found);
    found.iter().find_map(|w| w.get("videoId")?.as_str().map(str::to_string))
}

/// "5:21" ou "1:02:03" → segundos.
fn parse_duration(s: &str) -> Option<f64> {
    let parts: Vec<&str> = s.trim().split(':').collect();
    if parts.len() < 2 || parts.iter().any(|p| p.is_empty() || !p.chars().all(|c| c.is_ascii_digit())) {
        return None;
    }
    Some(parts.iter().fold(0.0, |acc, p| acc * 60.0 + p.parse::<f64>().unwrap_or(0.0)))
}

/// Uma linha: coluna 0 = título; coluna 1 = "Artista(s) • Álbum • 3:57".
fn parse_item(item: &Value) -> Option<Candidate> {
    let id = first_video_id(item)?;
    let title = column_runs(item, 0).concat();
    if title.is_empty() {
        return None;
    }
    let mut segments: Vec<String> = vec![String::new()];
    for run in column_runs(item, 1) {
        if run.trim() == "•" {
            segments.push(String::new());
        } else {
            segments.last_mut().unwrap().push_str(&run);
        }
    }
    let segments: Vec<String> = segments.into_iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    // Às vezes vem o tipo na frente ("Música • Artista • ...").
    let segments: Vec<String> = match segments.first().map(String::as_str) {
        Some("Música" | "Song" | "Músicas" | "Songs") => segments[1..].to_vec(),
        _ => segments,
    };
    let duration = segments.last().and_then(|s| parse_duration(s));
    let artists = segments.first().cloned().filter(|_| segments.len() >= 2);
    let album = if segments.len() >= 3 { Some(segments[1].clone()) } else { None };
    Some(Candidate {
        id,
        title,
        channel: artists,
        duration,
        album,
        source: SearchSource::YouTubeMusic,
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_durations() {
        assert_eq!(parse_duration("5:21"), Some(321.0));
        assert_eq!(parse_duration("1:02:03"), Some(3723.0));
        assert_eq!(parse_duration("Daft Punk"), None);
    }

    #[test]
    fn parses_result_row() {
        let item = json!({
            "flexColumns": [
                {"musicResponsiveListItemFlexColumnRenderer": {"text": {"runs": [
                    {"text": "One More Time (Radio Edit)", "navigationEndpoint": {"watchEndpoint": {"videoId": "wU26xVT_vBU"}}}
                ]}}},
                {"musicResponsiveListItemFlexColumnRenderer": {"text": {"runs": [
                    {"text": "Super Junior"}, {"text": " e "}, {"text": "Reik"}, {"text": " • "},
                    {"text": "One More Time - Special Mini Album"}, {"text": " • "}, {"text": "3:07"}
                ]}}}
            ]
        });
        let c = parse_item(&item).unwrap();
        assert_eq!(c.id, "wU26xVT_vBU");
        assert_eq!(c.channel.as_deref(), Some("Super Junior e Reik"));
        assert_eq!(c.album.as_deref(), Some("One More Time - Special Mini Album"));
        assert_eq!(c.duration, Some(187.0));
        assert_eq!(c.source, SearchSource::YouTubeMusic);
    }
}
