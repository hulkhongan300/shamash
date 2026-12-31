//! Listening: a small model checks for the wake word, then the whole utterance goes to the larger model.

use crate::config::AsrEngine;
use crate::direct::DirectTranscriber;
use crate::parakeet::HandyTranscriber;
use crate::parser::CommandParser;
use crate::segment::{SAMPLE_RATE, Segment, Segmenter, VoiceDetector};
use crate::transcriber::Transcriber;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedReceiver;

/// A voice stream's id within the call (an RTP SSRC). One per speaker.
pub type Ssrc = u32;

/// One tick of every speaker's samples; silent speakers get silence so utterances can end, and one who is missing has left.
pub type Tick = Vec<(Ssrc, Vec<f32>)>;

/// How much audio the small model looks at for the wake word.
pub const WAKE_WINDOW: Duration = Duration::from_millis(2000);

/// How often the small model runs while somebody speaks; the always-on cost.
pub const WAKE_HOP: Duration = Duration::from_millis(250);

/// How long a speaker who said only the wake word stays armed for the request.
pub const ARM_TTL: Duration = Duration::from_secs(8);

/// How much silence after the last voice a rolling check needs to have seen; the next one would hear nothing new.
const SEEN_SILENCE: Duration = Duration::from_millis(100);

/// Half a second of waiting 20 ms ticks: the small model is not keeping up.
const BACKLOG_TICKS: usize = 25;

fn samples(duration: Duration) -> usize {
    (duration.as_secs_f32() * SAMPLE_RATE as f32) as usize
}

/// Something the pipeline has to act on.
#[derive(Debug)]
pub enum Heard {
    /// Wake word heard mid-utterance; acknowledge now, the utterance follows.
    Wake { ssrc: Ssrc },
    /// A request has probably ended: `audio` is what [`Heard::Utterance`] will carry if nothing more is said.
    Pause { ssrc: Ssrc, audio: Vec<f32> },
    /// A finished utterance worth transcribing with the larger model.
    Utterance {
        ssrc: Ssrc,
        audio: Vec<f32>,
        /// Follows a bare wake word, so it is the request without one.
        armed: bool,
    },
    /// A finished utterance the small model heard no wake word in; the larger one may.
    Missed { ssrc: Ssrc, audio: Vec<f32> },
}

/// What one push asked the caller to do.
#[derive(Debug)]
pub enum Step {
    /// Run the small model on `window`, then call [`WakeGate::transcribed`] with the rest.
    Check {
        ssrc: Ssrc,
        window: Vec<f32>,
        /// Set on the final check of an utterance no rolling check woke on.
        closing: Option<Vec<f32>>,
        /// `closing` follows a bare wake word: it is the request if there are words in it.
        armed: bool,
    },
    Heard(Heard),
}

/// Speakers who said a bare wake word; their next utterance is the request.
#[derive(Debug, Clone, Default)]
pub struct Armed(Arc<Mutex<HashMap<Ssrc, Instant>>>);

impl Armed {
    /// Arms `ssrc` until `ARM_TTL` from now, returning that deadline.
    pub fn arm(&self, ssrc: Ssrc) -> Instant {
        let deadline = Instant::now() + ARM_TTL;
        self.lock().insert(ssrc, deadline);
        deadline
    }

    /// Whether `ssrc` is armed, without consuming it.
    pub fn is_armed(&self, ssrc: Ssrc) -> bool {
        self.lock()
            .get(&ssrc)
            .is_some_and(|deadline| Instant::now() < *deadline)
    }

    /// Consumes the arming if still live; an expired one stays for [`Armed::expire`] to undo.
    pub fn take(&self, ssrc: Ssrc) -> bool {
        let mut all = self.lock();
        let live = all
            .get(&ssrc)
            .is_some_and(|deadline| Instant::now() < *deadline);
        if live {
            all.remove(&ssrc);
        }
        live
    }

    /// Disarms only if still armed with `deadline`, so an old timer can't cancel a newer arming.
    pub fn expire(&self, ssrc: Ssrc, deadline: Instant) -> bool {
        let mut all = self.lock();
        if all.get(&ssrc) == Some(&deadline) {
            all.remove(&ssrc);
            true
        } else {
            false
        }
    }

    pub fn clear(&self) {
        self.lock().clear();
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<Ssrc, Instant>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

struct Speaker {
    segmenter: Segmenter,
    now: Progress,
}

/// What is known about the utterance a speaker is in.
#[derive(Default)]
struct Progress {
    since_check: usize,
    /// Length of the utterance at the last check.
    checked_to: usize,
    /// A check was left out for lack of time, so the closing one must cover everything.
    skipped: bool,
    woke: bool,
    /// Armed when it started, which counts even if it ends after the deadline.
    armed: bool,
}

/// Watches every speaker for the wake word and hands over their utterances.
pub struct WakeGate {
    transcriber: Arc<dyn Transcriber>,
    parser: CommandParser,
    armed: Armed,
    speakers: HashMap<Ssrc, Speaker>,
    detector: fn() -> Box<dyn VoiceDetector>,
    /// Ticks are piling up: leave the rolling checks out until they are worked off.
    behind: bool,
}

impl WakeGate {
    pub fn new(transcriber: Arc<dyn Transcriber>, parser: CommandParser, armed: Armed) -> Self {
        Self::with_detector(transcriber, parser, armed, || {
            Box::new(crate::segment::Earshot::default())
        })
    }

    /// As [`Self::new`], with a chosen voice detector. For tests.
    pub fn with_detector(
        transcriber: Arc<dyn Transcriber>,
        parser: CommandParser,
        armed: Armed,
        detector: fn() -> Box<dyn VoiceDetector>,
    ) -> Self {
        Self {
            transcriber,
            parser,
            armed,
            speakers: HashMap::new(),
            detector,
            behind: false,
        }
    }

    /// Disarms and ends everyone's utterance, as when listening is locked.
    fn reset(&mut self) -> Vec<Step> {
        self.armed.clear();
        self.tick(&[])
    }

    /// Feeds one tick; whoever is missing from it has left, which ends their utterance.
    pub fn tick(&mut self, tick: &[(Ssrc, Vec<f32>)]) -> Vec<Step> {
        let mut steps = Vec::new();
        let gone = |ssrc: &Ssrc, _: &mut Speaker| !tick.iter().any(|(here, _)| here == ssrc);
        for (ssrc, speaker) in self.speakers.extract_if(gone) {
            if let Some(utterance) = speaker.segmenter.finish() {
                steps.push(ended(&self.armed, ssrc, &speaker.now, utterance));
            }
        }
        for (ssrc, audio) in tick {
            steps.extend(self.push(*ssrc, audio));
        }
        steps
    }

    /// Feeds one speaker's samples; returns what to do about them, in order.
    fn push(&mut self, ssrc: Ssrc, audio: &[f32]) -> Vec<Step> {
        let detector = self.detector;
        let speaker = self.speakers.entry(ssrc).or_insert_with(|| Speaker {
            segmenter: Segmenter::new(detector()),
            now: Progress::default(),
        });

        let mut steps = Vec::new();
        for event in speaker.segmenter.push(audio) {
            match event {
                Segment::Started => {
                    speaker.now = Progress {
                        armed: self.armed.is_armed(ssrc),
                        ..Progress::default()
                    }
                }
                // Only a request is certain to reach the larger model.
                Segment::Paused => {
                    if speaker.now.woke || speaker.now.armed || self.armed.is_armed(ssrc) {
                        let audio = speaker.segmenter.trimmed().to_vec();
                        steps.push(Step::Heard(Heard::Pause { ssrc, audio }));
                    }
                }
                Segment::Ended(utterance) => {
                    steps.push(ended(&self.armed, ssrc, &speaker.now, utterance));
                }
            }
        }

        let (segmenter, now) = (&speaker.segmenter, &mut speaker.now);
        let checking = segmenter.in_speech() && !now.woke && !now.armed;
        if checking && !self.armed.is_armed(ssrc) {
            now.since_check += audio.len();
            let current = segmenter.current();
            if now.since_check >= samples(WAKE_HOP) && current.len() >= samples(WAKE_HOP) {
                now.since_check = 0;
                if self.behind {
                    now.skipped = true;
                } else if now.checked_to < segmenter.voiced_end() + samples(SEEN_SILENCE) {
                    now.checked_to = current.len();
                    steps.push(Step::Check {
                        ssrc,
                        window: tail(current, samples(WAKE_WINDOW)),
                        closing: None,
                        armed: false,
                    });
                }
            }
        }
        steps
    }

    /// The small model's verdict on a window offered by [`Step::Check`].
    pub fn transcribed(
        &mut self,
        ssrc: Ssrc,
        transcript: &str,
        closing: Option<Vec<f32>>,
        armed: bool,
    ) -> Vec<Heard> {
        tracing::debug!(ssrc, transcript = %transcript, "wake model heard");
        let speaker = self.speakers.get_mut(&ssrc);
        if armed && let Some(audio) = closing {
            // A cough or a click: keep waiting for the request.
            if !transcript.contains(char::is_alphanumeric) {
                return Vec::new();
            }
            self.armed.take(ssrc);
            // Speech cut by the length cap goes on, but the request has been made.
            if let Some(speaker) = speaker {
                speaker.now.armed = false;
            }
            return vec![Heard::Utterance { ssrc, audio, armed }];
        }
        if !self.parser.wakes_on(transcript) {
            // No words at all is a cough or a click.
            return closing
                .filter(|_| transcript.contains(char::is_alphanumeric))
                .map(|audio| Heard::Missed { ssrc, audio })
                .into_iter()
                .collect();
        }
        match (closing, speaker) {
            (Some(audio), _) => vec![
                Heard::Wake { ssrc },
                Heard::Utterance { ssrc, audio, armed },
            ],
            (None, Some(speaker)) if speaker.segmenter.in_speech() && !speaker.now.woke => {
                speaker.now.woke = true;
                speaker.segmenter.keep_last(samples(WAKE_WINDOW));
                vec![Heard::Wake { ssrc }]
            }
            _ => Vec::new(),
        }
    }
}

/// What to do with a finished utterance.
fn ended(armed: &Armed, ssrc: Ssrc, now: &Progress, audio: Vec<f32>) -> Step {
    if now.woke {
        armed.take(ssrc);
        return Step::Heard(Heard::Utterance {
            ssrc,
            audio,
            armed: false,
        });
    }
    let armed = now.armed || armed.is_armed(ssrc);
    // Rolling checks may have missed a wake word at the very end.
    let window = if armed || now.skipped {
        audio.clone()
    } else {
        tail(&audio, samples(WAKE_WINDOW))
    };
    Step::Check {
        ssrc,
        window,
        closing: Some(audio),
        armed,
    }
}

fn tail(audio: &[f32], len: usize) -> Vec<f32> {
    audio[audio.len().saturating_sub(len)..].to_vec()
}

/// Consumes ticks until the channel closes; while `locked()`, only "<wake word> unlock" gets through. `on_heard` must not block.
pub async fn run_wake_gate(
    mut gate: WakeGate,
    mut rx: UnboundedReceiver<Tick>,
    locked: impl Fn() -> bool,
    mut on_heard: impl FnMut(Heard),
) {
    let mut was_locked = false;
    let mut listening = true;
    while listening {
        let tick = rx.recv().await;
        listening = tick.is_some();
        let locked = locked();
        let mut steps = Vec::new();
        if locked && !was_locked {
            steps = gate.reset();
        }
        was_locked = locked;
        gate.behind = rx.len() > BACKLOG_TICKS;
        // No tick: the call is over, and so is what everybody was saying.
        steps.extend(gate.tick(&tick.unwrap_or_default()));

        for step in steps {
            let (ssrc, window, closing, armed) = match step {
                Step::Heard(heard) => {
                    on_heard(heard);
                    continue;
                }
                Step::Check {
                    ssrc,
                    window,
                    closing,
                    armed,
                } => (ssrc, window, closing, armed),
            };

            let transcriber = Arc::clone(&gate.transcriber);
            let inferred =
                tokio::task::spawn_blocking(move || transcriber.transcribe(&window)).await;
            let transcript = match inferred {
                Ok(Ok(text)) => text,
                Ok(Err(e)) => {
                    tracing::warn!(error = %format!("{e:#}"), "wake word transcription failed");
                    continue;
                }
                Err(e) => {
                    tracing::warn!(error = %e, "wake word transcription task failed");
                    continue;
                }
            };
            if locked && !gate.parser.unlocks_on(&transcript) {
                continue;
            }
            for heard in gate.transcribed(ssrc, &transcript, closing, armed) {
                on_heard(heard);
            }
        }
    }
}

/// Transcriptions begun at a pause, so the words are ready when the utterance ends.
#[derive(Default)]
pub struct Early(Mutex<HashMap<Ssrc, (Vec<f32>, Transcribing)>>);

type Transcribing = tokio::task::JoinHandle<anyhow::Result<String>>;

impl Early {
    /// Starts on `audio`, replacing whatever `ssrc` had started.
    pub fn start(&self, models: &Arc<BigModels>, ssrc: Ssrc, audio: Vec<f32>) {
        let task = models.transcribing(audio.clone());
        self.lock().insert(ssrc, (audio, task));
    }

    /// Keeps the words `audio` turned out to hold, so it is not transcribed again.
    pub fn keep(&self, ssrc: Ssrc, audio: Vec<f32>, words: String) {
        let done = tokio::spawn(std::future::ready(Ok(words)));
        self.lock().insert(ssrc, (audio, done));
    }

    /// The words of `audio`: the run already begun on exactly this audio, else a new one.
    pub async fn transcribe(
        &self,
        models: &Arc<BigModels>,
        ssrc: Ssrc,
        audio: Vec<f32>,
    ) -> anyhow::Result<String> {
        let begun = {
            let mut all = self.lock();
            match all.get(&ssrc) {
                Some((heard, _)) if *heard == audio => all.remove(&ssrc),
                _ => None,
            }
        };
        match begun {
            Some((_, task)) => task.await?,
            None => models.transcribing(audio).await?,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<Ssrc, (Vec<f32>, Transcribing)>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The larger model, loaded on first use then kept; the load blocks.
pub struct BigModels {
    engine: AsrEngine,
    model: String,
    language: Option<String>,
    prompt: Option<String>,
    loaded: Mutex<Option<Arc<dyn Transcriber>>>,
}

impl BigModels {
    pub fn new(
        engine: AsrEngine,
        model: &str,
        language: Option<&str>,
        prompt: Option<&str>,
    ) -> Self {
        Self {
            engine,
            model: model.to_string(),
            language: language.map(str::to_string),
            prompt: prompt.map(str::to_string),
            loaded: Mutex::new(None),
        }
    }

    /// The loaded model; the lock spans the load so preload and request don't both load.
    pub fn get_or_load(&self) -> anyhow::Result<Arc<dyn Transcriber>> {
        let mut slot = self.lock();
        if let Some(loaded) = slot.as_ref() {
            return Ok(Arc::clone(loaded));
        }
        let transcriber: Arc<dyn Transcriber> = match self.engine {
            AsrEngine::Direct => Arc::new(DirectTranscriber::new(
                &self.model,
                self.language.as_deref(),
                self.prompt.as_deref(),
            )?),
            AsrEngine::Handy => Arc::new(HandyTranscriber::new(&self.model)),
        };
        *slot = Some(Arc::clone(&transcriber));
        Ok(transcriber)
    }

    /// Loads if need be and transcribes, off the async threads.
    pub fn transcribing(self: &Arc<Self>, audio: Vec<f32>) -> Transcribing {
        let models = Arc::clone(self);
        tokio::task::spawn_blocking(move || {
            models
                .get_or_load()
                .and_then(|model| model.transcribe(&audio))
        })
    }

    /// Whether the weights are in memory already.
    pub fn is_loaded(&self) -> bool {
        self.loaded
            .try_lock()
            .map(|slot| slot.is_some())
            .unwrap_or(false)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Arc<dyn Transcriber>>> {
        self.loaded.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl std::fmt::Debug for BigModels {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BigModels")
            .field("model", &self.model)
            .field("loaded", &self.is_loaded())
            .finish()
    }
}

#[cfg(test)]
#[path = "tests/wake.rs"]
mod tests;
