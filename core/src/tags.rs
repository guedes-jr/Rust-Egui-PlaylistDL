//! Grava título, artista, álbum, número, capa e letra no arquivo de áudio
//! (MP3, M4A, Opus ou FLAC — cada um com seu tipo de tag, via lofty).

use crate::sources::Track;
use anyhow::{Context, Result};
use lofty::config::WriteOptions;
use lofty::picture::{MimeType, Picture, PictureType};
use lofty::prelude::*;
use lofty::tag::{ItemKey, Tag};
use std::path::Path;

/// O arquivo já tem tag com título?
pub fn has_tag(path: &Path) -> bool {
    lofty::read_from_path(path)
        .ok()
        .is_some_and(|f| f.primary_tag().is_some_and(|t| t.title().is_some()))
}

pub async fn write(
    client: &reqwest::Client,
    path: &Path,
    track: &Track,
    playlist: &str,
    lyrics: Option<&str>,
) -> Result<()> {
    let cover = match &track.cover_url {
        Some(url) => match client.get(url).send().await {
            Ok(r) if r.status().is_success() => r.bytes().await.ok().map(|b| b.to_vec()),
            _ => None,
        },
        None => None,
    };

    let path = path.to_path_buf();
    let track = track.clone();
    let playlist = playlist.to_string();
    let lyrics = lyrics.map(str::to_string);
    tokio::task::spawn_blocking(move || -> Result<()> {
        let file = lofty::read_from_path(&path).context("arquivo de áudio ilegível")?;
        let mut tag = Tag::new(file.primary_tag_type());
        tag.set_title(track.title.clone());
        tag.set_artist(track.artist.clone());
        if !track.album.is_empty() {
            tag.set_album(track.album.clone());
        }
        tag.set_track(track.position as u32);
        tag.set_comment(format!("playlist: {playlist}"));
        if let Some(text) = lyrics {
            tag.insert_text(ItemKey::UnsyncLyrics, text);
        }
        if let Some(data) = cover {
            tag.push_picture(
                Picture::unchecked(data)
                    .pic_type(PictureType::CoverFront)
                    .mime_type(MimeType::Jpeg)
                    .build(),
            );
        }
        tag.save_to_path(&path, WriteOptions::default()).context("não consegui gravar as tags")?;
        Ok(())
    })
    .await??;
    Ok(())
}

/// Ajusta só o número da faixa e a playlist de um arquivo copiado de outra
/// lista (título, artista, álbum, capa e letra continuam os mesmos).
pub async fn retag_copy(path: &Path, position: usize, playlist: &str) -> Result<()> {
    let path = path.to_path_buf();
    let playlist = playlist.to_string();
    tokio::task::spawn_blocking(move || -> Result<()> {
        let mut file = lofty::read_from_path(&path).context("arquivo de áudio ilegível")?;
        let Some(tag) = file.primary_tag_mut() else { return Ok(()) };
        tag.set_track(position as u32);
        tag.set_comment(format!("playlist: {playlist}"));
        tag.save_to_path(&path, WriteOptions::default()).context("não consegui gravar as tags")?;
        Ok(())
    })
    .await??;
    Ok(())
}
