//! Push-to-talk audio for the brain: microphone samples in whatever format the
//! OS delivers (float or 16-bit, any channel count, any rate) become PCM16
//! 24 kHz mono, cut into fixed chunks for `MediaKind::AudioIn` frames.
//!
//! OS-neutral and tested on any OS. The Windows client feeds it from WASAPI.

use std::time::Duration;

/// What a push-to-talk recorder has for the session right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VoiceEvent {
    /// Still waiting for the talk key, or nothing new yet.
    Idle,
    /// PCM16 24 kHz mono audio, little endian.
    Chunk(Vec<u8>),
    /// The user let go of the talk key (or the recording hit its cap).
    End,
}

/// A push-to-talk recorder: the Windows microphone, or a scripted fake.
pub trait VoiceSource {
    /// Waits up to `timeout` for the next event.
    fn next(&mut self, timeout: Duration) -> Result<VoiceEvent, String>;
}

/// Replays scripted events, then reports `End`. For tests and `--fake`.
pub struct ScriptedVoice(pub std::collections::VecDeque<VoiceEvent>);

impl VoiceSource for ScriptedVoice {
    fn next(&mut self, _timeout: Duration) -> Result<VoiceEvent, String> {
        Ok(self.0.pop_front().unwrap_or(VoiceEvent::End))
    }
}

/// Reads raw PCM16 24 kHz mono from a pipe (the tray app streams a
/// recording to `freefall-windows --voice-stdin`): each 100 ms is a chunk,
/// the end of the pipe is the end of the recording.
pub struct ReaderVoice {
    rx: std::sync::mpsc::Receiver<Result<VoiceEvent, String>>,
}

impl ReaderVoice {
    pub fn spawn(mut reader: impl std::io::Read + Send + 'static) -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut buf = vec![0u8; CHUNK_SAMPLES * 2];
            let mut filled = 0;
            let mut total = 0usize;
            let cap = (MAX_SECONDS * BRAIN_RATE) as usize * 2;
            loop {
                match reader.read(&mut buf[filled..]) {
                    Ok(0) => break,
                    Ok(n) => {
                        filled += n;
                        if filled == buf.len() {
                            total += filled;
                            if tx.send(Ok(VoiceEvent::Chunk(buf.clone()))).is_err() {
                                return;
                            }
                            filled = 0;
                            if total >= cap {
                                break;
                            }
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(e) => {
                        let _ = tx.send(Err(format!("voice pipe: {e}")));
                        return;
                    }
                }
            }
            // Whole samples only: an odd trailing byte is dropped.
            filled -= filled % 2;
            if filled > 0 {
                let _ = tx.send(Ok(VoiceEvent::Chunk(buf[..filled].to_vec())));
            }
            let _ = tx.send(Ok(VoiceEvent::End));
        });
        ReaderVoice { rx }
    }
}

impl VoiceSource for ReaderVoice {
    fn next(&mut self, timeout: Duration) -> Result<VoiceEvent, String> {
        match self.rx.recv_timeout(timeout) {
            Ok(e) => e,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Ok(VoiceEvent::Idle),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Ok(VoiceEvent::End),
        }
    }
}

/// Sample rate the brain expects (`x-media` in the protocol).
pub const BRAIN_RATE: u32 = 24_000;
/// One `AudioIn` frame: 100 ms at 24 kHz, 16-bit mono.
pub const CHUNK_SAMPLES: usize = 2_400;
/// Longest push to talk the client keeps (the brain also caps it).
pub const MAX_SECONDS: u32 = 120;

/// Linear resampler from any rate and channel count to 24 kHz mono PCM16.
/// Keeps state between calls, so blocks of any size give the same output as
/// one big block.
#[derive(Debug)]
pub struct Downmixer {
    in_rate: u32,
    channels: usize,
    /// Position of the next output sample, in input frames from `prev`.
    pos: f64,
    /// Last mono input sample of the previous block (index -1).
    prev: Option<f32>,
    pending: Vec<i16>,
    total_out: u64,
}

impl Downmixer {
    pub fn new(in_rate: u32, channels: usize) -> Result<Self, String> {
        if in_rate == 0 || in_rate > 384_000 {
            return Err(format!("unsupported microphone rate {in_rate}"));
        }
        if channels == 0 || channels > 32 {
            return Err(format!("unsupported channel count {channels}"));
        }
        Ok(Self { in_rate, channels, pos: 0.0, prev: None, pending: Vec::new(), total_out: 0 })
    }

    fn step(&self) -> f64 {
        self.in_rate as f64 / BRAIN_RATE as f64
    }

    /// Interleaved float samples in -1.0..=1.0.
    pub fn push_f32(&mut self, interleaved: &[f32]) {
        let mono: Vec<f32> = interleaved
            .chunks_exact(self.channels)
            .map(|f| f.iter().sum::<f32>() / self.channels as f32)
            .collect();
        self.push_mono(&mono);
    }

    /// Interleaved 16-bit samples.
    pub fn push_i16(&mut self, interleaved: &[i16]) {
        let mono: Vec<f32> = interleaved
            .chunks_exact(self.channels)
            .map(|f| f.iter().map(|&s| s as f32 / 32768.0).sum::<f32>() / self.channels as f32)
            .collect();
        self.push_mono(&mono);
    }

    fn push_mono(&mut self, mono: &[f32]) {
        if mono.is_empty() {
            return;
        }
        let cap = (MAX_SECONDS * BRAIN_RATE) as u64;
        let step = self.step();
        // hist[0] is the last sample of the previous block, when there was one;
        // `pos` is measured from hist[0].
        let mut hist = Vec::with_capacity(mono.len() + 1);
        if let Some(p) = self.prev {
            hist.push(p);
        }
        hist.extend_from_slice(mono);
        let last = (hist.len() - 1) as f64;
        let mut t = self.pos;
        while t <= last && self.total_out < cap {
            let i0 = t.floor() as usize;
            let frac = (t - i0 as f64) as f32;
            let a = hist[i0];
            let b = if i0 + 1 < hist.len() { hist[i0 + 1] } else { a };
            let v = (a + (b - a) * frac).clamp(-1.0, 1.0);
            self.pending.push((v * 32767.0).round() as i16);
            self.total_out += 1;
            t += step;
        }
        // The new hist[0] is this block's last sample, `last` frames on.
        self.pos = (t - last).max(0.0);
        self.prev = Some(hist[hist.len() - 1]);
    }

    /// Whole 100 ms chunks ready to send, as little-endian PCM16 bytes.
    pub fn take_chunks(&mut self) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        while self.pending.len() >= CHUNK_SAMPLES {
            let rest = self.pending.split_off(CHUNK_SAMPLES);
            out.push(to_le_bytes(&self.pending));
            self.pending = rest;
        }
        out
    }

    /// The last partial chunk, when the user lets go of the talk key.
    pub fn finish(&mut self) -> Option<Vec<u8>> {
        if self.pending.is_empty() {
            return None;
        }
        Some(to_le_bytes(&std::mem::take(&mut self.pending)))
    }

    /// Samples produced so far at 24 kHz.
    pub fn total_samples(&self) -> u64 {
        self.total_out
    }

    /// True once the push to talk reached `MAX_SECONDS`.
    pub fn full(&self) -> bool {
        self.total_out >= (MAX_SECONDS * BRAIN_RATE) as u64
    }
}

fn to_le_bytes(s: &[i16]) -> Vec<u8> {
    s.iter().flat_map(|v| v.to_le_bytes()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(rate: u32, ms: u32, channels: usize) -> Vec<f32> {
        let n = (rate as u64 * ms as u64 / 1000) as usize;
        let mut v = Vec::with_capacity(n * channels);
        for i in 0..n {
            let s = (2.0 * std::f32::consts::PI * 440.0 * i as f32 / rate as f32).sin() * 0.5;
            for _ in 0..channels {
                v.push(s);
            }
        }
        v
    }

    #[test]
    fn one_second_at_48k_stereo_gives_one_second_at_24k() {
        let mut d = Downmixer::new(48_000, 2).unwrap();
        d.push_f32(&sine(48_000, 1000, 2));
        let got = d.total_samples() as i64;
        assert!((got - 24_000).abs() <= 2, "{got}");
        let chunks = d.take_chunks();
        assert!(chunks.iter().all(|c| c.len() == CHUNK_SAMPLES * 2));
        let rest = d.finish().map_or(0, |b| b.len() / 2);
        assert_eq!(chunks.len() * CHUNK_SAMPLES + rest, got as usize);
    }

    #[test]
    fn block_size_does_not_change_the_output() {
        let input = sine(44_100, 500, 1);
        let mut whole = Downmixer::new(44_100, 1).unwrap();
        whole.push_f32(&input);
        let mut parts = Downmixer::new(44_100, 1).unwrap();
        for c in input.chunks(441) {
            parts.push_f32(c);
        }
        let a = whole.total_samples() as i64;
        let b = parts.total_samples() as i64;
        assert!((a - b).abs() <= 1, "{a} vs {b}");
    }

    #[test]
    fn i16_input_and_clipping() {
        let mut d = Downmixer::new(24_000, 1).unwrap();
        d.push_i16(&[i16::MAX, i16::MIN, 0, 16384]);
        let bytes = d.finish().unwrap();
        let s: Vec<i16> = bytes.chunks(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
        assert_eq!(s.len(), 4);
        assert!(s[0] > 32000 && s[1] < -32000 && s[2] == 0);
    }

    #[test]
    fn stops_at_the_cap_and_rejects_bad_formats() {
        let mut d = Downmixer::new(24_000, 1).unwrap();
        d.push_f32(&vec![0.1; (MAX_SECONDS * BRAIN_RATE) as usize + 500]);
        assert!(d.full());
        assert_eq!(d.total_samples(), (MAX_SECONDS * BRAIN_RATE) as u64);
        assert!(Downmixer::new(0, 1).is_err());
        assert!(Downmixer::new(48_000, 0).is_err());
    }

    #[test]
    fn a_pipe_becomes_chunks_then_end() {
        let bytes = vec![1u8; CHUNK_SAMPLES * 2 * 2 + 7];
        let mut v = ReaderVoice::spawn(std::io::Cursor::new(bytes));
        let mut sizes = Vec::new();
        loop {
            match v.next(Duration::from_secs(2)).unwrap() {
                VoiceEvent::Chunk(c) => sizes.push(c.len()),
                VoiceEvent::End => break,
                VoiceEvent::Idle => panic!("timed out"),
            }
        }
        assert_eq!(sizes, vec![CHUNK_SAMPLES * 2, CHUNK_SAMPLES * 2, 6]);
    }
}
