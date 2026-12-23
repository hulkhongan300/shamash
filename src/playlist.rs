//! Links pasted into `/play` (video, playlist or album); also lists spoken albums.

use crate::matcher;
use crate::resolve::CatalogTrack;
use crate::search::DURATION_TOLERANCE_SECS;
use anyhow::Context as _;
use std::time::Duration;
use tokio::process::Command;

const LIST_TIMEOUT: Duration = Duration::from_secs(30);

fn is_youtube_host(host: &str) -> bool {
    matches!(
        host,
        "youtube.com" | "www.youtube.com" | "m.youtube.com" | "music.youtube.com"
    )
}

fn is_video_id(id: &str) -> bool {
    id.len() == 11
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}

/// YouTube's are 13 to 72 chars (`PL…`, `OLAK5uy_…`, `RD…`); bounds are loose on purpose.
fn is_list_id(id: &str) -> bool {
    (2..=128).contains(&id.len())
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}

pub(crate) fn parse(text: &str) -> Option<reqwest::Url> {
    let url = reqwest::Url::parse(text.trim()).ok()?;
    matches!(url.scheme(), "http" | "https").then_some(url)
}

/// Video id from a YouTube link; never from a bare word, so `/play dracula` searches.
pub fn video_id(text: &str) -> Option<String> {
    let url = parse(text)?;
    let host = url.host_str()?;
    let id = if host == "youtu.be" {
        url.path_segments()?.next()?.to_string()
    } else if is_youtube_host(host) {
        let mut segments = url.path_segments()?;
        match segments.next()? {
            "watch" => url
                .query_pairs()
                .find(|(key, _)| key == "v")
                .map(|(_, v)| v.into_owned())?,
            "shorts" | "live" | "embed" => segments.next()?.to_string(),
            _ => return None,
        }
    } else {
        return None;
    };
    is_video_id(&id).then_some(id)
}

/// Listing URL for a playlist or album link; `watch?v=…&list=…` is a shared song, not a playlist.
pub fn playlist_url(text: &str) -> Option<String> {
    let url = parse(text)?;
    if !is_youtube_host(url.host_str()?) {
        return None;
    }
    let mut segments = url.path_segments()?;
    match segments.next()? {
        "playlist" => {
            let list = url
                .query_pairs()
                .find(|(key, _)| key == "list")
                .map(|(_, v)| v.into_owned())?;
            is_list_id(&list).then(|| format!("https://www.youtube.com/playlist?list={list}"))
        }
        "browse" => {
            let id = segments.next()?;
            (id.starts_with("MPREb") && is_list_id(id))
                .then(|| format!("https://music.youtube.com/browse/{id}"))
        }
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Playlist {
    pub title: String,
    /// Those without a video id are searched for when their turn comes.
    pub tracks: Vec<CatalogTrack>,
    /// Private, deleted, or id-less entries left out.
    pub unavailable: usize,
}

/// Lists a playlist without downloading anything.
pub async fn list(url: &str) -> anyhow::Result<Playlist> {
    let mut command = Command::new("yt-dlp");
    command
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null())
        .args(["--flat-playlist", "--dump-single-json", "--no-warnings"])
        .arg(url);
    let output = tokio::time::timeout(LIST_TIMEOUT, command.output())
        .await
        .map_err(|_| anyhow::anyhow!("listing {url} took longer than {LIST_TIMEOUT:?}"))?
        .with_context(|| format!("could not run yt-dlp to list {url}"))?;
    anyhow::ensure!(
        output.status.success(),
        "yt-dlp could not list {url}: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout)
        .context("yt-dlp printed something other than JSON")?;
    parse_listing(&json)
}

fn parse_listing(json: &serde_json::Value) -> anyhow::Result<Playlist> {
    let entries = json
        .get("entries")
        .and_then(|e| e.as_array())
        .context("that link is not a playlist")?;
    let mut tracks = Vec::new();
    let mut unavailable = 0;
    for entry in entries {
        let id = entry.get("id").and_then(|v| v.as_str()).unwrap_or_default();
        let title = entry
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        // Private/deleted videos keep a slot with a placeholder title.
        let gone = matches!(title, "[Private video]" | "[Deleted video]");
        if !is_video_id(id) || gone {
            unavailable += 1;
            continue;
        }
        tracks.push(CatalogTrack {
            artist: entry
                .get("channel")
                .or_else(|| entry.get("uploader"))
                .and_then(|v| v.as_str())
                .unwrap_or("unknown channel")
                .to_string(),
            title: title.to_string(),
            duration_secs: entry.get("duration").and_then(|v| v.as_f64()),
            popularity: None,
            video_id: Some(id.to_string()),
        });
    }
    let title = json
        .get("title")
        .and_then(|v| v.as_str())
        .filter(|t| !t.is_empty())
        .unwrap_or("the playlist")
        .to_string();
    Ok(Playlist {
        title,
        tracks,
        unavailable,
    })
}

/// Gives each of `tracks` the video of the same recording in `found`: same title, closest running time.
pub fn adopt_videos(tracks: &mut [CatalogTrack], found: &[CatalogTrack]) {
    for track in tracks {
        let title = matcher::normalize(&track.title);
        track.video_id = found
            .iter()
            .filter(|video| matcher::normalize(&video.title) == title)
            .filter_map(|video| {
                let gap = (video.duration_secs? - track.duration_secs?).abs();
                (gap <= DURATION_TOLERANCE_SECS).then_some((gap, video))
            })
            .min_by(|(a, _), (b, _)| a.total_cmp(b))
            .and_then(|(_, video)| video.video_id.clone());
    }
}

/// Tracks that fit the queue; cut from the end so an album starts at track one.
pub fn fitting(listed: usize, waiting: usize, max_queue: usize) -> usize {
    listed.min(max_queue.saturating_sub(waiting))
}

#[cfg(test)]
#[path = "tests/playlist.rs"]
mod tests;
