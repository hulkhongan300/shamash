use std::collections::HashSet;

/// A music request extracted from a spoken command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayRequest {
    /// The search query to send to the music source.
    pub query: String,
    /// The detected title, when the transcript had "play <title> by <artist>".
    pub title: Option<String>,
    /// The detected artist, when the transcript had "play <title> by <artist>".
    pub artist: Option<String>,
    /// Every "<title> by <artist>" reading, since "by" may belong to the title.
    pub splits: Vec<(String, String)>,
}

/// The verb a rewriter may repeat before the request.
const PLAY_VERB: &str = "play";

/// Polite openers allowed between the wake word and the verb: "groovy, could you play".
const ASKS: &[&[&str]] = &[
    &["can", "you"],
    &["could", "you"],
    &["would", "you"],
    &["will", "you"],
    // Portuguese: "groovy, podes tocar".
    &["podes"],
    &["pode"],
    &["podias"],
    &["consegues"],
];

/// "please", in English or Portuguese, before the verb.
const PLEASE: &[&[&str]] = &[&["please"], &["por", "favor"]];

/// Verbs that ask for a song; not "queue", which the wake model runs into the next word.
const VERBS: &[&[&str]] = &[
    &["play"],
    &["played"],
    &["plays"],
    &["put", "on"],
    &["throw", "on"],
    &["toca"],
    &["toka"],
    &["tocar"],
    &["põe"],
    &["poe"],
    &["coloca"],
    &["mete"],
    // After "podes" the verb is an infinitive.
    &["pôr"],
    &["colocar"],
    &["meter"],
];

/// Portuguese words between the verb and the title: "põe a tocar X", "toca a música X".
const TITLE_LEADS: &[&[&str]] = &[&["a", "tocar"], &["a", "música"], &["a", "musica"]];

/// Real words starting "play", which are not "play" glued to a title.
const PLAY_WORDS: &[&str] = &[
    "plays",
    "played",
    "playing",
    "player",
    "players",
    "playlist",
    "playlists",
    "playground",
    "playback",
    "playstation",
    "playful",
    "playoff",
    "playoffs",
    "playtime",
    "playboy",
    "playbook",
    "playmate",
];

/// A spoken command that controls playback instead of asking for a song.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    /// "groovy skip": the next song in the queue.
    Skip,
    /// "groovy stop": stop, clear the queue and leave the voice channel.
    Stop,
    /// "groovy lock": ignore voice commands until "groovy unlock".
    Lock,
    /// "groovy unlock": listen for voice commands again.
    Unlock,
    /// "groovy version": post the running build in the text channel.
    Version,
    /// "groovy pause": pause the song playing.
    Pause,
    /// "groovy resume": carry on with the paused song.
    Resume,
}

/// Control words after the wake word, with the "-ed" spellings the models write.
const CONTROLS: &[(&[&str], Control)] = &[
    (&["skip"], Control::Skip),
    (&["skipped"], Control::Skip),
    (&["next"], Control::Skip),
    (&["skip", "to", "the", "next"], Control::Skip),
    (&["stop"], Control::Stop),
    (&["stopped"], Control::Stop),
    (&["stop", "playing"], Control::Stop),
    (&["lock"], Control::Lock),
    (&["locked"], Control::Lock),
    (&["unlock"], Control::Unlock),
    (&["unlocked"], Control::Unlock),
    (&["un", "lock"], Control::Unlock),
    (&["pause"], Control::Pause),
    (&["paused"], Control::Pause),
    (&["resume"], Control::Resume),
    (&["resumed"], Control::Resume),
    (&["unpause"], Control::Resume),
    (&["un", "pause"], Control::Resume),
    (&["continue"], Control::Resume),
    (&["continue", "playing"], Control::Resume),
    (&["passa"], Control::Skip),
    (&["passar"], Control::Skip),
    (&["próxima"], Control::Skip),
    (&["proxima"], Control::Skip),
    (&["salta"], Control::Skip),
    (&["saltar"], Control::Skip),
    (&["para"], Control::Stop),
    (&["pára"], Control::Stop),
    (&["parar"], Control::Stop),
    (&["para", "de", "tocar"], Control::Stop),
    (&["parar", "de", "tocar"], Control::Stop),
    (&["pausa"], Control::Pause),
    (&["pausar"], Control::Pause),
    (&["continua"], Control::Resume),
    (&["continuar"], Control::Resume),
    (&["version"], Control::Version),
    (&["your", "version"], Control::Version),
    (&["what", "version"], Control::Version),
    (&["whats", "your", "version"], Control::Version),
    (&["what", "is", "your", "version"], Control::Version),
    (&["tell", "me", "your", "version"], Control::Version),
    (&["what", "version", "are", "you"], Control::Version),
    (&["what", "version", "are", "you", "on"], Control::Version),
    (
        &["what", "version", "are", "you", "running"],
        Control::Version,
    ),
];

/// What a play verb asks for that is no title: "play the next song", "põe em pausa".
const PLAY_CONTROLS: &[(&[&str], Control)] = &[
    (&["next"], Control::Skip),
    (&["the", "next"], Control::Skip),
    (&["a", "próxima"], Control::Skip),
    (&["a", "proxima"], Control::Skip),
    (&["em", "pausa"], Control::Pause),
];

/// Words that may follow a control: "skip this song", "stop the music please", "passa à frente".
const TAILS: &[&str] = &[
    "this", "that", "the", "song", "track", "one", "music", "it", "please", "a", "à", "frente",
    "esta", "essa", "música", "musica", "canção", "por", "favor",
];

/// `words` without a leading "[please] [could you] [please]".
fn after_ask<'a>(words: &'a [&'a str]) -> &'a [&'a str] {
    [PLEASE, ASKS, PLEASE]
        .iter()
        .fold(words, |words, openers| after_any(words, openers))
}

/// `words` without the first of `openers` they start with.
fn after_any<'a>(words: &'a [&'a str], openers: &[&[&'a str]]) -> &'a [&'a str] {
    openers
        .iter()
        .find_map(|opener| words.strip_prefix(*opener))
        .unwrap_or(words)
}

/// What follows "[please] [could you] [please] <verb>" at the start of `words`, if a verb is there.
fn after_verb<'a>(words: &'a [&'a str]) -> Option<&'a [&'a str]> {
    let words = after_ask(words);
    let rest = VERBS.iter().find_map(|verb| words.strip_prefix(*verb))?;
    let title = after_any(rest, TITLE_LEADS);
    Some(if title.is_empty() { rest } else { title })
}

/// The control when `words` are exactly "[could you] [please] <control> [tails]", so chatter can't trigger one.
fn control_word(words: &[&str], inflected: bool) -> Option<Control> {
    let mut words = after_ask(words);
    loop {
        let control = CONTROLS
            .iter()
            .find(|(said, _)| words == *said && (inflected || !said[0].ends_with("ed")));
        let play_control = || {
            VERBS.iter().find_map(|verb| {
                let asked = words.strip_prefix(*verb)?;
                PLAY_CONTROLS.iter().find(|(said, _)| asked == *said)
            })
        };
        if let Some((_, control)) = control.or_else(play_control) {
            return Some(*control);
        }
        let (last, rest) = words.split_last()?;
        if !TAILS.contains(last) {
            return None;
        }
        words = rest;
    }
}

/// Whether `heard` could be a model's spelling of `wake`, compared by consonants since models drop the first one.
fn sounds_like(heard: &str, wake: &str) -> bool {
    if heard == wake {
        return true;
    }
    let ends_in_vowel = |word: &str| word.ends_with(['a', 'e', 'i', 'o', 'u', 'y', 'w']);
    let back_vowel =
        |word: &str| matches!(word.chars().find(|c| "aeiou".contains(*c)), Some('o' | 'u'));
    let (h, w) = (consonants(heard), consonants(wake));
    w.len() >= 3
        && ends_in_vowel(heard) == ends_in_vowel(wake)
        // "Gravy" keeps groovy's first letter and every consonant, so its vowel may differ.
        && (back_vowel(heard) == back_vowel(wake) || (h == w && heard.chars().next() == wake.chars().next()))
        && (h == w || h[..] == w[1..] || (h.len() == w.len() && h[1..] == w[1..]))
}

/// A word's consonants, with letters that sound alike merged and repeats dropped.
fn consonants(word: &str) -> Vec<char> {
    let mut out: Vec<char> = Vec::new();
    for c in word.chars() {
        let c = match c {
            'b' | 'f' | 'p' | 'v' => 'v',
            'c' | 'g' | 'j' | 'k' | 'q' => 'g',
            'd' | 't' => 't',
            's' | 'x' | 'z' => 's',
            'l' | 'm' | 'n' | 'r' => c,
            _ => continue,
        };
        if out.last() != Some(&c) {
            out.push(c);
        }
    }
    out
}

/// Drops a trailing "Come on." that is its own sentence, which Whisper adds; a title may end in the words.
fn without_trailing_aside(mut text: &str) -> &str {
    while let Some((rest, last)) = text
        .trim_end_matches(|c: char| !c.is_alphanumeric())
        .rsplit_once(['.', '!', '?'])
        && last.trim().eq_ignore_ascii_case("come on")
    {
        text = rest;
    }
    text
}

/// Why a transcript did not yield a play request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseMiss {
    /// No configured wake word was heard.
    NoWakeWord,
    /// The wake word was heard, but "play" never followed it.
    NoPlayVerb,
    /// "play" was heard with nothing to play after it.
    EmptyRequest,
}

impl std::fmt::Display for ParseMiss {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let reason = match self {
            Self::NoWakeWord => "no wake word heard",
            Self::NoPlayVerb => "no \"play\" after the wake word",
            Self::EmptyRequest => "nothing to play after \"play\"",
        };
        f.write_str(reason)
    }
}

/// Turns transcripts into [`PlayRequest`]s: "<wake word> [could you] [please] play <request>".
#[derive(Debug, Clone)]
pub struct CommandParser {
    wake_words: HashSet<String>,
}

impl CommandParser {
    pub fn new(wake_words: impl IntoIterator<Item = String>) -> Self {
        Self {
            wake_words: wake_words
                .into_iter()
                .map(|w| w.to_ascii_lowercase())
                .collect(),
        }
    }

    /// Whether `word` is one of the configured wake words, heard exactly.
    fn is_wake_word(&self, word: &str) -> bool {
        self.wake_words.contains(word)
    }

    /// Where the request starts if `words[at]` sounds like a wake word and a verb and title follow; by sound, as models mangle the "g".
    fn request_start(&self, words: &[&str], at: usize) -> Option<usize> {
        if !self.sounds_like_wake(words[at]) || control_word(&words[at + 1..], true).is_some() {
            return None;
        }
        after_verb(&words[at + 1..]).map(|request| words.len() - request.len())
    }

    /// The words of normalized `text`, with "play" split off a title the model glued it to after the wake word.
    fn words<'a>(&self, text: &'a str) -> Vec<&'a str> {
        let mut words: Vec<&str> = Vec::new();
        for word in text.split(' ').filter(|w| !w.is_empty()) {
            match word.strip_prefix(PLAY_VERB) {
                Some(title)
                    if !title.is_empty()
                        && !PLAY_WORDS.contains(&word)
                        && words.last().is_some_and(|w| self.sounds_like_wake(w)) =>
                {
                    words.extend([PLAY_VERB, title]);
                }
                _ => words.push(word),
            }
        }
        words
    }

    fn sounds_like_wake(&self, word: &str) -> bool {
        self.wake_words.iter().any(|wake| sounds_like(word, wake))
    }

    /// The first "<wake word> <control>" in `text`; `exact` wants "stopped" and the like after the wake word itself, not a sound-alike.
    fn find_control(&self, text: &str, exact: bool) -> Option<Control> {
        let text = normalize(text);
        let words = self.words(&text);
        (0..words.len())
            .filter(|&at| self.sounds_like_wake(words[at]))
            .find_map(|at| control_word(&words[at + 1..], !exact || self.is_wake_word(words[at])))
    }

    /// The control in the request model's "groovy skip", "groovy stop" and so on; "Robbie stopped" is chatter.
    pub fn control(&self, transcript: &str) -> Option<Control> {
        self.find_control(transcript, true)
    }

    /// Whether the wake model's window holds "<wake word> unlock", the one command heard while locked.
    pub fn unlocks_on(&self, window: &str) -> bool {
        self.find_control(window, false) == Some(Control::Unlock)
    }

    /// The request in "<wake word> play <request>", or `None`.
    pub fn parse(&self, transcript: &str) -> Option<PlayRequest> {
        self.command(transcript).ok()
    }

    /// The request alone, with any wake word and "play" removed (rewriters keep them).
    pub fn strip_command(&self, transcript: &str) -> Option<String> {
        if let Ok(request) = self.command(transcript) {
            return Some(request.query);
        }
        let text = normalize(transcript);
        let mut words: &[&str] = &text
            .split(' ')
            .filter(|w| !w.is_empty())
            .collect::<Vec<_>>();
        if words.first().is_some_and(|w| self.is_wake_word(w)) {
            words = &words[1..];
        }
        if words.first() == Some(&PLAY_VERB) {
            words = &words[1..];
        }
        build_request(&words.join(" ")).map(|request| request.query)
    }

    /// Whether the wake model's window holds "<wake word> play", another way to ask, or a control.
    pub fn wakes_on(&self, window: &str) -> bool {
        let text = normalize(window);
        let words = self.words(&text);
        (0..words.len()).any(|at| self.request_start(&words, at).is_some())
            || self.find_control(window, false).is_some()
    }

    /// The words after the first "<wake word> play", or another way to ask, are the request.
    pub fn command(&self, transcript: &str) -> Result<PlayRequest, ParseMiss> {
        let text = normalize(transcript);
        let words = self.words(&text);
        let Some(start) = (0..words.len()).find_map(|at| self.request_start(&words, at)) else {
            return Err(if words.iter().any(|w| self.is_wake_word(w)) {
                ParseMiss::NoPlayVerb
            } else {
                ParseMiss::NoWakeWord
            });
        };
        build_request(&words[start..].join(" ")).ok_or(ParseMiss::EmptyRequest)
    }

    /// The request after "groovy play" and a pause; a repeated wake word, ask or verb is dropped.
    pub fn armed_request(&self, transcript: &str) -> Option<PlayRequest> {
        if let Ok(request) = self.command(transcript) {
            return Some(request);
        }
        let text = normalize(transcript);
        let words: Vec<&str> = text.split(' ').filter(|w| !w.is_empty()).collect();
        let skip = words.iter().take_while(|w| self.is_wake_word(w)).count();
        let rest = &words[skip..];
        build_request(&after_verb(rest).unwrap_or(rest).join(" "))
    }
}

/// Parses a bare typed request, cleaned like a spoken one so song memory keys match.
pub fn typed_request(text: &str) -> Option<PlayRequest> {
    build_request(&normalize(text))
}

/// What follows an "and" that surely starts another song: "and then", "and also", "and play", "e depois".
fn next_song<'a>(words: &'a [&'a str]) -> Option<&'a [&'a str]> {
    let linked = ["then", "also", "depois"]
        .iter()
        .find_map(|w| words.strip_prefix(&[*w]));
    after_verb(linked.unwrap_or(words)).or(linked)
}

/// The songs in "x and y": every "and" when `every`, else only before another verb, so "Me and Bobby McGee" stays whole.
pub fn songs(query: &str, every: bool) -> Vec<PlayRequest> {
    let words: Vec<&str> = query.split(' ').filter(|w| !w.is_empty()).collect();
    let mut parts = Vec::new();
    let (mut start, mut at) = (0, 0);
    while at < words.len() {
        let rest = &words[at + 1..];
        let next = match words[at] {
            "and" => next_song(rest).or(every.then_some(rest)),
            "e" => next_song(rest),
            _ => None,
        };
        match next {
            // "Now and Then by The Beatles": what is left of the title is its artist, not a song.
            Some(next) if next.first() != Some(&"by") || next.len() == rest.len() => {
                parts.push(&words[start..at]);
                start = words.len() - next.len();
                at = start;
            }
            _ => at += 1,
        }
    }
    parts.push(&words[start..]);
    parts
        .iter()
        .filter_map(|part| build_request(&part.join(" ")))
        .collect()
}

/// Album lead-ins before the title, longest first.
const ALBUM_LEADS: &[&[&str]] = &[
    &["the", "full", "album"],
    &["the", "whole", "album"],
    &["the", "album"],
    &["full", "album"],
    &["whole", "album"],
    &["album"],
];

/// The album a request explicitly asks for ("the album 17", "the 17 album", "17 by x album").
pub fn album_request(request: &PlayRequest) -> Option<PlayRequest> {
    let words: Vec<&str> = request.query.split(' ').filter(|w| !w.is_empty()).collect();
    if let Some(lead) = ALBUM_LEADS.iter().find(|lead| words.starts_with(lead)) {
        let mut rest = &words[lead.len()..];
        // "the album version of Dracula" is a song.
        if rest.first() == Some(&"version") {
            return None;
        }
        if rest
            .first()
            .is_some_and(|w| matches!(*w, "called" | "named"))
        {
            rest = &rest[1..];
        }
        return build_request(&rest.join(" "));
    }
    let at = words.iter().rposition(|w| *w == "album")?;
    let title = match words[..at] {
        ["the", ref title @ ..] => title,
        ref title => title,
    };
    if title.is_empty() {
        return None;
    }
    let artist = match words.get(at + 1) {
        None => None,
        Some(&"by") if words.len() > at + 2 => Some(&words[at + 2..]),
        Some(_) => return None,
    };
    let phrase = match artist {
        Some(artist) => format!("{} by {}", title.join(" "), artist.join(" ")),
        None => title.join(" "),
    };
    build_request(&phrase)
}

/// Turns the text after "play" into a request, or `None` if there is none.
fn build_request(rest: &str) -> Option<PlayRequest> {
    let rest = rest.trim();
    if rest.is_empty() {
        return None;
    }

    let splits = splits(rest);
    // The last " by " drives the query; the resolver still gets every split.
    let best = splits.first().cloned();
    let (title, artist) = match best {
        Some((title, artist)) => (Some(title.to_string()), Some(artist.to_string())),
        None => (None, None),
    };
    let query = match (&title, &artist) {
        (Some(title), Some(artist)) => format!("{title} by {artist}"),
        _ => rest.to_string(),
    };

    Some(PlayRequest {
        query,
        title,
        artist,
        splits,
    })
}

/// Every "<title> by <artist>" split, last " by " first ("Stand By Me" needs the others).
fn splits(phrase: &str) -> Vec<(String, String)> {
    let words: Vec<&str> = phrase.split_whitespace().collect();
    let mut out: Vec<(String, String)> = Vec::new();

    let at_by: Vec<usize> = words
        .iter()
        .enumerate()
        .filter(|(_, w)| **w == "by")
        .map(|(i, _)| i)
        .collect();
    for i in at_by.into_iter().rev() {
        let title = words[..i].join(" ");
        let artist = words[i + 1..].join(" ");
        if title.is_empty() || artist.is_empty() {
            continue;
        }
        out.push((title, artist));
    }
    out
}

/// Every reading of a phrase: its [`splits`] plus the whole phrase.
pub fn readings(phrase: &str) -> Vec<(Option<String>, Option<String>)> {
    let mut out: Vec<(Option<String>, Option<String>)> = Vec::new();
    for reading in splits(phrase)
        .into_iter()
        .map(|(title, artist)| (Some(title), Some(artist)))
        .chain([(None, Some(phrase.to_string()))])
    {
        if !out.contains(&reading) {
            out.push(reading);
        }
    }
    out
}

/// Lowercases and strips punctuation and a trailing aside, collapsing whitespace.
fn normalize(text: &str) -> String {
    let filtered: String = without_trailing_aside(text)
        .chars()
        .flat_map(char::to_lowercase)
        .filter(|c| c.is_alphanumeric() || c.is_whitespace())
        .collect();
    filtered.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
#[path = "tests/parser.rs"]
mod tests;
