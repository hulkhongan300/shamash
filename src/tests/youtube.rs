use super::*;
use innertube_rs::models::format::AudioTrack;

fn audio(mime: &str, bitrate: u64) -> StreamingFormat {
    StreamingFormat {
        mime_type: mime.to_string(),
        bitrate,
        url: Some(format!("https://example.invalid/{bitrate}")),
        content_length: Some("3289735".to_string()),
        audio_channels: Some(2),
        ..Default::default()
    }
}

#[test]
fn the_connection_never_reads_dot_env() {
    // innertube-rs loads `.env`, home of the Discord token, only when no cookie is given.
    assert!(session_options().cookie.is_some());
}

#[test]
fn a_failed_connection_is_an_error_so_it_is_retried() {
    assert_eq!(session_options().fail_fast, Some(true));
}

#[test]
fn a_running_time_is_read_as_seconds() {
    assert_eq!(seconds("3:54"), Some(234.0));
    assert_eq!(seconds("1:02:03"), Some(3723.0));
    assert_eq!(seconds("0:07"), Some(7.0));
    assert_eq!(seconds("LIVE"), None);
    assert_eq!(seconds(""), None);
}

#[test]
fn only_an_exact_view_count_is_read() {
    assert_eq!(views("99,473,181 views"), Some(99_473_181));
    assert_eq!(views("1 view"), Some(1));
    assert_eq!(views("1.2M views"), None);
    assert_eq!(views("No views"), None);
}

#[test]
fn a_search_hit_becomes_a_candidate() {
    let hit = candidate(SearchVideoItem {
        video_id: "xnP7qKxwzjg".to_string(),
        title: "Tame Impala - Dracula (Official Video)".to_string(),
        author: "Tame Impala".to_string(),
        channel_id: "UC".to_string(),
        duration: Some("3:54".to_string()),
        view_count: Some("99,473,181 views".to_string()),
        published_time: None,
        thumbnails: Vec::new(),
        progress_percent: None,
    });
    assert_eq!(hit.video_id(), Some("xnP7qKxwzjg"));
    assert_eq!(hit.url, "https://www.youtube.com/watch?v=xnP7qKxwzjg");
    assert_eq!(hit.channel(), "Tame Impala");
    assert_eq!(hit.duration, Some(234.0));
    assert_eq!(hit.view_count, Some(99_473_181));
}

#[test]
fn a_videos_details_become_a_candidate() {
    let details = |title: &str, length: &str| {
        serde_json::from_value(serde_json::json!({
            "videoId": "xnP7qKxwzjg", "title": title, "lengthSeconds": length,
            "channelId": "UC", "author": "Tame Impala", "viewCount": "99473181",
        }))
        .unwrap()
    };
    let found = described(details("Dracula", "234")).unwrap();
    assert_eq!(found.title(), "Dracula");
    assert_eq!(found.channel(), "Tame Impala");
    assert_eq!(found.duration, Some(234.0));
    assert_eq!(found.url, "https://www.youtube.com/watch?v=xnP7qKxwzjg");
    assert_eq!(described(details("Live now", "0")).unwrap().duration, None);
    assert!(described(details("", "234")).is_none(), "nothing to show");
}

#[test]
fn the_best_decodable_audio_is_picked() {
    let picked = pick(&[
        audio(r#"audio/mp4; codecs="mp4a.40.5""#, 999_000),
        audio(r#"audio/webm; codecs="opus""#, 999_000),
        audio(r#"audio/mp4; codecs="mp4a.40.2""#, 130_000),
        audio(r#"audio/mp4; codecs="mp4a.40.2""#, 64_000),
    ])
    .expect("an AAC-LC format");
    assert_eq!(picked.url, "https://example.invalid/130000");
    assert_eq!(picked.length, 3_289_735);
    assert_eq!(picked.ext, "m4a");
}

#[test]
fn undecodable_or_unplayable_audio_is_left_to_yt_dlp() {
    let lc = r#"audio/mp4; codecs="mp4a.40.2""#;
    let surround = StreamingFormat {
        audio_channels: Some(6),
        ..audio(lc, 1)
    };
    let ciphered = StreamingFormat {
        url: None,
        signature_cipher: Some("s=...".to_string()),
        ..audio(lc, 2)
    };
    let sizeless = StreamingFormat {
        content_length: None,
        ..audio(lc, 3)
    };
    let dubbed = StreamingFormat {
        audio_track: Some(AudioTrack {
            audio_is_default: false,
            display_name: "French".to_string(),
            id: "fr.3".to_string(),
        }),
        ..audio(lc, 4)
    };
    let compressed = StreamingFormat {
        is_drc: Some(true),
        ..audio(lc, 5)
    };
    assert!(pick(&[surround, ciphered, sizeless, dubbed, compressed]).is_none());
}

/// Hits the real YouTube: the search must carry what scoring reads.
#[tokio::test]
#[ignore = "needs network"]
async fn a_live_search_returns_scorable_results() {
    let found = search("Tame Impala Dracula", 8, Duration::from_secs(10))
        .await
        .unwrap();
    assert!(!found.is_empty() && found.len() <= 8, "{}", found.len());
    assert!(found.iter().all(|hit| hit.video_id().is_some()));
    assert!(
        found
            .iter()
            .any(|hit| hit.duration.is_some() && hit.channel.is_some() && hit.view_count.is_some())
    );
}

/// Hits the real YouTube: a link gets its title, and a dead one gets nothing.
#[tokio::test]
#[ignore = "needs network"]
async fn a_live_video_is_described() {
    let found = describe("fFt0s7crDfo").await.unwrap();
    println!("{found:?}");
    assert!(found.duration.is_some() && found.channel.is_some());
    assert!(describe("aaaaaaaaaaa").await.is_none());
}

/// Hits the real YouTube: the URL must pass the same probe playback uses, at once.
#[tokio::test]
#[ignore = "needs network"]
async fn a_live_stream_serves_the_whole_file_at_once() {
    // One session in five is refused, so four in a row means the lookup broke.
    for _ in 0..4 {
        let stream = streamable("fFt0s7crDfo").await.unwrap();
        assert!(stream.length > 1_000_000, "{}", stream.length);
        if crate::fetch::stream_usable(&stream, &crate::timing::Timing::default()).await {
            return;
        }
        renew_session().await;
    }
    panic!("no fresh URL served");
}

#[test]
fn a_playlist_page_counts_what_it_leaves_out() {
    let video = |id: &str, is_playable| innertube_rs::PlaylistVideoItem {
        id: id.to_string(),
        title: "Dracula".to_string(),
        author: "Tame Impala".to_string(),
        duration_ms: Some(205_000),
        is_playable,
        author_id: None,
        duration: None,
        thumbnail: None,
        index: None,
        set_video_id: None,
    };
    let page = PlaylistView {
        title: "Mine".to_string(),
        videos: vec![video("aaaaaaaaaaa", true), video("bbbbbbbbbbb", false)],
        video_count: Some(182),
        continuation_token: Some("more".to_string()),
        ..Default::default()
    };
    let read = listing(page.clone()).unwrap();
    assert_eq!((read.title.as_str(), read.tracks.len()), ("Mine", 1));
    assert_eq!((read.unavailable, read.unread), (1, 180));
    assert_eq!(read.tracks[0].duration_secs, Some(205.0));
    assert_eq!(read.tracks[0].video_id.as_deref(), Some("aaaaaaaaaaa"));

    // YouTube counts videos it hides: without a second page they are not "more".
    let whole = PlaylistView {
        continuation_token: None,
        ..page.clone()
    };
    assert_eq!(listing(whole).unwrap().unread, 0);
    // Left to yt-dlp.
    for odd in [
        PlaylistView {
            is_mix: true,
            ..page.clone()
        },
        PlaylistView {
            videos: Vec::new(),
            ..page
        },
    ] {
        assert!(listing(odd).is_err());
    }
}
