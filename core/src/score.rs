//! Nota de cada resultado do YouTube em relação à faixa procurada.

use crate::sources::Track;
use crate::youtube::{Candidate, SearchSource};
use unicode_normalization::UnicodeNormalization;

/// Palavras que indicam outra versão da música; penalizadas se não estiverem
/// no título original.
const VERSION_WORDS: &[&str] = &[
    "live", "ao vivo", "cover", "karaoke", "instrumental", "remix", "acoustic",
    "acustico", "sped up", "slowed", "nightcore", "8d", "reaction", "tutorial",
    "full album", "re recorded", "rerecorded", "re record", "regravada", "regravacao",
    "taylors version",
];

#[derive(Debug, Clone)]
pub struct Scored {
    pub candidate: Candidate,
    pub score: f64,
    pub reasons: Vec<String>,
}

/// Minúsculas, sem acentos, só letras/números separados por espaço.
pub fn normalize(s: &str) -> String {
    let no_accents: String = s.nfd().filter(|c| !is_mark(*c)).collect();
    let cleaned: String = no_accents
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_mark(c: char) -> bool {
    ('\u{0300}'..='\u{036f}').contains(&c)
}

/// Remove trechos como "(2005 Remaster)" ou "- Radio Edit" do título do Deezer.
pub fn core_title(title: &str) -> String {
    let is_noise = |s: &str| {
        let n = normalize(s);
        ["remaster", "edit", "version", "mono", "stereo", "bonus track"]
            .iter()
            .any(|w| n.contains(w))
    };
    let mut t = title.to_string();
    for (open, close) in [('(', ')'), ('[', ']')] {
        let mut from = 0;
        while let Some(a) = t[from..].find(open).map(|i| i + from) {
            let Some(b) = t[a..].find(close).map(|i| i + a) else { break };
            if is_noise(&t[a + 1..b]) {
                t.replace_range(a..=b, "");
                from = a;
            } else {
                from = b + 1;
            }
        }
    }
    if let Some(i) = t.find(" - ") {
        if is_noise(&t[i + 3..]) {
            t.truncate(i);
        }
    }
    t.trim().to_string()
}

pub fn score(track: &Track, cand: &Candidate) -> Scored {
    let mut reasons = Vec::new();
    let want_title = normalize(&core_title(&track.title));
    let want_artist = normalize(track.main_artist());
    let got_title = normalize(&cand.title);
    let got_channel = normalize(cand.channel_name());

    // 1. Quantas palavras do título procurado aparecem no título do vídeo.
    let words: Vec<&str> = want_title.split(' ').filter(|w| !w.is_empty()).collect();
    let found = words.iter().filter(|w| got_title.split(' ').any(|g| g == **w)).count();
    let coverage = if words.is_empty() { 0.0 } else { found as f64 / words.len() as f64 };

    // 2. Semelhança geral entre "artista título" e o título do vídeo
    //    (ignorando o nome do artista quando ele já está no título).
    let stripped = got_title.replace(&want_artist, " ");
    let stripped = stripped.split_whitespace().collect::<Vec<_>>().join(" ");
    let similarity = strsim::normalized_levenshtein(&want_title, &stripped);

    let mut s = coverage * 60.0 + similarity * 30.0;
    reasons.push(format!("cobertura={coverage:.2} semelhança={similarity:.2}"));
    if coverage < 0.5 {
        s -= 40.0;
        reasons.push("título não bate (-40)".into());
    }

    // 3. Artista no título ou no nome do canal.
    //    Compara palavra por palavra, ignorando conectivos ("Felipe e Rodrigo"
    //    = "Felipe & Rodrigo"). Basta o primeiro artista da lista.
    let artist_words: Vec<&str> = want_artist
        .split(' ')
        .filter(|w| !w.is_empty() && !["e", "and", "feat", "ft", "the"].contains(w))
        .collect();
    let haystack = format!(" {got_title} {got_channel} ");
    let artist_ok = !artist_words.is_empty()
        && artist_words.iter().all(|w| haystack.contains(&format!(" {w} ")));
    if artist_ok {
        s += 10.0;
        reasons.push("artista confere (+10)".into());
    } else if got_channel.is_empty() {
        s -= 10.0;
        reasons.push("artista não aparece, canal desconhecido (-10)".into());
    } else {
        s -= 30.0;
        reasons.push("artista não confere (-30)".into());
    }

    // 4. Duração.
    match cand.duration {
        Some(d) => {
            let diff = (d - track.duration as f64).abs();
            let pts = if diff <= 2.0 {
                20.0
            } else if diff <= 6.0 {
                15.0
            } else if diff <= 15.0 {
                7.0
            } else if diff <= 30.0 {
                -8.0
            } else {
                -25.0
            };
            s += pts;
            reasons.push(format!("duração dif={diff:.0}s ({pts:+.0})"));
        }
        None => reasons.push("duração desconhecida".into()),
    }

    // 5. Canal oficial / "Topic" (áudio oficial gerado pelo YouTube).
    let artist_channel = cand.verified() && !want_artist.is_empty() && got_channel.contains(&want_artist);
    if artist_channel || got_channel.ends_with(" topic") || got_channel.contains("vevo") || got_channel.contains("official") {
        s += 5.0;
        reasons.push("canal oficial (+5)".into());
    }

    // 5b. Fonte: YouTube Music traz o áudio oficial (e o álbum); SoundCloud
    //     costuma ter qualidade menor.
    match cand.source {
        SearchSource::YouTubeMusic => {
            s += 6.0;
            reasons.push("YouTube Music, áudio oficial (+6)".into());
        }
        SearchSource::SoundCloud => {
            s -= 5.0;
            reasons.push("SoundCloud, qualidade menor (-5)".into());
        }
        SearchSource::YouTube => {}
    }
    if let Some(album) = cand.album.as_deref().filter(|_| !track.album.is_empty()) {
        let (a, b) = (normalize(album), normalize(&track.album));
        if !a.is_empty() && (a.contains(&b) || b.contains(&a)) {
            s += 3.0;
            reasons.push("álbum confere (+3)".into());
        }
    }

    // 6. Versões diferentes (ao vivo, cover, remix...) que o original não pediu.
    let original = normalize(&track.title);
    for w in VERSION_WORDS {
        if contains_word(&got_title, w) && !contains_word(&original, w) {
            s -= 20.0;
            reasons.push(format!("versão '{w}' (-20)"));
        }
    }

    Scored { candidate: cand.clone(), score: s, reasons }
}

fn contains_word(haystack: &str, word: &str) -> bool {
    format!(" {haystack} ").contains(&format!(" {word} "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track() -> Track {
        Track {
            id: "dz:1".into(),
            position: 1,
            title: "Coco Jamboo".into(),
            artist: "Mr. President".into(),
            album: "We See the Same Sun".into(),
            duration: 218,
            cover_url: None,
            cover_small: None,
            link: None,
            source_url: None,
            group: 0,
        }
    }

    fn cand(title: &str, channel: &str, dur: f64) -> Candidate {
        Candidate {
            id: "x".into(),
            title: title.into(),
            channel: Some(channel.into()),
            duration: Some(dur),
            ..Default::default()
        }
    }

    #[test]
    fn normalizes_accents_and_punctuation() {
        assert_eq!(normalize("Ação & Reação!"), "acao reacao");
        assert_eq!(normalize("Mr. President"), "mr president");
    }

    #[test]
    fn strips_remaster_suffix() {
        assert_eq!(core_title("Sweet Dreams (Are Made of This) (2005 Remaster)"), "Sweet Dreams (Are Made of This)");
        assert_eq!(core_title("Hold the Line - 2019 Remaster"), "Hold the Line");
    }

    #[test]
    fn topic_channel_beats_live_and_album() {
        let t = track();
        let topic = score(&t, &cand("Coco Jamboo", "Mr. President - Topic", 218.0));
        let live = score(&t, &cand("Mr. President - Coco Jamboo (Live)", "Fan", 240.0));
        let album = score(&t, &cand("Mr. President - We See The Same Sun [Full Album]", "X", 2928.0));
        assert!(topic.score > live.score, "{topic:?} vs {live:?}");
        assert!(live.score > album.score);
    }

    #[test]
    fn re_recorded_versions_are_penalized() {
        let mut t = track();
        t.title = "Total Eclipse of the Heart".into();
        t.artist = "Bonnie Tyler".into();
        let orig = score(&t, &cand("Total Eclipse of the Heart", "Bonnie Tyler", 218.0));
        let rerec = score(&t, &cand("Total Eclipse of the Heart (Re-Recorded)", "Bonnie Tyler", 218.0));
        assert!(orig.score > rerec.score + 15.0, "{orig:?} vs {rerec:?}");
    }

    #[test]
    fn artist_connectors_are_ignored() {
        let mut t = track();
        t.artist = "Felipe e Rodrigo".into();
        t.title = "Pós (Ao Vivo)".into();
        let s = score(&t, &cand("Felipe & Rodrigo - Pós (Ao Vivo)", "Felipe & Rodrigo", 218.0));
        assert!(s.reasons.iter().any(|r| r.contains("artista confere")), "{s:?}");
    }
}
