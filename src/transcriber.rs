/// Converts PCM audio into transcribed text.
pub trait Transcriber: Send + Sync {
    /// Transcribes one utterance of mono f32 samples at 16 kHz.
    fn transcribe(&self, samples: &[f32]) -> anyhow::Result<String>;
}
