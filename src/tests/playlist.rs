use super::*;

#[test]
fn video_links_of_every_shape_are_read() {
    for link in [
        "https://www.youtube.com/watch?v=cuMuMnCRfqk",
        "https://youtube.com/watch?v=cuMuMnCRfqk&t=10",
        "https://m.youtube.com/watch?v=cuMuMnCRfqk",
        "https://music.youtube.com/watch?v=cuMuMnCRfqk&si=abc",
        "https://youtu.be/cuMuMnCRfqk?si=abc",
        "https://www.youtube.com/shorts/cuMuMnCRfqk",
        "https://www.youtube.com/live/cuMuMnCRfqk",
        "  https://www.youtube.com/watch?v=cuMuMnCRfqk  ",
    ] {
        assert_eq!(video_id(link).as_deref(), Some("cuMuMnCRfqk"), "{link}");
    }
}

/// Regression: any single word used to be taken for a video id.
#[test]
fn a_bare_word_is_a_search_not_a_video() {
    for text in [
        "dracula",
        "cuMuMnCRfqk",
        "xxxtentacion",
        "dracula tame impala",
    ] {
        assert_eq!(video_id(text), None, "{text}");
        assert_eq!(playlist_url(text), None, "{text}");
    }
}

#[test]
fn other_sites_and_broken_ids_are_not_videos() {
    assert_eq!(video_id("https://example.com/watch?v=cuMuMnCRfqk"), None);
    assert_eq!(video_id("https://www.youtube.com/watch?v=short"), None);
    assert_eq!(video_id("https://www.youtube.com/@TameImpala"), None);
}

#[test]
fn playlist_and_album_links_are_read() {
    let album = "https://www.youtube.com/playlist?list=OLAK5uy_kW9hN-oBmekJ06jhhfStpwRd5pcRKIztY";
    assert_eq!(playlist_url(album).as_deref(), Some(album));
    assert_eq!(
        playlist_url("https://music.youtube.com/playlist?list=PLabc123XYZ&si=x").as_deref(),
        Some("https://www.youtube.com/playlist?list=PLabc123XYZ")
    );
    assert_eq!(
        playlist_url("https://music.youtube.com/browse/MPREb_abc123DEF").as_deref(),
        Some("https://music.youtube.com/browse/MPREb_abc123DEF")
    );
}

#[test]
fn a_video_inside_a_playlist_is_that_video() {
    let link = "https://www.youtube.com/watch?v=cuMuMnCRfqk&list=OLAK5uy_kW9hN-oBmekJ06jhhfStpwRd5pcRKIztY";
    assert_eq!(playlist_url(link), None);
    assert_eq!(video_id(link).as_deref(), Some("cuMuMnCRfqk"));
}

#[test]
fn a_listing_keeps_the_order_and_drops_what_cannot_play() {
    let json = serde_json::json!({
        "title": "Album - 17",
        "entries": [
            {"id": "pG-tbrzlMVU", "title": "The Explanation", "duration": 51.0},
            {"id": "AAAAAAAAAAA", "title": "[Private video]"},
            {"id": "C1D3G2VGQ_8", "title": "Jocelyn Flores", "duration": 120.0,
             "channel": "XXXTENTACION"},
            {"title": "no id"},
        ]
    });
    let playlist = parse_listing(&json).unwrap();
    assert_eq!(playlist.title, "Album - 17");
    assert_eq!(playlist.unavailable, 2);
    let titles: Vec<_> = playlist.tracks.iter().map(|t| t.title.as_str()).collect();
    assert_eq!(titles, ["The Explanation", "Jocelyn Flores"]);
    assert_eq!(playlist.tracks[1].artist, "XXXTENTACION");
}

#[test]
fn a_single_video_is_not_a_playlist() {
    let json = serde_json::json!({"id": "cuMuMnCRfqk", "title": "Dracula"});
    assert!(parse_listing(&json).is_err());
}

fn track(title: &str, secs: f64, video_id: Option<&str>) -> CatalogTrack {
    CatalogTrack {
        artist: "Creedence Clearwater Revival".to_string(),
        title: title.to_string(),
        duration_secs: Some(secs),
        popularity: None,
        video_id: video_id.map(str::to_string),
    }
}

#[test]
fn an_album_track_takes_the_video_of_the_same_recording() {
    let mut tracks = [
        track("Commotion", 164.2, None),
        track("Bad Moon Rising (Live In Berlin)", 128.0, None),
        track("Broken Spoke Shuffle", 159.0, None),
    ];
    let found = [
        track("Bad Moon Rising (Remastered 1985)", 140.0, Some("studio")),
        track("Commotion (Mono)", 161.0, Some("mono")),
        track("Commotion (Remastered 1985)", 165.0, Some("stereo")),
        track("Wrote A Song For Everyone", 159.0, Some("other")),
    ];
    adopt_videos(&mut tracks, &found);
    let ids: Vec<_> = tracks.iter().map(|t| t.video_id.as_deref()).collect();
    // The live cut and the bonus track are not on that album, so they are searched for.
    assert_eq!(ids, [Some("stereo"), None, None]);
}

#[test]
fn a_long_playlist_is_cut_to_the_room_left() {
    assert_eq!(fitting(11, 0, 20), 11);
    assert_eq!(fitting(11, 15, 20), 5);
    assert_eq!(fitting(50, 0, 20), 20);
    assert_eq!(fitting(11, 20, 20), 0);
    assert_eq!(fitting(11, 25, 20), 0);
}

/// Lists the album from the issue.
#[tokio::test]
#[ignore = "needs network and yt-dlp"]
async fn the_live_album_lists_in_order() {
    let url = playlist_url(
        "https://www.youtube.com/playlist?list=OLAK5uy_kW9hN-oBmekJ06jhhfStpwRd5pcRKIztY",
    )
    .unwrap();
    let id = list_id(&url).unwrap();
    let (playlist, fallback) = tokio::join!(crate::youtube::playlist(&id), list_with_yt_dlp(&url));
    let playlist = playlist.expect("listing");
    assert_eq!(playlist, fallback.expect("the fallback's listing"));
    assert_eq!(playlist.tracks.len(), 11, "{playlist:?}");
    assert_eq!(playlist.tracks[0].title, "The Explanation");
    assert_eq!(playlist.tracks[10].title, "Ayala (Outro)");
}

/// The catalog's answer to "Cesária Evora Sodade", whose duet runs as long as the song.
#[test]
fn a_linked_song_is_not_swapped_for_a_duet_cover_or_live_cut() {
    let song = |artist: &str, title: &str, secs, id: Option<&str>| CatalogTrack {
        artist: artist.to_string(),
        ..track(title, secs, id)
    };
    let found = [
        song("Cesária Evora & Bonga", "Sodade", 295.0, Some("duet")),
        song("Maria De Souza", "Sodade", 294.6, Some("cover")),
        song("Cesaria Evora", "Sodade (Live)", 294.6, Some("live")),
        song("Cesária Evora", "Sodade", 260.0, Some("edit")),
        song("Cesária Evora", "Sodade", 295.0, Some("solo")),
    ];
    let find =
        |title, secs| find_recording(&song("Cesária Evora", title, secs, None), found.to_vec());
    assert_eq!(find("Sodade", 294.56).as_deref(), Some("solo"));
    assert_eq!(
        find("Sodade (feat. Bonga)", 294.56).as_deref(),
        Some("duet")
    );
    assert_eq!(
        find("Sodade (Live at the Olympia)", 294.56).as_deref(),
        Some("live")
    );
    assert_eq!(find("Sodade", 200.0), None);
    assert_eq!(find("Petit Pays", 294.56), None);

    // The catalog adds a translation to some titles, which is not a version.
    let translated = [
        song("Tele", "らびゅー - Live", 285.0, Some("live")),
        song("Tele", "らびゅー - Luv U", 286.0, Some("song")),
    ];
    let linked = song("Tele", "らびゅー", 285.0, None);
    let video = find_recording(&linked, translated.to_vec());
    assert_eq!(video.as_deref(), Some("song"));
}
