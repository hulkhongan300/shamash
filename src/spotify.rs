//! Spotify links pasted into `/play`, read from Spotify's public embed page; the songs play from YouTube.

use crate::playlist::{self, Playlist};
use crate::resolve::CatalogTrack;
use anyhow::Context as _;
use serde_json::Value;
use std::time::Duration;

const READ_TIMEOUT: Duration = Duration::from_secs(10);

const NOT_PLAYABLE: &str = "only Spotify song, album and playlist links can be played";

const PAGE_CHANGED: &str = "Spotify's page is not laid out as expected, so the link can't be read";

/// What a Spotify link names.
#[derive(Debug, Clone, PartialEq)]
pub enum Linked {
    Song(CatalogTrack),
    Album { artist: String, album: Playlist },
    Playlist(Playlist),
}

/// Short share links, which lead to a page naming the real one.
const SHORT_HOSTS: [&str; 2] = ["spotify.link", "spotify.app.link"];

/// Whether `text` is a link to Spotify, playable or not: never words to search YouTube for.
pub fn is_link(text: &str) -> bool {
    playlist::parse(text)
        .and_then(|url| url.host_str().map(str::to_string))
        .is_some_and(|host| host == "open.spotify.com" || SHORT_HOSTS.contains(&host.as_str()))
}

/// The embed page of a Spotify song, album or playlist link.
pub fn embed_url(text: &str) -> Option<String> {
    let url = playlist::parse(text)?;
    if url.host_str()? != "open.spotify.com" {
        return None;
    }
    // Shared links may carry a locale, as in `/intl-pt/track/…`.
    let mut segments = url
        .path_segments()?
        .skip_while(|part| part.starts_with("intl-") || *part == "embed");
    let (kind, id) = (segments.next()?, segments.next()?);
    let known = matches!(kind, "track" | "album" | "playlist");
    let is_id = id.len() == 22 && id.bytes().all(|b| b.is_ascii_alphanumeric());
    (known && is_id).then(|| format!("https://open.spotify.com/embed/{kind}/{id}"))
}

/// Reads a Spotify song, album or playlist link, short or long; needs no account.
/// shortcut: the page lists a playlist's first 100 songs, enough until `MAX_QUEUE` passes that.
pub async fn read(link: &str) -> anyhow::Result<Linked> {
    let url = match embed_url(link) {
        Some(url) => url,
        None => {
            let short = playlist::parse(link)
                .filter(|url| url.host_str().is_some_and(|h| SHORT_HOSTS.contains(&h)))
                .context(NOT_PLAYABLE)?;
            linked_url(&page(short.as_str()).await?).context(NOT_PLAYABLE)?
        }
    };
    parse_page(&page(&url).await?)
}

/// The text of a Spotify page.
async fn page(url: &str) -> anyhow::Result<String> {
    // A browser's User-Agent gets a script instead of the redirect from a short link.
    reqwest::Client::builder()
        .user_agent(crate::config::HTTP_USER_AGENT)
        .timeout(READ_TIMEOUT)
        .build()?
        .get(url)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .context("Spotify did not answer")?
        .text()
        .await
        .context("Spotify's answer was cut off")
}

/// The embed page of the first song, album or playlist a short link's page names.
fn linked_url(page: &str) -> Option<String> {
    page.match_indices("https://open.spotify.com/")
        .find_map(|(at, _)| {
            let end = page[at..].find(['"', '\'', '<', '?', '&', '\\', ' ']);
            embed_url(&page[at..at + end.unwrap_or(page.len() - at)])
        })
}

fn parse_page(page: &str) -> anyhow::Result<Linked> {
    let json = page
        .split_once("id=\"__NEXT_DATA__\"")
        .and_then(|(_, rest)| rest.split_once('>'))
        .and_then(|(_, rest)| rest.split_once("</script>"))
        .map(|(json, _)| json)
        .context(PAGE_CHANGED)?;
    let data: Value = serde_json::from_str(json).context(PAGE_CHANGED)?;
    let props = data.pointer("/props/pageProps").context(PAGE_CHANGED)?;
    // A missing page still answers 200, with the real status inside.
    anyhow::ensure!(
        props.get("status").is_none(),
        "Spotify has nothing public at that link"
    );
    let entity = props.pointer("/state/data/entity").context(PAGE_CHANGED)?;

    let kind = text(entity, "type");
    if kind == "track" {
        let artist = entity
            .pointer("/artists/0/name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        return Ok(Linked::Song(song(entity, artist).context(PAGE_CHANGED)?));
    }

    let rows = entity
        .get("trackList")
        .and_then(Value::as_array)
        .context(PAGE_CHANGED)?;
    let tracks: Vec<CatalogTrack> = rows
        .iter()
        // A playlist can hold podcast episodes too.
        .filter(|row| text(row, "entityType") == "track")
        .filter_map(|row| song(row, lead_artist(text(row, "subtitle"))))
        .collect();
    let listing = Playlist {
        title: text(entity, "title").to_string(),
        unavailable: rows.len() - tracks.len(),
        tracks,
    };
    Ok(match kind {
        "album" => Linked::Album {
            artist: lead_artist(text(entity, "subtitle")).to_string(),
            album: listing,
        },
        _ => Linked::Playlist(listing),
    })
}

fn text<'a>(node: &'a Value, key: &str) -> &'a str {
    node.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// The first of several artists, as an upload's channel names one; a comma inside a name has a plain space after it.
fn lead_artist(artists: &str) -> &str {
    artists.split(",\u{a0}").next().unwrap_or_default()
}

fn song(node: &Value, artist: &str) -> Option<CatalogTrack> {
    let title = Some(text(node, "title")).filter(|title| !title.trim().is_empty())?;
    Some(CatalogTrack {
        artist: artist.to_string(),
        // Spotify's "Song - Live" is "Song (Live)" on YouTube, which is how the matcher reads versions.
        title: match title.split_once(" - ") {
            Some((name, version)) => format!("{name} ({version})"),
            None => title.to_string(),
        },
        duration_secs: node
            .get("duration")
            .and_then(Value::as_f64)
            .filter(|ms| *ms > 0.0)
            .map(|ms| ms / 1000.0),
        popularity: None,
        video_id: None,
    })
}

#[cfg(test)]
#[path = "tests/spotify.rs"]
mod tests;
