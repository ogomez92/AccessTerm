//! The tone that stands for an indentation: a short sine blip, higher for deeper. Built in
//! memory as a WAV and played asynchronously with PlaySound, so there is nothing to ship.

use std::cell::RefCell;
use std::collections::HashMap;

pub const SAMPLE_RATE: usize = 44_100;
pub const DURATION: f64 = 0.06;

/// 220 Hz, rising three semitones for each four columns, up to 32 columns.
pub fn frequency(indent: usize) -> f64 {
    220.0 * 2f64.powf(indent.min(32) as f64 / 16.0)
}

/// 16-bit mono PCM in a WAV container, with a short fade at each end so it does not click.
pub fn wav(indent: usize) -> Vec<u8> {
    let frames = (SAMPLE_RATE as f64 * DURATION) as usize;
    let fade = (SAMPLE_RATE / 200).max(1) as f64;
    let hertz = frequency(indent);
    let mut data = Vec::with_capacity(44 + frames * 2);
    let byte_count = (frames * 2) as u32;
    data.extend_from_slice(b"RIFF");
    data.extend_from_slice(&(36 + byte_count).to_le_bytes());
    data.extend_from_slice(b"WAVEfmt ");
    data.extend_from_slice(&16u32.to_le_bytes());
    data.extend_from_slice(&1u16.to_le_bytes());
    data.extend_from_slice(&1u16.to_le_bytes());
    data.extend_from_slice(&(SAMPLE_RATE as u32).to_le_bytes());
    data.extend_from_slice(&((SAMPLE_RATE * 2) as u32).to_le_bytes());
    data.extend_from_slice(&2u16.to_le_bytes());
    data.extend_from_slice(&16u16.to_le_bytes());
    data.extend_from_slice(b"data");
    data.extend_from_slice(&byte_count.to_le_bytes());
    for n in 0..frames {
        let envelope = (n as f64 / fade).min((frames - 1 - n) as f64 / fade).min(1.0);
        let value = (2.0 * std::f64::consts::PI * hertz * n as f64 / SAMPLE_RATE as f64).sin() * 0.25 * envelope;
        data.extend_from_slice(&((value * i16::MAX as f64) as i16).to_le_bytes());
    }
    data
}

thread_local! {
    // PlaySound with SND_MEMORY reads the buffer while it plays, so buffers live for good.
    static CACHE: RefCell<HashMap<usize, &'static [u8]>> = RefCell::new(HashMap::new());
}

pub fn play(indent: usize) {
    use windows_sys::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};
    let key = indent.min(32);
    let data: &'static [u8] = CACHE.with(|c| *c.borrow_mut().entry(key).or_insert_with(|| Box::leak(wav(key).into_boxed_slice())));
    unsafe {
        PlaySoundW(data.as_ptr() as *const u16, std::ptr::null_mut(), SND_MEMORY | SND_ASYNC | SND_NODEFAULT);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn wav_is_valid_and_pitch_differs() {
        let a = super::wav(4);
        let b = super::wav(8);
        assert_eq!(&a[..4], b"RIFF");
        assert_eq!(&a[8..12], b"WAVE");
        assert_eq!(a.len(), 44 + (super::SAMPLE_RATE as f64 * super::DURATION) as usize * 2);
        assert_ne!(a, b);
        assert!(super::frequency(4) < super::frequency(8));
    }
}
