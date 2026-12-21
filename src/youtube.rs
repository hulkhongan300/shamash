//! YouTube through innertube-rs, in the bot's own process: search, and one video's audio URL.
//!
//! The audio is asked for as the `visionos` client, whose URLs are direct (no JS challenge,
//! no cipher) and serve at once, so there is no opening 403 to wait out. Every caller falls
//! back to yt-dlp when this fails, since YouTube changes its API without notice.

use crate::fetch::Streamable;
use crate::search::Candidate;
use anyhow::Context;
use innertube_rs::endpoints::{player, search};
use innertube_rs::{
    GetVideoInfoOptions, SearchFilters, SearchResultItem, SearchTypeFilter, SearchVideoItem,
    Session, SessionOptions, StreamingFormat,
};
use reqwest::header::HeaderMap;
use std::time::Duration;
use tokio::sync::OnceCell;

/// The longest one audio lookup may take before yt-dlp is used instead.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);

/// The client whose audio URLs need no solving; see the module docs.
const AUDIO_CLIENT: &str = "VISIONOS";

/// The shared connection, opened on first use (~0.2 s); a failed open is retried on the next call.
///
/// A bare `Session`, not `Innertube::new()`: that also downloads YouTube's player script and
/// starts a JavaScript engine to unscramble URLs, which visionos URLs never need.
async fn client() -> anyhow::Result<&'static Session> {
    static CLIENT: OnceCell<Session> = OnceCell::const_new();
    CLIENT
        .get_or_try_init(|| async {
            tokio::time::timeout(LOOKUP_TIMEOUT, Session::create(session_options()))
                .await
                .context("innertube setup took too long")?
                .context("innertube setup failed")
        })
        .await
}

/// Options for the connection. A cookie, even empty, stops innertube-rs from reading `.env`
/// (which holds the Discord token) into the environment in search of one.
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
        anyhow::Ok(search::search_with_filters(client().await?, query, Some(&filters), None).await?)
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

/// The audio of `video_id` to stream, or why there is none.
pub async fn streamable(video_id: &str) -> anyhow::Result<Streamable> {
    let options = GetVideoInfoOptions {
        client: Some(AUDIO_CLIENT.to_string()),
        ..Default::default()
    };
    let info = tokio::time::timeout(LOOKUP_TIMEOUT, async {
        // No signature timestamp: it only matters for scrambled URLs, which visionos never sends.
        anyhow::Ok(
            player::fetch_player_response_with_options(
                client().await?,
                video_id,
                None,
                Some(&options),
            )
            .await?,
        )
    })
    .await
    .map_err(|_| anyhow::anyhow!("innertube took longer than {LOOKUP_TIMEOUT:?}"))??;

    let formats = info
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

/// The highest-bitrate AAC-LC stereo format with a direct URL and a size.
///
/// Narrower than `fetch::pick_streamable`: Symphonia fails on HE-AAC (40.5) and surround, and
/// anything else is left to yt-dlp. The default audio track only, so a dubbed video plays as uploaded.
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
