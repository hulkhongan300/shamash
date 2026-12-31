use super::*;
use crate::segment::tests::{Marked, quiet, voice};

/// A model that answers every check with the same text.
struct FixedText(&'static str);

impl Transcriber for FixedText {
    fn transcribe(&self, _samples: &[f32]) -> anyhow::Result<String> {
        Ok(self.0.to_string())
    }
}

fn parser() -> CommandParser {
    CommandParser::new(["shamash".to_string(), "groovy".to_string()])
}

fn gate(armed: &Armed) -> WakeGate {
    WakeGate::with_detector(Arc::new(FixedText("")), parser(), armed.clone(), || {
        Box::new(Marked)
    })
}

fn checks(steps: &[Step]) -> usize {
    steps
        .iter()
        .filter(|s| matches!(s, Step::Check { closing: None, .. }))
        .count()
}

fn closing(steps: Vec<Step>) -> Option<Vec<f32>> {
    steps.into_iter().find_map(|s| match s {
        Step::Check { closing, .. } => closing,
        Step::Heard(_) => None,
    })
}

#[test]
fn silence_is_never_offered_for_checking() {
    let armed = Armed::default();
    let mut gate = gate(&armed);
    assert!(gate.push(1, &quiet(300)).is_empty());
}

#[test]
fn speech_is_checked_on_a_rolling_window() {
    let armed = Armed::default();
    let mut gate = gate(&armed);
    let steps: Vec<Step> = voice(200)
        .chunks(320)
        .flat_map(|c| gate.push(1, c))
        .collect();
    // 200 x 16 ms = 3.2 s of speech.
    assert!(checks(&steps) >= 5, "{} checks", checks(&steps));
    for step in &steps {
        if let Step::Check { window, .. } = step {
            assert!(window.len() <= samples(WAKE_WINDOW));
        }
    }
}

/// Words said with the wake word must not be lost.
#[test]
fn a_woken_utterance_is_delivered_whole() {
    let armed = Armed::default();
    let mut gate = gate(&armed);
    gate.push(1, &voice(40));
    let heard = gate.transcribed(1, "groovy play dracula", None, false);
    assert!(matches!(heard[..], [Heard::Wake { ssrc: 1 }]));

    gate.push(1, &voice(100));
    let steps = gate.push(1, &quiet(50));
    let audio = steps
        .into_iter()
        .find_map(|s| match s {
            Step::Heard(Heard::Utterance {
                audio,
                armed: false,
                ..
            }) => Some(audio),
            _ => None,
        })
        .expect("the utterance");
    assert!(audio.len() >= 140 * crate::segment::VAD_FRAME);
}

#[test]
fn ordinary_speech_is_not_delivered() {
    let armed = Armed::default();
    let mut gate = gate(&armed);
    gate.push(1, &voice(40));
    assert!(
        gate.transcribed(1, "what is for lunch", None, false)
            .is_empty()
    );
    let steps = gate.push(1, &quiet(50));
    let Some(Step::Check {
        closing: Some(audio),
        window,
        ..
    }) = steps.into_iter().next()
    else {
        panic!("expected a closing check");
    };
    assert!(window.len() <= samples(WAKE_WINDOW));
    assert!(
        gate.transcribed(1, "", Some(audio.clone()), false)
            .is_empty()
    );
    // Only offered for a second check.
    let heard = gate.transcribed(1, "what is for lunch", Some(audio.clone()), false);
    assert!(matches!(&heard[..], [Heard::Missed { ssrc: 1, audio: a }] if *a == audio));
}

#[test]
fn a_wake_word_in_conversation_does_not_wake() {
    let armed = Armed::default();
    let mut gate = gate(&armed);
    gate.push(1, &voice(40));
    assert!(
        gate.transcribed(1, "that is so groovy", None, false)
            .is_empty()
    );
    assert!(
        gate.transcribed(1, "i told groovy to", None, false)
            .is_empty()
    );
    assert!(
        gate.transcribed(1, "but play it again", None, false)
            .is_empty()
    );
}

#[test]
fn a_wake_word_at_the_very_end_is_caught_by_the_closing_check() {
    let armed = Armed::default();
    let mut gate = gate(&armed);
    gate.push(1, &voice(40));
    let audio = closing(gate.push(1, &quiet(50))).expect("a closing check");
    let heard = gate.transcribed(1, "okay shamash play", Some(audio), false);
    assert!(matches!(
        heard[..],
        [Heard::Wake { .. }, Heard::Utterance { armed: false, .. }]
    ));
}

#[test]
fn one_utterance_wakes_only_once() {
    let armed = Armed::default();
    let mut gate = gate(&armed);
    gate.push(1, &voice(40));
    assert_eq!(gate.transcribed(1, "groovy play", None, false).len(), 1);
    assert!(gate.transcribed(1, "groovy play", None, false).is_empty());
    assert_eq!(checks(&gate.push(1, &voice(100))), 0);
}

#[test]
fn an_armed_speaker_is_delivered_without_a_wake_word() {
    let armed = Armed::default();
    let mut gate = gate(&armed);
    armed.arm(7);
    let steps = gate.push(7, &voice(60));
    assert_eq!(checks(&steps), 0, "an armed speaker is not wake-checked");
    let closing = closing(gate.push(7, &quiet(50)));
    // The wake model writes nothing for a cough, so the request is still to come.
    assert!(gate.transcribed(7, " ", closing.clone(), true).is_empty());
    assert!(armed.is_armed(7), "a noise must not use the arming up");
    let heard = gate.transcribed(7, "dracula", closing, true);
    assert!(matches!(heard[..], [Heard::Utterance { armed: true, .. }]));
    assert!(!armed.is_armed(7), "arming is consumed");
}

/// The deadline is for starting to answer, not for finishing.
#[test]
fn a_request_begun_before_the_deadline_counts_after_it() {
    let armed = Armed::default();
    let mut gate = gate(&armed);
    let deadline = armed.arm(7);
    gate.push(7, &voice(60));
    armed.expire(7, deadline);
    assert!(closing(gate.push(7, &quiet(50))).is_some());
}

/// Discord drops a leaver from the ticks; without an utterance the music stays ducked for good.
#[test]
fn a_woken_speaker_who_leaves_still_ends_their_utterance() {
    let mut gate = gate(&Armed::default());
    gate.tick(&[(1, voice(40))]);
    gate.transcribed(1, "groovy play", None, false);
    let steps = gate.tick(&[(2, quiet(1))]);
    assert!(matches!(
        steps[..],
        [Step::Heard(Heard::Utterance { ssrc: 1, .. })]
    ));
    assert_eq!(gate.speakers.len(), 1, "the leaver is forgotten");
}

/// The length cap would otherwise cut a request that follows a long sentence.
#[test]
fn a_request_after_long_speech_is_not_cut() {
    let mut gate = gate(&Armed::default());
    gate.push(1, &voice(800));
    gate.transcribed(1, "groovy play", None, false);
    assert!(gate.push(1, &voice(300)).is_empty(), "cut by the cap");
}

#[test]
fn a_pause_is_not_checked_twice() {
    let mut gate = gate(&Armed::default());
    let count = |gate: &mut WakeGate, audio: Vec<f32>| -> usize {
        audio.chunks(320).map(|c| checks(&gate.push(1, c))).sum()
    };
    count(&mut gate, voice(40));
    assert!(count(&mut gate, quiet(20)) <= 1);
    assert_eq!(count(&mut gate, quiet(18)), 0, "nothing new was said");
}

/// With the rolling checks left out, a wake word early in the utterance is only in the closing one.
#[test]
fn a_gate_that_is_behind_checks_the_whole_utterance_once() {
    let mut gate = gate(&Armed::default());
    gate.behind = true;
    assert_eq!(checks(&gate.push(1, &voice(300))), 0);
    let steps = gate.push(1, &quiet(50));
    let [Step::Check { window, .. }] = &steps[..] else {
        panic!("expected one closing check");
    };
    assert!(window.len() >= 300 * crate::segment::VAD_FRAME);
}

#[test]
fn speakers_are_kept_apart() {
    let armed = Armed::default();
    let mut gate = gate(&armed);
    gate.push(1, &voice(40));
    gate.push(2, &voice(40));
    gate.transcribed(1, "groovy play", None, false);
    let other = gate.push(2, &quiet(50));
    assert!(
        other
            .iter()
            .all(|s| !matches!(s, Step::Heard(Heard::Utterance { .. }))),
        "speaker 2 never said the wake word"
    );
    let first = gate.push(1, &quiet(50));
    assert!(matches!(
        first[..],
        [
            Step::Heard(Heard::Pause { ssrc: 1, .. }),
            Step::Heard(Heard::Utterance { ssrc: 1, .. })
        ]
    ));
}

#[test]
fn an_expired_arming_is_not_live() {
    let armed = Armed::default();
    let deadline = armed.arm(3);
    assert!(armed.expire(3, deadline));
    assert!(!armed.take(3));
    let old = Instant::now();
    armed.arm(3);
    assert!(!armed.expire(3, old));
    assert!(armed.is_armed(3));
}

#[tokio::test]
async fn the_loop_drops_audio_while_locked() {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<Tick>();
    let heard = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&heard);
    let armed = Armed::default();
    let gate = WakeGate::with_detector(
        Arc::new(FixedText("groovy play dracula")),
        parser(),
        armed,
        || Box::new(Marked),
    );
    let handle = tokio::spawn(run_wake_gate(
        gate,
        rx,
        || true,
        move |h| seen.lock().unwrap().push(format!("{h:?}").len()),
    ));
    tx.send(vec![(1, voice(100))]).unwrap();
    tx.send(vec![(1, quiet(60))]).unwrap();
    drop(tx);
    handle.await.unwrap();
    assert!(heard.lock().unwrap().is_empty());
}

#[tokio::test]
async fn the_loop_delivers_the_wake_before_the_utterance() {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<Tick>();
    let order = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&order);
    let gate = WakeGate::with_detector(
        Arc::new(FixedText("groovy play dracula")),
        parser(),
        Armed::default(),
        || Box::new(Marked),
    );
    let handle = tokio::spawn(run_wake_gate(
        gate,
        rx,
        || false,
        move |h| {
            seen.lock().unwrap().push(match h {
                Heard::Wake { .. } => "wake",
                Heard::Pause { .. } => "pause",
                Heard::Utterance { .. } => "utterance",
                Heard::Missed { .. } => "missed",
            })
        },
    ));
    for chunk in voice(100).chunks(320) {
        tx.send(vec![(1, chunk.to_vec())]).unwrap();
    }
    tx.send(vec![(1, quiet(60))]).unwrap();
    drop(tx);
    handle.await.unwrap();
    assert_eq!(
        order.lock().unwrap().clone(),
        vec!["wake", "pause", "utterance"]
    );
}

#[tokio::test]
async fn the_loop_hears_unlock_while_locked() {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<Tick>();
    let heard = Arc::new(Mutex::new(0));
    let seen = Arc::clone(&heard);
    let gate = WakeGate::with_detector(
        Arc::new(FixedText("groovy unlock")),
        parser(),
        Armed::default(),
        || Box::new(Marked),
    );
    let handle = tokio::spawn(run_wake_gate(
        gate,
        rx,
        || true,
        move |_| *seen.lock().unwrap() += 1,
    ));
    for chunk in voice(100).chunks(320) {
        tx.send(vec![(1, chunk.to_vec())]).unwrap();
    }
    tx.send(vec![(1, quiet(60))]).unwrap();
    drop(tx);
    handle.await.unwrap();
    assert_eq!(
        *heard.lock().unwrap(),
        3,
        "a wake, the pause and the utterance"
    );
}

/// Taking it would leave the timer nothing to expire, and the music ducked for good.
#[test]
fn an_expired_arming_is_left_for_its_timer_to_undo() {
    let armed = Armed::default();
    let deadline = Instant::now() - Duration::from_secs(1);
    armed.lock().insert(7, deadline);

    assert!(!armed.take(7), "an expired arming is not a request");
    assert!(
        armed.expire(7, deadline),
        "the timer must still find it and unduck"
    );
}

#[test]
fn a_live_arming_is_taken_once() {
    let armed = Armed::default();
    armed.arm(7);
    assert!(armed.take(7));
    assert!(!armed.take(7));
}

/// Counts its runs, and says how long the audio was.
struct Counting(std::sync::atomic::AtomicUsize);

impl Transcriber for Counting {
    fn transcribe(&self, samples: &[f32]) -> anyhow::Result<String> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(samples.len().to_string())
    }
}

#[tokio::test]
async fn an_early_run_is_used_only_for_the_audio_it_heard() {
    let counting = Arc::new(Counting(Default::default()));
    let models = Arc::new(BigModels::new(AsrEngine::Direct, "unused", None, None));
    *models.lock() = Some(counting.clone());
    let runs = || counting.0.load(std::sync::atomic::Ordering::Relaxed);
    let early = Early::default();

    early.start(&models, 1, vec![0.0; 10]);
    let words = early.transcribe(&models, 1, vec![0.0; 10]).await.unwrap();
    assert_eq!(
        (words.as_str(), runs()),
        ("10", 1),
        "the same audio ran again"
    );

    early.start(&models, 1, vec![0.0; 10]);
    let words = early.transcribe(&models, 1, vec![0.0; 30]).await.unwrap();
    assert_eq!(words, "30", "words of audio that went on");

    let before = runs();
    early.keep(1, vec![0.0; 40], "groovy play dracula".into());
    let words = early.transcribe(&models, 1, vec![0.0; 40]).await.unwrap();
    assert_eq!((words.as_str(), runs()), ("groovy play dracula", before));
}
