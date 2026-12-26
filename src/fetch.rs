//! A video's audio: a stream URL (innertube, else yt-dlp) or a cached download, one file per video id.

use crate::queue::Source;
use crate::timing::Timing;
use anyhow::Context;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, RANGE};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

/// Audio formats to try, best first: AAC in MP4, any m4a, any non-Opus audio, then whatever there is.
pub const DECODABLE_FORMAT: &str = "bestaudio[acodec^=mp4a][vcodec=none]/\
     bestaudio[ext=m4a]/\
     bestaudio[acodec!=opus][vcodec=none]/\
     bestaudio";

/// Downloaded files kept per guild beyond those in use; a retention rule, not a cache bound.
const KEEP_FILES: usize = 8;

/// Directory holding one guild's downloaded audio; under the cache dir so it survives reboots.
pub fn cache_dir(guild_id: u64) -> PathBuf {
    cache_root().join(format!("shamash-{guild_id}"))
}

fn cache_root() -> PathBuf {
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
    if let Some(xdg) = var("XDG_CACHE_HOME") {
        return PathBuf::from(xdg).join("shamash");
    }
    if let Some(home) = var("HOME") {
        return PathBuf::from(home).join(".cache").join("shamash");
    }
    std::env::temp_dir()
}

/// Where to play `video_id` from: cache, stream or fresh download; songs in `in_use` are never pruned.
pub async fn fetch(
    video_id: &str,
    url: &str,
    dir: &Path,
    in_use: &[PathBuf],
    timing: &Timing,
) -> anyhow::Result<Source> {
    let stem = file_stem(video_id);
    tokio::fs::create_dir_all(dir)
        .await
        .with_context(|| format!("could not create {}", dir.display()))?;

    if let Some(cached) = existing(&stem, dir).await {
        timing.record("fetch.cache_hit", Duration::ZERO);
        // As new as a download, so no prune takes it before it plays.
        if let Ok(file) = std::fs::File::open(&cached) {
            let _ = file.set_modified(std::time::SystemTime::now());
        }
        return Ok(Source::File(cached));
    }

    let stream = match innertube(video_id, timing).await {
        Some(stream) => Some(stream),
        None => extracted(url, timing).await,
    };
    let Some(stream) = stream else {
        let path = download_to_cache(url, dir, &stem, in_use, timing).await?;
        return Ok(Source::File(path));
    };

    Ok(Source::Stream {
        url: stream.url,
        headers: stream.headers,
        cache: dir.join(format!("{stem}.{}", stream.ext)),
        length: stream.length,
    })
}

/// The stream via innertube-rs in ~0.1 s; `None` sends the caller to yt-dlp.
async fn innertube(video_id: &str, timing: &Timing) -> Option<Streamable> {
    if video_id.is_empty() {
        return None;
    }
    let started = std::time::Instant::now();
    match crate::youtube::streamable(video_id).await {
        Ok(stream) => {
            timing.record("fetch.innertube", started.elapsed());
            Some(stream)
        }
        Err(e) => {
            tracing::info!("innertube has no stream for {video_id}, so yt-dlp extracts: {e:#}");
            None
        }
    }
}

/// The stream via a yt-dlp extraction, once it opens; `None` means the download path.
async fn extracted(url: &str, timing: &Timing) -> Option<Streamable> {
    match extract(url, timing).await {
        Ok(json) => match pick_streamable(&json) {
            Some(stream) => {
                wait_until_open(&stream, opens_in(&json), timing).await;
                Some(stream)
            }
            None => None,
        },
        // No extraction just means the download path.
        Err(e) => {
            tracing::debug!("could not extract {url}, so it will be downloaded: {e:#}");
            None
        }
    }
}

/// What one extraction found for a video.
pub struct Streamable {
    /// The signed format URL; expires after hours.
    pub url: String,
    /// The headers that URL must be requested with.
    pub headers: HeaderMap,
    /// The container, which is the cache file's extension.
    pub ext: String,
    /// Size in bytes; YouTube 403s anything but a closed `range`, which needs it.
    pub length: u64,
}

impl Streamable {
    /// The stream a queued song carries, if it is playing from one.
    pub fn of(source: &Source) -> Option<Self> {
        let Source::Stream {
            url,
            headers,
            cache,
            length,
        } = source
        else {
            return None;
        };
        Some(Self {
            url: url.clone(),
            headers: headers.clone(),
            ext: cache
                .extension()
                .and_then(|ext| ext.to_str())
                .unwrap_or_default()
                .to_string(),
            length: *length,
        })
    }
}

/// The browser User-Agent YouTube's player sends; announcing yt-dlp gets a 403.
const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
                          (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// One yt-dlp extraction, and the JSON it printed.
async fn extract(url: &str, timing: &Timing) -> anyhow::Result<serde_json::Value> {
    let mut command = Command::new("yt-dlp");
    command
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null())
        .args([
            "--dump-single-json",
            "--no-playlist",
            "--no-warnings",
            "--skip-download",
        ])
        .arg(url);

    let started = std::time::Instant::now();
    let output = run(
        command,
        &format!("yt-dlp extraction of {url}"),
        EXTRACT_TIMEOUT,
    )
    .await
    .with_context(|| format!("could not run yt-dlp to extract {url}"))?;
    timing.record("fetch.extract", started.elapsed());

    anyhow::ensure!(
        output.status.success(),
        "yt-dlp could not extract {url}: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    serde_json::from_slice(&output.stdout).context("yt-dlp printed no usable json")
}

/// The longest a fresh stream is waited for; past it the probe decides as usual.
const MAX_OPENING_WAIT: Duration = Duration::from_secs(8);

/// How long until a fresh yt-dlp URL stops answering 403, from its `available_at` (unix seconds).
fn opens_in(json: &serde_json::Value) -> Option<Duration> {
    let opens_at = json
        .get("formats")?
        .as_array()?
        .iter()
        .filter_map(|format| format.get("available_at")?.as_f64())
        .reduce(f64::max)?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs_f64();
    Some(Duration::from_secs_f64((opens_at - now).max(0.0)).min(MAX_OPENING_WAIT))
}

/// Polls a fresh stream until it serves, so the playback probe doesn't hit the opening 403 and fall back to a download.
async fn wait_until_open(stream: &Streamable, opens_in: Option<Duration>, timing: &Timing) {
    let Some(opens_in) = opens_in.filter(|wait| !wait.is_zero()) else {
        return;
    };
    let started = std::time::Instant::now();
    let deadline = started + opens_in;
    while !usable_within(stream, STREAM_BUDGET, &Timing::default()).await
        && std::time::Instant::now() < deadline
    {
        tokio::time::sleep(OPENING_POLL).await;
    }
    timing.record("fetch.stream_opening", started.elapsed());
}

/// How often a fresh stream is retried while it is still refused.
const OPENING_POLL: Duration = Duration::from_millis(300);

/// The best format to stream: the video's own language, then [`DECODABLE_FORMAT`]'s order, then bitrate.
fn pick_streamable(json: &serde_json::Value) -> Option<Streamable> {
    use serde_json::Value;

    /// 0 preferred, 1 other audio, `None` not streamed.
    fn rank(format: &Value) -> Option<u8> {
        let acodec = format.get("acodec")?.as_str().unwrap_or("none");
        let ext = format.get("ext")?.as_str().unwrap_or_default();
        if acodec == "none" || format.get("vcodec")?.as_str() != Some("none") {
            return None;
        }
        // Symphonia's AAC decoder fails on HE-AAC (40.5) and surround ("aac too complex").
        let channels = format.get("audio_channels").and_then(Value::as_u64);
        if acodec.starts_with("mp4a.40.5") || channels.is_some_and(|channels| channels > 2) {
            return None;
        }
        if acodec.starts_with("mp4a") || ext == "m4a" {
            return Some(0);
        }
        if acodec != "opus" {
            return Some(1);
        }
        None
    }

    json.get("formats")?
        .as_array()?
        .iter()
        .filter_map(|format| {
            Some((
                // A dub is preferred less than the original.
                std::cmp::Reverse(format.get("language_preference").and_then(Value::as_i64)),
                rank(format)?,
                -format
                    .get("abr")
                    .or_else(|| format.get("tbr"))
                    .and_then(Value::as_f64)
                    .unwrap_or_default(),
                Streamable {
                    url: format.get("url")?.as_str()?.to_string(),
                    headers: header_map(format.get("http_headers")?),
                    ext: format.get("ext")?.as_str()?.to_string(),
                    length: format
                        .get("filesize")
                        .and_then(Value::as_u64)
                        .filter(|length| *length > 0)?,
                },
            ))
        })
        .min_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)).then(a.2.total_cmp(&b.2)))
        .map(|(_, _, _, picked)| picked)
}

/// The headers a format URL was signed with; invalid ones are dropped.
fn header_map(headers: &serde_json::Value) -> HeaderMap {
    headers
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(name, value)| {
            Some((
                HeaderName::try_from(name.as_str()).ok()?,
                HeaderValue::from_str(value.as_str()?).ok()?,
            ))
        })
        .collect()
}

/// How long a stream has to deliver before the file is used instead.
pub const STREAM_BUDGET: Duration = Duration::from_millis(2500);

/// The closed whole-file `range` YouTube requires; probing with less would miss 403s.
fn whole_stream(length: u64) -> String {
    format!("bytes=0-{}", length.saturating_sub(1))
}

/// Plays the file on disk, else the stream if its URL still serves, else a fresh stream, else a download.
pub async fn resolve(
    source: &Source,
    watch_url: &str,
    in_use: &[PathBuf],
    timing: &Timing,
) -> anyhow::Result<Source> {
    let cache = source.cache();
    if let Some(there) = existing_at(cache).await {
        return Ok(Source::File(there));
    }
    if let Some(stream) = Streamable::of(source) {
        if stream_usable(&stream, timing).await {
            return Ok(source.clone());
        }
        crate::youtube::renew_session().await;
    }
    // A deleted file, or a refused URL: innertube finds another in under a second, yt-dlp in five, a download takes ten.
    let mut fresh = None;
    if let Some(video_id) = crate::playlist::video_id(watch_url) {
        fresh = usable(innertube(&video_id, timing).await, timing).await;
    }
    if fresh.is_none() {
        fresh = usable(extracted(watch_url, timing).await, timing).await;
    }
    if let Some(fresh) = fresh {
        tracing::info!("the audio queued for {watch_url} is unusable, so a fresh stream plays");
        return Ok(Source::Stream {
            cache: cache.with_extension(&fresh.ext),
            url: fresh.url,
            headers: fresh.headers,
            length: fresh.length,
        });
    }
    tracing::info!("the audio queued for {watch_url} is unusable, so it is downloaded instead");
    let path = download_again(cache, watch_url, in_use, timing).await?;
    Ok(Source::File(path))
}

/// `stream`, if there is one and it serves.
async fn usable(stream: Option<Streamable>, timing: &Timing) -> Option<Streamable> {
    let stream = stream?;
    stream_usable(&stream, timing).await.then_some(stream)
}

/// Whether a stream's URL still serves audio, inside [`STREAM_BUDGET`].
pub async fn stream_usable(stream: &Streamable, timing: &Timing) -> bool {
    usable_within(stream, STREAM_BUDGET, timing).await
}

/// [`stream_usable`] with an explicit deadline.
async fn usable_within(stream: &Streamable, budget: Duration, timing: &Timing) -> bool {
    let started = std::time::Instant::now();
    let result = tokio::time::timeout(budget, async {
        let mut response = client()
            .get(&stream.url)
            .headers(stream.headers.clone())
            .header(RANGE, whole_stream(stream.length))
            .send()
            .await
            .with_context(|| format!("the stream for {} did not answer", stream.url))?;
        anyhow::ensure!(
            response.status().is_success(),
            "the stream for {} answered {}",
            stream.url,
            response.status()
        );
        // A connection can answer and then send nothing; require a chunk.
        response
            .chunk()
            .await
            .context("the stream ended before its first bytes")?
            .context("the stream sent no bytes")?;
        anyhow::Ok(())
    })
    .await;

    match result {
        Ok(Ok(())) => {
            timing.record("fetch.stream_probe", started.elapsed());
            true
        }
        Ok(Err(e)) => {
            tracing::debug!("cannot stream this audio: {e:#}");
            timing.record("fetch.stream_probe_failed", started.elapsed());
            false
        }
        Err(_) => {
            tracing::debug!("the stream stalled for longer than {budget:?}");
            timing.record("fetch.stream_probe_failed", budget);
            false
        }
    }
}

/// Puts a song's audio in the cache file: direct URL first, yt-dlp if it has expired.
pub async fn save(
    stream: &Streamable,
    cache: &Path,
    watch_url: &str,
    in_use: &[PathBuf],
    timing: &Timing,
) -> anyhow::Result<PathBuf> {
    if let Some(there) = existing_at(cache).await {
        return Ok(there);
    }
    // Write then rename, so nobody sees a half-written file.
    static SAVES: AtomicU64 = AtomicU64::new(0);
    let part = cache.with_extension(format!("{}.part", SAVES.fetch_add(1, Ordering::Relaxed)));
    match fetch_to_file(stream, &part).await {
        Ok(()) => {
            tokio::fs::rename(&part, cache)
                .await
                .with_context(|| format!("could not rename {}", part.display()))?;
            prune(cache.parent().unwrap_or(Path::new(".")), in_use).await;
            Ok(cache.to_path_buf())
        }
        Err(e) => {
            tracing::debug!("could not save the stream for {watch_url}: {e:#}");
            let _ = tokio::fs::remove_file(&part).await;
            download_again(cache, watch_url, in_use, timing).await
        }
    }
}

/// Puts a waiting song's audio in the cache, so it starts at once and its link cannot expire first.
pub async fn prefetch(source: &Source, watch_url: &str, in_use: &[PathBuf]) -> anyhow::Result<()> {
    let timing = Timing::default();
    // Not the link as it is: a refused one is replaced here, long before anybody waits on it.
    let source = resolve(source, watch_url, in_use, &timing).await?;
    if let Some(stream) = Streamable::of(&source) {
        save(&stream, source.cache(), watch_url, in_use, &timing).await?;
    }
    Ok(())
}

/// Downloads the song whose audio belongs at `cache`, which is `{dir}/{stem}.{ext}`.
async fn download_again(
    cache: &Path,
    watch_url: &str,
    in_use: &[PathBuf],
    timing: &Timing,
) -> anyhow::Result<PathBuf> {
    let dir = cache.parent().context("the cache path has no directory")?;
    let stem = cache
        .file_stem()
        .and_then(|stem| stem.to_str())
        .context("the cache path has no file stem")?;
    download_to_cache(watch_url, dir, stem, in_use, timing).await
}

/// Writes the stream's audio to `dest`; whole-body read, since files are a few MB.
async fn fetch_to_file(stream: &Streamable, dest: &Path) -> anyhow::Result<()> {
    let mut response = client()
        .get(&stream.url)
        .headers(stream.headers.clone())
        .header(RANGE, whole_stream(stream.length))
        // Covers the body too, so a stalled transfer falls back to yt-dlp.
        .timeout(DOWNLOAD_TIMEOUT)
        .send()
        .await
        .with_context(|| format!("could not GET {}", stream.url))?;
    anyhow::ensure!(
        response.status().is_success(),
        "{} answered {}",
        stream.url,
        response.status()
    );
    let unwritten = || format!("could not write {}", dest.display());
    let mut file = tokio::fs::File::create(dest)
        .await
        .with_context(unwritten)?;
    let mut empty = true;
    // Chunk by chunk: an hour-long mix does not fit in memory for free.
    while let Some(chunk) = response
        .chunk()
        .await
        .with_context(|| format!("could not read {}", stream.url))?
    {
        file.write_all(&chunk).await.with_context(unwritten)?;
        empty = false;
    }
    anyhow::ensure!(!empty, "{} sent no audio", stream.url);
    file.flush().await.with_context(unwritten)
}

/// How long an audio connection may take to open, or send nothing, before it counts as dead.
const STALL_TIMEOUT: Duration = Duration::from_secs(15);

/// The one client all audio goes through, songbird's included, so connections are reused and none can stall for ever.
pub fn client() -> reqwest::Client {
    static CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
        reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .connect_timeout(STALL_TIMEOUT)
            // Per read, so a paused song is not timed: songbird resumes a read that fails.
            .read_timeout(STALL_TIMEOUT)
            .build()
            .unwrap_or_default()
    });
    CLIENT.clone()
}

/// The audio at `path`, if there is any worth reading.
async fn existing_at(path: &Path) -> Option<PathBuf> {
    let metadata = tokio::fs::metadata(path).await.ok()?;
    (metadata.len() > 0).then(|| path.to_path_buf())
}

/// Downloads via yt-dlp and prunes; the fallback when streaming can't work.
pub async fn download_to_cache(
    url: &str,
    dir: &Path,
    stem: &str,
    in_use: &[PathBuf],
    timing: &Timing,
) -> anyhow::Result<PathBuf> {
    let path = download(url, dir, stem, timing).await?;
    prune(dir, in_use).await;
    Ok(path)
}

/// A file name safe to build from a video id, which comes from untrusted search results.
fn file_stem(video_id: &str) -> String {
    let cleaned: String = video_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .take(64)
        .collect();
    if cleaned.is_empty() {
        "track".to_string()
    } else {
        cleaned
    }
}

/// The audio already downloaded for this song, ignoring unfinished `.part` files.
async fn existing(stem: &str, dir: &Path) -> Option<PathBuf> {
    let mut entries = tokio::fs::read_dir(dir).await.ok()?;
    while let Ok(Some(entry)) = entries.next_entry().await {
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "part") {
            continue;
        }
        if path.file_stem().and_then(|s| s.to_str()) == Some(stem)
            && entry
                .metadata()
                .await
                .ok()
                .is_some_and(|meta| meta.len() > 0)
        {
            return Some(path);
        }
    }
    None
}

/// yt-dlp download arguments: `--force-overwrites` so a stale file isn't skipped; no `--no-part`, so a playing file keeps its inode.
fn download_args(url: &str, dir: &Path, stem: &str) -> Vec<OsString> {
    let output = dir.join(format!("{stem}.%(ext)s"));
    [
        "--no-playlist",
        "--no-warnings",
        "--no-simulate",
        "--force-overwrites",
    ]
    .iter()
    .map(OsString::from)
    .chain([
        OsString::from("--format"),
        OsString::from(DECODABLE_FORMAT),
        OsString::from("--output"),
        output.into_os_string(),
        // Printed between format resolution and transfer, to time them separately.
        OsString::from("--print"),
        OsString::from(format!("before_dl:{BEFORE_DOWNLOAD_MARKER}")),
        OsString::from("--print"),
        OsString::from("after_move:filepath"),
        OsString::from(url),
    ])
    .collect()
}

/// What yt-dlp prints once the format is resolved and bytes are about to flow.
const BEFORE_DOWNLOAD_MARKER: &str = "shamash-formats-resolved";

/// How long one yt-dlp download may take; bounded so a request always resolves.
pub const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(90);

/// How long one yt-dlp extraction may take; short because it moves no bytes.
pub const EXTRACT_TIMEOUT: Duration = Duration::from_secs(20);

/// Runs `command` under a deadline, killing it on overrun or cancellation.
async fn run(
    mut command: Command,
    what: &str,
    budget: Duration,
) -> anyhow::Result<std::process::Output> {
    let output = tokio::time::timeout(budget, command.output())
        .await
        .map_err(|_| anyhow::anyhow!("{what} took longer than {budget:?}"))??;
    Ok(output)
}

/// Downloads the audio into `dir` and returns the path yt-dlp wrote.
async fn download(url: &str, dir: &Path, stem: &str, timing: &Timing) -> anyhow::Result<PathBuf> {
    let started = std::time::Instant::now();
    let mut command = Command::new("yt-dlp");
    command
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .args(download_args(url, dir, stem));
    let mut child = command
        .spawn()
        .with_context(|| format!("could not run yt-dlp to fetch {url}"))?;

    let stderr = child.stderr.take().context("yt-dlp stderr was not piped")?;
    // Drained on its own task so a full pipe cannot wedge yt-dlp.
    let complaints = tokio::spawn(async move {
        let mut buf = Vec::new();
        let _ = BufReader::new(stderr).read_to_end(&mut buf).await;
        buf
    });

    let stdout = child.stdout.take().context("yt-dlp stdout was not piped")?;
    let mut lines = BufReader::new(stdout).lines();
    let deadline = tokio::time::Instant::now() + DOWNLOAD_TIMEOUT;
    let mut downloaded: Vec<PathBuf> = Vec::new();
    let mut transfer_started: Option<std::time::Instant> = None;
    let mut resolved = Duration::ZERO;
    let mut transferred = Duration::ZERO;
    loop {
        let next = tokio::time::timeout_at(deadline, lines.next_line())
            .await
            .map_err(|_| {
                anyhow::anyhow!("yt-dlp download of {url} took longer than {DOWNLOAD_TIMEOUT:?}")
            })?;
        let Some(line) = next.context("reading what yt-dlp reported")? else {
            break;
        };
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if line == BEFORE_DOWNLOAD_MARKER {
            resolved = started.elapsed();
            transfer_started = Some(std::time::Instant::now());
        } else {
            transferred += transfer_started
                .take()
                .map_or(Duration::ZERO, |at| at.elapsed());
            downloaded.push(PathBuf::from(line));
        }
    }

    let status = tokio::time::timeout_at(deadline, child.wait())
        .await
        .map_err(|_| {
            anyhow::anyhow!("yt-dlp download of {url} took longer than {DOWNLOAD_TIMEOUT:?}")
        })??;
    timing.record("ytdlp.extract", resolved);
    timing.record("ytdlp.download", transferred);

    anyhow::ensure!(
        status.success(),
        "yt-dlp failed for {url}: {}",
        String::from_utf8_lossy(&complaints.await.unwrap_or_default()).trim()
    );

    // Last printed path wins (retries print again).
    let path = downloaded
        .pop()
        .context("yt-dlp reported no downloaded file")?;

    let metadata = tokio::fs::metadata(&path)
        .await
        .with_context(|| format!("yt-dlp reported {} but it is not there", path.display()))?;
    anyhow::ensure!(
        metadata.len() > 0,
        "yt-dlp downloaded an empty {}",
        path.display()
    );

    Ok(path)
}

/// How old an unfinished download must be before nothing can still be writing it.
const ABANDONED: Duration = Duration::from_secs(60 * 60);

/// Deletes [`ABANDONED`] part files, and downloads neither in `in_use` nor among the newest [`KEEP_FILES`].
async fn prune(dir: &Path, in_use: &[PathBuf]) {
    let Ok(mut entries) = tokio::fs::read_dir(dir).await else {
        return;
    };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    while let Ok(Some(entry)) = entries.next_entry().await {
        let path = entry.path();
        if in_use
            .iter()
            .any(|kept| kept.file_name() == path.file_name())
        {
            continue;
        }
        let Ok(modified) = entry.metadata().await.and_then(|meta| meta.modified()) else {
            continue;
        };
        if path.extension().is_some_and(|ext| ext == "part") {
            if modified.elapsed().is_ok_and(|age| age > ABANDONED) {
                let _ = tokio::fs::remove_file(&path).await;
            }
            continue;
        }
        files.push((modified, path));
    }
    files.sort_by_key(|(modified, _)| std::cmp::Reverse(*modified));
    for (_, path) in files.into_iter().skip(KEEP_FILES) {
        let _ = tokio::fs::remove_file(&path).await;
    }
}

#[cfg(test)]
#[path = "tests/fetch.rs"]
mod tests;
