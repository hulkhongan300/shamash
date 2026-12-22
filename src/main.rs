use shamash::bot;
use shamash::config::Config;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

/// `warn` for everything, `info` for our modules: serenity and songbird log per packet at info.
const DEFAULT_LOG: &str = "warn,shamash=info";

/// Drops songbird's "RTCP decryption failed" warning, which fires constantly on a healthy connection.
struct WithoutRtcpNoise;

fn is_rtcp_noise(event: &tracing::Event<'_>) -> bool {
    use tracing::field::Visit;
    struct Message(String);
    impl Visit for Message {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            if field.name() == "message" {
                self.0 = format!("{value:?}");
            }
        }
        fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
            if field.name() == "message" {
                self.0 = value.to_string();
            }
        }
    }
    let mut message = Message(String::new());
    event.record(&mut message);
    event.metadata().target() == "songbird::driver::tasks::udp_rx"
        && message.0.starts_with("RTCP decryption failed")
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for WithoutRtcpNoise {
    /// By message, not module: the same module logs RTP/decode failures that must stay loud.
    fn event_enabled(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) -> bool {
        !is_rtcp_noise(event)
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Load .env before building the log filter so a RUST_LOG set there is honoured.
    let dotenv = dotenvy::dotenv();

    tracing_subscriber::registry()
        .with(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| DEFAULT_LOG.into()),
        )
        .with(WithoutRtcpNoise)
        .with(tracing_subscriber::fmt::layer())
        .init();

    if let Err(e) = dotenv
        && !e.not_found()
    {
        tracing::warn!(error = %e, "could not read .env");
    }
    bot::start(Config::from_env()?).await
}

#[cfg(test)]
#[path = "tests/main.rs"]
mod tests;
