use crate::error::{Result, ZaloError};

const ANNEX_B_START_CODE: [u8; 4] = [0x00, 0x00, 0x00, 0x01];

/// Parsed RTP packet (RFC 3550).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RtpPacket {
    pub version: u8,
    pub padding: bool,
    pub extension: bool,
    pub marker: bool,
    pub payload_type: u8,
    pub sequence_number: u16,
    pub timestamp: u32,
    pub ssrc: u32,
    pub csrc: Vec<u32>,
    pub extension_profile: u16,
    pub extension_data: Vec<u8>,
    pub payload: Vec<u8>,
}

impl RtpPacket {
    /// Parses a raw RTP packet, validating `version == 2` and trimming RFC 3550 padding.
    pub fn parse(data: &[u8]) -> Result<Self> {
        if data.len() < 12 {
            return Err(ZaloError::InvalidArgument(format!(
                "RTP packet too short: expected >= 12 bytes, got {}",
                data.len()
            )));
        }

        let version = (data[0] >> 6) & 0x03;
        if version != 2 {
            return Err(ZaloError::InvalidArgument(format!(
                "Invalid RTP version: expected 2, got {version}"
            )));
        }

        let padding = (data[0] & 0x20) != 0;
        let extension = (data[0] & 0x10) != 0;
        let csrc_count = (data[0] & 0x0f) as usize;
        let marker = (data[1] & 0x80) != 0;
        let payload_type = data[1] & 0x7f;
        let sequence_number = u16::from_be_bytes([data[2], data[3]]);
        let timestamp = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
        let ssrc = u32::from_be_bytes([data[8], data[9], data[10], data[11]]);

        let mut offset = 12usize;
        let csrc_bytes = csrc_count * 4;
        if data.len() < offset + csrc_bytes {
            return Err(ZaloError::InvalidArgument(
                "RTP CSRC list exceeds packet length".into(),
            ));
        }

        let mut csrc = Vec::with_capacity(csrc_count);
        for &chunk in data[offset..offset + csrc_bytes].as_chunks::<4>().0 {
            csrc.push(u32::from_be_bytes(chunk));
        }
        offset += csrc_bytes;

        let (extension_profile, extension_data) = if extension {
            if data.len() < offset + 4 {
                return Err(ZaloError::InvalidArgument(
                    "RTP header extension prefix truncated".into(),
                ));
            }
            let profile = u16::from_be_bytes([data[offset], data[offset + 1]]);
            let ext_words = u16::from_be_bytes([data[offset + 2], data[offset + 3]]) as usize;
            offset += 4;
            let ext_len = ext_words
                .checked_mul(4)
                .ok_or_else(|| ZaloError::InvalidArgument("RTP extension length overflow".into()))?;
            if data.len() < offset + ext_len {
                return Err(ZaloError::InvalidArgument(
                    "RTP header extension data truncated".into(),
                ));
            }
            let ext = data[offset..offset + ext_len].to_vec();
            offset += ext_len;
            (profile, ext)
        } else {
            (0, Vec::new())
        };

        let mut payload_end = data.len();
        if padding {
            if payload_end <= offset {
                return Err(ZaloError::InvalidArgument(
                    "RTP packet marked padded but has no padding count octet".into(),
                ));
            }
            let pad_len = data[payload_end - 1] as usize;
            if pad_len == 0 || pad_len > payload_end - offset {
                return Err(ZaloError::InvalidArgument(format!(
                    "Invalid RTP padding length: {pad_len}"
                )));
            }
            payload_end -= pad_len;
        }

        Ok(Self {
            version,
            padding,
            extension,
            marker,
            payload_type,
            sequence_number,
            timestamp,
            ssrc,
            csrc,
            extension_profile,
            extension_data,
            payload: data[offset..payload_end].to_vec(),
        })
    }

    /// Serializes the RTP packet into big-endian wire bytes.
    pub fn encode(&self) -> Vec<u8> {
        let cc = self.csrc.len().min(15);
        let has_ext = self.extension || !self.extension_data.is_empty();
        let ext_words = if has_ext {
            self.extension_data.len().div_ceil(4)
        } else {
            0
        };

        let mut out = Vec::with_capacity(
            12 + cc * 4
                + if has_ext { 4 + ext_words * 4 } else { 0 }
                + self.payload.len()
                + 4,
        );

        let b0 = ((self.version & 0x03) << 6)
            | (u8::from(self.padding) << 5)
            | (u8::from(has_ext) << 4)
            | (cc as u8);
        let b1 = (u8::from(self.marker) << 7) | (self.payload_type & 0x7f);

        out.push(b0);
        out.push(b1);
        out.extend_from_slice(&self.sequence_number.to_be_bytes());
        out.extend_from_slice(&self.timestamp.to_be_bytes());
        out.extend_from_slice(&self.ssrc.to_be_bytes());
        for &src in &self.csrc[..cc] {
            out.extend_from_slice(&src.to_be_bytes());
        }

        if has_ext {
            out.extend_from_slice(&self.extension_profile.to_be_bytes());
            out.extend_from_slice(&(ext_words as u16).to_be_bytes());
            out.extend_from_slice(&self.extension_data);
            let pad_ext = ext_words * 4 - self.extension_data.len();
            if pad_ext > 0 {
                out.resize(out.len() + pad_ext, 0);
            }
        }

        out.extend_from_slice(&self.payload);

        if self.padding {
            let pad = 4 - (out.len() % 4);
            out.resize(out.len() + pad - 1, 0);
            out.push(pad as u8);
        }

        out
    }
}

/// Builds a 32-byte RFC 3550 RTCP Receiver Report (`PT = 201`, `RC = 1`).
pub fn build_rtcp_rr(
    sender_ssrc: u32,
    media_ssrc: u32,
    highest_seq_ext: u32,
    jitter: u32,
    lsr: u32,
    dlsr: u32,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(32);
    out.push(0x81);
    out.push(201);
    out.extend_from_slice(&7u16.to_be_bytes());
    out.extend_from_slice(&sender_ssrc.to_be_bytes());
    out.extend_from_slice(&media_ssrc.to_be_bytes());
    out.extend_from_slice(&[0u8; 4]);
    out.extend_from_slice(&highest_seq_ext.to_be_bytes());
    out.extend_from_slice(&jitter.to_be_bytes());
    out.extend_from_slice(&lsr.to_be_bytes());
    out.extend_from_slice(&dlsr.to_be_bytes());
    out
}

/// Builds a 28-byte RFC 3550 RTCP Sender Report (`PT = 200`, `RC = 0`).
pub fn build_rtcp_sr(
    sender_ssrc: u32,
    ntp_sec: u32,
    ntp_frac: u32,
    rtp_ts: u32,
    pkt_count: u32,
    octet_count: u32,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(28);
    out.push(0x80);
    out.push(200);
    out.extend_from_slice(&6u16.to_be_bytes());
    out.extend_from_slice(&sender_ssrc.to_be_bytes());
    out.extend_from_slice(&ntp_sec.to_be_bytes());
    out.extend_from_slice(&ntp_frac.to_be_bytes());
    out.extend_from_slice(&rtp_ts.to_be_bytes());
    out.extend_from_slice(&pkt_count.to_be_bytes());
    out.extend_from_slice(&octet_count.to_be_bytes());
    out
}

/// Builds a 12-byte RFC 4585 RTCP Picture Loss Indication (`PT = 206`, `FMT = 1`).
pub fn build_rtcp_pli(sender_ssrc: u32, media_ssrc: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(12);
    out.push(0x81);
    out.push(206);
    out.extend_from_slice(&2u16.to_be_bytes());
    out.extend_from_slice(&sender_ssrc.to_be_bytes());
    out.extend_from_slice(&media_ssrc.to_be_bytes());
    out
}

/// Encodes a linear 16-bit signed PCM sample to ITU-T G.711 μ-law (`PT = 0`).
pub fn ulaw_encode(sample: i16) -> u8 {
    const BIAS: i32 = 0x84;
    const CLIP: i32 = 32_635;

    let (sign, mut mag) = if sample < 0 {
        (0x80u8, -i32::from(sample))
    } else {
        (0x00u8, i32::from(sample))
    };

    if mag > CLIP {
        mag = CLIP;
    }
    mag += BIAS;

    let exp = (31 - (mag as u32).leading_zeros() - 7) as u8;
    let mant = ((mag >> (exp + 3)) & 0x0f) as u8;
    !(sign | (exp << 4) | mant)
}

/// Decodes an ITU-T G.711 μ-law byte (`PT = 0`) to a linear 16-bit signed PCM sample.
pub fn ulaw_decode(u_val: u8) -> i16 {
    const BIAS: i32 = 0x84;

    let inv = !u_val;
    let sign_neg = (inv & 0x80) != 0;
    let exp = (inv >> 4) & 0x07;
    let mant = i32::from(inv & 0x0f);
    let mag = ((mant << 3) + BIAS) << exp;
    let val = if sign_neg { BIAS - mag } else { mag - BIAS };
    val as i16
}

/// Encodes a linear 16-bit signed PCM sample to ITU-T G.711 A-law (`PT = 8`).
pub fn alaw_encode(sample: i16) -> u8 {
    let (mask, mag) = if sample >= 0 {
        (0xd5u8, i32::from(sample))
    } else {
        (0x55u8, -i32::from(sample) - 1)
    };

    let (seg, quant) = if mag < 256 {
        (0u8, ((mag >> 4) & 0x0f) as u8)
    } else {
        let seg = (31 - (mag as u32).leading_zeros() - 7) as u8;
        let quant = ((mag >> (seg + 3)) & 0x0f) as u8;
        (seg, quant)
    };

    ((seg << 4) | quant) ^ mask
}

/// Decodes an ITU-T G.711 A-law byte (`PT = 8`) to a linear 16-bit signed PCM sample.
pub fn alaw_decode(a_val: u8) -> i16 {
    let v = a_val ^ 0x55;
    let mut t = i32::from(v & 0x0f) << 4;
    let seg = (v & 0x70) >> 4;
    match seg {
        0 => t += 8,
        1 => t += 0x108,
        _ => {
            t += 0x108;
            t <<= seg - 1;
        }
    }
    if (v & 0x80) != 0 {
        t as i16
    } else {
        (-t) as i16
    }
}

fn find_annex_b_start_code(data: &[u8], from: usize) -> Option<(usize, usize)> {
    let mut i = from;
    while i + 2 < data.len() {
        if data[i] == 0x00 && data[i + 1] == 0x00 {
            if i + 3 < data.len() && data[i + 2] == 0x00 && data[i + 3] == 0x01 {
                return Some((i, 4));
            }
            if data[i + 2] == 0x01 {
                return Some((i, 3));
            }
        }
        i += 1;
    }
    None
}

/// Splits an H.264 Annex-B byte stream into NALU slices (supporting 3-byte and 4-byte start codes).
pub fn split_annex_b_nalus(annex_b: &[u8]) -> Vec<&[u8]> {
    let mut nalus = Vec::new();
    let Some((first_pos, first_len)) = find_annex_b_start_code(annex_b, 0) else {
        return nalus;
    };

    let mut nalu_start = first_pos + first_len;
    while let Some((next_pos, next_len)) = find_annex_b_start_code(annex_b, nalu_start) {
        let slice = &annex_b[nalu_start..next_pos];
        if !slice.is_empty() {
            nalus.push(slice);
        }
        nalu_start = next_pos + next_len;
    }

    if nalu_start < annex_b.len() {
        let tail = &annex_b[nalu_start..];
        if !tail.is_empty() {
            nalus.push(tail);
        }
    }

    nalus
}

/// Packetizes an H.264 Annex-B access unit into `(marker_bit, rtp_payload)` pairs per RFC 6184.
///
/// Emits Single NALU packets when `nalu.len() <= max_rtp_payload` and FU-A (`type 28`)
/// fragments otherwise, setting `marker = true` only on the final packet of the frame.
pub fn packetize_h264_annex_b(annex_b: &[u8], max_rtp_payload: usize) -> Vec<(bool, Vec<u8>)> {
    let mtu = max_rtp_payload.max(3);
    let nalus: Vec<&[u8]> = split_annex_b_nalus(annex_b)
        .into_iter()
        .filter(|nalu| !((nalu[0] & 0x1f) == 9 && nalu.len() > mtu))
        .collect();

    let mut out = Vec::new();
    let total_nalus = nalus.len();

    for (nalu_idx, nalu) in nalus.into_iter().enumerate() {
        let is_last_nalu = nalu_idx + 1 == total_nalus;
        if nalu.len() <= mtu {
            out.push((is_last_nalu, nalu.to_vec()));
            continue;
        }

        let nri_and_f = nalu[0] & 0xe0;
        let nal_type = nalu[0] & 0x1f;
        let fu_indicator = nri_and_f | 28;
        let max_frag = mtu - 2;
        let body = &nalu[1..];
        let total_frags = body.len().div_ceil(max_frag);

        for (frag_idx, chunk) in body.chunks(max_frag).enumerate() {
            let is_start = frag_idx == 0;
            let is_end = frag_idx + 1 == total_frags;
            let fu_header = (u8::from(is_start) << 7) | (u8::from(is_end) << 6) | nal_type;
            let mut pkt = Vec::with_capacity(2 + chunk.len());
            pkt.push(fu_indicator);
            pkt.push(fu_header);
            pkt.extend_from_slice(chunk);
            out.push((is_last_nalu && is_end, pkt));
        }
    }

    out
}

/// Stateful RFC 6184 H.264 depacketizer supporting Single NALU (`1..=23`), `STAP-A` (`24`),
/// and `FU-A` (`28`), with SPS/PPS caching and sequence-gap FU-A recovery.
#[derive(Debug, Default)]
pub struct H264Depacketizer {
    au_buf: Vec<u8>,
    fu_buf: Vec<u8>,
    in_fu: bool,
    last_seq: Option<u16>,
    last_sps: Option<Vec<u8>>,
    last_pps: Option<Vec<u8>>,
    au_has_sps: bool,
    au_has_pps: bool,
}

impl H264Depacketizer {
    /// Creates an empty [`H264Depacketizer`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds one RTP H.264 packet into the depacketizer and returns a complete Annex-B
    /// access unit when `marker == true` and valid NALUs were assembled.
    pub fn push_packet(&mut self, seq: u16, marker: bool, payload: &[u8]) -> Option<Vec<u8>> {
        if let Some(prev) = self.last_seq
            && seq != prev.wrapping_add(1)
        {
            self.reset_incomplete();
        }
        self.last_seq = Some(seq);

        if !payload.is_empty() {
            let nal_type = payload[0] & 0x1f;
            match nal_type {
                1..=23 => {
                    self.drop_fu();
                    self.push_complete_nalu(payload);
                }
                24 => {
                    self.drop_fu();
                    self.decode_stap_a(payload);
                }
                28 => {
                    self.decode_fu_a(payload);
                }
                _ => {}
            }
        }

        if !marker {
            return None;
        }

        self.drop_fu();
        self.au_has_sps = false;
        self.au_has_pps = false;
        if self.au_buf.is_empty() {
            None
        } else {
            Some(std::mem::take(&mut self.au_buf))
        }
    }

    /// Convenience wrapper over [`Self::push_packet`] accepting an [`RtpPacket`].
    pub fn push_rtp(&mut self, pkt: &RtpPacket) -> Option<Vec<u8>> {
        self.push_packet(pkt.sequence_number, pkt.marker, &pkt.payload)
    }

    fn drop_fu(&mut self) {
        self.fu_buf.clear();
        self.in_fu = false;
    }

    fn reset_incomplete(&mut self) {
        self.drop_fu();
        self.au_buf.clear();
        self.au_has_sps = false;
        self.au_has_pps = false;
    }

    fn decode_stap_a(&mut self, payload: &[u8]) {
        let mut pos = 1usize;
        while pos + 2 <= payload.len() {
            let nalu_len = u16::from_be_bytes([payload[pos], payload[pos + 1]]) as usize;
            pos += 2;
            if nalu_len == 0 || pos + nalu_len > payload.len() {
                break;
            }
            self.push_complete_nalu(&payload[pos..pos + nalu_len]);
            pos += nalu_len;
        }
    }

    fn decode_fu_a(&mut self, payload: &[u8]) {
        if payload.len() < 2 {
            return;
        }
        let fu_indicator = payload[0];
        let fu_header = payload[1];
        let start_bit = (fu_header & 0x80) != 0;
        let end_bit = (fu_header & 0x40) != 0;
        let orig_nal_type = fu_header & 0x1f;
        let frag_data = &payload[2..];

        if start_bit {
            self.fu_buf.clear();
            self.fu_buf.push((fu_indicator & 0xe0) | orig_nal_type);
            self.fu_buf.extend_from_slice(frag_data);
            if end_bit {
                self.in_fu = false;
                let complete = std::mem::take(&mut self.fu_buf);
                self.push_complete_nalu(&complete);
            } else {
                self.in_fu = true;
            }
        } else if self.in_fu {
            self.fu_buf.extend_from_slice(frag_data);
            if end_bit {
                self.in_fu = false;
                let complete = std::mem::take(&mut self.fu_buf);
                self.push_complete_nalu(&complete);
            }
        }
    }

    fn push_complete_nalu(&mut self, nalu: &[u8]) {
        if nalu.is_empty() {
            return;
        }
        let nal_type = nalu[0] & 0x1f;
        match nal_type {
            7 => {
                self.last_sps = Some(nalu.to_vec());
                self.au_has_sps = true;
            }
            8 => {
                self.last_pps = Some(nalu.to_vec());
                self.au_has_pps = true;
            }
            5 => {
                if !self.au_has_sps
                    && let Some(sps) = &self.last_sps
                {
                    self.au_buf.extend_from_slice(&ANNEX_B_START_CODE);
                    self.au_buf.extend_from_slice(sps);
                    self.au_has_sps = true;
                }
                if !self.au_has_pps
                    && let Some(pps) = &self.last_pps
                {
                    self.au_buf.extend_from_slice(&ANNEX_B_START_CODE);
                    self.au_buf.extend_from_slice(pps);
                    self.au_has_pps = true;
                }
            }
            _ => {}
        }
        self.au_buf.extend_from_slice(&ANNEX_B_START_CODE);
        self.au_buf.extend_from_slice(nalu);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rtp_encode_parse_with_extension_csrc_and_padding() {
        let pkt = RtpPacket {
            version: 2,
            padding: true,
            extension: true,
            marker: true,
            payload_type: 96,
            sequence_number: 12345,
            timestamp: 90000,
            ssrc: 0xdead_beef,
            csrc: vec![0x1111_2222, 0x3333_4444],
            extension_profile: 0xbede,
            extension_data: vec![0x10, 0xaa, 0xbb, 0xcc],
            payload: b"video-slice".to_vec(),
        };

        let wire = pkt.encode();
        assert_eq!(wire.len() % 4, 0);
        let parsed = RtpPacket::parse(&wire).unwrap();
        assert_eq!(parsed, pkt);

        assert!(RtpPacket::parse(&[0x80; 11]).is_err());
        assert!(RtpPacket::parse(&[0x40; 12]).is_err());
    }

    #[test]
    fn rtcp_sr_rr_pli_exact_wire_bytes() {
        let rr = build_rtcp_rr(0x1111_2222, 0x3333_4444, 0x0001_0005, 42, 0x5566_7788, 120);
        assert_eq!(rr.len(), 32);
        assert_eq!(rr[0], 0x81);
        assert_eq!(rr[1], 201);
        assert_eq!(u16::from_be_bytes([rr[2], rr[3]]), 7);
        assert_eq!(u32::from_be_bytes(rr[4..8].try_into().unwrap()), 0x1111_2222);
        assert_eq!(u32::from_be_bytes(rr[8..12].try_into().unwrap()), 0x3333_4444);
        assert_eq!(u32::from_be_bytes(rr[16..20].try_into().unwrap()), 0x0001_0005);
        assert_eq!(u32::from_be_bytes(rr[20..24].try_into().unwrap()), 42);
        assert_eq!(u32::from_be_bytes(rr[24..28].try_into().unwrap()), 0x5566_7788);
        assert_eq!(u32::from_be_bytes(rr[28..32].try_into().unwrap()), 120);

        let sr = build_rtcp_sr(0x1111_2222, 0xaaaa_bbbb, 0xcccc_dddd, 48000, 10, 1600);
        assert_eq!(sr.len(), 28);
        assert_eq!(sr[0], 0x80);
        assert_eq!(sr[1], 200);
        assert_eq!(u16::from_be_bytes([sr[2], sr[3]]), 6);
        assert_eq!(u32::from_be_bytes(sr[8..12].try_into().unwrap()), 0xaaaa_bbbb);
        assert_eq!(u32::from_be_bytes(sr[12..16].try_into().unwrap()), 0xcccc_dddd);
        assert_eq!(u32::from_be_bytes(sr[16..20].try_into().unwrap()), 48000);
        assert_eq!(u32::from_be_bytes(sr[20..24].try_into().unwrap()), 10);
        assert_eq!(u32::from_be_bytes(sr[24..28].try_into().unwrap()), 1600);

        let pli = build_rtcp_pli(0x1111_2222, 0x3333_4444);
        assert_eq!(pli.len(), 12);
        assert_eq!(pli[0], 0x81);
        assert_eq!(pli[1], 206);
        assert_eq!(u16::from_be_bytes([pli[2], pli[3]]), 2);
        assert_eq!(u32::from_be_bytes(pli[4..8].try_into().unwrap()), 0x1111_2222);
        assert_eq!(u32::from_be_bytes(pli[8..12].try_into().unwrap()), 0x3333_4444);
    }

    #[test]
    fn g711_ulaw_and_alaw_accuracy() {
        assert_eq!(ulaw_encode(0), 0xff);
        assert_eq!(ulaw_decode(0xff), 0);
        assert_eq!(ulaw_decode(0x7f), 0);
        assert_eq!(alaw_encode(0), 0xd5);
        assert_eq!(alaw_decode(0xd5), 8);
        assert_eq!(alaw_decode(0x55), -8);

        for pcm in [-32768i16, -20000, -4000, -512, -64, 0, 64, 512, 4000, 20000, 32767] {
            let u_dec = ulaw_decode(ulaw_encode(pcm));
            let a_dec = alaw_decode(alaw_encode(pcm));
            let tol = (i32::from(pcm).abs() / 32).max(32);
            assert!(
                (i32::from(u_dec) - i32::from(pcm)).abs() <= tol,
                "ulaw mismatch for {pcm}: got {u_dec}"
            );
            assert!(
                (i32::from(a_dec) - i32::from(pcm)).abs() <= tol,
                "alaw mismatch for {pcm}: got {a_dec}"
            );
        }

        // Exact bijective roundtrip on all 256 quantized codes (except -0/+0 equivalence).
        for code in 0u8..=255 {
            if code != 0x7f {
                assert_eq!(ulaw_encode(ulaw_decode(code)), code, "ulaw code {code}");
            }
            assert_eq!(alaw_encode(alaw_decode(code)), code, "alaw code {code}");
        }
    }

    #[test]
    fn h264_packetize_single_stap_a_fu_a_and_lost_packet_recovery() {
        let sps = [0x67, 0x42, 0xe0, 0x1e];
        let pps = [0x68, 0xce, 0x38, 0x80];
        let mut idr = vec![0x65];
        idr.extend(0u8..30);

        let mut annex_b = Vec::new();
        annex_b.extend_from_slice(&ANNEX_B_START_CODE);
        annex_b.extend_from_slice(&sps);
        annex_b.extend_from_slice(&[0x00, 0x00, 0x01]);
        annex_b.extend_from_slice(&pps);
        annex_b.extend_from_slice(&ANNEX_B_START_CODE);
        annex_b.extend_from_slice(&idr);

        let nalus = split_annex_b_nalus(&annex_b);
        assert_eq!(nalus, vec![&sps[..], &pps[..], &idr[..]]);

        let pkts = packetize_h264_annex_b(&annex_b, 12);
        assert!(pkts.len() >= 5);
        assert!(!pkts[0].0);
        assert!(!pkts[1].0);
        assert!(pkts.last().unwrap().0);
        for (_, payload) in &pkts {
            assert!(payload.len() <= 12);
        }

        let mut depkt = H264Depacketizer::new();
        let mut seq = 10u16;
        let mut assembled = None;
        for (marker, payload) in &pkts {
            assembled = depkt.push_packet(seq, *marker, payload);
            seq = seq.wrapping_add(1);
        }
        let expected_idr_au = [
            &ANNEX_B_START_CODE[..],
            &sps[..],
            &ANNEX_B_START_CODE[..],
            &pps[..],
            &ANNEX_B_START_CODE[..],
            &idr[..],
        ]
        .concat();
        assert_eq!(assembled.unwrap(), expected_idr_au);

        // STAP-A (SPS + PPS) followed by IDR without repeating SPS/PPS uses cache on later IDR.
        let mut stap_a = vec![0x78]; // type 24
        stap_a.extend_from_slice(&(sps.len() as u16).to_be_bytes());
        stap_a.extend_from_slice(&sps);
        stap_a.extend_from_slice(&(pps.len() as u16).to_be_bytes());
        stap_a.extend_from_slice(&pps);

        let mut depkt2 = H264Depacketizer::new();
        assert!(depkt2.push_packet(1, true, &stap_a).is_some());
        let cached_idr_au = depkt2.push_packet(2, true, &idr).unwrap();
        assert_eq!(cached_idr_au, expected_idr_au);

        // Lost FU-A middle fragment drops incomplete NALU cleanly and recovers on next frame.
        let fu_pkts = packetize_h264_annex_b(
            &[&ANNEX_B_START_CODE[..], &idr[..]].concat(),
            12,
        );
        assert!(fu_pkts.len() >= 3);
        assert!(depkt2.push_packet(3, fu_pkts[0].0, &fu_pkts[0].1).is_none());
        // Drop packet seq=4 (fu_pkts[1]), feed final FU-A packet at seq=5:
        let last_fu = fu_pkts.last().unwrap();
        assert!(depkt2.push_packet(5, last_fu.0, &last_fu.1).is_none());

        // Subsequent single P-frame recovers cleanly without leftover corrupted FU bytes.
        let p_slice = vec![0x41, 0x9a, 0x01, 0x02];
        let recovered = depkt2.push_packet(6, true, &p_slice).unwrap();
        assert_eq!(recovered, [&ANNEX_B_START_CODE[..], &p_slice[..]].concat());
    }
}
