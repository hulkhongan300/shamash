use super::*;

#[test]
fn a_model_id_downloads_into_the_cache_layout_resolve_reads() {
    let cache = std::env::temp_dir().join(format!("shamash-dl-{}", std::process::id()));
    let spec = "handy-computer/parakeet-tdt_ctc-110m-gguf/parakeet-tdt_ctc-110m-Q8_0.gguf";
    let (url, dest) = download_target(&cache, spec).expect("a model id");
    assert_eq!(
        url,
        "https://huggingface.co/handy-computer/parakeet-tdt_ctc-110m-gguf/resolve/main/parakeet-tdt_ctc-110m-Q8_0.gguf"
    );
    std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
    std::fs::write(&dest, b"gguf").unwrap();
    // No refs/main, as after a first download.
    assert_eq!(resolve_in(&cache, spec).unwrap(), dest);
    let _ = std::fs::remove_dir_all(&cache);
}

/// Downloads the 130 MB wake model into a scratch cache.
#[tokio::test]
#[ignore = "downloads 130 MB from Hugging Face"]
async fn a_missing_model_is_downloaded_and_then_found() {
    let cache = std::env::temp_dir().join(format!("shamash-live-{}", std::process::id()));
    let path = ensure_in(&cache, SMALL_MODEL_ID).await.expect("download");
    assert!(std::fs::metadata(&path).unwrap().len() > 100_000_000);
    assert_eq!(ensure_in(&cache, SMALL_MODEL_ID).await.unwrap(), path);
    let _ = std::fs::remove_dir_all(&cache);
}

#[test]
fn only_a_model_id_is_downloaded() {
    let cache = Path::new("/cache");
    assert!(download_target(cache, "/models/whisper.gguf").is_none());
    assert!(download_target(cache, "whisper.gguf").is_none());
    assert!(download_target(cache, "org/repo/notes.txt").is_none());
    assert!(download_target(cache, "org/../x.gguf").is_none());
    assert!(download_target(cache, "org/repo/../../x.gguf").is_none());
}

#[test]
fn an_existing_path_is_returned_unchanged() {
    let path = std::env::current_exe().unwrap();
    assert_eq!(resolve(path.to_str().unwrap()).unwrap(), path);
}

/// `refs/main` picks among the snapshots, not their order.
#[test]
fn a_catalogue_id_becomes_a_hugging_face_cache_path() {
    let cache = std::env::temp_dir().join(format!("shamash-id-{}", std::process::id()));
    let repo = cache.join("models--handy-computer--demo-gguf");
    for revision in ["abc", "def"] {
        let snapshot = repo.join("snapshots").join(revision);
        std::fs::create_dir_all(&snapshot).unwrap();
        std::fs::write(snapshot.join("demo-Q8_0.gguf"), b"x").unwrap();
    }
    std::fs::create_dir_all(repo.join("refs")).unwrap();
    std::fs::write(repo.join("refs/main"), "def\n").unwrap();

    let found = resolve_in(&cache, "handy-computer/demo-gguf/demo-Q8_0.gguf");
    std::fs::remove_dir_all(&cache).unwrap();
    assert_eq!(found.unwrap(), repo.join("snapshots/def/demo-Q8_0.gguf"));
}

#[test]
fn a_missing_model_names_the_cache_it_looked_in() {
    let err = resolve_in(Path::new("/no/such/cache"), "org/repo/nope-Q8_0.gguf")
        .unwrap_err()
        .to_string();
    assert!(err.contains("could not find model"), "got {err}");
    assert!(err.contains("/no/such/cache"), "got {err}");
}
