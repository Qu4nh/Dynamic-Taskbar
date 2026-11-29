use std::cmp::Reverse;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Deserialize;
use windows::Win32::Networking::WinHttp::*;
use windows::core::{PCWSTR, w};

use crate::media::MediaState;

const TITLE_SEPARATORS: [&str; 6] = [" - ", " – ", " — ", " － ", " | ", " // "];
const MAX_VIDEO_PADDING_SECS: f64 = 8.0;

#[rustfmt::skip]
const VIET_VOWELS: [(char, [char; 6]); 24] = [
    ('a', ['a', 'à', 'á', 'ả', 'ã', 'ạ']),
    ('ă', ['ă', 'ằ', 'ắ', 'ẳ', 'ẵ', 'ặ']),
    ('â', ['â', 'ầ', 'ấ', 'ẩ', 'ẫ', 'ậ']),
    ('e', ['e', 'è', 'é', 'ẻ', 'ẽ', 'ẹ']),
    ('ê', ['ê', 'ề', 'ế', 'ể', 'ễ', 'ệ']),
    ('i', ['i', 'ì', 'í', 'ỉ', 'ĩ', 'ị']),
    ('o', ['o', 'ò', 'ó', 'ỏ', 'õ', 'ọ']),
    ('ô', ['ô', 'ồ', 'ố', 'ổ', 'ỗ', 'ộ']),
    ('ơ', ['ơ', 'ờ', 'ớ', 'ở', 'ỡ', 'ợ']),
    ('u', ['u', 'ù', 'ú', 'ủ', 'ũ', 'ụ']),
    ('ư', ['ư', 'ừ', 'ứ', 'ử', 'ữ', 'ự']),
    ('y', ['y', 'ỳ', 'ý', 'ỷ', 'ỹ', 'ỵ']),
    ('A', ['A', 'À', 'Á', 'Ả', 'Ã', 'Ạ']),
    ('Ă', ['Ă', 'Ằ', 'Ắ', 'Ẳ', 'Ẵ', 'Ặ']),
    ('Â', ['Â', 'Ầ', 'Ấ', 'Ẩ', 'Ẫ', 'Ậ']),
    ('E', ['E', 'È', 'É', 'Ẻ', 'Ẽ', 'Ẹ']),
    ('Ê', ['Ê', 'Ề', 'Ế', 'Ể', 'Ễ', 'Ệ']),
    ('I', ['I', 'Ì', 'Í', 'Ỉ', 'Ĩ', 'Ị']),
    ('O', ['O', 'Ò', 'Ó', 'Ỏ', 'Õ', 'Ọ']),
    ('Ô', ['Ô', 'Ồ', 'Ố', 'Ổ', 'Ỗ', 'Ộ']),
    ('Ơ', ['Ơ', 'Ờ', 'Ớ', 'Ở', 'Ỡ', 'Ợ']),
    ('U', ['U', 'Ù', 'Ú', 'Ủ', 'Ũ', 'Ụ']),
    ('Ư', ['Ư', 'Ừ', 'Ứ', 'Ử', 'Ữ', 'Ự']),
    ('Y', ['Y', 'Ỳ', 'Ý', 'Ỷ', 'Ỹ', 'Ỵ']),
];

fn viet_parts(ch: char) -> Option<(usize, usize)> {
    for (row, &(_, forms)) in VIET_VOWELS.iter().enumerate() {
        if let Some(tone) = forms.iter().position(|&c| c == ch) {
            return Some((row, tone));
        }
    }
    None
}

fn compose_mark(prev: char, mark: char) -> Option<char> {
    if let Some((row, tone)) = viet_parts(prev) {
        let base_row = row % 12;
        let upper = row >= 12;
        let shift = |r: usize| r + if upper { 12 } else { 0 };
        match mark {
            '\u{0306}' if base_row == 0 => return Some(VIET_VOWELS[shift(1)].1[tone]), // a -> ă
            '\u{0302}' => match base_row {
                0 => return Some(VIET_VOWELS[shift(2)].1[tone]), // a -> â
                3 => return Some(VIET_VOWELS[shift(4)].1[tone]), // e -> ê
                6 => return Some(VIET_VOWELS[shift(7)].1[tone]), // o -> ô
                _ => {}
            },
            '\u{031B}' => match base_row {
                6 => return Some(VIET_VOWELS[shift(8)].1[tone]),  // o -> ơ
                9 => return Some(VIET_VOWELS[shift(10)].1[tone]), // u -> ư
                _ => {}
            },
            '\u{0300}' => return Some(VIET_VOWELS[row].1[1]),
            '\u{0301}' => return Some(VIET_VOWELS[row].1[2]),
            '\u{0309}' => return Some(VIET_VOWELS[row].1[3]),
            '\u{0303}' => return Some(VIET_VOWELS[row].1[4]),
            '\u{0323}' => return Some(VIET_VOWELS[row].1[5]),
            _ => {}
        }
    }
    match (prev, mark) {
        ('n', '\u{0303}') => Some('ñ'),
        ('N', '\u{0303}') => Some('Ñ'),
        ('c', '\u{0327}') => Some('ç'),
        ('C', '\u{0327}') => Some('Ç'),
        ('a', '\u{0308}') => Some('ä'),
        ('A', '\u{0308}') => Some('Ä'),
        ('o', '\u{0308}') => Some('ö'),
        ('O', '\u{0308}') => Some('Ö'),
        ('u', '\u{0308}') => Some('ü'),
        ('U', '\u{0308}') => Some('Ü'),
        ('d', '\u{0335}') | ('d', '\u{0336}') => Some('đ'),
        ('D', '\u{0335}') | ('D', '\u{0336}') => Some('Đ'),
        _ => None,
    }
}

pub(crate) fn normalize_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last_space = false;
    for ch in text.chars() {
        if matches!(ch, '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{FEFF}') {
            continue;
        }
        if ch.is_whitespace() {
            if !out.is_empty() && !last_space {
                out.push(' ');
                last_space = true;
            }
            continue;
        }
        if let Some(prev) = out.chars().last() {
            if let Some(composed) = compose_mark(prev, ch) {
                out.pop();
                out.push(composed);
                last_space = false;
                continue;
            }
        }
        out.push(ch);
        last_space = false;
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn norm_key(text: &str) -> String {
    normalize_text(text)
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn ascii_fold(text: &str) -> String {
    let normalized = normalize_text(text);
    let mut out = String::with_capacity(normalized.len());
    for ch in normalized.chars() {
        if ('\u{0300}'..='\u{036F}').contains(&ch) {
            continue;
        }
        let mapped = if let Some((row, _)) = viet_parts(ch) {
            match row % 12 {
                0..=2 => 'a',
                3 | 4 => 'e',
                5 => 'i',
                6..=8 => 'o',
                9 | 10 => 'u',
                _ => 'y',
            }
        } else {
            match ch {
                'đ' | 'Đ' => 'd',
                'ñ' | 'Ñ' => 'n',
                'ç' | 'Ç' => 'c',
                'ä' | 'Ä' | 'å' | 'Å' => 'a',
                'ö' | 'Ö' | 'ø' | 'Ø' => 'o',
                'ü' | 'Ü' => 'u',
                _ => ch,
            }
        };
        if mapped.is_alphanumeric() {
            out.extend(mapped.to_lowercase());
        }
    }
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Track {
    title: String,
    artist: String,
    album: String,
    duration_ms: u64,
}

impl Track {
    pub fn matches(&self, media: &MediaState) -> bool {
        let dur = duration_ms(media);
        let dur_ok = self.duration_ms == dur
            || (self.duration_ms > 0 && dur > 0 && self.duration_ms.abs_diff(dur) <= 1_500);
        media.active
            && self.title == normalize_text(&media.title)
            && self.artist == normalize_text(&media.artist)
            && self.album == normalize_text(&media.album)
            && dur_ok
    }

    fn same_recording(&self, other: &Self) -> bool {
        let dur_ok = self.duration_ms == other.duration_ms
            || (self.duration_ms > 0
                && other.duration_ms > 0
                && self.duration_ms.abs_diff(other.duration_ms) <= 1_500);
        self.title == other.title
            && self.artist == other.artist
            && self.album == other.album
            && dur_ok
    }

    pub fn from_media(media: &MediaState) -> Option<Self> {
        let title = normalize_text(&media.title);
        if !media.active || title.is_empty() {
            return None;
        }
        Some(Self {
            title,
            artist: normalize_text(&media.artist),
            album: normalize_text(&media.album),
            duration_ms: duration_ms(media),
        })
    }

    fn search_path(&self, query: &SearchQuery, include_duration: bool) -> String {
        let mut path = format!(
            "/v1/tracks/search?title={}&artist={}&limit=5",
            url_encode(&query.title),
            url_encode(&query.artist)
        );
        if !self.album.is_empty() {
            path.push_str(&format!("&album={}", url_encode(&self.album)));
        }
        if include_duration && self.duration_ms > 0 {
            path.push_str(&format!(
                "&duration={:.3}",
                self.duration_ms as f64 / 1000.0
            ));
        }
        path
    }

    fn queries(&self) -> Vec<SearchQuery> {
        let norm_title = normalize_text(self.title.trim());
        let norm_artist = normalize_text(self.artist.trim());
        let (title, is_video) = strip_video_labels(&norm_title);
        let reported = artist_credits(&norm_artist);
        let lead = reported.first();

        // A version label can appear after the artist credit in a video title.
        let (base, version) = match bracket_suffix(title) {
            Some((base, label)) if is_version_label(label) => (base, &title[base.len()..]),
            _ => (title, ""),
        };
        let (base, inner_video_label) = strip_video_labels(base);
        let is_video = is_video || inner_video_label;
        let (base, remaster_tail) = strip_hyphen_remaster(base);
        let remaster_bracket = !version.is_empty() && is_remaster_label(version);

        // Strip optional trailing pipe-delimited channel name matching the reported artist.
        let (base, stripped_pipe_channel) = if let Some((head, tail)) = base.rsplit_once(" | ") {
            let tail_trim = tail.trim();
            if !head.trim().is_empty()
                && !tail_trim.is_empty()
                && !norm_artist.is_empty()
                && (credit_matches(&norm_artist, tail_trim)
                    || reported.iter().any(|rep| credit_matches(rep, tail_trim)))
            {
                (head.trim_end(), true)
            } else {
                (base, false)
            }
        } else {
            (base, false)
        };
        let is_video = is_video || stripped_pipe_channel;

        let mut queries = Vec::new();
        if remaster_tail.is_empty() {
            if let Some((left, right)) = TITLE_SEPARATORS
                .iter()
                .find_map(|sep| base.split_once(*sep))
            {
                let left_artists = artist_credits(left);
                let right_artists = artist_credits(right);
                let left_matches =
                    lead.is_some_and(|lead| left_artists.iter().any(|name| same_name(name, lead)));
                let right_matches =
                    lead.is_some_and(|lead| right_artists.iter().any(|name| same_name(name, lead)));
                let featured = |text: &str| featured_credit(text).is_some();
                if left_matches != right_matches {
                    let (song, artists) = if left_matches {
                        (right, left)
                    } else {
                        (left, right)
                    };
                    push_query(&mut queries, song, artists, version, is_video);
                } else if is_video || reported.is_empty() || self.album.trim().is_empty() {
                    let left_credit = featured(left) || (is_video && unquote(right).is_some());
                    let right_credit = featured(right) || (is_video && unquote(left).is_some());
                    match (left_credit, right_credit) {
                        (true, false) => {
                            push_query(&mut queries, right, left, version, is_video);
                            if let Some((song_part, guest_part)) =
                                featured_credit(left).filter(|(s, _)| !s.is_empty())
                            {
                                push_query(
                                    &mut queries,
                                    song_part,
                                    &format!("{right}, {guest_part}"),
                                    version,
                                    is_video,
                                );
                            }
                        }
                        (false, true) => {
                            push_query(&mut queries, left, right, version, is_video);
                            if let Some((song_part, guest_part)) =
                                featured_credit(right).filter(|(s, _)| !s.is_empty())
                            {
                                push_query(
                                    &mut queries,
                                    song_part,
                                    &format!("{left}, {guest_part}"),
                                    version,
                                    is_video,
                                );
                            }
                        }
                        _ => {
                            push_query(&mut queries, right, left, version, is_video);
                            push_query(&mut queries, left, right, version, is_video);
                        }
                    }
                }
            } else if let Some((artist_part, song_part)) = split_corner_title(base) {
                push_query(&mut queries, song_part, artist_part, version, is_video);
            }
            push_query(&mut queries, base, &norm_artist, version, is_video);
        } else {
            push_query(
                &mut queries,
                &format!("{base} - {remaster_tail}"),
                &norm_artist,
                version,
                is_video,
            );
            push_query(&mut queries, base, &norm_artist, "", is_video);
        }

        if remaster_bracket && remaster_tail.is_empty() {
            push_query(&mut queries, base, &norm_artist, "", is_video);
        }

        if !is_video || queries.is_empty() {
            add_query(
                &mut queries,
                SearchQuery {
                    title: norm_title,
                    artist: norm_artist,
                    credits: reported,
                    is_video: false,
                },
            );
        }
        queries
    }
}

struct SearchQuery {
    title: String,
    artist: String,
    credits: Vec<String>,
    is_video: bool,
}

fn push_query(
    queries: &mut Vec<SearchQuery>,
    title: &str,
    artist: &str,
    version: &str,
    is_video: bool,
) {
    let title = strip_credit_brackets(title.trim());
    let title = unquote(title).unwrap_or(title);
    let title = strip_credit_brackets(title);
    let (title, mut guests) = bracket_suffix(title)
        .and_then(|(base, label)| {
            let guests = bracket_featured_credit(label)?;
            Some((base, artist_credits(guests)))
        })
        .unwrap_or((title, Vec::new()));
    let (title, inline_guests) =
        if let Some((song_part, guest_part)) = featured_credit(title).filter(|(s, _)| !s.is_empty())
        {
            (song_part, artist_credits(guest_part))
        } else {
            (title, Vec::new())
        };
    for guest in inline_guests {
        if !guests.iter().any(|existing| same_name(existing, &guest)) {
            guests.push(guest);
        }
    }
    let artist = strip_channel_suffix(artist.trim());
    let mut credits = artist_credits(artist);
    let merge_credits = !guests.is_empty()
        || featured_credit(artist).is_some()
        || has_alt_artist_sep(artist)
        || split_artist_credits(artist).any(|credit| catalog_artist(credit) != credit);
    for guest in guests {
        if !credits.iter().any(|artist| same_name(artist, &guest)) {
            credits.push(guest);
        }
    }
    let artist = if merge_credits {
        credits.join(", ")
    } else {
        artist.to_owned()
    };
    add_query(
        queries,
        SearchQuery {
            title: format!("{title}{version}"),
            artist,
            credits,
            is_video,
        },
    );
}

fn unquote(title: &str) -> Option<&str> {
    [
        ('"', '"'),
        ('\'', '\''),
        ('“', '”'),
        ('‘', '’'),
        ('「', '」'),
        ('『', '』'),
        ('《', '》'),
    ]
    .into_iter()
    .find_map(|(open, close)| {
        let title = title.trim().strip_prefix(open)?.strip_suffix(close)?.trim();
        (!title.is_empty()).then_some(title)
    })
}

fn split_corner_title(text: &str) -> Option<(&str, &str)> {
    for (open, close) in [('「', '」'), ('『', '』')] {
        if let Some((left, rest)) = text.split_once(open) {
            if let Some(song) = rest.strip_suffix(close) {
                let left = left.trim();
                let song = song.trim();
                if !left.is_empty() && !song.is_empty() {
                    return Some((left, song));
                }
            }
        }
    }
    None
}

fn add_query(queries: &mut Vec<SearchQuery>, query: SearchQuery) {
    if query.title.trim().is_empty()
        || query.credits.is_empty()
        || query.title.chars().count() > 200
        || query.artist.chars().count() > 200
    {
        return;
    }
    if !queries
        .iter()
        .any(|existing| existing.title == query.title && existing.artist == query.artist)
    {
        queries.push(query);
    }
}

fn bracket_suffix(text: &str) -> Option<(&str, &str)> {
    for (open, close) in [('(', ')'), ('[', ']'), ('（', '）'), ('【', '】')] {
        if let Some(inner) = text.strip_suffix(close) {
            let (base, label) = inner.rsplit_once(open)?;
            return Some((base.trim_end(), label.trim()));
        }
    }
    None
}

fn strip_credit_brackets(mut title: &str) -> &str {
    while let Some((base, label)) = bracket_suffix(title) {
        if !base.trim().is_empty() && is_credit_noise(label) {
            title = base.trim_end();
        } else {
            break;
        }
    }
    title
}

fn strip_trailing_hashtag(text: &str) -> Option<&str> {
    let trimmed = text.trim_end();
    let (base, tag) = trimmed.rsplit_once(char::is_whitespace)?;
    let after_hash = tag.strip_prefix('#')?;
    let alpha_count = after_hash.chars().filter(|c| c.is_alphabetic()).count();
    (alpha_count >= 2 && !base.trim().is_empty()).then_some(base.trim_end())
}

fn strip_video_labels(mut title: &str) -> (&str, bool) {
    let mut stripped_video = false;
    loop {
        let without_credits = strip_credit_brackets(title);
        if without_credits != title {
            title = without_credits;
            continue;
        }
        let without_locales = bracket_suffix(title)
            .filter(|(_, label)| label.split('/').all(is_caption_locale))
            .map_or(title, |(base, _)| base);
        let inline = without_locales
            .to_ascii_lowercase()
            .rfind(" official ")
            .filter(|&at| is_video_label(without_locales[at + 1..].trim()))
            .map(|at| &without_locales[..at]);
        let suffix = bracket_suffix(title)
            .filter(|(_, label)| is_video_label(label))
            .map(|(base, _)| base)
            .or_else(|| strip_trailing_hashtag(without_locales))
            .or_else(|| {
                TITLE_SEPARATORS.iter().find_map(|sep| {
                    let (base, label) = title.rsplit_once(*sep)?;
                    let loose_label = label.trim().to_ascii_lowercase();
                    let ambiguous = matches!(
                        loose_label.as_str(),
                        "audio" | "video" | "lyric" | "lyrics" | "official" | "hd" | "4k"
                    );
                    ((!ambiguous && is_video_label(label)) || is_credit_noise(label))
                        .then_some(base)
                })
            })
            .or(inline);
        let prefix = title
            .strip_prefix('[')
            .and_then(|text| text.split_once(']'))
            .or_else(|| title.strip_prefix('【').and_then(|text| text.split_once('】')))
            .and_then(|(label, base)| is_video_label(label).then_some(base));
        match suffix
            .or(prefix)
            .map(str::trim)
            .filter(|base| !base.is_empty())
        {
            Some(base) => {
                title = base;
                stripped_video = true;
            }
            None => return (title, stripped_video),
        }
    }
}

fn is_caption_locale(tag: &str) -> bool {
    matches!(
        tag.trim().to_ascii_lowercase().as_str(),
        "eng"
            | "en"
            | "chn"
            | "chi"
            | "cn"
            | "zh"
            | "kor"
            | "kr"
            | "ko"
            | "jpn"
            | "jp"
            | "ja"
            | "vie"
            | "vn"
            | "vi"
            | "sub"
            | "eng sub"
            | "engsub"
            | "vietsub"
            | "kara"
            | "pinyin"
            | "rom"
            | "esp"
            | "fra"
    )
}

fn is_credit_noise(label: &str) -> bool {
    let lower = label.trim().to_ascii_lowercase();
    lower.starts_with("prod.")
        || lower.starts_with("prod ")
        || lower.starts_with("produced by ")
        || lower.starts_with("mixed by ")
        || lower.starts_with("mastered by ")
        || lower.starts_with("dir.")
        || lower.starts_with("dir by ")
        || lower.starts_with("directed by ")
        || lower == "prod"
}

fn is_remaster_label(label: &str) -> bool {
    label.split(|c: char| !c.is_alphanumeric()).any(|word| {
        matches!(word.to_ascii_lowercase().as_str(), "remaster" | "remastered")
    })
}

fn strip_hyphen_remaster(title: &str) -> (&str, &str) {
    if let Some((base, tail)) = title.rsplit_once(" - ") {
        let base = base.trim_end();
        let tail = tail.trim();
        if !base.is_empty() && is_remaster_label(tail) {
            return (base, tail);
        }
    }
    (title, "")
}

fn is_single_video_label(label: &str) -> bool {
    let mut s = label.trim().to_lowercase();
    loop {
        let mut trimmed = None;
        for prefix in ["official ", "full ", "4k ", "hd "] {
            if let Some(rest) = s.strip_prefix(prefix) {
                trimmed = Some(rest.trim_start().to_owned());
                break;
            }
        }
        match trimmed {
            Some(next) => s = next,
            None => break,
        }
    }
    matches!(
        s.as_str(),
        "audio"
            | "video"
            | "music video"
            | "visualizer"
            | "visualiser"
            | "lyric video"
            | "lyrics video"
            | "lyric"
            | "lyrics"
            | "lời bài hát"
            | "loi bai hat"
            | "có lời"
            | "co loi"
            | "lyric + vietsub"
            | "vietsub + lyrics"
            | "mv"
            | "m/v"
            | "performance video"
            | "special clip"
            | "special video"
            | "track video"
            | "dance practice"
            | "art track"
            | "color coded"
            | "color coded lyrics"
            | "vietsub"
            | "engsub"
            | "4k"
            | "hd"
            | "hq"
            | "uhd"
            | "official"
    )
}

fn is_video_label(label: &str) -> bool {
    let trimmed = label.trim();
    if trimmed.is_empty() {
        return false;
    }
    if is_single_video_label(trimmed) {
        return true;
    }
    let parts: Vec<&str> = trimmed
        .split(['/', '+', '|', ','])
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();
    !parts.is_empty()
        && parts
            .iter()
            .all(|part| is_single_video_label(part) || is_caption_locale(part))
}

fn is_version_label(label: &str) -> bool {
    label.split(|c: char| !c.is_alphanumeric()).any(|word| {
        matches!(
            word.to_ascii_lowercase().as_str(),
            "live"
                | "remix"
                | "remake"
                | "remaster"
                | "remastered"
                | "mashup"
                | "cover"
                | "acoustic"
                | "unplugged"
                | "acapella"
                | "acappella"
                | "instrumental"
                | "demo"
                | "karaoke"
                | "slowed"
                | "sped"
                | "nightcore"
                | "edit"
                | "version"
        )
    })
}

fn featured_credit(text: &str) -> Option<(&str, &str)> {
    let mut start = 0;
    for word in text.split_inclusive(char::is_whitespace) {
        let end = start + word.len();
        if ["ft.", "ft", "feat.", "feat", "featuring"]
            .iter()
            .any(|marker| word.trim().eq_ignore_ascii_case(marker))
        {
            let artists = text[end..].trim();
            if !artists.is_empty() {
                return Some((text[..start].trim(), artists));
            }
        }
        start = end;
    }
    None
}

fn bracket_featured_credit(label: &str) -> Option<&str> {
    if let Some((_, artists)) = featured_credit(label).filter(|(base, _)| base.is_empty()) {
        return Some(artists);
    }
    let trimmed = label.trim();
    let mut parts = trimmed.splitn(2, char::is_whitespace);
    let head = parts.next()?;
    let rest = parts.next()?.trim();
    if head.eq_ignore_ascii_case("with") && !rest.is_empty() {
        Some(rest)
    } else {
        None
    }
}

fn strip_channel_suffix(text: &str) -> &str {
    let mut s = text.trim();
    loop {
        let lower = s.to_ascii_lowercase();
        let next = if lower.ends_with(" - topic") {
            &s[..s.len() - " - topic".len()]
        } else if lower.ends_with(" official channel") && s.len() > " official channel".len() + 1 {
            &s[..s.len() - " official channel".len()]
        } else if lower.ends_with(" official") && s.len() > " official".len() + 1 {
            &s[..s.len() - " official".len()]
        } else if lower.ends_with("vevo")
            && s.len() > "vevo".len() + 2
            && s[..s.len() - 4].chars().all(|c| c.is_alphanumeric() || c == ' ')
        {
            &s[..s.len() - "vevo".len()]
        } else {
            return s;
        };
        s = next.trim();
    }
}

const ALT_ARTIST_SEPS: [&str; 6] = [" • ", " · ", " × ", " x ", " X ", " và "];

fn has_alt_artist_sep(text: &str) -> bool {
    ALT_ARTIST_SEPS.iter().any(|sep| text.contains(sep)) || text.contains(" / ")
}

fn split_artist_credits(text: &str) -> impl Iterator<Item = &str> {
    let text = strip_channel_suffix(text.trim());
    let (lead, guests) = featured_credit(text).unwrap_or((text, ""));
    let mut parts = Vec::new();
    for seg in [lead, guests] {
        for piece in seg.split([',', ';']) {
            for sep_piece in piece.split(" & ") {
                let mut cur = sep_piece;
                while let Some((idx, sep_len)) = [
                    " • ", " · ", " × ", " x ", " X ", " và ", " Và ", " / ",
                ]
                .into_iter()
                .filter_map(|sep| cur.find(sep).map(|idx| (idx, sep.len())))
                .min_by_key(|(idx, _)| *idx)
                {
                    let head = cur[..idx].trim();
                    if !head.is_empty() {
                        parts.push(head);
                    }
                    cur = &cur[idx + sep_len..];
                }
                let tail = cur.trim();
                if !tail.is_empty() {
                    parts.push(tail);
                }
            }
        }
    }
    parts.into_iter()
}

fn catalog_artist(name: &str) -> &str {
    let Some((main, alias)) = bracket_suffix(name) else {
        return name;
    };
    let east_asian = |text: &str| {
        text.chars().any(|c| {
            matches!(c, '\u{1100}'..='\u{11FF}' | '\u{3040}'..='\u{30FF}'
            | '\u{3130}'..='\u{318F}' | '\u{3400}'..='\u{9FFF}' | '\u{AC00}'..='\u{D7AF}')
        })
    };
    let latin = |text: &str| text.is_ascii() && text.chars().any(|c| c.is_ascii_alphabetic());
    if east_asian(main) && latin(alias) && !is_version_label(alias) {
        alias
    } else if latin(main) && east_asian(alias) {
        main
    } else {
        name
    }
}

fn artist_credits(text: &str) -> Vec<String> {
    split_artist_credits(text)
        .map(catalog_artist)
        .map(normalize_text)
        .filter(|name| !name.is_empty())
        .collect()
}

fn same_name(left: &str, right: &str) -> bool {
    let l = norm_key(left);
    let r = norm_key(right);
    !l.is_empty() && l == r
}

fn duration_ms(media: &MediaState) -> u64 {
    (media.duration_secs * 1000.0).round() as u64
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sync {
    Syllable,
    Line,
    Static,
}

pub struct Lyrics {
    pub sync: Sync,
    pub lines: Vec<Line>,
    pub provider: String,
    pub uploader: Option<Credit>,
    pub maker: Option<Credit>,
    pub video_text_only: bool,
}

impl Lyrics {
    pub fn current_line(&self, position: f64) -> Option<usize> {
        if self.sync == Sync::Static {
            return None;
        }
        let index = self
            .lines
            .partition_point(|line| line.start <= position)
            .checked_sub(1)?;
        (position < self.lines[index].end).then_some(index)
    }

    pub fn nearby_line(&self, position: f64) -> usize {
        self.lines
            .partition_point(|line| line.start <= position)
            .saturating_sub(1)
    }
}

pub struct Line {
    pub text: String,
    start: f64,
    end: f64,
    segments: Vec<Segment>,
}

impl Line {
    #[cfg(test)]
    pub fn new_for_test(text: &str, start: f64, end: f64) -> Self {
        Self {
            text: text.to_owned(),
            start,
            end,
            segments: Vec::new(),
        }
    }

    pub fn progress(&self, position: f64) -> f32 {
        if self.end.is_finite() && self.end > self.start {
            ((position - self.start) / (self.end - self.start)).clamp(0.0, 1.0) as f32
        } else {
            0.0
        }
    }

    pub fn sweep(&self, position: f64) -> Option<LyricSweep> {
        let first = self.segments.first()?;
        let next = self.segments.partition_point(|part| part.start <= position);
        if next == 0 {
            return Some(LyricSweep {
                from: 0,
                to: first.utf16_end,
                progress: 0.0,
            });
        }
        let part = &self.segments[next - 1];
        let from = next
            .checked_sub(2)
            .map_or(0, |index| self.segments[index].utf16_end);
        let progress =
            ((position - part.start) / (part.end - part.start).max(0.015)).clamp(0.0, 1.0);
        Some(LyricSweep {
            from,
            to: part.utf16_end,
            progress: progress as f32,
        })
    }
}

#[derive(Clone, Copy)]
pub struct LyricSweep {
    pub from: u32,
    pub to: u32,
    pub progress: f32,
}

struct Segment {
    start: f64,
    end: f64,
    utf16_end: u32,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Credit {
    pub username: String,
    url: Option<String>,
}

impl Credit {
    pub fn profile_url(&self) -> Option<&str> {
        self.url.as_deref().filter(|url| {
            url.strip_prefix("https://spicylyrics.org/uid/")
                .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LookupError {
    NotConfigured,
    NotFound,
    AccessDenied,
    RateLimited,
    Unavailable,
}

impl LookupError {
    pub fn message(self) -> &'static str {
        match self {
            Self::NotConfigured => "Connect Spicy Lyrics to look up this song.",
            Self::NotFound => "No lyrics for this version of the track.",
            Self::AccessDenied => "Spicy Lyrics rejected the connection.",
            Self::RateLimited => "Too many requests. Try again later.",
            Self::Unavailable => "Could not load lyrics. Try again.",
        }
    }
}

pub type Result = std::result::Result<Arc<Lyrics>, LookupError>;

fn sync_rank(sync: Sync) -> u8 {
    match sync {
        Sync::Syllable => 3,
        Sync::Line => 2,
        Sync::Static => 1,
    }
}

fn provider_rank(provider: &str) -> u8 {
    match provider {
        "Spicy Lyrics" => 4,
        "Apple Music" => 3,
        "Musixmatch" | "Spotify" | "QQ Music" | "LyricsPlus" => 2,
        "LRCLIB" => 1,
        _ => 0,
    }
}

fn lyrics_quality(lyrics: &Lyrics) -> (u8, bool, u8) {
    (
        sync_rank(lyrics.sync),
        !lyrics.video_text_only,
        provider_rank(&lyrics.provider),
    )
}

fn prefer_lyrics(current: Option<Lyrics>, candidate: Lyrics) -> Lyrics {
    match current {
        Some(existing) if lyrics_quality(&existing) >= lyrics_quality(&candidate) => existing,
        _ => candidate,
    }
}

fn prefer_lyrics_arc(current: Option<Arc<Lyrics>>, candidate: Lyrics) -> Arc<Lyrics> {
    match current {
        Some(existing) if lyrics_quality(&existing) >= lyrics_quality(&candidate) => existing,
        _ => Arc::new(candidate),
    }
}

fn prefer_error(current: Option<LookupError>, candidate: LookupError) -> LookupError {
    let rank = |err: LookupError| -> u8 {
        match err {
            LookupError::RateLimited => 4,
            LookupError::Unavailable => 3,
            LookupError::NotFound => 2,
            LookupError::AccessDenied => 1,
            LookupError::NotConfigured => 0,
        }
    };
    match current {
        Some(existing) if rank(existing) >= rank(candidate) => existing,
        _ => candidate,
    }
}

const NO_REQ_ID: u64 = u64::MAX;

struct LookupCancel {
    latest_id: AtomicU64,
    syllable_found_id: AtomicU64,
}

impl LookupCancel {
    fn new() -> Self {
        Self {
            latest_id: AtomicU64::new(NO_REQ_ID),
            syllable_found_id: AtomicU64::new(NO_REQ_ID),
        }
    }

    fn is_stale(&self, req_id: u64) -> bool {
        let latest = self.latest_id.load(Ordering::Acquire);
        latest != NO_REQ_ID && latest != req_id
    }

    fn should_stop(&self, req_id: u64) -> bool {
        self.is_stale(req_id) || self.syllable_found_id.load(Ordering::Acquire) == req_id
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProviderKind {
    Spicy,
    LyricsPlus,
    Lrclib,
}

impl ProviderKind {
    fn bit(self) -> u8 {
        match self {
            Self::Spicy => 1 << 0,
            Self::LyricsPlus => 1 << 1,
            Self::Lrclib => 1 << 2,
        }
    }

    fn is_word_capable(self) -> bool {
        matches!(self, Self::Spicy | Self::LyricsPlus)
    }
}

enum CoordinatorMsg {
    Request(u64, Track),
    Done(u64, ProviderKind, std::result::Result<Lyrics, LookupError>),
    Shutdown,
}

struct ActiveLookup {
    id: u64,
    track: Track,
    pending_mask: u8,
    word_capable_mask: u8,
    best: Option<Arc<Lyrics>>,
    best_err: Option<LookupError>,
    fallback_deadline: Option<Instant>,
    emitted_rank: u8,
}

fn run_with_reconnect<C>(
    slot: &mut Option<C>,
    open: impl Fn() -> std::result::Result<C, LookupError>,
    find: impl Fn(&C) -> std::result::Result<Lyrics, LookupError>,
    can_retry: impl Fn() -> bool,
) -> std::result::Result<Lyrics, LookupError> {
    if slot.is_none() {
        *slot = Some(open()?);
    }
    let first = find(slot.as_ref().unwrap());
    if matches!(first, Err(LookupError::Unavailable)) && can_retry() {
        *slot = None;
        if let Ok(fresh) = open() {
            *slot = Some(fresh);
            return find(slot.as_ref().unwrap());
        }
    }
    first
}

fn spawn_provider_worker<C: 'static>(
    kind: ProviderKind,
    cancel: Arc<LookupCancel>,
    coord_tx: Sender<CoordinatorMsg>,
    open: fn() -> std::result::Result<C, LookupError>,
    find: fn(&C, &Track, u64, &LookupCancel) -> std::result::Result<Lyrics, LookupError>,
) -> Sender<(u64, Track)> {
    let (tx, rx) = mpsc::channel::<(u64, Track)>();
    std::thread::spawn(move || {
        let mut client: Option<C> = None;
        while let Ok(mut job) = rx.recv() {
            while let Ok(next) = rx.try_recv() {
                job = next;
            }
            let (id, track) = job;
            let res = if cancel.should_stop(id) {
                Err(LookupError::NotFound)
            } else {
                run_with_reconnect(
                    &mut client,
                    open,
                    |c| find(c, &track, id, &cancel),
                    || !cancel.should_stop(id),
                )
            };
            if coord_tx.send(CoordinatorMsg::Done(id, kind, res)).is_err() {
                break;
            }
        }
    });
    tx
}

fn upsert_pos_cache(
    cache: &mut VecDeque<(Track, Arc<Lyrics>, Instant)>,
    track: &Track,
    lyrics: &Arc<Lyrics>,
) {
    if let Some(pos) = cache
        .iter()
        .position(|(cached, _, _)| cached.same_recording(track))
    {
        cache.remove(pos);
    } else if cache.len() >= 48 {
        cache.pop_front();
    }
    cache.push_back((track.clone(), Arc::clone(lyrics), Instant::now()));
}

fn insert_neg_cache(
    cache: &mut VecDeque<(Track, LookupError, Instant)>,
    track: Track,
    err: LookupError,
) {
    if cache
        .iter()
        .any(|(cached, _, _)| cached.same_recording(&track))
    {
        return;
    }
    if cache.len() >= 32 {
        cache.pop_front();
    }
    cache.push_back((track, err, Instant::now()));
}

pub fn run_worker(requests: Receiver<(u64, Track)>, on_result: impl Fn(u64, Result)) {
    const WORD_SYNC_GRACE: Duration = Duration::from_millis(450);

    let cancel = Arc::new(LookupCancel::new());
    let (coord_tx, coord_rx) = mpsc::channel::<CoordinatorMsg>();

    let forwarder_cancel = Arc::clone(&cancel);
    let forwarder_tx = coord_tx.clone();
    std::thread::spawn(move || {
        while let Ok((id, track)) = requests.recv() {
            forwarder_cancel.latest_id.store(id, Ordering::Release);
            if forwarder_tx.send(CoordinatorMsg::Request(id, track)).is_err() {
                return;
            }
        }
        let _ = forwarder_tx.send(CoordinatorMsg::Shutdown);
    });

    let lp_tx = spawn_provider_worker(
        ProviderKind::LyricsPlus,
        Arc::clone(&cancel),
        coord_tx.clone(),
        LyricsPlusApi::open,
        LyricsPlusApi::find,
    );
    let lrc_tx = spawn_provider_worker(
        ProviderKind::Lrclib,
        Arc::clone(&cancel),
        coord_tx.clone(),
        LrclibApi::open,
        LrclibApi::find,
    );
    let spicy_tx = Api::is_configured().then(|| {
        spawn_provider_worker(
            ProviderKind::Spicy,
            Arc::clone(&cancel),
            coord_tx,
            Api::open,
            Api::find,
        )
    });

    let mut pos_cache: VecDeque<(Track, Arc<Lyrics>, Instant)> = VecDeque::new();
    let mut neg_cache: VecDeque<(Track, LookupError, Instant)> = VecDeque::new();
    let mut active: Option<ActiveLookup> = None;

    loop {
        let msg = match active.as_ref().and_then(|a| a.fallback_deadline) {
            Some(deadline) => {
                let now = Instant::now();
                if now >= deadline {
                    None
                } else {
                    match coord_rx.recv_timeout(deadline.saturating_duration_since(now)) {
                        Ok(msg) => Some(msg),
                        Err(RecvTimeoutError::Timeout) => None,
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                }
            }
            None => match coord_rx.recv() {
                Ok(msg) => Some(msg),
                Err(_) => break,
            },
        };

        let Some(msg) = msg else {
            if let Some(a) = active.as_mut() {
                a.fallback_deadline = None;
                if a.emitted_rank == 0 {
                    if let Some(best_arc) = a.best.as_ref() {
                        if !cancel.is_stale(a.id) {
                            upsert_pos_cache(&mut pos_cache, &a.track, best_arc);
                            a.emitted_rank = sync_rank(best_arc.sync);
                            on_result(a.id, Ok(Arc::clone(best_arc)));
                        }
                    }
                }
                if a.pending_mask == 0 {
                    active = None;
                }
            }
            continue;
        };

        match msg {
            CoordinatorMsg::Shutdown => break,
            CoordinatorMsg::Request(id, track) => {
                if cancel.is_stale(id) {
                    active = None;
                    continue;
                }
                pos_cache.retain(|(_, _, since)| since.elapsed() < Duration::from_secs(1800));
                neg_cache.retain(|(_, _, since)| since.elapsed() < Duration::from_secs(60));

                if let Some((_, lyrics, _)) = pos_cache
                    .iter()
                    .find(|(cached, _, _)| cached.same_recording(&track))
                {
                    active = None;
                    on_result(id, Ok(Arc::clone(lyrics)));
                    continue;
                }
                if let Some((_, err, _)) = neg_cache
                    .iter()
                    .find(|(cached, _, _)| cached.same_recording(&track))
                {
                    active = None;
                    on_result(id, Err(*err));
                    continue;
                }

                cancel.syllable_found_id.store(NO_REQ_ID, Ordering::Release);
                let mut pending_mask = ProviderKind::LyricsPlus.bit() | ProviderKind::Lrclib.bit();
                let mut word_capable_mask = ProviderKind::LyricsPlus.bit();
                let _ = lp_tx.send((id, track.clone()));
                let _ = lrc_tx.send((id, track.clone()));
                if let Some(tx) = spicy_tx.as_ref() {
                    pending_mask |= ProviderKind::Spicy.bit();
                    word_capable_mask |= ProviderKind::Spicy.bit();
                    let _ = tx.send((id, track.clone()));
                }
                active = Some(ActiveLookup {
                    id,
                    track,
                    pending_mask,
                    word_capable_mask,
                    best: None,
                    best_err: None,
                    fallback_deadline: None,
                    emitted_rank: 0,
                });
            }
            CoordinatorMsg::Done(done_id, kind, res) => {
                let Some(a) = active.as_mut() else {
                    continue;
                };
                if done_id != a.id {
                    continue;
                }
                let bit = kind.bit();
                if (a.pending_mask & bit) == 0 {
                    continue;
                }
                a.pending_mask &= !bit;
                if kind.is_word_capable() {
                    a.word_capable_mask &= !bit;
                }

                match res {
                    Ok(lyrics) => {
                        if lyrics.sync == Sync::Syllable {
                            cancel.syllable_found_id.store(a.id, Ordering::Release);
                        }
                        a.best = Some(prefer_lyrics_arc(a.best.take(), lyrics));
                    }
                    Err(err) => {
                        a.best_err = Some(prefer_error(a.best_err, err));
                    }
                }

                let found_syllable = a.best.as_ref().is_some_and(|l| l.sync == Sync::Syllable);
                if found_syllable {
                    if let Some(best_arc) = a.best.as_ref() {
                        if !cancel.is_stale(a.id) && a.emitted_rank < sync_rank(Sync::Syllable) {
                            upsert_pos_cache(&mut pos_cache, &a.track, best_arc);
                            a.emitted_rank = sync_rank(best_arc.sync);
                            on_result(a.id, Ok(Arc::clone(best_arc)));
                        }
                    }
                    active = None;
                } else if a.pending_mask == 0 {
                    if let Some(best_arc) = a.best.as_ref() {
                        let rank = sync_rank(best_arc.sync);
                        if !cancel.is_stale(a.id) && rank > a.emitted_rank {
                            upsert_pos_cache(&mut pos_cache, &a.track, best_arc);
                            a.emitted_rank = rank;
                            on_result(a.id, Ok(Arc::clone(best_arc)));
                        }
                    } else {
                        let err = a.best_err.unwrap_or(LookupError::NotFound);
                        if err == LookupError::NotFound {
                            insert_neg_cache(&mut neg_cache, a.track.clone(), err);
                        }
                        if !cancel.is_stale(a.id) {
                            on_result(a.id, Err(err));
                        }
                    }
                    active = None;
                } else if let Some(best_arc) = a.best.as_ref() {
                    if a.word_capable_mask == 0 {
                        let rank = sync_rank(best_arc.sync);
                        if !cancel.is_stale(a.id) && rank > a.emitted_rank {
                            upsert_pos_cache(&mut pos_cache, &a.track, best_arc);
                            a.emitted_rank = rank;
                            on_result(a.id, Ok(Arc::clone(best_arc)));
                        }
                        a.fallback_deadline = None;
                    } else if a.emitted_rank == 0 && a.fallback_deadline.is_none() {
                        a.fallback_deadline = Some(Instant::now() + WORD_SYNC_GRACE);
                    }
                }
            }
        }
    }
}

#[derive(Deserialize)]
struct Envelope<T> {
    #[serde(rename = "Body")]
    body: T,
}

#[derive(Deserialize)]
struct Search {
    results: Vec<Match>,
}

#[derive(Deserialize)]
struct Match {
    id: String,
    tier: String,
    duration: Option<f64>,
    #[serde(default)]
    title: String,
    #[serde(default)]
    artists: Vec<String>,
}

fn match_track(matches: Search, query: &SearchQuery, requested_ms: u64) -> Option<String> {
    matches
        .results
        .into_iter()
        .enumerate()
        .filter_map(|(index, item)| {
            let exact = item.tier == "exact";
            if !(exact || item.tier == "likely") || !valid_track_id(&item.id) {
                return None;
            }
            let artist_matches = query
                .credits
                .iter()
                .filter(|expected| {
                    item.artists
                        .iter()
                        .any(|artist| same_name(catalog_artist(artist), expected))
                })
                .count();
            let extra_seconds = item
                .duration
                .map(|length| requested_ms as f64 / 1000.0 - length);
            let strict = exact
                && (requested_ms == 0 || extra_seconds.is_some_and(|extra| extra.abs() <= 2.0));
            let same_title = same_name(&query.title, &item.title);
            // Music videos can include a short intro or outro. Require the title and every
            // credit to match the catalog before accepting the longer timeline.
            let padded_video = query.is_video
                && requested_ms > 0
                && extra_seconds
                    .is_some_and(|extra| extra > 2.0 && extra <= MAX_VIDEO_PADDING_SECS)
                && same_title
                && artist_matches == query.credits.len();
            (strict || padded_video).then_some((
                (same_title, artist_matches, strict, Reverse(index)),
                item.id,
            ))
        })
        .max_by_key(|(rank, _)| *rank)
        .map(|(_, id)| id)
}

fn valid_track_id(id: &str) -> bool {
    id.len() == 22 && id.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

fn match_long_video(matches: Search, query: &SearchQuery, requested_ms: u64) -> Option<String> {
    matches
        .results
        .into_iter()
        .find(|item| {
            query.is_video
                && item.tier == "exact"
                && valid_track_id(&item.id)
                && item.duration.is_some_and(|duration| {
                    duration > 0.0
                        && requested_ms as f64 / 1000.0 - duration > MAX_VIDEO_PADDING_SECS
                })
                && same_name(&query.title, &item.title)
                && query.credits.len() == item.artists.len()
                && query.credits.iter().all(|expected| {
                    item.artists
                        .iter()
                        .any(|artist| same_name(catalog_artist(artist), expected))
                })
        })
        .map(|item| item.id)
}

#[derive(Deserialize)]
struct Payload {
    source: String,
    #[serde(rename = "Type")]
    kind: String,
    #[serde(rename = "Content", alias = "Lines")]
    content: Vec<serde_json::Value>,
    #[serde(rename = "UploadAttribution")]
    attribution: Option<Attribution>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Attribution {
    uploader: Credit,
    maker: Option<Credit>,
}

fn parse_lyrics(payload: Payload) -> std::result::Result<Lyrics, LookupError> {
    let sync = match payload.kind.as_str() {
        "Syllable" => Sync::Syllable,
        "Line" => Sync::Line,
        "Static" => Sync::Static,
        _ => return Err(LookupError::NotFound),
    };

    let mut lines: Vec<_> = payload
        .content
        .iter()
        .filter_map(|entry| match sync {
            Sync::Syllable => syllable_line(entry.get("Lead")?),
            Sync::Line | Sync::Static => {
                let text = entry
                    .as_str()
                    .or_else(|| entry.get("Text")?.as_str())?
                    .trim();
                if text.is_empty() {
                    return None;
                }
                let start = if sync == Sync::Static {
                    0.0
                } else {
                    seconds(entry, "StartTime")?
                };
                let end = seconds(entry, "EndTime")
                    .filter(|end| *end > start)
                    .unwrap_or(f64::INFINITY);
                Some(Line {
                    text: text.to_owned(),
                    start,
                    end,
                    segments: Vec::new(),
                })
            }
        })
        .collect();
    if lines.is_empty() {
        return Err(LookupError::NotFound);
    }
    if sync != Sync::Static {
        lines.sort_by(|a, b| a.start.total_cmp(&b.start));
        for i in 0..lines.len().saturating_sub(1) {
            if lines[i].end.is_infinite() {
                lines[i].end = lines[i + 1].start;
            }
        }
    }

    let community = payload.source == "spicy_lyrics";
    let provider = match payload.source.as_str() {
        "spicy_lyrics" => "Spicy Lyrics",
        "apple_music" => "Apple Music",
        "spotify" => "Spotify",
        _ => return Err(LookupError::Unavailable),
    }
    .to_owned();
    let (uploader, maker) = if community {
        let credits = payload.attribution.ok_or(LookupError::Unavailable)?;
        if credits.uploader.username.trim().is_empty() {
            return Err(LookupError::Unavailable);
        }
        let maker = credits
            .maker
            .filter(|credit| !credit.username.trim().is_empty());
        (Some(credits.uploader), maker)
    } else {
        (None, None)
    };
    Ok(Lyrics {
        sync,
        lines,
        provider,
        uploader,
        maker,
        video_text_only: false,
    })
}

fn seconds(value: &serde_json::Value, field: &str) -> Option<f64> {
    value
        .get(field)?
        .as_f64()
        .filter(|time| time.is_finite() && *time >= 0.0)
}

fn syllable_line(lead: &serde_json::Value) -> Option<Line> {
    let mut text = String::new();
    let mut segments = Vec::new();
    let mut join_next = false;
    let mut last_end: Option<f64> = None;
    let mut utf16_end = 0;
    for part in lead.get("Syllables")?.as_array()? {
        let Some(word) = part
            .get("Text")
            .and_then(|text| text.as_str())
            .map(str::trim)
            .filter(|word| !word.is_empty())
        else {
            continue;
        };
        let Some(start) = seconds(part, "StartTime") else {
            continue;
        };
        if !join_next && !text.is_empty() {
            text.push(' ');
            utf16_end += 1;
        }
        text.push_str(word);
        utf16_end += word.encode_utf16().count() as u32;
        let end = seconds(part, "EndTime").filter(|time| *time > start);
        segments.push(Segment {
            start,
            end: end.unwrap_or(start),
            utf16_end,
        });
        join_next = part
            .get("IsPartOfWord")
            .and_then(|part| part.as_bool())
            .unwrap_or(false);
        last_end = end.or(last_end);
    }
    let start = seconds(lead, "StartTime").unwrap_or(segments.first()?.start);
    let end = seconds(lead, "EndTime")
        .or(last_end)
        .filter(|end| *end > start)
        .unwrap_or(f64::INFINITY);
    for index in 0..segments.len() {
        if segments[index].end <= segments[index].start {
            let fallback = segments.get(index + 1).map_or(end, |next| next.start);
            segments[index].end = fallback.min(segments[index].start + 1.2);
        }
    }
    Some(Line {
        text,
        start,
        end,
        segments,
    })
}

fn url_encode(text: &str) -> String {
    let mut encoded = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            use std::fmt::Write;
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

struct Handle(*mut c_void);

impl Handle {
    fn new(value: *mut c_void) -> std::result::Result<Self, LookupError> {
        if value.is_null() {
            Err(LookupError::Unavailable)
        } else {
            Ok(Self(value))
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

fn is_valid_hostname(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

struct Api {
    connection: Handle,
    _session: Handle,
    headers: Vec<u16>,
}

impl Api {
    fn endpoint_config() -> std::result::Result<(String, String), LookupError> {
        let proxy_host = std::env::var("DYNAMIC_TASKBAR_LYRICS_PROXY_HOST")
            .or_else(|_| std::env::var("DOCKPLUS_LYRICS_PROXY_HOST"));
        if let Ok(host) = proxy_host {
            let host = host.trim();
            if !is_valid_hostname(host) {
                return Err(LookupError::NotConfigured);
            }
            Ok((host.to_owned(), "Accept: application/json\r\n".to_owned()))
        } else {
            let key =
                std::env::var("SPICY_LYRICS_SECRET_KEY").map_err(|_| LookupError::NotConfigured)?;
            let key = key.trim();
            if !key.starts_with("sl_sk_")
                || !key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            {
                return Err(LookupError::NotConfigured);
            }
            Ok((
                "api.spicylyrics.org".to_owned(),
                format!("Accept: application/json\r\nAuthorization: Bearer {key}\r\n"),
            ))
        }
    }

    fn is_configured() -> bool {
        Self::endpoint_config().is_ok()
    }

    fn open() -> std::result::Result<Self, LookupError> {
        let (host, headers) = Self::endpoint_config()?;
        let host: Vec<_> = host.encode_utf16().chain([0]).collect();
        let headers = headers.encode_utf16().collect();
        unsafe {
            let session = Handle::new(WinHttpOpen(
                w!("DynamicTaskbar/0.1"),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            ))?;
            WinHttpSetTimeouts(session.0, 2500, 2500, 2500, 3500)
                .map_err(|_| LookupError::Unavailable)?;
            let connection = Handle::new(WinHttpConnect(session.0, PCWSTR(host.as_ptr()), 443, 0))?;
            Ok(Self {
                connection,
                _session: session,
                headers,
            })
        }
    }

    fn find(
        &self,
        track: &Track,
        req_id: u64,
        cancel: &LookupCancel,
    ) -> std::result::Result<Lyrics, LookupError> {
        let queries = track.queries();
        for query in &queries {
            if cancel.should_stop(req_id) {
                return Err(LookupError::NotFound);
            }
            let matches = self.get::<Search>(&track.search_path(query, true))?;
            if let Some(id) = match_track(matches, query, track.duration_ms) {
                match self.fetch_lyrics(&id) {
                    Err(LookupError::NotFound) => continue,
                    result => return result,
                }
            }
        }
        if !cancel.should_stop(req_id) {
            if let Some(query) = queries
                .iter()
                .find(|query| query.is_video && track.duration_ms > 0)
            {
                let matches = self.get::<Search>(&track.search_path(query, false))?;
                if let Some(id) = match_long_video(matches, query, track.duration_ms) {
                    let mut lyrics = self.fetch_lyrics(&id)?;
                    lyrics.sync = Sync::Static;
                    lyrics.video_text_only = true;
                    return Ok(lyrics);
                }
            }
        }
        Err(LookupError::NotFound)
    }

    fn fetch_lyrics(&self, id: &str) -> std::result::Result<Lyrics, LookupError> {
        self.get::<Payload>(&format!("/v1/lyrics/{id}"))
            .and_then(parse_lyrics)
    }

    fn get<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
    ) -> std::result::Result<T, LookupError> {
        let bytes = winhttp_get_bytes(&self.connection, path, &self.headers, true)?;
        serde_json::from_slice::<Envelope<T>>(&bytes)
            .map(|response| response.body)
            .map_err(|_| LookupError::Unavailable)
    }
}

fn winhttp_get_bytes(
    connection: &Handle,
    path: &str,
    headers: &[u16],
    disable_redirects: bool,
) -> std::result::Result<Vec<u8>, LookupError> {
    let path: Vec<_> = path.encode_utf16().chain([0]).collect();
    unsafe {
        let request = Handle::new(WinHttpOpenRequest(
            connection.0,
            w!("GET"),
            PCWSTR(path.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            ptr::null(),
            WINHTTP_FLAG_SECURE,
        ))?;
        let mut disable_flags = WINHTTP_DISABLE_COOKIES;
        if disable_redirects {
            disable_flags |= WINHTTP_DISABLE_REDIRECTS;
        }
        let disabled = disable_flags.to_ne_bytes();
        WinHttpSetOption(
            Some(request.0),
            WINHTTP_OPTION_DISABLE_FEATURE,
            Some(&disabled),
        )
        .map_err(|_| LookupError::Unavailable)?;
        WinHttpSendRequest(request.0, Some(headers), None, 0, 0, 0)
            .and_then(|_| WinHttpReceiveResponse(request.0, ptr::null_mut()))
            .map_err(|_| LookupError::Unavailable)?;

        let mut status = 0u32;
        let mut count = size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&mut status as *mut u32).cast()),
            &mut count,
            ptr::null_mut(),
        )
        .map_err(|_| LookupError::Unavailable)?;
        match status {
            200 => {}
            401 | 403 => return Err(LookupError::AccessDenied),
            404 => return Err(LookupError::NotFound),
            429 => return Err(LookupError::RateLimited),
            _ => return Err(LookupError::Unavailable),
        }

        let mut bytes = Vec::new();
        let mut buffer = [0u8; 8192];
        loop {
            let mut read = 0;
            WinHttpReadData(
                request.0,
                buffer.as_mut_ptr().cast(),
                buffer.len() as u32,
                &mut read,
            )
            .map_err(|_| LookupError::Unavailable)?;
            if read == 0 {
                break;
            }
            if bytes.len() + read as usize > 2 * 1024 * 1024 {
                return Err(LookupError::Unavailable);
            }
            bytes.extend_from_slice(&buffer[..read as usize]);
        }
        Ok(bytes)
    }
}

pub(crate) fn fetch_discord_avatar(path: &str) -> Option<Vec<u8>> {
    unsafe {
        let session = Handle::new(WinHttpOpen(
            w!("DynamicTaskbar/0.1"), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(), PCWSTR::null(), 0,
        )).ok()?;
        WinHttpSetTimeouts(session.0, 1500, 1500, 1500, 2000).ok()?;
        let connection = Handle::new(WinHttpConnect(session.0, w!("cdn.discordapp.com"), 443, 0)).ok()?;
        let bytes = winhttp_get_bytes(&connection, path, &[], true).ok()?;
        (bytes.len() <= 128 * 1024).then_some(bytes)
    }
}

const DEFAULT_LYRICSPLUS_HOST: &str = "lyricsplus.prjktla.my.id";

#[derive(Deserialize)]
struct LyricsPlusPayload {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    metadata: Option<LyricsPlusMetadata>,
    #[serde(default)]
    lyrics: Vec<LyricsPlusLine>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LyricsPlusMetadata {
    #[serde(default)]
    source: String,
    #[serde(default)]
    total_duration: Option<serde_json::Value>,
    #[serde(default)]
    song_writers: Vec<String>,
    #[serde(default, alias = "trackName", alias = "songName")]
    title: Option<String>,
    #[serde(default, alias = "artistName")]
    artist: Option<String>,
    #[serde(default, alias = "albumName")]
    album: Option<String>,
}

#[derive(Deserialize)]
struct LyricsPlusLine {
    #[serde(default)]
    time: Option<f64>,
    #[serde(default)]
    duration: Option<f64>,
    #[serde(default)]
    text: String,
    #[serde(default)]
    syllabus: Vec<LyricsPlusSyllable>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LyricsPlusSyllable {
    #[serde(default)]
    time: Option<f64>,
    #[serde(default)]
    duration: Option<f64>,
    #[serde(default)]
    text: String,
    #[serde(default)]
    is_background: bool,
}

struct LyricsPlusApi {
    connection: Handle,
    _session: Handle,
    headers: Vec<u16>,
}

impl LyricsPlusApi {
    fn open() -> std::result::Result<Self, LookupError> {
        let host = std::env::var("DYNAMIC_TASKBAR_LYRICSPLUS_HOST")
            .ok()
            .map(|h| h.trim().to_owned())
            .filter(|h| is_valid_hostname(h))
            .unwrap_or_else(|| DEFAULT_LYRICSPLUS_HOST.to_owned());
        let host: Vec<u16> = host.encode_utf16().chain([0]).collect();
        let headers = "Accept: application/json\r\n".encode_utf16().collect();
        unsafe {
            let session = Handle::new(WinHttpOpen(
                w!("DynamicTaskbar/0.1 (https://github.com/Qu4nh/Dynamic-Taskbar)"),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            ))?;
            WinHttpSetTimeouts(session.0, 2500, 2500, 2500, 3500)
                .map_err(|_| LookupError::Unavailable)?;
            let connection = Handle::new(WinHttpConnect(
                session.0,
                PCWSTR(host.as_ptr()),
                443,
                0,
            ))?;
            Ok(Self {
                connection,
                _session: session,
                headers,
            })
        }
    }

    fn find(
        &self,
        track: &Track,
        req_id: u64,
        cancel: &LookupCancel,
    ) -> std::result::Result<Lyrics, LookupError> {
        let queries = track.queries();
        let Some(q0) = queries.first() else {
            return Err(LookupError::NotFound);
        };
        let q0_include_dur = !q0.is_video && track.duration_ms > 0;
        let mut candidates: Vec<(&SearchQuery, &str, bool)> = Vec::with_capacity(2);
        candidates.push((q0, q0.artist.as_str(), q0_include_dur));
        if q0.credits.len() > 1 && q0.artist != q0.credits[0] {
            candidates.push((q0, q0.credits[0].as_str(), false));
        } else if let Some(q1) = queries.get(1) {
            candidates.push((q1, q1.artist.as_str(), false));
        } else if q0_include_dur {
            candidates.push((q0, q0.artist.as_str(), false));
        }

        let dur_secs = (track.duration_ms as f64 / 1000.0).round() as u64;
        let mut best: Option<Lyrics> = None;
        let mut last_err: Option<LookupError> = None;

        for (query, artist, include_dur) in candidates {
            if cancel.should_stop(req_id) {
                break;
            }
            if best.is_some()
                && query.title == q0.title
                && artist == q0.artist
                && !include_dur
            {
                continue;
            }
            let mut path = format!(
                "/v2/lyrics/get?title={}&artist={}&source=apple,lyricsplus,musixmatch-word,spotify",
                url_encode(&query.title),
                url_encode(artist)
            );
            if !track.album.is_empty() {
                path.push_str(&format!("&album={}", url_encode(&track.album)));
            }
            if include_dur && dur_secs > 0 {
                path.push_str(&format!("&duration={dur_secs}"));
            }
            let bytes = match winhttp_get_bytes(&self.connection, &path, &self.headers, false) {
                Ok(b) => b,
                Err(LookupError::NotFound) => continue,
                Err(err) => {
                    last_err = Some(err);
                    continue;
                }
            };
            let Ok(payload) = serde_json::from_slice::<LyricsPlusPayload>(&bytes) else {
                last_err = Some(LookupError::Unavailable);
                continue;
            };
            if let Some(parsed) = parse_lyricsplus_payload(payload, query, track) {
                if parsed.sync == Sync::Syllable {
                    return Ok(parsed);
                }
                best = Some(prefer_lyrics(best, parsed));
            }
        }

        best.ok_or_else(|| last_err.unwrap_or(LookupError::NotFound))
    }
}

fn parse_total_duration_secs(val: &serde_json::Value) -> Option<f64> {
    if let Some(num) = val.as_f64().filter(|n| n.is_finite() && *n > 0.0) {
        return Some(if num > 1000.0 { num / 1000.0 } else { num });
    }
    let s = val.as_str()?.trim();
    if s.is_empty() {
        return None;
    }
    let parts: Vec<&str> = s.split(':').collect();
    match parts.as_slice() {
        [secs] => secs.parse::<f64>().ok().filter(|v| v.is_finite() && *v > 0.0),
        [mins, secs] => {
            let m: f64 = mins.parse().ok()?;
            let sec: f64 = secs.parse().ok()?;
            Some(m * 60.0 + sec).filter(|v| v.is_finite() && *v > 0.0)
        }
        [hours, mins, secs] => {
            let h: f64 = hours.parse().ok()?;
            let m: f64 = mins.parse().ok()?;
            let sec: f64 = secs.parse().ok()?;
            Some(h * 3600.0 + m * 60.0 + sec).filter(|v| v.is_finite() && *v > 0.0)
        }
        _ => None,
    }
}

fn lyricsplus_provider_name(raw_source: &str) -> String {
    let lower = raw_source.trim().to_ascii_lowercase();
    if lower.contains("apple") {
        "Apple Music".into()
    } else if lower.contains("musixmatch") {
        "Musixmatch".into()
    } else if lower.contains("spotify") {
        "Spotify".into()
    } else if lower.contains("qq") {
        "QQ Music".into()
    } else if !raw_source.trim().is_empty() {
        raw_source.trim().to_owned()
    } else {
        "LyricsPlus".into()
    }
}

fn is_leading_credit_line(text: &str, start_secs: f64, writers: &[String], source: &str) -> bool {
    if start_secs >= 12.0 {
        return false;
    }
    let slash_credits = text.matches('/').count() >= 2;
    let colon_credit = text.contains("Lyrics by")
        || text.contains("Composed by")
        || text.contains("Written by")
        || text.starts_with("作词")
        || text.starts_with("作曲");
    let mentions_writer = writers.len() >= 2
        && writers
            .iter()
            .filter(|w| !w.trim().is_empty() && text.contains(w.trim()))
            .count()
            >= 2;
    slash_credits || colon_credit || (source.contains("QQ") && mentions_writer)
}

fn build_lyricsplus_syllable_line(
    item: &LyricsPlusLine,
    fallback_start: f64,
    fallback_end: f64,
) -> Option<Line> {
    let mut text = String::new();
    let mut segments: Vec<Segment> = Vec::new();
    let mut pending_space = false;
    let mut utf16_end = 0u32;

    for syl in &item.syllabus {
        if syl.is_background {
            continue;
        }
        let has_leading_ws = syl.text.chars().next().is_some_and(char::is_whitespace);
        let has_trailing_ws = syl.text.chars().last().is_some_and(char::is_whitespace);
        let core = normalize_text(&syl.text);
        if core.is_empty() {
            if !text.is_empty() && (has_leading_ws || has_trailing_ws) {
                pending_space = true;
            }
            continue;
        }
        let seg_start = syl
            .time
            .filter(|t| t.is_finite() && *t >= 0.0)
            .map_or(fallback_start, |ms| ms / 1000.0);
        let dur_secs = syl
            .duration
            .filter(|d| d.is_finite() && *d > 0.0)
            .map_or(0.0, |ms| ms / 1000.0);

        if (pending_space || has_leading_ws) && !text.is_empty() {
            text.push(' ');
            utf16_end += 1;
        }
        text.push_str(&core);
        utf16_end += core.encode_utf16().count() as u32;
        segments.push(Segment {
            start: seg_start,
            end: seg_start + dur_secs,
            utf16_end,
        });
        pending_space = has_trailing_ws;
    }

    if text.is_empty() || segments.is_empty() {
        return None;
    }
    let start = if fallback_start.is_finite() {
        fallback_start.min(segments[0].start)
    } else {
        segments[0].start
    };
    let last_seg_end = segments.last().map_or(f64::INFINITY, |s| s.end);
    let end = if fallback_end.is_finite() && fallback_end > start {
        fallback_end.max(last_seg_end)
    } else if last_seg_end.is_finite() && last_seg_end > start {
        last_seg_end
    } else {
        f64::INFINITY
    };

    for i in 0..segments.len() {
        if segments[i].end <= segments[i].start {
            let next_start = segments.get(i + 1).map_or(end, |s| s.start);
            segments[i].end = next_start.min(segments[i].start + 1.2);
        }
    }

    Some(Line {
        text,
        start,
        end,
        segments,
    })
}

fn parse_lyricsplus_payload(
    payload: LyricsPlusPayload,
    query: &SearchQuery,
    track: &Track,
) -> Option<Lyrics> {
    if payload.lyrics.is_empty() {
        return None;
    }

    if let Some(meta) = payload.metadata.as_ref() {
        let meta_title = meta.title.as_deref().map(normalize_text).unwrap_or_default();
        let meta_artist = meta.artist.as_deref().map(normalize_text).unwrap_or_default();
        let meta_album = meta.album.as_deref().map(normalize_text).unwrap_or_default();

        let q_ver = version_signature(&query.title);
        let m_ver = version_signature(&meta_title)
            | if q_ver == 0 {
                album_version_signature(&meta_album) & SLOWED_REMIX_LIVE_COVER_MASK
            } else {
                0
            };
        if q_ver != m_ver && (!meta_title.is_empty() || m_ver != 0) {
            return None;
        }
        if !meta_title.is_empty()
            && titles_match_score(&query.title, &meta_title, &meta_artist).is_none()
        {
            return None;
        }
        if !meta_artist.is_empty() && !query.credits.is_empty() {
            let cand_credits = artist_credits(&meta_artist);
            if !query
                .credits
                .iter()
                .any(|exp| cand_credits.iter().any(|cand| credit_matches(exp, cand)))
            {
                return None;
            }
        }
    }

    let req_secs = track.duration_ms as f64 / 1000.0;
    let total_dur = payload
        .metadata
        .as_ref()
        .and_then(|m| m.total_duration.as_ref())
        .and_then(parse_total_duration_secs);
    let mut force_static_video = false;
    if req_secs > 0.0 {
        if let Some(dur) = total_dur {
            let delta = req_secs - dur;
            let abs_delta = delta.abs();
            let allow_video_slack = query.is_video || track.album.is_empty();
            if !allow_video_slack {
                if abs_delta > 4.5 {
                    return None;
                }
            } else if (-5.0..=14.0).contains(&delta) {
                // Duration matches cleanly within video tolerance.
            } else if delta > 14.0 && delta <= 120.0 {
                force_static_video = true;
            } else {
                return None;
            }
        }
    }

    let raw_source = payload
        .metadata
        .as_ref()
        .map_or("", |m| m.source.as_str());
    let provider = lyricsplus_provider_name(raw_source);
    let writers = payload
        .metadata
        .as_ref()
        .map_or(&[][..], |m| m.song_writers.as_slice());

    let mut lines: Vec<Line> = Vec::with_capacity(payload.lyrics.len());
    let mut has_syllables = false;

    for (idx, item) in payload.lyrics.iter().enumerate() {
        let start = item
            .time
            .filter(|t| t.is_finite() && *t >= 0.0)
            .map_or(0.0, |ms| ms / 1000.0);
        let dur_secs = item
            .duration
            .filter(|d| d.is_finite() && *d > 0.0)
            .map(|ms| ms / 1000.0);
        let end = dur_secs.map_or(f64::INFINITY, |d| start + d);

        let candidate_line = if !force_static_video && !item.syllabus.is_empty() {
            build_lyricsplus_syllable_line(item, start, end)
        } else {
            None
        };

        if let Some(line) = candidate_line {
            if idx == 0 && is_leading_credit_line(&line.text, line.start, writers, &provider) {
                continue;
            }
            if !line.segments.is_empty() {
                has_syllables = true;
            }
            lines.push(line);
        } else {
            let text = normalize_text(&item.text);
            if text.is_empty() {
                continue;
            }
            if idx == 0 && is_leading_credit_line(&text, start, writers, &provider) {
                continue;
            }
            lines.push(Line {
                text,
                start,
                end,
                segments: Vec::new(),
            });
        }
    }

    if lines.is_empty() {
        return None;
    }

    let static_kind = force_static_video || payload.kind.eq_ignore_ascii_case("Static");
    if !static_kind {
        lines.sort_by(|a, b| a.start.total_cmp(&b.start));
        for i in 0..lines.len().saturating_sub(1) {
            if lines[i].end.is_infinite() {
                lines[i].end = lines[i + 1].start;
            }
        }
        if total_dur.is_none()
            && req_secs > 0.0
            && lines.last().is_some_and(|l| l.start > req_secs + 12.0)
        {
            return None;
        }
    }

    let multi_seg_lines = lines.iter().filter(|l| l.segments.len() >= 2).count();
    if !static_kind
        && has_syllables
        && (payload.kind.eq_ignore_ascii_case("Line")
            || (multi_seg_lines == 0 && lines.iter().any(|l| l.text.contains(' '))))
    {
        for line in &mut lines {
            line.segments.clear();
        }
        has_syllables = false;
    }

    let sync = if static_kind {
        Sync::Static
    } else if has_syllables {
        Sync::Syllable
    } else {
        Sync::Line
    };

    Some(Lyrics {
        sync,
        lines,
        provider,
        uploader: None,
        maker: None,
        video_text_only: force_static_video,
    })
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LrclibRecord {
    #[serde(default)]
    track_name: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    artist_name: String,
    #[serde(default)]
    album_name: String,
    #[serde(default)]
    duration: f64,
    #[serde(default)]
    instrumental: bool,
    synced_lyrics: Option<String>,
    plain_lyrics: Option<String>,
}

struct LrclibApi {
    connection: Handle,
    _session: Handle,
    headers: Vec<u16>,
}

fn lrclib_exact_get_path(track: &Track, query: &SearchQuery) -> Option<String> {
    if query.is_video
        || track.duration_ms == 0
        || query.title.trim().is_empty()
        || query.artist.trim().is_empty()
    {
        return None;
    }
    let dur_secs = (track.duration_ms as f64 / 1000.0).round() as u64;
    if dur_secs == 0 {
        return None;
    }
    let mut path = format!(
        "/api/get?track_name={}&artist_name={}&duration={dur_secs}",
        url_encode(&query.title),
        url_encode(&query.artist)
    );
    if !track.album.is_empty() {
        path.push_str(&format!("&album_name={}", url_encode(&track.album)));
    }
    Some(path)
}

fn lrclib_search_paths(queries: &[SearchQuery]) -> Vec<String> {
    let mut paths = Vec::new();
    let mut push_path = |path: String| {
        if paths.len() < 3 && !paths.contains(&path) {
            paths.push(path);
        }
    };
    let Some(q0) = queries.first() else {
        return paths;
    };
    push_path(format!(
        "/api/search?track_name={}&artist_name={}",
        url_encode(&q0.title),
        url_encode(&q0.artist)
    ));
    if q0.credits.len() > 1 && q0.artist != q0.credits[0] {
        push_path(format!(
            "/api/search?track_name={}&artist_name={}",
            url_encode(&q0.title),
            url_encode(&q0.credits[0])
        ));
    } else if let Some(q1) = queries.get(1) {
        push_path(format!(
            "/api/search?track_name={}&artist_name={}",
            url_encode(&q1.title),
            url_encode(&q1.artist)
        ));
    }
    let kw = if let Some(lead) = q0.credits.first() {
        format!("{} {}", q0.title, lead)
    } else {
        q0.title.clone()
    };
    push_path(format!("/api/search?q={}", url_encode(&kw)));
    paths
}

impl LrclibApi {
    fn open() -> std::result::Result<Self, LookupError> {
        let headers = "Accept: application/json\r\n".encode_utf16().collect();
        unsafe {
            let session = Handle::new(WinHttpOpen(
                w!("DynamicTaskbar/0.1 (https://github.com/Qu4nh/Dynamic-Taskbar)"),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            ))?;
            WinHttpSetTimeouts(session.0, 2500, 2500, 2500, 3500)
                .map_err(|_| LookupError::Unavailable)?;
            let connection = Handle::new(WinHttpConnect(
                session.0,
                w!("lrclib.net"),
                443,
                0,
            ))?;
            Ok(Self {
                connection,
                _session: session,
                headers,
            })
        }
    }

    fn find(
        &self,
        track: &Track,
        req_id: u64,
        cancel: &LookupCancel,
    ) -> std::result::Result<Lyrics, LookupError> {
        let queries = track.queries();
        let mut best: Option<(i32, Lyrics)> = None;
        let mut last_err: Option<LookupError> = None;

        if let Some(q0) = queries.first() {
            if let Some(exact_path) = lrclib_exact_get_path(track, q0) {
                if !cancel.should_stop(req_id) {
                    match winhttp_get_bytes(&self.connection, &exact_path, &self.headers, false) {
                        Ok(bytes) => {
                            if let Ok(record) = serde_json::from_slice::<LrclibRecord>(&bytes) {
                                if let Some((score, lyrics)) = queries
                                    .iter()
                                    .filter_map(|query| {
                                        score_lrclib_candidate(&record, query, track)
                                    })
                                    .max_by_key(|(score, _)| *score)
                                {
                                    if lyrics.sync == Sync::Syllable
                                        || (lyrics.sync == Sync::Line && score >= 260)
                                    {
                                        return Ok(lyrics);
                                    }
                                    best = Some((score, lyrics));
                                }
                            } else {
                                last_err = Some(LookupError::Unavailable);
                            }
                        }
                        Err(LookupError::NotFound) => {}
                        Err(err) => {
                            last_err = Some(err);
                        }
                    }
                }
            }
        }

        for path in lrclib_search_paths(&queries) {
            if cancel.should_stop(req_id) {
                break;
            }
            let bytes = match winhttp_get_bytes(&self.connection, &path, &self.headers, false) {
                Ok(b) => b,
                Err(LookupError::NotFound) => continue,
                Err(err) => {
                    last_err = Some(err);
                    continue;
                }
            };
            let Ok(records) = serde_json::from_slice::<Vec<LrclibRecord>>(&bytes) else {
                last_err = Some(LookupError::Unavailable);
                continue;
            };
            for record in &records {
                let candidate = queries
                    .iter()
                    .filter_map(|query| score_lrclib_candidate(record, query, track))
                    .max_by_key(|(score, _)| *score);
                if let Some((score, lyrics)) = candidate {
                    let replace = best
                        .as_ref()
                        .is_none_or(|(best_score, _)| score > *best_score);
                    if replace {
                        best = Some((score, lyrics));
                    }
                }
            }
            if best.as_ref().is_some_and(|(score, lyr)| {
                *score >= 260 && matches!(lyr.sync, Sync::Syllable | Sync::Line)
            }) {
                return Ok(best.unwrap().1);
            }
        }

        if let Some((_, lyrics)) = best {
            Ok(lyrics)
        } else {
            Err(last_err.unwrap_or(LookupError::NotFound))
        }
    }
}

const VER_LIVE: u16 = 1 << 0;
const VER_REMIX: u16 = 1 << 1;
const VER_REMAKE: u16 = 1 << 2;
const VER_COVER: u16 = 1 << 3;
const VER_ACOUSTIC: u16 = 1 << 4;
const VER_INSTRUMENTAL: u16 = 1 << 5;
const VER_DEMO: u16 = 1 << 6;
const VER_KARAOKE: u16 = 1 << 7;
const VER_SLOWED: u16 = 1 << 8;
const VER_SPED: u16 = 1 << 9;
const VER_NIGHTCORE: u16 = 1 << 10;
const VER_ACAPELLA: u16 = 1 << 11;
const SLOWED_REMIX_LIVE_COVER_MASK: u16 = VER_LIVE
    | VER_REMIX
    | VER_REMAKE
    | VER_COVER
    | VER_ACOUSTIC
    | VER_INSTRUMENTAL
    | VER_KARAOKE
    | VER_SLOWED
    | VER_SPED
    | VER_NIGHTCORE
    | VER_ACAPELLA;

fn version_signature(text: &str) -> u16 {
    let mut mask = 0u16;
    for word in text.split(|c: char| !c.is_alphanumeric()) {
        match word.to_ascii_lowercase().as_str() {
            "live" => mask |= VER_LIVE,
            "remix" | "mashup" => mask |= VER_REMIX,
            "remake" => mask |= VER_REMAKE,
            "cover" => mask |= VER_COVER,
            "acoustic" | "unplugged" => mask |= VER_ACOUSTIC,
            "instrumental" => mask |= VER_INSTRUMENTAL,
            "demo" => mask |= VER_DEMO,
            "karaoke" => mask |= VER_KARAOKE,
            "slowed" => mask |= VER_SLOWED,
            "sped" => mask |= VER_SPED,
            "nightcore" => mask |= VER_NIGHTCORE,
            "acapella" | "acappella" => mask |= VER_ACAPELLA,
            _ => {}
        }
    }
    mask
}

fn album_version_signature(album: &str) -> u16 {
    let mut mask = 0u16;
    for word in album.split(|c: char| !c.is_alphanumeric()) {
        match word.to_ascii_lowercase().as_str() {
            "remix" | "mashup" => mask |= VER_REMIX,
            "remake" => mask |= VER_REMAKE,
            "acoustic" | "unplugged" => mask |= VER_ACOUSTIC,
            "instrumental" => mask |= VER_INSTRUMENTAL,
            "karaoke" => mask |= VER_KARAOKE,
            "slowed" => mask |= VER_SLOWED,
            "sped" => mask |= VER_SPED,
            "nightcore" => mask |= VER_NIGHTCORE,
            "acapella" | "acappella" => mask |= VER_ACAPELLA,
            _ => {}
        }
    }
    if let Some((_, label)) = bracket_suffix(album.trim()) {
        mask |= version_signature(label);
    }
    if let Some((_, tail)) = album.rsplit_once(" - ") {
        mask |= version_signature(tail);
    }
    mask
}

fn is_benign_edition_label(label: &str) -> bool {
    if version_signature(label) != 0 {
        return false;
    }
    matches!(
        label.trim().to_ascii_lowercase().as_str(),
        "explicit"
            | "clean"
            | "album version"
            | "single version"
            | "bonus track"
            | "deluxe"
            | "deluxe edition"
            | "original"
            | "original mix"
    )
}

fn clean_comparable_title(title: &str) -> String {
    let normalized = normalize_text(title);
    let (mut cur, _) = strip_video_labels(&normalized);
    cur = strip_credit_brackets(cur);
    loop {
        if let Some((base, label)) = bracket_suffix(cur) {
            if !base.trim().is_empty()
                && (is_credit_noise(label)
                    || is_video_label(label)
                    || bracket_featured_credit(label).is_some()
                    || is_remaster_label(label)
                    || is_benign_edition_label(label))
            {
                cur = base.trim_end();
                continue;
            }
        }
        let (base, remaster) = strip_hyphen_remaster(cur);
        if !remaster.is_empty() {
            cur = base;
            continue;
        }
        if let Some(unquoted) = unquote(cur) {
            cur = unquoted;
            continue;
        }
        break;
    }
    cur.to_owned()
}

fn unwrap_artist_prefix_title(cand_title: &str, cand_artist: &str) -> Option<String> {
    let artist_list = artist_credits(cand_artist);
    if artist_list.is_empty() {
        return None;
    }
    for sep in TITLE_SEPARATORS {
        if let Some((left, right)) = cand_title.split_once(sep) {
            let left_credits = artist_credits(left);
            if left_credits
                .iter()
                .any(|l| artist_list.iter().any(|c| credit_matches(l, c)))
            {
                return Some(clean_comparable_title(right));
            }
            let right_credits = artist_credits(right);
            if right_credits
                .iter()
                .any(|r| artist_list.iter().any(|c| credit_matches(r, c)))
            {
                return Some(clean_comparable_title(left));
            }
        }
    }
    None
}

fn credit_matches(expected: &str, cand: &str) -> bool {
    let ek = norm_key(expected);
    let ck = norm_key(cand);
    if ek.is_empty() || ck.is_empty() {
        return false;
    }
    if ek == ck {
        return true;
    }
    let ef = ascii_fold(expected);
    let cf = ascii_fold(cand);
    if ef.len() >= 2 && ef == cf {
        return true;
    }
    let strip_the = |s: &str| {
        let n = normalize_text(s);
        let body = n
            .split_once(char::is_whitespace)
            .filter(|(first, _)| first.eq_ignore_ascii_case("the"))
            .map_or(n.as_str(), |(_, rest)| rest);
        norm_key(body)
    };
    let ek_no_the = strip_the(expected);
    let ck_no_the = strip_the(cand);
    if ek_no_the.len() >= 4 && ek_no_the == ck_no_the {
        return true;
    }
    let is_channel_alias = |longer: &str, shorter: &str| {
        longer.len() >= 4
            && shorter.len() >= 3
            && longer.strip_prefix(shorter).is_some_and(|rest| {
                matches!(
                    rest,
                    "official" | "vevo" | "music" | "tv" | "topic" | "channel" | "officialchannel"
                )
            })
    };
    is_channel_alias(&ek, &ck) || is_channel_alias(&ck, &ek)
}

fn titles_match_score(query_title: &str, cand_title: &str, cand_artist: &str) -> Option<i32> {
    let clean_q = clean_comparable_title(query_title);
    let clean_c = clean_comparable_title(cand_title);
    let q_norm = norm_key(&clean_q);
    let c_norm = norm_key(&clean_c);
    let q_fold = ascii_fold(&clean_q);
    let c_fold = ascii_fold(&clean_c);
    let unwrapped = unwrap_artist_prefix_title(cand_title, cand_artist);

    if !q_norm.is_empty() && q_norm == c_norm {
        Some(100)
    } else if unwrapped
        .as_deref()
        .is_some_and(|u| !q_norm.is_empty() && norm_key(u) == q_norm)
    {
        Some(94)
    } else if q_fold.len() >= 2 && q_fold == c_fold {
        Some(88)
    } else if unwrapped
        .as_deref()
        .is_some_and(|u| q_fold.len() >= 2 && ascii_fold(u) == q_fold)
    {
        Some(84)
    } else {
        None
    }
}

fn score_lrclib_candidate(
    record: &LrclibRecord,
    query: &SearchQuery,
    track: &Track,
) -> Option<(i32, Lyrics)> {
    if record.instrumental || query.credits.is_empty() {
        return None;
    }
    let cand_title_raw = if !record.track_name.trim().is_empty() {
        record.track_name.trim()
    } else {
        record.name.trim()
    };
    let cand_title = normalize_text(cand_title_raw);
    if cand_title.is_empty() {
        return None;
    }

    let (parsed_sync, lines) = record
        .synced_lyrics
        .as_deref()
        .and_then(parse_lrc)
        .or_else(|| {
            record
                .plain_lyrics
                .as_deref()
                .and_then(parse_plain_lyrics)
                .map(|lines| (Sync::Static, lines))
        })?;

    let q_ver = version_signature(&query.title);
    let c_ver = version_signature(&cand_title)
        | if q_ver == 0 {
            album_version_signature(&record.album_name) & SLOWED_REMIX_LIVE_COVER_MASK
        } else {
            0
        };
    if q_ver != c_ver {
        return None;
    }

    let title_pts = titles_match_score(&query.title, &cand_title, &record.artist_name)?;

    let cand_credits = artist_credits(&record.artist_name);
    let matched = query
        .credits
        .iter()
        .filter(|exp| cand_credits.iter().any(|cand| credit_matches(exp, cand)))
        .count();
    if matched == 0 {
        return None;
    }
    let lead_matched = cand_credits
        .iter()
        .any(|cand| credit_matches(&query.credits[0], cand));
    let artist_pts = if matched == query.credits.len() {
        if cand_credits.len() == query.credits.len() {
            85
        } else {
            76
        }
    } else if lead_matched {
        68
    } else {
        52
    };

    let req_secs = track.duration_ms as f64 / 1000.0;
    let has_dur = req_secs > 0.0 && record.duration > 0.0;
    let delta = req_secs - record.duration;
    let abs_delta = delta.abs();
    let allow_video_slack = query.is_video || track.album.is_empty();
    let (dur_pts, force_static_video) = if !has_dur {
        (25, false)
    } else if abs_delta <= 2.5 {
        (60 - (abs_delta * 3.0) as i32, false)
    } else if abs_delta <= 4.5 {
        (45 - (abs_delta * 3.0) as i32, false)
    } else if allow_video_slack && (-5.0..=14.0).contains(&delta) {
        (28 - (abs_delta as i32), false)
    } else if allow_video_slack && delta > 14.0 && delta <= 120.0 {
        (10, true)
    } else {
        return None;
    };

    let sync = if force_static_video {
        Sync::Static
    } else {
        parsed_sync
    };
    let sync_pts = match sync {
        Sync::Syllable => 95,
        Sync::Line => 35,
        Sync::Static => 0,
    };

    let album_pts = if !track.album.is_empty()
        && !record.album_name.is_empty()
        && (same_name(&track.album, &record.album_name)
            || (!ascii_fold(&track.album).is_empty()
                && ascii_fold(&track.album) == ascii_fold(&record.album_name)))
    {
        12
    } else {
        0
    };

    Some((
        title_pts + artist_pts + dur_pts + sync_pts + album_pts,
        Lyrics {
            sync,
            lines,
            provider: "LRCLIB".into(),
            uploader: None,
            maker: None,
            video_text_only: force_static_video,
        },
    ))
}

fn parse_lrc_timestamp(raw: &str) -> Option<f64> {
    let (min_part, rest) = raw.trim().split_once(':')?;
    if min_part.is_empty() || !min_part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mins: u64 = min_part.parse().ok()?;
    let (sec_part, frac_part) = if let Some(dot) = rest.split_once('.') {
        (dot.0, Some(dot.1))
    } else if let Some(colon) = rest.split_once(':') {
        (colon.0, Some(colon.1))
    } else {
        (rest, None)
    };
    if sec_part.is_empty() || !sec_part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let secs: u64 = sec_part.parse().ok()?;
    if secs >= 60 {
        return None;
    }
    let frac = if let Some(frac_str) = frac_part {
        if frac_str.is_empty()
            || frac_str.len() > 6
            || !frac_str.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        let val: f64 = frac_str.parse().ok()?;
        val / 10f64.powi(frac_str.len() as i32)
    } else {
        0.0
    };
    let total = mins as f64 * 60.0 + secs as f64 + frac;
    total.is_finite().then_some(total)
}

fn parse_lrc_offset(raw: &str) -> f64 {
    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(inner) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            if let Some((tag, val)) = inner.split_once(':') {
                if tag.trim().eq_ignore_ascii_case("offset") {
                    if let Ok(ms) = val.trim().parse::<i64>() {
                        return ms as f64 / 1000.0;
                    }
                }
            }
        }
    }
    0.0
}

fn parse_leading_timestamps(mut line: &str) -> (Vec<f64>, &str) {
    let mut times = Vec::new();
    loop {
        let trimmed = line.trim_start();
        let Some(after_open) = trimmed.strip_prefix('[') else {
            break;
        };
        let Some(close) = after_open.find(']') else {
            break;
        };
        let Some(time) = parse_lrc_timestamp(&after_open[..close]) else {
            break;
        };
        times.push(time);
        line = &after_open[close + 1..];
    }
    (times, line.trim())
}

fn parse_enhanced_body(
    body: &str,
    line_start: f64,
    line_end: f64,
    offset_secs: f64,
) -> Option<(String, Vec<Segment>)> {
    let mut tags: Vec<(usize, usize, f64)> = Vec::new();
    let mut scan = 0usize;
    while let Some(rel_open) = body[scan..].find('<') {
        let open = scan + rel_open;
        let Some(rel_close) = body[open + 1..].find('>') else {
            break;
        };
        let close = open + 1 + rel_close;
        if let Some(raw_time) = parse_lrc_timestamp(&body[open + 1..close]) {
            tags.push((open, close + 1, (raw_time - offset_secs).max(0.0)));
        }
        scan = close + 1;
    }
    if tags.is_empty() {
        return None;
    }

    let mut text = String::new();
    let mut segments: Vec<Segment> = Vec::new();
    let mut utf16_end = 0u32;
    let mut pending_space = false;

    let mut append_chunk = |chunk: &str, seg_start: f64| {
        if let Some(last) = segments.last_mut() {
            if last.end <= last.start && seg_start > last.start {
                last.end = seg_start;
            }
        }
        if chunk.chars().next().is_some_and(char::is_whitespace) && !text.is_empty() {
            pending_space = true;
        }
        let trailing_ws = chunk.chars().last().is_some_and(char::is_whitespace);
        let core = normalize_text(chunk);
        if !core.is_empty() {
            if pending_space && !text.is_empty() {
                text.push(' ');
                utf16_end += 1;
            }
            text.push_str(&core);
            utf16_end += core.encode_utf16().count() as u32;
            segments.push(Segment {
                start: seg_start,
                end: seg_start,
                utf16_end,
            });
            pending_space = trailing_ws;
        } else if trailing_ws && !text.is_empty() {
            pending_space = true;
        }
    };

    let first_tag = tags[0];
    if first_tag.0 > 0 {
        append_chunk(&body[..first_tag.0], line_start);
    }

    for (idx, &(_, end_pos, start_time)) in tags.iter().enumerate() {
        let next_open = tags.get(idx + 1).map_or(body.len(), |next| next.0);
        append_chunk(&body[end_pos..next_open], start_time);
    }

    for i in 0..segments.len() {
        if segments[i].end <= segments[i].start {
            let fallback = segments.get(i + 1).map_or(line_end, |next| next.start);
            segments[i].end = fallback.min(segments[i].start + 1.2);
        }
    }

    (!text.is_empty() && !segments.is_empty()).then_some((text, segments))
}

fn parse_lrc(raw: &str) -> Option<(Sync, Vec<Line>)> {
    let offset_secs = parse_lrc_offset(raw);
    let mut raw_entries: Vec<(f64, &str)> = Vec::new();
    for line in raw.lines() {
        let (times, body) = parse_leading_timestamps(line);
        for t in times {
            let start = (t - offset_secs).max(0.0);
            raw_entries.push((start, body));
        }
    }
    if raw_entries.is_empty() {
        return None;
    }
    raw_entries.sort_by(|a, b| a.0.total_cmp(&b.0));

    let mut has_syllable = false;
    let mut lines = Vec::new();
    for i in 0..raw_entries.len() {
        let (start, body) = raw_entries[i];
        let body = body.trim();
        if body.is_empty() {
            continue;
        }
        let end = raw_entries[i + 1..]
            .iter()
            .find(|(next_t, _)| *next_t > start)
            .map_or(f64::INFINITY, |(next_t, _)| *next_t);
        if let Some((text, segments)) = parse_enhanced_body(body, start, end, offset_secs) {
            has_syllable = true;
            lines.push(Line {
                text,
                start,
                end,
                segments,
            });
        } else {
            let clean = normalize_text(body);
            if !clean.is_empty() {
                lines.push(Line {
                    text: clean,
                    start,
                    end,
                    segments: Vec::new(),
                });
            }
        }
    }
    if lines.is_empty() {
        return None;
    }
    if has_syllable
        && lines.iter().filter(|l| l.segments.len() >= 2).count() == 0
        && lines.iter().any(|l| l.text.contains(' '))
    {
        for line in &mut lines {
            line.segments.clear();
        }
        has_syllable = false;
    }
    let sync = if has_syllable {
        Sync::Syllable
    } else {
        Sync::Line
    };
    Some((sync, lines))
}

fn parse_plain_lyrics(raw: &str) -> Option<Vec<Line>> {
    let lines: Vec<Line> = raw
        .lines()
        .map(normalize_text)
        .filter(|line| !line.is_empty())
        .map(|text| Line {
            text,
            start: 0.0,
            end: f64::INFINITY,
            segments: Vec::new(),
        })
        .collect();
    (!lines.is_empty()).then_some(lines)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn parse(body: Value) -> std::result::Result<Lyrics, LookupError> {
        let envelope: Envelope<Payload> = serde_json::from_value(json!({"Body": body})).unwrap();
        parse_lyrics(envelope.body)
    }

    #[test]
    fn lookup_encodes_metadata_and_requires_an_exact_recording() {
        let track = Track {
            title: "Hơn & #1".into(),
            artist: "Test Artist".into(),
            album: "One/Two".into(),
            duration_ms: 165_125,
        };
        let queries = track.queries();
        let query = &queries[0];
        assert_eq!(
            track.search_path(query, true),
            "/v1/tracks/search?title=H%C6%A1n%20%26%20%231&artist=Test%20Artist&limit=5&album=One%2FTwo&duration=165.125"
        );

        let matches = || {
            serde_json::from_value::<Envelope<Search>>(json!({"Body": {"results": [
                {"id": "AAAAAAAAAAAAAAAAAAAAAA", "tier": "likely", "duration": 165.125},
                {"id": "BBBBBBBBBBBBBBBBBBBBBB", "tier": "exact", "duration": 200},
                {"id": "../../CCCCCCCCCCCCCCCC", "tier": "exact", "duration": 165},
                {"id": "DDDDDDDDDDDDDDDDDDDDDD", "tier": "exact", "duration": 165.25}
            ]}}))
            .unwrap()
            .body
        };
        assert_eq!(
            match_track(matches(), query, track.duration_ms).as_deref(),
            Some("DDDDDDDDDDDDDDDDDDDDDD")
        );
        assert_eq!(match_track(matches(), query, 175_000), None);
    }

    #[test]
    fn video_titles_extract_credits_in_both_orders_and_keep_version_labels() {
        let mut track = Track {
            title: "chẳng giống giáng sinh - Lu ft. Willistic & datfitzx (Official Visualizer)"
                .into(),
            artist: "Lu".into(),
            album: String::new(),
            duration_ms: 197_000,
        };
        let queries = track.queries();
        assert_eq!(queries[0].title, "chẳng giống giáng sinh");
        assert_eq!(queries[0].artist, "Lu, Willistic, datfitzx");
        assert!(queries[0].is_video);

        track.title = "[Official MV] Lu – Chẳng Giống Giáng Sinh (feat. Willistic) (Live)".into();
        track.artist = "Lu - Topic".into();
        let queries = track.queries();
        assert_eq!(queries[0].title, "Chẳng Giống Giáng Sinh (Live)");
        assert_eq!(queries[0].artist, "Lu, Willistic");

        track.title = "Chẳng Giống Giáng Sinh - Lu (Acoustic) | Official Audio".into();
        assert_eq!(
            track.queries()[0].title,
            "Chẳng Giống Giáng Sinh (Acoustic)"
        );

        track.title = "September".into();
        track.artist = "Earth, Wind & Fire".into();
        let queries = track.queries();
        assert_eq!(queries.len(), 1);
        assert_eq!(queries[0].artist, "Earth, Wind & Fire");
    }

    #[test]
    fn official_mv_uses_catalog_artist_and_accepts_only_reference_text_for_long_cut() {
        let track = Track {
            title: "이하이 (LeeHi) - 'ONLY' Official MV (ENG/CHN)".into(),
            artist: "AOMGOFFICIAL".into(),
            album: String::new(),
            duration_ms: 331_000,
        };
        let queries = track.queries();
        let query = &queries[0];
        assert_eq!(query.title, "ONLY");
        assert_eq!(query.artist, "LeeHi");
        assert!(query.is_video);
        assert_eq!(catalog_artist("Beyoncé (Live)"), "Beyoncé (Live)");
        assert!(!track.search_path(query, false).contains("duration="));

        let matches = || {
            serde_json::from_value::<Search>(json!({"results": [
            {"id": "AAAAAAAAAAAAAAAAAAAAAA", "title":"ONLY", "artists":["Other"], "tier":"exact", "duration":240.0},
            {"id": "BBBBBBBBBBBBBBBBBBBBBB", "title":"ONLY (Live)", "artists":["LEEHI"], "tier":"exact", "duration":241.0},
            {"id": "6TBJkXHPhu3EsMk1bshwuI", "title":"ONLY", "artists":["LEEHI"], "tier":"exact", "duration":240.906}
        ]})).unwrap()
        };
        assert_eq!(match_track(matches(), query, track.duration_ms), None);
        assert_eq!(match_long_video(matches(), query, 245_000), None);
        assert_eq!(
            match_long_video(matches(), query, track.duration_ms).as_deref(),
            Some("6TBJkXHPhu3EsMk1bshwuI")
        );
    }

    #[test]
    fn video_duration_allowance_requires_matching_title_and_all_credits() {
        let track = Track {
            title: "chẳng giống giáng sinh - Lu ft. Willistic & datfitzx (Official Visualizer)"
                .into(),
            artist: String::new(),
            album: String::new(),
            duration_ms: 197_000,
        };
        let queries = track.queries();
        let query = &queries[0];
        let matches = |tier| {
            serde_json::from_value::<Search>(json!({"results": [
            {"id": "AAAAAAAAAAAAAAAAAAAAAA", "title": "chẳng giống giáng sinh", "artists": ["Lu", "Willistic", "Other"], "tier": tier, "duration": 192.0},
            {"id": "BBBBBBBBBBBBBBBBBBBBBB", "title": "chẳng giống giáng sinh (Remake)", "artists": ["Lu", "Willistic", "datfitzx"], "tier": tier, "duration": 192.0},
            {"id": "CCCCCCCCCCCCCCCCCCCCCC", "title": "chẳng giống giáng sinh", "artists": ["Lu", "Willistic", "datfitzx"], "tier": tier, "duration": 192.023}
        ]})).unwrap()
        };
        assert_eq!(
            match_track(matches("likely"), query, track.duration_ms).as_deref(),
            Some("CCCCCCCCCCCCCCCCCCCCCC")
        );
        assert_eq!(
            match_track(matches("exact"), query, 192_000).as_deref(),
            Some("CCCCCCCCCCCCCCCCCCCCCC")
        );
        assert_eq!(
            match_track(matches("version"), query, track.duration_ms),
            None
        );
        assert_eq!(match_track(matches("likely"), query, 201_000), None);
        assert_eq!(match_track(matches("likely"), query, 186_000), None);

        let non_video = SearchQuery {
            title: query.title.clone(),
            artist: query.artist.clone(),
            credits: query.credits.clone(),
            is_video: false,
        };
        assert_eq!(
            match_track(matches("likely"), &non_video, track.duration_ms),
            None
        );
    }

    #[test]
    fn syllable_timings_follow_seeks_and_utf16_layout_offsets() {
        let lyrics = parse(json!({
            "Type": "Syllable", "source": "spicy_lyrics",
            "UploadAttribution": {
                "Uploader": {"username": "demo", "url": "https://spicylyrics.org/uid/123"},
                "Maker": {"username": "test", "url": "https://example.com/uid/321"}
            },
            "Content": [
                {"Type": "Interlude", "StartTime": 0.0, "EndTime": 1.0},
                {"Type": "Vocal", "Lead": {"StartTime": 1.0, "EndTime": 2.25, "Syllables": [
                    {"Text": "Vi", "StartTime": 1.0, "EndTime": 1.4, "IsPartOfWord": true},
                    {"Text": "ệt", "StartTime": 1.4, "EndTime": 1.75},
                    {"Text": "🎵", "StartTime": 1.75, "EndTime": 2.25}
                ]}},
                {"Type": "Vocal", "Lead": {"Syllables": [
                    {"Text": "Next", "StartTime": 3.0, "EndTime": 4.0}
                ]}}
            ]
        }))
        .unwrap();

        assert_eq!(lyrics.sync, Sync::Syllable);
        assert_eq!(lyrics.current_line(3.5), Some(1));
        assert_eq!(lyrics.current_line(2.25), None);
        assert_eq!(lyrics.current_line(1.4), Some(0));
        assert_eq!(lyrics.current_line(0.25), None);
        let line = &lyrics.lines[0];
        assert_eq!(line.text, "Việt 🎵");
        let sweep = line.sweep(1.2).unwrap();
        assert_eq!((sweep.from, sweep.to), (0, 2));
        assert!((sweep.progress - 0.5).abs() < 0.01);
        let sweep = line.sweep(1.401).unwrap();
        assert_eq!((sweep.from, sweep.to), (2, 4));
        let sweep = line.sweep(1.751).unwrap();
        assert_eq!((sweep.from, sweep.to), (4, 7));
        assert!((line.progress(1.625) - 0.5).abs() < 0.01);
        assert_eq!(
            lyrics.uploader.unwrap().profile_url(),
            Some("https://spicylyrics.org/uid/123")
        );
        assert_eq!(lyrics.maker.unwrap().profile_url(), None);
    }

    #[test]
    fn community_lyrics_can_credit_an_uploader_without_a_maker() {
        let lyrics = parse(json!({
            "Type": "Line", "source": "spicy_lyrics",
            "UploadAttribution": {
                "Uploader": {"username": "demo", "url": "https://spicylyrics.org/uid/123"}
            },
            "Content": [{"Type": "Vocal", "Text": "Demo", "StartTime": 1.0}]
        }))
        .unwrap();
        assert_eq!(lyrics.uploader.unwrap().username, "demo");
        assert!(lyrics.maker.is_none());
    }

    #[test]
    fn parses_line_and_static_formats() {
        let lyrics = parse(json!({"Type": "Line", "source": "spotify", "Content": [
            {"Type": "Vocal", "Text": "Second", "StartTime": 2.0},
            {"Type": "Vocal", "Text": "First", "StartTime": 1.0}
        ]}))
        .unwrap();
        assert_eq!(lyrics.provider, "Spotify");
        assert_eq!(lyrics.current_line(1.999), Some(0));
        assert_eq!(lyrics.lines[0].text, "First");
        assert_eq!(lyrics.current_line(2.0), Some(1));
        assert!(lyrics.uploader.is_none());

        let static_lyrics = parse(json!({"Type": "Static", "source": "apple_music", "Lines": [
            {"Text": "First"}, {"Text": ""}, {"Text": "Second"}
        ]}))
        .unwrap();
        assert_eq!(static_lyrics.provider, "Apple Music");
        assert_eq!(static_lyrics.lines[1].text, "Second");
        assert_eq!(static_lyrics.current_line(0.0), None);
    }

    #[test]
    fn nfd_vietnamese_and_youtube_prod_tags_normalize_cleanly() {
        let nfd = "th\u{00EA}\u{0301} gi\u{01A1}\u{0301}i cu\u{0309}a anh";
        let nfc = "thế giới của anh";
        assert_eq!(normalize_text(nfd), nfc);
        assert!(same_name(nfd, nfc));
        assert_eq!(ascii_fold("hoà"), ascii_fold("hòa"));

        let track = Track {
            title: "Dangrangto - '\u{0111}\u{00EA}\u{0309} da\u{0300}nh cho em' (prod. DONAL) (Vietsub + Lyrics)"
                .into(),
            artist: "Dangrangto Official".into(),
            album: String::new(),
            duration_ms: 294_000,
        };
        let queries = track.queries();
        assert_eq!(queries[0].title, "để dành cho em");
        assert_eq!(queries[0].artist, "Dangrangto");
        assert!(queries[0].is_video);
    }

    #[test]
    fn youtube_channels_collab_separators_and_spotify_editions_parse_cleanly() {
        // Third-party YouTube channel with "Artist - Song ft. Guest"
        let yt_third_party = Track {
            title: "HIEUTHUHAI - Ngủ Một Mình ft. negav (Official Music Video)".into(),
            artist: "GERDNANG".into(),
            album: String::new(),
            duration_ms: 220_000,
        };
        let yt_queries = yt_third_party.queries();
        assert!(yt_queries.iter().any(|q| {
            q.title == "Ngủ Một Mình" && q.credits == ["HIEUTHUHAI", "negav"] && q.is_video
        }));

        // Spotify "(with Guest)" without touching inline "With"
        let spotify_collab = Track {
            title: "Die With A Smile (with Bruno Mars)".into(),
            artist: "Lady Gaga • Bruno Mars".into(),
            album: "MAYHEM".into(),
            duration_ms: 251_000,
        };
        let sp_queries = spotify_collab.queries();
        assert_eq!(sp_queries[0].title, "Die With A Smile");
        assert_eq!(sp_queries[0].artist, "Lady Gaga, Bruno Mars");

        // Spotify/Apple Music remastered track keeps clean studio fallback
        let remaster = Track {
            title: "Yesterday - Remastered 2009".into(),
            artist: "The Beatles".into(),
            album: "Help!".into(),
            duration_ms: 125_000,
        };
        let rm_queries = remaster.queries();
        assert!(rm_queries.iter().any(|q| q.title == "Yesterday" && q.artist == "The Beatles"));

        // Corner quotes + VEVO channel suffix
        let corner = Track {
            title: "YOASOBI「アイドル」 Official MV".into(),
            artist: "AyaseVEVO".into(),
            album: String::new(),
            duration_ms: 213_000,
        };
        let corner_q = corner.queries();
        assert_eq!(corner_q[0].title, "アイドル");
        assert_eq!(corner_q[0].artist, "YOASOBI");
    }

    #[test]
    fn lrclib_scorer_prefers_synced_studio_and_rejects_wrong_versions_or_tracks() {
        let track = Track {
            title: "Dangrangto - 'để dành cho em' (Official MV)".into(),
            artist: "Dangrangto".into(),
            album: String::new(),
            duration_ms: 294_000,
        };
        let queries = track.queries();
        let query = &queries[0];

        let other_track = LrclibRecord {
            track_name: "thế giới của anh".into(),
            name: String::new(),
            artist_name: "Dangrangto".into(),
            album_name: "để dành cho em".into(),
            duration: 294.0,
            instrumental: false,
            synced_lyrics: Some("[00:10.00] Other".into()),
            plain_lyrics: None,
        };
        assert!(score_lrclib_candidate(&other_track, query, &track).is_none());

        let remix = LrclibRecord {
            track_name: "để dành cho em (Remix)".into(),
            name: String::new(),
            artist_name: "Dangrangto".into(),
            album_name: String::new(),
            duration: 294.0,
            instrumental: false,
            synced_lyrics: Some("[00:10.00] Remix".into()),
            plain_lyrics: None,
        };
        assert!(score_lrclib_candidate(&remix, query, &track).is_none());

        let plain_only = LrclibRecord {
            track_name: "để dành cho em".into(),
            name: String::new(),
            artist_name: "Dangrangto".into(),
            album_name: "để dành cho em".into(),
            duration: 294.0,
            instrumental: false,
            synced_lyrics: None,
            plain_lyrics: Some("Mùa đông ghé tới".into()),
        };
        let synced_exact = LrclibRecord {
            track_name: "để dành cho em".into(),
            name: String::new(),
            artist_name: "Dangrangto • DONAL".into(),
            album_name: "để dành cho em".into(),
            duration: 293.0,
            instrumental: false,
            synced_lyrics: Some("[00:36.73] Mùa đông ghé tới".into()),
            plain_lyrics: None,
        };
        let (plain_score, plain_res) = score_lrclib_candidate(&plain_only, query, &track).unwrap();
        let (sync_score, sync_res) = score_lrclib_candidate(&synced_exact, query, &track).unwrap();
        assert_eq!(plain_res.sync, Sync::Static);
        assert_eq!(sync_res.sync, Sync::Line);
        assert!(sync_score > plain_score);

        // Long MV cut falls back to static reference text
        let long_mv_track = Track {
            title: "Dangrangto - 'để dành cho em' (Official MV)".into(),
            artist: "Dangrangto".into(),
            album: String::new(),
            duration_ms: 340_000,
        };
        let (_, long_res) =
            score_lrclib_candidate(&synced_exact, &long_mv_track.queries()[0], &long_mv_track)
                .unwrap();
        assert_eq!(long_res.sync, Sync::Static);
        assert!(long_res.video_text_only);
    }

    #[test]
    fn lrc_parser_supports_standard_multi_tag_offset_and_enhanced_word_sync() {
        let std_lrc = "[ti:Demo]\n[offset:+500]\n[00:10.50][00:30.50] Chorus line\n[00:15.50]\n[00:20.50] Second line";
        let (sync, lines) = parse_lrc(std_lrc).unwrap();
        assert_eq!(sync, Sync::Line);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].text, "Chorus line");
        assert!((lines[0].start - 10.0).abs() < 0.001);
        assert!((lines[0].end - 15.0).abs() < 0.001);
        assert_eq!(lines[1].text, "Second line");
        assert!((lines[1].start - 20.0).abs() < 0.001);
        assert!((lines[2].start - 30.0).abs() < 0.001);

        let enh_lrc = "[00:10.00]<00:10.00>Vi<00:10.40>ệt <00:10.80>Nam<00:11.20>";
        let (esync, elines) = parse_lrc(enh_lrc).unwrap();
        assert_eq!(esync, Sync::Syllable);
        assert_eq!(elines[0].text, "Việt Nam");
        let s1 = elines[0].sweep(10.60).unwrap();
        assert_eq!((s1.from, s1.to), (2, 4));
        assert!((s1.progress - 0.5).abs() < 0.01);
        let s2 = elines[0].sweep(11.00).unwrap();
        assert_eq!((s2.from, s2.to), (4, 8));
        assert!((s2.progress - 0.5).abs() < 0.01);
    }

    #[test]
    fn track_matches_tolerates_browser_mse_duration_jitter() {
        let mut initial = MediaState::default();
        initial.active = true;
        initial.title = "th\u{00EA}\u{0301} gi\u{01A1}\u{0301}i".into();
        initial.artist = "Dangrangto".into();
        initial.duration_secs = 200.0;
        let track = Track::from_media(&initial).unwrap();

        let mut jittered = MediaState::default();
        jittered.active = true;
        jittered.title = "thế giới".into();
        jittered.artist = "Dangrangto".into();
        jittered.duration_secs = 201.1;
        assert!(track.matches(&jittered));

        let mut next_song_same_title_diff_dur = MediaState::default();
        next_song_same_title_diff_dur.active = true;
        next_song_same_title_diff_dur.title = "thế giới".into();
        next_song_same_title_diff_dur.artist = "Dangrangto".into();
        next_song_same_title_diff_dur.duration_secs = 215.0;
        assert!(!track.matches(&next_song_same_title_diff_dur));

        let mut unknown_dur_media = MediaState::default();
        unknown_dur_media.active = true;
        unknown_dur_media.title = "Demo".into();
        let unknown_dur_track = Track::from_media(&unknown_dur_media).unwrap();
        let mut resolved_dur_media = unknown_dur_media;
        resolved_dur_media.duration_secs = 180.0;
        assert!(!unknown_dur_track.matches(&resolved_dur_media));
    }

    #[test]
    fn lyricsplus_parser_extracts_word_syllables_and_skips_credit_line() {
        let track = Track {
            title: "Blinding Lights".into(),
            artist: "The Weeknd".into(),
            album: "After Hours".into(),
            duration_ms: 201_500,
        };
        let query = &track.queries()[0];
        let payload: LyricsPlusPayload = serde_json::from_value(json!({
            "type": "Word",
            "metadata": {
                "source": "Apple",
                "totalDuration": "3:21.570",
                "songWriters": ["Abel Tesfaye", "Max Martin"]
            },
            "lyrics": [
                {
                    "time": 5258,
                    "duration": 3000,
                    "text": "Abel \"The Weeknd\" Tesfaye/Max Martin/Oscar Holter",
                    "syllabus": [
                        {"time": 5258, "duration": 500, "text": "Abel"},
                        {"time": 5758, "duration": 200, "text": " "},
                        {"time": 5958, "duration": 500, "text": "\"The Weeknd\"/Max/Oscar"}
                    ]
                },
                {
                    "time": 27395,
                    "duration": 1565,
                    "text": "I been tryna call",
                    "syllabus": [
                        {"time": 27395, "duration": 154, "text": "I "},
                        {"time": 27549, "duration": 191, "text": "been "},
                        {"time": 27740, "duration": 337, "text": "tryna "},
                        {"time": 28077, "duration": 883, "text": "call"},
                        {"time": 28200, "duration": 200, "text": "(oh)", "isBackground": true}
                    ]
                },
                {
                    "time": 30189,
                    "duration": 2340,
                    "text": "I've been on my own for long enough",
                    "syllabus": [
                        {"time": 30189, "duration": 207, "text": "I've "},
                        {"time": 31839, "duration": 157, "text": "e"},
                        {"time": 31996, "duration": 533, "text": "nough"}
                    ]
                }
            ]
        }))
        .unwrap();

        let parsed = parse_lyricsplus_payload(payload, query, &track).unwrap();
        assert_eq!(parsed.sync, Sync::Syllable);
        assert_eq!(parsed.provider, "Apple Music");
        assert_eq!(parsed.lines.len(), 2, "leading credit line skipped");
        assert_eq!(parsed.lines[0].text, "I been tryna call");
        assert_eq!(parsed.lines[1].text, "I've enough");

        let s0 = parsed.lines[0].sweep(27.80).unwrap();
        assert_eq!((s0.from, s0.to), (6, 12)); // "tryna" after "I been"
        let s1 = parsed.lines[0].sweep(28.50).unwrap();
        assert_eq!((s1.from, s1.to), (12, 17)); // "call"
    }

    #[test]
    fn word_sync_priority_beats_line_sync_across_providers_and_lrclib() {
        let track = Track {
            title: "Demo".into(),
            artist: "Singer".into(),
            album: "Exact Album".into(),
            duration_ms: 180_000,
        };
        let query = &track.queries()[0];

        let line_only = LrclibRecord {
            track_name: "Demo".into(),
            name: String::new(),
            artist_name: "Singer".into(),
            album_name: "Exact Album".into(),
            duration: 180.0,
            instrumental: false,
            synced_lyrics: Some("[00:10.00] Hello world".into()),
            plain_lyrics: None,
        };
        let enhanced_word = LrclibRecord {
            track_name: "Demo".into(),
            name: String::new(),
            artist_name: "Singer".into(),
            album_name: String::new(),
            duration: 180.0,
            instrumental: false,
            synced_lyrics: Some("[00:10.00]<00:10.00>Hello <00:10.40>world<00:11.00>".into()),
            plain_lyrics: None,
        };

        let (line_score, line_res) = score_lrclib_candidate(&line_only, query, &track).unwrap();
        let (word_score, word_res) = score_lrclib_candidate(&enhanced_word, query, &track).unwrap();
        assert_eq!(line_res.sync, Sync::Line);
        assert_eq!(word_res.sync, Sync::Syllable);
        assert!(word_score > line_score, "word-by-word must outrank line sync + album bonus");

        let chosen = prefer_lyrics(Some(line_res), word_res);
        assert_eq!(chosen.sync, Sync::Syllable);
        let static_cand = Lyrics {
            sync: Sync::Static,
            lines: Vec::new(),
            provider: "Static".into(),
            uploader: None,
            maker: None,
            video_text_only: false,
        };
        assert_eq!(prefer_lyrics(Some(chosen), static_cand).sync, Sync::Syllable);
    }

    #[test]
    fn line_only_lyrics_do_not_fake_word_sweep() {
        let line = Line::new_for_test("Em ơi đừng khóc", 10.0, 14.0);
        assert!(line.sweep(10.10).is_none());
        assert!(line.sweep(12.20).is_none());

        // Single-segment-per-line LRC payload over multi-word text must downgrade to Sync::Line.
        let fake_word_lrc = "[00:10.00]<00:10.00>Em ơi đừng khóc\n[00:14.00]<00:14.00>Nước mắt rơi";
        let (lrc_sync, lrc_lines) = parse_lrc(fake_word_lrc).unwrap();
        assert_eq!(lrc_sync, Sync::Line);
        assert!(lrc_lines[0].sweep(11.0).is_none());

        // Single-segment-per-line LyricsPlus payload with Line type must also be Sync::Line.
        let track = Track {
            title: "Demo".into(),
            artist: "Singer".into(),
            album: String::new(),
            duration_ms: 120_000,
        };
        let payload: LyricsPlusPayload = serde_json::from_value(json!({
            "type": "Line",
            "metadata": { "source": "Spotify", "totalDuration": 120 },
            "lyrics": [{
                "time": 10_000,
                "duration": 3_000,
                "text": "Em ơi đừng khóc",
                "syllabus": [
                    { "time": 10_000, "duration": 3_000, "text": "Em ơi đừng khóc" }
                ]
            }]
        }))
        .unwrap();
        let parsed = parse_lyricsplus_payload(payload, &track.queries()[0], &track).unwrap();
        assert_eq!(parsed.sync, Sync::Line);
        assert!(parsed.lines[0].sweep(11.0).is_none());
    }

    #[test]
    fn youtube_prod_pipes_fullwidth_brackets_hashtags_and_inline_ft_parse_cleanly() {
        let track_pipe = Track {
            title: "'dreAMEE' the debut album - AMEE | prod. by S•HUBE".into(),
            artist: "ST.319 Entertainment".into(),
            album: String::new(),
            duration_ms: 210_000,
        };
        let q_pipe = track_pipe.queries();
        assert!(q_pipe[0].is_video);
        assert!(!q_pipe[0].artist.contains("HUBE") && !q_pipe[0].title.contains("prod."));

        let track_fw = Track {
            title: "【Official MV】 Artist - Song #lyrics #mv".into(),
            artist: "Artist".into(),
            album: String::new(),
            duration_ms: 180_000,
        };
        let q_fw = track_fw.queries();
        assert_eq!(q_fw[0].title, "Song");
        assert_eq!(q_fw[0].artist, "Artist");
        assert!(q_fw[0].is_video);

        let track_ft = Track {
            title: "HIEUTHUHAI - Ngủ Một Mình ft. negav (Official MV)".into(),
            artist: "HIEUTHUHAI".into(),
            album: String::new(),
            duration_ms: 220_000,
        };
        let q_ft = track_ft.queries();
        assert_eq!(q_ft[0].title, "Ngủ Một Mình");
        assert_eq!(q_ft[0].credits, ["HIEUTHUHAI", "negav"]);

        let track_pipe_channel = Track {
            title: "Ngủ Một Mình - HIEUTHUHAI | HIEUTHUHAI Official".into(),
            artist: "HIEUTHUHAI".into(),
            album: String::new(),
            duration_ms: 220_000,
        };
        let q_pc = track_pipe_channel.queries();
        assert_eq!(q_pc[0].title, "Ngủ Một Mình");
        assert_eq!(q_pc[0].artist, "HIEUTHUHAI");
        assert!(q_pc[0].is_video);

        let preserve_num = Track {
            title: "Hơn & #1".into(),
            artist: "Test Artist".into(),
            album: String::new(),
            duration_ms: 180_000,
        };
        assert_eq!(preserve_num.queries()[0].title, "Hơn & #1");
    }

    #[test]
    fn lyricsplus_validates_metadata_title_artist_version_and_rejects_long_album() {
        let track = Track {
            title: "Blinding Lights".into(),
            artist: "The Weeknd".into(),
            album: "After Hours".into(),
            duration_ms: 200_000,
        };
        let query = &track.queries()[0];
        let make_payload = |meta: Value| -> LyricsPlusPayload {
            serde_json::from_value(json!({
                "type": "Word",
                "metadata": meta,
                "lyrics": [{
                    "time": 10_000,
                    "duration": 2_000,
                    "text": "Hello world",
                    "syllabus": [
                        {"time": 10_000, "duration": 900, "text": "Hello "},
                        {"time": 10_900, "duration": 1_100, "text": "world"}
                    ]
                }],
            }))
            .unwrap()
        };

        // Wrong title rejected
        let wrong_title = make_payload(
            json!({"source": "Apple", "title": "Save Your Tears", "artist": "The Weeknd", "totalDuration": 200}),
        );
        assert!(parse_lyricsplus_payload(wrong_title, query, &track).is_none());

        // Wrong artist rejected
        let wrong_artist = make_payload(
            json!({"source": "Apple", "title": "Blinding Lights", "artist": "Other Singer", "totalDuration": 200}),
        );
        assert!(parse_lyricsplus_payload(wrong_artist, query, &track).is_none());

        // Remix mismatch rejected
        let remix_meta = make_payload(
            json!({"source": "Apple", "title": "Blinding Lights (Remix)", "artist": "The Weeknd", "totalDuration": 200}),
        );
        assert!(parse_lyricsplus_payload(remix_meta, query, &track).is_none());

        // 30-minute full album video rejected even for video tracks
        let long_album_track = Track {
            title: "Artist - Song (Official MV)".into(),
            artist: "Artist".into(),
            album: String::new(),
            duration_ms: 1_800_000,
        };
        let album_mismatch = make_payload(
            json!({"source": "Apple", "title": "Song", "artist": "Artist", "totalDuration": 200}),
        );
        assert!(
            parse_lyricsplus_payload(album_mismatch, &long_album_track.queries()[0], &long_album_track)
                .is_none()
        );

        // Matching metadata with "Weeknd" (optional leading "The") accepted
        let matched = make_payload(
            json!({"source": "Apple", "title": "Blinding Lights (Explicit)", "artist": "Weeknd", "album": "After Hours", "totalDuration": 201}),
        );
        assert!(parse_lyricsplus_payload(matched, query, &track).is_some());
    }

    #[test]
    fn lrclib_fast_get_and_search_path_generation() {
        let studio = Track {
            title: "After Hours".into(),
            artist: "The Weeknd".into(),
            album: "After Hours".into(),
            duration_ms: 361_000,
        };
        let studio_q = studio.queries();
        assert_eq!(
            lrclib_exact_get_path(&studio, &studio_q[0]).as_deref(),
            Some("/api/get?track_name=After%20Hours&artist_name=The%20Weeknd&duration=361&album_name=After%20Hours")
        );
        assert!(lrclib_search_paths(&studio_q).len() <= 3);

        let video = Track {
            title: "Artist - Song (Official MV)".into(),
            artist: "Artist".into(),
            album: String::new(),
            duration_ms: 210_000,
        };
        let video_q = video.queries();
        assert_eq!(lrclib_exact_get_path(&video, &video_q[0]), None);
        assert!(lrclib_search_paths(&video_q).len() <= 3);
    }

    #[test]
    fn prefer_lyrics_prioritizes_syllable_then_line_then_static_with_provider_tiebreak() {
        let make = |sync: Sync, provider: &str| Lyrics {
            sync,
            lines: Vec::new(),
            provider: provider.into(),
            uploader: None,
            maker: None,
            video_text_only: false,
        };

        // Syllable > Line > Static
        let lrc_line = make(Sync::Line, "LRCLIB");
        let apple_syl = make(Sync::Syllable, "Apple Music");
        assert_eq!(prefer_lyrics(Some(lrc_line), apple_syl).provider, "Apple Music");

        let static_lyrics = make(Sync::Static, "Spicy Lyrics");
        let lrc_line2 = make(Sync::Line, "LRCLIB");
        assert_eq!(prefer_lyrics(Some(static_lyrics), lrc_line2).sync, Sync::Line);

        // Same sync tier breaks tie by provider quality: Spicy > Apple > Spotify > LRCLIB
        let spotify_line = make(Sync::Line, "Spotify");
        let apple_line = make(Sync::Line, "Apple Music");
        assert_eq!(prefer_lyrics(Some(spotify_line), apple_line).provider, "Apple Music");
    }
}
