//! RTP + MPEG-2 Transport Stream (`MP2T`) demuxer for WFD video and audio.

use crate::audio::{AdtsStream, AudioAccessUnit, AudioStreamFormat, decode_wfd_pcm};

const TS_PACKET_SIZE: usize = 188;
const TS_SYNC_BYTE: u8 = 0x47;
const STREAM_TYPE_H264: u8 = 0x1B;
const STREAM_TYPE_HEVC: u8 = 0x24;

/// Video elementary stream codec identified in the MPEG-2 PMT.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoCodec {
    /// ITU-T H.264 / AVC (`0x1B`).
    H264,
    /// ITU-T H.265 / HEVC (`0x24`).
    Hevc,
}

/// Parsed RTP header fields and payload slice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RtpPacket<'a> {
    /// RTP payload type (usually `33` for `MP2T`, or `96` dynamic).
    pub payload_type: u8,
    /// RTP marker bit.
    pub marker: bool,
    /// RTP sequence number.
    pub sequence: u16,
    /// RTP timestamp.
    pub timestamp: u32,
    /// Underlying media payload (with CSRC, header extension, and padding removed).
    pub payload: &'a [u8],
}

/// Parses an RTP v2 packet. Returns `None` if malformed or truncated.
#[must_use]
pub fn parse_rtp_packet(packet: &[u8]) -> Option<RtpPacket<'_>> {
    if packet.len() < 12 || (packet[0] >> 6) != 2 {
        return None;
    }
    let has_padding = (packet[0] & 0x20) != 0;
    let has_ext = (packet[0] & 0x10) != 0;
    let cc = usize::from(packet[0] & 0x0f);

    let mut offset = 12 + cc * 4;
    if offset > packet.len() {
        return None;
    }
    if has_ext {
        if offset + 4 > packet.len() {
            return None;
        }
        let ext_words = usize::from(u16::from_be_bytes([packet[offset + 2], packet[offset + 3]]));
        offset += 4 + ext_words * 4;
        if offset > packet.len() {
            return None;
        }
    }
    let mut end = packet.len();
    if has_padding {
        let pad = usize::from(packet[end - 1]);
        if pad == 0 || end - offset < pad {
            return None;
        }
        end -= pad;
    }
    Some(RtpPacket {
        payload_type: packet[1] & 0x7f,
        marker: (packet[1] & 0x80) != 0,
        sequence: u16::from_be_bytes([packet[2], packet[3]]),
        timestamp: u32::from_be_bytes([packet[4], packet[5], packet[6], packet[7]]),
        payload: &packet[offset..end],
    })
}

/// One decoded elementary video access unit in Annex-B byte-stream format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoAccessUnit {
    /// Video codec (`H264` or `Hevc`).
    pub codec: VideoCodec,
    /// Presentation timestamp in 90 kHz clock ticks, when present in the PES header.
    pub pts_90khz: Option<u64>,
    /// Whether this access unit contains an independently decodable picture.
    pub is_keyframe: bool,
    /// Annex-B NAL unit byte stream (`00 00 00 01 ...`).
    pub annex_b: Vec<u8>,
}

/// One completed media access unit, in transport order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaAccessUnit {
    /// Compressed H.264 or HEVC video.
    Video(VideoAccessUnit),
    /// One AAC-LC packet or a block of PCM.
    Audio(AudioAccessUnit),
}

#[derive(Debug)]
struct AudioTrack {
    pid: u16,
    format: AudioStreamFormat,
    continuity: Option<u8>,
    pes: Vec<u8>,
    adts: AdtsStream,
}

impl AudioTrack {
    fn receive(
        &mut self,
        payload: &[u8],
        starts_pes: bool,
        continuity: u8,
        out: &mut Vec<MediaAccessUnit>,
    ) {
        if let Some(previous) = self.continuity {
            if continuity == previous {
                return;
            }
            if continuity != (previous + 1) & 0x0f {
                self.pes.clear();
                self.adts.reset();
            }
        }
        self.continuity = Some(continuity);
        if starts_pes {
            if !self.pes.is_empty() {
                self.adts.reset();
            }
            self.pes.clear();
        } else if self.pes.is_empty() {
            return;
        }
        self.pes.extend_from_slice(payload);
        let Some(length) = pes_total_length(&self.pes) else {
            if self.pes.len() >= 6 {
                self.pes.clear();
                self.adts.reset();
            }
            return;
        };
        if self.pes.len() >= length {
            if let Some((data, pts)) = pes_payload(&self.pes[..length], |id| {
                (0xc0..=0xdf).contains(&id) || id == 0xbd
            }) {
                match self.format {
                    AudioStreamFormat::AacAdts => self.adts.push(data, pts, |unit| {
                        out.push(MediaAccessUnit::Audio(unit));
                    }),
                    AudioStreamFormat::WfdPcm { sample_rate } => {
                        if let Some(unit) = decode_wfd_pcm(data, sample_rate, pts) {
                            out.push(MediaAccessUnit::Audio(unit));
                        }
                    }
                }
            } else {
                self.adts.reset();
            }
            self.pes.clear();
        }
    }
}

/// Stateful MPEG-2 TS demuxer (`PAT` -> `PMT` -> video and audio `PES`).
#[derive(Debug, Default)]
pub struct TsDemuxer {
    buffer: Vec<u8>,
    pmt_pid: Option<u16>,
    video_pid: Option<u16>,
    video_codec: Option<VideoCodec>,
    video_continuity: Option<u8>,
    video_gap: bool,
    pes_buf: Vec<u8>,
    audio: Option<AudioTrack>,
}

impl TsDemuxer {
    /// Creates a fresh demuxer.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn push_media_bytes(&mut self, bytes: &[u8]) -> Vec<MediaAccessUnit> {
        self.buffer.extend_from_slice(bytes);
        let mut out = Vec::new();
        let mut consumed = 0;
        loop {
            let Some(sync_offset) = self.buffer[consumed..]
                .iter()
                .position(|&b| b == TS_SYNC_BYTE)
            else {
                consumed = self.buffer.len();
                break;
            };
            consumed += sync_offset;
            let remaining = &self.buffer[consumed..];
            if remaining.len() < TS_PACKET_SIZE {
                break;
            }
            // Verify next sync byte when a second packet is already buffered.
            if remaining.len() > TS_PACKET_SIZE && remaining[TS_PACKET_SIZE] != TS_SYNC_BYTE {
                consumed += 1;
                continue;
            }
            let mut packet = [0_u8; TS_PACKET_SIZE];
            packet.copy_from_slice(&remaining[..TS_PACKET_SIZE]);
            consumed += TS_PACKET_SIZE;
            if let Some(au) = self.handle_ts_packet(&packet, &mut out) {
                out.push(MediaAccessUnit::Video(au));
            }
            if pes_total_length(&self.pes_buf).is_some_and(|length| self.pes_buf.len() >= length)
                && let Some(au) = self.flush_pes()
            {
                out.push(MediaAccessUnit::Video(au));
            }
        }
        self.buffer.drain(..consumed);
        out
    }

    /// Parses an RTP packet or raw TS bytes and returns both video and audio units.
    pub fn push_media_packet(&mut self, packet: &[u8]) -> Vec<MediaAccessUnit> {
        self.push_media_bytes(parse_rtp_packet(packet).map_or(packet, |rtp| rtp.payload))
    }

    pub(crate) fn take_video_gap(&mut self) -> bool {
        std::mem::take(&mut self.video_gap)
    }

    /// Flushes any trailing buffered PES frame (for example, at stream EOF).
    #[must_use]
    pub fn flush(&mut self) -> Option<VideoAccessUnit> {
        self.flush_pes()
    }

    fn handle_ts_packet(
        &mut self,
        pkt: &[u8],
        out: &mut Vec<MediaAccessUnit>,
    ) -> Option<VideoAccessUnit> {
        if pkt.len() != TS_PACKET_SIZE || pkt[0] != TS_SYNC_BYTE {
            return None;
        }
        let pusi = (pkt[1] & 0x40) != 0;
        let pid = (u16::from(pkt[1] & 0x1f) << 8) | u16::from(pkt[2]);
        let afc = (pkt[3] >> 4) & 0x03;

        let mut offset = 4_usize;
        if afc == 2 || afc == 3 {
            let adap_len = usize::from(*pkt.get(offset)?);
            offset = offset.checked_add(1 + adap_len)?;
        }
        if afc == 0 || afc == 2 || offset >= pkt.len() {
            return None;
        }
        let payload = &pkt[offset..];

        if pid == 0x0000 {
            if pusi {
                self.parse_pat(payload);
            }
            return None;
        }
        if Some(pid) == self.pmt_pid {
            if pusi {
                self.parse_pmt(payload);
            }
            return None;
        }
        if let Some(audio) = &mut self.audio
            && audio.pid == pid
        {
            audio.receive(payload, pusi, pkt[3] & 0x0f, out);
            return None;
        }

        // Fallback detection if video starts before PAT/PMT is seen: look for PES video stream 0xE0..0xEF.
        if self.video_pid.is_none()
            && pusi
            && payload.len() >= 4
            && payload[0..3] == [0x00, 0x00, 0x01]
            && (0xE0..=0xEF).contains(&payload[3])
        {
            self.video_pid = Some(pid);
        }

        if Some(pid) == self.video_pid {
            let counter = pkt[3] & 0x0f;
            if let Some(previous) = self.video_continuity.replace(counter) {
                if counter == previous {
                    return None;
                }
                if counter != (previous + 1) & 0x0f {
                    // Unbounded video PES has no length check to reject a missing fragment.
                    self.pes_buf.clear();
                    self.video_gap = true;
                }
            }
            let emitted = if pusi && !self.pes_buf.is_empty() {
                self.flush_pes()
            } else {
                None
            };
            if pusi {
                self.pes_buf.clear();
            }
            // Ignore continuations when the PES ended earlier or its start was lost.
            if pusi || !self.pes_buf.is_empty() {
                self.pes_buf.extend_from_slice(payload);
            }
            return emitted;
        }
        None
    }

    fn parse_pat(&mut self, payload: &[u8]) {
        let Some(sec) = psi_section(payload) else {
            return;
        };
        if sec.first() != Some(&0x00) || sec.len() < 12 {
            return;
        }
        let sec_len = usize::from(((u16::from(sec[1] & 0x0f)) << 8) | u16::from(sec[2]));
        let end = (3 + sec_len).saturating_sub(4).min(sec.len());
        let mut i = 8_usize;
        while i + 4 <= end {
            let prog = u16::from_be_bytes([sec[i], sec[i + 1]]);
            let pid = (u16::from(sec[i + 2] & 0x1f) << 8) | u16::from(sec[i + 3]);
            if prog != 0 {
                self.pmt_pid = Some(pid);
                break;
            }
            i += 4;
        }
    }

    fn parse_pmt(&mut self, payload: &[u8]) {
        let Some(sec) = psi_section(payload) else {
            return;
        };
        if sec.first() != Some(&0x02) || sec.len() < 16 {
            return;
        }
        let sec_len = usize::from(((u16::from(sec[1] & 0x0f)) << 8) | u16::from(sec[2]));
        if sec.len() < 3 + sec_len {
            return;
        }
        let end = (3 + sec_len).saturating_sub(4);
        let prog_info_len = usize::from(((u16::from(sec[10] & 0x0f)) << 8) | u16::from(sec[11]));
        let mut i = 12 + prog_info_len;
        let mut audio = None;
        while i + 5 <= end {
            let stream_type = sec[i];
            let es_pid = (u16::from(sec[i + 1] & 0x1f) << 8) | u16::from(sec[i + 2]);
            let es_info_len =
                usize::from(((u16::from(sec[i + 3] & 0x0f)) << 8) | u16::from(sec[i + 4]));
            match stream_type {
                STREAM_TYPE_H264 => {
                    self.video_pid = Some(es_pid);
                    self.video_codec = Some(VideoCodec::H264);
                }
                STREAM_TYPE_HEVC => {
                    self.video_pid = Some(es_pid);
                    self.video_codec = Some(VideoCodec::Hevc);
                }
                _ if audio.is_none() => {
                    if let Some(format) =
                        sec.get(i + 5..i + 5 + es_info_len).and_then(|descriptors| {
                            AudioStreamFormat::from_pmt(stream_type, descriptors)
                        })
                    {
                        audio = Some((es_pid, format));
                    }
                }
                _ => {}
            }
            i += 5 + es_info_len;
        }
        if self.audio.as_ref().map(|track| (track.pid, track.format)) != audio {
            self.audio = audio.map(|(pid, format)| AudioTrack {
                pid,
                format,
                continuity: None,
                pes: Vec::new(),
                adts: AdtsStream::default(),
            });
        }
    }

    fn flush_pes(&mut self) -> Option<VideoAccessUnit> {
        let mut pes = std::mem::take(&mut self.pes_buf);
        if let Some(length) = pes_total_length(&pes) {
            if pes.len() < length {
                return None;
            }
            pes.truncate(length);
        }
        let (payload, pts_90khz) = pes_payload(&pes, |id| (0xe0..=0xef).contains(&id))?;
        let prefix_len = pes.len() - payload.len();
        pes.drain(..prefix_len);
        let annex_b = pes;
        let codec = self
            .video_codec
            .unwrap_or_else(|| infer_codec_from_annex_b(&annex_b));
        let is_keyframe = contains_keyframe(codec, &annex_b);
        Some(VideoAccessUnit {
            codec,
            pts_90khz,
            is_keyframe,
            annex_b,
        })
    }
}

fn pes_payload(pes: &[u8], valid_id: impl FnOnce(u8) -> bool) -> Option<(&[u8], Option<u64>)> {
    if pes.len() < 9 || pes[..3] != [0, 0, 1] || !valid_id(pes[3]) {
        return None;
    }
    let header_data_len = usize::from(pes[8]);
    let payload = pes
        .get(9 + header_data_len..)
        .filter(|data| !data.is_empty())?;
    let pts = if matches!(pes[7] >> 6, 2 | 3) && header_data_len >= 5 {
        parse_pts(&pes[9..14])
    } else {
        None
    };
    Some((payload, pts))
}

fn pes_total_length(pes: &[u8]) -> Option<usize> {
    let size = u16::from_be_bytes(pes.get(4..6)?.try_into().ok()?);
    // Video may declare zero (no length), so its next start remains the boundary.
    (size != 0).then(|| 6 + usize::from(size))
}

fn psi_section(payload: &[u8]) -> Option<&[u8]> {
    let pointer = usize::from(*payload.first()?);
    payload.get(1 + pointer..)
}

fn parse_pts(b: &[u8]) -> Option<u64> {
    if b.len() < 5 {
        return None;
    }
    let p32_30 = u64::from((b[0] >> 1) & 0x07) << 30;
    let p29_22 = u64::from(b[1]) << 22;
    let p21_15 = u64::from((b[2] >> 1) & 0x7f) << 15;
    let p14_07 = u64::from(b[3]) << 7;
    let p06_00 = u64::from((b[4] >> 1) & 0x7f);
    Some(p32_30 | p29_22 | p21_15 | p14_07 | p06_00)
}

/// Splits an Annex-B byte stream into individual NAL units (without start codes).
#[must_use]
pub fn split_annex_b_nalus(data: &[u8]) -> Vec<&[u8]> {
    let mut offsets = Vec::new();
    let mut i = 0_usize;
    while i + 3 <= data.len() {
        if i + 4 <= data.len() && data[i..i + 4] == [0x00, 0x00, 0x00, 0x01] {
            offsets.push((i, i + 4));
            i += 4;
        } else if data[i..i + 3] == [0x00, 0x00, 0x01] {
            offsets.push((i, i + 3));
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut nalus = Vec::with_capacity(offsets.len());
    for (idx, (_, start)) in offsets.iter().enumerate() {
        let end = offsets.get(idx + 1).map_or(data.len(), |(next, _)| *next);
        if *start < end {
            nalus.push(&data[*start..end]);
        }
    }
    nalus
}

fn infer_codec_from_annex_b(data: &[u8]) -> VideoCodec {
    // Only a real parameter set is a safe signal. Looking at any NAL header
    // alone misclassifies an H.264 non-IDR P slice (`0x41`, nal_ref_idc=2,
    // type=1): `(0x41 >> 1) & 0x3f` is 32, which is HEVC's VPS type. Prefer an
    // H.264 SPS/PPS and otherwise require an HEVC SPS (type 33), so a lone
    // P slice cannot flip the decoder to HEVC mid-stream.
    for nalu in split_annex_b_nalus(data) {
        if let Some(&b0) = nalu.first() {
            if matches!(b0 & 0x1f, 7 | 8) {
                return VideoCodec::H264;
            }
            let hevc_type = (b0 >> 1) & 0x3f;
            if hevc_type == 33 && (b0 & 0x80) == 0 {
                return VideoCodec::Hevc;
            }
        }
    }
    VideoCodec::H264
}

fn contains_keyframe(codec: VideoCodec, data: &[u8]) -> bool {
    split_annex_b_nalus(data).into_iter().any(|nalu| {
        let Some(&b0) = nalu.first() else {
            return false;
        };
        match codec {
            VideoCodec::H264 => b0 & 0x1f == 5,
            VideoCodec::Hevc => matches!((b0 >> 1) & 0x3f, 16..=21),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::AudioCodec;

    fn ts_packet(pid: u16, pusi: bool, payload: &[u8]) -> [u8; TS_PACKET_SIZE] {
        let mut pkt = [0xff_u8; TS_PACKET_SIZE];
        pkt[0] = TS_SYNC_BYTE;
        pkt[1] = u8::from(pusi) << 6 | u8::try_from((pid >> 8) & 0x1f).unwrap_or(0);
        pkt[2] = u8::try_from(pid & 0xff).unwrap_or(0);
        pkt[3] = 0x10; // payload only
        let copy_len = payload.len().min(TS_PACKET_SIZE - 4);
        pkt[4..4 + copy_len].copy_from_slice(&payload[..copy_len]);
        pkt
    }

    fn build_pat(pmt_pid: u16) -> [u8; TS_PACKET_SIZE] {
        let sec = [
            0x00, // pointer_field
            0x00, // table_id PAT
            0xb0,
            0x0d, // section_length = 13 (5 + 4 + 4 CRC)
            0x00,
            0x01,
            0xc1,
            0x00,
            0x00,
            0x00,
            0x01, // program 1
            0xe0 | u8::try_from((pmt_pid >> 8) & 0x1f).unwrap_or(0),
            u8::try_from(pmt_pid & 0xff).unwrap_or(0),
            0,
            0,
            0,
            0, // CRC placeholder
        ];
        ts_packet(0x0000, true, &sec)
    }

    fn build_pmt(pmt_pid: u16, stream_type: u8, video_pid: u16) -> [u8; TS_PACKET_SIZE] {
        let sec = [
            0x00, // pointer_field
            0x02, // table_id PMT
            0xb0,
            0x12, // section_length = 18 (9 + 5 + 4 CRC)
            0x00,
            0x01,
            0xc1,
            0x00,
            0x00,
            0xe0,
            0x10,
            0xf0,
            0x00, // prog_info_len = 0
            stream_type,
            0xe0 | u8::try_from((video_pid >> 8) & 0x1f).unwrap_or(0),
            u8::try_from(video_pid & 0xff).unwrap_or(0),
            0xf0,
            0x00, // es_info_len = 0
            0,
            0,
            0,
            0, // CRC placeholder
        ];
        ts_packet(pmt_pid, true, &sec)
    }

    #[test]
    fn rtp_header_strips_csrc_extension_and_padding() {
        let mut pkt = vec![
            0xB1, 33, // v=2, pad=1, ext=1, cc=1, PT=33 (MP2T)
            0x00, 0x07, // seq=7
            0x00, 0x00, 0x03, 0xe8, // ts=1000
            0x12, 0x34, 0x56, 0x78, // SSRC
            0, 0, 0, 1, // 1 CSRC
            0xbe, 0xde, 0x00, 0x01, // ext len = 1 word
            0xaa, 0xbb, 0xcc, 0xdd, // ext word
        ];
        pkt.extend_from_slice(b"PAYLOAD");
        pkt.extend_from_slice(&[0x00, 0x02]); // 2 padding bytes
        let parsed = parse_rtp_packet(&pkt).expect("rtp");
        assert_eq!(parsed.payload_type, 33);
        assert_eq!(parsed.sequence, 7);
        assert_eq!(parsed.timestamp, 1000);
        assert_eq!(parsed.payload, b"PAYLOAD");
    }

    #[test]
    fn demuxes_pat_pmt_and_h264_idr_access_unit() {
        let mut demux = TsDemuxer::new();
        let pat = build_pat(0x1000);
        let pmt = build_pmt(0x1000, STREAM_TYPE_H264, 0x0101);

        // Build two video PES frames so the second pusi flushes the first
        let mut pes1 = vec![
            0x00, 0x00, 0x01, 0xe0, 0x00, 0x00, 0x80, 0x80, 0x05, // PES + PTS
            0x21, 0x00, 0x05, 0x2b, 0x99, // PTS = 90000
        ];
        // SPS (type 7) + PPS (type 8) + IDR (type 5)
        let annex = b"\x00\x00\x00\x01\x67\x42\x00\x1e\x00\x00\x00\x01\x68\xce\x3c\x80\x00\x00\x00\x01\x65\x88\x84";
        pes1.extend_from_slice(annex);
        let vid1 = ts_packet(0x0101, true, &pes1);

        let pes2 = [
            0x00, 0x00, 0x01, 0xe0, 0x00, 0x00, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x41,
            0x9a,
        ];
        let mut vid2 = ts_packet(0x0101, true, &pes2);
        vid2[3] |= 1;

        let mut stream = Vec::new();
        stream.extend_from_slice(&pat);
        stream.extend_from_slice(&pmt);
        stream.extend_from_slice(&vid1);
        stream.extend_from_slice(&vid2);

        let units = demux.push_media_packet(&stream);
        let [MediaAccessUnit::Video(video)] = units.as_slice() else {
            panic!("expected a single video unit");
        };
        assert_eq!(video.codec, VideoCodec::H264);
        assert!(video.is_keyframe);
        assert!(video.pts_90khz.is_some());
        let nalus = split_annex_b_nalus(&video.annex_b);
        assert_eq!(nalus.len(), 3);
        assert_eq!(nalus[0][0] & 0x1f, 7);
        assert_eq!(nalus[2][0] & 0x1f, 5);

        let tail = demux.flush().expect("flushed tail frame");
        assert!(!tail.is_keyframe);
        assert_eq!(split_annex_b_nalus(&tail.annex_b).len(), 1);
    }

    #[test]
    fn video_gap_discards_partial_pes_and_resumes_at_next_start() {
        let mut demux = TsDemuxer::new();
        let mut start = ts_packet(
            0x101,
            true,
            &[0, 0, 1, 0xe0, 0, 0, 0x80, 0, 0, 0, 0, 1, 0x65],
        );
        start[3] |= 15;
        let mut fragment = ts_packet(0x101, false, &[0x88; 184]);
        assert_eq!(demux.push_media_packet(&start), []);
        assert_eq!(demux.push_media_packet(&fragment), []);
        assert_eq!(demux.push_media_packet(&fragment), []);
        assert_eq!(demux.pes_buf.len(), 368);
        assert!(!demux.take_video_gap());
        fragment[3] |= 2;
        assert_eq!(demux.push_media_packet(&fragment), []);
        assert!(demux.take_video_gap());
        assert!(!demux.take_video_gap());
        start[3] = 0x13;
        assert_eq!(demux.push_media_packet(&start), []);
        assert!(demux.flush().unwrap().is_keyframe);
    }

    #[test]
    fn emits_bounded_pes_as_soon_as_the_last_ts_packet_arrives() {
        let mut demux = TsDemuxer::new();
        let mut annex_b = vec![0, 0, 0, 1, 0x65];
        annex_b.resize(250, 0x88);
        let pes_length = u16::try_from(3 + annex_b.len()).unwrap().to_be_bytes();
        let mut pes = vec![0, 0, 1, 0xe0, pes_length[0], pes_length[1], 0x80, 0, 0];
        pes.extend_from_slice(&annex_b);
        let first = ts_packet(0x0101, true, &pes[..184]);
        let mut second = ts_packet(0x0101, false, &pes[184..]);
        second[3] |= 1;
        assert_eq!(demux.push_media_packet(&first), []);
        let units = demux.push_media_packet(&second);
        let [MediaAccessUnit::Video(video)] = units.as_slice() else {
            panic!("expected a single video unit");
        };
        assert_eq!(video.annex_b, annex_b);
        assert!(demux.flush().is_none());
    }

    #[test]
    fn demuxes_aac_and_pcm_from_the_pmt_audio_pid() {
        let pat = build_pat(0x1000);
        for (stream_type, stream_id, payload, codec, samples) in [
            (
                0x0f,
                0xc0,
                &[0xff, 0xf1, 0x4c, 0x80, 0x01, 0x3f, 0xfc, 0x12, 0x34][..],
                AudioCodec::AacLc,
                &[0x12, 0x34][..],
            ),
            (
                0x83,
                0xbd,
                &[0xa0, 0, 0, 0, 0x12, 0x34, 0xab, 0xcd],
                AudioCodec::PcmS16Le,
                &[0x34, 0x12, 0xcd, 0xab],
            ),
        ] {
            let mut demux = TsDemuxer::new();
            let pmt = build_pmt(0x1000, stream_type, 0x0110);
            assert_eq!(demux.push_media_packet(&pat), []);
            assert_eq!(demux.push_media_packet(&pmt), []);

            let length = u8::try_from(8 + payload.len()).unwrap();
            let mut pes = vec![
                0, 0, 1, stream_id, 0, length, 0x80, 0x80, 5, 0x21, 0, 5, 0xbf, 0x21,
            ];
            pes.extend_from_slice(payload);
            let units = demux.push_media_packet(&ts_packet(0x0110, true, &pes));
            let [MediaAccessUnit::Audio(audio)] = units.as_slice() else {
                panic!("expected one audio unit, got {units:?}");
            };
            assert_eq!(audio.codec, codec);
            assert_eq!(audio.sample_rate, 48_000);
            assert_eq!(audio.channels, 2);
            assert_eq!(audio.pts_90khz, Some(90_000));
            assert_eq!(audio.data, samples);
        }
    }

    #[test]
    fn h264_p_slice_0x41_is_not_inferred_as_hevc() {
        // (0x41 >> 1) & 0x3f == 32, which looks like HEVC VPS's type. A lone
        // P slice must not flip the decoder; only an actual parameter set may.
        assert_eq!(
            infer_codec_from_annex_b(&[0, 0, 0, 1, 0x41, 0x9a]),
            VideoCodec::H264
        );
        assert_eq!(
            infer_codec_from_annex_b(&[0, 0, 0, 1, 0x67, 0x42, 0, 0x1e]),
            VideoCodec::H264
        );
        assert_eq!(
            infer_codec_from_annex_b(&[0, 0, 0, 1, 0x42, 0x01, 0x01]),
            VideoCodec::Hevc
        );
    }
}
