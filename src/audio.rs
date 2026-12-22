/// Root-mean-square level of one frame, 0.0..=1.0; true RMS, as mean square misses ordinary speech.
#[must_use]
pub fn rms(frame: &[f32]) -> f32 {
    if frame.is_empty() {
        return 0.0;
    }
    let mean_square = frame.iter().map(|s| s * s).sum::<f32>() / frame.len() as f32;
    mean_square.sqrt()
}

#[cfg(test)]
#[path = "tests/audio.rs"]
mod tests;
