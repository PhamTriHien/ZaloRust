use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::hash::{BuildHasher, Hasher};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chrono::Utc;
use rusty_opus::{Application, OpusDecoder, OpusEncoder};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::{Notify, mpsc};
use zalo_proto::ZaloClient;
use zalo_proto::rtp::{
    H264Depacketizer, RTP_EXT_ONE_BYTE_PROFILE, RtpPacket, VideoReorderBuffer, VideoReorderPoll,
    VideoReorderStats, alaw_decode, alaw_encode, build_compound_rtcp, build_rtcp_nack,
    build_rtcp_pli, build_rtcp_remb, build_rtcp_rr, build_rtcp_rr_full, build_rtcp_sdes_cname,
    build_rtcp_sr, compute_abs_send_time_24, encode_one_byte_video_extensions,
    h264_annex_b_has_idr, packetize_h264_annex_b, parse_rtcp_feedback,
    parse_rtcp_feedback_for_ssrc, parse_rtp_video_rotation_deg, ulaw_decode, ulaw_encode,
    unwrap_rtp_red,
};
use zalo_proto::srtp::{SrtpConfig, SrtpContext, SrtpMode};
use zalo_proto::zrtc::{
    MAX_UDP_DATAGRAM_LEN, RelayMediaOutKind, TcpFrameDecoder, ZrtpPacket, encode_tcp_frame,
};
use zalo_store::ZaloDb;

use crate::audio::AudioEngine;
use crate::platform::media_win::{
    VoipH264Decoder, VoipH264Encoder, VoipPcmCapture, WebcamCaptureSession,
    fit_voip_encode_dimensions, rotate_rgba, scale_nv12_bilinear,
};
use crate::state::{AppEvent, VoipCallPhase};

const DEFAULT_RELAY_FALLBACK: &str = "120.138.69.88:3015";
const OPUS_16K_PAYLOAD_TYPE: u8 = 112;
const OPUS_48K_PAYLOAD_TYPE: u8 = 113;
const PCMU_PAYLOAD_TYPE: u8 = 0;
const PCMA_PAYLOAD_TYPE: u8 = 8;
const DUMMY_AUDIO_PAYLOAD_TYPE: u8 = 101;
const H264_PAYLOAD_TYPE: u8 = 97;
const RED_VIDEO_PAYLOAD_TYPE: u8 = 118;
const ULPFEC_VIDEO_PAYLOAD_TYPE: u8 = 119;
const RTX_VIDEO_PT_A: u8 = 121;
const RTX_VIDEO_PT_B: u8 = 122;
const HEVC_VIDEO_PAYLOAD_TYPE: u8 = 123;
const MAX_H264_RTP_PAYLOAD: usize = 1168;
const ECHO_PROBE_TIMEOUT: Duration = Duration::from_millis(300);
const INIT_ZRTP_RETRY_DELAY: Duration = Duration::from_millis(450);
const INIT_ZRTP_ATTEMPTS: usize = 3;
const RELAY_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(2);
const GROUP_PING_INTERVAL: Duration = Duration::from_secs(5);
const OUTGOING_RING_TIMEOUT: Duration = Duration::from_secs(45);
const INCOMING_OFFER_MAX_AGE_MS: i64 = 60_000;
const RINGBACK_VOLUME: f32 = 0.72;
const VIDEO_CAPTURE_WIDTH: u32 = 1280;
const VIDEO_CAPTURE_HEIGHT: u32 = 720;
const VIDEO_TARGET_FPS: u32 = 24;
const VIDEO_FRAME_INTERVAL: Duration = Duration::from_nanos(41_666_667);
const VIDEO_PREVIEW_INTERVAL: Duration = Duration::from_millis(50);
const VIDEO_INITIAL_BITRATE: u32 = 950_000;
const VIDEO_MIN_BITRATE: u32 = 200_000;
const VIDEO_MAX_BITRATE: u32 = 1_500_000;
const VIDEO_SENT_CACHE_CAPACITY: usize = 600;
const PLI_THROTTLE_INTERVAL: Duration = Duration::from_millis(750);
const INCOMING_PLI_COOLDOWN: Duration = Duration::from_millis(500);
#[cfg(windows)]
const UDP_SOCKET_BUFFER_BYTES: i32 = 512 * 1024;
const RELAY_UNSTABLE_TIMEOUT: Duration = Duration::from_secs(6);
const RELAY_RECONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_RELAY_RECONNECT_ATTEMPTS: u32 = 3;
const VIDEO_REORDER_SKIP_TIMEOUT: Duration = Duration::from_millis(260);

const CALLER_CODEC_OFFER_JSON: &str = r#"[{"name":"opus/16000/1","payload":112,"frmPtime":20,"dynamicFptime":0},{"name":"opus/48000/2","payload":113,"frmPtime":20,"dynamicFptime":0}]"#;

static CALL_SEQ: AtomicU64 = AtomicU64::new(1);
static ECHO_SEQ: AtomicU32 = AtomicU32::new(1);

/// Zalo VoIP call media type constants matching the Zalo signaling protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum VoipCallType {
    Audio1v1 = 1,
    Video1v1 = 3,
    GroupAudio = 5,
    GroupVideo = 6,
}

impl VoipCallType {
    /// Returns the matching call type integer for `(is_group, is_video)`.
    pub const fn from_flags(is_group: bool, is_video: bool) -> Self {
        match (is_group, is_video) {
            (false, false) => Self::Audio1v1,
            (false, true) => Self::Video1v1,
            (true, false) => Self::GroupAudio,
            (true, true) => Self::GroupVideo,
        }
    }
}

/// Real-time microphone DSP pipeline with DC removal, NLMS echo suppression,
/// optional noise gate, and optional soft AGC targeting ~-16 dBFS.
pub struct VoipAudioDsp {
    sample_rate: u32,
    channels: usize,
    dc_prev_x: [f32; 2],
    dc_prev_y: [f32; 2],
    echo_ref: Option<Arc<Mutex<VecDeque<f32>>>>,
    ref_history: VecDeque<f32>,
    nlms_delay: VecDeque<f32>,
    nlms_weights: Vec<f32>,
    echo_gain: f32,
    noise_gate: bool,
    auto_gain: bool,
    gate_gain: f32,
    gate_hold_frames: u8,
    agc_rms_env: f32,
    agc_gain: f32,
}

impl VoipAudioDsp {
    const NLMS_TAPS: usize = 64;
    const DC_BLOCK_R: f32 = 0.995;
    const GATE_OPEN_THRESHOLD: f32 = 0.012;
    const GATE_HOLD_FRAMES: u8 = 6;
    const GATE_CLOSED_GAIN: f32 = 0.06;
    const AGC_TARGET_RMS: f32 = 0.1585; // ~-16 dBFS
    const AGC_ACTIVE_FLOOR: f32 = 0.005;
    const AGC_MIN_GAIN: f32 = 0.35;
    const AGC_MAX_GAIN: f32 = 3.5;

    /// Creates a new DSP pipeline for `sample_rate` and `channels` with optional speaker echo reference.
    pub fn new(
        sample_rate: u32,
        channels: u16,
        noise_gate: bool,
        auto_gain: bool,
        echo_ref: Option<Arc<Mutex<VecDeque<f32>>>>,
    ) -> Self {
        let sr = sample_rate.max(8000);
        let ch = usize::from(channels.clamp(1, 2));
        Self {
            sample_rate: sr,
            channels: ch,
            dc_prev_x: [0.0; 2],
            dc_prev_y: [0.0; 2],
            echo_ref,
            ref_history: VecDeque::with_capacity((sr as usize / 2).max(Self::NLMS_TAPS * 2)),
            nlms_delay: VecDeque::from(vec![0.0; Self::NLMS_TAPS]),
            nlms_weights: vec![0.0; Self::NLMS_TAPS],
            echo_gain: 1.0,
            noise_gate,
            auto_gain,
            gate_gain: if noise_gate { Self::GATE_CLOSED_GAIN } else { 1.0 },
            gate_hold_frames: 0,
            agc_rms_env: Self::AGC_TARGET_RMS,
            agc_gain: 1.0,
        }
    }

    /// Updates noise-gate and auto-gain flags dynamically during an active call.
    pub fn set_flags(&mut self, noise_gate: bool, auto_gain: bool) {
        self.noise_gate = noise_gate;
        self.auto_gain = auto_gain;
    }

    /// Converts 16-bit PCM `samples` into `out_f32`, processes in-place, and returns output RMS in `[0.0, 1.0]`.
    pub fn process_i16_frame(&mut self, samples: &[i16], out_f32: &mut Vec<f32>) -> f32 {
        out_f32.clear();
        out_f32.reserve(samples.len());
        for &s in samples {
            out_f32.push(f32::from(s) / 32_768.0);
        }
        self.process_f32_frame(out_f32)
    }

    /// Processes a normalized `f32` PCM frame in-place and returns output RMS in `[0.0, 1.0]`.
    pub fn process_f32_frame(&mut self, samples: &mut [f32]) -> f32 {
        if samples.is_empty() {
            return 0.0;
        }
        let ch = self.channels;
        for (idx, s) in samples.iter_mut().enumerate() {
            let x = if s.is_finite() { *s } else { 0.0 };
            let c = idx % ch;
            let mut y = x - self.dc_prev_x[c] + Self::DC_BLOCK_R * self.dc_prev_y[c];
            if y.abs() < 1e-20 {
                y = 0.0;
            }
            self.dc_prev_x[c] = x;
            self.dc_prev_y[c] = y;
            *s = y;
        }

        let post_dc_rms = compute_rms(samples);
        self.apply_echo_suppressor(samples, post_dc_rms);

        let post_echo_rms = compute_rms(samples);
        let gate_open = if self.noise_gate {
            let open = if post_echo_rms >= Self::GATE_OPEN_THRESHOLD {
                self.gate_hold_frames = Self::GATE_HOLD_FRAMES;
                true
            } else if self.gate_hold_frames > 0 {
                self.gate_hold_frames -= 1;
                true
            } else {
                false
            };
            let target_gate = if open { 1.0 } else { Self::GATE_CLOSED_GAIN };
            let attack_step = (1.0 - Self::GATE_CLOSED_GAIN) / 160.0;
            let release_step = (1.0 - Self::GATE_CLOSED_GAIN) / 2400.0;
            for s in samples.iter_mut() {
                if self.gate_gain < target_gate {
                    self.gate_gain = (self.gate_gain + attack_step).min(target_gate);
                } else if self.gate_gain > target_gate {
                    self.gate_gain = (self.gate_gain - release_step).max(target_gate);
                }
                *s *= self.gate_gain;
            }
            open
        } else {
            self.gate_gain = 1.0;
            true
        };

        if self.auto_gain {
            let speech_active = if self.noise_gate {
                gate_open && post_echo_rms >= Self::GATE_OPEN_THRESHOLD
            } else {
                post_echo_rms >= Self::AGC_ACTIVE_FLOOR
            };
            let start_gain = self.agc_gain;
            let end_gain = if speech_active {
                let post_gate_rms = compute_rms(samples);
                if post_gate_rms >= Self::AGC_ACTIVE_FLOOR {
                    self.agc_rms_env = self.agc_rms_env * 0.70 + post_gate_rms * 0.30;
                    let desired = (Self::AGC_TARGET_RMS
                        / self.agc_rms_env.max(Self::AGC_ACTIVE_FLOOR))
                    .clamp(Self::AGC_MIN_GAIN, Self::AGC_MAX_GAIN);
                    let delta = (desired - start_gain).clamp(-0.50, 0.35);
                    (start_gain + delta).clamp(Self::AGC_MIN_GAIN, Self::AGC_MAX_GAIN)
                } else {
                    start_gain
                }
            } else {
                start_gain
            };

            let len_f = samples.len() as f32;
            for (idx, s) in samples.iter_mut().enumerate() {
                let t = (idx + 1) as f32 / len_f;
                let gain = start_gain + (end_gain - start_gain) * t;
                *s = soft_limit_sample(*s * gain);
            }
            self.agc_gain = end_gain;
        }

        for s in samples.iter_mut() {
            *s = if s.is_finite() {
                s.clamp(-1.0, 1.0)
            } else {
                0.0
            };
        }

        compute_rms(samples).clamp(0.0, 1.0)
    }

    fn apply_echo_suppressor(&mut self, samples: &mut [f32], mic_rms: f32) {
        let Some(ref echo_arc) = self.echo_ref else {
            return;
        };

        let max_hist = (self.sample_rate as usize / 2).max(Self::NLMS_TAPS * 4);
        if let Ok(mut q) = echo_arc.lock() {
            while let Some(v) = q.pop_front() {
                if self.ref_history.len() >= max_hist {
                    self.ref_history.pop_front();
                }
                self.ref_history.push_back(if v.is_finite() { v } else { 0.0 });
            }
        }

        let recent_window = (self.sample_rate as usize * 12 / 100).max(samples.len() / self.channels);
        let ref_rms = compute_tail_rms(&self.ref_history, recent_window);
        if ref_rms <= 0.005 || self.ref_history.is_empty() {
            self.echo_gain += 0.20 * (1.0 - self.echo_gain);
            if self.echo_gain < 0.999 {
                for s in samples.iter_mut() {
                    *s *= self.echo_gain;
                }
            } else {
                self.echo_gain = 1.0;
            }
            return;
        }

        let frames = samples.len() / self.channels;
        let ref_start = self.ref_history.len().saturating_sub(frames);
        let double_talk = mic_rms > ref_rms * 1.6;

        for frame_idx in 0..frames {
            let ref_sample = self
                .ref_history
                .get(ref_start + frame_idx)
                .copied()
                .unwrap_or(0.0);
            if self.nlms_delay.len() >= Self::NLMS_TAPS {
                self.nlms_delay.pop_front();
            }
            self.nlms_delay.push_back(ref_sample);

            let mut y_hat = 0.0f32;
            let mut norm2 = 1e-3f32;
            for (w, &x) in self.nlms_weights.iter().zip(self.nlms_delay.iter()) {
                y_hat += w * x;
                norm2 += x * x;
            }

            let base = frame_idx * self.channels;
            let mono_mic = if self.channels == 2 {
                0.5 * (samples[base] + samples[base + 1])
            } else {
                samples[base]
            };
            let err = mono_mic - y_hat;

            if !double_talk {
                let step = 0.25 * err / norm2;
                for (w, &x) in self.nlms_weights.iter_mut().zip(self.nlms_delay.iter()) {
                    *w = (*w + step * x).clamp(-2.0, 2.0);
                }
            }

            if err.abs() <= mono_mic.abs() + 1e-4 {
                for c in 0..self.channels {
                    samples[base + c] -= y_hat;
                }
            }
        }

        let post_nlms_rms = compute_rms(samples);
        let target_echo_gain = if ref_rms > 0.015 && post_nlms_rms < ref_rms * 1.4 {
            (post_nlms_rms / (ref_rms * 1.8)).clamp(0.12, 0.75)
        } else {
            1.0
        };
        let alpha = if target_echo_gain < self.echo_gain {
            0.45
        } else {
            0.12
        };
        self.echo_gain += alpha * (target_echo_gain - self.echo_gain);
        for s in samples.iter_mut() {
            *s *= self.echo_gain;
        }
    }
}

fn soft_limit_sample(x: f32) -> f32 {
    const KNEE: f32 = 0.85;
    let abs_x = x.abs();
    if abs_x <= KNEE {
        x
    } else {
        let excess = abs_x - KNEE;
        let headroom = 1.0 - KNEE;
        let compressed = KNEE + headroom * (excess / headroom).tanh();
        x.signum() * compressed.min(1.0)
    }
}

fn compute_rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples
        .iter()
        .map(|&v| {
            let x = if v.is_finite() { f64::from(v) } else { 0.0 };
            x * x
        })
        .sum();
    (sum_sq / samples.len() as f64).sqrt() as f32
}

fn compute_tail_rms(queue: &VecDeque<f32>, tail_len: usize) -> f32 {
    if queue.is_empty() || tail_len == 0 {
        return 0.0;
    }
    let start = queue.len().saturating_sub(tail_len);
    let count = queue.len() - start;
    let sum_sq: f64 = queue
        .iter()
        .skip(start)
        .map(|&v| {
            let x = f64::from(v);
            x * x
        })
        .sum();
    (sum_sq / count as f64).sqrt() as f32
}

/// Computes signed 16-bit wrapping RTP sequence delta (`a - b`).
#[inline]
pub fn seq_diff(a: u16, b: u16) -> i32 {
    i32::from(a.wrapping_sub(b) as i16)
}

/// RTP jitter buffer for 20 ms Opus/G.711 audio frames with wraparound-safe reordering.
#[derive(Debug, Clone)]
pub struct AudioJitterBuffer {
    target_depth: usize,
    max_depth: usize,
    primed: bool,
    anchor_seq: Option<i64>,
    next_seq: i64,
    empty_ticks: usize,
    packets: BTreeMap<i64, (u8, Vec<u8>)>,
}

impl Default for AudioJitterBuffer {
    fn default() -> Self {
        Self::new(2)
    }
}

impl AudioJitterBuffer {
    /// Creates a jitter buffer targeting `target_depth` frames (40–60 ms for `2..=3`).
    pub fn new(target_depth: usize) -> Self {
        Self {
            target_depth: target_depth.clamp(1, 10),
            max_depth: 16,
            primed: false,
            anchor_seq: None,
            next_seq: 0,
            empty_ticks: 0,
            packets: BTreeMap::new(),
        }
    }

    /// Returns `true` once the buffer has primed and begun playout.
    pub fn is_primed(&self) -> bool {
        self.primed
    }

    /// Returns the number of queued packets awaiting playout.
    pub fn len(&self) -> usize {
        self.packets.len()
    }

    /// Returns `true` when no packets are queued.
    pub fn is_empty(&self) -> bool {
        self.packets.is_empty()
    }

    /// Resets buffer state cleanly (e.g. on SSRC change or sequence discontinuity).
    pub fn reset(&mut self) {
        self.primed = false;
        self.anchor_seq = None;
        self.next_seq = 0;
        self.empty_ticks = 0;
        self.packets.clear();
    }

    /// Inserts an RTP audio packet, ignoring dummy `PT 101` and empty payloads.
    pub fn push(&mut self, payload_type: u8, seq: u16, payload: Vec<u8>) {
        if payload_type == DUMMY_AUDIO_PAYLOAD_TYPE || payload.is_empty() {
            return;
        }
        let unwrapped = match self.anchor_seq {
            None => {
                let base = i64::from(seq);
                self.anchor_seq = Some(base);
                base
            }
            Some(anchor) => {
                let diff = i64::from(seq_diff(seq, (anchor & 0xffff) as u16));
                if self.primed && diff.abs() > 1000 {
                    self.reset();
                    let base = i64::from(seq);
                    self.anchor_seq = Some(base);
                    base
                } else {
                    let u = anchor + diff;
                    if diff > 0 {
                        self.anchor_seq = Some(u);
                    }
                    u
                }
            }
        };

        if self.primed && unwrapped < self.next_seq {
            return;
        }
        self.packets.insert(unwrapped, (payload_type, payload));

        while self.packets.len() > self.max_depth {
            if let Some((oldest_key, _)) = self.packets.pop_first()
                && self.primed
                && self.next_seq <= oldest_key
            {
                self.next_seq = oldest_key + 1;
            }
        }
    }

    /// Pops the next in-order payload (`Some`) or signals PLC/buffering (`None`).
    pub fn pop(&mut self) -> Option<Vec<u8>> {
        self.pop_with_pt().map(|(_, payload)| payload)
    }

    /// Pops `(payload_type, payload)` for the next scheduled playout slot, or `None` when
    /// still buffering or on packet loss (triggering Opus PLC while `is_primed()`).
    pub fn pop_with_pt(&mut self) -> Option<(u8, Vec<u8>)> {
        if !self.primed {
            if self.packets.len() < self.target_depth {
                return None;
            }
            let first_seq = *self.packets.keys().next()?;
            self.primed = true;
            self.next_seq = first_seq;
            self.empty_ticks = 0;
        }

        if let Some(item) = self.packets.remove(&self.next_seq) {
            self.next_seq += 1;
            self.empty_ticks = 0;
            Some(item)
        } else {
            self.next_seq += 1;
            if self.packets.is_empty() {
                self.empty_ticks += 1;
                if self.empty_ticks >= 10 {
                    self.primed = false;
                }
            } else {
                self.empty_ticks = 0;
            }
            None
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AudioCodecKind {
    Opus16kMono,
    Opus48kStereo,
    Pcmu,
    Pcma,
}

#[derive(Debug, Clone)]
struct NegotiatedAudioCodec {
    kind: AudioCodecKind,
    name: String,
    payload_type: u8,
    sample_rate: u32,
    channels: u16,
    frame_samples: usize,
    bitrate_bps: i32,
}

impl Default for NegotiatedAudioCodec {
    fn default() -> Self {
        Self::opus_16k(OPUS_16K_PAYLOAD_TYPE)
    }
}

impl NegotiatedAudioCodec {
    fn opus_16k(payload_type: u8) -> Self {
        Self {
            kind: AudioCodecKind::Opus16kMono,
            name: "opus/16000/1".to_string(),
            payload_type,
            sample_rate: 16_000,
            channels: 1,
            frame_samples: 320,
            bitrate_bps: 20_000,
        }
    }

    fn opus_48k(payload_type: u8) -> Self {
        Self {
            kind: AudioCodecKind::Opus48kStereo,
            name: "opus/48000/2".to_string(),
            payload_type,
            sample_rate: 48_000,
            channels: 2,
            frame_samples: 960,
            bitrate_bps: 32_000,
        }
    }

    fn pcmu(payload_type: u8) -> Self {
        Self {
            kind: AudioCodecKind::Pcmu,
            name: "PCMU/8000/1".to_string(),
            payload_type,
            sample_rate: 8_000,
            channels: 1,
            frame_samples: 160,
            bitrate_bps: 64_000,
        }
    }

    fn pcma(payload_type: u8) -> Self {
        Self {
            kind: AudioCodecKind::Pcma,
            name: "PCMA/8000/1".to_string(),
            payload_type,
            sample_rate: 8_000,
            channels: 1,
            frame_samples: 160,
            bitrate_bps: 64_000,
        }
    }

    fn to_single_element_json(&self) -> String {
        serde_json::json!([{
            "name": self.name,
            "payload": self.payload_type,
            "frmPtime": 20,
            "dynamicFptime": 0,
        }])
        .to_string()
    }
}

/// Relay server endpoint metadata parsed from Zalo VoIP signaling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZrtpRelayServerInfo {
    pub rtp_addr: String,
    pub rtcp_addr: String,
    pub rtp_ipv6: String,
    pub rtcp_ipv6: String,
    pub sp_tcp: i32,
    pub tp_type: i32,
}

impl Default for ZrtpRelayServerInfo {
    fn default() -> Self {
        Self {
            rtp_addr: DEFAULT_RELAY_FALLBACK.to_string(),
            rtcp_addr: DEFAULT_RELAY_FALLBACK.to_string(),
            rtp_ipv6: String::new(),
            rtcp_ipv6: String::new(),
            sp_tcp: 1,
            tp_type: 0,
        }
    }
}

#[derive(Debug, Clone)]
struct ZrtpSignalingConfig {
    srtp_mode: i32,
    srtcp: i32,
    has_explicit_srtp: bool,
    srtp_key: String,
    srtp_no_seq: bool,
    aud_srtp_no_seq: bool,
    srtp_no_ssrc: bool,
    aud_srtp_no_ssrc: bool,
    force_tcp: bool,
    pub tcp_servers: Vec<ZrtpRelayServerInfo>,
    pub p2p: bool,
    video_h264_pt: u8,
    video_max_bitrate_bps: Option<u32>,
    video_max_width: Option<u32>,
    video_max_height: Option<u32>,
    video_max_fps: Option<u32>,
}

impl Default for ZrtpSignalingConfig {
    fn default() -> Self {
        Self {
            srtp_mode: 1,
            srtcp: 0,
            has_explicit_srtp: false,
            srtp_key: String::new(),
            srtp_no_seq: false,
            aud_srtp_no_seq: false,
            srtp_no_ssrc: false,
            aud_srtp_no_ssrc: false,
            force_tcp: false,
            tcp_servers: Vec::new(),
            p2p: false,
            video_h264_pt: H264_PAYLOAD_TYPE,
            video_max_bitrate_bps: None,
            video_max_width: None,
            video_max_height: None,
            video_max_fps: None,
        }
    }
}

struct RelayHandleInner {
    token: u32,
    server_info: ZrtpRelayServerInfo,
    server_addr: SocketAddr,
    is_tcp: bool,
    transport: RelaySendTransport,
}

/// Thread-safe swappable handle to an active ZRTC relay connection (UDP or TCP fallback).
pub struct ZrtpRelayHandle {
    user_id: u32,
    call_id: u32,
    session_id: String,
    inner: std::sync::RwLock<RelayHandleInner>,
}

#[derive(Clone)]
enum RelaySendTransport {
    Udp(Arc<UdpSocket>),
    Tcp(mpsc::Sender<Vec<u8>>),
}

/// Active ZRTC relay transport session providing bidirectional packet send/receive.
pub struct ZrtpRelaySession {
    handle: Arc<ZrtpRelayHandle>,
    recv_transport: RelayRecvTransport,
}

enum RelayRecvTransport {
    Udp(Arc<UdpSocket>, Vec<u8>),
    Tcp(mpsc::Receiver<ZrtpPacket>),
}

impl ZrtpRelayHandle {
    #[allow(clippy::too_many_arguments)]
    fn new(
        user_id: u32,
        token: u32,
        call_id: u32,
        session_id: String,
        server_info: ZrtpRelayServerInfo,
        server_addr: SocketAddr,
        is_tcp: bool,
        transport: RelaySendTransport,
    ) -> Self {
        Self {
            user_id,
            call_id,
            session_id,
            inner: std::sync::RwLock::new(RelayHandleInner {
                token,
                server_info,
                server_addr,
                is_tcp,
                transport,
            }),
        }
    }

    /// Returns the relay-assigned 32-bit session token.
    pub fn token(&self) -> u32 {
        self.inner.read().map(|g| g.token).unwrap_or(0)
    }

    /// Returns the selected relay server metadata.
    pub fn server_info(&self) -> ZrtpRelayServerInfo {
        self.inner
            .read()
            .map(|g| g.server_info.clone())
            .unwrap_or_default()
    }

    /// Returns the resolved relay socket address.
    pub fn server_addr(&self) -> SocketAddr {
        self.inner
            .read()
            .map(|g| g.server_addr)
            .unwrap_or_else(|_| SocketAddr::from(([127, 0, 0, 1], 0)))
    }

    /// Returns `true` if connected via TCP framing fallback.
    pub fn is_tcp(&self) -> bool {
        self.inner.read().map(|g| g.is_tcp).unwrap_or(false)
    }

    fn swap_from(&self, other: &Self) {
        let Ok(src) = other.inner.read() else {
            return;
        };
        let replacement = RelayHandleInner {
            token: src.token,
            server_info: src.server_info.clone(),
            server_addr: src.server_addr,
            is_tcp: src.is_tcp,
            transport: src.transport.clone(),
        };
        drop(src);
        if let Ok(mut dst) = self.inner.write() {
            *dst = replacement;
        }
    }

    /// Non-blocking best-effort packet send suitable for real-time audio/video threads.
    pub fn try_send_packet(&self, pkt: &ZrtpPacket) -> anyhow::Result<()> {
        let raw = pkt.encode()?;
        let transport = self
            .inner
            .read()
            .map_err(|_| anyhow::anyhow!("ZRTC relay handle lock poisoned"))?
            .transport
            .clone();
        match transport {
            RelaySendTransport::Udp(sock) => {
                sock.try_send(&raw)?;
                Ok(())
            }
            RelaySendTransport::Tcp(tx) => {
                let framed = encode_tcp_frame(&raw)?;
                tx.try_send(framed)
                    .map_err(|err| anyhow::anyhow!("ZRTC TCP writer channel error: {err}"))?;
                Ok(())
            }
        }
    }

    /// Sends a ZRTC control or media packet asynchronously.
    pub async fn send_packet(&self, pkt: &ZrtpPacket) -> anyhow::Result<()> {
        let raw = pkt.encode()?;
        let transport = self
            .inner
            .read()
            .map_err(|_| anyhow::anyhow!("ZRTC relay handle lock poisoned"))?
            .transport
            .clone();
        match transport {
            RelaySendTransport::Udp(sock) => {
                sock.send(&raw).await?;
                Ok(())
            }
            RelaySendTransport::Tcp(tx) => {
                let framed = encode_tcp_frame(&raw)?;
                tx.send(framed)
                    .await
                    .map_err(|_| anyhow::anyhow!("ZRTC TCP writer channel closed"))?;
                Ok(())
            }
        }
    }

    /// Sends a ZRTC `EndCallReq` (`cmd = 3`) teardown packet to the relay.
    pub async fn send_end_call(&self) -> anyhow::Result<()> {
        let pkt = ZrtpPacket::EndCallReq {
            version: 0x7e,
            user_id: self.user_id,
            token: self.token(),
            sub_cmd: 2,
            call_id: self.call_id,
        };
        self.send_packet(&pkt).await
    }

    /// Sends a ZRTC `RelayPing` (`cmd = 2`) keepalive packet to the relay.
    pub async fn send_relay_ping(&self) -> anyhow::Result<()> {
        let pkt = ZrtpPacket::RelayPing {
            user_id: self.user_id,
            token: self.token(),
            session_id: self.session_id.clone(),
        };
        self.send_packet(&pkt).await
    }

    /// Sends a ZRTC `ChangeAddressReq` (`cmd = 14`) relay migration request.
    pub async fn send_change_address(&self) -> anyhow::Result<()> {
        let pkt = ZrtpPacket::ChangeAddressReq {
            user_id: self.user_id,
            token: self.token(),
            session_id: self.session_id.clone(),
        };
        self.send_packet(&pkt).await
    }
}

impl ZrtpRelaySession {
    /// Returns a shareable handle for concurrent TX threads and control tasks.
    pub fn handle(&self) -> Arc<ZrtpRelayHandle> {
        Arc::clone(&self.handle)
    }

    /// Returns the relay-assigned 32-bit session token.
    pub fn token(&self) -> u32 {
        self.handle.token()
    }

    /// Returns the selected relay server metadata.
    pub fn server_info(&self) -> ZrtpRelayServerInfo {
        self.handle.server_info()
    }

    /// Returns the resolved relay socket address.
    pub fn server_addr(&self) -> SocketAddr {
        self.handle.server_addr()
    }

    /// Returns `true` if using TCP framing fallback.
    pub fn is_tcp(&self) -> bool {
        self.handle.is_tcp()
    }

    /// Atomically swaps transport and token in-place so existing TX threads keep running seamlessly.
    pub fn swap_from(&mut self, new_session: Self) {
        self.handle.swap_from(&new_session.handle);
        self.recv_transport = new_session.recv_transport;
    }

    /// Connects to the best candidate ZRTC relay via parallel Echo RTT probing and `InitZRTP`
    /// (with automatic TCP fallback if `force_tcp` is set or UDP times out when `sp_tcp != 0`).
    #[allow(clippy::too_many_arguments)]
    pub async fn connect(
        servers: &[ZrtpRelayServerInfo],
        tcp_servers: &[ZrtpRelayServerInfo],
        force_tcp: bool,
        is_caller: bool,
        is_group: bool,
        user_id: u32,
        call_id: u32,
        partner_id: i32,
        session_id: String,
    ) -> anyhow::Result<Self> {
        tracing::info!(
            is_caller,
            is_group,
            user_id,
            partner_id,
            call_id,
            sess_id_len = session_id.len(),
            force_tcp,
            servers_count = servers.len(),
            tcp_servers_count = tcp_servers.len(),
            "Connecting ZRTC relay session"
        );
        if session_id.trim().is_empty() {
            anyhow::bail!("Thiếu session_id để khởi tạo kết nối ZRTC");
        }

        let resolved_tcp = resolve_candidates_in_order(tcp_servers).await;
        let (resolved_main, udp_candidates) = if force_tcp {
            (resolve_candidates_in_order(servers).await, Vec::new())
        } else {
            let udp_inputs: Vec<ZrtpRelayServerInfo> = servers
                .iter()
                .filter(|info| info.tp_type != 1)
                .cloned()
                .collect();
            let probed_udp = probe_candidates_by_echo(&udp_inputs).await;
            let mut main = probed_udp.clone();
            let mut seen: HashSet<SocketAddr> = main.iter().map(|(_, a)| *a).collect();
            for srv in servers {
                if srv.tp_type == 1
                    && let Some(addr) = resolve_server_socket_addr(srv).await
                    && seen.insert(addr)
                {
                    main.push((srv.clone(), addr));
                }
            }
            (main, probed_udp)
        };

        if udp_candidates.is_empty() && resolved_main.is_empty() && resolved_tcp.is_empty() {
            anyhow::bail!("Không tìm thấy địa chỉ máy chủ truyền tải VoIP hợp lệ");
        }

        let extra_data = if is_group {
            vec![0x00, 0x03, 0x00, 0x01]
        } else {
            Vec::new()
        };
        let req_pkt = ZrtpPacket::InitZrtpReq {
            is_caller,
            is_group,
            user_id,
            call_id,
            partner_id,
            session_id: session_id.clone(),
            extra_data,
        };
        let req_bytes = req_pkt.encode()?;

        let mut rejected_udp_addrs: HashSet<SocketAddr> = HashSet::new();
        let mut last_server_rejection: Option<anyhow::Error> = None;
        let mut last_udp_err: Option<anyhow::Error> = None;

        if !force_tcp {
            for (info, addr) in &udp_candidates {
                match try_udp_init_zrtp(*addr, &req_bytes).await {
                    Ok((sock, token)) => {
                        let sock = Arc::new(sock);
                        let handle = Arc::new(ZrtpRelayHandle::new(
                            user_id,
                            token,
                            call_id,
                            session_id,
                            info.clone(),
                            *addr,
                            false,
                            RelaySendTransport::Udp(Arc::clone(&sock)),
                        ));
                        tracing::info!(
                            addr = %addr,
                            rtp_addr = %info.rtp_addr,
                            is_tcp = false,
                            token,
                            is_caller,
                            is_group,
                            "Connected ZRTC relay session"
                        );
                        return Ok(Self {
                            handle,
                            recv_transport: RelayRecvTransport::Udp(
                                sock,
                                vec![0u8; MAX_UDP_DATAGRAM_LEN + 64],
                            ),
                        });
                    }
                    Err(UdpInitError::ServerRejected(res_code)) => {
                        let err = anyhow::anyhow!("InitZRTP UDP rejected with code {res_code}");
                        tracing::warn!(
                            addr = %addr,
                            res_code,
                            error = %err,
                            "UDP InitZRTP rejected by relay server"
                        );
                        rejected_udp_addrs.insert(*addr);
                        last_server_rejection = Some(err);
                    }
                    Err(UdpInitError::Transport(err)) => {
                        tracing::warn!(addr = %addr, error = %err, "UDP InitZRTP failed");
                        last_udp_err = Some(err);
                    }
                }
            }
        }

        let mut tcp_candidates = Vec::new();
        let mut seen_tcp = HashSet::new();
        for (info, addr) in &resolved_tcp {
            if !rejected_udp_addrs.contains(addr) && seen_tcp.insert(*addr) {
                tcp_candidates.push((info.clone(), *addr));
            }
        }
        for (info, addr) in &resolved_main {
            if (force_tcp || info.tp_type == 1 || info.sp_tcp != 0)
                && !rejected_udp_addrs.contains(addr)
                && seen_tcp.insert(*addr)
            {
                tcp_candidates.push((info.clone(), *addr));
            }
        }

        if tcp_candidates.is_empty() {
            return Err(last_server_rejection
                .or(last_udp_err)
                .unwrap_or_else(|| anyhow::anyhow!("Kết nối máy chủ VoIP thất bại")));
        }

        let mut last_tcp_err: Option<anyhow::Error> = None;
        for (info, addr) in &tcp_candidates {
            match try_tcp_init_zrtp(*addr, &req_bytes).await {
                Ok((tx, rx, token)) => {
                    let handle = Arc::new(ZrtpRelayHandle::new(
                        user_id,
                        token,
                        call_id,
                        session_id,
                        info.clone(),
                        *addr,
                        true,
                        RelaySendTransport::Tcp(tx),
                    ));
                    tracing::info!(
                        addr = %addr,
                        rtp_addr = %info.rtp_addr,
                        is_tcp = true,
                        token,
                        is_caller,
                        is_group,
                        "Connected ZRTC relay session"
                    );
                    return Ok(Self {
                        handle,
                        recv_transport: RelayRecvTransport::Tcp(rx),
                    });
                }
                Err(err) => {
                    tracing::warn!(addr = %addr, error = %err, "TCP InitZRTP failed");
                    last_tcp_err = Some(err);
                }
            }
        }

        Err(last_tcp_err
            .or(last_server_rejection)
            .or(last_udp_err)
            .unwrap_or_else(|| anyhow::anyhow!("Kết nối máy chủ VoIP thất bại")))
    }

    /// Receives and decodes the next ZRTC packet from the relay.
    pub async fn recv_packet(&mut self) -> anyhow::Result<ZrtpPacket> {
        match &mut self.recv_transport {
            RelayRecvTransport::Udp(sock, buf) => loop {
                let n = sock.recv(buf).await?;
                match ZrtpPacket::decode(&buf[..n]) {
                    Ok(pkt) => return Ok(pkt),
                    Err(err) => {
                        tracing::debug!(bytes = n, error = %err, "Ignoring malformed UDP ZRTC packet");
                    }
                }
            },
            RelayRecvTransport::Tcp(rx) => rx
                .recv()
                .await
                .ok_or_else(|| anyhow::anyhow!("Kết nối ZRTC TCP đã đóng")),
        }
    }

    /// Sends a ZRTC `EndCallReq` packet cleanly.
    pub async fn send_end_call(&self) -> anyhow::Result<()> {
        self.handle.send_end_call().await
    }
}

async fn resolve_server_socket_addr(info: &ZrtpRelayServerInfo) -> Option<SocketAddr> {
    let raw = info.rtp_addr.trim();
    if let Ok(addr) = raw.parse::<SocketAddr>() {
        return Some(addr);
    }
    if !raw.is_empty()
        && let Ok(mut addrs) = tokio::net::lookup_host(raw).await
        && let Some(addr) = addrs.next()
    {
        return Some(addr);
    }
    let v6 = info.rtp_ipv6.trim();
    if !v6.is_empty() {
        if let Ok(addr) = v6.parse::<SocketAddr>() {
            return Some(addr);
        }
        if let Ok(mut addrs) = tokio::net::lookup_host(v6).await {
            return addrs.next();
        }
    }
    None
}

async fn resolve_candidates_in_order(
    servers: &[ZrtpRelayServerInfo],
) -> Vec<(ZrtpRelayServerInfo, SocketAddr)> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for srv in servers {
        if let Some(addr) = resolve_server_socket_addr(srv).await
            && seen.insert(addr)
        {
            out.push((srv.clone(), addr));
        }
    }
    out
}

async fn probe_candidates_by_echo(
    servers: &[ZrtpRelayServerInfo],
) -> Vec<(ZrtpRelayServerInfo, SocketAddr)> {
    let resolved = resolve_candidates_in_order(servers).await;
    if resolved.is_empty() {
        return resolved;
    }

    let mut handles = Vec::with_capacity(resolved.len());
    for (idx, (info, addr)) in resolved.iter().cloned().enumerate() {
        handles.push(tokio::spawn(async move {
            let bind_addr: SocketAddr = if addr.is_ipv6() {
                "[::]:0".parse().expect("valid ipv6 bind")
            } else {
                "0.0.0.0:0".parse().expect("valid ipv4 bind")
            };
            let Ok(sock) = UdpSocket::bind(bind_addr).await else {
                return (idx, info, addr, None);
            };
            if sock.connect(addr).await.is_err() {
                return (idx, info, addr, None);
            }
            let seq = ECHO_SEQ.fetch_add(1, Ordering::Relaxed);
            let ts_ascii = Utc::now().timestamp_millis().to_string();
            let pkt = ZrtpPacket::Echo {
                seq,
                timestamp_ascii: ts_ascii,
            };
            let Ok(encoded) = pkt.encode() else {
                return (idx, info, addr, None);
            };
            let started = Instant::now();
            if sock.send(&encoded).await.is_err() {
                return (idx, info, addr, None);
            }
            let mut buf = [0u8; 512];
            let deadline = tokio::time::Instant::now() + ECHO_PROBE_TIMEOUT;
            let rtt = loop {
                let now = tokio::time::Instant::now();
                if now >= deadline {
                    break None;
                }
                let rem = deadline.saturating_duration_since(now);
                match tokio::time::timeout(rem, sock.recv(&mut buf)).await {
                    Ok(Ok(n)) => {
                        if let Ok(ZrtpPacket::Echo { .. }) = ZrtpPacket::decode(&buf[..n]) {
                            break Some(started.elapsed());
                        }
                    }
                    _ => break None,
                }
            };
            (idx, info, addr, rtt)
        }));
    }

    let mut probed = Vec::with_capacity(handles.len());
    for h in handles {
        if let Ok(item) = h.await {
            probed.push(item);
        }
    }
    probed.sort_by_key(|(idx, _, _, rtt)| match rtt {
        Some(d) => (0u8, d.as_micros(), *idx),
        None => (1u8, u128::MAX, *idx),
    });
    probed
        .into_iter()
        .map(|(_, info, addr, _)| (info, addr))
        .collect()
}

enum UdpInitError {
    ServerRejected(i32),
    Transport(anyhow::Error),
}

async fn try_udp_init_zrtp(
    addr: SocketAddr,
    req_bytes: &[u8],
) -> std::result::Result<(UdpSocket, u32), UdpInitError> {
    let bind_addr: SocketAddr = if addr.is_ipv6() {
        SocketAddr::from(([0u16; 8], 0))
    } else {
        SocketAddr::from(([0u8; 4], 0))
    };
    let sock = UdpSocket::bind(bind_addr)
        .await
        .map_err(|e| UdpInitError::Transport(e.into()))?;
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawSocket;
        use windows::Win32::Networking::WinSock::{
            SO_RCVBUF, SO_SNDBUF, SOCKET, SOL_SOCKET, setsockopt,
        };
        let raw = SOCKET(sock.as_raw_socket() as usize);
        let buf_bytes = UDP_SOCKET_BUFFER_BYTES.to_ne_bytes();
        let _ = unsafe { setsockopt(raw, SOL_SOCKET, SO_RCVBUF, Some(&buf_bytes)) };
        let _ = unsafe { setsockopt(raw, SOL_SOCKET, SO_SNDBUF, Some(&buf_bytes)) };
    }
    sock.connect(addr)
        .await
        .map_err(|e| UdpInitError::Transport(e.into()))?;
    let mut buf = [0u8; MAX_UDP_DATAGRAM_LEN];

    for _attempt in 0..INIT_ZRTP_ATTEMPTS {
        sock.send(req_bytes)
            .await
            .map_err(|e| UdpInitError::Transport(e.into()))?;
        let deadline = tokio::time::Instant::now() + INIT_ZRTP_RETRY_DELAY;
        loop {
            let now = tokio::time::Instant::now();
            if now >= deadline {
                break;
            }
            let rem = deadline.saturating_duration_since(now);
            match tokio::time::timeout(rem, sock.recv(&mut buf)).await {
                Ok(Ok(n)) => {
                    if let Ok(ZrtpPacket::InitZrtpResp {
                        res_code, token, ..
                    }) = ZrtpPacket::decode(&buf[..n])
                    {
                        if res_code == 0 {
                            return Ok((sock, token));
                        }
                        return Err(UdpInitError::ServerRejected(res_code));
                    }
                }
                Ok(Err(err)) => return Err(UdpInitError::Transport(err.into())),
                Err(_) => break,
            }
        }
    }

    Err(UdpInitError::Transport(anyhow::anyhow!(
        "InitZRTP UDP timed out after {INIT_ZRTP_ATTEMPTS} retries"
    )))
}

async fn try_tcp_init_zrtp(
    addr: SocketAddr,
    req_bytes: &[u8],
) -> anyhow::Result<(mpsc::Sender<Vec<u8>>, mpsc::Receiver<ZrtpPacket>, u32)> {
    let stream = tokio::time::timeout(Duration::from_secs(2), TcpStream::connect(addr)).await??;
    let _ = stream.set_nodelay(true);
    let (mut rd, mut wr) = stream.into_split();

    let framed_req = encode_tcp_frame(req_bytes)?;
    wr.write_all(&framed_req).await?;

    let mut decoder = TcpFrameDecoder::new();
    let mut chunk = [0u8; 4096];
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    let mut pending_packets = VecDeque::new();
    let token = loop {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            anyhow::bail!("InitZRTP TCP timed out");
        }
        let rem = deadline.saturating_duration_since(now);
        let n = tokio::time::timeout(rem, rd.read(&mut chunk)).await??;
        if n == 0 {
            anyhow::bail!("ZRTC TCP closed before InitZrtpResp");
        }
        let frames = decoder.decode_frames(&chunk[..n])?;
        let mut found_token = None;
        for frame in frames {
            if let Ok(pkt) = ZrtpPacket::decode(&frame) {
                match pkt {
                    ZrtpPacket::InitZrtpResp {
                        res_code, token, ..
                    } if found_token.is_none() => {
                        if res_code == 0 {
                            found_token = Some(token);
                        } else {
                            anyhow::bail!("InitZRTP TCP rejected with code {res_code}");
                        }
                    }
                    other => pending_packets.push_back(other),
                }
            }
        }
        if let Some(tok) = found_token {
            break tok;
        }
    };

    let (tx_out, mut rx_out) = mpsc::channel::<Vec<u8>>(256);
    tokio::spawn(async move {
        while let Some(framed) = rx_out.recv().await {
            if wr.write_all(&framed).await.is_err() {
                break;
            }
        }
        let _ = wr.shutdown().await;
    });

    let (tx_in, rx_in) = mpsc::channel::<ZrtpPacket>(256);
    tokio::spawn(async move {
        while let Some(pkt) = pending_packets.pop_front() {
            if tx_in.send(pkt).await.is_err() {
                return;
            }
        }
        let mut read_buf = [0u8; 4096];
        loop {
            match rd.read(&mut read_buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let Ok(frames) = decoder.decode_frames(&read_buf[..n]) else {
                        break;
                    };
                    for frame in frames {
                        if let Ok(pkt) = ZrtpPacket::decode(&frame)
                            && tx_in.send(pkt).await.is_err()
                        {
                            return;
                        }
                    }
                }
            }
        }
    });

    Ok((tx_out, rx_in, token))
}

#[derive(Debug, Clone)]
enum WsVoipSignal {
    Ringback,
    Answer(serde_json::Value),
    AnswerAck,
    Terminate(String),
}

#[derive(Debug, Clone)]
struct AudioInputSettings {
    mic_device_id: Option<u32>,
    video_device_name: Option<String>,
    noise_gate: Arc<AtomicBool>,
    auto_gain: Arc<AtomicBool>,
    mic_rev: Arc<AtomicU64>,
    video_rev: Arc<AtomicU64>,
}

struct SentVideoPacketCache {
    capacity: usize,
    order: VecDeque<u16>,
    packets: HashMap<u16, Vec<u8>>,
}

impl SentVideoPacketCache {
    fn new(capacity: usize) -> Self {
        Self {
            capacity,
            order: VecDeque::with_capacity(capacity),
            packets: HashMap::with_capacity(capacity),
        }
    }

    fn insert(&mut self, seq: u16, protected: Vec<u8>) {
        if self.capacity == 0 {
            return;
        }
        if let std::collections::hash_map::Entry::Occupied(mut e) = self.packets.entry(seq) {
            e.insert(protected);
            return;
        }
        while self.order.len() >= self.capacity {
            if let Some(oldest) = self.order.pop_front() {
                self.packets.remove(&oldest);
            }
        }
        self.order.push_back(seq);
        self.packets.insert(seq, protected);
    }

    fn get(&self, seq: u16) -> Option<&[u8]> {
        self.packets.get(&seq).map(Vec::as_slice)
    }
}

#[derive(Clone)]
struct VideoTxSessionState {
    rtp_srtp: Arc<Mutex<SrtpContext>>,
    rtcp_srtp: Arc<Mutex<SrtpContext>>,
    seq: Arc<AtomicU32>,
    rtp_ts_offset: u32,
    base_instant: Instant,
    sent_cache: Arc<Mutex<SentVideoPacketCache>>,
    target_bitrate_bps: Arc<AtomicU32>,
    last_peer_pli_at: Arc<Mutex<Option<Instant>>>,
    tx_packets: Arc<AtomicU32>,
    tx_octets: Arc<AtomicU32>,
    h264_pt: u8,
    cname: String,
    max_bitrate_bps: u32,
    max_width: Option<u32>,
    max_height: Option<u32>,
    max_fps: Option<u32>,
}

enum VideoDecMsg {
    Frame {
        ssrc: u32,
        annex_b: Vec<u8>,
        rtp_ts: u32,
        rotation_deg: u16,
        epoch: u64,
        playout_delay_ms: u32,
    },
    Flush {
        ssrc: u32,
    },
    Remove {
        ssrc: u32,
    },
}

struct VideoTxControl {
    stop_flag: Arc<AtomicBool>,
    force_keyframe: Arc<AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl VideoTxControl {
    fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }

    fn stop_async(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        if let Some(handle) = self.worker.take() {
            std::thread::spawn(move || {
                let _ = handle.join();
            });
        }
    }
}

impl Drop for VideoTxControl {
    fn drop(&mut self) {
        self.stop();
    }
}

struct ActiveCallContext {
    call_seq: u64,
    call_id: Mutex<String>,
    call_id_u32: AtomicU32,
    peer_uid: Option<String>,
    group_id: Option<String>,
    host_uid: String,
    peer_name: String,
    peer_avatar: String,
    is_video: AtomicBool,
    is_group: bool,
    is_caller: bool,
    phase: Mutex<VoipCallPhase>,
    connected_at_ms: Mutex<Option<i64>>,
    status_text: Mutex<String>,
    mic_muted: Arc<AtomicBool>,
    speaker_muted: Arc<AtomicBool>,
    camera_enabled: Arc<AtomicBool>,
    remote_camera_enabled: Arc<AtomicBool>,
    remote_camera_epoch: Arc<AtomicU64>,
    cancelled: Arc<AtomicBool>,
    cancel_notify: Arc<Notify>,
    signal_tx: mpsc::UnboundedSender<WsVoipSignal>,
    relay_handle: Mutex<Option<Arc<ZrtpRelayHandle>>>,
    video_tx_state: Mutex<Option<VideoTxSessionState>>,
    local_video_ssrc: u32,
    video_tx: Mutex<Option<VideoTxControl>>,
    media_threads: Mutex<Vec<std::thread::JoinHandle<()>>>,
    echo_ref: Arc<Mutex<VecDeque<f32>>>,
}

impl ActiveCallContext {
    fn current_call_id(&self) -> String {
        self.call_id
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    fn current_phase(&self) -> VoipCallPhase {
        self.phase
            .lock()
            .map(|g| *g)
            .unwrap_or(VoipCallPhase::Idle)
    }

    fn request_stop(&self) {
        self.cancelled.store(true, Ordering::Release);
        self.cancel_notify.notify_waiters();
        let ctrl_opt = self.video_tx.lock().ok().and_then(|mut g| g.take());
        if let Some(mut ctrl) = ctrl_opt {
            ctrl.stop_async();
        }
    }

    fn join_media_threads(&self) {
        let ctrl_opt = self.video_tx.lock().ok().and_then(|mut g| g.take());
        if let Some(mut ctrl) = ctrl_opt {
            ctrl.stop();
        }
        let handles = if let Ok(mut guard) = self.media_threads.lock() {
            std::mem::take(&mut *guard)
        } else {
            Vec::new()
        };
        let cur_tid = std::thread::current().id();
        for handle in handles {
            if handle.thread().id() != cur_tid {
                let _ = handle.join();
            }
        }
    }
}

struct PendingIncomingOffer {
    call_id: String,
    call_id_u32: u32,
    caller_uid: String,
    zrtc_user_id: u32,
    zrtc_partner_id: i32,
    group_id: Option<String>,
    host_uid: String,
    is_video: bool,
    is_group: bool,
    sess_id: String,
    codec_raw: Option<serde_json::Value>,
    extend_data_raw: Option<serde_json::Value>,
    zrtc_config_raw: Option<serde_json::Value>,
    servers: Vec<ZrtpRelayServerInfo>,
    cancelled: Arc<AtomicBool>,
}

#[derive(Clone)]
enum RuntimeExecutor {
    Existing(tokio::runtime::Handle),
    Owned(Arc<tokio::runtime::Runtime>),
}

impl RuntimeExecutor {
    fn current_or_new() -> Self {
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => Self::Existing(handle),
            Err(_) => {
                let rt = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                    .expect("create fallback tokio runtime for native VoIP");
                Self::Owned(Arc::new(rt))
            }
        }
    }

    fn spawn<F>(&self, fut: F) -> tokio::task::JoinHandle<F::Output>
    where
        F: std::future::Future + Send + 'static,
        F::Output: Send + 'static,
    {
        match self {
            Self::Existing(h) => h.spawn(fut),
            Self::Owned(rt) => rt.spawn(fut),
        }
    }
}

struct NativeVoipInner {
    client: std::sync::RwLock<ZaloClient>,
    db: ZaloDb,
    audio: Arc<AudioEngine>,
    event_tx: mpsc::UnboundedSender<AppEvent>,
    egui_ctx: egui::Context,
    executor: RuntimeExecutor,
    audio_settings: Mutex<AudioInputSettings>,
    active_call: Mutex<Option<Arc<ActiveCallContext>>>,
    pending_incoming: Mutex<Option<Arc<PendingIncomingOffer>>>,
    shutting_down: AtomicBool,
}

impl NativeVoipInner {
    fn client(&self) -> ZaloClient {
        self.client
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

/// Pure-Rust VoIP engine implementing Zalo signaling, ZRTC UDP/TCP relay,
/// RFC 3711 SRTP/SRTCP, Opus/G.711 audio, and Media Foundation H.264 video.
#[derive(Clone)]
pub struct NativeVoipController {
    inner: Arc<NativeVoipInner>,
}

impl NativeVoipController {
    /// Creates a new [`NativeVoipController`] bound to an authenticated [`ZaloClient`], database, and [`AudioEngine`].
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        client: ZaloClient,
        db: ZaloDb,
        audio: Arc<AudioEngine>,
        event_tx: mpsc::UnboundedSender<AppEvent>,
        egui_ctx: egui::Context,
        mic_device_id: Option<u32>,
        video_device_name: Option<String>,
        noise_gate: bool,
        auto_gain: bool,
    ) -> Self {
        let executor = RuntimeExecutor::current_or_new();
        let inner = Arc::new(NativeVoipInner {
            client: std::sync::RwLock::new(client),
            db,
            audio,
            event_tx,
            egui_ctx,
            executor,
            audio_settings: Mutex::new(AudioInputSettings {
                mic_device_id,
                video_device_name: video_device_name.filter(|s| !s.trim().is_empty()),
                noise_gate: Arc::new(AtomicBool::new(noise_gate)),
                auto_gain: Arc::new(AtomicBool::new(auto_gain)),
                mic_rev: Arc::new(AtomicU64::new(1)),
                video_rev: Arc::new(AtomicU64::new(1)),
            }),
            active_call: Mutex::new(None),
            pending_incoming: Mutex::new(None),
            shutting_down: AtomicBool::new(false),
        });
        Self { inner }
    }

    /// Rebinds the authenticated [`ZaloClient`] after reconnect/refresh and clears transient shutdown locks.
    pub fn rebind_client(&self, client: ZaloClient) {
        if let Ok(mut g) = self.inner.client.write() {
            *g = client;
        }
        self.inner.shutting_down.store(false, Ordering::Release);
    }

    /// Returns `true` when an active or connecting call is a group call.
    pub fn is_in_active_group_call(&self) -> bool {
        self.inner
            .active_call
            .lock()
            .ok()
            .is_some_and(|g| g.as_ref().is_some_and(|c| c.is_group))
    }

    /// Cancels and clears any pending incoming call offer without sending signaling.
    pub fn clear_pending_incoming(&self) {
        if let Ok(mut guard) = self.inner.pending_incoming.lock()
            && let Some(pending) = guard.take()
        {
            pending.cancelled.store(true, Ordering::Release);
        }
    }

    /// Updates microphone, camera, and DSP flags, taking effect immediately on any active call.
    pub fn update_audio_input_settings(
        &self,
        mic_device_id: Option<u32>,
        video_device_name: Option<String>,
        noise_gate: bool,
        auto_gain: bool,
    ) {
        let normalized_video = video_device_name.filter(|s| !s.trim().is_empty());
        if let Ok(mut cfg) = self.inner.audio_settings.lock() {
            let mic_changed = cfg.mic_device_id != mic_device_id;
            let video_changed = cfg.video_device_name != normalized_video;
            cfg.mic_device_id = mic_device_id;
            cfg.video_device_name = normalized_video;
            cfg.noise_gate.store(noise_gate, Ordering::Release);
            cfg.auto_gain.store(auto_gain, Ordering::Release);
            if mic_changed {
                cfg.mic_rev.fetch_add(1, Ordering::AcqRel);
            }
            if video_changed {
                cfg.video_rev.fetch_add(1, Ordering::AcqRel);
            }
        }
    }

    /// Returns `true` when an outgoing, connecting, or active call is currently held.
    pub fn is_in_call(&self) -> bool {
        self.inner
            .active_call
            .lock()
            .ok()
            .is_some_and(|g| g.is_some())
    }

    /// Returns the active `call_id`, if any call is currently in progress.
    pub fn active_call_id(&self) -> Option<String> {
        self.inner
            .active_call
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|c| c.current_call_id()))
            .filter(|s| !s.is_empty())
    }

    /// Initiates an outgoing 1:1 voice or video call.
    pub fn start_1v1_call(
        &self,
        peer_uid: String,
        peer_name: String,
        peer_avatar: String,
        is_video: bool,
    ) {
        if self.inner.shutting_down.load(Ordering::Acquire) {
            return;
        }
        let clean_uid = peer_uid.trim().to_string();
        if clean_uid.is_empty() {
            return;
        }
        if self.is_in_call() {
            self.emit_toast("Bạn đang trong một cuộc gọi khác.", true);
            return;
        }

        let (resolved_name, resolved_avatar) =
            resolve_peer_display(&self.inner.db, &clean_uid, &peer_name, &peer_avatar);
        let call_id_u32 = generate_call_id_u32();
        let call_id_str = call_id_u32.to_string();
        let (signal_tx, signal_rx) = mpsc::unbounded_channel();

        let ctx = Arc::new(ActiveCallContext {
            call_seq: CALL_SEQ.fetch_add(1, Ordering::Relaxed),
            call_id: Mutex::new(call_id_str.clone()),
            call_id_u32: AtomicU32::new(call_id_u32),
            peer_uid: Some(clean_uid.clone()),
            group_id: None,
            host_uid: self.inner.client().uid().to_string(),
            peer_name: resolved_name,
            peer_avatar: resolved_avatar,
            is_video: AtomicBool::new(is_video),
            is_group: false,
            is_caller: true,
            phase: Mutex::new(VoipCallPhase::OutgoingDialing),
            connected_at_ms: Mutex::new(None),
            status_text: Mutex::new("Đang kết nối...".to_string()),
            mic_muted: Arc::new(AtomicBool::new(false)),
            speaker_muted: Arc::new(AtomicBool::new(false)),
            camera_enabled: Arc::new(AtomicBool::new(is_video)),
            remote_camera_enabled: Arc::new(AtomicBool::new(false)),
            remote_camera_epoch: Arc::new(AtomicU64::new(0)),
            cancelled: Arc::new(AtomicBool::new(false)),
            cancel_notify: Arc::new(Notify::new()),
            signal_tx,
            relay_handle: Mutex::new(None),
            video_tx_state: Mutex::new(None),
            local_video_ssrc: generate_random_u32(),
            video_tx: Mutex::new(None),
            media_threads: Mutex::new(Vec::new()),
            echo_ref: Arc::new(Mutex::new(VecDeque::with_capacity(32_768))),
        });

        {
            let Ok(mut guard) = self.inner.active_call.lock() else {
                return;
            };
            if guard.is_some() {
                self.emit_toast("Bạn đang trong một cuộc gọi khác.", true);
                return;
            }
            *guard = Some(Arc::clone(&ctx));
        }

        self.inner.audio.stop_ringtone();
        self.inner.audio.set_voip_playback_muted(false);
        self.inner.audio.start_ringback(RINGBACK_VOLUME);
        self.emit_call_state(&ctx);

        let inner = Arc::clone(&self.inner);
        self.inner.executor.spawn(async move {
            run_outgoing_1v1_call(inner, ctx, clean_uid, signal_rx).await;
        });
    }

    /// Initiates an outgoing group voice or video call.
    pub fn start_group_call(
        &self,
        group_id: String,
        group_name: String,
        peer_avatar: String,
        member_uids: Vec<String>,
        is_video: bool,
    ) {
        if self.inner.shutting_down.load(Ordering::Acquire) {
            return;
        }
        let clean_gid = group_id.trim().to_string();
        if clean_gid.is_empty() {
            return;
        }
        if self.is_in_call() {
            self.emit_toast("Bạn đang trong một cuộc gọi khác.", true);
            return;
        }

        let my_uid_owned = self.inner.client().uid().to_string();
        let my_uid = my_uid_owned.as_str();
        let mut seen = HashSet::new();
        let mut callees: Vec<String> = member_uids
            .into_iter()
            .map(|u| u.trim().to_string())
            .filter(|u| !u.is_empty() && u != my_uid && seen.insert(u.clone()))
            .collect();

        let grp = self.inner.db.get_group(&clean_gid).ok().flatten();
        if callees.is_empty()
            && let Some(ref g) = grp
        {
            for uid in g
                .member_ids
                .iter()
                .cloned()
                .chain(g.members.iter().map(|m| m.uid.clone()))
            {
                let clean = uid.trim().to_string();
                if !clean.is_empty() && clean != my_uid && seen.insert(clean.clone()) {
                    callees.push(clean);
                }
            }
        }
        if callees.is_empty() {
            self.emit_toast("Không tìm thấy thành viên nhóm để bắt đầu cuộc gọi.", true);
            return;
        }
        callees.truncate(32);

        let resolved_name = if !group_name.trim().is_empty() {
            group_name.trim().to_string()
        } else if let Some(ref g) = grp
            && !g.name.trim().is_empty()
        {
            g.name.clone()
        } else {
            clean_gid.clone()
        };
        let resolved_avatar = if !peer_avatar.trim().is_empty() {
            peer_avatar.trim().to_string()
        } else {
            grp.map(|g| g.avatar).unwrap_or_default()
        };

        let call_id_u32 = generate_call_id_u32();
        let call_id_str = call_id_u32.to_string();
        let (signal_tx, signal_rx) = mpsc::unbounded_channel();

        let ctx = Arc::new(ActiveCallContext {
            call_seq: CALL_SEQ.fetch_add(1, Ordering::Relaxed),
            call_id: Mutex::new(call_id_str),
            call_id_u32: AtomicU32::new(call_id_u32),
            peer_uid: None,
            group_id: Some(clean_gid.clone()),
            host_uid: my_uid.to_string(),
            peer_name: resolved_name,
            peer_avatar: resolved_avatar,
            is_video: AtomicBool::new(is_video),
            is_group: true,
            is_caller: true,
            phase: Mutex::new(VoipCallPhase::OutgoingDialing),
            connected_at_ms: Mutex::new(None),
            status_text: Mutex::new("Đang gọi nhóm...".to_string()),
            mic_muted: Arc::new(AtomicBool::new(false)),
            speaker_muted: Arc::new(AtomicBool::new(false)),
            camera_enabled: Arc::new(AtomicBool::new(is_video)),
            remote_camera_enabled: Arc::new(AtomicBool::new(false)),
            remote_camera_epoch: Arc::new(AtomicU64::new(0)),
            cancelled: Arc::new(AtomicBool::new(false)),
            cancel_notify: Arc::new(Notify::new()),
            signal_tx,
            relay_handle: Mutex::new(None),
            video_tx_state: Mutex::new(None),
            local_video_ssrc: generate_random_u32(),
            video_tx: Mutex::new(None),
            media_threads: Mutex::new(Vec::new()),
            echo_ref: Arc::new(Mutex::new(VecDeque::with_capacity(32_768))),
        });

        {
            let Ok(mut guard) = self.inner.active_call.lock() else {
                return;
            };
            if guard.is_some() {
                self.emit_toast("Bạn đang trong một cuộc gọi khác.", true);
                return;
            }
            *guard = Some(Arc::clone(&ctx));
        }

        self.inner.audio.stop_ringtone();
        self.inner.audio.set_voip_playback_muted(false);
        self.inner.audio.start_ringback(RINGBACK_VOLUME);
        self.emit_call_state(&ctx);

        let inner = Arc::clone(&self.inner);
        self.inner.executor.spawn(async move {
            run_outgoing_group_call(inner, ctx, clean_gid, callees, signal_rx).await;
        });
    }

    /// Processes a raw incoming WebSocket VoIP signaling frame (`cmd = 601/603/604`).
    pub fn handle_ws_voip_raw(&self, raw: &serde_json::Value) {
        if self.inner.shutting_down.load(Ordering::Acquire) {
            return;
        }
        let raw_ts_ms = extract_voip_raw_ts_ms(raw);
        let now_ms = Utc::now().timestamp_millis();
        if raw_ts_ms > 0 && now_ms.saturating_sub(raw_ts_ms) >= INCOMING_OFFER_MAX_AGE_MS {
            tracing::warn!(
                ts_ms = raw_ts_ms,
                age_ms = now_ms.saturating_sub(raw_ts_ms),
                "Discarding stale incoming VoIP WS frame"
            );
            return;
        }

        let data_owned = parse_nested_json_value(raw.get("data"));
        let data = data_owned.as_ref().unwrap_or(raw);
        let params = unwrap_params_obj(data, raw);

        let act = opt_non_empty(pick_str(
            &[Some(data), Some(raw)],
            &["act", "action", "type"],
        ))
        .unwrap_or_else(|| pick_str(&[params.as_ref()], &["act", "action"]))
        .to_ascii_lowercase();
        let call_id = opt_non_empty(pick_str(
            &[params.as_ref()],
            &["id", "callId", "call_id"],
        ))
        .unwrap_or_else(|| pick_str(&[Some(data), Some(raw)], &["callId", "call_id"]));
        let my_uid_owned = self.inner.client().uid().to_string();
        let my_uid = my_uid_owned.as_str();

        if is_voip_incoming_offer_act(&act) {
            let caller_uid = pick_str(
                &[Some(data), Some(raw), params.as_ref()],
                &["uidN", "callerId", "callerUid", "fromUid", "uid", "userId"],
            );
            if !caller_uid.is_empty() && caller_uid == my_uid {
                return;
            }
            let group_id = opt_non_empty(pick_str(
                &[Some(data), Some(raw), params.as_ref()],
                &["gid", "groupId", "group_id", "grid"],
            ));
            let is_group = group_id.is_some()
                || act.starts_with("group_")
                || matches!(
                    pick_i64(
                        &[Some(data), params.as_ref(), Some(raw)],
                        &["callType", "call_type"],
                    ),
                    Some(5 | 6)
                );
            let offer_sources = [params.as_ref(), Some(data), Some(raw)];
            let is_video = detect_voip_is_video(&offer_sources);

            if let Ok(active_guard) = self.inner.active_call.lock()
                && let Some(active) = active_guard.as_ref()
            {
                if active.current_call_id() != call_id && !call_id.is_empty() {
                    let client = self.inner.client();
                    let cid = call_id;
                    let uid = caller_uid;
                    let gid = group_id;
                    self.inner.executor.spawn(async move {
                        if let Some(g) = gid {
                            if let Err(err) = client
                                .send_voip_ipc_signal(
                                    12436,
                                    &serde_json::json!({
                                        "groupId": g,
                                        "callerId": uid,
                                        "callId": cid,
                                        "status": 1,
                                    }),
                                )
                                .await
                            {
                                tracing::warn!(call_id = %cid, error = %err, "VoIP 12436 busy signal failed");
                            }
                        } else if !uid.is_empty()
                            && let Err(err) = client
                                .send_voip_ipc_signal(
                                    402,
                                    &serde_json::json!({
                                        "callerId": uid,
                                        "callId": cid,
                                        "status": 1,
                                    }),
                                )
                                .await
                        {
                            tracing::warn!(call_id = %cid, error = %err, "VoIP 402 busy signal failed");
                        }
                    });
                }
                return;
            }

            if call_id.is_empty() {
                tracing::warn!(act = %act, caller_uid = %caller_uid, "Ignoring incoming VoIP offer with empty callId");
                return;
            }

            let call_id_u32 = call_id
                .parse::<u32>()
                .unwrap_or_else(|_| generate_call_id_u32());
            let zrtc_user_id = pick_u32(
                &[Some(data), params.as_ref(), Some(raw)],
                &["uidTo", "toId"],
            )
            .or_else(|| {
                pick_u32(
                    &[Some(data), params.as_ref(), Some(raw)],
                    &["userId", "user_id"],
                )
            })
            .unwrap_or_else(|| my_uid.trim().parse::<u32>().unwrap_or(0));
            let zrtc_partner_id = pick_zrtc_i32(
                &[Some(data), params.as_ref(), Some(raw)],
                &["uidFrom", "fromId"],
            )
            .unwrap_or_else(|| parse_zrtc_i32_str(&caller_uid).unwrap_or(-1));
            let sess_id = pick_str(
                &offer_sources,
                &["sessId", "session", "session_id", "sessionId"],
            );
            let (mut servers, sig_cfg) = parse_servers_and_config(&offer_sources);
            if servers.is_empty() && sig_cfg.tcp_servers.is_empty() {
                tracing::warn!(call_id = %call_id, "Incoming offer missing relay servers; using fallback");
                servers.push(ZrtpRelayServerInfo::default());
            }
            let host_uid = opt_non_empty(pick_str(
                &offer_sources,
                &["hostCall", "host_call", "callerId"],
            ))
            .unwrap_or_else(|| caller_uid.clone());
            let codec_raw = pick_sources_val(&offer_sources, &["codec"]).cloned();
            let extend_data_raw = pick_sources_val(&offer_sources, &["extendData"]).cloned();
            let zrtc_config_raw =
                pick_sources_val(&offer_sources, &["zrtc_config", "zrtcConfig"]).cloned();

            let first_server = servers
                .first()
                .map(|s| s.rtp_addr.as_str())
                .or_else(|| sig_cfg.tcp_servers.first().map(|s| s.rtp_addr.as_str()))
                .unwrap_or("");
            tracing::info!(
                act = %act,
                call_id = %call_id,
                caller_uid = %caller_uid,
                zrtc_user_id,
                zrtc_partner_id,
                is_video,
                is_group,
                sess_id_len = sess_id.len(),
                servers_len = servers.len(),
                tcp_servers_len = sig_cfg.tcp_servers.len(),
                first_server = %first_server,
                srtp_mode = sig_cfg.srtp_mode,
                srtcp = sig_cfg.srtcp,
                force_tcp = sig_cfg.force_tcp,
                p2p = sig_cfg.p2p,
                "Received incoming VoIP offer"
            );

            let offer = Arc::new(PendingIncomingOffer {
                call_id: call_id.clone(),
                call_id_u32,
                caller_uid: caller_uid.clone(),
                zrtc_user_id,
                zrtc_partner_id,
                group_id: group_id.clone(),
                host_uid,
                is_video,
                is_group,
                sess_id,
                codec_raw,
                extend_data_raw,
                zrtc_config_raw,
                servers,
                cancelled: Arc::new(AtomicBool::new(false)),
            });

            if let Ok(mut pending_guard) = self.inner.pending_incoming.lock() {
                if pending_guard
                    .as_ref()
                    .is_some_and(|prev| prev.call_id == offer.call_id)
                {
                    return;
                }
                if let Some(prev) = pending_guard.take() {
                    prev.cancelled.store(true, Ordering::Release);
                }
                *pending_guard = Some(Arc::clone(&offer));
            }

            let client = self.inner.client();
            let offer_bg = Arc::clone(&offer);
            self.inner.executor.spawn(async move {
                if offer_bg.cancelled.load(Ordering::Acquire) {
                    return;
                }
                if is_group {
                    if let Some(ref gid) = group_id
                        && let Err(err) = client
                            .send_voip_ipc_signal(
                                12439,
                                &serde_json::json!({
                                    "groupId": gid,
                                    "callId": call_id,
                                    "hostCall": offer_bg.host_uid,
                                    "status": 0,
                                }),
                            )
                            .await
                    {
                        tracing::warn!(call_id = %call_id, error = %err, "VoIP 12439 group ringring failed");
                    }
                } else if !caller_uid.is_empty()
                    && let Err(err) = client
                        .send_voip_ipc_signal(
                            407,
                            &serde_json::json!({
                                "callerId": caller_uid,
                                "callId": call_id,
                                "status": 0,
                            }),
                        )
                        .await
                {
                    tracing::warn!(call_id = %call_id, error = %err, "VoIP 407 ringring failed");
                }
            });
            return;
        }

        if is_voip_ringback_act(&act) {
            if let Ok(guard) = self.inner.active_call.lock()
                && let Some(active) = guard.as_ref()
                && voip_active_call_matches(&active.current_call_id(), &call_id)
            {
                let _ = active.signal_tx.send(WsVoipSignal::Ringback);
            }
            return;
        }

        if act == "answer_ack" || act == "answerack" {
            if let Ok(guard) = self.inner.active_call.lock()
                && let Some(active) = guard.as_ref()
                && voip_active_call_matches(&active.current_call_id(), &call_id)
            {
                let _ = active.signal_tx.send(WsVoipSignal::AnswerAck);
            }
            return;
        }

        if is_voip_answered_act(&act) {
            if let Ok(guard) = self.inner.active_call.lock()
                && let Some(active) = guard.as_ref()
                && voip_active_call_matches(&active.current_call_id(), &call_id)
            {
                let _ = active.signal_tx.send(WsVoipSignal::Answer(raw.clone()));
            } else if let Ok(mut pending_guard) = self.inner.pending_incoming.lock()
                && let Some(pending) = pending_guard.as_ref()
                && !call_id.is_empty()
                && pending.call_id == call_id
            {
                let p = pending_guard.take().expect("checked");
                p.cancelled.store(true, Ordering::Release);
                self.inner.audio.stop_ringtone();
                let _ = self.inner.event_tx.send(AppEvent::VoipCallEnded {
                    call_id: p.call_id.clone(),
                });
                self.inner.egui_ctx.request_repaint();
            }
            return;
        }

        if matches!(
            act.as_str(),
            "onoff_camera" | "conf" | "config" | "group_state" | "group_notify"
        ) {
            if let Ok(guard) = self.inner.active_call.lock()
                && let Some(active) = guard.as_ref()
                && voip_active_call_matches(&active.current_call_id(), &call_id)
                && let Some(vid_on) =
                    parse_remote_video_state(&act, &[params.as_ref(), Some(data), Some(raw)])
            {
                if !vid_on {
                    active.remote_camera_epoch.fetch_add(1, Ordering::AcqRel);
                }
                let prev = active
                    .remote_camera_enabled
                    .swap(vid_on, Ordering::AcqRel);
                if prev != vid_on {
                    self.emit_call_state(active);
                }
            }
            return;
        }

        if is_voip_terminal_act(&act) {
            let mut cleared_pending = false;
            if let Ok(mut pending_guard) = self.inner.pending_incoming.lock()
                && pending_guard
                    .as_ref()
                    .is_some_and(|p| !call_id.is_empty() && p.call_id == call_id)
                && let Some(p) = pending_guard.take()
            {
                p.cancelled.store(true, Ordering::Release);
                cleared_pending = true;
                self.inner.audio.stop_ringtone();
                let _ = self.inner.event_tx.send(AppEvent::VoipCallEnded {
                    call_id: p.call_id.clone(),
                });
            }

            if let Ok(guard) = self.inner.active_call.lock()
                && let Some(active) = guard.as_ref()
                && voip_active_call_matches(&active.current_call_id(), &call_id)
            {
                let should_terminate_group = !active.is_group
                    || matches!(
                        act.as_str(),
                        "group_end"
                            | "group_ended"
                            | "group_end_call"
                            | "group_finish"
                            | "group_finished"
                            | "group_hangup"
                            | "end"
                            | "ended"
                            | "end_call"
                            | "finish"
                            | "finished"
                            | "hangup"
                            | "bye"
                    );
                if should_terminate_group {
                    let reason = match act.as_str() {
                        "busy" => "Người nhận đang bận.",
                        "reject" | "rejected" | "decline" | "declined" => "Cuộc gọi bị từ chối.",
                        "miss" | "missed" | "timeout" | "group_timeout" => "Không có phản hồi.",
                        _ => "",
                    };
                    let _ = active
                        .signal_tx
                        .send(WsVoipSignal::Terminate(reason.to_string()));
                    if matches!(
                        active.current_phase(),
                        VoipCallPhase::Active
                            | VoipCallPhase::Connecting
                            | VoipCallPhase::Reconnecting
                    ) {
                        let inner = Arc::clone(&self.inner);
                        let seq = active.call_seq;
                        let r = reason.to_string();
                        self.inner.executor.spawn(async move {
                            teardown_active_call(&inner, seq, r, false).await;
                        });
                    }
                }
            }
            if cleared_pending {
                self.inner.egui_ctx.request_repaint();
            }
        }
    }

    /// Accepts an incoming 1:1 or group call, completing `InitZRTP` and `402`/`12436` answer.
    #[allow(clippy::too_many_arguments)]
    pub fn accept_incoming_call(
        &self,
        call_id: String,
        caller_uid: String,
        caller_name: String,
        caller_avatar: String,
        is_video: bool,
        is_group: bool,
        group_id: Option<String>,
    ) {
        if self.inner.shutting_down.load(Ordering::Acquire) {
            return;
        }

        let Ok(mut active_guard) = self.inner.active_call.lock() else {
            return;
        };
        if active_guard.is_some() {
            drop(active_guard);
            self.emit_toast("Bạn đang trong một cuộc gọi khác.", true);
            return;
        }

        let clean_call_id_arg = call_id.trim().to_string();
        let pending_opt = self.inner.pending_incoming.lock().ok().and_then(|mut g| {
            let matches = g.as_ref().is_some_and(|p| {
                clean_call_id_arg.is_empty() || p.call_id == clean_call_id_arg
            });
            if matches { g.take() } else { None }
        });

        let clean_call_id = if !clean_call_id_arg.is_empty() {
            clean_call_id_arg
        } else if let Some(ref p) = pending_opt {
            p.call_id.clone()
        } else {
            return;
        };

        let clean_caller = if !caller_uid.trim().is_empty() {
            caller_uid.trim().to_string()
        } else if let Some(ref p) = pending_opt {
            p.caller_uid.clone()
        } else {
            String::new()
        };

        let clean_gid = group_id
            .and_then(opt_non_empty)
            .or_else(|| pending_opt.as_ref().and_then(|p| p.group_id.clone()));
        let effective_is_group = is_group
            || clean_gid.is_some()
            || pending_opt.as_ref().is_some_and(|p| p.is_group);
        let effective_is_video = is_video
            || pending_opt.as_ref().is_some_and(|p| p.is_video);

        let (resolved_name, resolved_avatar) = if effective_is_group {
            let gid_ref = clean_gid.as_deref().unwrap_or("");
            let grp = (!gid_ref.is_empty())
                .then(|| self.inner.db.get_group(gid_ref).ok().flatten())
                .flatten();
            let name = if !caller_name.trim().is_empty() {
                caller_name.trim().to_string()
            } else if let Some(ref g) = grp
                && !g.name.trim().is_empty()
            {
                g.name.clone()
            } else {
                gid_ref.to_string()
            };
            let avatar = if !caller_avatar.trim().is_empty() {
                caller_avatar.trim().to_string()
            } else {
                grp.map(|g| g.avatar).unwrap_or_default()
            };
            (name, avatar)
        } else {
            resolve_peer_display(&self.inner.db, &clean_caller, &caller_name, &caller_avatar)
        };

        let call_id_u32 = clean_call_id
            .parse::<u32>()
            .unwrap_or_else(|_| pending_opt.as_ref().map_or_else(generate_call_id_u32, |p| p.call_id_u32));
        let (signal_tx, signal_rx) = mpsc::unbounded_channel();

        let host_uid = pending_opt
            .as_ref()
            .map(|p| p.host_uid.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| clean_caller.clone());

        let ctx = Arc::new(ActiveCallContext {
            call_seq: CALL_SEQ.fetch_add(1, Ordering::Relaxed),
            call_id: Mutex::new(clean_call_id.clone()),
            call_id_u32: AtomicU32::new(call_id_u32),
            peer_uid: (!clean_caller.is_empty()).then_some(clean_caller.clone()),
            group_id: clean_gid.clone(),
            host_uid,
            peer_name: resolved_name,
            peer_avatar: resolved_avatar,
            is_video: AtomicBool::new(effective_is_video),
            is_group: effective_is_group,
            is_caller: false,
            phase: Mutex::new(VoipCallPhase::Connecting),
            connected_at_ms: Mutex::new(None),
            status_text: Mutex::new("Đang kết nối...".to_string()),
            mic_muted: Arc::new(AtomicBool::new(false)),
            speaker_muted: Arc::new(AtomicBool::new(false)),
            camera_enabled: Arc::new(AtomicBool::new(effective_is_video)),
            remote_camera_enabled: Arc::new(AtomicBool::new(effective_is_video)),
            remote_camera_epoch: Arc::new(AtomicU64::new(0)),
            cancelled: Arc::new(AtomicBool::new(false)),
            cancel_notify: Arc::new(Notify::new()),
            signal_tx,
            relay_handle: Mutex::new(None),
            video_tx_state: Mutex::new(None),
            local_video_ssrc: generate_random_u32(),
            video_tx: Mutex::new(None),
            media_threads: Mutex::new(Vec::new()),
            echo_ref: Arc::new(Mutex::new(VecDeque::with_capacity(32_768))),
        });

        *active_guard = Some(Arc::clone(&ctx));
        drop(active_guard);

        self.inner.audio.stop_ringtone();
        self.inner.audio.stop_ringback();
        self.inner.audio.set_voip_playback_muted(false);
        self.emit_call_state(&ctx);

        let inner = Arc::clone(&self.inner);
        self.inner.executor.spawn(async move {
            run_accept_incoming_call(
                inner,
                ctx,
                pending_opt,
                clean_call_id,
                clean_caller,
                clean_gid,
                effective_is_video,
                effective_is_group,
                signal_rx,
            )
            .await;
        });
    }

    /// Declines an incoming call (`402 status=3` or `12436 status=3`).
    pub fn decline_incoming_call(
        &self,
        uid: String,
        group_id: Option<String>,
        call_id: String,
        _is_video: bool,
    ) {
        self.inner.audio.stop_ringtone();
        let clean_cid = call_id.trim().to_string();
        let clean_uid = uid.trim().to_string();
        let clean_gid = group_id.and_then(opt_non_empty);

        let pending_opt = if let Ok(mut guard) = self.inner.pending_incoming.lock() {
            if guard
                .as_ref()
                .is_some_and(|p| clean_cid.is_empty() || p.call_id == clean_cid)
            {
                let p = guard.take();
                if let Some(ref item) = p {
                    item.cancelled.store(true, Ordering::Release);
                }
                p
            } else {
                None
            }
        } else {
            None
        };

        let inner = Arc::clone(&self.inner);
        self.inner.executor.spawn(async move {
            let (pending_gid, pending_uid, pending_cid) = if let Some(p) = pending_opt {
                (p.group_id.clone(), p.caller_uid.clone(), p.call_id.clone())
            } else {
                (None, String::new(), String::new())
            };
            let effective_gid = clean_gid.or(pending_gid);
            let effective_uid = if !clean_uid.is_empty() {
                clean_uid
            } else {
                pending_uid
            };
            let effective_cid = if !clean_cid.is_empty() {
                clean_cid
            } else {
                pending_cid
            };
            if let Some(gid) = effective_gid {
                if let Err(err) = inner
                    .client()
                    .send_voip_ipc_signal(
                        12436,
                        &serde_json::json!({
                            "groupId": gid,
                            "callerId": effective_uid,
                            "callId": effective_cid,
                            "status": 3,
                        }),
                    )
                    .await
                {
                    tracing::warn!(call_id = %effective_cid, error = %err, "VoIP 12436 decline signal failed");
                }
            } else if !effective_uid.is_empty() && !effective_cid.is_empty()
                && let Err(err) = inner
                    .client()
                    .send_voip_ipc_signal(
                        402,
                        &serde_json::json!({
                            "callerId": effective_uid,
                            "callId": effective_cid,
                            "status": 3,
                        }),
                    )
                    .await
            {
                tracing::warn!(call_id = %effective_cid, error = %err, "VoIP 402 decline signal failed");
            }
            if !effective_cid.is_empty() {
                let _ = inner
                    .event_tx
                    .send(AppEvent::VoipCallEnded { call_id: effective_cid });
                inner.egui_ctx.request_repaint();
            }
        });
    }

    /// Ends the active or outgoing call cleanly, stopping media and notifying the peer/relay.
    pub fn hangup(&self) {
        self.inner.audio.stop_ringtone();
        self.inner.audio.stop_ringback();

        let active_opt = self
            .inner
            .active_call
            .lock()
            .ok()
            .and_then(|mut g| g.take());
        let Some(ctx) = active_opt else {
            self.emit_idle_state();
            return;
        };

        let phase_before = ctx.current_phase();
        let call_id = ctx.current_call_id();
        let connected_at_ms = ctx.connected_at_ms.lock().ok().and_then(|g| *g);
        ctx.request_stop();
        let _ = ctx
            .signal_tx
            .send(WsVoipSignal::Terminate(String::new()));
        self.inner.audio.stop_voip_playback();
        self.emit_idle_state();
        if !call_id.is_empty() {
            let _ = self.inner.event_tx.send(AppEvent::VoipCallEnded {
                call_id: call_id.clone(),
            });
        }

        let inner = Arc::clone(&self.inner);
        self.inner.executor.spawn(async move {
            ctx.join_media_threads();
            let client = inner.client();
            send_hangup_signals(&client, &ctx, phase_before, &call_id, connected_at_ms).await;
        });
    }

    /// Toggles local microphone mute, notifies the peer via `/api/voicecall/conf`, and returns the new muted state.
    pub fn toggle_mic_mute(&self) -> bool {
        let Some(ctx) = self
            .inner
            .active_call
            .lock()
            .ok()
            .and_then(|g| g.clone())
        else {
            return false;
        };
        let new_muted = !ctx.mic_muted.load(Ordering::Acquire);
        ctx.mic_muted.store(new_muted, Ordering::Release);
        self.emit_call_state(&ctx);
        spawn_conf_update(&self.inner, &ctx);
        new_muted
    }

    /// Toggles speaker output mute via [`AudioEngine::set_voip_playback_muted`] and returns the new muted state.
    pub fn toggle_speaker_muted(&self) -> bool {
        let Some(ctx) = self
            .inner
            .active_call
            .lock()
            .ok()
            .and_then(|g| g.clone())
        else {
            return false;
        };
        let new_muted = !ctx.speaker_muted.load(Ordering::Acquire);
        ctx.speaker_muted.store(new_muted, Ordering::Release);
        self.inner.audio.set_voip_playback_muted(new_muted);
        self.emit_call_state(&ctx);
        new_muted
    }

    /// Toggles local camera capture/H.264 transmission live, notifies peer via `12006`, and returns the new camera state.
    pub fn toggle_camera(&self) -> bool {
        let Some(ctx) = self
            .inner
            .active_call
            .lock()
            .ok()
            .and_then(|g| g.clone())
        else {
            return false;
        };
        let target_enabled = !ctx.camera_enabled.load(Ordering::Acquire);
        ctx.camera_enabled.store(target_enabled, Ordering::Release);

        if target_enabled {
            ctx.is_video.store(true, Ordering::Release);
            let relay_opt = ctx.relay_handle.lock().ok().and_then(|g| g.clone());
            let tx_state_opt = ctx.video_tx_state.lock().ok().and_then(|g| g.clone());
            if let (Some(relay), Some(tx_shared)) = (relay_opt, tx_state_opt) {
                let video_dev = self
                    .inner
                    .audio_settings
                    .lock()
                    .ok()
                    .and_then(|s| s.video_device_name.clone());
                match start_video_tx_worker(
                    Arc::clone(&self.inner),
                    Arc::clone(&ctx),
                    relay,
                    tx_shared,
                    video_dev,
                ) {
                    Ok(ctrl) => {
                        let prev = ctx.video_tx.lock().ok().and_then(|mut g| g.replace(ctrl));
                        if let Some(mut old) = prev {
                            old.stop_async();
                        }
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "Failed to start VoIP webcam");
                        ctx.camera_enabled.store(false, Ordering::Release);
                        self.emit_toast("Không thể bật camera trên thiết bị này.", true);
                    }
                }
            }
        } else {
            let prev = ctx.video_tx.lock().ok().and_then(|mut g| g.take());
            if let Some(mut ctrl) = prev {
                ctrl.stop_async();
            }
        }

        let actual = ctx.camera_enabled.load(Ordering::Acquire);
        self.emit_call_state(&ctx);
        spawn_conf_update(&self.inner, &ctx);
        actual
    }

    /// Shuts down the VoIP engine, hanging up any active call and closing pending incoming offers.
    pub fn shutdown(&self) {
        self.inner.shutting_down.store(true, Ordering::Release);
        self.inner.audio.stop_ringtone();
        self.inner.audio.stop_ringback();
        if let Ok(mut guard) = self.inner.pending_incoming.lock()
            && let Some(pending) = guard.take()
        {
            pending.cancelled.store(true, Ordering::Release);
        }
        self.hangup();
    }

    fn emit_call_state(&self, ctx: &ActiveCallContext) {
        emit_call_state_inner(&self.inner, ctx);
    }

    fn emit_idle_state(&self) {
        emit_idle_state_inner(&self.inner);
    }

    fn emit_toast(&self, text: impl Into<String>, is_error: bool) {
        let _ = self.inner.event_tx.send(AppEvent::Toast {
            text: text.into(),
            is_error,
        });
        self.inner.egui_ctx.request_repaint();
    }
}

fn emit_call_state_inner(inner: &NativeVoipInner, ctx: &ActiveCallContext) {
    let phase = ctx.current_phase();
    let status_text = ctx
        .status_text
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();
    let connected_at_ms = ctx.connected_at_ms.lock().ok().and_then(|g| *g);
    let _ = inner.event_tx.send(AppEvent::VoipCallStateChanged {
        phase,
        call_id: opt_non_empty(ctx.current_call_id()),
        peer_uid: ctx.peer_uid.clone(),
        group_id: ctx.group_id.clone(),
        peer_name: ctx.peer_name.clone(),
        peer_avatar: ctx.peer_avatar.clone(),
        is_video: ctx.is_video.load(Ordering::Acquire),
        is_group: ctx.is_group,
        status_text,
        connected_at_ms,
        mic_muted: ctx.mic_muted.load(Ordering::Acquire),
        speaker_muted: ctx.speaker_muted.load(Ordering::Acquire),
        camera_enabled: ctx.camera_enabled.load(Ordering::Acquire),
        remote_camera_enabled: ctx.remote_camera_enabled.load(Ordering::Acquire),
    });
    inner.egui_ctx.request_repaint();
}

fn emit_idle_state_inner(inner: &NativeVoipInner) {
    let _ = inner.event_tx.send(AppEvent::VoipCallStateChanged {
        phase: VoipCallPhase::Idle,
        call_id: None,
        peer_uid: None,
        group_id: None,
        peer_name: String::new(),
        peer_avatar: String::new(),
        is_video: false,
        is_group: false,
        status_text: String::new(),
        connected_at_ms: None,
        mic_muted: false,
        speaker_muted: false,
        camera_enabled: false,
        remote_camera_enabled: false,
    });
    inner.egui_ctx.request_repaint();
}

fn spawn_conf_update(inner: &Arc<NativeVoipInner>, ctx: &Arc<ActiveCallContext>) {
    let client = inner.client();
    let call_id = ctx.current_call_id();
    let is_group = ctx.is_group;
    let host_uid = ctx.host_uid.clone();
    let target_id = ctx
        .peer_uid
        .clone()
        .or_else(|| ctx.group_id.clone())
        .unwrap_or_default();
    let mic_muted = ctx.mic_muted.load(Ordering::Acquire);
    let camera_enabled = ctx.camera_enabled.load(Ordering::Acquire);
    if call_id.is_empty() {
        return;
    }
    inner.executor.spawn(async move {
        if is_group {
            let uid = client.uid().to_string();
            let _ = client
                .send_voip_ipc_signal(
                    12098,
                    &serde_json::json!({
                        "callId": call_id,
                        "hostCall": host_uid,
                        "userId": uid,
                        "callState": 2,
                        "audioState": if mic_muted { 0 } else { 1 },
                        "videoState": if camera_enabled { 1 } else { 0 },
                        "params": "",
                    }),
                )
                .await;
        } else {
            let _ = client
                .send_voip_ipc_signal(
                    12006,
                    &serde_json::json!({
                        "calleeId": target_id,
                        "callId": call_id,
                        "isOnCam": if camera_enabled { 1 } else { 0 },
                        "isOnMic": if mic_muted { 0 } else { 1 },
                        "data": "",
                    }),
                )
                .await;
        }
    });
}

async fn run_outgoing_1v1_call(
    inner: Arc<NativeVoipInner>,
    ctx: Arc<ActiveCallContext>,
    peer_uid: String,
    mut signal_rx: mpsc::UnboundedReceiver<WsVoipSignal>,
) {
    let call_type = VoipCallType::from_flags(false, ctx.is_video.load(Ordering::Acquire)) as i32;
    let init_cid = ctx.current_call_id();

    let resp_401 = match inner
        .client()
        .send_voip_ipc_signal(
            401,
            &serde_json::json!({
                "calleeId": peer_uid,
                "callId": init_cid,
                "typeRequest": call_type,
                "codec": CALLER_CODEC_OFFER_JSON,
            }),
        )
        .await
    {
        Ok(v) => v,
        Err(err) => {
            tracing::warn!(error = %err, "VoIP 401 requestcall failed");
            teardown_active_call(&inner, ctx.call_seq, format!("Không thể thực hiện cuộc gọi: {err}"), true).await;
            return;
        }
    };

    if ctx.cancelled.load(Ordering::Acquire) {
        return;
    }

    let d401 = unwrap_data_obj(&resp_401);
    if let Some(srv_cid) = opt_non_empty(pick_str(
        &[Some(d401), Some(&resp_401)],
        &["id", "callId", "call_id"],
    )) {
        if let Ok(mut g) = ctx.call_id.lock() {
            *g = srv_cid.clone();
        }
        if let Ok(num) = srv_cid.parse::<u32>() {
            ctx.call_id_u32.store(num, Ordering::Release);
        }
    }

    let sess_id = opt_non_empty(pick_str(
        &[Some(d401), Some(&resp_401)],
        &["sessId", "session", "session_id", "sessionId"],
    ))
    .unwrap_or_else(|| {
        format!(
            "zrtc_{:010}_{:013}_{:08x}",
            ctx.call_id_u32.load(Ordering::Acquire),
            Utc::now().timestamp_millis(),
            generate_random_u32()
        )
    });

    let (mut servers, sig_cfg) = parse_servers_and_config(&[Some(d401), Some(&resp_401)]);
    if servers.is_empty() && sig_cfg.tcp_servers.is_empty() {
        tracing::warn!(call_id = %ctx.current_call_id(), "401 response missing relay servers; using fallback");
        servers.push(ZrtpRelayServerInfo::default());
    }

    let my_uid_u32 = pick_u32(
        &[Some(d401), Some(&resp_401)],
        &["fromId", "uidFrom", "userId"],
    )
    .unwrap_or_else(|| inner.client().uid().trim().parse::<u32>().unwrap_or(0));
    let partner_i32 = pick_u32(&[Some(d401), Some(&resp_401)], &["toId", "uidTo"])
        .map(|v| v as i32)
        .or_else(|| pick_i32(&[Some(d401), Some(&resp_401)], &["toId", "uidTo"]))
        .unwrap_or_else(|| parse_zrtc_i32_str(&peer_uid).unwrap_or(-1));
    let call_id_u32 = ctx.call_id_u32.load(Ordering::Acquire);
    let call_id_str = ctx.current_call_id();

    tracing::info!(
        call_id_u32,
        my_uid_u32,
        partner_i32,
        sess_id_len = sess_id.len(),
        servers_len = servers.len(),
        tcp_servers_len = sig_cfg.tcp_servers.len(),
        p2p = sig_cfg.p2p,
        "Initiating outgoing 1:1 ZRTC relay connection"
    );

    let mut relay = match ZrtpRelaySession::connect(
        &servers,
        &sig_cfg.tcp_servers,
        sig_cfg.force_tcp,
        true,
        false,
        my_uid_u32,
        call_id_u32,
        partner_i32,
        sess_id.clone(),
    )
    .await
    {
        Ok(s) => s,
        Err(err) => {
            tracing::warn!(error = %err, "Outgoing 1:1 InitZRTP failed");
            let _ = inner
                .client()
                .send_voip_ipc_signal(
                    405,
                    &serde_json::json!({
                        "callerId": peer_uid,
                        "callId": call_id_str,
                        "callType": call_type,
                        "status": 0,
                    }),
                )
                .await;
            teardown_active_call(&inner, ctx.call_seq, "Không kết nối được máy chủ cuộc gọi.".into(), true).await;
            return;
        }
    };

    if ctx.cancelled.load(Ordering::Acquire) {
        let _ = relay.send_end_call().await;
        return;
    }

    if let Ok(mut rh) = ctx.relay_handle.lock() {
        *rh = Some(relay.handle());
    }

    let extend_str = build_extend_data_json(
        &sig_cfg,
        &relay.server_info(),
        relay.is_tcp(),
        ctx.is_video.load(Ordering::Acquire),
    );

    if let Err(err) = inner
        .client()
        .send_voip_ipc_signal(
            416,
            &serde_json::json!({
                "calleeId": peer_uid,
                "callId": call_id_str,
                "session": sess_id,
                "rtpAddress": relay.server_info().rtp_addr,
                "rtcpAddress": relay.server_info().rtcp_addr,
                "codec": CALLER_CODEC_OFFER_JSON,
                "extendData": extend_str,
            }),
        )
        .await
    {
        tracing::warn!(error = %err, "VoIP 416 request failed");
        let _ = relay.send_end_call().await;
        teardown_active_call(&inner, ctx.call_seq, format!("Không gửi được yêu cầu gọi: {err}"), true).await;
        return;
    }
    tracing::info!(
        call_id = %call_id_str,
        rtp_addr = %relay.server_info().rtp_addr,
        is_tcp = relay.is_tcp(),
        srtp_mode = sig_cfg.srtp_mode,
        srtcp = sig_cfg.srtcp,
        video_h264_pt = sig_cfg.video_h264_pt,
        is_video = ctx.is_video.load(Ordering::Acquire),
        "Sent outgoing VoIP 416 invite"
    );

    let deadline = tokio::time::Instant::now() + OUTGOING_RING_TIMEOUT;
    let mut ring_keepalive_tick = tokio::time::interval(RELAY_KEEPALIVE_INTERVAL);
    ring_keepalive_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut relay_alive = true;

    let answer_raw = loop {
        if ctx.cancelled.load(Ordering::Acquire) {
            if relay_alive {
                let _ = relay.send_end_call().await;
            }
            return;
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            if relay_alive {
                let _ = relay.send_end_call().await;
            }
            let _ = inner
                .client()
                .send_voip_ipc_signal(
                    405,
                    &serde_json::json!({
                        "callerId": peer_uid,
                        "callId": call_id_str,
                        "callType": call_type,
                        "status": 0,
                    }),
                )
                .await;
            teardown_active_call(&inner, ctx.call_seq, "Không có phản hồi từ người nhận.".into(), false).await;
            return;
        }
        let rem = deadline.saturating_duration_since(now);
        tokio::select! {
            _ = ctx.cancel_notify.notified() => {
                if relay_alive {
                    let _ = relay.send_end_call().await;
                }
                return;
            }
            _ = ring_keepalive_tick.tick(), if relay_alive => {
                if let Err(err) = relay.handle().send_relay_ping().await {
                    tracing::debug!(error = %err, "Ringing RelayPing send failed");
                }
            }
            pkt_res = relay.recv_packet(), if relay_alive => {
                match pkt_res {
                    Ok(ZrtpPacket::InCallPingPong { seq, sub_cmd: 11, body, .. }) => {
                        let pong = ZrtpPacket::InCallPingPong {
                            seq,
                            user_id: relay.handle().user_id,
                            token: relay.token(),
                            sub_cmd: 16,
                            body,
                        };
                        let _ = relay.handle().try_send_packet(&pong);
                    }
                    Ok(ZrtpPacket::EndCallReq { .. }) => {
                        tracing::info!(call_id = %call_id_str, "Received ZRTC EndCallReq while ringing");
                        teardown_active_call(&inner, ctx.call_seq, "Cuộc gọi đã kết thúc.".to_string(), false).await;
                        return;
                    }
                    Ok(_) => {}
                    Err(err) => {
                        tracing::warn!(call_id = %call_id_str, error = %err, "ZRTC relay receive error during ringing");
                        relay_alive = false;
                    }
                }
            }
            ev = tokio::time::timeout(rem, signal_rx.recv()) => {
                match ev {
                    Ok(Some(WsVoipSignal::Ringback)) => {
                        if ctx.current_phase() == VoipCallPhase::OutgoingDialing {
                            if let Ok(mut p) = ctx.phase.lock() {
                                *p = VoipCallPhase::OutgoingRinging;
                            }
                            if let Ok(mut s) = ctx.status_text.lock() {
                                *s = "Đang đổ chuông...".to_string();
                            }
                            emit_call_state_inner(&inner, &ctx);
                        }
                    }
                    Ok(Some(WsVoipSignal::Answer(raw))) => {
                        break raw;
                    }
                    Ok(Some(WsVoipSignal::AnswerAck)) => {}
                    Ok(Some(WsVoipSignal::Terminate(reason))) => {
                        if relay_alive {
                            let _ = relay.send_end_call().await;
                        }
                        teardown_active_call(&inner, ctx.call_seq, reason, false).await;
                        return;
                    }
                    Ok(None) | Err(_) => {
                        if relay_alive {
                            let _ = relay.send_end_call().await;
                        }
                        let _ = inner
                            .client()
                            .send_voip_ipc_signal(
                                405,
                                &serde_json::json!({
                                    "callerId": peer_uid,
                                    "callId": call_id_str,
                                    "callType": call_type,
                                    "status": 0,
                                }),
                            )
                            .await;
                        teardown_active_call(&inner, ctx.call_seq, "Không có phản hồi từ người nhận.".into(), false).await;
                        return;
                    }
                }
            }
        }
    };

    let ans_owned = parse_nested_json_value(answer_raw.get("data"));
    let ans_data = ans_owned.as_ref().unwrap_or(&answer_raw);
    let ans_params = unwrap_params_obj(ans_data, &answer_raw);
    let ans_sources = [ans_params.as_ref(), Some(ans_data), Some(&answer_raw)];
    let status = pick_i64(&ans_sources, &["status"]).unwrap_or(0);
    if status != 0 {
        let msg = match status {
            1 => "Người nhận đang bận.",
            3 => "Cuộc gọi bị từ chối.",
            _ => "Cuộc gọi không được trả lời.",
        };
        if relay_alive {
            let _ = relay.send_end_call().await;
        }
        teardown_active_call(&inner, ctx.call_seq, msg.to_string(), false).await;
        return;
    }

    let codec = negotiate_audio_codec(pick_sources_val(&ans_sources, &["codec"]));
    let mut final_cfg = sig_cfg.clone();
    let ans_extend = pick_sources_val(&ans_sources, &["extendData"]);
    apply_peer_extend_data(ans_extend, &mut final_cfg);

    let peer_servers = extract_peer_answer_servers(&ans_sources, ans_extend);
    let peer_first_server = peer_servers
        .first()
        .map(|s| s.rtp_addr.as_str())
        .unwrap_or("");
    let mut switched_relay = false;
    if let Some(first_peer_srv) = peer_servers.first()
        && (!relay_alive
            || !relay_matches_peer_server(
                &relay.server_info(),
                relay.server_addr(),
                relay.is_tcp(),
                first_peer_srv,
                final_cfg.force_tcp,
            ))
    {
        let switch_force_tcp = final_cfg.force_tcp || first_peer_srv.tp_type == 1;
        match ZrtpRelaySession::connect(
            &peer_servers,
            &final_cfg.tcp_servers,
            switch_force_tcp,
            true,
            false,
            my_uid_u32,
            call_id_u32,
            partner_i32,
            sess_id.clone(),
        )
        .await
        {
            Ok(new_relay) => {
                relay.swap_from(new_relay);
                switched_relay = true;
            }
            Err(err) => {
                tracing::warn!(
                    call_id = %call_id_str,
                    error = %err,
                    "Relay switch on answer failed; keeping current relay"
                );
            }
        }
    }
    tracing::info!(
        call_id = %call_id_str,
        status,
        codec_pt = codec.payload_type,
        peer_servers_len = peer_servers.len(),
        peer_first_server,
        switched_relay,
        final_srtp_mode = final_cfg.srtp_mode,
        final_srtcp = final_cfg.srtcp,
        final_h264_pt = final_cfg.video_h264_pt,
        force_tcp = final_cfg.force_tcp,
        "Processed outgoing VoIP answer"
    );

    if let Err(err) = inner
        .client()
        .send_voip_ipc_signal(
            408,
            &serde_json::json!({
                "calleeId": peer_uid,
                "callId": call_id_str,
                "status": 0,
            }),
        )
        .await
    {
        tracing::warn!(error = %err, "VoIP 408 answerack failed");
    }

    let mut reconnect_servers = peer_servers;
    for srv in servers {
        if !reconnect_servers.iter().any(|s| s.rtp_addr == srv.rtp_addr && s.tp_type == srv.tp_type) {
            reconnect_servers.push(srv);
        }
    }
    let reconnect = RelayReconnectParams {
        servers: reconnect_servers,
        tcp_servers: final_cfg.tcp_servers.clone(),
        force_tcp: final_cfg.force_tcp,
        is_caller: true,
        is_group: false,
        user_id: my_uid_u32,
        call_id_u32,
        partner_id: partner_i32,
        sess_id: sess_id.clone(),
    };
    inner.audio.stop_ringback();
    activate_and_run_media(inner, ctx, relay, codec, final_cfg, sess_id, false, reconnect).await;
}

#[allow(clippy::too_many_arguments)]
async fn run_accept_incoming_call(
    inner: Arc<NativeVoipInner>,
    ctx: Arc<ActiveCallContext>,
    pending_opt: Option<Arc<PendingIncomingOffer>>,
    call_id: String,
    caller_uid: String,
    group_id: Option<String>,
    is_video: bool,
    is_group: bool,
    mut signal_rx: mpsc::UnboundedReceiver<WsVoipSignal>,
) {
    let call_id_u32 = ctx.call_id_u32.load(Ordering::Acquire);
    let (my_uid_u32, partner_i32, sess_id, mut servers, codec, mut sig_cfg) = if let Some(p) = pending_opt {
        let (_, cfg) = parse_zrtc_and_extend_only(
            p.zrtc_config_raw.as_ref(),
            p.extend_data_raw.as_ref(),
        );
        let codec = negotiate_audio_codec(p.codec_raw.as_ref());
        let uid_u32 = if p.zrtc_user_id != 0 {
            p.zrtc_user_id
        } else {
            inner.client().uid().trim().parse::<u32>().unwrap_or(0)
        };
        (
            uid_u32,
            p.zrtc_partner_id,
            p.sess_id.clone(),
            p.servers.clone(),
            codec,
            cfg,
        )
    } else {
        let mut cfg = ZrtpSignalingConfig::default();
        if is_group {
            cfg.srtp_no_seq = true;
            cfg.aud_srtp_no_seq = true;
        }
        (
            inner.client().uid().trim().parse::<u32>().unwrap_or(0),
            parse_zrtc_i32_str(&caller_uid).unwrap_or(-1),
            String::new(),
            Vec::new(),
            NegotiatedAudioCodec::default(),
            cfg,
        )
    };

    if is_group && !sig_cfg.has_explicit_srtp {
        sig_cfg.srtp_mode = 1;
        sig_cfg.srtcp = 0;
        sig_cfg.srtp_no_seq = true;
        sig_cfg.aud_srtp_no_seq = true;
    }

    if sess_id.trim().is_empty() {
        tracing::warn!(call_id = %call_id, "Incoming call missing sessId; cannot InitZRTP");
        teardown_active_call(
            &inner,
            ctx.call_seq,
            "Thiếu thông tin phiên cuộc gọi.".to_string(),
            true,
        )
        .await;
        return;
    }

    if servers.is_empty() && sig_cfg.tcp_servers.is_empty() {
        servers.push(ZrtpRelayServerInfo::default());
    }

    tracing::info!(
        call_id = %call_id,
        call_id_u32,
        my_uid_u32,
        partner_i32,
        is_group,
        is_video,
        sess_id_len = sess_id.len(),
        servers_len = servers.len(),
        tcp_servers_len = sig_cfg.tcp_servers.len(),
        p2p = sig_cfg.p2p,
        "Connecting incoming ZRTC relay on accept"
    );

    let relay_res = {
        let connect_fut = ZrtpRelaySession::connect(
            &servers,
            &sig_cfg.tcp_servers,
            sig_cfg.force_tcp,
            false,
            is_group,
            my_uid_u32,
            call_id_u32,
            if is_group { 0 } else { partner_i32 },
            sess_id.clone(),
        );
        tokio::pin!(connect_fut);

        loop {
            if ctx.cancelled.load(Ordering::Acquire) {
                return;
            }
            tokio::select! {
                res = &mut connect_fut => break res,
                _ = ctx.cancel_notify.notified() => return,
                sig = signal_rx.recv() => {
                    match sig {
                        Some(WsVoipSignal::Terminate(reason)) => {
                            teardown_active_call(&inner, ctx.call_seq, reason, false).await;
                            return;
                        }
                        Some(_) => {}
                        None => return,
                    }
                }
            }
        }
    };

    let relay = match relay_res {
        Ok(s) => s,
        Err(err) => {
            tracing::warn!(call_id = %call_id, error = %err, "Incoming InitZRTP failed");
            teardown_active_call(&inner, ctx.call_seq, "Không kết nối được máy chủ cuộc gọi.".into(), true).await;
            return;
        }
    };

    if ctx.cancelled.load(Ordering::Acquire) {
        let _ = relay.send_end_call().await;
        return;
    }

    if let Ok(mut rh) = ctx.relay_handle.lock() {
        *rh = Some(relay.handle());
    }

    let extend_str = build_extend_data_json(
        &sig_cfg,
        &relay.server_info(),
        relay.is_tcp(),
        is_video,
    );

    if is_group {
        let gid = group_id.clone().unwrap_or_default();
        if let Err(err) = inner
            .client()
            .send_voip_ipc_signal(
                12436,
                &serde_json::json!({
                    "groupId": gid,
                    "callerId": caller_uid,
                    "callId": call_id,
                    "status": 0,
                    "session": sess_id,
                    "rtpAddress": relay.server_info().rtp_addr,
                    "rtcpAddress": relay.server_info().rtcp_addr,
                    "codec": codec.to_single_element_json(),
                    "extendData": extend_str,
                }),
            )
            .await
        {
            tracing::warn!(call_id = %call_id, error = %err, "VoIP 12436 group/answer failed");
            let _ = relay.send_end_call().await;
            teardown_active_call(&inner, ctx.call_seq, format!("Không thể tham gia cuộc gọi nhóm: {err}"), true).await;
            return;
        }
        if let Err(err) = inner
            .client()
            .send_voip_ipc_signal(
                12043,
                &serde_json::json!({
                    "userId": inner.client().uid(),
                    "groupId": gid,
                    "callId": call_id,
                    "hostCall": ctx.host_uid,
                    "status": 1,
                    "srcJoinCall": 1,
                    "audioState": 1,
                    "videoState": if is_video { 1 } else { 0 },
                }),
            )
            .await
        {
            tracing::warn!(call_id = %call_id, error = %err, "VoIP 12043 group/join failed");
        }
    } else if let Err(err) = inner
        .client()
        .send_voip_ipc_signal(
            402,
            &serde_json::json!({
                "callerId": caller_uid,
                "callId": call_id,
                "status": 0,
                "session": sess_id,
                "rtpAddress": relay.server_info().rtp_addr,
                "rtcpAddress": relay.server_info().rtcp_addr,
                "codec": codec.to_single_element_json(),
                "extendData": extend_str,
            }),
        )
        .await
    {
        tracing::warn!(call_id = %call_id, error = %err, "VoIP 402 answer failed");
        let _ = relay.send_end_call().await;
        teardown_active_call(&inner, ctx.call_seq, format!("Không thể trả lời cuộc gọi: {err}"), true).await;
        return;
    }

    if ctx.cancelled.load(Ordering::Acquire) {
        let _ = relay.send_end_call().await;
        return;
    }

    let reconnect = RelayReconnectParams {
        servers,
        tcp_servers: sig_cfg.tcp_servers.clone(),
        force_tcp: sig_cfg.force_tcp,
        is_caller: false,
        is_group,
        user_id: my_uid_u32,
        call_id_u32,
        partner_id: if is_group { 0 } else { partner_i32 },
        sess_id: sess_id.clone(),
    };
    activate_and_run_media(inner, ctx, relay, codec, sig_cfg, sess_id, is_group, reconnect).await;
}

async fn run_outgoing_group_call(
    inner: Arc<NativeVoipInner>,
    ctx: Arc<ActiveCallContext>,
    group_id: String,
    callees: Vec<String>,
    mut signal_rx: mpsc::UnboundedReceiver<WsVoipSignal>,
) {
    let is_video = ctx.is_video.load(Ordering::Acquire);
    let call_type = VoipCallType::from_flags(true, is_video) as i32;
    let init_cid = ctx.current_call_id();
    let my_uid = inner.client().uid().to_string();

    let resp_12433 = match inner
        .client()
        .send_voip_ipc_signal(
            12433,
            &serde_json::json!({
                "groupId": group_id,
                "callId": init_cid,
                "partners": callees,
                "typeRequest": call_type,
                "codec": CALLER_CODEC_OFFER_JSON,
            }),
        )
        .await
    {
        Ok(v) => v,
        Err(err) => {
            tracing::warn!(error = %err, "VoIP 12433 group/requestcall failed");
            teardown_active_call(&inner, ctx.call_seq, format!("Không thể gọi nhóm: {err}"), true).await;
            return;
        }
    };

    if ctx.cancelled.load(Ordering::Acquire) {
        return;
    }

    let d_req = unwrap_data_obj(&resp_12433);
    if let Some(srv_cid) = opt_non_empty(pick_str(
        &[Some(d_req), Some(&resp_12433)],
        &["id", "callId", "call_id"],
    )) {
        if let Ok(mut g) = ctx.call_id.lock() {
            *g = srv_cid.clone();
        }
        if let Ok(num) = srv_cid.parse::<u32>() {
            ctx.call_id_u32.store(num, Ordering::Release);
        }
    }

    let sess_id = opt_non_empty(pick_str(
        &[Some(d_req), Some(&resp_12433)],
        &["sessId", "session", "session_id", "sessionId"],
    ))
    .unwrap_or_else(|| {
        format!(
            "zrtc_{:010}_{:013}_{:08x}",
            ctx.call_id_u32.load(Ordering::Acquire),
            Utc::now().timestamp_millis(),
            generate_random_u32()
        )
    });

    let (mut servers, mut sig_cfg) = parse_servers_and_config(&[Some(d_req), Some(&resp_12433)]);
    if servers.is_empty() && sig_cfg.tcp_servers.is_empty() {
        tracing::warn!(call_id = %ctx.current_call_id(), "12433 response missing relay servers; using fallback");
        servers.push(ZrtpRelayServerInfo::default());
    }
    if !sig_cfg.has_explicit_srtp {
        sig_cfg.srtp_mode = 1;
        sig_cfg.srtcp = 0;
        sig_cfg.srtp_no_seq = true;
        sig_cfg.aud_srtp_no_seq = true;
    }

    let my_uid_u32 = pick_u32(
        &[Some(d_req), Some(&resp_12433)],
        &["fromId", "uidTo", "userId", "user_id"],
    )
    .unwrap_or_else(|| my_uid.trim().parse::<u32>().unwrap_or(0));
    let call_id_u32 = ctx.call_id_u32.load(Ordering::Acquire);
    let call_id_str = ctx.current_call_id();

    tracing::info!(
        call_id_u32,
        my_uid_u32,
        sess_id_len = sess_id.len(),
        servers_len = servers.len(),
        tcp_servers_len = sig_cfg.tcp_servers.len(),
        p2p = sig_cfg.p2p,
        "Initiating outgoing group ZRTC relay connection"
    );

    let relay = match ZrtpRelaySession::connect(
        &servers,
        &sig_cfg.tcp_servers,
        sig_cfg.force_tcp,
        true,
        true,
        my_uid_u32,
        call_id_u32,
        0,
        sess_id.clone(),
    )
    .await
    {
        Ok(s) => s,
        Err(err) => {
            tracing::warn!(call_id = %call_id_str, error = %err, "Outgoing group InitZRTP failed");
            let _ = inner
                .client()
                .send_voip_ipc_signal(
                    12437,
                    &serde_json::json!({
                        "groupId": group_id,
                        "callId": call_id_str,
                    }),
                )
                .await;
            teardown_active_call(&inner, ctx.call_seq, format!("Không kết nối được máy chủ gọi nhóm: {err}"), true).await;
            return;
        }
    };

    if ctx.cancelled.load(Ordering::Acquire) {
        let _ = relay.send_end_call().await;
        return;
    }

    if let Ok(mut rh) = ctx.relay_handle.lock() {
        *rh = Some(relay.handle());
    }

    let extend_str = build_extend_data_json(
        &sig_cfg,
        &relay.server_info(),
        relay.is_tcp(),
        is_video,
    );

    if let Err(err) = inner
        .client()
        .send_voip_ipc_signal(
            12434,
            &serde_json::json!({
                "groupId": group_id,
                "calleeId": group_id,
                "callId": call_id_str,
                "callType": call_type,
                "partners": callees,
                "session": sess_id,
                "rtpAddress": relay.server_info().rtp_addr,
                "rtcpAddress": relay.server_info().rtcp_addr,
                "codec": CALLER_CODEC_OFFER_JSON,
                "extendData": extend_str,
                "data": "",
            }),
        )
        .await
    {
        tracing::warn!(call_id = %call_id_str, error = %err, "VoIP 12434 group/request failed");
        let _ = relay.send_end_call().await;
        teardown_active_call(&inner, ctx.call_seq, format!("Không gửi được lời mời gọi nhóm: {err}"), true).await;
        return;
    }

    let _ = inner
        .client()
        .send_voip_ipc_signal(
            12043,
            &serde_json::json!({
                "userId": my_uid,
                "groupId": group_id,
                "callId": call_id_str,
                "hostCall": my_uid,
                "status": 1,
                "srcJoinCall": 1,
                "audioState": 1,
                "videoState": if is_video { 1 } else { 0 },
            }),
        )
        .await;

    while let Ok(sig) = signal_rx.try_recv() {
        if let WsVoipSignal::Terminate(reason) = sig {
            let _ = relay.send_end_call().await;
            teardown_active_call(&inner, ctx.call_seq, reason, false).await;
            return;
        }
    }

    let reconnect = RelayReconnectParams {
        servers,
        tcp_servers: sig_cfg.tcp_servers.clone(),
        force_tcp: sig_cfg.force_tcp,
        is_caller: true,
        is_group: true,
        user_id: my_uid_u32,
        call_id_u32,
        partner_id: 0,
        sess_id: sess_id.clone(),
    };
    inner.audio.stop_ringback();
    let codec = NegotiatedAudioCodec::opus_16k(OPUS_16K_PAYLOAD_TYPE);
    activate_and_run_media(inner, ctx, relay, codec, sig_cfg, sess_id, true, reconnect).await;
}

struct RelayReconnectParams {
    servers: Vec<ZrtpRelayServerInfo>,
    tcp_servers: Vec<ZrtpRelayServerInfo>,
    force_tcp: bool,
    is_caller: bool,
    is_group: bool,
    user_id: u32,
    call_id_u32: u32,
    partner_id: i32,
    sess_id: String,
}

#[derive(Default)]
struct AvSyncClock {
    audio_sr: Option<(u32, u32, u32)>,
    audio_latest_rtp_ts: Option<u32>,
}

impl AvSyncClock {
    fn on_audio_sr(&mut self, ntp_mid32: u32, sr_rtp_ts: u32, sample_rate: u32) {
        self.audio_sr = Some((ntp_mid32, sr_rtp_ts, sample_rate.max(8_000)));
    }

    fn on_audio_rtp(&mut self, rtp_ts: u32) {
        self.audio_latest_rtp_ts = Some(rtp_ts);
    }

    fn compute_video_playout_delay_ms(
        &self,
        video_sr_ntp_mid32: Option<u32>,
        video_sr_rtp_ts: Option<u32>,
        video_rtp_ts: u32,
    ) -> u32 {
        let (Some((aud_ntp, aud_sr_ts, aud_rate)), Some(aud_latest_ts), Some(vid_ntp), Some(vid_sr_ts)) =
            (self.audio_sr, self.audio_latest_rtp_ts, video_sr_ntp_mid32, video_sr_rtp_ts)
        else {
            return 0;
        };
        let ntp_diff = f64::from(vid_ntp.wrapping_sub(aud_ntp) as i32) / 65_536.0;
        let vid_delta = f64::from(video_rtp_ts.wrapping_sub(vid_sr_ts) as i32) / 90_000.0;
        let aud_delta = f64::from(aud_latest_ts.wrapping_sub(aud_sr_ts) as i32)
            / f64::from(aud_rate)
            - 0.040;
        let ahead_secs = ntp_diff + vid_delta - aud_delta;
        if ahead_secs > 0.015 && ahead_secs <= 0.35 {
            (ahead_secs * 1000.0).round().clamp(0.0, 120.0) as u32
        } else {
            0
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn try_reconnect_relay(
    inner: &Arc<NativeVoipInner>,
    ctx: &Arc<ActiveCallContext>,
    relay: &mut ZrtpRelaySession,
    reconnect: &RelayReconnectParams,
    video_tx_shared: &VideoTxSessionState,
    video_streams: &mut HashMap<u32, VideoRxStream>,
    reconnect_attempts: &mut u32,
) -> bool {
    while *reconnect_attempts < MAX_RELAY_RECONNECT_ATTEMPTS
        && !ctx.cancelled.load(Ordering::Acquire)
    {
        *reconnect_attempts += 1;
        let attempt = *reconnect_attempts;
        if let Ok(mut p) = ctx.phase.lock() {
            *p = VoipCallPhase::Reconnecting;
        }
        if let Ok(mut s) = ctx.status_text.lock() {
            *s = "Đang kết nối lại...".to_string();
        }
        emit_call_state_inner(inner, ctx);

        let use_tcp = reconnect.force_tcp || attempt >= 2;
        tracing::info!(
            attempt,
            use_tcp,
            call_id_u32 = reconnect.call_id_u32,
            "Attempting ZRTC relay reconnect"
        );
        let connect_fut = ZrtpRelaySession::connect(
            &reconnect.servers,
            &reconnect.tcp_servers,
            use_tcp,
            reconnect.is_caller,
            reconnect.is_group,
            reconnect.user_id,
            reconnect.call_id_u32,
            reconnect.partner_id,
            reconnect.sess_id.clone(),
        );
        let res = tokio::select! {
            _ = ctx.cancel_notify.notified() => return false,
            r = connect_fut => r,
        };
        match res {
            Ok(new_relay) => {
                relay.swap_from(new_relay);
                if let Ok(mut guard) = ctx.video_tx.lock()
                    && let Some(ctrl) = guard.as_mut()
                {
                    ctrl.force_keyframe.store(true, Ordering::Release);
                }
                let now = Instant::now();
                for (&ssrc, stream) in video_streams.iter_mut() {
                    maybe_send_video_pli(
                        relay,
                        &video_tx_shared.rtcp_srtp,
                        ctx.local_video_ssrc,
                        ssrc,
                        &video_tx_shared.cname,
                        stream,
                        now,
                        true,
                    );
                }
                if let Ok(mut p) = ctx.phase.lock() {
                    *p = VoipCallPhase::Active;
                }
                if let Ok(mut s) = ctx.status_text.lock() {
                    *s = "Đang trong cuộc gọi".to_string();
                }
                emit_call_state_inner(inner, ctx);
                return true;
            }
            Err(err) => {
                tracing::warn!(attempt, use_tcp, error = %err, "ZRTC relay reconnect failed");
                if attempt < MAX_RELAY_RECONNECT_ATTEMPTS {
                    tokio::select! {
                        _ = ctx.cancel_notify.notified() => return false,
                        _ = tokio::time::sleep(Duration::from_millis(800)) => {}
                    }
                }
            }
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
async fn activate_and_run_media(
    inner: Arc<NativeVoipInner>,
    ctx: Arc<ActiveCallContext>,
    mut relay: ZrtpRelaySession,
    codec: NegotiatedAudioCodec,
    sig_cfg: ZrtpSignalingConfig,
    sess_id: String,
    is_group: bool,
    reconnect: RelayReconnectParams,
) {
    if ctx.cancelled.load(Ordering::Acquire) {
        let _ = relay.send_end_call().await;
        return;
    }

    let now_ms = Utc::now().timestamp_millis();
    if let Ok(mut p) = ctx.phase.lock() {
        *p = VoipCallPhase::Active;
    }
    if let Ok(mut c) = ctx.connected_at_ms.lock() {
        *c = Some(now_ms);
    }
    if let Ok(mut s) = ctx.status_text.lock() {
        *s = "Đang trong cuộc gọi".to_string();
    }
    emit_call_state_inner(&inner, &ctx);

    let srtp_mode = SrtpMode::from_i32(sig_cfg.srtp_mode);
    let protect_rtcp = !is_group && sig_cfg.srtcp != 0;

    let audio_srtp_cfg = match SrtpConfig::from_zalo_key(
        srtp_mode,
        protect_rtcp,
        sig_cfg.aud_srtp_no_seq,
        sig_cfg.aud_srtp_no_ssrc,
        &sig_cfg.srtp_key,
        &sess_id,
    ) {
        Ok(cfg) => cfg,
        Err(err) => {
            if srtp_mode.is_enabled() {
                tracing::error!(
                    error = %err,
                    srtp_mode = sig_cfg.srtp_mode,
                    sess_id_len = sess_id.len(),
                    "Audio SRTP derivation failed for encrypted call; aborting"
                );
                let _ = relay.send_end_call().await;
                teardown_active_call(
                    &inner,
                    ctx.call_seq,
                    "Lỗi khởi tạo mã hóa cuộc gọi.".into(),
                    true,
                )
                .await;
                return;
            }
            tracing::warn!(
                error = %err,
                sess_id_len = sess_id.len(),
                "SrtpConfig derivation failed; SRTP disabled"
            );
            SrtpConfig {
                mode: SrtpMode::Disabled,
                protect_rtcp: false,
                no_seq: false,
                no_ssrc: false,
                master_key: [0u8; 16],
                master_salt: [0u8; 14],
            }
        }
    };

    let video_srtp_cfg = match SrtpConfig::from_zalo_key(
        srtp_mode,
        protect_rtcp,
        sig_cfg.srtp_no_seq,
        sig_cfg.srtp_no_ssrc,
        &sig_cfg.srtp_key,
        &sess_id,
    ) {
        Ok(cfg) => cfg,
        Err(err) => {
            if srtp_mode.is_enabled() {
                tracing::error!(
                    error = %err,
                    srtp_mode = sig_cfg.srtp_mode,
                    sess_id_len = sess_id.len(),
                    "Video SRTP derivation failed for encrypted call; aborting"
                );
                let _ = relay.send_end_call().await;
                teardown_active_call(
                    &inner,
                    ctx.call_seq,
                    "Lỗi khởi tạo mã hóa cuộc gọi.".into(),
                    true,
                )
                .await;
                return;
            }
            tracing::warn!(
                error = %err,
                sess_id_len = sess_id.len(),
                "Video SrtpConfig derivation failed; using audio fallback"
            );
            audio_srtp_cfg.clone()
        }
    };

    let max_video_bitrate_bps = sig_cfg
        .video_max_bitrate_bps
        .unwrap_or(VIDEO_MAX_BITRATE)
        .clamp(VIDEO_MIN_BITRATE, 2_000_000);
    let init_video_bitrate_bps = VIDEO_INITIAL_BITRATE.clamp(VIDEO_MIN_BITRATE, max_video_bitrate_bps);
    let video_tx_shared = VideoTxSessionState {
        rtp_srtp: Arc::new(Mutex::new(SrtpContext::new(video_srtp_cfg.clone()))),
        rtcp_srtp: Arc::new(Mutex::new(SrtpContext::new(video_srtp_cfg.clone()))),
        seq: Arc::new(AtomicU32::new(generate_random_u32() & 0xffff)),
        rtp_ts_offset: generate_random_u32(),
        base_instant: Instant::now(),
        sent_cache: Arc::new(Mutex::new(SentVideoPacketCache::new(
            VIDEO_SENT_CACHE_CAPACITY,
        ))),
        target_bitrate_bps: Arc::new(AtomicU32::new(init_video_bitrate_bps)),
        last_peer_pli_at: Arc::new(Mutex::new(None)),
        tx_packets: Arc::new(AtomicU32::new(0)),
        tx_octets: Arc::new(AtomicU32::new(0)),
        h264_pt: sig_cfg.video_h264_pt,
        cname: format!("zalo-rust-{}", ctx.local_video_ssrc),
        max_bitrate_bps: max_video_bitrate_bps,
        max_width: sig_cfg.video_max_width,
        max_height: sig_cfg.video_max_height,
        max_fps: sig_cfg.video_max_fps,
    };

    if let Ok(mut vstate) = ctx.video_tx_state.lock() {
        *vstate = Some(video_tx_shared.clone());
    }

    inner.audio.start_voip_playback(
        codec.sample_rate,
        codec.channels,
        Some(Arc::clone(&ctx.echo_ref)),
    );

    let local_audio_ssrc = generate_random_u32();
    let local_mic_level_bits = Arc::new(AtomicU32::new(0));
    let remote_audio_level_bits = Arc::new(AtomicU32::new(0));
    let audio_tx_packets = Arc::new(AtomicU32::new(0));
    let video_decoded_frames = Arc::new(AtomicU32::new(0));
    let audio_rtcp_tx_srtp = Arc::new(Mutex::new(SrtpContext::new(audio_srtp_cfg.clone())));

    start_audio_tx_worker(
        Arc::clone(&inner),
        Arc::clone(&ctx),
        relay.handle(),
        audio_srtp_cfg.clone(),
        Arc::clone(&audio_rtcp_tx_srtp),
        codec.clone(),
        local_audio_ssrc,
        Arc::clone(&local_mic_level_bits),
        Arc::clone(&audio_tx_packets),
    );

    if ctx.camera_enabled.load(Ordering::Acquire) {
        let video_dev = inner
            .audio_settings
            .lock()
            .ok()
            .and_then(|s| s.video_device_name.clone());
        match start_video_tx_worker(
            Arc::clone(&inner),
            Arc::clone(&ctx),
            relay.handle(),
            video_tx_shared.clone(),
            video_dev,
        ) {
            Ok(ctrl) => {
                if let Ok(mut guard) = ctx.video_tx.lock() {
                    *guard = Some(ctrl);
                }
            }
            Err(err) => {
                tracing::warn!(error = %err, "VoIP webcam unavailable; continuing audio-only");
                ctx.camera_enabled.store(false, Ordering::Release);
                emit_call_state_inner(&inner, &ctx);
                let _ = inner.event_tx.send(AppEvent::Toast {
                    text: "Không thể bật camera trên thiết bị này.".into(),
                    is_error: true,
                });
                inner.egui_ctx.request_repaint();
            }
        }
    }

    tracing::info!(
        server_addr = %relay.server_addr(),
        rtp_addr = %relay.server_info().rtp_addr,
        is_tcp = relay.is_tcp(),
        is_video = ctx.is_video.load(Ordering::Acquire),
        is_group,
        srtp_mode = sig_cfg.srtp_mode,
        protect_rtcp,
        audio_pt = codec.payload_type,
        video_h264_pt = sig_cfg.video_h264_pt,
        camera_started = ctx.camera_enabled.load(Ordering::Acquire),
        "Activated VoIP media session"
    );

    let (video_dec_tx, video_dec_rx) = std::sync::mpsc::sync_channel::<VideoDecMsg>(24);
    let (dec_pli_tx, mut dec_pli_rx) = mpsc::unbounded_channel::<u32>();
    start_video_rx_decoder_worker(
        Arc::clone(&inner),
        Arc::clone(&ctx),
        video_dec_rx,
        dec_pli_tx,
        Arc::clone(&video_decoded_frames),
    );

    let mut audio_rx_srtp = SrtpContext::new(audio_srtp_cfg);
    let mut video_rx_srtp = SrtpContext::new(video_srtp_cfg);
    let mut audio_streams: HashMap<u32, AudioRxStream> = HashMap::new();
    let mut video_streams: HashMap<u32, VideoRxStream> = HashMap::new();
    let mut av_sync = AvSyncClock::default();
    let mut logged_video_pts: HashSet<u8> = HashSet::new();
    let mut audio_rx_packets: u64 = 0;
    let mut video_rx_packets: u64 = 0;
    let mut audio_rtcp_rx_packets: u64 = 0;
    let mut video_rtcp_rx_packets: u64 = 0;
    let mut audio_srtp_err_count: u64 = 0;
    let mut audio_srtcp_err_count: u64 = 0;
    let mut video_srtp_err_count: u64 = 0;
    let mut video_srtcp_err_count: u64 = 0;
    let mut last_any_rx_at = Instant::now();
    let mut unstable_reported = false;
    let mut change_addr_sent = false;
    let mut reconnect_attempts: u32 = 0;

    let mut keepalive_tick = tokio::time::interval(RELAY_KEEPALIVE_INTERVAL);
    keepalive_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut playout_tick = tokio::time::interval(Duration::from_millis(20));
    playout_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut video_rtcp_tick = tokio::time::interval(Duration::from_millis(20));
    video_rtcp_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut group_ping_tick = tokio::time::interval(GROUP_PING_INTERVAL);
    group_ping_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut level_tick_counter = 0u32;
    let mut mixed_pcm = vec![0.0f32; codec.frame_samples * usize::from(codec.channels)];
    let mut decode_scratch = vec![0.0f32; (codec.sample_rate as usize * 120 / 1000) * usize::from(codec.channels)];

    let mut termination_reason = String::new();

    loop {
        if ctx.cancelled.load(Ordering::Acquire) {
            break;
        }
        tokio::select! {
            _ = ctx.cancel_notify.notified() => {
                break;
            }
            _ = keepalive_tick.tick() => {
                if let Err(err) = relay.handle().send_relay_ping().await {
                    tracing::debug!(error = %err, "RelayPing send failed");
                }
                let _ = relay.handle().try_send_packet(&ZrtpPacket::Echo {
                    seq: ECHO_SEQ.fetch_add(1, Ordering::Relaxed),
                    timestamp_ascii: Utc::now().timestamp_millis().to_string(),
                });
                for (&media_ssrc, stream) in &audio_streams {
                    let Some(highest_seq) = stream.highest_seq else {
                        continue;
                    };
                    let rr = build_rtcp_rr(
                        local_audio_ssrc,
                        media_ssrc,
                        u32::from(highest_seq),
                        0,
                        0,
                        0,
                    );
                    let protected_opt = audio_rtcp_tx_srtp
                        .lock()
                        .ok()
                        .and_then(|mut rtcp_srtp| rtcp_srtp.protect_rtcp(&rr).ok());
                    if let Some(protected) = protected_opt {
                        let _ = relay.handle().try_send_packet(&ZrtpPacket::RelayMediaOut {
                            media_type: RelayMediaOutKind::AudioRtcp,
                            token: relay.token(),
                            payload: protected,
                        });
                    }
                }
                let silence = last_any_rx_at.elapsed();
                if silence >= RELAY_RECONNECT_TIMEOUT {
                    if try_reconnect_relay(
                        &inner,
                        &ctx,
                        &mut relay,
                        &reconnect,
                        &video_tx_shared,
                        &mut video_streams,
                        &mut reconnect_attempts,
                    )
                    .await
                    {
                        last_any_rx_at = Instant::now();
                        unstable_reported = false;
                        change_addr_sent = false;
                    } else if !ctx.cancelled.load(Ordering::Acquire) {
                        termination_reason = "Mất kết nối máy chủ cuộc gọi.".to_string();
                        break;
                    }
                } else if silence >= RELAY_UNSTABLE_TIMEOUT && !unstable_reported {
                    unstable_reported = true;
                    if !change_addr_sent {
                        change_addr_sent = true;
                        let _ = relay.handle().send_change_address().await;
                    }
                    if let Ok(mut s) = ctx.status_text.lock() {
                        *s = "Kết nối không ổn định...".to_string();
                    }
                    emit_call_state_inner(&inner, &ctx);
                }
            }
            _ = group_ping_tick.tick(), if is_group => {
                let client = inner.client();
                let gid = ctx.group_id.clone().unwrap_or_default();
                let cid = ctx.current_call_id();
                let host = ctx.host_uid.clone();
                let uid = client.uid().to_string();
                let mic_muted = ctx.mic_muted.load(Ordering::Acquire);
                let cam_on = ctx.camera_enabled.load(Ordering::Acquire);
                if !gid.is_empty() && !cid.is_empty() {
                    inner.executor.spawn(async move {
                        let _ = client.send_voip_ipc_signal(
                            12097,
                            &serde_json::json!({
                                "callId": cid,
                                "groupId": gid,
                                "hostCall": host,
                                "userId": uid,
                                "callState": 2,
                                "audioState": if mic_muted { 0 } else { 1 },
                                "videoState": if cam_on { 1 } else { 0 },
                            }),
                        ).await;
                    });
                }
            }
            _ = playout_tick.tick() => {
                mixed_pcm.fill(0.0);
                let mut any_audio = false;
                let now_inst = Instant::now();
                let stale_ssrcs: Vec<u32> = audio_streams
                    .iter()
                    .filter(|(_, s)| now_inst.duration_since(s.last_pkt_at) > Duration::from_secs(6))
                    .map(|(&ssrc, _)| ssrc)
                    .collect();
                for ssrc in stale_ssrcs {
                    if audio_streams.len() > 1 {
                        audio_streams.remove(&ssrc);
                    }
                }

                let needed_len = codec.frame_samples * usize::from(codec.channels);
                for stream in audio_streams.values_mut() {
                    let was_primed = stream.jitter.is_primed();
                    let decoded_samples = match stream.jitter.pop_with_pt() {
                        Some((pt, payload)) => decode_audio_payload(
                            &mut stream.opus_dec,
                            pt,
                            &payload,
                            &codec,
                            &mut decode_scratch,
                        ),
                        None if was_primed => decode_audio_plc(
                            &mut stream.opus_dec,
                            &codec,
                            &mut decode_scratch,
                        ),
                        None => 0,
                    };
                    if decoded_samples > 0 {
                        any_audio = true;
                        let count = decoded_samples.min(needed_len);
                        for (dst, &src) in mixed_pcm[..count].iter_mut().zip(&decode_scratch[..count]) {
                            *dst += src;
                        }
                    }
                }

                let remote_rms = if any_audio {
                    for s in &mut mixed_pcm {
                        *s = s.clamp(-1.0, 1.0);
                    }
                    inner.audio.push_voip_pcm(&mixed_pcm);
                    compute_rms(&mixed_pcm).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                remote_audio_level_bits.store(remote_rms.to_bits(), Ordering::Release);

                level_tick_counter = level_tick_counter.wrapping_add(1);
                if level_tick_counter.is_multiple_of(5) {
                    let local_level = f32::from_bits(local_mic_level_bits.load(Ordering::Acquire));
                    let _ = inner.event_tx.send(AppEvent::VoipAudioLevels {
                        local_level,
                        remote_level: remote_rms,
                    });
                }
            }
            Some(ssrc) = dec_pli_rx.recv() => {
                if let Some(stream) = video_streams.get_mut(&ssrc) {
                    stream.depacketizer.request_keyframe_gate();
                    maybe_send_video_pli(
                        &relay,
                        &video_tx_shared.rtcp_srtp,
                        ctx.local_video_ssrc,
                        ssrc,
                        &video_tx_shared.cname,
                        stream,
                        Instant::now(),
                        false,
                    );
                }
            }
            _ = video_rtcp_tick.tick() => {
                let now = Instant::now();
                let stale_video_ssrcs: Vec<u32> = video_streams
                    .iter()
                    .filter(|(_, s)| now.saturating_duration_since(s.last_pkt_at) > Duration::from_secs(10))
                    .map(|(&ssrc, _)| ssrc)
                    .collect();
                for ssrc in &stale_video_ssrcs {
                    video_streams.remove(ssrc);
                    let _ = video_dec_tx.try_send(VideoDecMsg::Remove { ssrc: *ssrc });
                }
                if !stale_video_ssrcs.is_empty() && video_streams.is_empty() {
                    ctx.remote_camera_epoch.fetch_add(1, Ordering::AcqRel);
                    if ctx.remote_camera_enabled.swap(false, Ordering::AcqRel) {
                        emit_call_state_inner(&inner, &ctx);
                    }
                }
                for (&media_ssrc, stream) in &mut video_streams {
                    let polled = stream.reorder.poll(now);
                    process_video_reorder_poll(
                        &relay,
                        &video_tx_shared.rtcp_srtp,
                        ctx.local_video_ssrc,
                        media_ssrc,
                        &video_tx_shared.cname,
                        stream,
                        polled,
                        &video_dec_tx,
                        &av_sync,
                        &ctx.remote_camera_epoch,
                        now,
                    );
                    let rr_interval =
                        if now.saturating_duration_since(stream.created_at) < Duration::from_secs(3)
                        {
                            Duration::from_millis(500)
                        } else {
                            Duration::from_millis(1000)
                        };
                    let rr_due = stream
                        .last_rr_sent_at
                        .is_none_or(|t| now.saturating_duration_since(t) >= rr_interval);
                    if rr_due {
                        let stats = stream.reorder.take_rr_stats(now);
                        stream.last_rr_stats = stats;
                        stream.last_rr_sent_at = Some(now);
                        let (lsr, dlsr) = compute_lsr_dlsr(
                            stream.last_sr_ntp_mid32,
                            stream.last_sr_received_at,
                            now,
                        );
                        let rr = build_rtcp_rr_full(
                            ctx.local_video_ssrc,
                            media_ssrc,
                            stats.fraction_lost,
                            stats.cumulative_lost,
                            stats.highest_seq_ext,
                            stats.jitter,
                            lsr,
                            dlsr,
                        );
                        let sdes =
                            build_rtcp_sdes_cname(ctx.local_video_ssrc, &video_tx_shared.cname);
                        let remb =
                            build_rtcp_remb(ctx.local_video_ssrc, stats.remb_bps, &[media_ssrc]);
                        let compound = build_compound_rtcp(&[&rr, &sdes, &remb]);
                        send_video_compound_rtcp(&relay, &video_tx_shared.rtcp_srtp, &compound);
                    }
                }
            }
            pkt_res = relay.recv_packet() => {
                if pkt_res.is_ok() {
                    last_any_rx_at = Instant::now();
                    if unstable_reported
                        || reconnect_attempts > 0
                        || ctx.current_phase() == VoipCallPhase::Reconnecting
                    {
                        unstable_reported = false;
                        change_addr_sent = false;
                        reconnect_attempts = 0;
                        if let Ok(mut p) = ctx.phase.lock() {
                            *p = VoipCallPhase::Active;
                        }
                        if let Ok(mut s) = ctx.status_text.lock() {
                            *s = "Đang trong cuộc gọi".to_string();
                        }
                        emit_call_state_inner(&inner, &ctx);
                    }
                }
                match pkt_res {
                    Ok(ZrtpPacket::RelayRtpIn { is_video: false, is_aux: false, payload }) => {
                        match audio_rx_srtp.unprotect_rtp(&payload) {
                            Ok(plain) => {
                                if let Ok(rtp) = RtpPacket::parse(&plain) {
                                    audio_rx_packets = audio_rx_packets.wrapping_add(1);
                                    if audio_rx_packets == 1 {
                                        tracing::info!(
                                            ssrc = rtp.ssrc,
                                            pt = rtp.payload_type,
                                            seq = rtp.sequence_number,
                                            len = rtp.payload.len(),
                                            "Received first audio RTP packet"
                                        );
                                    }
                                    av_sync.on_audio_rtp(rtp.timestamp);
                                    let stream = audio_streams
                                        .entry(rtp.ssrc)
                                        .or_insert_with(|| AudioRxStream::new(&codec));
                                    stream.last_pkt_at = Instant::now();
                                    if stream
                                        .highest_seq
                                        .is_none_or(|prev| seq_diff(rtp.sequence_number, prev) > 0)
                                    {
                                        stream.highest_seq = Some(rtp.sequence_number);
                                    }
                                    stream.jitter.push(rtp.payload_type, rtp.sequence_number, rtp.payload);
                                }
                            }
                            Err(err) => {
                                audio_srtp_err_count = audio_srtp_err_count.wrapping_add(1);
                                if audio_srtp_err_count == 1 || audio_srtp_err_count.is_multiple_of(100) {
                                    tracing::warn!(
                                        count = audio_srtp_err_count,
                                        error = %err,
                                        payload_len = payload.len(),
                                        "Audio SRTP unprotect_rtp failed"
                                    );
                                }
                            }
                        }
                    }
                    Ok(ZrtpPacket::RelayRtpIn { is_video: true, is_aux: false, payload }) => {
                        match video_rx_srtp.unprotect_rtp(&payload) {
                            Ok(plain) => {
                                if let Ok(mut rtp) = RtpPacket::parse(&plain) {
                                    video_rx_packets = video_rx_packets.wrapping_add(1);
                                    if video_rx_packets == 1 {
                                        tracing::info!(
                                            ssrc = rtp.ssrc,
                                            pt = rtp.payload_type,
                                            seq = rtp.sequence_number,
                                            ts = rtp.timestamp,
                                            marker = rtp.marker,
                                            padding = rtp.padding,
                                            payload_len = rtp.payload.len(),
                                            "Received first video RTP packet"
                                        );
                                    }
                                    if rtp.payload_type == RTX_VIDEO_PT_A
                                        || rtp.payload_type == RTX_VIDEO_PT_B
                                    {
                                        continue;
                                    }
                                    if rtp.payload_type == RED_VIDEO_PAYLOAD_TYPE {
                                        let unwrapped = unwrap_rtp_red(&rtp.payload)
                                            .map(|(inner_pt, inner)| (inner_pt, inner.to_vec()));
                                        if let Some((inner_pt, inner)) = unwrapped {
                                            rtp.payload_type = inner_pt;
                                            rtp.payload = inner;
                                        } else {
                                            rtp.payload.clear();
                                        }
                                    }
                                    let negotiated_pt = video_tx_shared.h264_pt;
                                    if rtp.payload.is_empty()
                                        || rtp.payload_type == RTX_VIDEO_PT_A
                                        || rtp.payload_type == RTX_VIDEO_PT_B
                                        || rtp.payload_type == ULPFEC_VIDEO_PAYLOAD_TYPE
                                        || rtp.payload_type == DUMMY_AUDIO_PAYLOAD_TYPE
                                    {
                                        rtp.payload.clear();
                                    } else if rtp.payload_type == HEVC_VIDEO_PAYLOAD_TYPE {
                                        if logged_video_pts.insert(rtp.payload_type) {
                                            tracing::warn!(
                                                pt = rtp.payload_type,
                                                ssrc = rtp.ssrc,
                                                "Received unsupported HEVC video RTP payload; ignoring media bytes"
                                            );
                                        }
                                        rtp.payload.clear();
                                    } else if rtp.payload_type != negotiated_pt
                                        && rtp.payload_type != H264_PAYLOAD_TYPE
                                        && rtp.payload_type != 100
                                    {
                                        if looks_like_h264_rtp_payload(&rtp.payload) {
                                            if logged_video_pts.insert(rtp.payload_type) {
                                                tracing::info!(
                                                    pt = rtp.payload_type,
                                                    ssrc = rtp.ssrc,
                                                    negotiated_pt,
                                                    "Accepting alternate H.264 video RTP payload type"
                                                );
                                            }
                                        } else {
                                            if logged_video_pts.insert(rtp.payload_type) {
                                                tracing::warn!(
                                                    pt = rtp.payload_type,
                                                    ssrc = rtp.ssrc,
                                                    negotiated_pt,
                                                    "Ignoring non-H.264 video RTP payload bytes"
                                                );
                                            }
                                            rtp.payload.clear();
                                        }
                                    }
                                    if rtp.payload.is_empty() && !video_streams.contains_key(&rtp.ssrc) {
                                        continue;
                                    }
                                    let now = Instant::now();
                                    let first_seq = rtp.sequence_number;
                                    let ssrc = rtp.ssrc;
                                    let pkt_rot = parse_rtp_video_rotation_deg(
                                        rtp.extension_profile,
                                        &rtp.extension_data,
                                    );
                                    let is_new = !video_streams.contains_key(&ssrc);
                                    let stream = video_streams
                                        .entry(ssrc)
                                        .or_insert_with(|| VideoRxStream::new(now));
                                    stream.last_pkt_at = now;
                                    if let Some(deg) = pkt_rot {
                                        stream.rotation_deg = deg;
                                    }
                                    let polled = stream.reorder.push(rtp, now);
                                    if is_new {
                                        stream.last_rr_stats.highest_seq_ext = u32::from(first_seq);
                                        maybe_send_video_pli(
                                            &relay,
                                            &video_tx_shared.rtcp_srtp,
                                            ctx.local_video_ssrc,
                                            ssrc,
                                            &video_tx_shared.cname,
                                            stream,
                                            now,
                                            true,
                                        );
                                    }
                                    process_video_reorder_poll(
                                        &relay,
                                        &video_tx_shared.rtcp_srtp,
                                        ctx.local_video_ssrc,
                                        ssrc,
                                        &video_tx_shared.cname,
                                        stream,
                                        polled,
                                        &video_dec_tx,
                                        &av_sync,
                                        &ctx.remote_camera_epoch,
                                        now,
                                    );
                                }
                            }
                            Err(err) => {
                                video_srtp_err_count = video_srtp_err_count.wrapping_add(1);
                                if video_srtp_err_count == 1 || video_srtp_err_count.is_multiple_of(100) {
                                    tracing::warn!(
                                        count = video_srtp_err_count,
                                        error = %err,
                                        payload_len = payload.len(),
                                        "Video SRTP unprotect_rtp failed"
                                    );
                                }
                            }
                        }
                    }
                    Ok(ZrtpPacket::RelayRtcpIn { is_video: false, payload, .. }) => {
                        match audio_rx_srtp.unprotect_rtcp(&payload) {
                            Ok(plain) => {
                                audio_rtcp_rx_packets = audio_rtcp_rx_packets.wrapping_add(1);
                                let afb = parse_rtcp_feedback(&plain);
                                if let (Some(mid32), Some(sr_ts)) = (afb.sr_ntp_mid32, afb.sr_rtp_ts)
                                {
                                    av_sync.on_audio_sr(mid32, sr_ts, codec.sample_rate);
                                }
                            }
                            Err(err) => {
                                audio_srtcp_err_count = audio_srtcp_err_count.wrapping_add(1);
                                if audio_srtcp_err_count == 1 || audio_srtcp_err_count.is_multiple_of(100) {
                                    tracing::warn!(
                                        count = audio_srtcp_err_count,
                                        error = %err,
                                        payload_len = payload.len(),
                                        "Audio SRTCP unprotect_rtcp failed"
                                    );
                                }
                            }
                        }
                    }
                    Ok(ZrtpPacket::RelayRtcpIn { is_video: true, payload, .. }) => {
                        match video_rx_srtp.unprotect_rtcp(&payload) {
                            Ok(plain) => {
                                video_rtcp_rx_packets = video_rtcp_rx_packets.wrapping_add(1);
                                if video_rtcp_rx_packets == 1 {
                                    tracing::info!(
                                        payload_len = plain.len(),
                                        "Received first video RTCP packet"
                                    );
                                }
                                let fb = parse_rtcp_feedback_for_ssrc(
                                    &plain,
                                    Some(ctx.local_video_ssrc),
                                );
                                let now = Instant::now();
                                if let Some(mid32) = fb.sr_ntp_mid32 {
                                    if let Some(sr_ssrc) = fb.sr_sender_ssrc
                                        && let Some(stream) = video_streams.get_mut(&sr_ssrc)
                                    {
                                        stream.last_sr_ntp_mid32 = Some(mid32);
                                        stream.last_sr_rtp_ts = fb.sr_rtp_ts;
                                        stream.last_sr_received_at = Some(now);
                                    } else if video_streams.len() == 1
                                        && let Some(stream) = video_streams.values_mut().next()
                                    {
                                        stream.last_sr_ntp_mid32 = Some(mid32);
                                        stream.last_sr_rtp_ts = fb.sr_rtp_ts;
                                        stream.last_sr_received_at = Some(now);
                                    }
                                }
                                if !fb.nack_seqs.is_empty() {
                                    let retransmits: Vec<Vec<u8>> = video_tx_shared
                                        .sent_cache
                                        .lock()
                                        .map(|cache| {
                                            fb.nack_seqs
                                                .iter()
                                                .filter_map(|&seq| cache.get(seq).map(<[u8]>::to_vec))
                                                .collect()
                                        })
                                        .unwrap_or_default();
                                    for protected in retransmits {
                                        let _ = relay.handle().try_send_packet(
                                            &ZrtpPacket::RelayMediaOut {
                                                media_type: RelayMediaOutKind::VideoRtp,
                                                token: relay.token(),
                                                payload: protected,
                                            },
                                        );
                                    }
                                }
                                let max_bps = video_tx_shared.max_bitrate_bps;
                                if let Some(remb) = fb.remb_bitrate_bps {
                                    let next = remb
                                        .min(u64::from(max_bps))
                                        .max(u64::from(VIDEO_MIN_BITRATE))
                                        as u32;
                                    video_tx_shared
                                        .target_bitrate_bps
                                        .store(next, Ordering::Release);
                                } else if let Some(loss) = fb.rr_fraction_lost {
                                    let cur = video_tx_shared
                                        .target_bitrate_bps
                                        .load(Ordering::Acquire);
                                    let next = if loss >= 25 {
                                        (cur.saturating_mul(85) / 100).max(VIDEO_MIN_BITRATE)
                                    } else if loss <= 5 {
                                        let cap = max_bps;
                                        if cur < cap {
                                            (cur.saturating_mul(110) / 100).min(cap)
                                        } else {
                                            cur
                                        }
                                    } else {
                                        cur
                                    };
                                    video_tx_shared
                                        .target_bitrate_bps
                                        .store(next, Ordering::Release);
                                }
                                if fb.keyframe_requested {
                                    let allow_kf = video_tx_shared
                                        .last_peer_pli_at
                                        .lock()
                                        .map(|mut last| {
                                            let ok = last.is_none_or(|t| {
                                                now.saturating_duration_since(t)
                                                    >= INCOMING_PLI_COOLDOWN
                                            });
                                            if ok {
                                                *last = Some(now);
                                            }
                                            ok
                                        })
                                        .unwrap_or(false);
                                    if allow_kf
                                        && let Ok(mut guard) = ctx.video_tx.lock()
                                        && let Some(ctrl) = guard.as_mut()
                                    {
                                        ctrl.force_keyframe.store(true, Ordering::Release);
                                    }
                                }
                            }
                            Err(err) => {
                                video_srtcp_err_count = video_srtcp_err_count.wrapping_add(1);
                                if video_srtcp_err_count == 1 || video_srtcp_err_count.is_multiple_of(100) {
                                    tracing::warn!(
                                        count = video_srtcp_err_count,
                                        error = %err,
                                        payload_len = payload.len(),
                                        "Video SRTCP unprotect_rtcp failed"
                                    );
                                }
                            }
                        }
                    }
                    Ok(ZrtpPacket::InCallPingPong { seq, sub_cmd: 11, body, .. }) => {
                        let pong = ZrtpPacket::InCallPingPong {
                            seq,
                            user_id: relay.handle().user_id,
                            token: relay.token(),
                            sub_cmd: 16,
                            body,
                        };
                        let _ = relay.handle().try_send_packet(&pong);
                    }
                    Ok(ZrtpPacket::EndCallReq { .. }) => {
                        termination_reason = "Cuộc gọi đã kết thúc.".to_string();
                        break;
                    }
                    Ok(ZrtpPacket::GroupControl { cmd, sub_cmd, .. }) => {
                        tracing::debug!(cmd, sub_cmd, "Received ZRTC GroupControl packet");
                    }
                    Ok(_) => {}
                    Err(err) => {
                        tracing::warn!(error = %err, "ZRTC relay receive error; attempting reconnect");
                        if try_reconnect_relay(
                            &inner,
                            &ctx,
                            &mut relay,
                            &reconnect,
                            &video_tx_shared,
                            &mut video_streams,
                            &mut reconnect_attempts,
                        )
                        .await
                        {
                            last_any_rx_at = Instant::now();
                            unstable_reported = false;
                            change_addr_sent = false;
                        } else if !ctx.cancelled.load(Ordering::Acquire) {
                            termination_reason = "Mất kết nối máy chủ cuộc gọi.".to_string();
                            break;
                        } else {
                            break;
                        }
                    }
                }
            }
        }
    }

    drop(video_dec_tx);
    let _ = relay.send_end_call().await;
    tracing::info!(
        audio_rx_packets,
        video_rx_packets,
        audio_rtcp_rx_packets,
        video_rtcp_rx_packets,
        audio_tx_packets = audio_tx_packets.load(Ordering::Relaxed),
        video_tx_packets = video_tx_shared.tx_packets.load(Ordering::Relaxed),
        video_decoded_frames = video_decoded_frames.load(Ordering::Relaxed),
        audio_srtp_err_count,
        video_srtp_err_count,
        audio_srtcp_err_count,
        video_srtcp_err_count,
        "VoIP media session teardown summary"
    );
    teardown_active_call(&inner, ctx.call_seq, termination_reason, false).await;
}

struct AudioRxStream {
    jitter: AudioJitterBuffer,
    opus_dec: Option<OpusDecoder>,
    last_pkt_at: Instant,
    highest_seq: Option<u16>,
}

impl AudioRxStream {
    fn new(codec: &NegotiatedAudioCodec) -> Self {
        let opus_dec = OpusDecoder::new(codec.sample_rate as i32, usize::from(codec.channels)).ok();
        Self {
            jitter: AudioJitterBuffer::new(2),
            opus_dec,
            last_pkt_at: Instant::now(),
            highest_seq: None,
        }
    }
}

struct VideoRxStream {
    reorder: VideoReorderBuffer,
    depacketizer: H264Depacketizer,
    last_pli_sent: Option<Instant>,
    last_sr_ntp_mid32: Option<u32>,
    last_sr_rtp_ts: Option<u32>,
    last_sr_received_at: Option<Instant>,
    last_pkt_at: Instant,
    last_rr_sent_at: Option<Instant>,
    created_at: Instant,
    last_rr_stats: VideoReorderStats,
    rotation_deg: u16,
}

impl VideoRxStream {
    fn new(now: Instant) -> Self {
        Self {
            reorder: VideoReorderBuffer::with_skip_timeout(VIDEO_REORDER_SKIP_TIMEOUT),
            depacketizer: H264Depacketizer::new_strict(),
            last_pli_sent: None,
            last_sr_ntp_mid32: None,
            last_sr_rtp_ts: None,
            last_sr_received_at: None,
            last_pkt_at: now,
            last_rr_sent_at: None,
            created_at: now,
            last_rr_stats: VideoReorderStats::default(),
            rotation_deg: 0,
        }
    }
}

fn compute_lsr_dlsr(
    last_sr_ntp_mid32: Option<u32>,
    last_sr_received_at: Option<Instant>,
    now: Instant,
) -> (u32, u32) {
    let (Some(lsr), Some(recv_at)) = (last_sr_ntp_mid32, last_sr_received_at) else {
        return (0, 0);
    };
    let dlsr_f = now.saturating_duration_since(recv_at).as_secs_f64() * 65_536.0;
    let dlsr = if dlsr_f >= f64::from(u32::MAX) {
        u32::MAX
    } else {
        dlsr_f.round() as u32
    };
    (lsr, dlsr)
}

fn select_video_encode_tier(bitrate_bps: u32) -> (u32, u32) {
    if bitrate_bps >= 900_000 {
        (1280, 720)
    } else if bitrate_bps >= 500_000 {
        (848, 480)
    } else {
        (640, 368)
    }
}

fn select_video_encode_tier_hysteresis(current: (u32, u32), bitrate_bps: u32) -> (u32, u32) {
    match current {
        (640, 368) => {
            if bitrate_bps >= 980_000 {
                (1280, 720)
            } else if bitrate_bps >= 560_000 {
                (848, 480)
            } else {
                (640, 368)
            }
        }
        (848, 480) => {
            if bitrate_bps >= 980_000 {
                (1280, 720)
            } else if bitrate_bps < 440_000 {
                (640, 368)
            } else {
                (848, 480)
            }
        }
        (1280, 720) => {
            if bitrate_bps < 440_000 {
                (640, 368)
            } else if bitrate_bps < 820_000 {
                (848, 480)
            } else {
                (1280, 720)
            }
        }
        _ => select_video_encode_tier(bitrate_bps),
    }
}

fn send_video_compound_rtcp(
    relay: &ZrtpRelaySession,
    rtcp_srtp: &Arc<Mutex<SrtpContext>>,
    compound: &[u8],
) {
    if compound.is_empty() {
        return;
    }
    let protected_opt = rtcp_srtp
        .lock()
        .ok()
        .and_then(|mut srtp| srtp.protect_rtcp(compound).ok());
    if let Some(protected) = protected_opt {
        let _ = relay.handle().try_send_packet(&ZrtpPacket::RelayMediaOut {
            media_type: RelayMediaOutKind::VideoRtcp,
            token: relay.token(),
            payload: protected,
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn maybe_send_video_pli(
    relay: &ZrtpRelaySession,
    rtcp_srtp: &Arc<Mutex<SrtpContext>>,
    local_ssrc: u32,
    media_ssrc: u32,
    cname: &str,
    stream: &mut VideoRxStream,
    now: Instant,
    force_immediate: bool,
) {
    if !force_immediate
        && stream
            .last_pli_sent
            .is_some_and(|t| now.saturating_duration_since(t) < PLI_THROTTLE_INTERVAL)
    {
        return;
    }
    stream.last_pli_sent = Some(now);
    let (lsr, dlsr) = compute_lsr_dlsr(stream.last_sr_ntp_mid32, stream.last_sr_received_at, now);
    let stats = stream.last_rr_stats;
    let rr = build_rtcp_rr_full(
        local_ssrc,
        media_ssrc,
        stats.fraction_lost,
        stats.cumulative_lost,
        stats.highest_seq_ext,
        stats.jitter,
        lsr,
        dlsr,
    );
    let sdes = build_rtcp_sdes_cname(local_ssrc, cname);
    let pli = build_rtcp_pli(local_ssrc, media_ssrc);
    let compound = build_compound_rtcp(&[&rr, &sdes, &pli]);
    send_video_compound_rtcp(relay, rtcp_srtp, &compound);
}

#[allow(clippy::too_many_arguments)]
fn process_video_reorder_poll(
    relay: &ZrtpRelaySession,
    rtcp_srtp: &Arc<Mutex<SrtpContext>>,
    local_ssrc: u32,
    media_ssrc: u32,
    cname: &str,
    stream: &mut VideoRxStream,
    polled: VideoReorderPoll,
    video_dec_tx: &std::sync::mpsc::SyncSender<VideoDecMsg>,
    av_sync: &AvSyncClock,
    remote_camera_epoch: &AtomicU64,
    now: Instant,
) {
    let mut need_flush_pli = polled.unrecoverable_gap;
    if polled.unrecoverable_gap {
        stream.depacketizer.request_keyframe_gate();
        let _ = video_dec_tx.try_send(VideoDecMsg::Flush { ssrc: media_ssrc });
    }
    let mut overflowed = false;
    'packets: for pkt in polled.ready_packets {
        let pkt_ts = pkt.timestamp;
        for annex_b in stream.depacketizer.push_rtp_all(&pkt) {
            let playout_delay_ms = av_sync.compute_video_playout_delay_ms(
                stream.last_sr_ntp_mid32,
                stream.last_sr_rtp_ts,
                pkt_ts,
            );
            let epoch = remote_camera_epoch.load(Ordering::Acquire);
            match video_dec_tx.try_send(VideoDecMsg::Frame {
                ssrc: media_ssrc,
                annex_b,
                rtp_ts: pkt_ts,
                rotation_deg: stream.rotation_deg,
                epoch,
                playout_delay_ms,
            }) {
                Ok(()) => {}
                Err(std::sync::mpsc::TrySendError::Full(_)) => {
                    overflowed = true;
                    break 'packets;
                }
                Err(std::sync::mpsc::TrySendError::Disconnected(_)) => {}
            }
        }
    }
    if overflowed {
        stream.depacketizer.request_keyframe_gate();
        let _ = video_dec_tx.try_send(VideoDecMsg::Flush { ssrc: media_ssrc });
        need_flush_pli = true;
    }
    if need_flush_pli {
        maybe_send_video_pli(
            relay,
            rtcp_srtp,
            local_ssrc,
            media_ssrc,
            cname,
            stream,
            now,
            false,
        );
    }
    if !polled.nack_seqs.is_empty() {
        let (lsr, dlsr) =
            compute_lsr_dlsr(stream.last_sr_ntp_mid32, stream.last_sr_received_at, now);
        let stats = stream.last_rr_stats;
        let rr = build_rtcp_rr_full(
            local_ssrc,
            media_ssrc,
            stats.fraction_lost,
            stats.cumulative_lost,
            stats.highest_seq_ext,
            stats.jitter,
            lsr,
            dlsr,
        );
        let sdes = build_rtcp_sdes_cname(local_ssrc, cname);
        let nack = build_rtcp_nack(local_ssrc, media_ssrc, &polled.nack_seqs);
        let compound = build_compound_rtcp(&[&rr, &sdes, &nack]);
        send_video_compound_rtcp(relay, rtcp_srtp, &compound);
    }
}

fn decode_audio_payload(
    opus_dec: &mut Option<OpusDecoder>,
    pt: u8,
    payload: &[u8],
    codec: &NegotiatedAudioCodec,
    out: &mut [f32],
) -> usize {
    let ch = usize::from(codec.channels);
    match pt {
        PCMU_PAYLOAD_TYPE => decode_g711_resampled(payload, true, codec.sample_rate, ch, out),
        PCMA_PAYLOAD_TYPE => decode_g711_resampled(payload, false, codec.sample_rate, ch, out),
        _ => {
            let Some(dec) = opus_dec.as_mut() else {
                return 0;
            };
            let max_frame = (codec.sample_rate as usize * 120) / 1000;
            match dec.decode(payload, max_frame, out) {
                Ok(samples_per_ch) => samples_per_ch * ch,
                Err(_) => 0,
            }
        }
    }
}

fn decode_audio_plc(
    opus_dec: &mut Option<OpusDecoder>,
    codec: &NegotiatedAudioCodec,
    out: &mut [f32],
) -> usize {
    let ch = usize::from(codec.channels);
    if matches!(codec.kind, AudioCodecKind::Pcmu | AudioCodecKind::Pcma) {
        let total = codec.frame_samples * ch;
        out[..total].fill(0.0);
        return total;
    }
    let Some(dec) = opus_dec.as_mut() else {
        return 0;
    };
    match dec.decode(&[], codec.frame_samples, out) {
        Ok(samples_per_ch) => samples_per_ch * ch,
        Err(_) => 0,
    }
}

fn decode_g711_resampled(
    payload: &[u8],
    is_ulaw: bool,
    target_rate: u32,
    target_channels: usize,
    out: &mut [f32],
) -> usize {
    if payload.is_empty() {
        return 0;
    }
    let ratio = (target_rate / 8_000).max(1) as usize;
    let mut written = 0usize;
    for &b in payload {
        let s = if is_ulaw { ulaw_decode(b) } else { alaw_decode(b) };
        let f = f32::from(s) / 32_768.0;
        for _ in 0..ratio {
            for _ in 0..target_channels {
                if written < out.len() {
                    out[written] = f;
                    written += 1;
                }
            }
        }
    }
    written
}

fn encode_audio_frame(
    encoder: &mut Option<OpusEncoder>,
    frame_f32: &[f32],
    codec: &NegotiatedAudioCodec,
    opus_out: &mut [u8],
) -> Option<Vec<u8>> {
    match codec.kind {
        AudioCodecKind::Opus16kMono | AudioCodecKind::Opus48kStereo => {
            let enc = encoder.as_mut()?;
            enc.encode(frame_f32, codec.frame_samples, opus_out)
                .ok()
                .map(|len| opus_out[..len].to_vec())
        }
        AudioCodecKind::Pcmu => Some(
            frame_f32
                .iter()
                .map(|&s| {
                    let sample = (s.clamp(-1.0, 1.0) * 32_767.0) as i16;
                    ulaw_encode(sample)
                })
                .collect(),
        ),
        AudioCodecKind::Pcma => Some(
            frame_f32
                .iter()
                .map(|&s| {
                    let sample = (s.clamp(-1.0, 1.0) * 32_767.0) as i16;
                    alaw_encode(sample)
                })
                .collect(),
        ),
    }
}

fn try_send_audio_rtp(
    relay: &ZrtpRelayHandle,
    tx_srtp: &mut SrtpContext,
    local_ssrc: u32,
    payload_type: u8,
    seq: u16,
    rtp_ts: u32,
    payload: Vec<u8>,
) -> Option<usize> {
    let payload_len = payload.len();
    let rtp = RtpPacket {
        version: 2,
        padding: false,
        extension: false,
        marker: false,
        payload_type,
        sequence_number: seq,
        timestamp: rtp_ts,
        ssrc: local_ssrc,
        csrc: Vec::new(),
        extension_profile: 0,
        extension_data: Vec::new(),
        payload,
    };
    let protected = tx_srtp.protect_rtp(&rtp.encode()).ok()?;
    let _ = relay.try_send_packet(&ZrtpPacket::RelayMediaOut {
        media_type: RelayMediaOutKind::AudioRtp,
        token: relay.token(),
        payload: protected,
    });
    Some(payload_len)
}

fn maybe_send_audio_sr(
    relay: &ZrtpRelayHandle,
    audio_rtcp_tx_srtp: &Arc<Mutex<SrtpContext>>,
    local_ssrc: u32,
    rtp_ts: u32,
    pkt_count: u32,
    octet_count: u32,
    last_sr: &mut Instant,
) {
    if last_sr.elapsed() < RELAY_KEEPALIVE_INTERVAL {
        return;
    }
    *last_sr = Instant::now();
    let (ntp_sec, ntp_frac) = current_ntp_timestamp();
    let sr = build_rtcp_sr(
        local_ssrc,
        ntp_sec,
        ntp_frac,
        rtp_ts,
        pkt_count,
        octet_count,
    );
    let protected_rtcp = audio_rtcp_tx_srtp
        .lock()
        .ok()
        .and_then(|mut rtcp_srtp| rtcp_srtp.protect_rtcp(&sr).ok());
    if let Some(protected_rtcp) = protected_rtcp {
        let _ = relay.try_send_packet(&ZrtpPacket::RelayMediaOut {
            media_type: RelayMediaOutKind::AudioRtcp,
            token: relay.token(),
            payload: protected_rtcp,
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn start_audio_tx_worker(
    inner: Arc<NativeVoipInner>,
    ctx: Arc<ActiveCallContext>,
    relay: Arc<ZrtpRelayHandle>,
    srtp_cfg: SrtpConfig,
    audio_rtcp_tx_srtp: Arc<Mutex<SrtpContext>>,
    codec: NegotiatedAudioCodec,
    local_ssrc: u32,
    local_mic_level_bits: Arc<AtomicU32>,
    audio_tx_packets: Arc<AtomicU32>,
) {
    let ctx_for_guard = Arc::clone(&ctx);
    let Ok(handle) = std::thread::Builder::new()
        .name("zalo-voip-aud-tx".to_string())
        .spawn(move || {
            let (
                mut cur_mic_id,
                noise_gate_flag,
                auto_gain_flag,
                mic_rev_atomic,
            ) = {
                let Ok(cfg) = inner.audio_settings.lock() else {
                    return;
                };
                (
                    cfg.mic_device_id,
                    Arc::clone(&cfg.noise_gate),
                    Arc::clone(&cfg.auto_gain),
                    Arc::clone(&cfg.mic_rev),
                )
            };
            let mut last_mic_rev = mic_rev_atomic.load(Ordering::Acquire);

            let (mut pcm_tx, mut pcm_rx) = std::sync::mpsc::sync_channel::<Vec<i16>>(16);
            let mut capture = match VoipPcmCapture::start(
                cur_mic_id,
                codec.sample_rate,
                codec.channels,
                pcm_tx.clone(),
            ) {
                Ok(cap) => Some(cap),
                Err(err) => {
                    tracing::warn!(error = %err, "VoIP mic capture unavailable; continuing RX-only");
                    let _ = inner.event_tx.send(AppEvent::Toast {
                        text: format!("Không mở được micro: {err}"),
                        is_error: false,
                    });
                    None
                }
            };

            let mut encoder = match codec.kind {
                AudioCodecKind::Opus16kMono | AudioCodecKind::Opus48kStereo => {
                    match OpusEncoder::new(
                        codec.sample_rate as i32,
                        usize::from(codec.channels),
                        Application::Voip,
                    ) {
                        Ok(mut enc) => {
                            enc.complexity = 10;
                            enc.use_dtx = false;
                            enc.use_inband_fec = true;
                            enc.packet_loss_perc = 5;
                            enc.bitrate_bps = codec.bitrate_bps;
                            Some(enc)
                        }
                        Err(err) => {
                            tracing::warn!(error = %err, "Failed to initialize OpusEncoder");
                            None
                        }
                    }
                }
                AudioCodecKind::Pcmu | AudioCodecKind::Pcma => None,
            };

            let mut dsp = VoipAudioDsp::new(
                codec.sample_rate,
                codec.channels,
                noise_gate_flag.load(Ordering::Acquire),
                auto_gain_flag.load(Ordering::Acquire),
                Some(Arc::clone(&ctx.echo_ref)),
            );
            let mut tx_srtp = SrtpContext::new(srtp_cfg);

            let frame_total_samples = codec.frame_samples * usize::from(codec.channels);
            let mut pcm_accum: Vec<i16> = Vec::with_capacity(frame_total_samples * 2);
            let mut frame_f32: Vec<f32> = Vec::with_capacity(frame_total_samples);
            let mut opus_out = [0u8; 1275];
            let mut seq: u16 = (generate_random_u32() & 0xffff) as u16;
            let mut rtp_ts: u32 = generate_random_u32();
            let mut pkt_count: u32 = 0;
            let mut octet_count: u32 = 0;
            let mut last_sr = Instant::now();
            let mut last_audio_tx_at = Instant::now();

            while !ctx.cancelled.load(Ordering::Acquire) {
                maybe_send_audio_sr(
                    &relay,
                    &audio_rtcp_tx_srtp,
                    local_ssrc,
                    rtp_ts,
                    pkt_count,
                    octet_count,
                    &mut last_sr,
                );
                let cur_rev = mic_rev_atomic.load(Ordering::Acquire);
                if cur_rev != last_mic_rev {
                    last_mic_rev = cur_rev;
                    cur_mic_id = inner
                        .audio_settings
                        .lock()
                        .ok()
                        .and_then(|s| s.mic_device_id);
                    if let Some(cap) = capture.take() {
                        cap.stop();
                    }
                    let (new_tx, new_rx) = std::sync::mpsc::sync_channel::<Vec<i16>>(16);
                    pcm_tx = new_tx;
                    pcm_rx = new_rx;
                    pcm_accum.clear();
                    capture = VoipPcmCapture::start(
                        cur_mic_id,
                        codec.sample_rate,
                        codec.channels,
                        pcm_tx.clone(),
                    )
                    .ok();
                }

                dsp.set_flags(
                    noise_gate_flag.load(Ordering::Acquire),
                    auto_gain_flag.load(Ordering::Acquire),
                );

                match pcm_rx.recv_timeout(Duration::from_millis(25)) {
                    Ok(chunk) => {
                        pcm_accum.extend_from_slice(&chunk);
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        if capture.is_none() {
                            local_mic_level_bits.store(0.0f32.to_bits(), Ordering::Release);
                            if last_audio_tx_at.elapsed() >= Duration::from_millis(200) {
                                frame_f32.clear();
                                frame_f32.resize(frame_total_samples, 0.0);
                                if let Some(payload) = encode_audio_frame(
                                    &mut encoder,
                                    &frame_f32,
                                    &codec,
                                    &mut opus_out,
                                ) {
                                    if let Some(len) = try_send_audio_rtp(
                                        &relay,
                                        &mut tx_srtp,
                                        local_ssrc,
                                        codec.payload_type,
                                        seq,
                                        rtp_ts,
                                        payload,
                                    ) {
                                        pkt_count = pkt_count.wrapping_add(1);
                                        octet_count = octet_count.wrapping_add(len as u32);
                                        audio_tx_packets.fetch_add(1, Ordering::Relaxed);
                                        last_audio_tx_at = Instant::now();
                                    }
                                    seq = seq.wrapping_add(1);
                                }
                                rtp_ts = rtp_ts.wrapping_add(codec.frame_samples as u32);
                            }
                            std::thread::sleep(Duration::from_millis(20));
                        }
                        continue;
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                        if ctx.cancelled.load(Ordering::Acquire) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(20));
                        continue;
                    }
                }

                while pcm_accum.len() >= frame_total_samples {
                    if ctx.cancelled.load(Ordering::Acquire) {
                        break;
                    }
                    let drain_frame: Vec<i16> = pcm_accum.drain(..frame_total_samples).collect();
                    let mic_muted = ctx.mic_muted.load(Ordering::Acquire);
                    if mic_muted {
                        local_mic_level_bits.store(0.0f32.to_bits(), Ordering::Release);
                        if last_audio_tx_at.elapsed() >= Duration::from_millis(200) {
                            frame_f32.clear();
                            frame_f32.resize(frame_total_samples, 0.0);
                            if let Some(payload) = encode_audio_frame(
                                &mut encoder,
                                &frame_f32,
                                &codec,
                                &mut opus_out,
                            ) {
                                if let Some(len) = try_send_audio_rtp(
                                    &relay,
                                    &mut tx_srtp,
                                    local_ssrc,
                                    codec.payload_type,
                                    seq,
                                    rtp_ts,
                                    payload,
                                ) {
                                    pkt_count = pkt_count.wrapping_add(1);
                                    octet_count = octet_count.wrapping_add(len as u32);
                                    audio_tx_packets.fetch_add(1, Ordering::Relaxed);
                                    last_audio_tx_at = Instant::now();
                                }
                                seq = seq.wrapping_add(1);
                            }
                        }
                        rtp_ts = rtp_ts.wrapping_add(codec.frame_samples as u32);
                        maybe_send_audio_sr(
                            &relay,
                            &audio_rtcp_tx_srtp,
                            local_ssrc,
                            rtp_ts,
                            pkt_count,
                            octet_count,
                            &mut last_sr,
                        );
                        continue;
                    }

                    let level = dsp.process_i16_frame(&drain_frame, &mut frame_f32);
                    local_mic_level_bits.store(level.to_bits(), Ordering::Release);

                    if let Some(payload) =
                        encode_audio_frame(&mut encoder, &frame_f32, &codec, &mut opus_out)
                    {
                        if let Some(len) = try_send_audio_rtp(
                            &relay,
                            &mut tx_srtp,
                            local_ssrc,
                            codec.payload_type,
                            seq,
                            rtp_ts,
                            payload,
                        ) {
                            pkt_count = pkt_count.wrapping_add(1);
                            octet_count = octet_count.wrapping_add(len as u32);
                            audio_tx_packets.fetch_add(1, Ordering::Relaxed);
                            last_audio_tx_at = Instant::now();
                        }
                        seq = seq.wrapping_add(1);
                    }
                    rtp_ts = rtp_ts.wrapping_add(codec.frame_samples as u32);
                    maybe_send_audio_sr(
                        &relay,
                        &audio_rtcp_tx_srtp,
                        local_ssrc,
                        rtp_ts,
                        pkt_count,
                        octet_count,
                        &mut last_sr,
                    );
                }
            }
            if let Some(cap) = capture {
                cap.stop();
            }
        })
    else {
        return;
    };

    if let Ok(mut guard) = ctx_for_guard.media_threads.lock() {
        guard.push(handle);
    }
}

fn start_video_tx_worker(
    inner: Arc<NativeVoipInner>,
    ctx: Arc<ActiveCallContext>,
    relay: Arc<ZrtpRelayHandle>,
    tx_shared: VideoTxSessionState,
    video_device_name: Option<String>,
) -> anyhow::Result<VideoTxControl> {
    let (mut nv12_tx, mut nv12_rx) = std::sync::mpsc::sync_channel::<(u32, u32, Vec<u8>)>(2);
    let mut webcam = Some(WebcamCaptureSession::start_for_voip(
        video_device_name.as_deref(),
        VIDEO_CAPTURE_WIDTH,
        VIDEO_CAPTURE_HEIGHT,
        nv12_tx.clone(),
    )?);

    let video_rev_atomic = inner
        .audio_settings
        .lock()
        .map(|s| Arc::clone(&s.video_rev))
        .unwrap_or_else(|_| Arc::new(AtomicU64::new(1)));
    let mut last_video_rev = video_rev_atomic.load(Ordering::Acquire);

    let stop_flag = Arc::new(AtomicBool::new(false));
    let force_keyframe = Arc::new(AtomicBool::new(true));
    let stop_w = Arc::clone(&stop_flag);
    let kf_w = Arc::clone(&force_keyframe);
    let local_ssrc = ctx.local_video_ssrc;

    let worker = std::thread::Builder::new()
        .name("zalo-voip-vid-tx".to_string())
        .spawn(move || {
            let mut encoder: Option<(u32, u32, VoipH264Encoder)> = None;
            let target_fps = tx_shared
                .max_fps
                .map_or(VIDEO_TARGET_FPS, |f| f.clamp(10, VIDEO_TARGET_FPS));
            let frame_interval = if target_fps == VIDEO_TARGET_FPS {
                VIDEO_FRAME_INTERVAL
            } else {
                Duration::from_secs_f64(1.0 / f64::from(target_fps))
            };
            let au_ts_step = 90_000 / target_fps.max(1);
            let mut next_encode_at = Instant::now();
            let mut last_preview: Option<Instant> = None;
            let mut last_sr_sent = Instant::now();
            let init_bitrate = tx_shared.target_bitrate_bps.load(Ordering::Acquire);
            let (mut active_tier_w, mut active_tier_h) = select_video_encode_tier(init_bitrate);
            let mut last_tier_change = Instant::now();
            let mut encode_err_count: u64 = 0;
            let mut consecutive_encode_errs: u32 = 0;
            let mut first_encoded_at: Option<Instant> = None;
            let mut sent_backup_kf = false;
            let mut logged_first_tx_frame = false;
            let mut failure_toast: Option<&'static str> = None;

            while !stop_w.load(Ordering::Acquire) && !ctx.cancelled.load(Ordering::Acquire) {
                let cur_video_rev = video_rev_atomic.load(Ordering::Acquire);
                if cur_video_rev != last_video_rev {
                    last_video_rev = cur_video_rev;
                    let new_dev = inner
                        .audio_settings
                        .lock()
                        .ok()
                        .and_then(|s| s.video_device_name.clone());
                    if let Some(old_cam) = webcam.take() {
                        old_cam.stop();
                    }
                    let (new_tx, new_rx) =
                        std::sync::mpsc::sync_channel::<(u32, u32, Vec<u8>)>(2);
                    match WebcamCaptureSession::start_for_voip(
                        new_dev.as_deref(),
                        VIDEO_CAPTURE_WIDTH,
                        VIDEO_CAPTURE_HEIGHT,
                        new_tx.clone(),
                    ) {
                        Ok(new_cam) => {
                            nv12_tx = new_tx;
                            nv12_rx = new_rx;
                            webcam = Some(new_cam);
                            kf_w.store(true, Ordering::Release);
                        }
                        Err(err) => {
                            tracing::warn!(error = %err, "Failed to hot-swap VoIP camera");
                            failure_toast = Some("Không thể chuyển sang camera đã chọn.");
                            break;
                        }
                    }
                }
                let _ = &nv12_tx;
                let Some(cam_ref) = webcam.as_ref() else {
                    failure_toast = Some("Camera đã ngắt kết nối.");
                    break;
                };
                if cam_ref.is_disconnected() {
                    failure_toast = Some("Camera đã ngắt kết nối.");
                    break;
                }
                if last_sr_sent.elapsed() >= RELAY_KEEPALIVE_INTERVAL {
                    last_sr_sent = Instant::now();
                    let sr_rtp_ts = tx_shared.rtp_ts_offset.wrapping_add(
                        (tx_shared.base_instant.elapsed().as_secs_f64() * 90_000.0) as u32,
                    );
                    let (ntp_sec, ntp_frac) = current_ntp_timestamp();
                    let sr = build_rtcp_sr(
                        local_ssrc,
                        ntp_sec,
                        ntp_frac,
                        sr_rtp_ts,
                        tx_shared.tx_packets.load(Ordering::Relaxed),
                        tx_shared.tx_octets.load(Ordering::Relaxed),
                    );
                    let sdes = build_rtcp_sdes_cname(local_ssrc, &tx_shared.cname);
                    let compound = build_compound_rtcp(&[&sr, &sdes]);
                    let protected_opt = tx_shared
                        .rtcp_srtp
                        .lock()
                        .ok()
                        .and_then(|mut srtp| srtp.protect_rtcp(&compound).ok());
                    if let Some(protected) = protected_opt {
                        let _ = relay.try_send_packet(&ZrtpPacket::RelayMediaOut {
                            media_type: RelayMediaOutKind::VideoRtcp,
                            token: relay.token(),
                            payload: protected,
                        });
                    }
                }
                match nv12_rx.recv_timeout(Duration::from_millis(25)) {
                    Ok((w, h, nv12)) => {
                        if last_preview.is_none_or(|t| t.elapsed() >= VIDEO_PREVIEW_INTERVAL)
                            && let Some((pw, ph, rgba)) =
                                webcam.as_ref().and_then(|cam| cam.latest_frame())
                        {
                            last_preview = Some(Instant::now());
                            let _ = inner.event_tx.send(AppEvent::VoipVideoFrame {
                                is_local: true,
                                ssrc: local_ssrc,
                                width: pw,
                                height: ph,
                                rgba,
                            });
                            inner.egui_ctx.request_repaint();
                        }

                        let now = Instant::now();
                        if now < next_encode_at {
                            continue;
                        }
                        next_encode_at += frame_interval;
                        if now > next_encode_at + frame_interval * 2 {
                            next_encode_at = now;
                        }

                        let cur_bitrate = tx_shared.target_bitrate_bps.load(Ordering::Acquire);
                        let desired_tier = select_video_encode_tier_hysteresis(
                            (active_tier_w, active_tier_h),
                            cur_bitrate,
                        );
                        if desired_tier != (active_tier_w, active_tier_h)
                            && last_tier_change.elapsed() >= Duration::from_secs(4)
                        {
                            active_tier_w = desired_tier.0;
                            active_tier_h = desired_tier.1;
                            last_tier_change = now;
                        }
                        let cap_w = tx_shared
                            .max_width
                            .filter(|&mw| mw >= 160)
                            .map_or(active_tier_w, |mw| active_tier_w.min(mw));
                        let cap_h = tx_shared
                            .max_height
                            .filter(|&mh| mh >= 120)
                            .map_or(active_tier_h, |mh| active_tier_h.min(mh));
                        let (enc_w, enc_h) = fit_voip_encode_dimensions(w, h, cap_w, cap_h);
                        let scaled_buf;
                        let (src_nv12, src_w, src_h): (&[u8], u32, u32) = if enc_w != w || enc_h != h
                        {
                            match scale_nv12_bilinear(&nv12, w, h, enc_w, enc_h) {
                                Ok(buf) => {
                                    scaled_buf = buf;
                                    (&scaled_buf, enc_w, enc_h)
                                }
                                Err(_) => (&nv12, w, h),
                            }
                        } else {
                            (&nv12, w, h)
                        };

                        let need_recreate =
                            !matches!(encoder, Some((ew, eh, _)) if ew == src_w && eh == src_h);
                        if need_recreate {
                            if let Some((_, _, mut old_enc)) = encoder.take() {
                                old_enc.flush();
                            }
                            match VoipH264Encoder::new(src_w, src_h, target_fps, cur_bitrate) {
                                Ok(created) => {
                                    encoder = Some((src_w, src_h, created));
                                    kf_w.store(true, Ordering::Release);
                                }
                                Err(err) => {
                                    tracing::warn!(error = %err, "Failed to init VoIP H.264 encoder");
                                    failure_toast = Some("Không thể tiếp tục phát video từ camera.");
                                    break;
                                }
                            }
                        }
                        let Some((_, _, enc)) = encoder.as_mut() else {
                            failure_toast = Some("Không thể tiếp tục phát video từ camera.");
                            break;
                        };
                        enc.set_bitrate(cur_bitrate);

                        if !sent_backup_kf
                            && first_encoded_at
                                .is_some_and(|t| t.elapsed() >= Duration::from_millis(1500))
                        {
                            let no_peer_pli = tx_shared
                                .last_peer_pli_at
                                .lock()
                                .map(|g| g.is_none())
                                .unwrap_or(false);
                            if no_peer_pli {
                                kf_w.store(true, Ordering::Release);
                            }
                            sent_backup_kf = true;
                        }

                        let force_kf = kf_w.swap(false, Ordering::AcqRel);
                        let elapsed = tx_shared.base_instant.elapsed();
                        let pts_100ns = (elapsed.as_nanos() / 100) as i64;
                        let base_rtp_ts = tx_shared
                            .rtp_ts_offset
                            .wrapping_add((elapsed.as_secs_f64() * 90_000.0) as u32);

                        match enc.encode_nv12(src_nv12, src_w, src_h, pts_100ns, force_kf) {
                            Ok(annex_b_pkts) => {
                                consecutive_encode_errs = 0;
                                if !annex_b_pkts.is_empty() && first_encoded_at.is_none() {
                                    first_encoded_at = Some(Instant::now());
                                }
                                if force_kf
                                    && !annex_b_pkts.iter().any(|au| h264_annex_b_has_idr(au))
                                {
                                    kf_w.store(true, Ordering::Release);
                                }
                                let frame_annex_b_bytes: usize =
                                    annex_b_pkts.iter().map(Vec::len).sum();
                                let mut frame_rtp_frags: usize = 0;
                                for (au_idx, au) in annex_b_pkts.into_iter().enumerate() {
                                    let au_rtp_ts = base_rtp_ts
                                        .wrapping_add((au_idx as u32).saturating_mul(au_ts_step));
                                    let au_is_idr = h264_annex_b_has_idr(&au);
                                    let rtp_fragments =
                                        packetize_h264_annex_b(&au, MAX_H264_RTP_PAYLOAD);
                                    let frag_len = rtp_fragments.len();
                                    frame_rtp_frags += frag_len;
                                    for (frag_idx, (marker, payload)) in
                                        rtp_fragments.into_iter().enumerate()
                                    {
                                        let pkt_seq = (tx_shared
                                            .seq
                                            .fetch_add(1, Ordering::AcqRel)
                                            & 0xffff)
                                            as u16;
                                        let payload_len = payload.len() as u32;
                                        let abs_send_time = compute_abs_send_time_24(
                                            tx_shared.base_instant.elapsed().as_nanos(),
                                        );
                                        let cvo = (marker || (frag_idx == 0 && au_is_idr))
                                            .then_some(0u8);
                                        let ext_data =
                                            encode_one_byte_video_extensions(abs_send_time, cvo);
                                        let has_ext = !ext_data.is_empty();
                                        let rtp = RtpPacket {
                                            version: 2,
                                            padding: false,
                                            extension: has_ext,
                                            marker,
                                            payload_type: tx_shared.h264_pt,
                                            sequence_number: pkt_seq,
                                            timestamp: au_rtp_ts,
                                            ssrc: local_ssrc,
                                            csrc: Vec::new(),
                                            extension_profile: if has_ext {
                                                RTP_EXT_ONE_BYTE_PROFILE
                                            } else {
                                                0
                                            },
                                            extension_data: ext_data,
                                            payload,
                                        };
                                        let protected_opt = tx_shared
                                            .rtp_srtp
                                            .lock()
                                            .ok()
                                            .and_then(|mut srtp| srtp.protect_rtp(&rtp.encode()).ok());
                                        if let Some(protected) = protected_opt {
                                            if let Ok(mut cache) = tx_shared.sent_cache.lock() {
                                                cache.insert(pkt_seq, protected.clone());
                                            }
                                            let out_pkt = ZrtpPacket::RelayMediaOut {
                                                media_type: RelayMediaOutKind::VideoRtp,
                                                token: relay.token(),
                                                payload: protected,
                                            };
                                            if relay.try_send_packet(&out_pkt).is_err() {
                                                std::thread::yield_now();
                                                let _ = relay.try_send_packet(&out_pkt);
                                            }
                                            tx_shared.tx_packets.fetch_add(1, Ordering::Relaxed);
                                            tx_shared
                                                .tx_octets
                                                .fetch_add(payload_len, Ordering::Relaxed);
                                        }
                                        if frag_len > 16
                                            && (frag_idx + 1).is_multiple_of(16)
                                            && frag_idx + 1 < frag_len
                                        {
                                            std::thread::yield_now();
                                        }
                                    }
                                }
                                if !logged_first_tx_frame && frame_annex_b_bytes > 0 {
                                    logged_first_tx_frame = true;
                                    tracing::info!(
                                        width = src_w,
                                        height = src_h,
                                        annex_b_bytes = frame_annex_b_bytes,
                                        rtp_frags = frame_rtp_frags,
                                        pt = tx_shared.h264_pt,
                                        bitrate_bps = cur_bitrate,
                                        "Sent first local VoIP video frame"
                                    );
                                }
                            }
                            Err(err) => {
                                if force_kf {
                                    kf_w.store(true, Ordering::Release);
                                }
                                consecutive_encode_errs = consecutive_encode_errs.saturating_add(1);
                                encode_err_count = encode_err_count.wrapping_add(1);
                                if encode_err_count == 1 || encode_err_count.is_multiple_of(100) {
                                    tracing::warn!(
                                        count = encode_err_count,
                                        error = %err,
                                        width = src_w,
                                        height = src_h,
                                        "VoIP H.264 encode_nv12 failed"
                                    );
                                }
                                if consecutive_encode_errs >= 3 {
                                    if let Some((_, _, mut old_enc)) = encoder.take() {
                                        old_enc.flush();
                                    }
                                    consecutive_encode_errs = 0;
                                    kf_w.store(true, Ordering::Release);
                                }
                            }
                        }
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                        failure_toast = Some("Camera đã ngắt kết nối.");
                        break;
                    }
                }
            }
            let cam_err = webcam.as_ref().and_then(|w| w.take_stream_error());
            if let Some(cam) = webcam.take() {
                cam.stop();
            }
            if !stop_w.load(Ordering::Acquire) && !ctx.cancelled.load(Ordering::Acquire) {
                tracing::warn!(
                    cam_error = ?cam_err,
                    reason = ?failure_toast,
                    "VoIP video TX worker stopped unexpectedly"
                );
                ctx.camera_enabled.store(false, Ordering::Release);
                emit_call_state_inner(&inner, &ctx);
                let _ = inner.event_tx.send(AppEvent::Toast {
                    text: failure_toast.unwrap_or("Camera đã ngắt kết nối.").to_string(),
                    is_error: true,
                });
                inner.egui_ctx.request_repaint();
                spawn_conf_update(&inner, &ctx);
            }
        })?;

    Ok(VideoTxControl {
        stop_flag,
        force_keyframe,
        worker: Some(worker),
    })
}

fn start_video_rx_decoder_worker(
    inner: Arc<NativeVoipInner>,
    ctx: Arc<ActiveCallContext>,
    rx: std::sync::mpsc::Receiver<VideoDecMsg>,
    pli_tx: mpsc::UnboundedSender<u32>,
    decoded_frames: Arc<AtomicU32>,
) {
    let ctx_for_guard = Arc::clone(&ctx);
    let Ok(handle) = std::thread::Builder::new()
        .name("zalo-voip-vid-rx".to_string())
        .spawn(move || {
            let mut decoders: HashMap<u32, VoipH264Decoder> = HashMap::new();
            let mut consecutive_errs: HashMap<u32, u32> = HashMap::new();
            let mut unwrapped_ts: HashMap<u32, (u32, i64)> = HashMap::new();
            let mut decode_err_count: u64 = 0;
            while !ctx.cancelled.load(Ordering::Acquire) {
                let Ok(msg) = rx.recv() else {
                    break;
                };
                if ctx.cancelled.load(Ordering::Acquire) {
                    break;
                }
                let (ssrc, annex_b, rtp_ts, rotation_deg, epoch, playout_delay_ms) = match msg {
                    VideoDecMsg::Remove { ssrc } => {
                        decoders.remove(&ssrc);
                        consecutive_errs.remove(&ssrc);
                        unwrapped_ts.remove(&ssrc);
                        let _ = inner.event_tx.send(AppEvent::VoipRemoteVideoRemoved { ssrc });
                        inner.egui_ctx.request_repaint();
                        continue;
                    }
                    VideoDecMsg::Flush { ssrc } => {
                        if let Some(dec) = decoders.get_mut(&ssrc) {
                            dec.flush();
                        }
                        consecutive_errs.remove(&ssrc);
                        continue;
                    }
                    VideoDecMsg::Frame {
                        ssrc,
                        annex_b,
                        rtp_ts,
                        rotation_deg,
                        epoch,
                        playout_delay_ms,
                    } => (ssrc, annex_b, rtp_ts, rotation_deg, epoch, playout_delay_ms),
                };
                if epoch != ctx.remote_camera_epoch.load(Ordering::Acquire) {
                    continue;
                }
                let acc_ts = match unwrapped_ts.entry(ssrc) {
                    std::collections::hash_map::Entry::Occupied(mut e) => {
                        let (prev, acc) = e.get_mut();
                        let delta = rtp_ts.wrapping_sub(*prev) as i32;
                        *prev = rtp_ts;
                        *acc = acc.wrapping_add(i64::from(delta));
                        *acc
                    }
                    std::collections::hash_map::Entry::Vacant(e) => {
                        e.insert((rtp_ts, 0));
                        0
                    }
                };
                let pts_100ns = acc_ts.saturating_mul(1000) / 9;
                let dec = match decoders.entry(ssrc) {
                    std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                    std::collections::hash_map::Entry::Vacant(e) => {
                        match VoipH264Decoder::new() {
                            Ok(created) => e.insert(created),
                            Err(err) => {
                                decode_err_count = decode_err_count.wrapping_add(1);
                                if decode_err_count == 1 || decode_err_count.is_multiple_of(100) {
                                    tracing::warn!(
                                        count = decode_err_count,
                                        ssrc,
                                        error = %err,
                                        "VoIP H.264 decoder init failed"
                                    );
                                }
                                continue;
                            }
                        }
                    }
                };
                match dec.decode_annex_b_with_pts(&annex_b, Some(pts_100ns)) {
                    Ok(Some((width, height, rgba))) => {
                        consecutive_errs.remove(&ssrc);
                        let (width, height, rgba) = rotate_rgba(width, height, rgba, rotation_deg);
                        if playout_delay_ms > 0 {
                            std::thread::sleep(Duration::from_millis(u64::from(
                                playout_delay_ms.min(120),
                            )));
                        }
                        if ctx.cancelled.load(Ordering::Acquire)
                            || epoch != ctx.remote_camera_epoch.load(Ordering::Acquire)
                        {
                            continue;
                        }
                        let count = decoded_frames.fetch_add(1, Ordering::Relaxed) + 1;
                        if count == 1 {
                            tracing::info!(
                                ssrc,
                                width,
                                height,
                                "Decoded first remote VoIP video frame"
                            );
                        }
                        if !ctx.remote_camera_enabled.swap(true, Ordering::AcqRel) {
                            emit_call_state_inner(&inner, &ctx);
                        }
                        let _ = inner.event_tx.send(AppEvent::VoipVideoFrame {
                            is_local: false,
                            ssrc,
                            width,
                            height,
                            rgba,
                        });
                        inner.egui_ctx.request_repaint();
                    }
                    Ok(None) => {}
                    Err(err) => {
                        let errs = consecutive_errs.entry(ssrc).or_insert(0);
                        *errs = errs.saturating_add(1);
                        if *errs >= 3 {
                            decoders.remove(&ssrc);
                            consecutive_errs.remove(&ssrc);
                        } else {
                            dec.flush();
                        }
                        let _ = pli_tx.send(ssrc);
                        decode_err_count = decode_err_count.wrapping_add(1);
                        if decode_err_count == 1 || decode_err_count.is_multiple_of(100) {
                            tracing::warn!(
                                count = decode_err_count,
                                ssrc,
                                error = %err,
                                bytes = annex_b.len(),
                                "VoIP H.264 decode_annex_b failed"
                            );
                        }
                    }
                }
            }
        })
    else {
        return;
    };

    if let Ok(mut guard) = ctx_for_guard.media_threads.lock() {
        guard.push(handle);
    }
}

async fn teardown_active_call(
    inner: &NativeVoipInner,
    target_call_seq: u64,
    toast_reason: String,
    is_error: bool,
) {
    let taken = {
        let Ok(mut guard) = inner.active_call.lock() else {
            return;
        };
        if guard.as_ref().is_some_and(|c| c.call_seq == target_call_seq) {
            guard.take()
        } else {
            None
        }
    };

    let Some(ctx) = taken else {
        return;
    };
    inner.audio.stop_ringtone();
    inner.audio.stop_ringback();
    ctx.request_stop();
    inner.audio.stop_voip_playback();
    ctx.join_media_threads();

    let call_id = ctx.current_call_id();
    emit_idle_state_inner(inner);
    if !call_id.is_empty() {
        let _ = inner.event_tx.send(AppEvent::VoipCallEnded { call_id });
    }
    if !toast_reason.trim().is_empty() {
        let _ = inner.event_tx.send(AppEvent::Toast {
            text: toast_reason,
            is_error,
        });
    }
    inner.egui_ctx.request_repaint();
}

async fn send_hangup_signals(
    client: &ZaloClient,
    ctx: &ActiveCallContext,
    phase_before: VoipCallPhase,
    call_id: &str,
    connected_at_ms: Option<i64>,
) {
    let relay_opt = ctx.relay_handle.lock().ok().and_then(|g| g.clone());
    if let Some(relay) = relay_opt {
        let _ = relay.send_end_call().await;
    }
    if call_id.is_empty() {
        return;
    }

    if ctx.is_group {
        let Some(ref gid) = ctx.group_id else {
            return;
        };
        if ctx.is_caller && matches!(phase_before, VoipCallPhase::OutgoingDialing | VoipCallPhase::OutgoingRinging) {
            let _ = client
                .send_voip_ipc_signal(
                    12437,
                    &serde_json::json!({
                        "groupId": gid,
                        "callId": call_id,
                    }),
                )
                .await;
        } else {
            let _ = client
                .send_voip_ipc_signal(
                    12438,
                    &serde_json::json!({
                        "groupId": gid,
                        "callId": call_id,
                    }),
                )
                .await;
        }
        return;
    }

    let Some(ref peer_uid) = ctx.peer_uid else {
        return;
    };
    let call_type = VoipCallType::from_flags(false, ctx.is_video.load(Ordering::Acquire)) as i32;
    if ctx.is_caller && matches!(phase_before, VoipCallPhase::OutgoingDialing | VoipCallPhase::OutgoingRinging) {
        let _ = client
            .send_voip_ipc_signal(
                405,
                &serde_json::json!({
                    "callerId": peer_uid,
                    "callId": call_id,
                    "callType": call_type,
                    "status": 0,
                }),
            )
            .await;
    } else {
        let _ = client
            .send_voip_ipc_signal(
                409,
                &serde_json::json!({
                    "uidTo": peer_uid,
                    "callId": call_id,
                    "status": 3,
                }),
            )
            .await;
        let duration_secs = connected_at_ms
            .map(|t| (Utc::now().timestamp_millis().saturating_sub(t) / 1000).max(0))
            .unwrap_or(0);
        let _ = client
            .send_voip_ipc_signal(
                406,
                &serde_json::json!({
                    "call_id": call_id,
                    "partner_id": peer_uid,
                    "duration": duration_secs,
                    "logdata": "{}",
                }),
            )
            .await;
    }
}

fn negotiate_audio_codec(codec_val: Option<&serde_json::Value>) -> NegotiatedAudioCodec {
    let parsed_val = codec_val.and_then(|v| {
        if v.is_array() {
            Some(v.clone())
        } else if let Some(s) = v.as_str() {
            serde_json::from_str::<serde_json::Value>(s.trim()).ok()
        } else {
            None
        }
    });
    let Some(arr) = parsed_val.as_ref().and_then(|v| v.as_array()) else {
        return NegotiatedAudioCodec::default();
    };

    let mut has_opus_16 = None;
    let mut has_opus_48 = None;
    let mut has_pcmu = None;
    let mut has_pcma = None;

    for item in arr {
        let name = item
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let pt = item
            .get("payload")
            .and_then(|v| v.as_u64())
            .and_then(|n| u8::try_from(n).ok());

        if name.contains("opus/16000") || (name == "opus" && pt == Some(OPUS_16K_PAYLOAD_TYPE)) {
            has_opus_16 = Some(pt.unwrap_or(OPUS_16K_PAYLOAD_TYPE));
        } else if name.contains("opus/48000") || (name == "opus" && pt == Some(OPUS_48K_PAYLOAD_TYPE)) {
            has_opus_48 = Some(pt.unwrap_or(OPUS_48K_PAYLOAD_TYPE));
        } else if name.starts_with("opus") && has_opus_16.is_none() {
            has_opus_16 = Some(pt.unwrap_or(OPUS_16K_PAYLOAD_TYPE));
        } else if name.contains("pcmu") || pt == Some(PCMU_PAYLOAD_TYPE) {
            has_pcmu = Some(pt.unwrap_or(PCMU_PAYLOAD_TYPE));
        } else if name.contains("pcma") || pt == Some(PCMA_PAYLOAD_TYPE) {
            has_pcma = Some(pt.unwrap_or(PCMA_PAYLOAD_TYPE));
        }
    }

    if let Some(pt) = has_opus_16 {
        NegotiatedAudioCodec::opus_16k(pt)
    } else if let Some(pt) = has_opus_48 {
        NegotiatedAudioCodec::opus_48k(pt)
    } else if let Some(pt) = has_pcmu {
        NegotiatedAudioCodec::pcmu(pt)
    } else if let Some(pt) = has_pcma {
        NegotiatedAudioCodec::pcma(pt)
    } else {
        NegotiatedAudioCodec::default()
    }
}

fn parse_servers_and_config(
    sources: &[Option<&serde_json::Value>],
) -> (Vec<ZrtpRelayServerInfo>, ZrtpSignalingConfig) {
    let mut servers = Vec::new();
    for src in sources.iter().flatten() {
        let Some(raw_servers) = src.get("servers") else {
            continue;
        };
        let servers_val =
            parse_nested_json_value(Some(raw_servers)).unwrap_or_else(|| raw_servers.clone());
        let Some(arr) = servers_val.as_array() else {
            continue;
        };
        for entry in arr {
            let Some(obj) = entry.as_object() else {
                continue;
            };
            let rtp_addr = pick_map_str(obj, &["rtp", "rtpaddr", "rtpAddress", "rtp_address"]);
            let rtcp_addr = pick_map_str(obj, &["rtcp", "rtcpaddr", "rtcpAddress", "rtcp_address"]);
            let rtp_ipv6 = pick_map_str(obj, &["rtpIPv6", "rtpIpv6"]);
            let rtcp_ipv6 = pick_map_str(obj, &["rtcpIPv6", "rtcpIpv6"]);
            if rtp_addr.is_empty() && rtp_ipv6.is_empty() {
                continue;
            }
            let resolved_rtcp = if rtcp_addr.is_empty() {
                rtp_addr.clone()
            } else {
                rtcp_addr
            };
            let sp_tcp = pick_map_i32(obj, &["spTcp", "sp_tcp"]).unwrap_or(1);
            let tp_type = pick_map_i32(obj, &["tpType", "tp_type"]).unwrap_or(0);
            servers.push(ZrtpRelayServerInfo {
                rtp_addr,
                rtcp_addr: resolved_rtcp,
                rtp_ipv6,
                rtcp_ipv6,
                sp_tcp,
                tp_type,
            });
        }
        if !servers.is_empty() {
            break;
        }
    }

    if servers.is_empty() {
        let top_rtp = pick_str(
            sources,
            &["rtpIP", "rtpIp", "rtp", "rtpaddr", "rtpAddress", "rtp_address"],
        );
        if !top_rtp.is_empty() {
            let top_rtcp = opt_non_empty(pick_str(
                sources,
                &["rtcpIP", "rtcpIp", "rtcp", "rtcpaddr", "rtcpAddress", "rtcp_address"],
            ))
            .unwrap_or_else(|| top_rtp.clone());
            servers.push(ZrtpRelayServerInfo {
                rtp_addr: top_rtp,
                rtcp_addr: top_rtcp,
                rtp_ipv6: String::new(),
                rtcp_ipv6: String::new(),
                sp_tcp: pick_i32(sources, &["spTcp", "sp_tcp"]).unwrap_or(1),
                tp_type: pick_i32(sources, &["tpType", "tp_type"]).unwrap_or(0),
            });
        }
    }

    let zrtc_raw = pick_sources_val(sources, &["zrtc_config", "zrtcConfig"]);
    let ext_raw = pick_sources_val(sources, &["extendData"]);
    let (_, mut cfg) = parse_zrtc_and_extend_only(zrtc_raw, ext_raw);
    if cfg.tcp_servers.is_empty()
        && let Some(ts_val) = pick_sources_val(sources, &["tcpServers", "tcp_servers"])
    {
        cfg.tcp_servers = parse_tcp_servers_list(ts_val);
    }
    (servers, cfg)
}

fn parse_tcp_servers_list(val: &serde_json::Value) -> Vec<ZrtpRelayServerInfo> {
    let parsed = parse_nested_json_value(Some(val)).unwrap_or_else(|| val.clone());
    let Some(arr) = parsed.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in arr {
        if let Some(s) = entry.as_str() {
            let addr = s.trim();
            if !addr.is_empty() {
                out.push(ZrtpRelayServerInfo {
                    rtp_addr: addr.to_string(),
                    rtcp_addr: addr.to_string(),
                    rtp_ipv6: String::new(),
                    rtcp_ipv6: String::new(),
                    sp_tcp: 1,
                    tp_type: 1,
                });
            }
            continue;
        }
        let Some(obj) = entry.as_object() else {
            continue;
        };
        let rtp_addr = pick_map_str(
            obj,
            &["rtp", "rtpaddr", "rtpAddress", "rtp_address", "rtpIP", "rtpIp"],
        );
        let rtcp_addr = pick_map_str(
            obj,
            &["rtcp", "rtcpaddr", "rtcpAddress", "rtcp_address", "rtcpIP", "rtcpIp"],
        );
        let rtp_ipv6 = pick_map_str(obj, &["rtpIPv6", "rtpIpv6"]);
        let rtcp_ipv6 = pick_map_str(obj, &["rtcpIPv6", "rtcpIpv6"]);
        if rtp_addr.is_empty() && rtp_ipv6.is_empty() {
            continue;
        }
        let resolved_rtcp = if rtcp_addr.is_empty() {
            rtp_addr.clone()
        } else {
            rtcp_addr
        };
        out.push(ZrtpRelayServerInfo {
            rtp_addr,
            rtcp_addr: resolved_rtcp,
            rtp_ipv6,
            rtcp_ipv6,
            sp_tcp: pick_map_i32(obj, &["spTcp", "sp_tcp"]).unwrap_or(1),
            tp_type: pick_map_i32(obj, &["tpType", "tp_type"]).unwrap_or(1),
        });
    }
    out
}

fn parse_zrtc_and_extend_only(
    zrtc_raw: Option<&serde_json::Value>,
    extend_raw: Option<&serde_json::Value>,
) -> (Option<serde_json::Value>, ZrtpSignalingConfig) {
    let mut cfg = ZrtpSignalingConfig::default();
    let zrtc_obj = parse_nested_json_value(zrtc_raw).or_else(|| zrtc_raw.cloned());
    if let Some(ref z) = zrtc_obj {
        if let Some(m) = pick_i32(&[Some(z)], &["srtpMode", "srtp_mode"]) {
            cfg.srtp_mode = m;
            cfg.has_explicit_srtp = true;
        }
        if let Some(s) = pick_bool_or_int(&[Some(z)], &["srtcp", "srtpRTCP", "srtp_rtcp"]) {
            cfg.srtcp = i32::from(s);
        }
        let k = pick_str(&[Some(z)], &["srtpKey", "srtp_key"]);
        if !k.is_empty() {
            cfg.srtp_key = k;
        }
        if let Some(no_seq) = pick_bool_or_int(&[Some(z)], &["srtpNoSeq"]) {
            cfg.srtp_no_seq = no_seq;
            cfg.aud_srtp_no_seq = no_seq;
        }
        if let Some(aud_no_seq) = pick_bool_or_int(&[Some(z)], &["audSrtpNoSeq"]) {
            cfg.aud_srtp_no_seq = aud_no_seq;
        }
        if let Some(no_ssrc) = pick_bool_or_int(&[Some(z)], &["srtpNoSsrc"]) {
            cfg.srtp_no_ssrc = no_ssrc;
            cfg.aud_srtp_no_ssrc = no_ssrc;
        }
        if let Some(aud_no_ssrc) = pick_bool_or_int(&[Some(z)], &["audSrtpNoSsrc"]) {
            cfg.aud_srtp_no_ssrc = aud_no_ssrc;
        }
        if let Some(force) = pick_bool_or_int(&[Some(z)], &["forceTCP", "forceTcp"]) {
            cfg.force_tcp = force;
        }
        if let Some(p2p) = pick_bool_or_int(&[Some(z)], &["p2p"]) {
            cfg.p2p = p2p;
        }
        if let Some(ts_val) = z.get("tcpServers").or_else(|| z.get("tcp_servers")) {
            cfg.tcp_servers = parse_tcp_servers_list(ts_val);
        }
        if let Some(max_kbps) = pick_u32(&[Some(z)], &["maxBitrate", "max_bitrate"])
            && max_kbps > 0
        {
            cfg.video_max_bitrate_bps = Some(max_kbps.saturating_mul(1_000));
        }
        if let Some(max_w) = pick_u32(&[Some(z)], &["maxWidth", "max_width"])
            && max_w > 0
        {
            cfg.video_max_width = Some(max_w);
        }
        if let Some(max_h) = pick_u32(&[Some(z)], &["maxHeight", "max_height"])
            && max_h > 0
        {
            cfg.video_max_height = Some(max_h);
        }
        if let Some(max_fps) = pick_u32(&[Some(z)], &["codecMaxFps", "codec_max_fps"])
            && max_fps > 0
        {
            cfg.video_max_fps = Some(max_fps);
        }
    }
    apply_peer_extend_data(extend_raw, &mut cfg);
    (zrtc_obj, cfg)
}

fn looks_like_h264_rtp_payload(payload: &[u8]) -> bool {
    !payload.is_empty()
        && (payload[0] & 0x80) == 0
        && matches!(payload[0] & 0x1f, 1..=23 | 24 | 28)
}

fn parse_server_info_map(
    obj: &serde_json::Map<String, serde_json::Value>,
    default_tp_type: i32,
) -> Option<ZrtpRelayServerInfo> {
    let rtp_addr = pick_map_str(
        obj,
        &["rtp", "rtpaddr", "rtpAddress", "rtp_address", "rtpIP", "rtpIp"],
    );
    let rtcp_addr = pick_map_str(
        obj,
        &["rtcp", "rtcpaddr", "rtcpAddress", "rtcp_address", "rtcpIP", "rtcpIp"],
    );
    let rtp_ipv6 = pick_map_str(obj, &["rtpIPv6", "rtpIpv6"]);
    let rtcp_ipv6 = pick_map_str(obj, &["rtcpIPv6", "rtcpIpv6"]);
    if rtp_addr.is_empty() && rtp_ipv6.is_empty() {
        return None;
    }
    let resolved_rtcp = if rtcp_addr.is_empty() {
        rtp_addr.clone()
    } else {
        rtcp_addr
    };
    Some(ZrtpRelayServerInfo {
        rtp_addr,
        rtcp_addr: resolved_rtcp,
        rtp_ipv6,
        rtcp_ipv6,
        sp_tcp: pick_map_i32(obj, &["spTcp", "sp_tcp"]).unwrap_or(1),
        tp_type: pick_map_i32(obj, &["tpType", "tp_type"]).unwrap_or(default_tp_type),
    })
}

fn extract_peer_answer_servers(
    sources: &[Option<&serde_json::Value>],
    extend_raw: Option<&serde_json::Value>,
) -> Vec<ZrtpRelayServerInfo> {
    let mut out: Vec<ZrtpRelayServerInfo> = Vec::new();
    let mut seen: HashSet<(String, i32)> = HashSet::new();
    let mut push_unique = |srv: ZrtpRelayServerInfo| {
        let key_addr = if srv.rtp_addr.is_empty() {
            srv.rtp_ipv6.clone()
        } else {
            srv.rtp_addr.clone()
        };
        if key_addr.is_empty() {
            return;
        }
        if seen.insert((key_addr, srv.tp_type)) {
            out.push(srv);
        }
    };

    let ext_obj = parse_nested_json_value(extend_raw).or_else(|| extend_raw.cloned());
    if let Some(ref ext) = ext_obj {
        let ext_tp_type = pick_i32(&[Some(ext)], &["tpType", "tp_type"]).unwrap_or(0);
        let ext_sp_tcp = pick_i32(&[Some(ext)], &["spTcp", "sp_tcp"]).unwrap_or(1);
        if let Some(sa_raw) = ext.get("serverAddr") {
            let parsed_sa = parse_nested_json_value(Some(sa_raw));
            match parsed_sa.as_ref().unwrap_or(sa_raw) {
                serde_json::Value::Array(arr) => {
                    for entry in arr {
                        if let Some(obj) = entry.as_object() {
                            if let Some(srv) = parse_server_info_map(obj, ext_tp_type) {
                                push_unique(srv);
                            }
                        } else if let Some(s) = entry.as_str() {
                            let addr = s.trim();
                            if !addr.is_empty() {
                                push_unique(ZrtpRelayServerInfo {
                                    rtp_addr: addr.to_string(),
                                    rtcp_addr: addr.to_string(),
                                    rtp_ipv6: String::new(),
                                    rtcp_ipv6: String::new(),
                                    sp_tcp: ext_sp_tcp,
                                    tp_type: ext_tp_type,
                                });
                            }
                        }
                    }
                }
                serde_json::Value::Object(obj) => {
                    if let Some(srv) = parse_server_info_map(obj, ext_tp_type) {
                        push_unique(srv);
                    }
                }
                serde_json::Value::String(s) => {
                    let addr = s.trim();
                    if !addr.is_empty() {
                        push_unique(ZrtpRelayServerInfo {
                            rtp_addr: addr.to_string(),
                            rtcp_addr: addr.to_string(),
                            rtp_ipv6: String::new(),
                            rtcp_ipv6: String::new(),
                            sp_tcp: ext_sp_tcp,
                            tp_type: ext_tp_type,
                        });
                    }
                }
                _ => {}
            }
        }
    }

    for src in sources.iter().flatten() {
        if let Some(raw_servers) = src.get("servers") {
            let servers_val =
                parse_nested_json_value(Some(raw_servers)).unwrap_or_else(|| raw_servers.clone());
            if let Some(arr) = servers_val.as_array() {
                for entry in arr {
                    if let Some(obj) = entry.as_object()
                        && let Some(srv) = parse_server_info_map(obj, 0)
                    {
                        push_unique(srv);
                    }
                }
            }
        }
    }

    let top_rtp = pick_str(
        sources,
        &["rtpAddress", "rtpIP", "rtpIp", "rtp", "rtpaddr", "rtp_address"],
    );
    if !top_rtp.is_empty() {
        let top_rtcp = opt_non_empty(pick_str(
            sources,
            &["rtcpAddress", "rtcpIP", "rtcpIp", "rtcp", "rtcpaddr", "rtcp_address"],
        ))
        .unwrap_or_else(|| top_rtp.clone());
        push_unique(ZrtpRelayServerInfo {
            rtp_addr: top_rtp,
            rtcp_addr: top_rtcp,
            rtp_ipv6: String::new(),
            rtcp_ipv6: String::new(),
            sp_tcp: pick_i32(sources, &["spTcp", "sp_tcp"]).unwrap_or(1),
            tp_type: pick_i32(sources, &["tpType", "tp_type"]).unwrap_or(0),
        });
    }

    out
}

fn relay_matches_peer_server(
    cur_info: &ZrtpRelayServerInfo,
    cur_addr: SocketAddr,
    cur_is_tcp: bool,
    peer_srv: &ZrtpRelayServerInfo,
    force_tcp: bool,
) -> bool {
    if (force_tcp || peer_srv.tp_type == 1) && !cur_is_tcp {
        return false;
    }
    let peer_rtp = peer_srv.rtp_addr.trim();
    if !peer_rtp.is_empty() {
        let cur_rtp = cur_info.rtp_addr.trim();
        let str_eq = !cur_rtp.is_empty() && cur_rtp.eq_ignore_ascii_case(peer_rtp);
        let sock_eq = peer_rtp.parse::<SocketAddr>().ok().is_some_and(|a| a == cur_addr);
        return str_eq || sock_eq;
    }
    let peer_v6 = peer_srv.rtp_ipv6.trim();
    if !peer_v6.is_empty() {
        let cur_v6 = cur_info.rtp_ipv6.trim();
        let str_eq = !cur_v6.is_empty() && cur_v6.eq_ignore_ascii_case(peer_v6);
        let sock_eq = peer_v6.parse::<SocketAddr>().ok().is_some_and(|a| a == cur_addr);
        return str_eq || sock_eq;
    }
    false
}

fn apply_peer_extend_data(extend_raw: Option<&serde_json::Value>, cfg: &mut ZrtpSignalingConfig) {
    let ext_obj = parse_nested_json_value(extend_raw).or_else(|| extend_raw.cloned());
    let Some(ref ext) = ext_obj else {
        return;
    };
    if let Some(peer_srtp) = pick_i32(&[Some(ext)], &["srtpMode", "srtp_mode"]) {
        if !cfg.has_explicit_srtp {
            cfg.srtp_mode = if (0..=3).contains(&peer_srtp) {
                peer_srtp
            } else {
                0
            };
            cfg.has_explicit_srtp = true;
            if let Some(p) = pick_bool_or_int(&[Some(ext)], &["srtcp", "srtpRTCP", "srtp_rtcp"]) {
                cfg.srtcp = if cfg.srtp_mode > 0 { i32::from(p) } else { 0 };
            }
        } else {
            cfg.srtp_mode = if cfg.srtp_mode == peer_srtp {
                cfg.srtp_mode
            } else {
                0
            };
            let peer_srtcp = i32::from(
                pick_bool_or_int(&[Some(ext)], &["srtcp", "srtpRTCP", "srtp_rtcp"]).unwrap_or(false),
            );
            cfg.srtcp = if cfg.srtp_mode > 0 && cfg.srtcp == peer_srtcp {
                cfg.srtcp
            } else {
                0
            };
        }
    } else if cfg.has_explicit_srtp {
        cfg.srtp_mode = 0;
        cfg.srtcp = 0;
    }
    let k = pick_str(&[Some(ext)], &["srtpKey", "srtp_key"]);
    if !k.is_empty() {
        cfg.srtp_key = k;
    }
    if let Some(force) = pick_bool_or_int(&[Some(ext)], &["forceTCP", "forceTcp"]) {
        cfg.force_tcp |= force;
    }
    if let Some(video_val) = parse_nested_json_value(ext.get("video"))
        && let Some(codec_val) = parse_nested_json_value(video_val.get("codec"))
    {
        let entries: Vec<&serde_json::Value> = if let Some(arr) = codec_val.as_array() {
            arr.iter().collect()
        } else if codec_val.is_object() {
            vec![&codec_val]
        } else {
            Vec::new()
        };
        for entry in entries {
            let is_h264 = entry.get("name").and_then(|n| n.as_str()).is_some_and(|n| {
                let trimmed = n.trim();
                trimmed.eq_ignore_ascii_case("h264")
                    || trimmed.to_ascii_lowercase().starts_with("h264/")
            });
            let pt_opt = entry.get("payload").and_then(|p| {
                p.as_u64()
                    .or_else(|| p.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
            });
            if is_h264
                && let Some(pt) = pt_opt
                && (96..=127).contains(&pt)
            {
                cfg.video_h264_pt = pt as u8;
                break;
            }
        }
    }
}

fn build_extend_data_json(
    cfg: &ZrtpSignalingConfig,
    server: &ZrtpRelayServerInfo,
    is_tcp: bool,
    is_video: bool,
) -> String {
    let mut obj = serde_json::Map::new();
    obj.insert("callType".into(), serde_json::json!(if is_video { 1 } else { 0 }));
    obj.insert("newZrtc".into(), serde_json::json!(1));
    obj.insert("platform".into(), serde_json::json!(2));
    obj.insert("packetMode".into(), serde_json::json!(2));
    obj.insert("srtpMode".into(), serde_json::json!(cfg.srtp_mode));
    obj.insert("srtcp".into(), serde_json::json!(cfg.srtcp));
    obj.insert("sP2P".into(), serde_json::json!(0));
    obj.insert("gccMode".into(), serde_json::json!(0));
    obj.insert("gccAudio".into(), serde_json::json!(0));
    obj.insert("gccSVLR".into(), serde_json::json!(0));
    obj.insert("gccEarlyCall".into(), serde_json::json!(0));
    obj.insert("fecTP".into(), serde_json::json!(0));
    obj.insert(
        "tpType".into(),
        serde_json::json!(if is_tcp { 1 } else { server.tp_type }),
    );
    obj.insert("spTcp".into(), serde_json::json!(server.sp_tcp));
    obj.insert("supportCallBusy".into(), serde_json::json!(1));
    obj.insert("supportHevcDecode".into(), serde_json::json!(0));
    let mut srv_obj = serde_json::Map::new();
    srv_obj.insert("rtp".into(), serde_json::json!(server.rtp_addr));
    srv_obj.insert("rtcp".into(), serde_json::json!(server.rtcp_addr));
    srv_obj.insert(
        "tpType".into(),
        serde_json::json!(if is_tcp { 1 } else { server.tp_type }),
    );
    if !server.rtp_ipv6.is_empty() {
        srv_obj.insert("rtpIPv6".into(), serde_json::json!(server.rtp_ipv6));
    }
    if !server.rtcp_ipv6.is_empty() {
        srv_obj.insert("rtcpIPv6".into(), serde_json::json!(server.rtcp_ipv6));
    }
    obj.insert(
        "serverAddr".into(),
        serde_json::Value::Array(vec![serde_json::Value::Object(srv_obj)]),
    );
    if is_video {
        obj.insert(
            "video".into(),
            serde_json::json!({
                "codec": [{ "name": "h264", "payload": cfg.video_h264_pt }]
            }),
        );
    }
    serde_json::Value::Object(obj).to_string()
}

#[cfg(test)]
fn is_rtcp_keyframe_request(rtcp: &[u8]) -> bool {
    let mut offset = 0usize;
    while offset + 4 <= rtcp.len() {
        let b0 = rtcp[offset];
        let version = (b0 >> 6) & 0x03;
        if version != 2 {
            break;
        }
        let fmt = b0 & 0x1f;
        let pt = rtcp[offset + 1];
        let words = usize::from(u16::from_be_bytes([rtcp[offset + 2], rtcp[offset + 3]]));
        let pkt_len = (words + 1).saturating_mul(4);
        if offset.saturating_add(pkt_len) > rtcp.len() {
            break;
        }
        if pt == 206 && (fmt == 1 || fmt == 4) && pkt_len >= 8 {
            return true;
        }
        offset += pkt_len;
    }
    false
}

fn parse_remote_video_state(act: &str, sources: &[Option<&serde_json::Value>]) -> Option<bool> {
    if let Some(b) = pick_bool_or_int(
        sources,
        &[
            "isOnCam",
            "is_on_cam",
            "videoState",
            "videostate",
            "camera",
            "camState",
            "isVideo",
            "is_video",
        ],
    ) {
        return Some(b);
    }
    if act == "onoff_camera" {
        return pick_bool_or_int(sources, &["type"]);
    }
    None
}

fn detect_voip_is_video(sources: &[Option<&serde_json::Value>]) -> bool {
    for src in sources.iter().flatten() {
        if let Some(ext) = parse_nested_json_value(src.get("extendData"))
            && ext.is_object()
        {
            if let Some(b) = pick_bool_or_int(&[Some(&ext)], &["isVideo", "is_video"]) {
                return b;
            }
            if let Some(ct_num) = pick_i64(&[Some(&ext)], &["callType", "call_type"]) {
                return match ct_num {
                    0 => false,
                    1 | 2 | 3 | 6 => true,
                    _ => false,
                };
            }
            let ct_str = pick_str(&[Some(&ext)], &["callType", "call_type"]).to_ascii_lowercase();
            if ct_str.contains("video") {
                return true;
            }
            if let Some(vid) = ext.get("video") {
                if let Some(obj) = vid.as_object() {
                    if obj
                        .get("codec")
                        .and_then(|c| c.as_array())
                        .is_some_and(|a| !a.is_empty())
                    {
                        return true;
                    }
                } else if vid.as_bool() == Some(true) || vid.as_i64().is_some_and(|n| n != 0) {
                    return true;
                }
            }
        }
    }

    if let Some(b) = pick_bool_or_int(
        sources,
        &["isVideo", "is_video", "videoCall", "video_call"],
    ) {
        return b;
    }

    if let Some(ct_num) = pick_i64(sources, &["callType", "call_type", "mediaType", "typeRequest"])
        && matches!(ct_num, 2 | 3 | 6)
    {
        return true;
    }
    let ct_str = pick_str(sources, &["callType", "call_type", "mediaType", "typeRequest"])
        .to_ascii_lowercase();
    ct_str.contains("video")
}

fn is_voip_incoming_offer_act(act: &str) -> bool {
    matches!(
        act,
        "req"
            | "request"
            | "offer"
            | "incoming"
            | "call"
            | "invite"
            | "group_req"
            | "group_request"
            | "group_offer"
            | "group_incoming"
            | "group_invite"
            | "group_call"
    )
}

fn is_voip_ringback_act(act: &str) -> bool {
    matches!(
        act,
        "ring"
            | "ringing"
            | "ring_ring"
            | "ringring"
            | "ringback"
            | "group_ring"
            | "group_ringing"
            | "group_ring_ring"
            | "group_ringring"
    )
}

fn is_voip_answered_act(act: &str) -> bool {
    matches!(
        act,
        "accept"
            | "accepted"
            | "answer"
            | "answered"
            | "connect"
            | "connected"
            | "group_accept"
            | "group_accepted"
            | "group_answer"
            | "group_answered"
            | "group_connect"
            | "group_connected"
    )
}

fn voip_active_call_matches(active_call_id: &str, incoming_call_id: &str) -> bool {
    active_call_id.is_empty()
        || (!incoming_call_id.is_empty() && active_call_id == incoming_call_id)
}

fn is_voip_terminal_act(act: &str) -> bool {
    matches!(
        act,
        "end"
            | "ended"
            | "end_call"
            | "hangup"
            | "bye"
            | "cancel"
            | "cancelled"
            | "canceled"
            | "reject"
            | "rejected"
            | "decline"
            | "declined"
            | "miss"
            | "missed"
            | "busy"
            | "timeout"
            | "finish"
            | "finished"
            | "group_end"
            | "group_ended"
            | "group_end_call"
            | "group_hangup"
            | "group_cancel"
            | "group_cancelled"
            | "group_canceled"
            | "group_reject"
            | "group_rejected"
            | "group_timeout"
            | "group_finish"
            | "group_finished"
    )
}

fn extract_voip_raw_ts_ms(raw: &serde_json::Value) -> i64 {
    let ts_val = raw
        .get("ts")
        .or_else(|| raw.get("time"))
        .or_else(|| raw.get("data").and_then(|d| d.get("ts").or_else(|| d.get("time"))));
    let raw_num = ts_val
        .and_then(|v| {
            v.as_i64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
        })
        .unwrap_or(0);
    if raw_num > 0 && raw_num < 10_000_000_000 {
        raw_num.saturating_mul(1000)
    } else {
        raw_num
    }
}

fn resolve_peer_display(
    db: &ZaloDb,
    peer_uid: &str,
    peer_name: &str,
    peer_avatar: &str,
) -> (String, String) {
    let user = (!peer_uid.is_empty())
        .then(|| db.get_user(peer_uid).ok().flatten())
        .flatten();
    let final_name = if !peer_name.trim().is_empty() {
        peer_name.trim().to_string()
    } else if let Some(ref u) = user {
        if !u.alias.trim().is_empty() {
            u.alias.clone()
        } else if !u.display_name.trim().is_empty() {
            u.display_name.clone()
        } else if !u.zalo_name.trim().is_empty() {
            u.zalo_name.clone()
        } else {
            peer_uid.to_string()
        }
    } else {
        peer_uid.to_string()
    };
    let final_avatar = if !peer_avatar.trim().is_empty() {
        peer_avatar.trim().to_string()
    } else {
        user.map(|u| u.avatar).unwrap_or_default()
    };
    (final_name, final_avatar)
}

fn unwrap_data_obj(val: &serde_json::Value) -> &serde_json::Value {
    val.get("data").filter(|d| d.is_object()).unwrap_or(val)
}

fn unwrap_params_obj(data: &serde_json::Value, raw: &serde_json::Value) -> Option<serde_json::Value> {
    for candidate in [data.get("params"), raw.get("params")].into_iter().flatten() {
        if candidate.is_object() {
            return Some(candidate.clone());
        }
        if let Some(s) = candidate.as_str() {
            let trimmed = s.trim();
            if trimmed.starts_with('{')
                && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(trimmed)
                && parsed.is_object()
            {
                return Some(parsed);
            }
        }
    }
    None
}

fn parse_nested_json_value(val: Option<&serde_json::Value>) -> Option<serde_json::Value> {
    let v = val?;
    if v.is_object() || v.is_array() {
        return Some(v.clone());
    }
    if let Some(s) = v.as_str() {
        let trimmed = s.trim();
        if (trimmed.starts_with('{') || trimmed.starts_with('['))
            && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(trimmed)
        {
            return Some(parsed);
        }
    }
    None
}

fn pick_sources_val<'a>(
    sources: &[Option<&'a serde_json::Value>],
    keys: &[&str],
) -> Option<&'a serde_json::Value> {
    for src in sources.iter().flatten() {
        for key in keys {
            if let Some(val) = src.get(*key)
                && !val.is_null()
                && !val.as_str().is_some_and(|s| s.trim().is_empty())
            {
                return Some(val);
            }
        }
    }
    None
}

fn pick_str(sources: &[Option<&serde_json::Value>], keys: &[&str]) -> String {
    for src in sources.iter().flatten() {
        for key in keys {
            if let Some(val) = src.get(*key) {
                if let Some(s) = val.as_str() {
                    let t = s.trim();
                    if !t.is_empty() {
                        return t.to_string();
                    }
                } else if let Some(n) = val.as_i64() {
                    return n.to_string();
                } else if let Some(n) = val.as_u64() {
                    return n.to_string();
                }
            }
        }
    }
    String::new()
}

fn pick_u32(sources: &[Option<&serde_json::Value>], keys: &[&str]) -> Option<u32> {
    for src in sources.iter().flatten() {
        for key in keys {
            if let Some(val) = src.get(*key) {
                if let Some(n) = val.as_u64() {
                    if let Ok(v) = u32::try_from(n) {
                        return Some(v);
                    }
                } else if let Some(n) = val.as_i64() {
                    if let Ok(v) = u32::try_from(n) {
                        return Some(v);
                    }
                } else if let Some(s) = val.as_str()
                    && let Ok(v) = s.trim().parse::<u32>()
                {
                    return Some(v);
                }
            }
        }
    }
    None
}

fn pick_i32(sources: &[Option<&serde_json::Value>], keys: &[&str]) -> Option<i32> {
    for src in sources.iter().flatten() {
        for key in keys {
            if let Some(val) = src.get(*key) {
                if let Some(n) = val.as_i64() {
                    if let Ok(v) = i32::try_from(n) {
                        return Some(v);
                    }
                } else if let Some(n) = val.as_u64() {
                    if let Ok(v) = i32::try_from(n) {
                        return Some(v);
                    }
                } else if let Some(s) = val.as_str()
                    && let Ok(v) = s.trim().parse::<i32>()
                {
                    return Some(v);
                }
            }
        }
    }
    None
}

fn parse_zrtc_i32_str(s: &str) -> Option<i32> {
    let t = s.trim();
    if let Ok(v) = t.parse::<u32>() {
        Some(v as i32)
    } else {
        t.parse::<i32>().ok()
    }
}

fn pick_zrtc_i32(sources: &[Option<&serde_json::Value>], keys: &[&str]) -> Option<i32> {
    for src in sources.iter().flatten() {
        for key in keys {
            if let Some(val) = src.get(*key) {
                if let Some(n) = val.as_u64() {
                    if let Ok(v) = u32::try_from(n) {
                        return Some(v as i32);
                    }
                } else if let Some(n) = val.as_i64() {
                    if let Ok(v) = i32::try_from(n) {
                        return Some(v);
                    }
                } else if let Some(s) = val.as_str()
                    && let Some(v) = parse_zrtc_i32_str(s)
                {
                    return Some(v);
                }
            }
        }
    }
    None
}

fn pick_i64(sources: &[Option<&serde_json::Value>], keys: &[&str]) -> Option<i64> {
    for src in sources.iter().flatten() {
        for key in keys {
            if let Some(val) = src.get(*key) {
                if let Some(n) = val.as_i64() {
                    return Some(n);
                }
                if let Some(s) = val.as_str()
                    && let Ok(n) = s.trim().parse::<i64>()
                {
                    return Some(n);
                }
            }
        }
    }
    None
}

fn pick_map_str(map: &serde_json::Map<String, serde_json::Value>, keys: &[&str]) -> String {
    for key in keys {
        if let Some(s) = map.get(*key).and_then(|v| v.as_str()) {
            let t = s.trim();
            if !t.is_empty() {
                return t.to_string();
            }
        }
    }
    String::new()
}

fn pick_map_i32(map: &serde_json::Map<String, serde_json::Value>, keys: &[&str]) -> Option<i32> {
    for key in keys {
        if let Some(v) = map.get(*key) {
            if let Some(n) = v.as_i64() {
                return i32::try_from(n).ok();
            }
            if let Some(b) = v.as_bool() {
                return Some(i32::from(b));
            }
            if let Some(s) = v.as_str()
                && let Ok(n) = s.trim().parse::<i32>()
            {
                return Some(n);
            }
        }
    }
    None
}

fn pick_bool_or_int(sources: &[Option<&serde_json::Value>], keys: &[&str]) -> Option<bool> {
    for src in sources.iter().flatten() {
        for key in keys {
            if let Some(b) = parse_bool_or_int(src.get(*key)) {
                return Some(b);
            }
        }
    }
    None
}

fn parse_bool_or_int(val: Option<&serde_json::Value>) -> Option<bool> {
    let v = val?;
    if let Some(b) = v.as_bool() {
        return Some(b);
    }
    if let Some(n) = v.as_i64() {
        return Some(n != 0);
    }
    if let Some(s) = v.as_str() {
        let t = s.trim().to_ascii_lowercase();
        if t == "true" || t == "1" {
            return Some(true);
        }
        if t == "false" || t == "0" {
            return Some(false);
        }
    }
    None
}

fn opt_non_empty(s: String) -> Option<String> {
    let t = s.trim();
    (!t.is_empty()).then(|| t.to_string())
}

fn generate_call_id_u32() -> u32 {
    let raw = (Utc::now().timestamp_millis() & 0x7fff_ffff) as u32;
    if raw == 0 { 1 } else { raw }
}

fn generate_random_u32() -> u32 {
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(CALL_SEQ.fetch_add(1, Ordering::Relaxed));
    let raw = hasher.finish() as u32;
    if raw == 0 { 0x1357_2468 } else { raw }
}

fn current_ntp_timestamp() -> (u32, u32) {
    const NTP_EPOCH_OFFSET_SECS: u64 = 2_208_988_800;
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let ntp_secs = (dur.as_secs() + NTP_EPOCH_OFFSET_SECS) as u32;
    let ntp_frac = ((u64::from(dur.subsec_nanos()) << 32) / 1_000_000_000) as u32;
    (ntp_secs, ntp_frac)
}

#[cfg(test)]
mod tests {
    use std::f32::consts::TAU;

    use super::*;

    #[test]
    fn rusty_opus_16k_mono_48k_stereo_encode_decode_and_plc() {
        // 16 kHz mono (320 samples / 20 ms)
        let mut enc_16k = OpusEncoder::new(16_000, 1, Application::Voip).unwrap();
        enc_16k.complexity = 10;
        enc_16k.use_dtx = false;
        enc_16k.use_inband_fec = true;
        enc_16k.bitrate_bps = 20_000;

        let mut dec_16k = OpusDecoder::new(16_000, 1).unwrap();
        let mut pkt = [0u8; 1275];
        let mut out_16k = vec![0.0f32; 320];

        let mut last_energy = 0.0f32;
        for frame_idx in 0..4 {
            let pcm: Vec<f32> = (0..320)
                .map(|i| {
                    let t = ((frame_idx * 320 + i) as f32) / 16_000.0;
                    0.45 * (TAU * 440.0 * t).sin()
                })
                .collect();
            let nbytes = enc_16k.encode(&pcm, 320, &mut pkt).unwrap();
            assert!(nbytes > 2);
            let decoded = dec_16k.decode(&pkt[..nbytes], 320, &mut out_16k).unwrap();
            assert_eq!(decoded, 320);
            last_energy = compute_rms(&out_16k);
        }
        assert!(last_energy > 0.05, "expected audible decoded 16k Opus signal");

        // Opus PLC on lost frame (empty packet)
        let mut plc_16k = vec![0.0f32; 320];
        let plc_len = dec_16k.decode(&[], 320, &mut plc_16k).unwrap();
        assert_eq!(plc_len, 320);
        assert!(plc_16k.iter().all(|s| s.is_finite()));

        // 48 kHz stereo (960 samples/ch / 20 ms)
        let mut enc_48k = OpusEncoder::new(48_000, 2, Application::Voip).unwrap();
        enc_48k.complexity = 10;
        enc_48k.use_dtx = false;
        enc_48k.use_inband_fec = true;
        enc_48k.bitrate_bps = 32_000;

        let mut dec_48k = OpusDecoder::new(48_000, 2).unwrap();
        let mut out_48k = vec![0.0f32; 960 * 2];

        let mut stereo_energy = 0.0f32;
        for frame_idx in 0..4 {
            let mut pcm = Vec::with_capacity(960 * 2);
            for i in 0..960 {
                let t = ((frame_idx * 960 + i) as f32) / 48_000.0;
                let s = 0.4 * (TAU * 520.0 * t).sin();
                pcm.push(s);
                pcm.push(s * 0.8);
            }
            let nbytes = enc_48k.encode(&pcm, 960, &mut pkt).unwrap();
            assert!(nbytes > 2);
            let decoded = dec_48k.decode(&pkt[..nbytes], 960, &mut out_48k).unwrap();
            assert_eq!(decoded, 960);
            stereo_energy = compute_rms(&out_48k);
        }
        assert!(stereo_energy > 0.05, "expected audible decoded 48k stereo Opus signal");

        let mut plc_48k = vec![0.0f32; 960 * 2];
        assert_eq!(dec_48k.decode(&[], 960, &mut plc_48k).unwrap(), 960);
    }

    #[test]
    fn audio_jitter_buffer_reorders_wraps_skips_pt101_and_signals_loss() {
        let mut jb = AudioJitterBuffer::new(2);

        // Dummy PT 101 must be ignored completely.
        jb.push(DUMMY_AUDIO_PAYLOAD_TYPE, 1, vec![0xaa, 0xbb]);
        assert!(jb.is_empty());

        // Single packet is below target depth (2 frames = 40 ms).
        jb.push(OPUS_16K_PAYLOAD_TYPE, 65_535, vec![2]);
        assert!(!jb.is_primed());
        assert!(jb.pop().is_none());

        // Out-of-order packets across 65535 -> 0 wraparound: 65534, 65535, 0, 1 (with 2 missing, 3 present).
        jb.push(OPUS_16K_PAYLOAD_TYPE, 1, vec![4]);
        jb.push(OPUS_16K_PAYLOAD_TYPE, 65_534, vec![1]);
        jb.push(OPUS_16K_PAYLOAD_TYPE, 0, vec![3]);
        jb.push(OPUS_16K_PAYLOAD_TYPE, 3, vec![6]); // seq 2 is lost!

        assert_eq!(jb.pop(), Some(vec![1])); // 65534
        assert!(jb.is_primed());
        assert_eq!(jb.pop(), Some(vec![2])); // 65535
        assert_eq!(jb.pop(), Some(vec![3])); // 0
        assert_eq!(jb.pop(), Some(vec![4])); // 1
        assert_eq!(jb.pop(), None); // 2 lost -> PLC None!
        assert_eq!(jb.pop(), Some(vec![6])); // 3 recovers cleanly!
    }

    #[test]
    fn voip_audio_dsp_echo_suppression_dc_removal_noise_gate_and_agc() {
        let echo_ref = Arc::new(Mutex::new(VecDeque::new()));
        let mut dsp = VoipAudioDsp::new(16_000, 1, true, true, Some(Arc::clone(&echo_ref)));

        // 1. Strong speaker echo reference + correlated mic signal -> echo suppressor attenuates heavily.
        let mut speaker_buf = Vec::with_capacity(320);
        let mut mic_echo = Vec::with_capacity(320);
        for i in 0..320 {
            let s = 0.50 * (TAU * 350.0 * (i as f32) / 16_000.0).sin();
            speaker_buf.push(s);
            mic_echo.push(0.25 * s);
        }
        let raw_echo_rms = compute_rms(&mic_echo);
        for _ in 0..4 {
            {
                let mut q = echo_ref.lock().unwrap();
                q.extend(speaker_buf.iter().copied());
            }
            let mut frame = mic_echo.clone();
            let _ = dsp.process_f32_frame(&mut frame);
        }
        {
            let mut q = echo_ref.lock().unwrap();
            q.extend(speaker_buf.iter().copied());
        }
        let mut final_echo = mic_echo;
        let suppressed_rms = dsp.process_f32_frame(&mut final_echo);
        assert!(
            suppressed_rms < raw_echo_rms * 0.45,
            "expected echo suppression ({suppressed_rms} vs {raw_echo_rms})"
        );

        // 2. Quiet hum below noise-gate threshold with silent speaker -> attenuated & DC removed.
        let mut gate_dsp = VoipAudioDsp::new(16_000, 1, true, false, None);
        let mut hum_out = Vec::new();
        let mut gated_rms = 1.0_f32;
        for frame_idx in 0..16_usize {
            let base = frame_idx * 320;
            hum_out = (0..320)
                .map(|i| 0.05 + 0.004 * (TAU * 60.0 * ((base + i) as f32) / 16_000.0).sin())
                .collect();
            gated_rms = gate_dsp.process_f32_frame(&mut hum_out);
        }
        let ac_mean = hum_out.iter().sum::<f32>() / hum_out.len() as f32;
        assert!(ac_mean.abs() < 0.015, "DC blocker should remove offset, mean={ac_mean}");
        assert!(gated_rms < 0.002, "noise gate should attenuate quiet hum, rms={gated_rms}");

        // 3. Quiet speech with AGC enabled -> boosted cleanly within [-1.0, 1.0].
        let mut agc_dsp = VoipAudioDsp::new(16_000, 1, false, true, None);
        let quiet_speech: Vec<f32> = (0..320)
            .map(|i| 0.025 * (TAU * 300.0 * (i as f32) / 16_000.0).sin())
            .collect();
        let in_rms = compute_rms(&quiet_speech);
        let mut boosted_rms = 0.0;
        for _ in 0..8 {
            let mut frame = quiet_speech.clone();
            boosted_rms = agc_dsp.process_f32_frame(&mut frame);
            assert!(frame.iter().all(|&s| (-1.0..=1.0).contains(&s)));
        }
        assert!(
            boosted_rms > in_rms * 2.0 && (0.0..=1.0).contains(&boosted_rms),
            "expected AGC boost ({boosted_rms} vs {in_rms})"
        );
    }

    #[test]
    fn signaling_json_parsers_handle_strings_arrays_and_fallback() {
        let payload = serde_json::json!({
            "servers": serde_json::json!([{
                "rtpaddr": "10.20.30.40:3015",
                "rtcpaddr": "10.20.30.40:3016",
                "spTcp": 1,
                "tpType": 0
            }]).to_string(),
            "zrtc_config": serde_json::json!({
                "srtpMode": 1,
                "srtcp": 0,
                "srtpKey": "0123456789abcdef0123456789abcd",
                "srtpNoSeq": 1,
                "forceTCP": 1
            }).to_string()
        });
        let (srvs, cfg) = parse_servers_and_config(&[Some(&payload)]);
        assert_eq!(srvs.len(), 1);
        assert_eq!(srvs[0].rtp_addr, "10.20.30.40:3015");
        assert_eq!(srvs[0].rtcp_addr, "10.20.30.40:3016");
        assert_eq!(cfg.srtp_mode, 1);
        assert_eq!(cfg.srtcp, 0);
        assert!(cfg.srtp_no_seq);
        assert!(cfg.aud_srtp_no_seq);
        assert!(cfg.force_tcp);

        let empty = serde_json::json!({});
        let (empty_srvs, _) = parse_servers_and_config(&[Some(&empty)]);
        assert!(empty_srvs.is_empty());

        let codec = negotiate_audio_codec(Some(&serde_json::json!(CALLER_CODEC_OFFER_JSON)));
        assert_eq!(codec.payload_type, OPUS_16K_PAYLOAD_TYPE);
        assert_eq!(codec.sample_rate, 16_000);
        assert_eq!(codec.channels, 1);
    }

    #[test]
    fn incoming_1v1_video_offer_params_and_numeric_id_parsing() {
        assert_eq!(ZrtpSignalingConfig::default().srtcp, 0);
        let raw = serde_json::json!({
            "act": "req",
            "data": {
                "uidN": "987654321098765432",
                "uidTo": "3000000123",
                "uidFrom": "3000000456",
                "params": serde_json::json!({
                    "id": 44556677u64,
                    "sessId": "sess_video_0123456789abcdef012345",
                    "rtp": "120.138.69.10:3015",
                    "rtcp": "120.138.69.10:3016",
                    "zrtcConfig": serde_json::json!({
                        "srtpMode": 1,
                        "srtpRTCP": true,
                        "p2p": 1,
                        "tcpServers": [
                            "120.138.69.11:443",
                            {"rtp": "120.138.69.12:443", "rtcp": "120.138.69.12:444"}
                        ]
                    }).to_string(),
                    "extendData": serde_json::json!({
                        "callType": 1,
                        "srtpMode": 1,
                        "srtcp": 1,
                        "video": {"codec": [{"name": "h264", "payload": 97}]}
                    }).to_string()
                }).to_string()
            }
        });

        let data = raw.get("data").unwrap();
        let params = unwrap_params_obj(data, &raw).expect("params object");
        let sources = [Some(&params), Some(data), Some(&raw)];

        assert_eq!(
            pick_str(&[Some(&params)], &["id", "callId"]),
            "44556677"
        );
        assert_eq!(
            pick_str(&sources, &["sessId"]),
            "sess_video_0123456789abcdef012345"
        );

        // 64-bit noised uidN must NOT truncate into 32-bit; uidTo/uidFrom > i32::MAX preserve LE bits.
        assert_eq!(pick_u32(&[Some(data)], &["uidN"]), None);
        assert_eq!(pick_i32(&[Some(data)], &["uidN"]), None);
        assert_eq!(pick_u32(&sources, &["uidTo"]), Some(3_000_000_123));
        assert_eq!(
            pick_zrtc_i32(&sources, &["uidFrom"]),
            Some(3_000_000_456u32 as i32)
        );

        let (servers, cfg) = parse_servers_and_config(&sources);
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].rtp_addr, "120.138.69.10:3015");
        assert_eq!(servers[0].rtcp_addr, "120.138.69.10:3016");
        assert_eq!(cfg.srtp_mode, 1);
        assert_eq!(cfg.srtcp, 1);
        assert!(cfg.p2p);
        assert_eq!(cfg.tcp_servers.len(), 2);
        assert_eq!(cfg.tcp_servers[0].rtp_addr, "120.138.69.11:443");
        assert_eq!(cfg.tcp_servers[0].tp_type, 1);
        assert_eq!(cfg.tcp_servers[0].sp_tcp, 1);
        assert_eq!(cfg.tcp_servers[1].rtp_addr, "120.138.69.12:443");
        assert_eq!(cfg.tcp_servers[1].rtcp_addr, "120.138.69.12:444");

        assert!(detect_voip_is_video(&sources));

        // Top-level rtpIP fallback and audio callType=0 with empty/present video object.
        let audio_payload = serde_json::json!({
            "rtpIP": "120.138.69.20:3015",
            "rtcpIP": "120.138.69.20:3016",
            "extendData": serde_json::json!({
                "callType": 0,
                "video": {"codec": [{"name": "h264"}]}
            }).to_string()
        });
        let (fallback_srvs, _) = parse_servers_and_config(&[Some(&audio_payload)]);
        assert_eq!(fallback_srvs.len(), 1);
        assert_eq!(fallback_srvs[0].rtp_addr, "120.138.69.20:3015");
        assert!(!detect_voip_is_video(&[Some(&audio_payload)]));
    }

    #[test]
    fn outgoing_401_and_answer_params_parsing() {
        let resp_401 = serde_json::json!({
            "data": {
                "id": 99887766u64,
                "fromId": 10001u32,
                "toId": 20002u32,
                "sessId": "sess_401_0123456789abcdef01234567",
                "servers": [{"rtp": "10.0.0.1:3015", "rtcp": "10.0.0.1:3016"}],
                "zrtcConfig": {
                    "srtpMode": 1,
                    "srtpRTCP": 0,
                    "tcpServers": ["10.0.0.2:443"]
                }
            }
        });
        let d401 = unwrap_data_obj(&resp_401);
        assert_eq!(
            pick_str(&[Some(d401), Some(&resp_401)], &["id", "callId", "call_id"]),
            "99887766"
        );
        assert_eq!(
            pick_u32(&[Some(d401), Some(&resp_401)], &["fromId", "uidFrom", "userId"]),
            Some(10001)
        );
        assert_eq!(
            pick_u32(&[Some(d401), Some(&resp_401)], &["toId", "uidTo"]),
            Some(20002)
        );
        let (srvs, cfg) = parse_servers_and_config(&[Some(d401), Some(&resp_401)]);
        assert_eq!(srvs[0].rtp_addr, "10.0.0.1:3015");
        assert_eq!(cfg.srtcp, 0);
        assert_eq!(cfg.tcp_servers.len(), 1);
        assert_eq!(cfg.tcp_servers[0].rtp_addr, "10.0.0.2:443");

        let answer_raw = serde_json::json!({
            "act": "answer",
            "data": {
                "params": serde_json::json!({
                    "status": 0,
                    "codec": [{"name": "opus/48000/2", "payload": 113}],
                    "extendData": serde_json::json!({
                        "srtpMode": 2,
                        "srtcp": 1,
                        "forceTCP": 1
                    }).to_string()
                }).to_string()
            }
        });
        let ans_data = unwrap_data_obj(&answer_raw);
        let ans_params = unwrap_params_obj(ans_data, &answer_raw).unwrap();
        let ans_sources = [Some(&ans_params), Some(ans_data), Some(&answer_raw)];
        assert_eq!(pick_i64(&ans_sources, &["status"]), Some(0));
        let negotiated = negotiate_audio_codec(pick_sources_val(&ans_sources, &["codec"]));
        assert_eq!(negotiated.payload_type, 113);
        let mut final_cfg = cfg;
        apply_peer_extend_data(
            pick_sources_val(&ans_sources, &["extendData"]),
            &mut final_cfg,
        );
        assert_eq!(final_cfg.srtp_mode, 0);
        assert_eq!(final_cfg.srtcp, 0);
        assert!(final_cfg.force_tcp);

        let mut match_1_0 = ZrtpSignalingConfig {
            srtp_mode: 1,
            srtcp: 0,
            force_tcp: true,
            ..ZrtpSignalingConfig::default()
        };
        apply_peer_extend_data(
            Some(&serde_json::json!({ "srtpMode": 1, "srtcp": 0, "forceTCP": 0 })),
            &mut match_1_0,
        );
        assert_eq!(match_1_0.srtp_mode, 1);
        assert_eq!(match_1_0.srtcp, 0);
        assert!(match_1_0.force_tcp);

        let mut match_1_1 = ZrtpSignalingConfig {
            srtp_mode: 1,
            srtcp: 1,
            ..ZrtpSignalingConfig::default()
        };
        apply_peer_extend_data(
            Some(&serde_json::json!({ "srtpMode": 1, "srtcp": 1 })),
            &mut match_1_1,
        );
        assert_eq!(match_1_1.srtp_mode, 1);
        assert_eq!(match_1_1.srtcp, 1);
    }

    #[test]
    fn extend_data_call_type_terminal_actions_and_remote_video_state() {
        let cfg = ZrtpSignalingConfig::default();
        assert_eq!(cfg.srtcp, 0);
        let srv = ZrtpRelayServerInfo {
            rtp_addr: "120.138.69.88:3015".to_string(),
            rtcp_addr: "120.138.69.88:3016".to_string(),
            rtp_ipv6: "[2001:db8::1]:3015".to_string(),
            rtcp_ipv6: "[2001:db8::1]:3016".to_string(),
            sp_tcp: 1,
            tp_type: 0,
        };
        let video_ext: serde_json::Value =
            serde_json::from_str(&build_extend_data_json(&cfg, &srv, false, true)).unwrap();
        assert_eq!(video_ext["callType"], 1);
        assert_eq!(video_ext["srtcp"], 0);
        assert!(video_ext.get("video").is_some());
        let sa = video_ext["serverAddr"].as_array().expect("serverAddr array");
        assert_eq!(sa.len(), 1);
        assert_eq!(sa[0]["rtp"], "120.138.69.88:3015");
        assert_eq!(sa[0]["rtcp"], "120.138.69.88:3016");
        assert_eq!(sa[0]["tpType"], 0);
        assert_eq!(sa[0]["rtpIPv6"], "[2001:db8::1]:3015");
        assert_eq!(sa[0]["rtcpIPv6"], "[2001:db8::1]:3016");

        let srv_v4_only = ZrtpRelayServerInfo::default();
        let audio_ext: serde_json::Value =
            serde_json::from_str(&build_extend_data_json(&cfg, &srv_v4_only, true, false)).unwrap();
        assert_eq!(audio_ext["callType"], 0);
        assert!(audio_ext.get("video").is_none());
        let sa_tcp = audio_ext["serverAddr"].as_array().expect("serverAddr array");
        assert_eq!(sa_tcp[0]["tpType"], 1);
        assert!(sa_tcp[0].get("rtpIPv6").is_none());
        assert!(sa_tcp[0].get("rtcpIPv6").is_none());

        assert!(is_voip_terminal_act("end_call"));
        assert!(is_voip_terminal_act("group_end_call"));
        assert!(is_voip_ringback_act("group_ring_ring"));

        let cam_off = serde_json::json!({"type": 0});
        let cam_on = serde_json::json!({"type": 1});
        assert_eq!(
            parse_remote_video_state("onoff_camera", &[Some(&cam_off)]),
            Some(false)
        );
        assert_eq!(
            parse_remote_video_state("onoff_camera", &[Some(&cam_on)]),
            Some(true)
        );
        assert_eq!(
            parse_remote_video_state("mute_audio", &[Some(&cam_on)]),
            None
        );
    }

    #[test]
    fn compound_rtcp_keyframe_detection_walks_all_subpackets() {
        // RR (32B, pt=201) + SDES (8B, pt=202, words=1) + PLI (12B, pt=206, fmt=1)
        let mut rr_sdes_pli = build_rtcp_rr(1, 2, 10, 0, 0, 0);
        rr_sdes_pli.extend_from_slice(&[0x81, 202, 0x00, 0x01, 0, 0, 0, 1]);
        rr_sdes_pli.extend_from_slice(&build_rtcp_pli(1, 2));
        assert!(is_rtcp_keyframe_request(&rr_sdes_pli));

        // SR (28B, pt=200) + FIR (20B, pt=206, fmt=4, words=4)
        let mut sr_fir = build_rtcp_sr(1, 0, 0, 0, 0, 0);
        sr_fir.extend_from_slice(&[0x84, 206, 0x00, 0x04]);
        sr_fir.extend_from_slice(&[0u8; 16]);
        assert!(is_rtcp_keyframe_request(&sr_fir));

        // RR + NACK (pt=205, fmt=1) must not trigger keyframe request
        let mut rr_nack = build_rtcp_rr(1, 2, 10, 0, 0, 0);
        rr_nack.extend_from_slice(&[0x81, 205, 0x00, 0x02, 0, 0, 0, 1, 0, 0, 0, 2]);
        assert!(!is_rtcp_keyframe_request(&rr_nack));
    }

    #[test]
    fn extend_data_emits_gcc_fec_disabled_and_negotiated_h264_pt() {
        let cfg = ZrtpSignalingConfig {
            video_h264_pt: 102,
            ..ZrtpSignalingConfig::default()
        };
        let srv = ZrtpRelayServerInfo::default();
        let ext: serde_json::Value =
            serde_json::from_str(&build_extend_data_json(&cfg, &srv, false, true)).unwrap();
        assert_eq!(ext["gccMode"], 0);
        assert_eq!(ext["gccAudio"], 0);
        assert_eq!(ext["gccSVLR"], 0);
        assert_eq!(ext["gccEarlyCall"], 0);
        assert_eq!(ext["fecTP"], 0);
        assert_eq!(ext["video"]["codec"][0]["name"], "h264");
        assert_eq!(ext["video"]["codec"][0]["payload"], 102);
        assert_eq!(ext["serverAddr"][0]["rtp"], srv.rtp_addr);
        assert_eq!(ext["serverAddr"][0]["rtcp"], srv.rtcp_addr);

        let audio_ext: serde_json::Value =
            serde_json::from_str(&build_extend_data_json(&cfg, &srv, false, false)).unwrap();
        assert_eq!(audio_ext["gccMode"], 0);
        assert_eq!(audio_ext["fecTP"], 0);
        assert!(audio_ext.get("video").is_none());
    }

    #[test]
    fn peer_extend_and_zrtc_config_parse_video_codec_and_caps() {
        let zrtc = serde_json::json!({
            "maxBitrate": 1200,
            "maxWidth": 1280,
            "maxHeight": 720,
            "codecMaxFps": 24,
        });
        let ext = serde_json::json!({
            "video": {
                "codec": [
                    { "name": "hevc", "payload": 98 },
                    { "name": "H264", "payload": 100 }
                ]
            }
        });
        let (_, cfg) = parse_zrtc_and_extend_only(Some(&zrtc), Some(&ext));
        assert_eq!(cfg.video_h264_pt, 100);
        assert_eq!(cfg.video_max_bitrate_bps, Some(1_200_000));
        assert_eq!(cfg.video_max_width, Some(1280));
        assert_eq!(cfg.video_max_height, Some(720));
        assert_eq!(cfg.video_max_fps, Some(24));

        let mut nested_cfg = ZrtpSignalingConfig::default();
        let nested_ext = serde_json::json!({
            "video": serde_json::json!({
                "codec": serde_json::json!({
                    "name": "H264/90000",
                    "payload": "104"
                }).to_string()
            }).to_string()
        });
        apply_peer_extend_data(Some(&nested_ext), &mut nested_cfg);
        assert_eq!(nested_cfg.video_h264_pt, 104);

        let mut str_pt_cfg = ZrtpSignalingConfig::default();
        let str_pt_ext = serde_json::json!({
            "video": {
                "codec": [
                    { "name": "h264/90000", "payload": "100" }
                ]
            }
        });
        apply_peer_extend_data(Some(&str_pt_ext), &mut str_pt_cfg);
        assert_eq!(str_pt_cfg.video_h264_pt, 100);

        let mut unchanged = ZrtpSignalingConfig::default();
        let bad_ext = serde_json::json!({
            "video": {
                "codec": [
                    { "name": "vp8", "payload": 99 },
                    { "name": "h264", "payload": 95 },
                    { "name": "h264", "payload": 128 }
                ]
            }
        });
        apply_peer_extend_data(Some(&bad_ext), &mut unchanged);
        assert_eq!(unchanged.video_h264_pt, H264_PAYLOAD_TYPE);

        let zero_caps = serde_json::json!({
            "maxBitrate": 0,
            "maxWidth": 0,
            "maxHeight": 0,
            "codecMaxFps": 0,
        });
        let (_, zero_cfg) = parse_zrtc_and_extend_only(Some(&zero_caps), None);
        assert_eq!(zero_cfg.video_max_bitrate_bps, None);
        assert_eq!(zero_cfg.video_max_width, None);
        assert_eq!(zero_cfg.video_max_height, None);
        assert_eq!(zero_cfg.video_max_fps, None);
    }

    #[test]
    fn extract_and_match_peer_answer_servers() {
        let ext_arr = serde_json::json!({
            "tpType": 1,
            "serverAddr": [
                {
                    "rtp": "10.0.0.5:3015",
                    "rtcp": "10.0.0.5:3016",
                    "spTcp": 1
                },
                {
                    "rtp": "10.0.0.5:3015",
                    "rtcp": "10.0.0.5:3016",
                    "tpType": 1
                }
            ]
        });
        let top = serde_json::json!({
            "rtpAddress": "10.0.0.6:3015",
            "rtcpAddress": "10.0.0.6:3016",
            "servers": [
                { "rtp": "10.0.0.5:3015", "rtcp": "10.0.0.5:3016", "tpType": 1 },
                { "rtp": "10.0.0.7:3015", "rtcp": "10.0.0.7:3016", "tpType": 0 }
            ]
        });
        let parsed = extract_peer_answer_servers(&[Some(&top)], Some(&ext_arr));
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].rtp_addr, "10.0.0.5:3015");
        assert_eq!(parsed[0].tp_type, 1);
        assert_eq!(parsed[1].rtp_addr, "10.0.0.7:3015");
        assert_eq!(parsed[2].rtp_addr, "10.0.0.6:3015");

        let ext_str = serde_json::json!({
            "tpType": 0,
            "serverAddr": "10.0.0.9:3015"
        });
        let parsed_str = extract_peer_answer_servers(&[], Some(&ext_str));
        assert_eq!(parsed_str.len(), 1);
        assert_eq!(parsed_str[0].rtp_addr, "10.0.0.9:3015");
        assert_eq!(parsed_str[0].rtcp_addr, "10.0.0.9:3015");
        assert_eq!(parsed_str[0].tp_type, 0);

        let cur_udp = ZrtpRelayServerInfo {
            rtp_addr: "10.0.0.9:3015".to_string(),
            rtcp_addr: "10.0.0.9:3016".to_string(),
            rtp_ipv6: String::new(),
            rtcp_ipv6: String::new(),
            sp_tcp: 1,
            tp_type: 0,
        };
        let cur_addr: SocketAddr = "10.0.0.9:3015".parse().unwrap();
        assert!(relay_matches_peer_server(
            &cur_udp,
            cur_addr,
            false,
            &parsed_str[0],
            false
        ));
        assert!(!relay_matches_peer_server(
            &cur_udp,
            cur_addr,
            false,
            &parsed[0],
            false
        ));
        assert!(!relay_matches_peer_server(
            &cur_udp,
            cur_addr,
            false,
            &parsed_str[0],
            true
        ));
        let cur_tcp_same = ZrtpRelayServerInfo {
            rtp_addr: "10.0.0.5:3015".to_string(),
            rtcp_addr: "10.0.0.5:3016".to_string(),
            rtp_ipv6: String::new(),
            rtcp_ipv6: String::new(),
            sp_tcp: 1,
            tp_type: 1,
        };
        assert!(relay_matches_peer_server(
            &cur_tcp_same,
            "10.0.0.5:3015".parse().unwrap(),
            true,
            &parsed[0],
            true
        ));
    }

    #[test]
    fn sent_video_packet_cache_evicts_oldest_past_capacity() {
        let mut cache = SentVideoPacketCache::new(VIDEO_SENT_CACHE_CAPACITY);
        for seq in 0u16..(VIDEO_SENT_CACHE_CAPACITY as u16 + 5) {
            cache.insert(seq, seq.to_be_bytes().to_vec());
        }
        for evicted in 0u16..5 {
            assert!(cache.get(evicted).is_none());
        }
        assert_eq!(cache.get(5), Some([0u8, 5u8].as_slice()));
        let last = VIDEO_SENT_CACHE_CAPACITY as u16 + 4;
        assert_eq!(cache.get(last), Some(last.to_be_bytes().as_slice()));
    }

    #[test]
    fn video_encode_tier_and_lsr_dlsr_helpers() {
        assert_eq!(select_video_encode_tier(900_000), (1280, 720));
        assert_eq!(select_video_encode_tier(1_500_000), (1280, 720));
        assert_eq!(select_video_encode_tier(899_999), (848, 480));
        assert_eq!(select_video_encode_tier(500_000), (848, 480));
        assert_eq!(select_video_encode_tier(499_999), (640, 368));
        assert_eq!(select_video_encode_tier(200_000), (640, 368));

        let now = Instant::now();
        assert_eq!(compute_lsr_dlsr(None, None, now), (0, 0));
        assert_eq!(compute_lsr_dlsr(Some(0x1234_5678), None, now), (0, 0));
        let earlier = now.checked_sub(Duration::from_millis(500)).unwrap();
        let (lsr, dlsr) = compute_lsr_dlsr(Some(0xabcd_1234), Some(earlier), now);
        assert_eq!(lsr, 0xabcd_1234);
        assert_eq!(dlsr, 32_768);
    }

    #[tokio::test]
    async fn send_end_call_encodes_sub_cmd_2() {
        let srv_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let srv_addr = srv_sock.local_addr().unwrap();
        let cli_sock = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        cli_sock.connect(srv_addr).await.unwrap();

        let handle = ZrtpRelayHandle::new(
            10001,
            0x1122_3344,
            556677,
            "sess_end_call_test".to_string(),
            ZrtpRelayServerInfo::default(),
            srv_addr,
            false,
            RelaySendTransport::Udp(cli_sock),
        );
        handle.send_end_call().await.unwrap();

        let mut buf = [0u8; 128];
        let (n, _) = tokio::time::timeout(Duration::from_secs(2), srv_sock.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        let pkt = ZrtpPacket::decode(&buf[..n]).unwrap();
        assert!(matches!(
            pkt,
            ZrtpPacket::EndCallReq {
                user_id: 10001,
                token: 0x1122_3344,
                sub_cmd: 2,
                call_id: 556677,
                ..
            }
        ));
    }

    #[test]
    fn shared_audio_rtcp_srtp_context_increments_index_monotonically_across_rr_and_sr() {
        let cfg = SrtpConfig::from_zalo_key(
            SrtpMode::AesCm128HmacSha1_80,
            true,
            false,
            false,
            "0123456789abcdef0123456789abcd",
            "session_shared_rtcp_0123456789abc",
        )
        .unwrap();
        let tag_len = cfg.mode.rtcp_tag_len();
        let shared = Arc::new(Mutex::new(SrtpContext::new(cfg.clone())));
        let mut rx = SrtpContext::new(cfg);

        let packets = [
            build_rtcp_rr(111, 222, 1, 0, 0, 0),
            build_rtcp_sr(111, 1, 2, 3, 4, 5),
            build_rtcp_rr(111, 222, 2, 0, 0, 0),
            build_rtcp_sr(111, 6, 7, 8, 9, 10),
        ];

        for (expected_idx, plain) in packets.iter().enumerate() {
            let protected = shared.lock().unwrap().protect_rtcp(plain).unwrap();
            let trailer_pos = protected.len() - tag_len - 4;
            let trailer = u32::from_be_bytes([
                protected[trailer_pos],
                protected[trailer_pos + 1],
                protected[trailer_pos + 2],
                protected[trailer_pos + 3],
            ]);
            assert_eq!(trailer & 0x7fff_ffff, expected_idx as u32);
            let unprotected = rx.unprotect_rtcp(&protected).unwrap();
            assert_eq!(&unprotected, plain);
        }
    }

    #[tokio::test]
    async fn full_loopback_udp_relay_opus_srtp_end_to_end() {
        let srv_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let srv_addr = srv_sock.local_addr().unwrap();
        let expected_call_id = 42_424_242u32;
        let expected_token = 0x1234_5678u32;

        let (end_tx, end_rx) = tokio::sync::oneshot::channel::<u32>();
        let srv_task = tokio::spawn(async move {
            let mut buf = [0u8; MAX_UDP_DATAGRAM_LEN];
            let mut end_sender = Some(end_tx);
            loop {
                let Ok((n, peer)) = srv_sock.recv_from(&mut buf).await else {
                    break;
                };
                let Ok(pkt) = ZrtpPacket::decode(&buf[..n]) else {
                    continue;
                };
                match pkt {
                    ZrtpPacket::Echo {
                        seq,
                        timestamp_ascii,
                    } => {
                        let reply = ZrtpPacket::Echo {
                            seq,
                            timestamp_ascii,
                        }
                        .encode()
                        .unwrap();
                        let _ = srv_sock.send_to(&reply, peer).await;
                    }
                    ZrtpPacket::InitZrtpReq {
                        user_id,
                        call_id,
                        is_caller,
                        ..
                    } => {
                        let resp = ZrtpPacket::InitZrtpResp {
                            cmd: if is_caller { 11 } else { 12 },
                            user_id,
                            res_code: 0,
                            call_id,
                            token: expected_token,
                            extra_data: Vec::new(),
                        }
                        .encode()
                        .unwrap();
                        let _ = srv_sock.send_to(&resp, peer).await;
                    }
                    ZrtpPacket::RelayMediaOut {
                        media_type: RelayMediaOutKind::AudioRtp,
                        token,
                        payload,
                    } => {
                        assert_eq!(token, expected_token);
                        let inbound = ZrtpPacket::RelayRtpIn {
                            is_video: false,
                            is_aux: false,
                            payload,
                        }
                        .encode()
                        .unwrap();
                        let _ = srv_sock.send_to(&inbound, peer).await;
                    }
                    ZrtpPacket::EndCallReq { call_id, token, .. } => {
                        assert_eq!(token, expected_token);
                        if let Some(tx) = end_sender.take() {
                            let _ = tx.send(call_id);
                        }
                        break;
                    }
                    _ => {}
                }
            }
        });

        let servers = vec![ZrtpRelayServerInfo {
            rtp_addr: srv_addr.to_string(),
            rtcp_addr: srv_addr.to_string(),
            rtp_ipv6: String::new(),
            rtcp_ipv6: String::new(),
            sp_tcp: 1,
            tp_type: 0,
        }];
        let mut relay = ZrtpRelaySession::connect(
            &servers,
            &[],
            false,
            true,
            false,
            10001,
            expected_call_id,
            20002,
            "session_loopback_0123456789abcdef".to_string(),
        )
        .await
        .unwrap();
        assert_eq!(relay.token(), expected_token);
        assert!(!relay.is_tcp());

        let srtp_cfg = SrtpConfig::from_zalo_key(
            SrtpMode::AesCm128HmacSha1_80,
            true,
            false,
            false,
            "0123456789abcdef0123456789abcd",
            "session_loopback_0123456789abcdef",
        )
        .unwrap();
        let mut tx_srtp = SrtpContext::new(srtp_cfg.clone());
        let mut rx_srtp = SrtpContext::new(srtp_cfg);

        let mut opus_enc = OpusEncoder::new(16_000, 1, Application::Voip).unwrap();
        opus_enc.bitrate_bps = 20_000;
        let mut opus_dec = OpusDecoder::new(16_000, 1).unwrap();
        let mut enc_buf = [0u8; 1275];

        // Prime two frames so SILK output settles with strong audible energy.
        let mut decoded_pcm = vec![0.0f32; 320];
        for idx in 0..3u16 {
            let pcm: Vec<f32> = (0..320)
                .map(|i| 0.5 * (TAU * 440.0 * ((usize::from(idx) * 320 + i) as f32) / 16_000.0).sin())
                .collect();
            let nbytes = opus_enc.encode(&pcm, 320, &mut enc_buf).unwrap();
            let rtp = RtpPacket {
                version: 2,
                padding: false,
                extension: false,
                marker: false,
                payload_type: OPUS_16K_PAYLOAD_TYPE,
                sequence_number: 100 + idx,
                timestamp: 1000 + u32::from(idx) * 320,
                ssrc: 0x0a0b_0c0d,
                csrc: Vec::new(),
                extension_profile: 0,
                extension_data: Vec::new(),
                payload: enc_buf[..nbytes].to_vec(),
            };
            let protected = tx_srtp.protect_rtp(&rtp.encode()).unwrap();
            relay
                .handle()
                .send_packet(&ZrtpPacket::RelayMediaOut {
                    media_type: RelayMediaOutKind::AudioRtp,
                    token: relay.token(),
                    payload: protected,
                })
                .await
                .unwrap();

            let rx_pkt = tokio::time::timeout(Duration::from_secs(2), relay.recv_packet())
                .await
                .unwrap()
                .unwrap();
            let ZrtpPacket::RelayRtpIn {
                is_video: false,
                is_aux: false,
                payload: rx_srtp_bytes,
            } = rx_pkt
            else {
                panic!("Expected Audio RelayRtpIn packet");
            };
            let plain_rtp = rx_srtp.unprotect_rtp(&rx_srtp_bytes).unwrap();
            let parsed_rtp = RtpPacket::parse(&plain_rtp).unwrap();
            assert_eq!(parsed_rtp.payload_type, OPUS_16K_PAYLOAD_TYPE);
            let dec_len = opus_dec
                .decode(&parsed_rtp.payload, 320, &mut decoded_pcm)
                .unwrap();
            assert_eq!(dec_len, 320);
        }
        assert!(
            compute_rms(&decoded_pcm) > 0.05,
            "expected non-empty decoded PCM matching frame length"
        );

        relay.send_end_call().await.unwrap();
        let ended_cid = tokio::time::timeout(Duration::from_secs(2), end_rx)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ended_cid, expected_call_id);
        srv_task.await.unwrap();
    }

    #[tokio::test]
    async fn full_loopback_tcp_fallback_end_to_end() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let srv_addr = listener.local_addr().unwrap();
        let expected_call_id = 51_515_151u32;
        let expected_token = 0x8765_4321u32;

        let (end_tx, end_rx) = tokio::sync::oneshot::channel::<u32>();
        let srv_task = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut decoder = TcpFrameDecoder::new();
            let mut buf = [0u8; 4096];
            let mut end_sender = Some(end_tx);
            loop {
                let n = stream.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                let frames = decoder.decode_frames(&buf[..n]).unwrap();
                for frame in frames {
                    let pkt = ZrtpPacket::decode(&frame).unwrap();
                    match pkt {
                        ZrtpPacket::InitZrtpReq {
                            user_id,
                            call_id,
                            is_caller,
                            ..
                        } => {
                            let resp = ZrtpPacket::InitZrtpResp {
                                cmd: if is_caller { 11 } else { 12 },
                                user_id,
                                res_code: 0,
                                call_id,
                                token: expected_token,
                                extra_data: Vec::new(),
                            }
                            .encode()
                            .unwrap();
                            let framed = encode_tcp_frame(&resp).unwrap();
                            stream.write_all(&framed).await.unwrap();
                        }
                        ZrtpPacket::RelayMediaOut {
                            media_type: RelayMediaOutKind::AudioRtp,
                            token,
                            payload,
                        } => {
                            assert_eq!(token, expected_token);
                            let inbound = ZrtpPacket::RelayRtpIn {
                                is_video: false,
                                is_aux: false,
                                payload,
                            }
                            .encode()
                            .unwrap();
                            let framed = encode_tcp_frame(&inbound).unwrap();
                            stream.write_all(&framed).await.unwrap();
                        }
                        ZrtpPacket::EndCallReq { call_id, token, .. } => {
                            assert_eq!(token, expected_token);
                            if let Some(tx) = end_sender.take() {
                                let _ = tx.send(call_id);
                            }
                            return;
                        }
                        _ => {}
                    }
                }
            }
        });

        let servers = vec![ZrtpRelayServerInfo {
            rtp_addr: srv_addr.to_string(),
            rtcp_addr: srv_addr.to_string(),
            rtp_ipv6: String::new(),
            rtcp_ipv6: String::new(),
            sp_tcp: 1,
            tp_type: 0,
        }];
        let mut relay = ZrtpRelaySession::connect(
            &servers,
            &[],
            false,
            true,
            false,
            10001,
            expected_call_id,
            20002,
            "session_tcp_fallback_0123456789abc".to_string(),
        )
        .await
        .unwrap();
        assert_eq!(relay.token(), expected_token);
        assert!(relay.is_tcp());

        let srtp_cfg = SrtpConfig::from_zalo_key(
            SrtpMode::AesCm128HmacSha1_80,
            true,
            false,
            false,
            "0123456789abcdef0123456789abcd",
            "session_tcp_fallback_0123456789abc",
        )
        .unwrap();
        let mut tx_srtp = SrtpContext::new(srtp_cfg.clone());
        let mut rx_srtp = SrtpContext::new(srtp_cfg);

        let mut opus_enc = OpusEncoder::new(16_000, 1, Application::Voip).unwrap();
        opus_enc.bitrate_bps = 20_000;
        let mut opus_dec = OpusDecoder::new(16_000, 1).unwrap();
        let mut enc_buf = [0u8; 1275];
        let mut decoded_pcm = vec![0.0f32; 320];

        for idx in 0..3u16 {
            let pcm: Vec<f32> = (0..320)
                .map(|i| 0.5 * (TAU * 440.0 * ((usize::from(idx) * 320 + i) as f32) / 16_000.0).sin())
                .collect();
            let nbytes = opus_enc.encode(&pcm, 320, &mut enc_buf).unwrap();
            let rtp = RtpPacket {
                version: 2,
                padding: false,
                extension: false,
                marker: false,
                payload_type: OPUS_16K_PAYLOAD_TYPE,
                sequence_number: 200 + idx,
                timestamp: 2000 + u32::from(idx) * 320,
                ssrc: 0x1122_3344,
                csrc: Vec::new(),
                extension_profile: 0,
                extension_data: Vec::new(),
                payload: enc_buf[..nbytes].to_vec(),
            };
            let protected = tx_srtp.protect_rtp(&rtp.encode()).unwrap();
            relay
                .handle()
                .send_packet(&ZrtpPacket::RelayMediaOut {
                    media_type: RelayMediaOutKind::AudioRtp,
                    token: relay.token(),
                    payload: protected,
                })
                .await
                .unwrap();

            let rx_pkt = tokio::time::timeout(Duration::from_secs(2), relay.recv_packet())
                .await
                .unwrap()
                .unwrap();
            let ZrtpPacket::RelayRtpIn {
                is_video: false,
                is_aux: false,
                payload: rx_srtp_bytes,
            } = rx_pkt
            else {
                panic!("Expected Audio RelayRtpIn over TCP");
            };
            let plain_rtp = rx_srtp.unprotect_rtp(&rx_srtp_bytes).unwrap();
            let parsed_rtp = RtpPacket::parse(&plain_rtp).unwrap();
            assert_eq!(parsed_rtp.payload_type, OPUS_16K_PAYLOAD_TYPE);
            assert_eq!(
                opus_dec.decode(&parsed_rtp.payload, 320, &mut decoded_pcm).unwrap(),
                320
            );
        }
        assert!(compute_rms(&decoded_pcm) > 0.05);

        relay.send_end_call().await.unwrap();
        let ended_cid = tokio::time::timeout(Duration::from_secs(2), end_rx)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ended_cid, expected_call_id);
        srv_task.await.unwrap();
    }

    #[tokio::test]
    async fn connect_skips_tcp_retry_on_udp_rejected_addr_and_falls_back_to_untouched_tcp_server() {
        let (tcp_same_listener, udp_same_sock, shared_addr) = loop {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            if let Ok(udp) = UdpSocket::bind(addr).await {
                break (listener, udp, addr);
            }
        };

        let tcp_same_accepted = Arc::new(AtomicBool::new(false));
        let tcp_same_accepted_w = Arc::clone(&tcp_same_accepted);
        let tcp_same_task = tokio::spawn(async move {
            if tcp_same_listener.accept().await.is_ok() {
                tcp_same_accepted_w.store(true, Ordering::Release);
            }
        });

        let stop_udp = Arc::new(AtomicBool::new(false));
        let stop_udp_w = Arc::clone(&stop_udp);
        let udp_task = tokio::spawn(async move {
            let mut buf = [0u8; MAX_UDP_DATAGRAM_LEN];
            while !stop_udp_w.load(Ordering::Acquire) {
                match tokio::time::timeout(
                    Duration::from_millis(50),
                    udp_same_sock.recv_from(&mut buf),
                )
                .await
                {
                    Ok(Ok((n, peer))) => {
                        let Ok(pkt) = ZrtpPacket::decode(&buf[..n]) else {
                            continue;
                        };
                        match pkt {
                            ZrtpPacket::Echo {
                                seq,
                                timestamp_ascii,
                            } => {
                                let reply = ZrtpPacket::Echo {
                                    seq,
                                    timestamp_ascii,
                                }
                                .encode()
                                .unwrap();
                                let _ = udp_same_sock.send_to(&reply, peer).await;
                            }
                            ZrtpPacket::InitZrtpReq {
                                user_id,
                                call_id,
                                is_caller,
                                ..
                            } => {
                                let resp = ZrtpPacket::InitZrtpResp {
                                    cmd: if is_caller { 11 } else { 12 },
                                    user_id,
                                    res_code: -106,
                                    call_id,
                                    token: 0,
                                    extra_data: Vec::new(),
                                }
                                .encode()
                                .unwrap();
                                let _ = udp_same_sock.send_to(&resp, peer).await;
                            }
                            _ => {}
                        }
                    }
                    Ok(Err(_)) => break,
                    Err(_) => {}
                }
            }
        });

        let servers = vec![ZrtpRelayServerInfo {
            rtp_addr: shared_addr.to_string(),
            rtcp_addr: shared_addr.to_string(),
            rtp_ipv6: String::new(),
            rtcp_ipv6: String::new(),
            sp_tcp: 1,
            tp_type: 0,
        }];

        // Empty session_id must fail before network probing.
        let empty_sess_err = ZrtpRelaySession::connect(
            &servers,
            &[],
            false,
            true,
            false,
            10001,
            777,
            20002,
            "   ".to_string(),
        )
        .await
        .err()
        .expect("empty session_id must be rejected");
        assert!(empty_sess_err.to_string().contains("session_id"));

        // UDP server rejection (-106) must NOT retry TCP on the exact same address.
        let rej_err = ZrtpRelaySession::connect(
            &servers,
            &[],
            false,
            true,
            false,
            10001,
            777,
            20002,
            "sess_reject_106_0123456789abcdef".to_string(),
        )
        .await
        .err()
        .expect("UDP server rejection must fail without TCP retry on same addr");
        assert!(rej_err.to_string().contains("-106"));
        assert!(!tcp_same_accepted.load(Ordering::Acquire));

        // With an untouched tcp_servers entry, connect falls back to that TCP server cleanly.
        let tcp_only_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let tcp_only_addr = tcp_only_listener.local_addr().unwrap();
        let expected_token = 0x55aa_1234u32;
        let tcp_only_task = tokio::spawn(async move {
            let (mut stream, _) = tcp_only_listener.accept().await.unwrap();
            let mut decoder = TcpFrameDecoder::new();
            let mut buf = [0u8; 4096];
            loop {
                let n = stream.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                for frame in decoder.decode_frames(&buf[..n]).unwrap() {
                    match ZrtpPacket::decode(&frame).unwrap() {
                        ZrtpPacket::InitZrtpReq {
                            user_id,
                            call_id,
                            is_caller,
                            ..
                        } => {
                            let resp = ZrtpPacket::InitZrtpResp {
                                cmd: if is_caller { 11 } else { 12 },
                                user_id,
                                res_code: 0,
                                call_id,
                                token: expected_token,
                                extra_data: Vec::new(),
                            }
                            .encode()
                            .unwrap();
                            stream.write_all(&encode_tcp_frame(&resp).unwrap()).await.unwrap();
                        }
                        ZrtpPacket::EndCallReq { .. } => return,
                        _ => {}
                    }
                }
            }
        });

        let tcp_servers = vec![ZrtpRelayServerInfo {
            rtp_addr: tcp_only_addr.to_string(),
            rtcp_addr: tcp_only_addr.to_string(),
            rtp_ipv6: String::new(),
            rtcp_ipv6: String::new(),
            sp_tcp: 1,
            tp_type: 1,
        }];
        let relay = ZrtpRelaySession::connect(
            &servers,
            &tcp_servers,
            false,
            true,
            false,
            10001,
            777,
            20002,
            "sess_reject_106_0123456789abcdef".to_string(),
        )
        .await
        .unwrap();
        assert!(relay.is_tcp());
        assert_eq!(relay.server_addr(), tcp_only_addr);
        assert_eq!(relay.token(), expected_token);
        assert!(!tcp_same_accepted.load(Ordering::Acquire));

        relay.send_end_call().await.unwrap();
        stop_udp.store(true, Ordering::Release);
        tcp_only_task.await.unwrap();
        udp_task.await.unwrap();
        tcp_same_task.abort();
    }

    #[test]
    fn video_tier_hysteresis_avsync_explicit_srtp_and_relay_swap() {
        assert_eq!(select_video_encode_tier_hysteresis((640, 368), 520_000), (640, 368));
        assert_eq!(select_video_encode_tier_hysteresis((640, 368), 560_000), (848, 480));
        assert_eq!(select_video_encode_tier_hysteresis((848, 480), 460_000), (848, 480));
        assert_eq!(select_video_encode_tier_hysteresis((848, 480), 439_999), (640, 368));
        assert_eq!(select_video_encode_tier_hysteresis((848, 480), 950_000), (848, 480));
        assert_eq!(select_video_encode_tier_hysteresis((848, 480), 980_000), (1280, 720));
        assert_eq!(select_video_encode_tier_hysteresis((1280, 720), 850_000), (1280, 720));
        assert_eq!(select_video_encode_tier_hysteresis((1280, 720), 819_999), (848, 480));

        let mut clock = AvSyncClock::default();
        assert_eq!(clock.compute_video_playout_delay_ms(Some(1000), Some(90_000), 90_000), 0);
        clock.on_audio_sr(65_536, 16_000, 16_000);
        clock.on_audio_rtp(16_000);
        // Video 100ms ahead -> bounded positive delay.
        assert!(clock.compute_video_playout_delay_ms(Some(65_536), Some(90_000), 99_000) <= 120);
        assert!(clock.compute_video_playout_delay_ms(Some(65_536), Some(90_000), 99_000) > 0);
        // Video far ahead (> 350ms) -> ignored (returns 0).
        assert_eq!(clock.compute_video_playout_delay_ms(Some(65_536), Some(90_000), 140_000), 0);

        let mut implicit_cfg = ZrtpSignalingConfig {
            srtp_mode: 0,
            has_explicit_srtp: false,
            ..ZrtpSignalingConfig::default()
        };
        apply_peer_extend_data(
            Some(&serde_json::json!({ "srtpMode": 1, "srtcp": 1 })),
            &mut implicit_cfg,
        );
        assert_eq!(implicit_cfg.srtp_mode, 1);
        assert_eq!(implicit_cfg.srtcp, 1);

        let mut explicit_cfg = ZrtpSignalingConfig {
            srtp_mode: 1,
            srtcp: 1,
            has_explicit_srtp: true,
            ..ZrtpSignalingConfig::default()
        };
        apply_peer_extend_data(
            Some(&serde_json::json!({ "srtpMode": 2, "srtcp": 1 })),
            &mut explicit_cfg,
        );
        assert_eq!(explicit_cfg.srtp_mode, 0);
        assert_eq!(explicit_cfg.srtcp, 0);

        let (tx_a, _rx_a) = mpsc::channel(1);
        let (tx_b, _rx_b) = mpsc::channel(1);
        let h_a = ZrtpRelayHandle::new(
            1,
            0xaa,
            9,
            "s".into(),
            ZrtpRelayServerInfo::default(),
            "127.0.0.1:1000".parse().unwrap(),
            false,
            RelaySendTransport::Tcp(tx_a),
        );
        let h_b = ZrtpRelayHandle::new(
            1,
            0xbb,
            9,
            "s".into(),
            ZrtpRelayServerInfo::default(),
            "127.0.0.1:2000".parse().unwrap(),
            true,
            RelaySendTransport::Tcp(tx_b),
        );
        h_a.swap_from(&h_b);
        assert_eq!(h_a.token(), 0xbb);
        assert!(h_a.is_tcp());
        assert_eq!(h_a.server_addr(), "127.0.0.1:2000".parse::<SocketAddr>().unwrap());
    }

    #[test]
    fn voip_terminal_actions_and_call_id_matching_handle_hangup_variants_and_empty_ids() {
        for act in [
            "end",
            "end_call",
            "hangup",
            "finished",
            "bye",
            "group_end_call",
            "group_hangup",
            "group_finished",
        ] {
            assert!(is_voip_terminal_act(act), "expected terminal act: {act}");
        }
        for act in ["", "accept", "ringring", "onoff_camera", "group_accept"] {
            assert!(!is_voip_terminal_act(act), "unexpected terminal act: {act}");
        }

        assert!(!voip_active_call_matches("call_123", ""));
        assert!(!voip_active_call_matches("call_123", "call_999"));
        assert!(voip_active_call_matches("call_123", "call_123"));
        assert!(voip_active_call_matches("", "call_123"));
        assert!(voip_active_call_matches("", ""));
    }
}
