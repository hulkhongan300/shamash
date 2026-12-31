[← Back to the README](../README.md)

# How it works

```
Discord voice (Opus @ 48 kHz) ──► songbird receive, decoded to 16 kHz mono
        │  one stream per speaker, never mixed
        ▼
┌─ per speaker, always on ─────────────────────────────────┐
│  VOICE DETECTOR (earshot): where speech starts and stops │
│  keeps every frame between, plus 300 ms of lead-in       │
│                                                          │
│  WAKE MODEL (small, resident): last 2 s of the utterance │
│  checked every 250 ms while the speaker is talking       │
└──────────────────────────────────────────────────────────┘
        │ a wake word, then "play" or another way to ask
        ▼
      tone 1 (880 Hz) and the music drops to 20%
        │
        │ the speaker finishes
        ▼
┌─ on demand ──────────────────────────────────────────────┐
│  REQUEST MODEL: the whole utterance, wake word included  │
│        ▼                                                 │
│  LLM rewrite (optional): misheard names → likely names   │
└──────────────────────────────────────────────────────────┘
        │
        ├── "groovy play" alone ───► tone 2 (988 Hz); the speaker's
        │                            next utterance is the request
        ▼
Parser: "groovy play <title> by <artist>" → request
        ▼
YouTube Music catalog: the song's real artist, title, length and video
        ▼
the song's own video, or YouTube uploads scored against that length
        │
        ├──► not confident: a chooser in the text channel
        ▼
stream (cached alongside) ──► songbird ──► next in the queue when it ends
```

## Hearing

Each speaker's audio is cut into whole utterances by a small neural voice
detector ([earshot](https://crates.io/crates/earshot)). Every sample between
the start and end of speech is kept, including the quiet stretches and 300 ms
from before the onset, so soft consonants and the first syllable reach the
model intact. A loudness gate would drop exactly those, and quiet speakers
entirely.

While someone talks, the small wake model checks the last two seconds every
250 ms. Once it hears the wake word, the whole utterance goes to the large
model when the speaker stops, so the request is transcribed in one piece, wake
word included.

The small model misses "groovy" in many accents. When a sentence ends and it
heard no wake word, the large model listens to that sentence once
(`SENTENCE_CHECK`). If it finds a request, the bot acts on it as usual, with the
tone after the sentence instead of during it. Anything else is dropped, and
only debug logging shows it.

An utterance ends after 640 ms of silence, but the large model starts after
256 ms. If nothing more is said, it has heard exactly what it would have, so the
words are ready about 0.4 s sooner. If the speaker carries on, that run is
thrown away and the whole utterance is transcribed again.

Only the wake word followed by a way to ask for a song counts ("play", "could
you play", "put on"), so "that's so groovy" plays no tone and leaves the music
alone. Both models are checked by sound, not spelling: the small one spells
"groovy play" wrong more often than right ("ruby play", "rove played"). "Plays"
and a glued "playbohemian" count too, so "Ruby plays the violin" queues a song. See
[Choosing wake words](configuration.md#choosing-wake-words).

## Resolving the request

Speech-to-text mishears names, and a YouTube search on misheard words returns
whatever matched those letters. A music catalog, though, is a list of real
songs. Before anything is searched for, the request is looked up in YouTube
Music's song search, which returns the artist's own spelling of the title, the
track's running time, its play count, and the video the song is on. A match
that does not agree closely enough with what was heard is discarded in favour
of the transcript.

The search goes out as several queries at once: the free text, the artist's
name when it was heard right and the title was not, and the title alone when no
artist was named. The lookup has a 2.5 s budget (`RESOLVE_BUDGET_MS`). A slow
or failing catalog never blocks a request: the bot carries on with the words
it heard.

"Dracula (feat. JENNIE)" and "Dracula" are different recordings with the same
name. When both are listed, the plain title is taken as the song, so a request
for Dracula does not play the feature.

" by " is part of more song titles than you would think (*Stand By Me*, *By The
Way*), so the bot keeps every way of splitting the request and tries each in
turn. "stand by me by ben e king" is first tried as *Ben E. King — Stand By Me*.

Some titles are not distinctive. "Look at Me" has been recorded by Naughty Boy,
Tems, The Neighbourhood and others, and a request that names no artist gives
the catalog nothing to choose by. The bot plays the recording with at least 3
times the plays of the others. When none is that far ahead, it offers the
choices, most played first. `AMBIGUOUS_POLICY=ask` always offers them, and
`auto` always plays the most-played one.

## Albums

Every spoken request is also looked up in YouTube Music's album search, at the
same time as the song search, so it adds no wait. The album and the song are
then weighed against each other:

| Song found | Artist named | Result |
| --- | --- | --- |
| none | yes | the album plays |
| none | no | the album is offered in a chooser |
| several | either | a chooser, with the album first |
| one | yes | a chooser: the song or the album |
| one | no | the song plays |

An album only counts when its title is what was said, near enough to survive
a mishearing ("blond" for *Blonde*). So "Look at Me by XXXTENTACION" stays the
song, and the album *LOOK AT ME: THE ALBUM* never makes it a question.
YouTube Music lists most songs as a single of their own, so singles never count
either: "Dracula by Tame Impala" is the song, not the two-track single. Saying
"album" changes both: only albums are searched, and a single counts.

An album plays from its own playlist on YouTube Music, queued in order, the same
way a pasted album link is. The bot lists it itself, and leaves it to `yt-dlp`
when that fails.

## Spotify links

Spotify's audio cannot be streamed, so a link is only read for its titles,
artists and running times, from the page Spotify serves for embedded players.
That page needs no account, but it is not an official API and can change. A
`spotify.link` short link is followed first, to the page that names the real one.

An album is looked up in YouTube Music's album search, and each track takes the
video there with the same title and a running time within four seconds. Songs
the album lacks there, single songs and playlists are looked up one at a time in
YouTube Music's song search, by title, artist, version and running time. The
credited names decide between equals: Cesária Evora's *Sodade* and her duet of it
with Bonga both run 295 s. Only a song missing there too is searched for on
YouTube and ranked as described below, and a score under `MATCH_THRESHOLD` is
reported instead of played.

## Choosing the upload

Ranking YouTube results by views picks the official video when the album track
was meant, and a remix when the original was. A search for *Tame Impala
Dracula*:

| result | length | views |
| --- | --- | --- |
| Official Video | 234 s | 75.5 M |
| JENNIE Remix (Lyrics) | 211 s | 50.8 M |
| **Dracula**, artist's channel | **206 s** | 2.8 M |

The catalog says the song runs 206 s, so the top two are not that song. When
the catalog knows the song's own video, that video is played directly. A video
search also tends to miss it: for *Tame Impala Dracula*, the artist's own audio
upload was ninth, behind a stranger's re-upload of the same audio.

Otherwise YouTube results are scored mainly on running time, then channel,
title and type of media. Views count only a little, to break ties.

Below `MATCH_THRESHOLD` the bot asks instead of playing. When the catalog did
not know the song, nothing plays unless someone presses a choice: without a verified
running time, the scorer cannot tell the studio recording from a remix of it.

## Playback and caching

A song usually plays before it is cached. The bot asks YouTube for the video's
AAC stream itself, in about 0.1 s, and leaves it to yt-dlp when YouTube refuses.
The stream is played straight from YouTube while it is written to the cache in
the background, so the first audio arrives after a few kilobytes instead of the
whole file. The next song in the queue is cached while the current one plays, so
it starts from disk.

The stream URL is signed and expires. If YouTube answers 403, or nothing
arrives within 2.5 s, the bot opens a new YouTube session and asks again, since
YouTube refuses every URL of some sessions. If that fails too, yt-dlp fetches a
stream URL, and as a last resort the song is downloaded and played from the
cache.

Each song is cached under its video id in `$XDG_CACHE_HOME/shamash/` (by
default `~/.cache/shamash/`). The newest few downloads are kept, so a repeated
request is instant and the cache does not grow without bound.
