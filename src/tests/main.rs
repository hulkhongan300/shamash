use super::{DEFAULT_LOG, WithoutRtcpNoise};
use std::sync::{Arc, Mutex};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::layer::SubscriberExt;

/// What the bot prints by default while `log` runs.
fn printed(log: impl FnOnce()) -> String {
    let buffer = Arc::new(Mutex::new(Vec::<u8>::new()));
    let sink = Arc::clone(&buffer);
    let subscriber = tracing_subscriber::registry()
        .with(EnvFilter::new(DEFAULT_LOG))
        .with(WithoutRtcpNoise)
        .with(tracing_subscriber::fmt::layer().with_writer(move || MutexWriter(Arc::clone(&sink))));
    tracing::subscriber::with_default(subscriber, log);
    // Not `try_unwrap`: tracing may still hold a clone, which flaked empty.
    let out = buffer.lock().unwrap().clone();
    String::from_utf8_lossy(&out).into_owned()
}

struct MutexWriter(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for MutexWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The model download and `VOICE_DIAG` log from modules of their own.
#[test]
fn every_module_of_ours_logs_info_by_default() {
    let printed = printed(|| {
        tracing::info!(target: "shamash::pipeline", "request heard");
        tracing::info!(target: "shamash::model", "downloading a model");
        tracing::info!(target: "shamash::listener", "voice diag");
    });
    for line in ["request heard", "downloading a model", "voice diag"] {
        assert!(printed.contains(line), "{line} is silenced: {printed}");
    }
}

#[test]
fn dependency_chatter_is_silenced_but_its_warnings_are_not() {
    let printed = printed(|| {
        tracing::info!(target: "serenity::gateway", "chatter");
        tracing::warn!(target: "serenity::gateway", "trouble");
    });
    assert!(!printed.contains("chatter"), "{printed}");
    assert!(printed.contains("trouble"), "{printed}");
}

/// What the bot prints for `message` warned from songbird's target.
fn printed_for(message: &str) -> String {
    printed(|| tracing::warn!(target: "songbird::driver::tasks::udp_rx", "{message}"))
}

#[test]
fn the_rtcp_decryption_warning_is_not_printed() {
    let printed = printed_for("RTCP decryption failed: Crypto(Error)");
    assert!(printed.is_empty(), "still reaching stdout: {printed}");
}

/// Same module, but these mean the bot stopped hearing.
#[test]
fn the_driver_warnings_that_matter_are_still_printed() {
    for message in [
        "RTP decryption failed: Crypto(Error)",
        "Decode error for SSRC 1234: Opus(Other)",
        "Illegal UDP packet from voice server.",
        "Failed to parse message of type Rtp(Unknown).",
    ] {
        let printed = printed_for(message);
        assert!(
            printed.contains(message),
            "{message} was dropped; it means the bot may have stopped hearing"
        );
    }
}

#[test]
fn our_own_warnings_are_still_printed() {
    let printed =
        printed(|| tracing::warn!(target: "shamash::pipeline", "RTCP decryption failed: ours"));
    assert!(
        printed.contains("ours"),
        "our own event was dropped by songbird's filter"
    );
}
