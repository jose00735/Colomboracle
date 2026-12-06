//! A test track that is obviously not the original audio: soft noise, a beep every
//! second and a rising chirp every four seconds. Used from the extension's options to
//! check that the video's sound is really being replaced.

const RATE: u32 = 22_050;

/// 16-bit mono WAV, `seconds` long.
pub fn test_wav(seconds: u32) -> Vec<u8> {
    let n = (RATE * seconds) as usize;
    let mut samples = Vec::with_capacity(n);
    let mut seed: u32 = 0x1234_5678;
    let mut brown = 0.0f32;
    for i in 0..n {
        let t = i as f32 / RATE as f32;
        // xorshift noise, low-passed ("brown") so it sounds like hiss, not a scream
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        let white = (seed as f32 / u32::MAX as f32) * 2.0 - 1.0;
        brown = (brown + 0.02 * white).clamp(-1.0, 1.0) * 0.998;
        let mut s = 0.35 * brown + 0.04 * white;
        // 880 Hz beep, first 150 ms of each second
        let in_sec = t % 1.0;
        if in_sec < 0.15 {
            let env = (in_sec / 0.01).min(1.0) * ((0.15 - in_sec) / 0.01).min(1.0);
            s += 0.35 * env * (2.0 * std::f32::consts::PI * 880.0 * t).sin();
        }
        // rising chirp 300→1200 Hz over 0.6 s, every 4 s starting at 0.4 s
        let in4 = t % 4.0;
        if (0.4..1.0).contains(&in4) {
            let x = in4 - 0.4;
            let f = 300.0 * x + 900.0 * x * x / 0.6 / 2.0 * 2.0;
            s += 0.25 * (2.0 * std::f32::consts::PI * f).sin();
        }
        samples.push((s.clamp(-1.0, 1.0) * 30_000.0) as i16);
    }
    wav(&samples)
}

fn wav(samples: &[i16]) -> Vec<u8> {
    let data_len = (samples.len() * 2) as u32;
    let mut b = Vec::with_capacity(44 + data_len as usize);
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + data_len).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes()); // PCM
    b.extend_from_slice(&1u16.to_le_bytes()); // mono
    b.extend_from_slice(&RATE.to_le_bytes());
    b.extend_from_slice(&(RATE * 2).to_le_bytes());
    b.extend_from_slice(&2u16.to_le_bytes());
    b.extend_from_slice(&16u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        b.extend_from_slice(&s.to_le_bytes());
    }
    b
}

#[cfg(test)]
mod tests {
    #[test]
    fn wav_header_and_length() {
        let w = super::test_wav(2);
        assert_eq!(&w[..4], b"RIFF");
        assert_eq!(&w[8..12], b"WAVE");
        assert_eq!(w.len(), 44 + 2 * 22_050 * 2);
    }
}
