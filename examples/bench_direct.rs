//! Times transcribe.cpp's model load and runs on a WAV: `cargo run --release --example bench_direct -- recording.wav [model]`.

use anyhow::Context;
use shamash::direct::DirectTranscriber;
use shamash::transcriber::Transcriber;

mod wav;

fn main() -> anyhow::Result<()> {
    let wav_path = std::env::args()
        .nth(1)
        .context("usage: bench_direct <recording.wav> [model]")?;
    let model = std::env::args()
        .nth(2)
        .unwrap_or_else(|| shamash::model::DEFAULT_MODEL_ID.to_string());
    let language = std::env::var("ASR_LANGUAGE").ok().filter(|s| !s.is_empty());

    let (samples, _) = wav::load(&wav_path)?;
    println!(
        "audio: {:.1}s of 16 kHz mono",
        samples.len() as f32 / 16_000.0
    );

    let started = std::time::Instant::now();
    let transcriber = DirectTranscriber::new(&model, language.as_deref(), None)?;
    println!("load:  {:?}", started.elapsed());

    for run in 1..=3 {
        let started = std::time::Instant::now();
        let text = transcriber.transcribe(&samples)?;
        println!("run {run}: {:?}  {text:?}", started.elapsed());
    }
    Ok(())
}
