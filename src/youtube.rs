//! YouTube through innertube-rs as the `visionos` client, whose audio URLs need no cipher; callers fall back to yt-dlp.

use crate::fetch::Streamable;
use crate::playlist::Playlist;
use crate::resolve::CatalogTrack;
use crate::search::Candidate;
use anyhow::Context;
use innertube_rs::endpoints::{player, playlist, search};
use innertube_rs::{
    GetVideoInfoOptions, PlayerResponse, PlaylistView, SearchFilters, SearchResultItem,
    SearchTypeFilter, SearchVideoItem, Session, SessionOptions, StreamingFormat, VideoDetails,
};
use reqwest::header::HeaderMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

/// The longest one audio lookup may take before yt-dlp is used instead.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);

/// The client whose audio URLs need no solving; see the module docs.
const AUDIO_CLIENT: &str = "VISIONOS";

/// The shared connection; a bare `Session`, as visionos needs no player script.
static CLIENT: Mutex<Option<Arc<Session>>> = Mutex::const_new(None);

/// The shared connection, opened on first use and retried if that failed.
async fn client() -> anyhow::Result<Arc<Session>> {
    let mut client = CLIENT.lock().await;
    if let Some(session) = &*client {
        return Ok(session.clone());
    }
    let session = tokio::time::timeout(LOOKUP_TIMEOUT, Session::create(session_options()))
        .await
        .context("innertube setup took too long")?
        .context("innertube setup failed")?;
    Ok(client.insert(Arc::new(session)).clone())
}

/// Opens a new session next time: YouTube refuses the URLs of about one session in five for as long as it lives.
pub async fn renew_session() {
    CLIENT.lock().await.take();
}

/// Opens the session now if there is none, for a request on its way.
pub async fn warm_up() {
    if let Err(e) = client().await {
        tracing::debug!("could not open an innertube session early: {e:#}");
    }
}

/// A cookie, even empty, stops innertube-rs from reading `.env`, which holds the Discord token.
fn session_options() -> SessionOptions {
    SessionOptions {
        cookie: Some(String::new()),
        // Otherwise a failed setup returns a session that serves nothing, kept until restart.
        fail_fast: Some(true),
        ..Default::default()
    }
}

/// The first `count` videos YouTube finds for `query`, within `budget`.
pub async fn search(query: &str, count: usize, budget: Duration) -> anyhow::Result<Vec<Candidate>> {
    // Videos only, as yt-dlp's `ytsearch` asks; a mixed page ranks the plain audio upload lower.
    let filters = SearchFilters {
        search_type: Some(SearchTypeFilter::Video),
        ..Default::default()
    };
    let found = tokio::time::timeout(budget, async {
        anyhow::Ok(
            search::search_with_filters(&*client().await?, query, Some(&filters), None).await?,
        )
    })
    .await
    .map_err(|_| anyhow::anyhow!("innertube search for '{query}' took longer than {budget:?}"))?
    .with_context(|| format!("innertube search for '{query}' failed"))?;

    Ok(found
        .items
        .into_iter()
        .filter_map(|item| match item {
            SearchResultItem::Video(video) => Some(candidate(video)),
            _ => None,
        })
        .take(count)
        .collect())
}

/// The first page, up to 100 videos, of a playlist or album: more than the queue holds.
pub async fn playlist(id: &str) -> anyhow::Result<Playlist> {
    let view = tokio::time::timeout(LOOKUP_TIMEOUT, async {
        anyhow::Ok(playlist::get_playlist(&*client().await?, id).await?)
    })
    .await
    .map_err(|_| anyhow::anyhow!("innertube took longer than {LOOKUP_TIMEOUT:?}"))??;
    listing(view)
}

fn listing(view: PlaylistView) -> anyhow::Result<Playlist> {
    // A Mix is made up as it plays, so its page lists nothing dependable.
    anyhow::ensure!(!view.is_mix, "that is a Mix");
    anyhow::ensure!(!view.videos.is_empty(), "the page lists no videos");
    let rows = view.videos.len();
    let more = view.continuation_token.is_some();
    let tracks: Vec<CatalogTrack> = view
        .videos
        .into_iter()
        .filter(|video| video.is_playable)
        .map(|video| CatalogTrack {
            artist: video.author,
            title: video.title,
            duration_secs: video.duration_ms.map(|ms| ms as f64 / 1000.0),
            popularity: None,
            video_id: Some(video.id),
        })
        .collect();
    Ok(Playlist {
        title: view.title,
        unavailable: rows - tracks.len(),
        unread: match view.video_count {
            Some(count) if more => (count as usize).saturating_sub(rows),
            _ => 0,
        },
        tracks,
    })
}

/// A search hit in the shape the scorer reads.
fn candidate(video: SearchVideoItem) -> Candidate {
    Candidate {
        title: Some(video.title).filter(|title| !title.trim().is_empty()),
        url: format!("https://www.youtube.com/watch?v={}", video.video_id),
        view_count: video.view_count.as_deref().and_then(views),
        duration: video.duration.as_deref().and_then(seconds),
        channel: Some(video.author).filter(|author| !author.trim().is_empty()),
        id: Some(video.video_id),
    }
}

/// `"3:54"` or `"1:02:03"` as seconds; `None` for anything else, such as `"LIVE"`.
pub fn seconds(text: &str) -> Option<f64> {
    text.trim().split(':').try_fold(0.0, |total, part| {
        Some(total * 60.0 + f64::from(part.parse::<u32>().ok()?))
    })
}

/// `"99,473,181 views"` as a count; `None` for an abbreviated `"1.2M views"` or `"No views"`.
pub fn views(text: &str) -> Option<u64> {
    text.split_whitespace()
        .next()?
        .replace(',', "")
        .parse()
        .ok()
}

/// The title, channel, length and link of `video_id`, or `None` if YouTube does not give them.
pub async fn describe(video_id: &str) -> Option<Candidate> {
    match player_response(video_id).await {
        Ok(info) => described(info.video_details?),
        Err(e) => {
            tracing::info!("innertube could not describe {video_id}: {e:#}");
            None
        }
    }
}

/// A video's own details in the shape a search hit has.
fn described(video: VideoDetails) -> Option<Candidate> {
    let given = |text: String| Some(text).filter(|text| !text.trim().is_empty());
    Some(Candidate {
        title: Some(given(video.title)?),
        url: format!("https://www.youtube.com/watch?v={}", video.video_id),
        view_count: video.view_count.as_deref().and_then(views),
        // A live stream's length is zero.
        duration: seconds(&video.length_seconds).filter(|length| *length > 0.0),
        channel: given(video.author),
        id: Some(video.video_id),
    })
}

/// YouTube's answer about `video_id`: its details and its formats.
async fn player_response(video_id: &str) -> anyhow::Result<PlayerResponse> {
    let options = GetVideoInfoOptions {
        client: Some(AUDIO_CLIENT.to_string()),
        ..Default::default()
    };
    tokio::time::timeout(LOOKUP_TIMEOUT, async {
        // No signature timestamp: it only matters for scrambled URLs, which visionos never sends.
        anyhow::Ok(
            player::fetch_player_response_with_options(
                &*client().await?,
                video_id,
                None,
                Some(&options),
            )
            .await?,
        )
    })
    .await
    .map_err(|_| anyhow::anyhow!("innertube took longer than {LOOKUP_TIMEOUT:?}"))?
}

/// The audio of `video_id` to stream, or why there is none.
pub async fn streamable(video_id: &str) -> anyhow::Result<Streamable> {
    let formats = player_response(video_id)
        .await?
        .streaming_data
        .map(|data| data.adaptive_formats)
        .unwrap_or_default();
    pick(&formats).with_context(|| {
        format!(
            "no direct AAC-LC stereo audio among {} formats",
            formats.len()
        )
    })
}

/// The best AAC-LC stereo format with a direct URL and a size; Symphonia fails on HE-AAC and surround.
pub fn pick(formats: &[StreamingFormat]) -> Option<Streamable> {
    formats
        .iter()
        .filter(|format| {
            format.mime_type.starts_with("audio/mp4")
                && format.mime_type.contains("mp4a.40.2")
                && format.audio_channels.unwrap_or(2) <= 2
                && format.signature_cipher.is_none()
                && format.cipher.is_none()
                && format.drm_families.is_none()
                && !format.is_drc.unwrap_or(false)
                && format
                    .audio_track
                    .as_ref()
                    .is_none_or(|track| track.audio_is_default)
        })
        .filter_map(|format| {
            Some((
                format.bitrate,
                Streamable {
                    url: format.url.clone()?,
                    headers: HeaderMap::new(),
                    ext: "m4a".to_string(),
                    length: format
                        .content_length
                        .as_deref()?
                        .parse()
                        .ok()
                        .filter(|length| *length > 0)?,
                },
            ))
        })
        .max_by_key(|(bitrate, _)| *bitrate)
        .map(|(_, stream)| stream)
}

#[cfg(test)]
#[path = "tests/youtube.rs"]
mod tests;
