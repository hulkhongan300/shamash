use super::*;
use serde_json::json;

const ID: &str = "3n3Ppam7vgaVa1iaRUc9Lp";

/// A page as Spotify serves it, around `props`.
fn page(props: Value) -> String {
    let data = json!({"props": {"pageProps": props}});
    format!(
        "<html><script id=\"__NEXT_DATA__\" type=\"application/json\">{data}</script><script>1</script>"
    )
}

fn entity(entity: Value) -> String {
    page(json!({"state": {"data": {"entity": entity}}}))
}

#[test]
fn song_album_and_playlist_links_are_read() {
    for (link, kind) in [
        (
            format!("https://open.spotify.com/track/{ID}?si=abc"),
            "track",
        ),
        (
            format!("https://open.spotify.com/intl-pt/track/{ID}"),
            "track",
        ),
        (format!("  https://open.spotify.com/album/{ID}  "), "album"),
        (
            format!("https://open.spotify.com/embed/playlist/{ID}"),
            "playlist",
        ),
    ] {
        assert_eq!(
            embed_url(&link),
            Some(format!("https://open.spotify.com/embed/{kind}/{ID}")),
            "{link}"
        );
    }
}

#[test]
fn other_links_and_words_are_not_spotify_music() {
    for text in [
        "dracula".to_string(),
        ID.to_string(),
        format!("https://open.spotify.com/artist/{ID}"),
        format!("https://open.spotify.com/episode/{ID}"),
        format!("https://example.com/track/{ID}"),
        "https://open.spotify.com/track/short".to_string(),
        "https://open.spotify.com/track/../../../aaaaaaaaaaaaaa".to_string(),
        "https://open.spotify.com/album".to_string(),
    ] {
        assert_eq!(embed_url(&text), None, "{text}");
    }
}

#[test]
fn a_song_keeps_its_artists_and_exact_length() {
    let page = entity(json!({
        "type": "track", "title": "BbY WOW", "duration": 225834,
        "artists": [{"name": "KAROL G"}, {"name": "Judeline"}],
    }));
    let Linked::Song(song) = parse_page(&page).unwrap() else {
        panic!("a track link is one song");
    };
    assert_eq!(
        (song.artist.as_str(), song.title.as_str()),
        ("KAROL G", "BbY WOW (feat. Judeline)")
    );
    assert_eq!(song.duration_secs, Some(225.834));
    assert_eq!(song.video_id, None);
}

#[test]
fn an_album_lists_its_songs_in_order() {
    let page = entity(json!({
        "type": "album", "title": "IGOR", "subtitle": "Tyler, The Creator", "artists": null,
        "trackList": [
            {"entityType": "track", "title": "EARFQUAKE", "subtitle": "Tyler, The Creator", "duration": 190066},
            {"entityType": "track", "title": "I THINK - Live", "subtitle": "Tyler, The Creator", "duration": 212040},
        ],
    }));
    let Linked::Album { artist, album } = parse_page(&page).unwrap() else {
        panic!("an album link is an album");
    };
    assert_eq!(
        (artist.as_str(), album.title.as_str()),
        ("Tyler, The Creator", "IGOR")
    );
    let titles: Vec<_> = album.tracks.iter().map(|t| t.title.as_str()).collect();
    assert_eq!(titles, ["EARFQUAKE", "I THINK (Live)"]);
}

#[test]
fn a_playlist_leaves_out_podcast_episodes() {
    let page = entity(json!({
        "type": "playlist", "title": "Mixed", "subtitle": "someone",
        "trackList": [
            {"entityType": "episode", "title": "Episode 1", "subtitle": "A podcast", "duration": 3600000},
            {"entityType": "track", "title": "BbY WOW", "subtitle": "KAROL G,\u{a0}Judeline", "duration": 225834},
        ],
    }));
    let Linked::Playlist(playlist) = parse_page(&page).unwrap() else {
        panic!("a playlist link is a playlist");
    };
    assert_eq!(playlist.unavailable, 1);
    assert_eq!(playlist.tracks.len(), 1);
    assert_eq!(playlist.tracks[0].artist, "KAROL G");
}

#[test]
fn a_dead_link_and_a_changed_page_say_which_they_are() {
    let dead = parse_page(&page(json!({"status": 404, "title": "Page not found"})));
    assert_eq!(
        dead.unwrap_err().to_string(),
        "Spotify has nothing public at that link"
    );
    for changed in ["<html></html>".to_string(), page(json!({"state": {}}))] {
        assert_eq!(parse_page(&changed).unwrap_err().to_string(), PAGE_CHANGED);
    }
}

#[test]
fn every_spotify_link_is_kept_from_the_youtube_search() {
    for link in [
        "https://spotify.link/hRkBrwub9xb".to_string(),
        "https://spotify.app.link/hRkBrwub9xb".to_string(),
        format!("https://open.spotify.com/artist/{ID}"),
        format!("https://open.spotify.com/track/{ID}"),
    ] {
        assert!(is_link(&link), "{link}");
    }
    for text in [
        "spotify.link",
        "play spotify",
        "https://youtu.be/dQw4w9WgXcQ",
    ] {
        assert!(!is_link(text), "{text}");
    }
}

#[test]
fn a_short_links_page_names_the_song() {
    let embed = format!("https://open.spotify.com/embed/track/{ID}");
    let page = format!(
        "<a href=\"https://open.spotify.com/\">home</a>\
         <script>go(\"https://open.spotify.com/track/{ID}?si=abc\")</script>"
    );
    assert_eq!(linked_url(&page), Some(embed));
    assert_eq!(linked_url("<a href=\"https://open.spotify.com/\">"), None);
}

/// Catches Spotify changing the page.
#[tokio::test]
#[ignore = "needs the network"]
async fn the_live_pages_are_still_readable() {
    let read = async |path: &str| super::read(&format!("https://open.spotify.com/{path}")).await;
    let short = super::read("https://spotify.link/hRkBrwub9xb").await;
    assert!(matches!(short.unwrap(), Linked::Song(_)));
    let (song, album, playlist, dead) = tokio::join!(
        read("track/3n3Ppam7vgaVa1iaRUc9Lp"),
        read("album/4m2880jivSbbyEGAKfITCa"),
        read("playlist/37i9dQZF1DWXRqgorJj26U"),
        read("album/0000000000000000000000"),
    );
    assert!(matches!(song.unwrap(), Linked::Song(s) if s.title == "Mr. Brightside"));
    assert!(matches!(album.unwrap(), Linked::Album { artist, album }
        if artist == "Daft Punk" && album.tracks.len() == 13));
    assert!(matches!(playlist.unwrap(), Linked::Playlist(p) if p.tracks.len() > 20));
    assert!(dead.unwrap_err().to_string().contains("nothing public"));
}

#[test]
fn a_guest_already_in_the_title_is_not_named_twice() {
    for (title, read) in [
        (
            "Get Lucky (feat. Pharrell Williams)",
            "Get Lucky (feat. Pharrell Williams)",
        ),
        (
            "Get Lucky - pharrell williams Remix",
            "Get Lucky (pharrell williams Remix)",
        ),
        (
            "Get Lucky - Live",
            "Get Lucky (Live) (feat. Pharrell Williams)",
        ),
    ] {
        let node = json!({"title": title, "duration": 1000});
        let song = song(&node, ["Daft Punk", "Pharrell Williams"].into_iter()).unwrap();
        assert_eq!(song.title, read);
    }
}
