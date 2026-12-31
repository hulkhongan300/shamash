use super::*;

#[test]
fn wav_round_trips_through_the_header_it_writes() {
    let original: Vec<f32> = vec![0.0, 0.5, -0.5, 1.0, -1.0];
    let (rate, decoded) = wav::read(&wav::write(&original, 16_000)).unwrap();
    assert_eq!(rate, 16_000);
    assert_eq!(decoded.len(), original.len());
    for (got, want) in decoded.iter().zip(&original) {
        assert!((got - want).abs() < 1e-4, "{got} != {want}");
    }
}

#[test]
fn samples_are_clamped_rather_than_wrapping() {
    let (rate, decoded) = wav::read(&wav::write(&[2.0, -2.0], 16_000)).unwrap();
    assert_eq!(rate, 16_000);
    assert!(decoded[0] <= 1.0 && decoded[0] > 0.99);
    assert!(decoded[1] >= -1.0 && decoded[1] < -0.99);
}

#[test]
fn a_missing_handy_binary_names_the_fix() {
    let transcriber = HandyTranscriber {
        program: "handy-that-does-not-exist".to_string(),
        timeout: HANDY_TIMEOUT,
        model: crate::model::SMALL_MODEL_ID.to_string(),
        lock: std::sync::Mutex::new(()),
    };
    let path = temp_wav_path();
    std::fs::write(&path, wav::write(&[0.0; 16], 16_000)).unwrap();
    let err = transcriber.run(&path).unwrap_err().to_string();
    let _ = std::fs::remove_file(&path);
    assert!(err.contains("could not find"), "unhelpful error: {err}");
    assert!(
        err.contains("in-process engine"),
        "no fallback named: {err}"
    );
}

#[cfg(unix)]
#[test]
fn a_stuck_handy_is_given_up_on() {
    use std::os::unix::fs::PermissionsExt as _;
    let script = std::env::temp_dir().join(format!("shamash-stuck-handy-{}", std::process::id()));
    std::fs::write(&script, "#!/bin/sh\nexec sleep 30\n").unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let transcriber = HandyTranscriber {
        program: script.to_string_lossy().into_owned(),
        timeout: std::time::Duration::from_millis(200),
        ..HandyTranscriber::new("model")
    };
    let error = transcriber.transcribe(&[0.0; 160]).unwrap_err();
    let _ = std::fs::remove_file(&script);
    assert!(error.to_string().contains("took longer than"), "{error:#}");
}

#[test]
fn the_json_line_is_found_among_other_output() {
    let stdout = "noise\n{\"load_ms\":5,\"transcribe_ms\":[7],\"text\":\"bot play lofi\"}\nbye\n";
    let parsed = last_output(stdout).expect("the JSON line");
    assert_eq!(parsed.text, "bot play lofi");
    assert!(last_output("noise\n").is_none());
}
