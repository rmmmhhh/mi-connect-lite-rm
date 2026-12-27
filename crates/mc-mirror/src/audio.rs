//! Audio formats carried alongside video in a Wi-Fi Display transport stream.

const ADTS_SAMPLE_RATES: [u32; 13] = [
    96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000,
    7_350,
];

/// Local playback gain. Muting never changes the phone's media volume.
#[derive(Debug, Clone, Copy)]
pub struct PlaybackVolume {
    gain: f32,
    audible: f32,
}

impl PlaybackVolume {
    /// Start muted at zero or remember the initial audible gain for unmute.
    #[must_use]
    pub fn new(gain: f32) -> Self {
        let mut value = Self {
            gain: 0.0,
            audible: 0.8,
        };
        value.set(gain);
        value
    }

    /// The gain currently applied to samples.
    #[must_use]
    pub const fn gain(self) -> f32 {
        self.gain
    }

    /// Update the gain without losing the last non-zero level at the left stop.
    pub fn set(&mut self, gain: f32) {
        if gain.is_finite() {
            self.gain = gain.clamp(0.0, 1.0);
            if self.gain > 0.0 {
                self.audible = self.gain;
            }
        }
    }

    /// Silence playback or restore even a very quiet previous gain exactly.
    pub fn toggle_mute(&mut self) {
        self.gain = if self.gain > 0.0 { 0.0 } else { self.audible };
    }
}

/// Target playback jitter buffer ceiling shared by host audio players (350 ms).
///
/// Tighter caps (e.g. 150 ms) cause routine Wi-Fi bursts and callback latency
/// to discard queued audio every few seconds.
pub const MAX_AUDIO_QUEUE_MS: u32 = 350;

/// Maximum queued host audio frames in flight (~341 ms at 48 kHz / 1024 frames per AAC packet).
pub const MAX_IN_FLIGHT_BUFFERS: usize = 16;

/// Maximum pending audio submissions waiting on the host playback queue.
///
/// Covers cold-start engine initialization stalls without dropping early packets.
pub const MAX_AUDIO_SUBMISSIONS: usize = 32;

/// Knee above which decoded float PCM peaks are smoothly soft-limited into `(-1.0, 1.0)`.
pub const SOFT_LIMIT_KNEE: f32 = 0.90;

/// Returns the maximum buffered frame count corresponding to [`MAX_AUDIO_QUEUE_MS`].
#[must_use]
pub const fn max_queued_audio_frames(sample_rate: u32) -> u32 {
    sample_rate.saturating_mul(MAX_AUDIO_QUEUE_MS) / 1_000
}

/// Smoothly limits a single normalized float PCM sample into `(-1.0, 1.0)`.
///
/// Samples within `[-SOFT_LIMIT_KNEE, SOFT_LIMIT_KNEE]` pass through untouched.
#[must_use]
pub fn soft_limit_sample(sample: f32) -> f32 {
    if !sample.is_finite() {
        return 0.0;
    }
    let abs = sample.abs();
    if abs <= SOFT_LIMIT_KNEE {
        return sample;
    }
    let headroom = 1.0 - SOFT_LIMIT_KNEE;
    let compressed = SOFT_LIMIT_KNEE + headroom * ((abs - SOFT_LIMIT_KNEE) / headroom).tanh();
    compressed.copysign(sample)
}

/// Applies [`soft_limit_sample`] in place to a slice of float PCM samples.
pub fn soft_limit_f32_in_place(samples: &mut [f32]) {
    for sample in samples {
        *sample = soft_limit_sample(*sample);
    }
}

/// Scales interleaved IEEE f32 PCM bytes by `volume` (`0.0..=1.0`), soft-limits
/// peaks above [`SOFT_LIMIT_KNEE`], and converts to interleaved S16LE PCM bytes.
///
/// Applying volume before limiting prevents AAC-LC inter-sample overshoot
/// (e.g. `1.14..1.25`) from being flat-topped before attenuation.
#[must_use]
pub fn scale_and_limit_f32_to_s16le(floats: &[u8], volume: f32) -> Vec<u8> {
    let vol = volume.clamp(0.0, 1.0);
    if vol <= 0.0001 {
        return vec![0_u8; (floats.len() / 4) * 2];
    }
    let mut out = Vec::with_capacity((floats.len() / 4) * 2);
    for chunk in floats.as_chunks::<4>().0 {
        let scaled = f32::from_le_bytes(*chunk) * vol;
        let limited = soft_limit_sample(scaled);
        #[allow(clippy::cast_possible_truncation)]
        let s16 = (limited * 32_767.0).round() as i16;
        out.extend_from_slice(&s16.to_le_bytes());
    }
    out
}

/// Audio format at the host playback boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum AudioCodec {
    /// Raw AAC-LC access unit, with the ADTS header removed.
    AacLc = 0,
    /// Interleaved, signed, 16-bit little-endian PCM.
    PcmS16Le = 1,
}

/// One ordered audio packet or block of PCM samples.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioAccessUnit {
    /// Codec of the bytes in `data`.
    pub codec: AudioCodec,
    /// Audio sampling frequency in Hz.
    pub sample_rate: u32,
    /// Number of interleaved channels.
    pub channels: u8,
    /// Number of samples per channel.
    pub frame_count: u32,
    /// Presentation timestamp in the 90 kHz MPEG clock, when known.
    pub pts_90khz: Option<u64>,
    /// Encoded AAC packet or little-endian PCM samples.
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AudioStreamFormat {
    AacAdts,
    WfdPcm { sample_rate: u32 },
}

impl AudioStreamFormat {
    pub(crate) fn from_pmt(stream_type: u8, mut descriptors: &[u8]) -> Option<Self> {
        match stream_type {
            0x0f => Some(Self::AacAdts),
            0x83 => {
                while let [tag, length, tail @ ..] = descriptors {
                    let (data, rest) = tail.split_at_checked(usize::from(*length))?;
                    if *tag == 0x83
                        && let Some(sample_format) = data.first()
                    {
                        let sample_rate = match sample_format >> 5 {
                            1 => 44_100,
                            2 => 48_000,
                            _ => return None,
                        };
                        return Some(Self::WfdPcm { sample_rate });
                    }
                    descriptors = rest;
                }
                Some(Self::WfdPcm {
                    sample_rate: 48_000,
                })
            }
            _ => None,
        }
    }
}

pub(crate) fn decode_wfd_pcm(
    data: &[u8],
    sample_rate: u32,
    pts_90khz: Option<u64>,
) -> Option<AudioAccessUnit> {
    let [0xa0, _, _, _, samples @ ..] = data else {
        return None;
    };
    if samples.is_empty() || samples.len() % 4 != 0 {
        return None;
    }
    let mut data = samples.to_vec();
    for sample in data.as_chunks_mut::<2>().0 {
        sample.swap(0, 1);
    }
    Some(AudioAccessUnit {
        codec: AudioCodec::PcmS16Le,
        sample_rate,
        channels: 2,
        frame_count: u32::try_from(samples.len() / 4).ok()?,
        pts_90khz,
        data,
    })
}

#[derive(Debug, Default)]
pub(crate) struct AdtsStream {
    buffer: Vec<u8>,
    next_pts: Option<u64>,
}

impl AdtsStream {
    pub(crate) fn reset(&mut self) {
        self.buffer.clear();
        self.next_pts = None;
    }

    pub(crate) fn push(
        &mut self,
        data: &[u8],
        pts: Option<u64>,
        mut emit: impl FnMut(AudioAccessUnit),
    ) {
        if self.buffer.is_empty() && pts.is_some() {
            self.next_pts = pts;
        }
        self.buffer.extend_from_slice(data);
        let mut consumed = 0;
        while let Some(header) = self.buffer[consumed..].get(..7) {
            if header[0] != 0xff || header[1] & 0xf6 != 0xf0 {
                consumed += 1;
                continue;
            }
            let header_len = if header[1] & 1 == 1 { 7 } else { 9 };
            let length = (usize::from(header[3] & 3) << 11)
                | (usize::from(header[4]) << 3)
                | (usize::from(header[5]) >> 5);
            if length <= header_len {
                consumed += 1;
                continue;
            }
            let Some(frame) = self.buffer.get(consumed..consumed + length) else {
                break;
            };
            consumed += length;
            let channels = ((header[2] & 1) << 2) | (header[3] >> 6);
            let sample_rate_index = (header[2] >> 2) & 0x0f;
            let Some(&sample_rate) = ADTS_SAMPLE_RATES.get(usize::from(sample_rate_index)) else {
                continue;
            };
            // WFD negotiates AAC-LC. A frame carries one AAC block per ADTS packet.
            if header[2] >> 6 != 1 || header[6] & 3 != 0 || !(1..=2).contains(&channels) {
                continue;
            }
            emit(AudioAccessUnit {
                codec: AudioCodec::AacLc,
                sample_rate,
                channels,
                frame_count: 1024,
                pts_90khz: self.next_pts,
                data: frame[header_len..].to_vec(),
            });
            self.next_pts = self
                .next_pts
                .map(|pts| (pts + 90_000 * 1024 / u64::from(sample_rate)) & ((1 << 33) - 1));
        }
        self.buffer.drain(..consumed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playback_volume_restores_quiet_levels_and_limits_invalid_input() {
        let mut v = PlaybackVolume::new(0.01);
        v.toggle_mute();
        assert_eq!(v.gain().to_bits(), 0.0_f32.to_bits());
        v.toggle_mute();
        assert_eq!(v.gain().to_bits(), 0.01_f32.to_bits());
        v.set(0.07);
        v.set(-0.1);
        v.toggle_mute();
        assert_eq!(v.gain().to_bits(), 0.07_f32.to_bits());
        v.set(1.2);
        v.set(f32::NAN);
        assert_eq!(v.gain().to_bits(), 1.0_f32.to_bits());
    }

    #[test]
    fn shared_queue_ceiling_scales_with_sample_rate() {
        assert_eq!(max_queued_audio_frames(48_000), 16_800);
        assert_eq!(max_queued_audio_frames(44_100), 15_435);
    }

    #[test]
    fn soft_limiter_preserves_normal_range_and_bounds_overshoot() {
        assert!((soft_limit_sample(0.0) - 0.0).abs() < f32::EPSILON);
        assert!((soft_limit_sample(0.5) - 0.5).abs() < f32::EPSILON);
        assert!((soft_limit_sample(-0.9) - (-0.9)).abs() < f32::EPSILON);
        let pos = soft_limit_sample(1.25);
        let neg = soft_limit_sample(-1.25);
        assert!(pos > 0.99 && pos < 1.0, "unexpected pos peak: {pos}");
        assert!(neg < -0.99 && neg > -1.0, "unexpected neg peak: {neg}");
        assert!((soft_limit_sample(f32::NAN) - 0.0).abs() < f32::EPSILON);
        assert!((soft_limit_sample(f32::INFINITY) - 0.0).abs() < f32::EPSILON);
    }

    #[test]
    fn scale_and_limit_attenuates_before_limiting() {
        let mut floats = Vec::new();
        floats.extend_from_slice(&1.2_f32.to_le_bytes());
        floats.extend_from_slice(&(-1.2_f32).to_le_bytes());
        // At 50% volume, 1.2 * 0.5 = 0.6 stays strictly linear with no clipping.
        let half = scale_and_limit_f32_to_s16le(&floats, 0.5);
        let s0 = i16::from_le_bytes([half[0], half[1]]);
        let s1 = i16::from_le_bytes([half[2], half[3]]);
        assert_eq!(s0, 19_660);
        assert_eq!(s1, -19_660);
        // At 100% volume, peaks remain bounded without wrapping or hitting full-scale flat top.
        let full = scale_and_limit_f32_to_s16le(&floats, 1.0);
        let f0 = i16::from_le_bytes([full[0], full[1]]);
        let f1 = i16::from_le_bytes([full[2], full[3]]);
        assert!(f0 > 32_000 && f0 < 32_767, "unexpected f0={f0}");
        assert!(f1 < -32_000 && f1 > -32_767, "unexpected f1={f1}");
        assert_eq!(scale_and_limit_f32_to_s16le(&floats, 0.0), vec![0; 4]);
    }
}
