//! Mirror audio playback on Windows: AAC-LC / S16LE PCM → `waveOut`.
//!
//! Runs on a dedicated worker thread with its own COM/MF apartment. Raw AAC-LC
//! access units from [`mc_mirror::audio::AudioAccessUnit`] are wrapped in a
//! 7-byte ADTS header and decoded by Windows' built-in Media Foundation AAC
//! decoder (`MFVideoFormat` equivalent `MFAudioFormat_AAC` via `MFTEnumEx`),
//! scaled by the host-only volume (`0.0` muted .. `1.0`), and written to the
//! default Windows playback device via `waveOut`.

#![allow(unsafe_code)]

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::JoinHandle;

use mc_mirror::audio::{AudioAccessUnit, AudioCodec, MAX_IN_FLIGHT_BUFFERS};
use windows::Win32::Media::Audio::{
    CALLBACK_NULL, HWAVEOUT, WAVE_FORMAT_PCM, WAVE_MAPPER, WAVEFORMATEX, WAVEHDR, waveOutClose,
    waveOutOpen, waveOutPrepareHeader, waveOutReset, waveOutUnprepareHeader, waveOutWrite,
};
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFMediaType, IMFTransform, MF_E_TRANSFORM_NEED_MORE_INPUT,
    MF_E_TRANSFORM_STREAM_CHANGE, MF_MT_AAC_PAYLOAD_TYPE, MF_MT_AUDIO_BITS_PER_SAMPLE,
    MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_SUBTYPE, MF_VERSION,
    MFAudioFormat_AAC, MFAudioFormat_Float, MFAudioFormat_PCM, MFCreateMemoryBuffer,
    MFCreateSample, MFMediaType_Audio, MFSTARTUP_FULL, MFShutdown, MFStartup,
    MFT_CATEGORY_AUDIO_DECODER, MFT_ENUM_FLAG_LOCALMFT, MFT_ENUM_FLAG_SORTANDFILTER,
    MFT_ENUM_FLAG_SYNCMFT, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
    MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO, MFTEnumEx,
};
use windows::Win32::System::Com::{
    COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::core::{HRESULT, Result};

/// ADTS sampling frequency table (ISO 14496-3).
const ADTS_SAMPLE_RATES: [u32; 13] = [
    96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000,
    7_350,
];

const WHDR_DONE_FLAG: u32 = 0x0000_0001;

enum AudioCommand {
    Feed(AudioAccessUnit),
    Stop,
}

/// Asynchronous mirror audio player with lock-free local volume control.
pub struct AudioPlayer {
    tx: Sender<AudioCommand>,
    volume_bits: Arc<AtomicU32>,
    join: Option<JoinHandle<()>>,
}

impl AudioPlayer {
    /// Spawns the audio playback thread with an initial local volume (`0.0..=1.0`).
    #[must_use]
    pub fn spawn(initial_volume: f32) -> Self {
        let clamped = initial_volume.clamp(0.0, 1.0);
        let volume_bits = Arc::new(AtomicU32::new(clamped.to_bits()));
        let (tx, rx) = mpsc::channel();
        let worker_vol = Arc::clone(&volume_bits);
        let join = std::thread::Builder::new()
            .name("mcl-mirror-audio".to_owned())
            .spawn(move || run_audio_worker(rx, worker_vol))
            .ok();
        Self {
            tx,
            volume_bits,
            join,
        }
    }

    /// Queues one decoded/demuxed audio access unit for playback.
    pub fn feed(&self, au: AudioAccessUnit) {
        let _ = self.tx.send(AudioCommand::Feed(au));
    }

    /// Updates the local playback volume (`0.0` = muted, `1.0` = full).
    pub fn set_volume(&self, volume: f32) {
        let clamped = volume.clamp(0.0, 1.0);
        self.volume_bits.store(clamped.to_bits(), Ordering::Relaxed);
    }
}

impl Drop for AudioPlayer {
    fn drop(&mut self) {
        let _ = self.tx.send(AudioCommand::Stop);
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
    }
}

/// Prepends a 7-byte ADTS header to a raw AAC-LC access unit so Windows'
/// Media Foundation AAC decoder can decode it without custom `HEAACWAVEINFO`.
#[must_use]
pub fn wrap_aac_adts(raw_aac: &[u8], sample_rate: u32, channels: u8) -> Option<Vec<u8>> {
    let sr_index = ADTS_SAMPLE_RATES
        .iter()
        .position(|&rate| rate == sample_rate)? as u8;
    let frame_len = raw_aac.len().checked_add(7)?;
    if frame_len >= (1 << 13) || !(1..=7).contains(&channels) {
        return None;
    }
    let profile: u8 = 1; // AAC-LC (object type 2 minus 1)
    let mut out = Vec::with_capacity(frame_len);
    out.push(0xFF);
    out.push(0xF1); // MPEG-4, Layer 0, no CRC
    out.push((profile << 6) | (sr_index << 2) | ((channels >> 2) & 0x01));
    out.push(((channels & 0x03) << 6) | (((frame_len >> 11) as u8) & 0x03));
    out.push(((frame_len >> 3) & 0xFF) as u8);
    out.push((((frame_len & 0x07) as u8) << 5) | 0x1F);
    out.push(0xFC);
    out.extend_from_slice(raw_aac);
    Some(out)
}

/// Applies software linear volume scaling (`0.0..=1.0`) in place to interleaved S16LE PCM.
pub fn scale_pcm_s16le(pcm: &mut [u8], volume: f32) {
    let vol = volume.clamp(0.0, 1.0);
    if vol <= 0.0001 {
        pcm.fill(0);
        return;
    }
    if (vol - 1.0).abs() < 0.0001 {
        return;
    }
    for chunk in pcm.as_chunks_mut::<2>().0 {
        let sample = i16::from_le_bytes(*chunk);
        let scaled = (f32::from(sample) * vol).round().clamp(-32768.0, 32767.0) as i16;
        *chunk = scaled.to_le_bytes();
    }
}

fn run_audio_worker(rx: Receiver<AudioCommand>, volume_bits: Arc<AtomicU32>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let mf_ok = MFStartup(MF_VERSION, MFSTARTUP_FULL).is_ok();
        let mut aac_decoder: Option<(u32, u8, MfAacDecoder)> = None;
        let mut wave_out: Option<WaveOutDevice> = None;

        while let Ok(cmd) = rx.recv() {
            match cmd {
                AudioCommand::Stop => break,
                AudioCommand::Feed(au) => {
                    let volume = f32::from_bits(volume_bits.load(Ordering::Relaxed));
                    // While muted, reclaim finished buffers and skip decoding/writing
                    // so muted sessions consume near-zero CPU and never claim audio devices.
                    if volume <= 0.0001 {
                        if let Some(dev) = wave_out.as_mut() {
                            dev.reclaim_done();
                        }
                        continue;
                    }
                    let (mut pcm, sample_rate, channels, already_scaled) = match au.codec {
                        AudioCodec::PcmS16Le => (au.data, au.sample_rate, au.channels, false),
                        AudioCodec::AacLc => {
                            if !mf_ok {
                                continue;
                            }
                            let Some(adts) = wrap_aac_adts(&au.data, au.sample_rate, au.channels)
                            else {
                                continue;
                            };
                            let need_new = aac_decoder.as_ref().is_none_or(|(sr, ch, _)| {
                                *sr != au.sample_rate || *ch != au.channels
                            });
                            if need_new {
                                aac_decoder = MfAacDecoder::new(au.sample_rate, au.channels)
                                    .ok()
                                    .map(|dec| (au.sample_rate, au.channels, dec));
                            }
                            let Some((_, _, dec)) = aac_decoder.as_mut() else {
                                continue;
                            };
                            match dec.decode(&adts, volume) {
                                Ok(decoded) => decoded,
                                Err(_) => continue,
                            }
                        }
                    };
                    if pcm.is_empty() || sample_rate == 0 || channels == 0 {
                        continue;
                    }
                    if !already_scaled {
                        scale_pcm_s16le(&mut pcm, volume);
                    }
                    let need_device = wave_out.as_ref().is_none_or(|dev| {
                        dev.sample_rate != sample_rate || dev.channels != channels
                    });
                    if need_device {
                        wave_out = WaveOutDevice::open(sample_rate, channels).ok();
                    }
                    if let Some(dev) = wave_out.as_mut() {
                        dev.write(pcm);
                    }
                }
            }
        }
        drop(wave_out);
        drop(aac_decoder);
        if mf_ok {
            let _ = MFShutdown();
        }
        CoUninitialize();
    }
}

struct QueuedBuffer {
    header: Box<WAVEHDR>,
    _data: Box<[u8]>,
}

struct WaveOutDevice {
    handle: HWAVEOUT,
    sample_rate: u32,
    channels: u8,
    in_flight: VecDeque<QueuedBuffer>,
}

impl WaveOutDevice {
    unsafe fn open(sample_rate: u32, channels: u8) -> std::result::Result<Self, u32> {
        unsafe {
            let block_align = u16::from(channels) * 2;
            let format = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_PCM as u16,
                nChannels: u16::from(channels),
                nSamplesPerSec: sample_rate,
                nAvgBytesPerSec: sample_rate * u32::from(block_align),
                nBlockAlign: block_align,
                wBitsPerSample: 16,
                cbSize: 0,
            };
            let mut handle = HWAVEOUT::default();
            let err = waveOutOpen(
                Some(&mut handle),
                WAVE_MAPPER,
                &format,
                None,
                None,
                CALLBACK_NULL,
            );
            if err != 0 {
                return Err(err);
            }
            Ok(Self {
                handle,
                sample_rate,
                channels,
                in_flight: VecDeque::new(),
            })
        }
    }

    unsafe fn reclaim_done(&mut self) {
        unsafe {
            while let Some(front) = self.in_flight.front() {
                if front.header.dwFlags & WHDR_DONE_FLAG == 0 {
                    break;
                }
                if let Some(mut done) = self.in_flight.pop_front() {
                    let _ = waveOutUnprepareHeader(
                        self.handle,
                        &mut *done.header,
                        std::mem::size_of::<WAVEHDR>() as u32,
                    );
                }
            }
        }
    }

    unsafe fn write(&mut self, pcm: Vec<u8>) {
        unsafe {
            self.reclaim_done();
            if self.in_flight.len() >= MAX_IN_FLIGHT_BUFFERS {
                // Drop stale packet rather than letting audio lag grow unbounded.
                return;
            }
            let mut data = pcm.into_boxed_slice();
            let mut header = Box::new(WAVEHDR {
                lpData: windows::core::PSTR(data.as_mut_ptr()),
                dwBufferLength: data.len() as u32,
                ..Default::default()
            });
            let size = std::mem::size_of::<WAVEHDR>() as u32;
            if waveOutPrepareHeader(self.handle, &mut *header, size) != 0 {
                return;
            }
            if waveOutWrite(self.handle, &mut *header, size) != 0 {
                let _ = waveOutUnprepareHeader(self.handle, &mut *header, size);
                return;
            }
            self.in_flight.push_back(QueuedBuffer {
                header,
                _data: data,
            });
        }
    }
}

impl Drop for WaveOutDevice {
    fn drop(&mut self) {
        unsafe {
            let _ = waveOutReset(self.handle);
            let size = std::mem::size_of::<WAVEHDR>() as u32;
            while let Some(mut buf) = self.in_flight.pop_front() {
                let _ = waveOutUnprepareHeader(self.handle, &mut *buf.header, size);
            }
            let _ = waveOutClose(self.handle);
        }
    }
}

struct MfAacDecoder {
    transform: IMFTransform,
    provides_samples: bool,
    output_is_float: bool,
    sample_rate: u32,
    channels: u8,
}

impl MfAacDecoder {
    unsafe fn new(sample_rate: u32, channels: u8) -> Result<Self> {
        unsafe {
            let input_info = MFT_REGISTER_TYPE_INFO {
                guidMajorType: MFMediaType_Audio,
                guidSubtype: MFAudioFormat_AAC,
            };
            let mut activates: *mut Option<IMFActivate> = std::ptr::null_mut();
            let mut count = 0_u32;
            MFTEnumEx(
                MFT_CATEGORY_AUDIO_DECODER,
                MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_LOCALMFT | MFT_ENUM_FLAG_SORTANDFILTER,
                Some(&input_info),
                None,
                &mut activates,
                &mut count,
            )?;
            let mut created: Option<IMFTransform> = None;
            if !activates.is_null() && count > 0 {
                let slice = std::slice::from_raw_parts_mut(activates, count as usize);
                for slot in slice {
                    if let Some(act) = slot.take()
                        && created.is_none()
                        && let Ok(mft) = act.ActivateObject::<IMFTransform>()
                    {
                        created = Some(mft);
                    }
                }
                CoTaskMemFree(Some(activates.cast()));
            }
            let transform = created.ok_or_else(|| windows::core::Error::from(HRESULT(-1)))?;
            // Start from the decoder's own ADTS template. A hand-built type
            // with only subtype + payload type + rate/channels is rejected by
            // the Windows 11 inbox MFT with MF_E_INVALIDMEDIATYPE; its
            // template also carries the required 32-bit decoded-sample depth
            // and the 12-byte HEAACWAVEINFO user-data block. Only the stream's
            // actual sample rate and channel count need substituting.
            let input = Self::adts_input_type(&transform, sample_rate, channels)?;
            if let Err(error) = transform.SetInputType(0, &input, 0) {
                eprintln!(
                    "<- mirror audio AAC SetInputType rejected: {} 0x{:08X}",
                    error.message(),
                    error.code().0 as u32
                );
                return Err(error);
            }

            let (output_is_float, out_sr, out_ch) =
                Self::negotiate_output(&transform, sample_rate, channels).inspect_err(|error| {
                    eprintln!(
                        "<- mirror audio AAC output negotiation failed: {} 0x{:08X}",
                        error.message(),
                        error.code().0 as u32
                    );
                })?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            let info = transform.GetOutputStreamInfo(0)?;
            let provides_samples = info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0;

            Ok(Self {
                transform,
                provides_samples,
                output_is_float,
                sample_rate: out_sr,
                channels: out_ch,
            })
        }
    }

    /// Finds the decoder's ADTS input template (AAC subtype, payload type 1)
    /// and specializes it for the incoming sample rate and channel count.
    unsafe fn adts_input_type(
        transform: &IMFTransform,
        sample_rate: u32,
        channels: u8,
    ) -> Result<IMFMediaType> {
        unsafe {
            let mut index = 0_u32;
            loop {
                let candidate = transform.GetInputAvailableType(0, index)?;
                index += 1;
                if candidate.GetGUID(&MF_MT_SUBTYPE)? == MFAudioFormat_AAC
                    && candidate
                        .GetUINT32(&MF_MT_AAC_PAYLOAD_TYPE)
                        .is_ok_and(|payload| payload == 1)
                {
                    candidate.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, sample_rate)?;
                    candidate.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, u32::from(channels))?;
                    return Ok(candidate);
                }
            }
        }
    }

    unsafe fn negotiate_output(
        transform: &IMFTransform,
        fallback_sr: u32,
        fallback_ch: u8,
    ) -> Result<(bool, u32, u8)> {
        unsafe {
            // Prefer 32-bit float output so host volume attenuation and soft limiting
            // run before quantizing to S16LE, preventing AAC-LC inter-sample overshoot
            // (> 1.0) from hard-clipping inside the MFT.
            let mut pcm_candidate: Option<IMFMediaType> = None;
            let mut index = 0_u32;
            while let Ok(candidate) = transform.GetOutputAvailableType(0, index) {
                index += 1;
                let Ok(subtype) = candidate.GetGUID(&MF_MT_SUBTYPE) else {
                    continue;
                };
                if subtype == MFAudioFormat_Float {
                    transform.SetOutputType(0, &candidate, 0)?;
                    let sr = candidate
                        .GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)
                        .unwrap_or(fallback_sr);
                    let ch = candidate
                        .GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)
                        .unwrap_or(u32::from(fallback_ch)) as u8;
                    return Ok((true, sr, ch));
                }
                if subtype == MFAudioFormat_PCM
                    && candidate
                        .GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE)
                        .unwrap_or(16)
                        == 16
                    && pcm_candidate.is_none()
                {
                    pcm_candidate = Some(candidate);
                }
            }
            if let Some(candidate) = pcm_candidate {
                transform.SetOutputType(0, &candidate, 0)?;
                let sr = candidate
                    .GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)
                    .unwrap_or(fallback_sr);
                let ch = candidate
                    .GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)
                    .unwrap_or(u32::from(fallback_ch)) as u8;
                return Ok((false, sr, ch));
            }
            Err(windows::core::Error::from(HRESULT(-1)))
        }
    }

    unsafe fn decode(
        &mut self,
        adts_frame: &[u8],
        volume: f32,
    ) -> Result<(Vec<u8>, u32, u8, bool)> {
        unsafe {
            let sample = MFCreateSample()?;
            let buffer = MFCreateMemoryBuffer(adts_frame.len().max(1) as u32)?;
            {
                let mut target: *mut u8 = std::ptr::null_mut();
                buffer.Lock(&mut target, None, None)?;
                if !target.is_null() {
                    std::ptr::copy_nonoverlapping(adts_frame.as_ptr(), target, adts_frame.len());
                }
                buffer.Unlock()?;
            }
            buffer.SetCurrentLength(adts_frame.len() as u32)?;
            sample.AddBuffer(&buffer)?;
            self.transform.ProcessInput(0, &sample, 0)?;

            let mut out = Vec::new();
            loop {
                let sample = if self.provides_samples {
                    None
                } else {
                    let info = self.transform.GetOutputStreamInfo(0)?;
                    let buf = MFCreateMemoryBuffer(info.cbSize.max(4096))?;
                    let sample = MFCreateSample()?;
                    sample.AddBuffer(&buf)?;
                    Some(sample)
                };
                let mut buffers = [MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: std::mem::ManuallyDrop::new(sample),
                    dwStatus: 0,
                    pEvents: std::mem::ManuallyDrop::new(None),
                }];
                let mut status = 0_u32;
                let res = self.transform.ProcessOutput(0, &mut buffers, &mut status);
                let sample = std::mem::ManuallyDrop::take(&mut buffers[0].pSample);
                let _ = std::mem::ManuallyDrop::take(&mut buffers[0].pEvents);
                match res {
                    Ok(()) => {
                        if let Some(sample) = sample
                            && let Ok(buf) = sample.ConvertToContiguousBuffer()
                        {
                            let mut src: *mut u8 = std::ptr::null_mut();
                            let mut len = 0_u32;
                            if buf.Lock(&mut src, None, Some(&mut len)).is_ok() {
                                if !src.is_null() && len > 0 {
                                    let raw = std::slice::from_raw_parts(src, len as usize);
                                    if self.output_is_float {
                                        out.extend_from_slice(
                                            &mc_mirror::audio::scale_and_limit_f32_to_s16le(
                                                raw, volume,
                                            ),
                                        );
                                    } else {
                                        out.extend_from_slice(raw);
                                    }
                                }
                                let _ = buf.Unlock();
                            }
                        }
                    }
                    Err(err) if err.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                    Err(err) if err.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                        let (is_f, sr, ch) = Self::negotiate_output(
                            &self.transform,
                            self.sample_rate,
                            self.channels,
                        )?;
                        self.output_is_float = is_f;
                        self.sample_rate = sr;
                        self.channels = ch;
                    }
                    Err(err) => return Err(err),
                }
            }
            Ok((out, self.sample_rate, self.channels, self.output_is_float))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adts_wrapper_sets_sync_word_and_length() {
        let payload = vec![0x21, 0x10, 0x04, 0x60];
        let wrapped = wrap_aac_adts(&payload, 48_000, 2).expect("valid ADTS");
        assert_eq!(wrapped.len(), 11);
        assert_eq!(wrapped[0], 0xFF);
        assert_eq!(wrapped[1], 0xF1);
        assert_eq!(&wrapped[7..], payload.as_slice());
        assert!(wrap_aac_adts(&payload, 12345, 2).is_none());
    }

    #[test]
    fn volume_scaling_and_float_conversion() {
        let mut pcm = [0x00_u8, 0x40, 0x00, 0xC0]; // +16384, -16384
        scale_pcm_s16le(&mut pcm, 0.5);
        assert_eq!(i16::from_le_bytes([pcm[0], pcm[1]]), 8192);
        assert_eq!(i16::from_le_bytes([pcm[2], pcm[3]]), -8192);
        scale_pcm_s16le(&mut pcm, 0.0);
        assert_eq!(pcm, [0, 0, 0, 0]);

        let mut f = Vec::new();
        f.extend_from_slice(&0.5_f32.to_le_bytes());
        f.extend_from_slice(&(-1.25_f32).to_le_bytes());
        let s16 = mc_mirror::audio::scale_and_limit_f32_to_s16le(&f, 1.0);
        assert_eq!(i16::from_le_bytes([s16[0], s16[1]]), 16384);
        let limited = i16::from_le_bytes([s16[2], s16[3]]);
        assert!(
            limited < -32_000 && limited > -32_767,
            "unexpected {limited}"
        );
    }

    #[test]
    fn system_aac_decoder_accepts_the_adts_template() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let mf_ok = MFStartup(MF_VERSION, MFSTARTUP_FULL).is_ok();
            let decoder = MfAacDecoder::new(48_000, 2)
                .map(|_| ())
                .map_err(|error| format!("{} 0x{:08X}", error.message(), error.code().0 as u32));
            let wave = WaveOutDevice::open(48_000, 2)
                .map(|_| ())
                .map_err(|code| format!("waveOutOpen code {code}"));
            eprintln!("MF={mf_ok} AAC decoder={decoder:?} waveOut={wave:?}");
            assert!(mf_ok, "Media Foundation startup failed");
            assert!(decoder.is_ok(), "system AAC decoder failed: {decoder:?}");
            if mf_ok {
                let _ = MFShutdown();
            }
            CoUninitialize();
        }
    }
}
