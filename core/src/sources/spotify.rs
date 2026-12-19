//! Spotify: lê a página pública de "embed" (a mesma usada para incorporar
//! playlists em sites), que não exige login nem chave de API. Ela traz título,
//! artistas e duração; álbum e capa de cada faixa são completados pela busca
//! do Deezer quando a página não os fornece.

use super::{id_after, Collection, Kind, Source, Track};
use anyhow::{bail, Context, Result};
use serde_json::Value;

const BROWSER_UA: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140 Safari/537.36";

fn parse(text: &str) -> Option<(Kind, String)> {
    for (key, kind) in [("playlist", Kind::Playlist), ("album", Kind::Album), ("track", Kind::Track)] {
        if let Some(id) = id_after(text, &format!("{key}/")).or_else(|| id_after(text, &format!("spotify:{key}:"))) {
            return Some((kind, id));
        }
    }
    None
}

async fn resolve(client: &reqwest::Client, link: &str) -> Result<(Kind, String)> {
    if let Some(found) = parse(link) {
        return Ok(found);
    }
    // Links curtos (spotify.link/...) redirecionam para open.spotify.com.
    let resp = client
        .get(link)
        .header("User-Agent", BROWSER_UA)
        .send()
        .await
        .with_context(|| format!("não consegui abrir o link {link}"))?;
    if let Some(found) = parse(resp.url().as_str()) {
        return Ok(found);
    }
    let body = resp.text().await.unwrap_or_default();
    if let Some(i) = body.find("open.spotify.com/") {
        if let Some(found) = parse(&body[i..]) {
            return Ok(found);
        }
    }
    bail!("não reconheci um link do Spotify em: {link}")
}

/// Baixa a página de embed e devolve o objeto "entity" com os dados.
async fn entity(client: &reqwest::Client, kind: Kind, id: &str) -> Result<Value> {
    let path = match kind {
        Kind::Playlist => "playlist",
        Kind::Album => "album",
        Kind::Track => "track",
    };
    let html = client
        .get(format!("https://open.spotify.com/embed/{path}/{id}"))
        .header("User-Agent", BROWSER_UA)
        .send()
        .await
        .context("sem resposta do Spotify")?
        .error_for_status()
        .context("o Spotify recusou o link (a playlist é pública?)")?
        .text()
        .await?;
    let start_tag = r#"<script id="__NEXT_DATA__" type="application/json">"#;
    let start = html.find(start_tag).context("página do Spotify em formato inesperado")? + start_tag.len();
    let end = html[start..].find("</script>").context("página do Spotify incompleta")? + start;
    let data: Value = serde_json::from_str(&html[start..end]).context("dados do Spotify ilegíveis")?;
    let e = data.pointer("/props/pageProps/state/data/entity").cloned().unwrap_or(Value::Null);
    if e.is_null() {
        bail!("o Spotify não devolveu dados para este link (ele é público?)");
    }
    Ok(e)
}

fn text(v: &Value, key: &str) -> Option<String> {
    v.get(key)?.as_str().map(|s| s.replace('\u{a0}', " ").trim().to_string()).filter(|s| !s.is_empty())
}

/// Imagem mais próxima do tamanho pedido em "visualIdentity.image".
fn image(e: &Value, want: u64) -> Option<String> {
    let imgs = e.pointer("/visualIdentity/image")?.as_array()?;
    imgs.iter()
        .min_by_key(|i| i.get("maxWidth").and_then(Value::as_u64).unwrap_or(0).abs_diff(want))
        .and_then(|i| text(i, "url"))
}

fn track_id(uri: &str) -> String {
    uri.rsplit(':').next().unwrap_or(uri).to_string()
}

fn make_track(id: String, title: String, artist: String, duration_ms: u64) -> Track {
    Track {
        link: Some(format!("https://open.spotify.com/track/{id}")),
        id: format!("sp:{id}"),
        position: 0,
        title,
        artist,
        album: String::new(),
        duration: (duration_ms / 1000) as u32,
        cover_url: None,
        cover_small: None,
        source_url: None,
        group: 0,
    }
}

pub async fn fetch_link(client: &reqwest::Client, link: &str) -> Result<Collection> {
    let (kind, id) = resolve(client, link).await?;
    let e = entity(client, kind, &id).await?;
    let name = text(&e, "name").or_else(|| text(&e, "title")).unwrap_or_else(|| "Spotify".into());

    if kind == Kind::Track {
        let artists: Vec<String> = e
            .get("artists")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|x| text(x, "name")).collect())
            .unwrap_or_default();
        let duration = e.get("duration").and_then(Value::as_u64).unwrap_or(0);
        let mut t = make_track(id, name, artists.join(", "), duration);
        t.cover_url = image(&e, 640);
        t.cover_small = image(&e, 64);
        super::enrich(client, std::slice::from_mut(&mut t), false).await;
        return Ok(Collection::single(Source::Spotify, t));
    }

    let mut tracks: Vec<Track> = e
        .get("trackList")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|t| {
                    Some(make_track(
                        track_id(&text(t, "uri")?),
                        text(t, "title")?,
                        text(t, "subtitle").unwrap_or_default(),
                        t.get("duration").and_then(Value::as_u64).unwrap_or(0),
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    let subtitle = text(&e, "subtitle");

    if kind == Kind::Album {
        let (big, small) = (image(&e, 640), image(&e, 64));
        for t in &mut tracks {
            t.album = name.clone();
            t.cover_url = big.clone();
            t.cover_small = small.clone();
        }
    } else {
        super::enrich(client, &mut tracks, false).await;
    }

    Ok(Collection {
        source: Some(Source::Spotify),
        kind: Some(kind),
        folder_name: match (kind, &subtitle) {
            (Kind::Album, Some(artist)) => format!("{artist} - {name}"),
            _ => format!("Spotify - {name}"),
        },
        numbered: true,
        title: name,
        creator: subtitle,
        cover: image(&e, 300),
        tracks,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_spotify_links() {
        assert_eq!(
            parse("https://open.spotify.com/intl-pt/playlist/37i9dQZF1DXcBWIGoYBM5M?si=abc"),
            Some((Kind::Playlist, "37i9dQZF1DXcBWIGoYBM5M".into()))
        );
        assert_eq!(parse("spotify:album:2noRn2Aes5aoNVsU6iWThc"), Some((Kind::Album, "2noRn2Aes5aoNVsU6iWThc".into())));
        assert_eq!(
            parse("https://open.spotify.com/track/3sK8wGT43QFpWrvNQsrQya"),
            Some((Kind::Track, "3sK8wGT43QFpWrvNQsrQya".into()))
        );
    }
}
