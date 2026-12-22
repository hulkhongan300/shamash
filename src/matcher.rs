//! Offline matching of a spoken request against catalog hits.

use rphonetic::{DoubleMetaphone, Encoder};
use strsim::{jaro_winkler, normalized_damerau_levenshtein as ndl};

/// Minimum title score on its own, so the right artist can't carry a wrong title.
pub const TITLE_GATE: f32 = 0.65;
/// Combined (0.8 title + 0.2 artist) score needed to play without asking.
pub const ACCEPT: f32 = 0.72;
/// The winner must beat the best *different song* by this much, or we ask.
pub const MARGIN: f32 = 0.10;
/// Same title by another artist within this gap of the winner => ask which artist.
pub const ARTIST_GAP: f32 = 0.06;

/// Lowercase, drop accents, decorations and release-noise words; a leading bracket stays, as in "(I Can't Get No) Satisfaction".
pub fn normalize(text: &str) -> String {
    let mut kept = String::with_capacity(text.len());
    let mut started = false;
    let mut aside = false;
    for c in text.to_lowercase().chars() {
        match c {
            '(' | '[' => aside = started,
            ')' | ']' => aside = false,
            _ if aside => {}
            // The accents of a decomposed letter.
            '\u{300}'..='\u{36f}' => {}
            c if c.is_alphanumeric() => {
                started = true;
                kept.push(unaccented(c));
            }
            _ => kept.push(' '),
        }
    }
    if kept.trim().is_empty() {
        return spelled_symbols(text);
    }
    noise_words(&kept).join(" ")
}

/// The base letter of an accented Latin one, since speech-to-text drops accents ("deja vu").
fn unaccented(c: char) -> char {
    match c {
        'à'..='å' | 'ā' | 'ă' | 'ą' => 'a',
        'ç' | 'ć' | 'č' => 'c',
        'è'..='ë' | 'ē' | 'ė' | 'ę' | 'ě' => 'e',
        'ğ' => 'g',
        'ì'..='ï' | 'ī' | 'ı' => 'i',
        'ł' => 'l',
        'ñ' | 'ń' | 'ň' => 'n',
        'ò'..='ö' | 'ø' | 'ō' | 'ő' => 'o',
        'ř' => 'r',
        'ś' | 'ş' | 'š' => 's',
        'ù'..='ü' | 'ū' | 'ů' | 'ű' => 'u',
        'ý' | 'ÿ' => 'y',
        'ź' | 'ż' | 'ž' => 'z',
        c => c,
    }
}

/// A title that is only symbols ("?", "÷") as it is said aloud; punctuation elsewhere is noise.
fn spelled_symbols(text: &str) -> String {
    text.chars()
        .filter_map(|c| match c {
            '?' => Some("question mark"),
            '!' => Some("exclamation mark"),
            '+' => Some("plus"),
            '=' => Some("equals"),
            '÷' => Some("divide"),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// [`normalize`] with numbers spelled out; scoring only, since memory keys stay normalized.
fn spoken(text: &str) -> String {
    normalize(text)
        .split(' ')
        .map(|w| spelled(w).unwrap_or_else(|| w.to_string()))
        .collect::<Vec<_>>()
        .join(" ")
}

/// A number up to 99 in words, since the phonetic floor only reads letters ("won" finds "One Dance").
fn spelled(word: &str) -> Option<String> {
    const ONES: [&str; 20] = [
        "zero",
        "one",
        "two",
        "three",
        "four",
        "five",
        "six",
        "seven",
        "eight",
        "nine",
        "ten",
        "eleven",
        "twelve",
        "thirteen",
        "fourteen",
        "fifteen",
        "sixteen",
        "seventeen",
        "eighteen",
        "nineteen",
    ];
    const TENS: [&str; 10] = [
        "", "", "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety",
    ];
    if word.len() > 2 || !word.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: usize = word.parse().ok()?;
    Some(match n {
        0..20 => ONES[n].to_string(),
        _ if n.is_multiple_of(10) => TENS[n / 10].to_string(),
        _ => format!("{} {}", TENS[n / 10], ONES[n % 10]),
    })
}

/// The words without release noise; the first word always stays, as in "Single Ladies" or "Stereo Hearts".
fn noise_words(normalized: &str) -> Vec<&str> {
    let mut first = true;
    normalized
        .split_whitespace()
        .filter(|w| {
            std::mem::take(&mut first)
                || !matches!(
                    *w,
                    "feat"
                        | "ft"
                        | "featuring"
                        | "remaster"
                        | "remastered"
                        | "version"
                        | "single"
                        | "album"
                        | "explicit"
                        | "edit"
                        | "mono"
                        | "stereo"
                        | "bonus"
                        | "deluxe"
                        | "anniversary"
                )
        })
        .collect()
}

/// Words excluded from the "unexplained" count. "play" survives the parser in paused commands.
fn is_filler(w: &str) -> bool {
    matches!(
        w,
        "by" | "from" | "please" | "play" | "song" | "hey" | "ok" | "okay" | "some" | "something"
    )
}

/// One Double Metaphone code per word, ASCII words only: `rphonetic` panics on "Échame".
fn phonetic_key(s: &str) -> String {
    let dm = DoubleMetaphone::new(None);
    s.split_whitespace()
        .filter(|word| word.chars().all(|c| c.is_ascii_alphabetic()))
        .map(|word| dm.encode(word))
        .collect()
}

/// Similarity of two normalized strings, 0..=1; Jaro-Winkler capped by edit similarity so "hello" doesn't match "hello brother".
pub fn sim(a: &str, b: &str) -> f32 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let (an, bn) = (a.replace(' ', ""), b.replace(' ', ""));
    let edit = (ndl(a, b) as f32).max(ndl(&an, &bn) as f32);
    let jw = jaro_winkler(&an, &bn) as f32;
    let blend = 0.6 * edit + 0.4 * jw * edit.max(0.5);
    let (ka, kb) = (phonetic_key(a), phonetic_key(b));
    let phonetic = if ka.len() >= 3 && ka == kb { 0.92 } else { 0.0 };
    blend.max(edit).max(phonetic)
}

/// Best-matching window of the transcript tokens for `target`: (score, start, len).
fn best_window(tokens: &[String], target: &str) -> (f32, usize, usize) {
    let n = target.split_whitespace().count();
    let mut best = (0.0f32, 0usize, 0usize);
    for len in n.saturating_sub(1).max(1)..=n + 1 {
        if len > tokens.len() {
            break;
        }
        for start in 0..=tokens.len() - len {
            let s = sim(target, &tokens[start..start + len].join(" "));
            if s > best.0 {
                best = (s, start, len);
            }
        }
    }
    best
}

/// Words that name another recording of a song, when they stand in brackets after its title.
const VERSIONS: [&str; 9] = [
    "live",
    "remix",
    "acoustic",
    "unplugged",
    "instrumental",
    "karaoke",
    "demo",
    "slowed",
    "sped",
];

/// The words that set a recording apart: "Numb (Live in Texas)" gives "live in texas", a plain title or "(feat. X)" none.
pub fn version(title: &str) -> Vec<String> {
    let title = title.trim_start_matches(['(', '[']);
    let aside = title.split_once(['(', '[']).map_or("", |(_, aside)| aside);
    let words: Vec<String> = normalize(&aside.replace(['(', '['], " "))
        .split(' ')
        .map(String::from)
        .collect();
    if words.iter().any(|word| VERSIONS.contains(&word.as_str())) {
        words
    } else {
        Vec::new()
    }
}

/// Whether `said` asks for the version `title` is: a live one only if "live" was said, and always then.
pub fn right_version(said: &str, title: &str) -> bool {
    let (said, name, version) = (normalize(said), normalize(title), version(title));
    let asked: Vec<&str> = said
        .split(' ')
        .filter(|word| VERSIONS.contains(word) && !name.split(' ').any(|named| named == *word))
        .collect();
    asked.is_empty() == version.is_empty()
        && asked.iter().all(|word| version.iter().any(|v| v == word))
}

/// Title fragments of a copy, whose title names the artists it is not by.
const COPIES: [&str; 4] = [
    "tribute",
    "karaoke",
    "originally performed",
    "in the style of",
];

/// Every name a song may be asked for by: the whole credit, each artist in it, and those featured in the title.
fn credits(artist: &str, title: &str) -> Vec<String> {
    let title = title.to_lowercase();
    let featured = ["feat. ", "ft. "]
        .iter()
        .find_map(|marker| title.split_once(marker))
        .filter(|_| !COPIES.iter().any(|copy| title.contains(copy)))
        .map_or("", |(_, names)| names);
    std::iter::once(artist)
        .chain(
            [artist, featured]
                .into_iter()
                .flat_map(|names| names.split([',', '&'])),
        )
        .map(spoken)
        .filter(|name| !name.is_empty())
        .collect()
}

/// Whether two credits share an artist, as "Lady Gaga" and "Lady Gaga & Bradley Cooper" do.
pub fn same_artist(a: &str, b: &str) -> bool {
    let named = credits(b, "");
    normalize(a) == normalize(b) || credits(a, "").iter().any(|name| named.contains(name))
}

/// Whether two `(artist, title)` pairs are one song, whichever recording of it.
pub fn same_song(a: (&str, &str), b: (&str, &str)) -> bool {
    normalize(a.1) == normalize(b.1) && same_artist(a.0, b.0)
}

/// How one catalog entry scored against the transcript.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Score {
    /// The title, discounted for spoken words it does not explain.
    pub title: f32,
    /// How well the request named the artist: zero unless it did.
    pub artist: f32,
    /// What [`decide`] sorts on: 0.8 title + 0.2 artist.
    pub combined: f32,
}

/// Scores one catalog (artist, title); the title is cut by unexplained spoken words.
pub fn score(transcript: &str, artist: &str, title: &str) -> Score {
    let tokens: Vec<String> = spoken(transcript)
        .split_whitespace()
        .map(String::from)
        .collect();
    let (ts, t0, tl) = best_window(&tokens, &spoken(title));

    let mut explained = vec![false; tokens.len()];
    if ts >= 0.6 {
        explained[t0..t0 + tl].fill(true);
    }
    // Only a named artist scores; incidental letter overlap ranked covers above originals.
    let mut artist_score = 0.0f32;
    for name in credits(artist, title) {
        let (found, start, len) = best_window(&tokens, &name);
        if found >= 0.75 {
            explained[start..start + len].fill(true);
            artist_score = artist_score.max(found);
        }
    }
    if right_version(transcript, title) {
        let version = version(title);
        for (token, explained) in tokens.iter().zip(&mut explained) {
            *explained |= version.contains(token);
        }
    }
    let content: Vec<usize> = (0..tokens.len())
        .filter(|&i| !is_filler(&tokens[i]))
        .collect();
    let unexplained =
        content.iter().filter(|&&i| !explained[i]).count() as f32 / content.len().max(1) as f32;

    let title_score = (ts * (1.0 - 0.8 * unexplained)).clamp(0.0, 1.0);
    Score {
        title: title_score,
        artist: artist_score,
        combined: 0.8 * title_score + 0.2 * artist_score,
    }
}

/// What the matcher concluded.
#[derive(Debug, PartialEq)]
pub enum Verdict<'a, T> {
    /// Safe to play without asking.
    Confident(&'a T),
    /// Plausible but not decidable: ask the user (best first, at most 3).
    Ambiguous(Vec<&'a T>),
    /// Nothing believable.
    NoMatch,
}

/// A title with nothing set aside in brackets and no featured artist.
pub(crate) fn is_plain_title(title: &str) -> bool {
    let lower = title.to_lowercase();
    !lower.contains(['(', '['])
        && !lower.contains(" feat.")
        && !lower.contains(" feat ")
        && !lower.contains(" ft.")
}

/// Decides between hits, one per song and in its plainest title; equal scores keep the order given.
pub fn decide<'a, T>(
    transcript: &str,
    hits: &'a [T],
    key: impl Fn(&T) -> (&str, &str),
) -> Verdict<'a, T> {
    let mut ranked: Vec<(Score, &T, String)> = hits
        .iter()
        .map(|hit| (hit, key(hit)))
        .map(|(hit, (artist, title))| (score(transcript, artist, title), hit, normalize(title)))
        .filter(|(_, _, title)| !title.is_empty())
        .collect();
    ranked.sort_by(|x, y| y.0.combined.total_cmp(&x.0.combined));
    let mut scored: Vec<(Score, &T, String)> = Vec::new();
    for hit in ranked {
        let plain = |hit: &T| is_plain_title(key(hit).1);
        match scored
            .iter_mut()
            .find(|kept| kept.2 == hit.2 && same_artist(key(kept.1).0, key(hit.1).0))
        {
            None => scored.push(hit),
            Some(kept) if kept.0.combined == hit.0.combined && plain(hit.1) && !plain(kept.1) => {
                *kept = hit;
            }
            Some(_) => {}
        }
    }
    let Some(top) = scored.first() else {
        return Verdict::NoMatch;
    };
    if top.0.title < TITLE_GATE || top.0.combined < ACCEPT {
        return Verdict::NoMatch;
    }

    let rival_title = scored
        .iter()
        .skip(1)
        .filter(|s| s.2 != top.2)
        .map(|s| s.0.combined)
        .fold(0.0f32, f32::max);
    let same_title_other_artist: Vec<&T> = scored
        .iter()
        .skip(1)
        .filter(|s| s.2 == top.2 && top.0.combined - s.0.combined < ARTIST_GAP)
        .map(|s| s.1)
        .collect();

    let clear = top.0.combined - rival_title >= MARGIN || top.0.combined >= 0.95;
    if clear && same_title_other_artist.is_empty() {
        return Verdict::Confident(top.1);
    }
    let mut options = vec![top.1];
    options.extend(same_title_other_artist);
    options.extend(
        scored
            .iter()
            .skip(1)
            .filter(|s| s.0.title >= TITLE_GATE)
            .map(|s| s.1),
    );
    options.dedup_by(|a, b| std::ptr::eq(*a, *b));
    options.truncate(3);
    Verdict::Ambiguous(options)
}

#[cfg(test)]
#[path = "tests/matcher.rs"]
mod tests;
