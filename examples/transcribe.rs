//! Runs a WAV through the real wake gate, models and grammar, offline: `cargo run --release --example transcribe -- recording.wav`.

use anyhow::Context;
use shamash::audio::rms;
use shamash::config::Config;
use shamash::listener::{FRAME_SAMPLES, QUIET_SPEECH_RMS, to_dbfs};
use shamash::parser::{CommandParser, songs};
use shamash::pipeline::{Understood, understand};
use shamash::transcriber::Transcriber;
use shamash::wake::{Armed, Heard, Step, WakeGate};
use std::time::Instant;

mod wav;

/// The one speaker a recording has.
const SSRC: u32 = 1;

fn main() -> anyhow::Result<()> {
    let wav_path = std::env::args()
        .nth(1)
        .context("usage: transcribe <recording.wav>")?;
    let _ = dotenvy::dotenv();

    // SAFETY: single-threaded here; placeholders, since `Config::from_env` requires the Discord settings and this never connects.
    unsafe {
        std::env::set_var(
            "DISCORD_TOKEN",
            std::env::var("DISCORD_TOKEN").unwrap_or_else(|_| "harness".into()),
        );
        std::env::set_var(
            "VOICE_CHANNEL_ID",
            std::env::var("VOICE_CHANNEL_ID").unwrap_or_else(|_| "1".into()),
        );
    }
    let config = Config::from_env()?;
    let mut sorted: Vec<&str> = config.wake_words.iter().map(String::as_str).collect();
    sorted.sort_unstable();
    println!("wake model:    {}", config.wake_model);
    println!("request model: {}", config.request_model);
    println!("wake words:    {}", sorted.join(", "));

    let (samples, rate) = wav::load(&wav_path)?;
    println!(
        "audio: {:.2} s at {rate} Hz",
        samples.len() as f32 / 16_000.0
    );

    let peak = samples
        .chunks(FRAME_SAMPLES)
        .map(rms)
        .fold(0.0f32, f32::max);
    println!(
        "loudest 20 ms frame: {:.1} dBFS{}",
        to_dbfs(peak),
        if peak < QUIET_SPEECH_RMS {
            " -- very quiet; raise the microphone gain"
        } else {
            ""
        }
    );

    let language = config.asr_language.as_deref();
    let wake_model = build(&config.wake_model, language, None)?;
    let parser = CommandParser::new(config.wake_words.clone());
    let armed = Armed::default();
    let mut gate = WakeGate::new(wake_model.clone(), parser.clone(), armed.clone());
    let mut request_model: Option<std::sync::Arc<dyn Transcriber>> = None;

    // Two seconds of silence after the recording, so its last utterance ends.
    let ticks = samples
        .chunks(FRAME_SAMPLES)
        .map(<[f32]>::to_vec)
        .chain(std::iter::repeat_n(vec![0.0f32; FRAME_SAMPLES], 100));

    let (mut checks, mut utterances) = (0usize, 0usize);
    for (at, tick) in ticks.enumerate() {
        let seconds = at as f32 * FRAME_SAMPLES as f32 / 16_000.0;
        let mut heard = Vec::new();
        for step in gate.tick(&[(SSRC, tick)]) {
            match step {
                Step::Heard(h) => heard.push(h),
                Step::Check {
                    window,
                    closing,
                    armed,
                    ..
                } => {
                    checks += 1;
                    let text = wake_model.transcribe(&window)?;
                    println!("  [{seconds:6.2}s] wake model heard: {text:?}");
                    heard.extend(gate.transcribed(SSRC, &text, closing, armed));
                }
            }
        }
        for h in heard {
            // As the bot does it: the larger model hears the sentence, and nothing happens without a request in it.
            let (h, second) = match h {
                Heard::Missed { ssrc, audio } if config.sentence_check => (
                    Heard::Utterance {
                        ssrc,
                        audio,
                        armed: false,
                    },
                    true,
                ),
                h => (h, false),
            };
            match h {
                Heard::Wake { .. } => println!(">>> [{seconds:6.2}s] wake word heard (tone 1)"),
                // The bot would start transcribing here; this run does it at the end.
                Heard::Pause { .. } | Heard::Missed { .. } => {}
                Heard::Utterance {
                    audio,
                    armed: was_armed,
                    ..
                } => {
                    utterances += 1;
                    let model = match &request_model {
                        Some(model) => model.clone(),
                        None => {
                            let loading = Instant::now();
                            let model = build(
                                &config.request_model,
                                language,
                                config.asr_prompt.as_deref(),
                            )?;
                            println!("larger model ready in {:?}", loading.elapsed());
                            request_model = Some(model.clone());
                            model
                        }
                    };
                    let started = Instant::now();
                    let transcript = model.transcribe(&audio)?;
                    println!(
                        ">>> {}utterance of {:.2} s transcribed in {:?}: {transcript:?}",
                        if second { "missed " } else { "" },
                        audio.len() as f32 / 16_000.0,
                        started.elapsed()
                    );
                    match understand(&parser, &transcript, was_armed) {
                        Understood::Request(request) => {
                            println!("play: {}", request.query);
                            // The second reading applies when the catalog has no song of the whole name.
                            for (every, when) in [(false, "always"), (true, "or")] {
                                let split = songs(&request.query, every);
                                if split.len() > 1 {
                                    let names: Vec<_> = split.iter().map(|s| &s.query).collect();
                                    println!("songs ({when}): {names:?}");
                                }
                            }
                        }
                        Understood::WakeOnly => {
                            armed.arm(SSRC);
                            println!("wake word on its own: waiting for the request (tone 2)");
                        }
                        Understood::Control(control) => println!("control: {control:?}"),
                        Understood::Nothing(miss) => println!("not a play command: {miss:?}"),
                    }
                }
            }
        }
    }

    if utterances == 0 {
        println!(
            "no utterance was handed to the larger model after {checks} wake check(s); \
             zero checks means the voice detector heard no speech, and a non-zero count \
             means the wake word is not being recognised (see WAKE_WORDS)"
        );
    }
    println!("done.");
    Ok(())
}

/// Builds one speech-to-text engine.
fn build(
    model: &str,
    language: Option<&str>,
    prompt: Option<&str>,
) -> anyhow::Result<std::sync::Arc<dyn Transcriber>> {
    Ok(std::sync::Arc::new(
        shamash::direct::DirectTranscriber::new(model, language, prompt)?,
    ))
}
