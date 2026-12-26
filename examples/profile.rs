//! Profiles the listening hot path, offline and silent: `cargo run --release --example profile -- [rounds] [recording.wav]`.
//! Then, in real time, how long after the last word the request model's words are ready.
//! Each round one new speaker joins, talks and leaves; growing memory, threads or files after warm-up mean a leak.

use anyhow::Context as _;
use shamash::config::{AsrEngine, DEFAULT_WAKE_WORDS, HTTP_USER_AGENT};
use shamash::direct::DirectTranscriber;
use shamash::listener::FRAME_SAMPLES;
use shamash::model::{DEFAULT_MODEL_ID, SMALL_MODEL_ID};
use shamash::parser::CommandParser;
use shamash::segment::{Earshot, Segmenter};
use shamash::transcriber::Transcriber;
use shamash::wake::{Armed, BigModels, Early, Heard, Step, WakeGate, run_wake_gate};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::unbounded_channel;

mod wav;

/// A round that takes longer than this is a hang.
const HANG: Duration = Duration::from_secs(60);

/// `VmRSS` in MB, threads and open files.
fn usage() -> (f64, u64, usize) {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let field = |name: &str| {
        status
            .lines()
            .find_map(|line| line.strip_prefix(name))
            .and_then(|rest| rest.split_whitespace().next()?.parse::<u64>().ok())
            .unwrap_or_default()
    };
    let files = std::fs::read_dir("/proc/self/fd").map_or(0, Iterator::count);
    (field("VmRSS:") as f64 / 1024.0, field("Threads:"), files)
}

fn report(stage: &str, mut took: Vec<Duration>) {
    if took.is_empty() {
        return println!("{stage:<22} never ran");
    }
    let first = took[0];
    took.sort();
    let total: Duration = took.iter().sum();
    println!(
        "{stage:<22} runs {:>5}  first {first:>9.2?}  mean {:>9.2?}  p95 {:>9.2?}  max {:>9.2?}  total {:>9.2?}",
        took.len(),
        total / took.len() as u32,
        took[took.len() * 95 / 100],
        took[took.len() - 1],
        total,
    );
}

fn timed<T>(into: &mut Vec<Duration>, work: impl FnOnce() -> T) -> T {
    let started = Instant::now();
    let out = work();
    into.push(started.elapsed());
    out
}

/// Ticks in real time, as Discord sends them, through the bot's wake gate: from the last word to the request's words.
async fn voice_path(
    wake: Arc<dyn Transcriber>,
    models: Arc<BigModels>,
    speech: Vec<f32>,
    early_start: bool,
) -> anyhow::Result<Duration> {
    let parser = CommandParser::new(DEFAULT_WAKE_WORDS.iter().map(|w| w.to_string()));
    // Armed, as the recording need not say the wake word.
    let armed = Armed::default();
    armed.arm(1);
    let gate = WakeGate::new(wake, parser, armed);
    let early = Arc::new(Early::default());
    let (ticks, rx) = unbounded_channel();
    let (tx, mut heard) = unbounded_channel();
    let (starting, begin_on) = (Arc::clone(&early), Arc::clone(&models));
    tokio::spawn(run_wake_gate(
        gate,
        rx,
        || false,
        move |event| match event {
            Heard::Pause { ssrc, audio } if early_start => starting.start(&begin_on, ssrc, audio),
            Heard::Utterance { ssrc, audio, .. } => {
                let _ = tx.send((ssrc, audio));
            }
            _ => {}
        },
    ));
    let feeder = tokio::spawn(async move {
        let mut every = tokio::time::interval(Duration::from_millis(20));
        for frame in speech.chunks(FRAME_SAMPLES) {
            every.tick().await;
            let _ = ticks.send(vec![(1, frame.to_vec())]);
        }
        let spoke = Instant::now();
        for _ in 0..75 {
            every.tick().await;
            let _ = ticks.send(vec![(1, vec![0.0; FRAME_SAMPLES])]);
        }
        spoke
    });
    let (ssrc, audio) = heard.recv().await.context("no utterance came out")?;
    early.transcribe(&models, ssrc, audio).await?;
    let ready = Instant::now();
    Ok(ready.saturating_duration_since(feeder.await?))
}

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let rounds: u32 = args.next().map_or(Ok(200), |n| n.parse())?;
    let path = args.next();
    let path = path
        .as_deref()
        .unwrap_or("/usr/share/sounds/alsa/Front_Center.wav");
    let (speech, _) = wav::load(path)?;
    // Silence after it, so the utterance ends.
    let mut audio = speech.clone();
    audio.resize(speech.len() + 16_000, 0.0);
    println!(
        "{HTTP_USER_AGENT}: {rounds} rounds of {:.1}s audio",
        audio.len() as f32 / 16_000.0
    );

    let done = Arc::new(AtomicU64::new(0));
    let watched = Arc::clone(&done);
    std::thread::spawn(move || {
        let mut last = u64::MAX;
        loop {
            std::thread::sleep(HANG);
            let now = watched.load(Ordering::Relaxed);
            if now == last {
                eprintln!("HANG: no progress in {HANG:?} after {now} rounds");
                std::process::exit(2);
            }
            last = now;
        }
    });

    let mut loads = Vec::new();
    let wake: Arc<dyn Transcriber> = Arc::new(timed(&mut loads, || {
        DirectTranscriber::new(SMALL_MODEL_ID, None, None)
    })?);
    let models = Arc::new(BigModels::new(
        AsrEngine::Direct,
        DEFAULT_MODEL_ID,
        None,
        None,
    ));
    let request = timed(&mut loads, || models.get_or_load())?;
    println!(
        "load wake model {:.2?}, request model {:.2?}",
        loads[0], loads[1]
    );

    let (mut vad, mut checks, mut requests, mut parses) = (vec![], vec![], vec![], vec![]);
    let parser = CommandParser::new(DEFAULT_WAKE_WORDS.iter().map(|w| w.to_string()));
    let mut gate = WakeGate::new(wake.clone(), parser.clone(), Armed::default());
    let warm = (rounds / 10).max(5);
    let mut base = None;

    for round in 0..rounds {
        timed(&mut vad, || {
            Segmenter::new(Box::new(Earshot::default())).push(&audio)
        });
        // A new speaker each time, so anything kept per speaker would show.
        for frame in audio.chunks(FRAME_SAMPLES) {
            for step in gate.tick(&[(round, frame.to_vec())]) {
                if let Step::Check {
                    ssrc,
                    window,
                    closing,
                    armed,
                } = step
                {
                    let text = timed(&mut checks, || wake.transcribe(&window))?;
                    gate.transcribed(ssrc, &text, closing, armed);
                }
            }
        }
        gate.tick(&[]);
        let text = timed(&mut requests, || request.transcribe(&speech))?;
        timed(&mut parses, || {
            (parser.wakes_on(&text), parser.command(&text).is_ok())
        });
        done.fetch_add(1, Ordering::Relaxed);
        if round + 1 == warm {
            base = Some(usage());
        }
    }

    println!();
    report("voice detector", vad);
    report("wake model check", checks);
    report("request model", requests);
    report("parse", parses);

    // Before the runtime below, whose own threads are not a leak.
    let end = usage();

    let runtime = tokio::runtime::Runtime::new()?;
    for (stage, early_start) in [("words after speech", false), ("... started early", true)] {
        let mut took = Vec::new();
        for _ in 0..rounds.min(20) {
            let run = voice_path(wake.clone(), models.clone(), speech.clone(), early_start);
            took.push(runtime.block_on(async { tokio::time::timeout(HANG, run).await })??);
            done.fetch_add(1, Ordering::Relaxed);
        }
        report(stage, took);
    }
    if let Some(base) = base {
        println!(
            "\nafter {warm} rounds: {:.1} MB, {} threads, {} files\nafter {rounds} rounds: {:.1} MB, {} threads, {} files\ngrowth per round: {:.1} KB",
            base.0,
            base.1,
            base.2,
            end.0,
            end.1,
            end.2,
            (end.0 - base.0) * 1024.0 / f64::from(rounds.saturating_sub(warm).max(1)),
        );
    }
    Ok(())
}
