use crate::config::Config;
use crate::listener::Speakers;
use crate::llm;
use crate::parser::{CommandParser, Control, ParseMiss, PlayRequest};
use crate::player::{Lookup, Player, Spoken, Tone};
use crate::state::{HttpClientKey, ListenLock};
use crate::timing::Timing;
use crate::voice::VoiceService;
use crate::wake::{ARM_TTL, Armed, BigModels, Early, Heard, Ssrc};
use serenity::model::id::GuildId;
use serenity::prelude::Context as SerenityContext;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;
use tokio::sync::Semaphore;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

/// What a transcribed utterance turned out to be.
#[derive(Debug, PartialEq)]
pub enum Understood {
    /// A request to play something.
    Request(PlayRequest),
    /// "groovy play" on its own: wait for the request.
    WakeOnly,
    /// "groovy skip", "groovy stop", "groovy pause", "groovy lock" and the like.
    Control(Control),
    /// Not a command after all.
    Nothing(Option<ParseMiss>),
}

/// Parses the larger model's transcript; `armed` means it follows a bare wake word.
pub fn understand(parser: &CommandParser, transcript: &str, armed: bool) -> Understood {
    if armed
        && parser.control(transcript).is_none()
        && let Some(request) = parser.armed_request(transcript)
    {
        return Understood::Request(request);
    }
    match parser.command(transcript) {
        Ok(request) => Understood::Request(request),
        Err(ParseMiss::EmptyRequest) => Understood::WakeOnly,
        Err(miss) => match parser.control(transcript) {
            Some(control) => Understood::Control(control),
            None => Understood::Nothing(Some(miss)),
        },
    }
}

/// A spoken request waiting its turn to be looked up and queued.
struct Job {
    request: PlayRequest,
    transcript: String,
    user: String,
    /// From [`Player::ticket`] when it was heard.
    ticket: u64,
    timing: Timing,
}

/// Second checks allowed at once; past that the larger model is not keeping up, and requests need it more.
const SECOND_CHECKS: usize = 2;

/// Turns what [`crate::wake`] hears into acknowledgements and songs.
pub struct ListenerPipeline {
    /// Loaded on first use, not at startup.
    pub models: Arc<BigModels>,
    pub parser: CommandParser,
    pub player: Arc<Player>,
    early: Early,
    armed: Armed,
    speakers: Speakers,
    lock: ListenLock,
    /// Wordless utterances, logged with the next real one.
    muted_utterances: AtomicUsize,
    second_checks: Semaphore,
}

impl ListenerPipeline {
    pub fn new(
        models: Arc<BigModels>,
        parser: CommandParser,
        player: Arc<Player>,
        armed: Armed,
        speakers: Speakers,
        lock: ListenLock,
    ) -> Self {
        Self {
            models,
            parser,
            player,
            early: Early::default(),
            armed,
            speakers,
            lock,
            muted_utterances: AtomicUsize::new(0),
            second_checks: Semaphore::new(SECOND_CHECKS),
        }
    }

    /// Starts the handler tasks and returns what the wake gate calls with each thing it hears.
    pub fn start(
        self: Arc<Self>,
        ctx: SerenityContext,
        config: Config,
        guild_id: GuildId,
    ) -> impl Fn(Heard) + Send + 'static {
        let (tx, mut heard) = unbounded_channel::<Heard>();
        let (jobs, mut waiting) = unbounded_channel::<Job>();
        let sentence_check = config.sentence_check;

        // Songs load on their own task, in order, so "groovy stop" is heard while one is loading.
        let (this, song_ctx, song_config) = (Arc::clone(&self), ctx.clone(), config.clone());
        tokio::spawn(async move {
            while let Some(job) = waiting.recv().await {
                this.play(&song_ctx, &song_config, guild_id, job).await;
            }
        });

        let this = Arc::clone(&self);
        tokio::spawn(async move {
            while let Some(heard) = heard.recv().await {
                match heard {
                    // Acted on as it is heard, below.
                    Heard::Pause { .. } | Heard::Missed { .. } => {}
                    // Again, in order: the same speaker's last utterance may just have unducked.
                    Heard::Wake { ssrc } => this.player.duck(guild_id, ssrc, true),
                    Heard::Utterance { ssrc, audio, armed } => {
                        let (keep_ducked, job) = this
                            .handle_utterance(&ctx, &config, guild_id, ssrc, audio, armed)
                            .await;
                        if !keep_ducked {
                            this.player.duck(guild_id, ssrc, false);
                        }
                        if let Some(job) = job {
                            let _ = jobs.send(job);
                        }
                    }
                }
            }
        });

        // Acted on at once, not behind somebody else's transcription.
        move |heard| {
            match heard {
                Heard::Pause { ssrc, audio } => return self.early.start(&self.models, ssrc, audio),
                Heard::Missed { ssrc, audio } => {
                    if sentence_check {
                        let (this, tx) = (Arc::clone(&self), tx.clone());
                        tokio::spawn(async move {
                            this.check_again(guild_id, ssrc, audio, tx).await;
                        });
                    }
                    return;
                }
                Heard::Wake { ssrc } => self.handle_wake(guild_id, ssrc),
                Heard::Utterance { .. } => {}
            }
            let _ = tx.send(heard);
        }
    }

    /// Has the larger model listen for a wake word the small one missed, and acts as if it had been heard.
    async fn check_again(
        self: &Arc<Self>,
        guild_id: GuildId,
        ssrc: Ssrc,
        audio: Vec<f32>,
        tx: UnboundedSender<Heard>,
    ) {
        let Ok(_permit) = self.second_checks.try_acquire() else {
            tracing::debug!(guild_id = %guild_id, "larger model is busy; not checking for a missed wake word");
            return;
        };
        let transcript = match self.models.transcribing(audio.clone()).await {
            Ok(Ok(transcript)) => transcript,
            Ok(Err(e)) => {
                tracing::warn!(guild_id = %guild_id, error = %format!("{e:#}"), "check for a missed wake word failed");
                return;
            }
            Err(e) => {
                tracing::warn!(guild_id = %guild_id, error = %e, "check for a missed wake word failed");
                return;
            }
        };
        // Nothing is logged here: this is mostly people talking to each other.
        if self.lock.is_locked(guild_id)
            || matches!(
                understand(&self.parser, &transcript, false),
                Understood::Nothing(_)
            )
        {
            return;
        }
        self.early.keep(ssrc, audio.clone(), transcript);
        self.handle_wake(guild_id, ssrc);
        let _ = tx.send(Heard::Wake { ssrc });
        let _ = tx.send(Heard::Utterance {
            ssrc,
            audio,
            armed: false,
        });
    }

    /// Ducks and plays the wake tone, warming the larger model while the speaker is still talking.
    fn handle_wake(self: &Arc<Self>, guild_id: GuildId, ssrc: Ssrc) {
        self.player.duck(guild_id, ssrc, true);
        let this = Arc::clone(self);
        tokio::spawn(async move {
            if let Err(e) = this.player.acknowledge(guild_id, Tone::Wake).await {
                tracing::warn!(guild_id = %guild_id, error = %format!("{e:#}"), "wake tone failed");
            }
        });
        let player = Arc::clone(&self.player);
        tokio::spawn(async move { player.warm_up().await });
        let models = Arc::clone(&self.models);
        tokio::task::spawn_blocking(move || {
            if let Err(e) = models.get_or_load() {
                tracing::error!(guild_id = %guild_id, error = %format!("{e:#}"), "could not load the larger model");
            }
        });
    }

    /// Acts on one utterance; returns whether to stay ducked (only while the speaker is armed) and the song asked for.
    async fn handle_utterance(
        self: &Arc<Self>,
        ctx: &SerenityContext,
        config: &Config,
        guild_id: GuildId,
        ssrc: Ssrc,
        audio: Vec<f32>,
        armed: bool,
    ) -> (bool, Option<Job>) {
        let timing = Timing::default();
        // Before transcribing, so a Stop pressed meanwhile counts.
        let ticket = self.player.ticket(guild_id);
        let Some(transcript) = self.transcribe(guild_id, ssrc, audio, &timing).await else {
            return (false, None);
        };
        let user = self.speakers.user(ssrc).map(|u| u.to_string());
        let user = user.as_deref().unwrap_or("unknown");

        // Locked: act on "groovy unlock" only, and log nothing that was said.
        if self.lock.is_locked(guild_id) {
            if understand(&self.parser, &transcript, false) == Understood::Control(Control::Unlock)
            {
                self.control(ctx, config, guild_id, Control::Unlock, user)
                    .await;
            }
            return (false, None);
        }

        if transcript.trim().is_empty() {
            self.muted_utterances.fetch_add(1, Ordering::Relaxed);
            tracing::debug!(guild_id = %guild_id, user, "heard an utterance but no words in it");
            return (false, None);
        }
        let skipped = self.muted_utterances.swap(0, Ordering::Relaxed);
        tracing::info!(guild_id = %guild_id, user, transcript = %transcript, armed, skipped, "request heard");

        match understand(&self.parser, &transcript, armed) {
            Understood::Request(request) => {
                let job = Job {
                    request,
                    user: user.to_string(),
                    transcript,
                    ticket,
                    timing,
                };
                (false, Some(job))
            }
            Understood::WakeOnly => {
                self.arm(guild_id, ssrc);
                (true, None)
            }
            Understood::Control(control) => {
                self.control(ctx, config, guild_id, control, user).await;
                (false, None)
            }
            Understood::Nothing(miss) => {
                // The false-wake log line.
                let reason = miss.map_or_else(|| "no request".to_string(), |m| m.to_string());
                tracing::info!(guild_id = %guild_id, user, transcript = %transcript, armed, reason, "woke, but heard no request");
                (false, None)
            }
        }
    }

    /// Plays the song or songs one request asked for, in order.
    async fn play(&self, ctx: &SerenityContext, config: &Config, guild_id: GuildId, job: Job) {
        let Job {
            request,
            transcript,
            user,
            ticket,
            timing,
        } = job;
        let (songs, mut lookup) = self.songs(guild_id, request, &timing).await;
        for request in &songs {
            tracing::info!(guild_id = %guild_id, user, request = %request.query, songs = songs.len(), "playing a request");
            // Only awaited when the words as heard match nothing.
            let rewrite = async {
                // The rewrite reads the whole transcript, so it only fits a single song.
                if songs.len() > 1 {
                    return None;
                }
                self.rewrite(ctx, config, guild_id, &transcript, &timing)
                    .await
            };
            let spoken = Spoken {
                request,
                lookup: lookup.take(),
                ticket,
            };
            if let Err(e) = self
                .player
                .play(ctx, config, guild_id, spoken, rewrite, &timing)
                .await
            {
                tracing::warn!(guild_id = %guild_id, error = %format!("{e:#}"), "playback failed");
            }
        }
        timing.log("voice");
    }

    /// The songs in one request: "x and play y" always splits, a bare "and" only if the whole phrase names nothing.
    async fn songs(
        &self,
        guild_id: GuildId,
        request: PlayRequest,
        timing: &Timing,
    ) -> (Vec<PlayRequest>, Option<Lookup>) {
        let sure = crate::parser::songs(&request.query, false);
        if sure.len() > 1 {
            return (sure, None);
        }
        let every = crate::parser::songs(&request.query, true);
        if every.len() < 2 || crate::parser::album_request(&request).is_some() {
            return (vec![request], None);
        }
        let no_rewrite = std::future::ready(None);
        let whole = self
            .player
            .look_up(guild_id, &request, no_rewrite, timing)
            .await;
        if whole.found() {
            (vec![request], Some(whole))
        } else {
            (every, None)
        }
    }

    /// Carries out a spoken control the way its slash command or button would.
    async fn control(
        &self,
        ctx: &SerenityContext,
        config: &Config,
        guild_id: GuildId,
        control: Control,
        user: &str,
    ) {
        tracing::info!(guild_id = %guild_id, user, ?control, "voice control");
        match control {
            Control::Skip => {
                // On its own task: the next song may take a while to load, and Stop must still be heard.
                let (player, ctx, config) = (self.player.clone(), ctx.clone(), config.clone());
                tokio::spawn(async move { player.skip(&ctx, &config, guild_id).await });
            }
            Control::Stop => {
                let left = match VoiceService::from_ctx(ctx).await {
                    Ok(service) => service.stop(ctx, guild_id).await,
                    Err(e) => Err(e),
                };
                if let Err(e) = left {
                    tracing::warn!(guild_id = %guild_id, error = %format!("{e:#}"), "could not leave the voice channel");
                }
            }
            Control::Lock => {
                self.lock.set(guild_id, true);
                self.player.release_duck(guild_id);
            }
            Control::Unlock => {
                self.lock.set(guild_id, false);
            }
            Control::Version => {
                self.player
                    .post_info(ctx, config, guild_id, &crate::bot::version())
                    .await;
            }
            Control::Pause | Control::Resume => {
                let paused = control == Control::Pause;
                if self.player.set_paused(guild_id, paused).is_none() {
                    tracing::info!(guild_id = %guild_id, "nothing to pause");
                }
                self.player.draw_dashboard(ctx, config, guild_id).await;
            }
        }
    }

    /// Bare wake word: play the ready tone and take the next utterance as the request.
    fn arm(self: &Arc<Self>, guild_id: GuildId, ssrc: Ssrc) {
        let deadline = self.armed.arm(ssrc);
        tracing::info!(guild_id = %guild_id, ssrc, "heard the wake word on its own; waiting for the request");
        let this = Arc::clone(self);
        tokio::spawn(async move {
            if let Err(e) = this.player.acknowledge(guild_id, Tone::Ready).await {
                tracing::warn!(guild_id = %guild_id, error = %format!("{e:#}"), "ready tone failed");
            }
            tokio::time::sleep(ARM_TTL).await;
            if this.armed.expire(ssrc, deadline) {
                tracing::debug!(guild_id = %guild_id, ssrc, "no request followed the wake word");
                this.player.duck(guild_id, ssrc, false);
            }
        });
    }

    async fn transcribe(
        &self,
        guild_id: GuildId,
        ssrc: Ssrc,
        audio: Vec<f32>,
        timing: &Timing,
    ) -> Option<String> {
        let inferring = Instant::now();
        let inferred = self.early.transcribe(&self.models, ssrc, audio).await;
        timing.record("transcription", inferring.elapsed());
        inferred
            .inspect_err(|e| {
                tracing::warn!(guild_id = %guild_id, error = %format!("{e:#}"), "transcription failed");
            })
            .ok()
    }

    /// `None` when the rewrite is off or produced nothing better.
    async fn rewrite(
        &self,
        ctx: &SerenityContext,
        config: &Config,
        guild_id: GuildId,
        transcript: &str,
        timing: &Timing,
    ) -> Option<String> {
        let endpoint = config.llm_endpoint.as_deref()?;
        let http = {
            let data = ctx.data.read().await;
            data.get::<HttpClientKey>().cloned()
        }?;
        let rewriting = Instant::now();
        let reply = llm::rewrite(&http, endpoint, &config.llm_model, transcript).await;
        timing.record("llm_rewrite", rewriting.elapsed());
        let rewritten = match reply {
            Ok(rewritten) => self.parser.strip_command(&rewritten?)?,
            Err(e) => {
                tracing::warn!(guild_id = %guild_id, error = %format!("{e:#}"), "the transcript rewrite failed");
                return None;
            }
        };
        tracing::info!(guild_id = %guild_id, rewrite = %rewritten, "trying the transcript rewrite");
        Some(rewritten)
    }
}

#[cfg(test)]
#[path = "tests/pipeline.rs"]
mod tests;
