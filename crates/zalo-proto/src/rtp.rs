use std::collections::{BTreeMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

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

/// Unwraps an RFC 2198 RED payload, returning `(primary_pt, primary_payload)`.
///
/// Returns `None` if the headers are truncated or declared redundant lengths exceed `payload`.
pub fn unwrap_rtp_red(payload: &[u8]) -> Option<(u8, &[u8])> {
    if payload.is_empty() {
        return None;
    }
    let mut pos = 0usize;
    let mut redundant_bytes = 0usize;
    while (payload[pos] & 0x80) != 0 {
        if pos + 4 > payload.len() {
            return None;
        }
        let block_len =
            (usize::from(payload[pos + 2] & 0x03) << 8) | usize::from(payload[pos + 3]);
        redundant_bytes = redundant_bytes.checked_add(block_len)?;
        pos += 4;
        if pos >= payload.len() {
            return None;
        }
    }
    let primary_pt = payload[pos] & 0x7f;
    pos += 1;
    let data_start = pos.checked_add(redundant_bytes)?;
    if data_start > payload.len() {
        return None;
    }
    Some((primary_pt, &payload[data_start..]))
}

/// Builds a 32-byte RFC 3550 RTCP Receiver Report (`PT = 201`, `RC = 1`) including loss metrics.
#[allow(clippy::too_many_arguments)]
pub fn build_rtcp_rr_full(
    sender_ssrc: u32,
    media_ssrc: u32,
    fraction_lost: u8,
    cumulative_lost: i32,
    highest_seq_ext: u32,
    jitter: u32,
    lsr: u32,
    dlsr: u32,
) -> Vec<u8> {
    let clamped_lost = cumulative_lost.clamp(-8_388_608, 8_388_607) as u32;
    let lost_be = clamped_lost.to_be_bytes();
    let mut out = Vec::with_capacity(32);
    out.push(0x81);
    out.push(201);
    out.extend_from_slice(&7u16.to_be_bytes());
    out.extend_from_slice(&sender_ssrc.to_be_bytes());
    out.extend_from_slice(&media_ssrc.to_be_bytes());
    out.push(fraction_lost);
    out.extend_from_slice(&lost_be[1..4]);
    out.extend_from_slice(&highest_seq_ext.to_be_bytes());
    out.extend_from_slice(&jitter.to_be_bytes());
    out.extend_from_slice(&lsr.to_be_bytes());
    out.extend_from_slice(&dlsr.to_be_bytes());
    out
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
    build_rtcp_rr_full(
        sender_ssrc,
        media_ssrc,
        0,
        0,
        highest_seq_ext,
        jitter,
        lsr,
        dlsr,
    )
}

/// Builds an RFC 3550 RTCP Source Description packet (`PT = 202`, `SC = 1`) carrying a CNAME item.
pub fn build_rtcp_sdes_cname(sender_ssrc: u32, cname: &str) -> Vec<u8> {
    let raw = cname.as_bytes();
    let cname_len = raw.len().min(255);
    let body_len = 4 + 1 + 1 + cname_len + 1;
    let total_len = 4 + body_len.div_ceil(4) * 4;
    let words = ((total_len / 4) - 1) as u16;

    let mut out = Vec::with_capacity(total_len);
    out.push(0x81);
    out.push(202);
    out.extend_from_slice(&words.to_be_bytes());
    out.extend_from_slice(&sender_ssrc.to_be_bytes());
    out.push(1);
    out.push(cname_len as u8);
    out.extend_from_slice(&raw[..cname_len]);
    out.push(0);
    out.resize(total_len, 0);
    out
}

/// Builds an RFC 4585 RTCP Generic NACK packet (`PT = 205`, `FMT = 1`), capping at 253 sequences.
pub fn build_rtcp_nack(sender_ssrc: u32, media_ssrc: u32, missing_seqs: &[u16]) -> Vec<u8> {
    const MAX_NACK_SEQS: usize = 253;
    if missing_seqs.is_empty() {
        return Vec::new();
    }

    let anchor = missing_seqs[0];
    let mut seqs = missing_seqs.to_vec();
    seqs.sort_unstable_by_key(|&s| (s.wrapping_sub(anchor) as i16, s));
    seqs.dedup();
    seqs.truncate(MAX_NACK_SEQS);

    let mut fci: Vec<(u16, u16)> = Vec::new();
    let mut iter = seqs.into_iter();
    if let Some(first) = iter.next() {
        let mut pid = first;
        let mut blp = 0u16;
        for seq in iter {
            let delta = seq.wrapping_sub(pid);
            if (1..=16).contains(&delta) {
                blp |= 1u16 << (delta - 1);
            } else {
                fci.push((pid, blp));
                pid = seq;
                blp = 0;
            }
        }
        fci.push((pid, blp));
    }

    let words = (2 + fci.len()) as u16;
    let mut out = Vec::with_capacity(12 + fci.len() * 4);
    out.push(0x81);
    out.push(205);
    out.extend_from_slice(&words.to_be_bytes());
    out.extend_from_slice(&sender_ssrc.to_be_bytes());
    out.extend_from_slice(&media_ssrc.to_be_bytes());
    for (pid, blp) in fci {
        out.extend_from_slice(&pid.to_be_bytes());
        out.extend_from_slice(&blp.to_be_bytes());
    }
    out
}

/// Builds a draft-alvestrand-rmcat-remb RTCP feedback packet (`PT = 206`, `FMT = 15`).
pub fn build_rtcp_remb(sender_ssrc: u32, bitrate_bps: u64, media_ssrcs: &[u32]) -> Vec<u8> {
    let num_ssrcs = media_ssrcs.len().min(255);
    let mut exp = 0u8;
    let mut mant = bitrate_bps;
    while mant > 0x3_ffff && exp < 63 {
        mant >>= 1;
        exp += 1;
    }
    let mant = mant.min(0x3_ffff);

    let words = (4 + num_ssrcs) as u16;
    let mut out = Vec::with_capacity(20 + num_ssrcs * 4);
    out.push(0x8f);
    out.push(206);
    out.extend_from_slice(&words.to_be_bytes());
    out.extend_from_slice(&sender_ssrc.to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(b"REMB");
    out.push(num_ssrcs as u8);
    out.push((exp << 2) | ((mant >> 16) as u8 & 0x03));
    out.push((mant >> 8) as u8);
    out.push(mant as u8);
    for &ssrc in &media_ssrcs[..num_ssrcs] {
        out.extend_from_slice(&ssrc.to_be_bytes());
    }
    out
}

/// Concatenates non-empty RTCP packets into a single compound RTCP datagram.
pub fn build_compound_rtcp(packets: &[&[u8]]) -> Vec<u8> {
    let total: usize = packets
        .iter()
        .filter(|p| !p.is_empty())
        .map(|p| p.len())
        .sum();
    let mut out = Vec::with_capacity(total);
    for pkt in packets {
        if !pkt.is_empty() {
            out.extend_from_slice(pkt);
        }
    }
    out
}

pub const RTP_EXT_ONE_BYTE_PROFILE: u16 = 0xbede;
pub const RTP_EXT_TWO_BYTE_PROFILE: u16 = 0x1000;
pub const RTP_EXT_ABS_SEND_TIME_ID: u8 = 3;
pub const RTP_EXT_VIDEO_ORIENTATION_ID: u8 = 5;

/// Computes the 24-bit `6.18` fixed-point absolute send time extension value (`ID = 3`).
pub fn compute_abs_send_time_24(elapsed_nanos: u128) -> u32 {
    (((elapsed_nanos << 18) / 1_000_000_000u128) as u32) & 0x00ff_ffff
}

/// Encodes RFC 5285 one-byte RTP header extensions for `abs-send-time` (`ID = 3`)
/// and optional CVO rotation (`ID = 5`), zero-padded to a 4-byte boundary.
pub fn encode_one_byte_video_extensions(abs_send_time_24: u32, cvo_byte: Option<u8>) -> Vec<u8> {
    let mut out = Vec::with_capacity(8);
    let ast = abs_send_time_24 & 0x00ff_ffff;
    out.push((RTP_EXT_ABS_SEND_TIME_ID << 4) | 2);
    out.push(((ast >> 16) & 0xff) as u8);
    out.push(((ast >> 8) & 0xff) as u8);
    out.push((ast & 0xff) as u8);
    if let Some(cvo) = cvo_byte {
        out.push(RTP_EXT_VIDEO_ORIENTATION_ID << 4);
        out.push(cvo);
    }
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
    out
}

/// Parses CVO rotation (`urn:3gpp:video-orientation`, `ID = 5`) from RFC 5285 one-byte or two-byte RTP extensions.
pub fn parse_rtp_video_rotation_deg(extension_profile: u16, extension_data: &[u8]) -> Option<u16> {
    let mut pos = 0usize;
    match extension_profile {
        RTP_EXT_ONE_BYTE_PROFILE => {
            while pos < extension_data.len() {
                let hdr = extension_data[pos];
                if hdr == 0 {
                    pos += 1;
                    continue;
                }
                let id = hdr >> 4;
                if id == 15 {
                    break;
                }
                let len = usize::from(hdr & 0x0f) + 1;
                pos += 1;
                if pos + len > extension_data.len() {
                    break;
                }
                if id == RTP_EXT_VIDEO_ORIENTATION_ID && len >= 1 {
                    return Some(match extension_data[pos] & 0x03 {
                        1 => 90,
                        2 => 180,
                        3 => 270,
                        _ => 0,
                    });
                }
                pos += len;
            }
        }
        RTP_EXT_TWO_BYTE_PROFILE => {
            while pos < extension_data.len() {
                let id = extension_data[pos];
                if id == 0 {
                    pos += 1;
                    continue;
                }
                if pos + 2 > extension_data.len() {
                    break;
                }
                let len = usize::from(extension_data[pos + 1]);
                pos += 2;
                if pos + len > extension_data.len() {
                    break;
                }
                if id == RTP_EXT_VIDEO_ORIENTATION_ID && len >= 1 {
                    return Some(match extension_data[pos] & 0x03 {
                        1 => 90,
                        2 => 180,
                        3 => 270,
                        _ => 0,
                    });
                }
                pos += len;
            }
        }
        _ => {}
    }
    None
}

/// Decoded feedback fields extracted from an incoming (possibly compound) RTCP packet.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedRtcpFeedback {
    pub sr_sender_ssrc: Option<u32>,
    pub sr_ntp_mid32: Option<u32>,
    pub sr_rtp_ts: Option<u32>,
    pub rr_fraction_lost: Option<u8>,
    pub nack_seqs: Vec<u16>,
    pub keyframe_requested: bool,
    pub remb_bitrate_bps: Option<u64>,
}

/// Parses feedback metrics and control signals from an incoming (possibly compound) RTCP packet.
pub fn parse_rtcp_feedback(rtcp: &[u8]) -> ParsedRtcpFeedback {
    parse_rtcp_feedback_for_ssrc(rtcp, None)
}

/// Parses feedback metrics and control signals, filtering RR/NACK/PLI/FIR/REMB to `target_ssrc` when provided.
pub fn parse_rtcp_feedback_for_ssrc(rtcp: &[u8], target_ssrc: Option<u32>) -> ParsedRtcpFeedback {
    let mut feedback = ParsedRtcpFeedback::default();
    let mut seen_nacks = HashSet::new();
    let mut offset = 0usize;

    while offset + 4 <= rtcp.len() {
        let first = rtcp[offset];
        let version = (first >> 6) & 0x03;
        if version != 2 {
            break;
        }
        let has_padding = (first & 0x20) != 0;
        let rc_or_fmt = first & 0x1f;
        let pt = rtcp[offset + 1];
        let words = u16::from_be_bytes([rtcp[offset + 2], rtcp[offset + 3]]) as usize;
        let Some(pkt_len) = words.checked_add(1).and_then(|w| w.checked_mul(4)) else {
            break;
        };
        let Some(end) = offset.checked_add(pkt_len) else {
            break;
        };
        if end > rtcp.len() {
            break;
        }
        let pkt = &rtcp[offset..end];
        offset = end;

        let content_end = if has_padding && pkt_len > 4 {
            let pad = usize::from(pkt[pkt_len - 1]);
            if pad > 0 && pad <= pkt_len - 4 {
                pkt_len - pad
            } else {
                pkt_len
            }
        } else {
            pkt_len
        };

        match pt {
            200 if content_end >= 28 => {
                feedback.sr_sender_ssrc =
                    Some(u32::from_be_bytes([pkt[4], pkt[5], pkt[6], pkt[7]]));
                let ntp_sec = u32::from_be_bytes([pkt[8], pkt[9], pkt[10], pkt[11]]);
                let ntp_frac = u32::from_be_bytes([pkt[12], pkt[13], pkt[14], pkt[15]]);
                feedback.sr_ntp_mid32 = Some(((ntp_sec & 0xffff) << 16) | (ntp_frac >> 16));
                feedback.sr_rtp_ts =
                    Some(u32::from_be_bytes([pkt[16], pkt[17], pkt[18], pkt[19]]));
            }
            201 if rc_or_fmt >= 1 && content_end >= 32 => {
                for blk in 0..usize::from(rc_or_fmt) {
                    let base = 8 + blk * 24;
                    if base + 24 > content_end {
                        break;
                    }
                    let source_ssrc =
                        u32::from_be_bytes([pkt[base], pkt[base + 1], pkt[base + 2], pkt[base + 3]]);
                    if target_ssrc.is_none_or(|s| source_ssrc == s) {
                        feedback.rr_fraction_lost = Some(pkt[base + 4]);
                        break;
                    }
                }
            }
            205 if rc_or_fmt == 1 && content_end >= 16 => {
                let media_ssrc = u32::from_be_bytes([pkt[8], pkt[9], pkt[10], pkt[11]]);
                if target_ssrc.is_some_and(|s| media_ssrc != s) {
                    continue;
                }
                let mut pos = 12usize;
                while pos + 4 <= content_end && feedback.nack_seqs.len() < 256 {
                    let pid = u16::from_be_bytes([pkt[pos], pkt[pos + 1]]);
                    let blp = u16::from_be_bytes([pkt[pos + 2], pkt[pos + 3]]);
                    pos += 4;
                    if seen_nacks.insert(pid) {
                        feedback.nack_seqs.push(pid);
                    }
                    for bit in 0u16..16 {
                        if feedback.nack_seqs.len() >= 256 {
                            break;
                        }
                        if (blp & (1u16 << bit)) != 0 {
                            let seq = pid.wrapping_add(bit + 1);
                            if seen_nacks.insert(seq) {
                                feedback.nack_seqs.push(seq);
                            }
                        }
                    }
                }
            }
            206 if rc_or_fmt == 1 && content_end >= 12 => {
                let media_ssrc = u32::from_be_bytes([pkt[8], pkt[9], pkt[10], pkt[11]]);
                if target_ssrc.is_none_or(|s| media_ssrc == s || media_ssrc == 0) {
                    feedback.keyframe_requested = true;
                }
            }
            206 if rc_or_fmt == 4 && content_end >= 12 => {
                if content_end >= 20 {
                    let mut pos = 12usize;
                    while pos + 8 <= content_end {
                        let fci_ssrc =
                            u32::from_be_bytes([pkt[pos], pkt[pos + 1], pkt[pos + 2], pkt[pos + 3]]);
                        if target_ssrc.is_none_or(|s| fci_ssrc == s || fci_ssrc == 0) {
                            feedback.keyframe_requested = true;
                            break;
                        }
                        pos += 8;
                    }
                } else {
                    let media_ssrc = u32::from_be_bytes([pkt[8], pkt[9], pkt[10], pkt[11]]);
                    if target_ssrc.is_none_or(|s| media_ssrc == s || media_ssrc == 0) {
                        feedback.keyframe_requested = true;
                    }
                }
            }
            206 if rc_or_fmt == 15 && content_end >= 20 && &pkt[12..16] == b"REMB" => {
                let num_ssrcs = usize::from(pkt[16]);
                let accept = if let Some(s) = target_ssrc
                    && num_ssrcs > 0
                    && 20 + num_ssrcs * 4 <= content_end
                {
                    (0..num_ssrcs).any(|idx| {
                        let b = 20 + idx * 4;
                        u32::from_be_bytes([pkt[b], pkt[b + 1], pkt[b + 2], pkt[b + 3]]) == s
                    })
                } else {
                    true
                };
                if accept {
                    let b17 = pkt[17];
                    let b18 = pkt[18];
                    let b19 = pkt[19];
                    let exp = (b17 >> 2) & 0x3f;
                    let mant =
                        (u64::from(b17 & 0x03) << 16) | (u64::from(b18) << 8) | u64::from(b19);
                    let mut bitrate = mant;
                    for _ in 0..exp {
                        bitrate = bitrate.saturating_mul(2);
                    }
                    feedback.remb_bitrate_bps = Some(bitrate);
                }
            }
            _ => {}
        }
    }

    feedback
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

/// Returns `true` if the H.264 Annex-B byte stream contains an IDR slice (`nal_unit_type == 5`).
pub fn h264_annex_b_has_idr(annex_b: &[u8]) -> bool {
    split_annex_b_nalus(annex_b)
        .iter()
        .any(|nalu| (nalu[0] & 0x1f) == 5)
}

/// Packetizes an H.264 Annex-B access unit into `(marker_bit, rtp_payload)` pairs per RFC 6184.
///
/// Strips AUD (`9`) and Filler (`12`) NALUs, aggregates consecutive small non-VCL parameter-set/SEI
/// NALUs (`6`, `7`, `8`) into `STAP-A` (`24`) when 2 or more fit within `max_rtp_payload`, emits
/// Single NALU packets when `nalu.len() <= max_rtp_payload`, and fragments larger NALUs with
/// `FU-A` (`28`). Sets `marker = true` only on the final emitted packet of the frame.
pub fn packetize_h264_annex_b(annex_b: &[u8], max_rtp_payload: usize) -> Vec<(bool, Vec<u8>)> {
    let mtu = max_rtp_payload.max(3);
    let nalus: Vec<&[u8]> = split_annex_b_nalus(annex_b)
        .into_iter()
        .filter(|nalu| !matches!(nalu[0] & 0x1f, 9 | 12))
        .collect();
    let has_vcl = nalus.iter().any(|nalu| matches!(nalu[0] & 0x1f, 1..=5));

    let mut out = Vec::new();
    let total_nalus = nalus.len();
    let mut idx = 0usize;

    while idx < total_nalus {
        let nalu = nalus[idx];
        let nal_type = nalu[0] & 0x1f;

        if matches!(nal_type, 6..=8) && nalu.len() <= u16::MAX as usize {
            let mut stap_len = 1 + 2 + nalu.len();
            let mut max_nri = nalu[0] & 0x60;
            let mut end = idx + 1;
            while end < total_nalus {
                let next = nalus[end];
                if !matches!(next[0] & 0x1f, 6..=8) || next.len() > u16::MAX as usize {
                    break;
                }
                let Some(next_len) = stap_len.checked_add(2 + next.len()) else {
                    break;
                };
                if next_len > mtu {
                    break;
                }
                stap_len = next_len;
                max_nri = max_nri.max(next[0] & 0x60);
                end += 1;
            }

            if end - idx >= 2 {
                let mut pkt = Vec::with_capacity(stap_len);
                pkt.push((max_nri & 0x60) | 24);
                for item in &nalus[idx..end] {
                    pkt.extend_from_slice(&(item.len() as u16).to_be_bytes());
                    pkt.extend_from_slice(item);
                }
                out.push((has_vcl && end == total_nalus, pkt));
                idx = end;
                continue;
            }
        }

        let is_last_nalu = idx + 1 == total_nalus;
        if nalu.len() <= mtu {
            out.push((has_vcl && is_last_nalu, nalu.to_vec()));
            idx += 1;
            continue;
        }

        let nri_and_f = nalu[0] & 0xe0;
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
            out.push((has_vcl && is_last_nalu && is_end, pkt));
        }

        idx += 1;
    }

    out
}

/// Stateful RFC 6184 H.264 depacketizer supporting Single NALU (`1..=23`), `STAP-A` (`24`),
/// and `FU-A` (`28`), with SPS/PPS caching, sequence-gap FU-A recovery, and optional strict
/// corruption/keyframe gating.
#[derive(Debug, Default)]
pub struct H264Depacketizer {
    au_buf: Vec<u8>,
    fu_buf: Vec<u8>,
    in_fu: bool,
    last_seq: Option<u16>,
    cur_timestamp: Option<u32>,
    last_sps: Option<Vec<u8>>,
    last_pps: Option<Vec<u8>>,
    au_has_sps: bool,
    au_has_pps: bool,
    require_keyframe: bool,
    awaiting_keyframe: bool,
    au_corrupted: bool,
    au_has_idr: bool,
    au_has_vcl: bool,
}

impl H264Depacketizer {
    const MAX_AU_BYTES: usize = 2 * 1024 * 1024;

    /// Creates an empty [`H264Depacketizer`] without strict keyframe gating.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a strict [`H264Depacketizer`] that drops non-IDR frames until a clean IDR arrives
    /// initially and after any packet loss or truncation.
    pub fn new_strict() -> Self {
        Self {
            require_keyframe: true,
            awaiting_keyframe: true,
            ..Self::default()
        }
    }

    /// Arms the keyframe gate and clears any incomplete frame state until the next clean IDR.
    pub fn request_keyframe_gate(&mut self) {
        self.awaiting_keyframe = true;
        self.reset_incomplete();
        self.cur_timestamp = None;
        self.last_seq = None;
    }

    /// Returns `true` when the depacketizer is waiting for an IDR keyframe before emitting output.
    pub fn is_awaiting_keyframe(&self) -> bool {
        self.awaiting_keyframe
    }

    /// Feeds one RTP H.264 packet into the depacketizer and returns a complete Annex-B
    /// access unit when `marker == true` and valid NALUs were assembled.
    pub fn push_packet(&mut self, seq: u16, marker: bool, payload: &[u8]) -> Option<Vec<u8>> {
        self.push_packet_inner(seq, marker, payload)
    }

    /// Feeds an [`RtpPacket`] into the depacketizer, flushing complete access units across RTP
    /// timestamp transitions as well as on `marker == true`, returning the first completed AU.
    pub fn push_rtp(&mut self, pkt: &RtpPacket) -> Option<Vec<u8>> {
        self.push_rtp_all(pkt).into_iter().next()
    }

    /// Feeds an [`RtpPacket`] into the depacketizer and returns all completed Annex-B access units
    /// in order (a flushed previous AU on timestamp transition followed by the current AU).
    pub fn push_rtp_all(&mut self, pkt: &RtpPacket) -> Vec<Vec<u8>> {
        if pkt.payload.is_empty() {
            self.handle_seq(pkt.sequence_number);
            return Vec::new();
        }

        let mut emitted = Vec::new();
        if let Some(prev_ts) = self.cur_timestamp
            && pkt.timestamp != prev_ts
        {
            let seq_gap = self
                .last_seq
                .is_some_and(|prev| pkt.sequence_number != prev.wrapping_add(1));
            if seq_gap {
                self.reset_incomplete();
                if self.require_keyframe {
                    self.awaiting_keyframe = true;
                }
                self.last_seq = None;
            } else if let Some(prev_au) = self.finish_au() {
                emitted.push(prev_au);
            }
        }
        self.cur_timestamp = Some(pkt.timestamp);

        if let Some(cur_au) =
            self.push_packet_inner(pkt.sequence_number, pkt.marker, &pkt.payload)
        {
            emitted.push(cur_au);
        }
        emitted
    }

    fn push_packet_inner(&mut self, seq: u16, marker: bool, payload: &[u8]) -> Option<Vec<u8>> {
        self.handle_seq(seq);
        if payload.is_empty() {
            return None;
        }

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
            _ => {
                if self.require_keyframe {
                    self.mark_corrupted();
                }
            }
        }

        if !marker {
            return None;
        }

        self.finish_au()
    }

    fn handle_seq(&mut self, seq: u16) {
        if let Some(prev) = self.last_seq
            && seq != prev.wrapping_add(1)
        {
            self.reset_incomplete();
            self.au_corrupted = true;
            if self.require_keyframe {
                self.awaiting_keyframe = true;
            }
        }
        self.last_seq = Some(seq);
    }

    fn finish_au(&mut self) -> Option<Vec<u8>> {
        let corrupted = self.au_corrupted || self.in_fu;
        let has_idr = self.au_has_idr;
        let has_vcl = self.au_has_vcl;
        let has_sps_pps = self.au_has_sps && self.au_has_pps;
        self.drop_fu();
        self.au_has_sps = false;
        self.au_has_pps = false;
        self.au_corrupted = false;
        self.au_has_idr = false;
        self.au_has_vcl = false;

        if corrupted {
            self.au_buf.clear();
            if self.require_keyframe {
                self.awaiting_keyframe = true;
            }
            return None;
        }

        if self.au_buf.is_empty() {
            return None;
        }

        if self.require_keyframe {
            if !has_vcl {
                self.au_buf.clear();
                return None;
            }
            if self.awaiting_keyframe {
                if !has_idr || !has_sps_pps {
                    self.au_buf.clear();
                    return None;
                }
                self.awaiting_keyframe = false;
            }
        }

        Some(std::mem::take(&mut self.au_buf))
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
        self.au_corrupted = false;
        self.au_has_idr = false;
        self.au_has_vcl = false;
    }

    fn mark_corrupted(&mut self) {
        self.drop_fu();
        self.au_buf.clear();
        self.au_corrupted = true;
        if self.require_keyframe {
            self.awaiting_keyframe = true;
        }
    }

    fn decode_stap_a(&mut self, payload: &[u8]) {
        let mut pos = 1usize;
        while pos + 2 <= payload.len() {
            let nalu_len = u16::from_be_bytes([payload[pos], payload[pos + 1]]) as usize;
            pos += 2;
            if nalu_len == 0 {
                break;
            }
            if pos + nalu_len > payload.len() {
                if self.require_keyframe {
                    self.mark_corrupted();
                }
                break;
            }
            self.push_complete_nalu(&payload[pos..pos + nalu_len]);
            pos += nalu_len;
        }
    }

    fn decode_fu_a(&mut self, payload: &[u8]) {
        if payload.len() < 2 {
            if self.require_keyframe {
                self.mark_corrupted();
            }
            return;
        }
        let fu_indicator = payload[0];
        let fu_header = payload[1];
        let start_bit = (fu_header & 0x80) != 0;
        let end_bit = (fu_header & 0x40) != 0;
        let orig_nal_type = fu_header & 0x1f;
        let frag_data = &payload[2..];

        if start_bit {
            if frag_data.len().saturating_add(1) > Self::MAX_AU_BYTES {
                self.mark_corrupted();
                return;
            }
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
            if self.fu_buf.len().saturating_add(frag_data.len()) > Self::MAX_AU_BYTES {
                self.mark_corrupted();
                return;
            }
            self.fu_buf.extend_from_slice(frag_data);
            if end_bit {
                self.in_fu = false;
                let complete = std::mem::take(&mut self.fu_buf);
                self.push_complete_nalu(&complete);
            }
        } else if self.require_keyframe {
            self.mark_corrupted();
        }
    }

    fn push_complete_nalu(&mut self, nalu: &[u8]) {
        if nalu.is_empty() || nalu.len() > Self::MAX_AU_BYTES {
            if nalu.len() > Self::MAX_AU_BYTES {
                self.mark_corrupted();
            }
            return;
        }
        let nal_type = nalu[0] & 0x1f;
        match nal_type {
            7 => self.last_sps = Some(nalu.to_vec()),
            8 => self.last_pps = Some(nalu.to_vec()),
            _ => {}
        }
        if self.au_corrupted {
            return;
        }

        let mut needed = ANNEX_B_START_CODE.len() + nalu.len();
        if nal_type == 5 {
            if !self.au_has_sps
                && let Some(sps) = &self.last_sps
            {
                needed = needed.saturating_add(ANNEX_B_START_CODE.len() + sps.len());
            }
            if !self.au_has_pps
                && let Some(pps) = &self.last_pps
            {
                needed = needed.saturating_add(ANNEX_B_START_CODE.len() + pps.len());
            }
        }
        if self.au_buf.len().saturating_add(needed) > Self::MAX_AU_BYTES {
            self.mark_corrupted();
            return;
        }

        match nal_type {
            7 => self.au_has_sps = true,
            8 => self.au_has_pps = true,
            5 => {
                self.au_has_idr = true;
                self.au_has_vcl = true;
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
            1..=4 => self.au_has_vcl = true,
            _ => {}
        }
        self.au_buf.extend_from_slice(&ANNEX_B_START_CODE);
        self.au_buf.extend_from_slice(nalu);
    }
}

/// Summary RTCP Receiver Report and bandwidth-estimation metrics from [`VideoReorderBuffer`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VideoReorderStats {
    pub fraction_lost: u8,
    pub cumulative_lost: i32,
    pub highest_seq_ext: u32,
    pub jitter: u32,
    pub remb_bps: u64,
}

/// Output of [`VideoReorderBuffer::push`] or [`VideoReorderBuffer::poll`].
#[derive(Debug, Clone, Default)]
pub struct VideoReorderPoll {
    pub ready_packets: Vec<RtpPacket>,
    pub nack_seqs: Vec<u16>,
    pub unrecoverable_gap: bool,
}

#[derive(Debug, Clone, Copy)]
struct NackEntry {
    first_missing_at: Instant,
    last_nack_at: Option<Instant>,
    retries: u8,
}

/// Reordering, NACK-scheduling, and RTCP-RR/REMB estimator for incoming H.264 RTP packets.
#[derive(Debug)]
pub struct VideoReorderBuffer {
    initialized: bool,
    base_seq_ext: u32,
    highest_seq_ext: u32,
    next_emit_seq: u32,
    total_received: u64,
    prev_expected: u64,
    prev_received: u64,
    buf: BTreeMap<u32, RtpPacket>,
    nack_entries: BTreeMap<u32, NackEntry>,
    last_arrival: Option<(Instant, u32)>,
    jitter: f64,
    rx_bytes_window: VecDeque<(Instant, usize)>,
    rx_window_bytes: u64,
    remb_bps: u64,
    skip_timeout: Duration,
}

impl Default for VideoReorderBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl VideoReorderBuffer {
    const MAX_GAP_NACK: u32 = 120;
    const MAX_BUFFERED_PACKETS: usize = 180;
    const NACK_INITIAL_DELAY: Duration = Duration::from_millis(20);
    const NACK_RETRY_INTERVAL: Duration = Duration::from_millis(45);
    const NACK_MAX_RETRIES: u8 = 3;
    const SKIP_TIMEOUT: Duration = Duration::from_millis(140);
    const REMB_MIN_BPS: u64 = 200_000;
    const REMB_INIT_BPS: u64 = 800_000;
    const REMB_MAX_BPS: u64 = 1_600_000;
    const THROUGHPUT_WINDOW: Duration = Duration::from_millis(1500);

    /// Creates an empty [`VideoReorderBuffer`] initialized with default REMB target bandwidth.
    pub fn new() -> Self {
        Self::with_skip_timeout(Self::SKIP_TIMEOUT)
    }

    /// Creates a [`VideoReorderBuffer`] with a custom missing-packet skip timeout.
    pub fn with_skip_timeout(skip_timeout: Duration) -> Self {
        Self {
            initialized: false,
            base_seq_ext: 0,
            highest_seq_ext: 0,
            next_emit_seq: 0,
            total_received: 0,
            prev_expected: 0,
            prev_received: 0,
            buf: BTreeMap::new(),
            nack_entries: BTreeMap::new(),
            last_arrival: None,
            jitter: 0.0,
            rx_bytes_window: VecDeque::new(),
            rx_window_bytes: 0,
            remb_bps: Self::REMB_INIT_BPS,
            skip_timeout,
        }
    }

    /// Inserts an incoming RTP packet, returning in-order packets ready for depacketization.
    pub fn push(&mut self, pkt: RtpPacket, now: Instant) -> VideoReorderPoll {
        let mut out = VideoReorderPoll::default();
        if !self.initialized {
            let seq_ext = u32::from(pkt.sequence_number);
            self.initialized = true;
            self.base_seq_ext = seq_ext;
            self.highest_seq_ext = seq_ext;
            self.next_emit_seq = seq_ext.wrapping_add(1);
            self.total_received = 1;
            self.update_jitter(pkt.timestamp, now);
            self.record_rx_bytes(now, 12 + pkt.payload.len());
            out.ready_packets.push(pkt);
            return out;
        }

        let Some(seq_ext) = self.unwrap_seq(pkt.sequence_number) else {
            return out;
        };
        if seq_ext < self.next_emit_seq || self.buf.contains_key(&seq_ext) {
            return out;
        }

        self.total_received += 1;
        self.update_jitter(pkt.timestamp, now);
        self.record_rx_bytes(now, 12 + pkt.payload.len());
        if seq_ext > self.highest_seq_ext {
            self.highest_seq_ext = seq_ext;
        }

        if seq_ext - self.next_emit_seq > Self::MAX_GAP_NACK {
            self.nack_entries.clear();
            self.buf.retain(|&k, _| k > seq_ext);
            self.next_emit_seq = seq_ext.wrapping_add(1);
            out.ready_packets.push(pkt);
            self.drain_contiguous(&mut out.ready_packets);
            out.unrecoverable_gap = true;
            return out;
        }

        self.nack_entries.remove(&seq_ext);
        for missing in self.next_emit_seq..seq_ext {
            if !self.buf.contains_key(&missing) {
                self.nack_entries.entry(missing).or_insert(NackEntry {
                    first_missing_at: now,
                    last_nack_at: None,
                    retries: 0,
                });
            }
        }

        self.buf.insert(seq_ext, pkt);
        self.drain_contiguous(&mut out.ready_packets);
        if self.buf.len() > Self::MAX_BUFFERED_PACKETS {
            self.skip_to_next_buffered(&mut out.ready_packets);
            out.unrecoverable_gap = true;
        }
        out
    }

    /// Advances NACK retransmission timers and skips sequences missing past the recovery timeout.
    pub fn poll(&mut self, now: Instant) -> VideoReorderPoll {
        let mut out = VideoReorderPoll::default();
        if !self.initialized {
            return out;
        }

        while let Some(entry) = self.nack_entries.get(&self.next_emit_seq) {
            if self.buf.is_empty() {
                break;
            }
            let timed_out = now.duration_since(entry.first_missing_at) >= self.skip_timeout;
            let overflowed = self.buf.len() > Self::MAX_BUFFERED_PACKETS;
            if timed_out || overflowed {
                self.skip_to_next_buffered(&mut out.ready_packets);
                out.unrecoverable_gap = true;
            } else {
                break;
            }
        }

        if self.buf.len() > Self::MAX_BUFFERED_PACKETS {
            self.skip_to_next_buffered(&mut out.ready_packets);
            out.unrecoverable_gap = true;
        }

        self.nack_entries
            .retain(|&seq, _| seq >= self.next_emit_seq && !self.buf.contains_key(&seq));

        for (&seq_ext, entry) in &mut self.nack_entries {
            let should_send = if entry.retries == 0 {
                now.duration_since(entry.first_missing_at) >= Self::NACK_INITIAL_DELAY
            } else {
                entry.retries < Self::NACK_MAX_RETRIES
                    && entry
                        .last_nack_at
                        .is_some_and(|t| now.duration_since(t) >= Self::NACK_RETRY_INTERVAL)
            };
            if should_send {
                out.nack_seqs.push(seq_ext as u16);
                entry.retries += 1;
                entry.last_nack_at = Some(now);
            }
        }

        out
    }

    /// Computes RFC 3550 Receiver Report metrics and updates the REMB bitrate estimate.
    pub fn take_rr_stats(&mut self, now: Instant) -> VideoReorderStats {
        if !self.initialized {
            return VideoReorderStats {
                remb_bps: self.remb_bps,
                ..Default::default()
            };
        }

        let expected = u64::from(self.highest_seq_ext - self.base_seq_ext) + 1;
        let expected_interval = expected.saturating_sub(self.prev_expected);
        let received_interval = self.total_received.saturating_sub(self.prev_received);
        let lost_interval = expected_interval as i64 - received_interval as i64;
        let fraction_lost = if expected_interval == 0 || lost_interval <= 0 {
            0
        } else {
            ((lost_interval as u64 * 256) / expected_interval).min(255) as u8
        };
        let cumulative_lost =
            (expected as i64 - self.total_received as i64).clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
        self.prev_expected = expected;
        self.prev_received = self.total_received;

        self.prune_rx_window(now);
        let window_secs = if let Some(&(oldest, _)) = self.rx_bytes_window.front() {
            now.duration_since(oldest).as_secs_f64().max(0.25)
        } else {
            Self::THROUGHPUT_WINDOW.as_secs_f64()
        };
        let rx_bps = ((self.rx_window_bytes as f64 * 8.0) / window_secs) as u64;

        if expected_interval > 0 {
            if fraction_lost <= 5 {
                let max_step =
                    ((self.remb_bps * 112) / 100).min(self.remb_bps.saturating_add(100_000));
                let ramped = ((self.remb_bps * 108) / 100).max(rx_bps.saturating_mul(115) / 100);
                self.remb_bps = ramped.min(max_step).clamp(Self::REMB_MIN_BPS, Self::REMB_MAX_BPS);
            } else if fraction_lost <= 15 {
                if fraction_lost >= 12 {
                    self.remb_bps = (self.remb_bps * 96 / 100).max(Self::REMB_MIN_BPS);
                }
            } else if fraction_lost <= 25 {
                self.remb_bps = (self.remb_bps * 92 / 100).max(Self::REMB_MIN_BPS);
            } else {
                self.remb_bps = (self.remb_bps * 85 / 100).max(Self::REMB_MIN_BPS);
            }
        }

        VideoReorderStats {
            fraction_lost,
            cumulative_lost,
            highest_seq_ext: self.highest_seq_ext,
            jitter: self.jitter.max(0.0) as u32,
            remb_bps: self.remb_bps,
        }
    }

    fn unwrap_seq(&self, seq: u16) -> Option<u32> {
        let highest_low = self.highest_seq_ext as u16;
        let delta = seq.wrapping_sub(highest_low) as i16;
        let ext = i64::from(self.highest_seq_ext) + i64::from(delta);
        if ext < 0 || ext > i64::from(u32::MAX) {
            None
        } else {
            Some(ext as u32)
        }
    }

    fn drain_contiguous(&mut self, ready: &mut Vec<RtpPacket>) {
        while let Some(pkt) = self.buf.remove(&self.next_emit_seq) {
            self.nack_entries.remove(&self.next_emit_seq);
            ready.push(pkt);
            self.next_emit_seq = self.next_emit_seq.wrapping_add(1);
        }
    }

    fn skip_to_next_buffered(&mut self, ready: &mut Vec<RtpPacket>) {
        if let Some((&lowest, _)) = self.buf.first_key_value() {
            self.next_emit_seq = lowest;
            self.nack_entries.retain(|&seq, _| seq >= lowest);
            self.drain_contiguous(ready);
        }
    }

    fn update_jitter(&mut self, pkt_ts: u32, now: Instant) {
        if let Some((prev_arrival, prev_ts)) = self.last_arrival {
            let arrival_delta_ticks = now.duration_since(prev_arrival).as_secs_f64() * 90_000.0;
            let rtp_delta_ticks = pkt_ts.wrapping_sub(prev_ts) as i32 as f64;
            let d = (arrival_delta_ticks - rtp_delta_ticks).abs();
            self.jitter += (d - self.jitter) / 16.0;
        }
        self.last_arrival = Some((now, pkt_ts));
    }

    fn prune_rx_window(&mut self, now: Instant) {
        while let Some(&(ts, bytes)) = self.rx_bytes_window.front() {
            if now.duration_since(ts) > Self::THROUGHPUT_WINDOW {
                self.rx_bytes_window.pop_front();
                self.rx_window_bytes = self.rx_window_bytes.saturating_sub(bytes as u64);
            } else {
                break;
            }
        }
    }

    fn record_rx_bytes(&mut self, now: Instant, bytes: usize) {
        self.prune_rx_window(now);
        self.rx_bytes_window.push_back((now, bytes));
        self.rx_window_bytes = self.rx_window_bytes.saturating_add(bytes as u64);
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

    fn make_rtp(seq: u16, ts: u32, marker: bool, payload: Vec<u8>) -> RtpPacket {
        RtpPacket {
            version: 2,
            padding: false,
            extension: false,
            marker,
            payload_type: 96,
            sequence_number: seq,
            timestamp: ts,
            ssrc: 0x0102_0304,
            csrc: Vec::new(),
            extension_profile: 0,
            extension_data: Vec::new(),
            payload,
        }
    }

    #[test]
    fn rtcp_rr_full_sdes_nack_remb_compound_roundtrip() {
        let rr_pos = build_rtcp_rr_full(0x1111_2222, 0x3333_4444, 13, 42, 0x0001_0005, 99, 7, 8);
        assert_eq!(rr_pos.len(), 32);
        assert_eq!(rr_pos[0], 0x81);
        assert_eq!(rr_pos[1], 201);
        assert_eq!(rr_pos[12], 13);
        assert_eq!(&rr_pos[13..16], &[0x00, 0x00, 0x2a]);

        let rr_neg = build_rtcp_rr_full(1, 2, 0, -1, 10, 0, 0, 0);
        assert_eq!(&rr_neg[13..16], &[0xff, 0xff, 0xff]);
        let rr_min = build_rtcp_rr_full(1, 2, 0, -9_000_000, 10, 0, 0, 0);
        assert_eq!(&rr_min[13..16], &[0x80, 0x00, 0x00]);
        let rr_max = build_rtcp_rr_full(1, 2, 0, 9_000_000, 10, 0, 0, 0);
        assert_eq!(&rr_max[13..16], &[0x7f, 0xff, 0xff]);

        let sdes = build_rtcp_sdes_cname(0x1111_2222, "ab");
        assert_eq!(sdes.len(), 16);
        assert_eq!(sdes[0], 0x81);
        assert_eq!(sdes[1], 202);
        assert_eq!(u16::from_be_bytes([sdes[2], sdes[3]]), 3);
        assert_eq!(u32::from_be_bytes(sdes[4..8].try_into().unwrap()), 0x1111_2222);
        assert_eq!(&sdes[8..16], &[1, 2, b'a', b'b', 0, 0, 0, 0]);

        let long_cname = "x".repeat(300);
        let sdes_long = build_rtcp_sdes_cname(1, &long_cname);
        assert_eq!(sdes_long.len() % 4, 0);
        assert_eq!(sdes_long[9], 255);

        assert!(build_rtcp_nack(1, 2, &[]).is_empty());

        let nack = build_rtcp_nack(0xaaaa_0001, 0xbbbb_0002, &[1, 65534, 0, 65535, 2, 0, 40]);
        assert_eq!(nack[0], 0x81);
        assert_eq!(nack[1], 205);
        assert_eq!(u16::from_be_bytes([nack[2], nack[3]]), 4);
        assert_eq!(u16::from_be_bytes([nack[12], nack[13]]), 65534);
        assert_eq!(u16::from_be_bytes([nack[14], nack[15]]), 0x000f);
        assert_eq!(u16::from_be_bytes([nack[16], nack[17]]), 40);
        assert_eq!(u16::from_be_bytes([nack[18], nack[19]]), 0x0000);

        let too_many: Vec<u16> = (0u16..300).collect();
        let nack_capped = build_rtcp_nack(1, 2, &too_many);
        let parsed_capped = parse_rtcp_feedback(&nack_capped);
        assert_eq!(parsed_capped.nack_seqs.len(), 253);

        let remb = build_rtcp_remb(0x1111_2222, 800_000, &[0x3333_4444, 0x5555_6666]);
        assert_eq!(remb.len(), 28);
        assert_eq!(remb[0], 0x8f);
        assert_eq!(remb[1], 206);
        assert_eq!(u16::from_be_bytes([remb[2], remb[3]]), 6);
        assert_eq!(&remb[12..16], b"REMB");
        assert_eq!(remb[16], 2);

        let sr = build_rtcp_sr(0x9999_8888, 0x1234_5678, 0xabcd_ef01, 90000, 50, 10000);
        let pli = build_rtcp_pli(0x1111_2222, 0x3333_4444);
        let compound = build_compound_rtcp(&[&sr, &[], &rr_pos, &sdes, &nack, &pli, &remb]);
        let parsed = parse_rtcp_feedback(&compound);
        assert_eq!(parsed.sr_sender_ssrc, Some(0x9999_8888));
        assert_eq!(parsed.sr_ntp_mid32, Some(0x5678_abcd));
        assert_eq!(parsed.rr_fraction_lost, Some(13));
        assert_eq!(parsed.nack_seqs, vec![65534, 65535, 0, 1, 2, 40]);
        assert!(parsed.keyframe_requested);
        assert_eq!(parsed.remb_bitrate_bps, Some(800_000));

        let remb_huge = build_rtcp_remb(1, u64::MAX, &[2]);
        assert!(parse_rtcp_feedback(&remb_huge).remb_bitrate_bps.is_some());

        let mut fir = vec![0x84, 206, 0x00, 0x02];
        fir.extend_from_slice(&1u32.to_be_bytes());
        fir.extend_from_slice(&2u32.to_be_bytes());
        assert!(parse_rtcp_feedback(&fir).keyframe_requested);
    }

    #[test]
    fn h264_packetize_stap_a_strips_aud_filler_and_detects_idr() {
        let aud = [0x09, 0xf0];
        let sei = [0x06, 0x05, 0x01, 0x80];
        let sps = [0x67, 0x42, 0xe0, 0x1e];
        let pps = [0x68, 0xce, 0x38, 0x80];
        let filler = [0x0c, 0xff, 0xff, 0xff];
        let idr = [0x65, 0x88, 0x84, 0x00, 0x11];

        let mut annex_b = Vec::new();
        for nalu in [
            &aud[..],
            &sei[..],
            &sps[..],
            &pps[..],
            &filler[..],
            &idr[..],
        ] {
            annex_b.extend_from_slice(&ANNEX_B_START_CODE);
            annex_b.extend_from_slice(nalu);
        }

        assert!(h264_annex_b_has_idr(&annex_b));
        assert!(!h264_annex_b_has_idr(
            &[&ANNEX_B_START_CODE[..], &sps[..], &ANNEX_B_START_CODE[..], &pps[..]].concat()
        ));

        let pkts = packetize_h264_annex_b(&annex_b, 1180);
        assert_eq!(pkts.len(), 2);
        assert!(!pkts[0].0);
        assert_eq!(pkts[0].1[0], 0x78); // max NRI 0x60 | STAP-A type 24
        assert!(pkts[1].0);
        assert_eq!(pkts[1].1, idr);

        let mut depkt = H264Depacketizer::new_strict();
        assert!(depkt.push_packet(10, pkts[0].0, &pkts[0].1).is_none());
        let out = depkt.push_packet(11, pkts[1].0, &pkts[1].1).unwrap();
        let expected = [
            &ANNEX_B_START_CODE[..],
            &sei[..],
            &ANNEX_B_START_CODE[..],
            &sps[..],
            &ANNEX_B_START_CODE[..],
            &pps[..],
            &ANNEX_B_START_CODE[..],
            &idr[..],
        ]
        .concat();
        assert_eq!(out, expected);
    }

    #[test]
    fn h264_depacketizer_strict_gates_corruption_probes_and_timestamps() {
        let sps = vec![0x67, 0x42, 0xe0, 0x1e];
        let pps = vec![0x68, 0xce, 0x38, 0x80];
        let idr = vec![0x65, 0x88, 0x84, 0x01];
        let p_frame = vec![0x41, 0x9a, 0x02, 0x03];

        let mut depkt = H264Depacketizer::new_strict();
        assert!(depkt.is_awaiting_keyframe());

        // P-frame and standalone SPS/PPS before first IDR are dropped (SPS/PPS stay cached).
        assert!(depkt.push_rtp(&make_rtp(1, 9000, true, p_frame.clone())).is_none());
        assert!(depkt.push_rtp(&make_rtp(2, 12000, true, sps.clone())).is_none());
        assert!(depkt.push_rtp(&make_rtp(3, 12000, true, pps.clone())).is_none());
        assert!(depkt.is_awaiting_keyframe());

        // Empty padding probe packet with marker=true must not flush an in-progress AU.
        assert!(depkt.push_rtp(&make_rtp(4, 15000, false, p_frame.clone())).is_none());
        assert!(depkt.push_rtp(&make_rtp(5, 0, true, Vec::new())).is_none());
        // Timestamp transition without seq gap drops non-IDR AU because still awaiting keyframe.
        assert!(depkt.push_rtp(&make_rtp(6, 18000, true, p_frame.clone())).is_none());
        assert!(depkt.is_awaiting_keyframe());

        // Next clean IDR arrives with cached SPS/PPS prepended and clears the keyframe gate.
        let got_idr = depkt.push_rtp(&make_rtp(7, 21000, true, idr.clone())).unwrap();
        let expected_idr = [
            &ANNEX_B_START_CODE[..],
            &sps[..],
            &ANNEX_B_START_CODE[..],
            &pps[..],
            &ANNEX_B_START_CODE[..],
            &idr[..],
        ]
        .concat();
        assert_eq!(got_idr, expected_idr);
        assert!(!depkt.is_awaiting_keyframe());

        // Empty padding probe with marker=true mid-frame does not split or corrupt an active AU.
        assert!(depkt.push_rtp(&make_rtp(8, 24000, false, p_frame.clone())).is_none());
        assert!(depkt.push_rtp(&make_rtp(9, 0, true, Vec::new())).is_none());
        let joined_p = depkt.push_rtp(&make_rtp(10, 24000, true, p_frame.clone())).unwrap();
        assert_eq!(
            joined_p,
            [
                &ANNEX_B_START_CODE[..],
                &p_frame[..],
                &ANNEX_B_START_CODE[..],
                &p_frame[..],
            ]
            .concat()
        );

        // Timestamp transition flushes an intact P-frame even if the sender omitted marker bit.
        let part_p = depkt.push_rtp(&make_rtp(11, 27000, false, p_frame.clone()));
        assert!(part_p.is_none());
        let flushed = depkt.push_rtp(&make_rtp(12, 30000, false, p_frame.clone())).unwrap();
        assert_eq!(flushed, [&ANNEX_B_START_CODE[..], &p_frame[..]].concat());

        // Truncated FU-A (marker=true before end bit) drops frame and re-arms keyframe gate.
        let fu_start = vec![0x7c, 0x81, 0xaa];
        let fu_mid = vec![0x7c, 0x01, 0xbb];
        assert!(depkt.push_rtp(&make_rtp(13, 30000, false, fu_start.clone())).is_none());
        assert!(depkt.push_rtp(&make_rtp(14, 30000, true, fu_mid)).is_none());
        assert!(depkt.is_awaiting_keyframe());
        assert!(depkt.push_rtp(&make_rtp(15, 33000, true, p_frame.clone())).is_none());
        assert!(depkt.push_rtp(&make_rtp(16, 36000, true, idr.clone())).is_some());
        assert!(!depkt.is_awaiting_keyframe());

        // Sequence gap truncates frame, re-arms keyframe gate, and drops P-frames until IDR.
        assert!(depkt.push_rtp(&make_rtp(18, 39000, true, p_frame.clone())).is_none());
        assert!(depkt.is_awaiting_keyframe());
        assert!(depkt.push_rtp(&make_rtp(19, 42000, true, p_frame.clone())).is_none());
        let recovered = depkt.push_rtp(&make_rtp(20, 45000, true, idr.clone())).unwrap();
        assert_eq!(recovered, expected_idr);
        assert!(!depkt.is_awaiting_keyframe());

        // Explicit keyframe gate arming drops incomplete FU-A and P-frame until next IDR.
        depkt.request_keyframe_gate();
        assert!(depkt.is_awaiting_keyframe());
        assert!(depkt.push_rtp(&make_rtp(21, 48000, false, fu_start)).is_none());
        assert!(depkt.push_rtp(&make_rtp(22, 48000, true, p_frame)).is_none());
        assert!(depkt.push_rtp(&make_rtp(23, 51000, true, idr)).is_some());
        assert!(!depkt.is_awaiting_keyframe());
    }

    #[test]
    fn h264_depacketizer_recovers_after_gate_and_timestamp_seq_gap() {
        let sps = [0x67, 0x42, 0xe0, 0x1e];
        let pps = [0x68, 0xce, 0x38, 0x80];
        let mut stap_a = vec![0x78];
        stap_a.extend_from_slice(&(sps.len() as u16).to_be_bytes());
        stap_a.extend_from_slice(&sps);
        stap_a.extend_from_slice(&(pps.len() as u16).to_be_bytes());
        stap_a.extend_from_slice(&pps);
        let fu_start = vec![0x7c, 0x85, 0x88, 0x84];
        let fu_end = vec![0x7c, 0x45, 0x01, 0x02];
        let expected_idr = [
            &ANNEX_B_START_CODE[..],
            &sps[..],
            &ANNEX_B_START_CODE[..],
            &pps[..],
            &ANNEX_B_START_CODE[..],
            &[0x65, 0x88, 0x84, 0x01, 0x02][..],
        ]
        .concat();
        let p_frame = vec![0x41, 0x9a, 0x02, 0x03];
        let orphan_fu_mid = vec![0x7c, 0x05, 0xaa, 0xbb];
        let orphan_fu_end = vec![0x7c, 0x45, 0xcc, 0xdd];

        let mut depkt = H264Depacketizer::new_strict();
        assert!(depkt.push_rtp(&make_rtp(1, 9000, false, stap_a.clone())).is_none());
        assert!(depkt.push_rtp(&make_rtp(2, 9000, false, fu_start.clone())).is_none());
        assert_eq!(
            depkt.push_rtp(&make_rtp(3, 9000, true, fu_end.clone())).unwrap(),
            expected_idr
        );
        assert!(!depkt.is_awaiting_keyframe());

        depkt.request_keyframe_gate();
        assert!(depkt.is_awaiting_keyframe());
        assert!(depkt.push_rtp(&make_rtp(10, 18000, false, stap_a.clone())).is_none());
        assert!(depkt.push_rtp(&make_rtp(11, 18000, false, fu_start.clone())).is_none());
        assert_eq!(
            depkt.push_rtp(&make_rtp(12, 18000, true, fu_end.clone())).unwrap(),
            expected_idr
        );
        assert!(!depkt.is_awaiting_keyframe());

        assert!(depkt.push_rtp(&make_rtp(13, 21000, false, p_frame.clone())).is_none());
        assert!(depkt.push_rtp(&make_rtp(20, 27000, false, stap_a.clone())).is_none());
        assert!(depkt.push_rtp(&make_rtp(21, 27000, false, fu_start.clone())).is_none());
        assert_eq!(
            depkt.push_rtp(&make_rtp(22, 27000, true, fu_end.clone())).unwrap(),
            expected_idr
        );
        assert!(!depkt.is_awaiting_keyframe());

        assert!(depkt.push_rtp_all(&make_rtp(30, 36000, false, orphan_fu_mid)).is_empty());
        assert!(depkt.is_awaiting_keyframe());
        assert!(depkt.push_rtp_all(&make_rtp(31, 36000, true, orphan_fu_end)).is_empty());
        assert!(depkt.is_awaiting_keyframe());

        assert!(depkt.push_rtp(&make_rtp(32, 39000, false, stap_a)).is_none());
        assert!(depkt.push_rtp(&make_rtp(33, 39000, false, fu_start)).is_none());
        assert_eq!(depkt.push_rtp(&make_rtp(34, 39000, true, fu_end)).unwrap(), expected_idr);
        assert!(!depkt.is_awaiting_keyframe());

        assert!(depkt.push_rtp_all(&make_rtp(40, 45000, true, p_frame)).is_empty());
        assert!(depkt.is_awaiting_keyframe());
    }

    #[test]
    fn h264_depacketizer_push_rtp_all_emits_unmarked_idr_and_marked_p_frame() {
        let sps = vec![0x67, 0x42, 0xe0, 0x1e];
        let pps = vec![0x68, 0xce, 0x38, 0x80];
        let idr = vec![0x65, 0x88, 0x84, 0x01];
        let p_frame = vec![0x41, 0x9a, 0x02, 0x03];

        let mut depkt = H264Depacketizer::new_strict();
        assert!(depkt.push_rtp_all(&make_rtp(1, 9000, false, sps.clone())).is_empty());
        assert!(depkt.push_rtp_all(&make_rtp(2, 9000, false, pps.clone())).is_empty());
        assert!(depkt.push_rtp_all(&make_rtp(3, 9000, false, idr.clone())).is_empty());

        let emitted = depkt.push_rtp_all(&make_rtp(4, 12000, true, p_frame.clone()));
        assert_eq!(emitted.len(), 2);
        assert_eq!(
            emitted[0],
            [
                &ANNEX_B_START_CODE[..],
                &sps[..],
                &ANNEX_B_START_CODE[..],
                &pps[..],
                &ANNEX_B_START_CODE[..],
                &idr[..],
            ]
            .concat()
        );
        assert_eq!(emitted[1], [&ANNEX_B_START_CODE[..], &p_frame[..]].concat());
        assert!(!depkt.is_awaiting_keyframe());
    }

    #[test]
    fn unwrap_rtp_red_handles_primary_redundant_and_malformed_inputs() {
        assert_eq!(unwrap_rtp_red(&[96, 0x65, 0x88]), Some((96, &[0x65, 0x88][..])));
        assert_eq!(unwrap_rtp_red(&[97]), Some((97, &[][..])));
        assert_eq!(
            unwrap_rtp_red(&[0x80 | 100, 0x12, 0xfc, 0x02, 96, 0xaa, 0xbb, 0x65, 0x88, 0x84]),
            Some((96, &[0x65, 0x88, 0x84][..]))
        );

        let mut two_blocks = vec![0x80 | 100, 0x00, 0x01, 0x02, 0x80 | 101, 0x00, 0x00, 0x03, 96];
        two_blocks.resize(two_blocks.len() + 258, 0x11);
        two_blocks.extend_from_slice(&[0x22, 0x33, 0x44]);
        two_blocks.extend_from_slice(&[0x65, 0x01, 0x02]);
        assert_eq!(unwrap_rtp_red(&two_blocks), Some((96, &[0x65, 0x01, 0x02][..])));

        assert_eq!(unwrap_rtp_red(&[]), None);
        assert_eq!(unwrap_rtp_red(&[0x80 | 100, 0x00, 0x00]), None);
        assert_eq!(unwrap_rtp_red(&[0x80 | 100, 0x00, 0x00, 0x01]), None);
        assert_eq!(unwrap_rtp_red(&[0x80 | 100, 0x00, 0x00, 0x05, 96, 0xaa, 0xbb]), None);
    }

    #[test]
    fn video_reorder_buffer_reorders_nacks_skips_wraps_and_adapts_remb() {
        let t0 = Instant::now();
        let mut rb = VideoReorderBuffer::new();

        // In-order arrival + reordering (100, 102, 101) produces zero loss.
        let r0 = rb.push(make_rtp(100, 9000, false, vec![1; 100]), t0);
        assert_eq!(r0.ready_packets.len(), 1);
        assert!(!r0.unrecoverable_gap);

        let r2 = rb.push(make_rtp(102, 9000, true, vec![3; 100]), t0 + Duration::from_millis(2));
        assert!(r2.ready_packets.is_empty());
        assert!(rb.poll(t0 + Duration::from_millis(10)).nack_seqs.is_empty());

        let r1 = rb.push(make_rtp(101, 9000, false, vec![2; 100]), t0 + Duration::from_millis(5));
        let seqs: Vec<u16> = r1.ready_packets.iter().map(|p| p.sequence_number).collect();
        assert_eq!(seqs, vec![101, 102]);
        let stats_clean = rb.take_rr_stats(t0 + Duration::from_millis(250));
        assert_eq!(stats_clean.fraction_lost, 0);
        assert_eq!(stats_clean.cumulative_lost, 0);
        assert!(stats_clean.remb_bps > 800_000);

        // Missing packet 103 triggers NACK at 20ms, retries every 45ms, skips at 140ms.
        let t1 = t0 + Duration::from_millis(300);
        let _ = rb.push(make_rtp(104, 12000, true, vec![4; 100]), t1);
        assert!(rb.poll(t1 + Duration::from_millis(19)).nack_seqs.is_empty());
        assert_eq!(rb.poll(t1 + Duration::from_millis(20)).nack_seqs, vec![103]);
        assert!(rb.poll(t1 + Duration::from_millis(60)).nack_seqs.is_empty());
        assert_eq!(rb.poll(t1 + Duration::from_millis(65)).nack_seqs, vec![103]);
        assert_eq!(rb.poll(t1 + Duration::from_millis(110)).nack_seqs, vec![103]);
        let skipped = rb.poll(t1 + Duration::from_millis(140));
        assert!(skipped.unrecoverable_gap);
        assert_eq!(skipped.ready_packets.len(), 1);
        assert_eq!(skipped.ready_packets[0].sequence_number, 104);

        let stats_loss = rb.take_rr_stats(t1 + Duration::from_millis(200));
        assert_eq!(stats_loss.fraction_lost, 128); // 1 lost out of 2 expected -> 50%
        assert_eq!(stats_loss.cumulative_lost, 1);
        assert!(stats_loss.remb_bps < stats_clean.remb_bps);

        // Sequence number wraparound 65534 -> 65535 -> 0 -> 1.
        let mut wrap_rb = VideoReorderBuffer::new();
        let tw = Instant::now();
        assert_eq!(
            wrap_rb.push(make_rtp(65534, 9000, false, vec![1]), tw).ready_packets.len(),
            1
        );
        assert!(wrap_rb.push(make_rtp(1, 9000, true, vec![4]), tw).ready_packets.is_empty());
        assert!(wrap_rb.push(make_rtp(0, 9000, false, vec![3]), tw).ready_packets.is_empty());
        let drained = wrap_rb.push(make_rtp(65535, 9000, false, vec![2]), tw);
        let wrap_seqs: Vec<u16> = drained.ready_packets.iter().map(|p| p.sequence_number).collect();
        assert_eq!(wrap_seqs, vec![65535, 0, 1]);
        assert_eq!(wrap_rb.take_rr_stats(tw + Duration::from_millis(10)).highest_seq_ext, 65537);
    }

    #[test]
    fn rfc5285_video_extensions_and_cvo_rotation_roundtrip() {
        let ast = compute_abs_send_time_24(1_500_000_000);
        assert_eq!(ast, 393_216);

        for (cvo_byte, expected_deg) in [(0u8, 0u16), (1, 90), (2, 180), (3, 270)] {
            let ext_bytes = encode_one_byte_video_extensions(ast, Some(cvo_byte));
            assert_eq!(ext_bytes.len() % 4, 0);
            let pkt = RtpPacket {
                version: 2,
                padding: false,
                extension: true,
                marker: true,
                payload_type: 97,
                sequence_number: 10,
                timestamp: 90_000,
                ssrc: 0x1122_3344,
                csrc: Vec::new(),
                extension_profile: RTP_EXT_ONE_BYTE_PROFILE,
                extension_data: ext_bytes,
                payload: vec![0x65, 0xaa, 0xbb],
            };
            let parsed = RtpPacket::parse(&pkt.encode()).expect("parse rtp");
            assert_eq!(
                parse_rtp_video_rotation_deg(parsed.extension_profile, &parsed.extension_data),
                Some(expected_deg)
            );
        }

        // Two-byte RFC 5285 header extension (profile 0x1000) carrying CVO = 90 deg (ID=5, len=1, val=1).
        let two_byte_ext = [RTP_EXT_VIDEO_ORIENTATION_ID, 1, 1, 0];
        assert_eq!(parse_rtp_video_rotation_deg(RTP_EXT_TWO_BYTE_PROFILE, &two_byte_ext), Some(90));
        assert_eq!(parse_rtp_video_rotation_deg(RTP_EXT_ONE_BYTE_PROFILE, &[0x32, 1, 2, 3]), None);
    }

    #[test]
    fn rtcp_feedback_filters_ssrc_reads_sr_ts_and_strips_padding() {
        let mut compound = Vec::new();
        // SR (PT=200) from sender 0xaaaa_bbbb with ntp_sec=0x1234, ntp_frac=0x5678_0000, rtp_ts=90000.
        let mut sr = vec![0x80, 200, 0x00, 0x06];
        sr.extend_from_slice(&0xaaaa_bbbbu32.to_be_bytes());
        sr.extend_from_slice(&0x0000_1234u32.to_be_bytes());
        sr.extend_from_slice(&0x5678_0000u32.to_be_bytes());
        sr.extend_from_slice(&90_000u32.to_be_bytes());
        sr.extend_from_slice(&10u32.to_be_bytes());
        sr.extend_from_slice(&1000u32.to_be_bytes());
        compound.extend_from_slice(&sr);

        // Multi-block RR (PT=201, RC=2): first block for 0x1111 (loss 50), second for 0x2222 (loss 7).
        let mut rr = vec![0x82, 201, 0x00, 0x0d];
        rr.extend_from_slice(&0x9999_8888u32.to_be_bytes());
        rr.extend_from_slice(&0x1111_1111u32.to_be_bytes());
        rr.push(50);
        rr.extend_from_slice(&[0; 19]);
        rr.extend_from_slice(&0x2222_2222u32.to_be_bytes());
        rr.push(7);
        rr.extend_from_slice(&[0; 19]);
        compound.extend_from_slice(&rr);

        // NACK targeting 0x1111_1111 (should be ignored when filtering for 0x2222_2222).
        compound.extend_from_slice(&build_rtcp_nack(0x9999_8888, 0x1111_1111, &[42]));
        // Padded PLI targeting 0x2222_2222 with 4 bytes padding.
        let mut pli = build_rtcp_pli(0x9999_8888, 0x2222_2222);
        pli[0] |= 0x20;
        pli[3] = (u16::from(pli[3]) + 1) as u8;
        pli.extend_from_slice(&[0, 0, 0, 4]);
        compound.extend_from_slice(&pli);

        let fb_2222 = parse_rtcp_feedback_for_ssrc(&compound, Some(0x2222_2222));
        assert_eq!(fb_2222.sr_sender_ssrc, Some(0xaaaa_bbbb));
        assert_eq!(fb_2222.sr_ntp_mid32, Some(0x1234_5678));
        assert_eq!(fb_2222.sr_rtp_ts, Some(90_000));
        assert_eq!(fb_2222.rr_fraction_lost, Some(7));
        assert!(fb_2222.nack_seqs.is_empty());
        assert!(fb_2222.keyframe_requested);

        let fb_1111 = parse_rtcp_feedback_for_ssrc(&compound, Some(0x1111_1111));
        assert_eq!(fb_1111.rr_fraction_lost, Some(50));
        assert_eq!(fb_1111.nack_seqs, vec![42]);
        assert!(!fb_1111.keyframe_requested);
    }

    #[test]
    fn h264_packetize_marker_depacketizer_gate_and_skip_timeout_260ms() {
        let param_only = [0, 0, 0, 1, 0x67, 0x42, 0xe0, 0x1f, 0, 0, 0, 1, 0x68, 0xce, 0x38, 0x80];
        let param_frags = packetize_h264_annex_b(&param_only, 1168);
        assert!(!param_frags.is_empty());
        assert!(param_frags.iter().all(|(marker, _)| !marker));

        let mut depkt = H264Depacketizer::new_strict();
        // IDR without SPS/PPS must remain gated.
        assert!(depkt.push_rtp(&make_rtp(1, 9000, true, vec![0x65, 0x88, 0x84])).is_none());
        // Unknown RFC 6184 NAL type (30) triggers corruption gate when strict.
        depkt.push_rtp(&make_rtp(2, 12000, true, vec![30, 0x01, 0x02]));
        // SPS + PPS + IDR clears gate and emits complete AU.
        assert!(depkt.push_rtp(&make_rtp(3, 15000, false, vec![0x67, 0x42, 0xe0, 0x1f])).is_none());
        assert!(depkt.push_rtp(&make_rtp(4, 15000, false, vec![0x68, 0xce, 0x38, 0x80])).is_none());
        let idr = depkt.push_rtp(&make_rtp(5, 15000, true, vec![0x65, 0x88, 0x84]));
        assert!(idr.is_some());

        // Custom 260ms skip timeout does not skip at 200ms, skips at 260ms.
        let t0 = Instant::now();
        let mut rb = VideoReorderBuffer::with_skip_timeout(Duration::from_millis(260));
        assert_eq!(rb.push(make_rtp(10, 9000, false, vec![1; 50]), t0).ready_packets.len(), 1);
        assert!(rb.push(make_rtp(12, 9000, true, vec![3; 50]), t0).ready_packets.is_empty());
        assert!(!rb.poll(t0 + Duration::from_millis(200)).unrecoverable_gap);
        assert!(rb.poll(t0 + Duration::from_millis(260)).unrecoverable_gap);

        // Mid-loss (12..=15 out of 255 ≈ 5%) gently damps instead of leaving dead zone.
        let t_remb = t0 + Duration::from_millis(400);
        let mut rb_loss = VideoReorderBuffer::with_skip_timeout(Duration::from_millis(260));
        let mut seq = 1u16;
        for _ in 0..88 {
            let _ = rb_loss.push(make_rtp(seq, 9000, true, vec![1; 100]), t_remb);
            seq = seq.wrapping_add(1);
        }
        // Drop 5 packets out of 93 (~14/255 fraction_lost).
        seq = seq.wrapping_add(5);
        let _ = rb_loss.push(make_rtp(seq, 12000, true, vec![1; 100]), t_remb);
        let _ = rb_loss.poll(t_remb + Duration::from_millis(260));
        let stats = rb_loss.take_rr_stats(t_remb + Duration::from_millis(300));
        assert!(stats.fraction_lost >= 12 && stats.fraction_lost <= 15);
        assert!(stats.remb_bps < 900_000);
    }
}
