use std::collections::HashMap;

use aes::Aes128;
use aes::cipher::{KeyIvInit, StreamCipher};
use ctr::Ctr128BE;
use hmac::{Hmac, Mac};
use sha1::Sha1;

use crate::error::{Result, ZaloError};

type Aes128Ctr = Ctr128BE<Aes128>;
type HmacSha1 = Hmac<Sha1>;

const MASTER_KEY_LEN: usize = 16;
const MASTER_SALT_LEN: usize = 14;
const TOTAL_KEY_MATERIAL_LEN: usize = MASTER_KEY_LEN + MASTER_SALT_LEN;

const LABEL_RTP_ENC: u8 = 0x00;
const LABEL_RTP_AUTH: u8 = 0x01;
const LABEL_RTP_SALT: u8 = 0x02;
const LABEL_RTCP_ENC: u8 = 0x03;
const LABEL_RTCP_AUTH: u8 = 0x04;
const LABEL_RTCP_SALT: u8 = 0x05;

/// SRTP cipher and authentication mode matching `ZaloCall.exe` / `libsrtp`.
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SrtpMode {
    Disabled = 0,
    AesCm128HmacSha1_80 = 1,
    AesCm128HmacSha1_32 = 2,
    AesCm128NullAuth = 3,
}

impl SrtpMode {
    /// Converts a signaling integer mode (`1..=3`) to [`SrtpMode`], returning [`Self::Disabled`] otherwise.
    pub const fn from_i32(mode: i32) -> Self {
        match mode {
            1 => Self::AesCm128HmacSha1_80,
            2 => Self::AesCm128HmacSha1_32,
            3 => Self::AesCm128NullAuth,
            _ => Self::Disabled,
        }
    }

    /// Resolves [`SrtpMode`] from signaling boolean flags.
    pub const fn from_bool_flags(enabled: bool, short_tag_32: bool, null_auth: bool) -> Self {
        if !enabled {
            Self::Disabled
        } else if null_auth {
            Self::AesCm128NullAuth
        } else if short_tag_32 {
            Self::AesCm128HmacSha1_32
        } else {
            Self::AesCm128HmacSha1_80
        }
    }

    /// Returns `true` when SRTP protection is active.
    pub const fn is_enabled(self) -> bool {
        !matches!(self, Self::Disabled)
    }

    /// Authentication tag length in bytes for RTP packets.
    pub const fn rtp_tag_len(self) -> usize {
        match self {
            Self::AesCm128HmacSha1_80 => 10,
            Self::AesCm128HmacSha1_32 => 4,
            Self::AesCm128NullAuth | Self::Disabled => 0,
        }
    }

    /// Authentication tag length in bytes for RTCP packets (`libsrtp` uses 10B for both 80 and 32).
    pub const fn rtcp_tag_len(self) -> usize {
        match self {
            Self::AesCm128HmacSha1_80 | Self::AesCm128HmacSha1_32 => 10,
            Self::AesCm128NullAuth | Self::Disabled => 0,
        }
    }
}

/// Configuration for a single SRTP/SRTCP session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SrtpConfig {
    pub mode: SrtpMode,
    pub protect_rtcp: bool,
    pub no_seq: bool,
    pub no_ssrc: bool,
    pub master_key: [u8; MASTER_KEY_LEN],
    pub master_salt: [u8; MASTER_SALT_LEN],
}

impl SrtpConfig {
    /// Constructs [`SrtpConfig`] from Zalo signaling parameters (`srtp_key` or `session_id[..30]` fallback).
    ///
    /// When `no_seq` is `true` and `mode != SrtpMode::Disabled`, forces `mode` to
    /// [`SrtpMode::AesCm128NullAuth`] to match `ZaloCall.exe` SFU sequence-rewrite behavior.
    pub fn from_zalo_key(
        mode: SrtpMode,
        protect_rtcp: bool,
        no_seq: bool,
        no_ssrc: bool,
        srtp_key: &str,
        session_id: &str,
    ) -> Result<Self> {
        let effective_mode = if no_seq && mode != SrtpMode::Disabled {
            SrtpMode::AesCm128NullAuth
        } else {
            mode
        };

        let mut master_key = [0u8; MASTER_KEY_LEN];
        let mut master_salt = [0u8; MASTER_SALT_LEN];

        if effective_mode == SrtpMode::Disabled {
            if srtp_key.len() == TOTAL_KEY_MATERIAL_LEN {
                let raw = srtp_key.as_bytes();
                master_key.copy_from_slice(&raw[..MASTER_KEY_LEN]);
                master_salt.copy_from_slice(&raw[MASTER_KEY_LEN..TOTAL_KEY_MATERIAL_LEN]);
            } else if srtp_key.is_empty() && session_id.len() >= TOTAL_KEY_MATERIAL_LEN {
                let raw = session_id.as_bytes();
                master_key.copy_from_slice(&raw[..MASTER_KEY_LEN]);
                master_salt.copy_from_slice(&raw[MASTER_KEY_LEN..TOTAL_KEY_MATERIAL_LEN]);
            }
            return Ok(Self {
                mode: effective_mode,
                protect_rtcp,
                no_seq,
                no_ssrc,
                master_key,
                master_salt,
            });
        }

        let key_bytes: &[u8] = if !srtp_key.is_empty() {
            let raw = srtp_key.as_bytes();
            if raw.len() != TOTAL_KEY_MATERIAL_LEN {
                return Err(ZaloError::Crypto(format!(
                    "Invalid srtp_key length: expected {TOTAL_KEY_MATERIAL_LEN} bytes, got {}",
                    raw.len()
                )));
            }
            raw
        } else {
            let raw = session_id.as_bytes();
            if raw.len() < TOTAL_KEY_MATERIAL_LEN {
                return Err(ZaloError::Crypto(format!(
                    "Insufficient session_id length for SRTP fallback key: need >= {TOTAL_KEY_MATERIAL_LEN} bytes, got {}",
                    raw.len()
                )));
            }
            &raw[..TOTAL_KEY_MATERIAL_LEN]
        };

        master_key.copy_from_slice(&key_bytes[..MASTER_KEY_LEN]);
        master_salt.copy_from_slice(&key_bytes[MASTER_KEY_LEN..TOTAL_KEY_MATERIAL_LEN]);

        Ok(Self {
            mode: effective_mode,
            protect_rtcp,
            no_seq,
            no_ssrc,
            master_key,
            master_salt,
        })
    }
}

/// Derived RFC 3711 §4.3.1 SRTP and SRTCP session keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SrtpSessionKeys {
    pub rtp_enc_key: [u8; 16],
    pub rtp_auth_key: [u8; 20],
    pub rtp_salt_key: [u8; 14],
    pub rtcp_enc_key: [u8; 16],
    pub rtcp_auth_key: [u8; 20],
    pub rtcp_salt_key: [u8; 14],
}

impl SrtpSessionKeys {
    /// Derives all 6 SRTP and SRTCP session keys using the RFC 3711 §4.3.1 AES-128-CM PRF (`kdr = 0`).
    pub fn derive(master_key: &[u8; 16], master_salt: &[u8; 14]) -> Self {
        let mut rtp_enc_key = [0u8; 16];
        let mut rtp_auth_key = [0u8; 20];
        let mut rtp_salt_key = [0u8; 14];
        let mut rtcp_enc_key = [0u8; 16];
        let mut rtcp_auth_key = [0u8; 20];
        let mut rtcp_salt_key = [0u8; 14];

        derive_key_material(master_key, master_salt, LABEL_RTP_ENC, &mut rtp_enc_key);
        derive_key_material(master_key, master_salt, LABEL_RTP_AUTH, &mut rtp_auth_key);
        derive_key_material(master_key, master_salt, LABEL_RTP_SALT, &mut rtp_salt_key);
        derive_key_material(master_key, master_salt, LABEL_RTCP_ENC, &mut rtcp_enc_key);
        derive_key_material(master_key, master_salt, LABEL_RTCP_AUTH, &mut rtcp_auth_key);
        derive_key_material(master_key, master_salt, LABEL_RTCP_SALT, &mut rtcp_salt_key);

        Self {
            rtp_enc_key,
            rtp_auth_key,
            rtp_salt_key,
            rtcp_enc_key,
            rtcp_auth_key,
            rtcp_salt_key,
        }
    }
}

/// Computes the byte length of an RTP header (`12 + 4 * CC + optional X extension`),
/// validating version `V = 2` and packet bounds.
pub fn rtp_header_len(buf: &[u8]) -> Result<usize> {
    if buf.len() < 12 {
        return Err(ZaloError::InvalidArgument(format!(
            "RTP packet too short: expected >= 12 bytes, got {}",
            buf.len()
        )));
    }
    let version = buf[0] >> 6;
    if version != 2 {
        return Err(ZaloError::InvalidArgument(format!(
            "Unsupported RTP version: expected 2, got {version}"
        )));
    }
    let cc = (buf[0] & 0x0f) as usize;
    let mut hdr_len = 12 + 4 * cc;
    if hdr_len > buf.len() {
        return Err(ZaloError::InvalidArgument(format!(
            "RTP CSRC list truncated: need {hdr_len} bytes, got {}",
            buf.len()
        )));
    }
    if (buf[0] & 0x10) != 0 {
        if hdr_len + 4 > buf.len() {
            return Err(ZaloError::InvalidArgument(
                "RTP header extension prefix truncated".into(),
            ));
        }
        let ext_words = u16::from_be_bytes([buf[hdr_len + 2], buf[hdr_len + 3]]) as usize;
        let ext_bytes = 4usize
            .checked_add(ext_words.saturating_mul(4))
            .ok_or_else(|| ZaloError::InvalidArgument("RTP extension length overflow".into()))?;
        hdr_len = hdr_len
            .checked_add(ext_bytes)
            .ok_or_else(|| ZaloError::InvalidArgument("RTP header length overflow".into()))?;
        if hdr_len > buf.len() {
            return Err(ZaloError::InvalidArgument(format!(
                "RTP header extension truncated: need {hdr_len} bytes, got {}",
                buf.len()
            )));
        }
    }
    Ok(hdr_len)
}

#[derive(Debug, Clone, Copy, Default)]
struct SsrcRocState {
    initialized: bool,
    s_l: u16,
    roc: u32,
    replay_mask: u64,
}

impl SsrcRocState {
    fn estimate(&self, seq: u16) -> u32 {
        if !self.initialized {
            return 0;
        }
        if self.s_l < 32_768 {
            if seq.wrapping_sub(self.s_l) > 32_768 && self.roc > 0 {
                self.roc.wrapping_sub(1)
            } else {
                self.roc
            }
        } else if self.s_l - 32_768 > seq {
            self.roc.wrapping_add(1)
        } else {
            self.roc
        }
    }

    fn check_replay(&self, index_48: u64) -> Result<()> {
        if !self.initialized {
            return Ok(());
        }
        let max_idx = (u64::from(self.roc) << 16) | u64::from(self.s_l);
        if index_48 > max_idx {
            return Ok(());
        }
        let delta = max_idx - index_48;
        if delta >= 64 {
            return Err(ZaloError::Crypto("SRTP packet too old (replay window)".into()));
        }
        if (self.replay_mask & (1u64 << delta)) != 0 {
            return Err(ZaloError::Crypto("SRTP duplicate packet (replay)".into()));
        }
        Ok(())
    }

    fn record_replay(&mut self, seq: u16, roc: u32, index_48: u64) {
        if !self.initialized {
            self.initialized = true;
            self.s_l = seq;
            self.roc = roc;
            self.replay_mask = 1;
            return;
        }
        let max_idx = (u64::from(self.roc) << 16) | u64::from(self.s_l);
        if index_48 > max_idx {
            let shift = index_48 - max_idx;
            self.replay_mask = if shift >= 64 {
                1
            } else {
                (self.replay_mask << shift) | 1
            };
            self.roc = roc;
            self.s_l = seq;
        } else {
            let delta = max_idx - index_48;
            if delta < 64 {
                self.replay_mask |= 1u64 << delta;
            }
        }
    }

    fn update(&mut self, seq: u16, v: u32) {
        let index_48 = (u64::from(v) << 16) | u64::from(seq);
        self.record_replay(seq, v, index_48);
    }
}

/// Stateful RFC 3711 SRTP/SRTCP transformer with independent TX/RX rollover counters.
#[derive(Debug, Clone)]
pub struct SrtpContext {
    config: SrtpConfig,
    keys: SrtpSessionKeys,
    tx_roc: HashMap<u32, SsrcRocState>,
    rx_roc: HashMap<u32, SsrcRocState>,
    tx_srtcp_index: u32,
    rx_srtcp_init: bool,
    rx_srtcp_max_idx: u32,
    rx_srtcp_replay_mask: u64,
}

impl SrtpContext {
    /// Creates a new [`SrtpContext`] and derives initial RFC 3711 session keys.
    pub fn new(config: SrtpConfig) -> Self {
        let keys = SrtpSessionKeys::derive(&config.master_key, &config.master_salt);
        Self {
            config,
            keys,
            tx_roc: HashMap::new(),
            rx_roc: HashMap::new(),
            tx_srtcp_index: 0,
            rx_srtcp_init: false,
            rx_srtcp_max_idx: 0,
            rx_srtcp_replay_mask: 0,
        }
    }

    /// Returns the active [`SrtpConfig`].
    pub fn config(&self) -> &SrtpConfig {
        &self.config
    }

    /// Returns the derived [`SrtpSessionKeys`].
    pub fn keys(&self) -> &SrtpSessionKeys {
        &self.keys
    }

    /// Encrypts and authenticates an RTP packet into an SRTP packet.
    pub fn protect_rtp(&mut self, rtp: &[u8]) -> Result<Vec<u8>> {
        let hdr_len = rtp_header_len(rtp)?;
        if self.config.mode == SrtpMode::Disabled {
            return Ok(rtp.to_vec());
        }

        let mut buf = rtp.to_vec();
        let saved_seq = [buf[2], buf[3]];
        let saved_ssrc = [buf[8], buf[9], buf[10], buf[11]];

        if self.config.no_seq {
            buf[2] = 0;
            buf[3] = 0;
        }
        if self.config.no_ssrc {
            buf[8..12].fill(0);
        }

        let seq = u16::from_be_bytes([buf[2], buf[3]]);
        let ssrc = u32::from_be_bytes([buf[8], buf[9], buf[10], buf[11]]);

        let roc = if self.config.no_seq {
            0
        } else {
            let state = self.tx_roc.entry(ssrc).or_default();
            let v = state.estimate(seq);
            state.update(seq, v);
            v
        };

        let index_48 = (u64::from(roc) << 16) | u64::from(seq);
        apply_aes_cm(
            &self.keys.rtp_enc_key,
            &self.keys.rtp_salt_key,
            ssrc,
            index_48,
            &mut buf[hdr_len..],
        );

        let tag_len = self.config.mode.rtp_tag_len();
        if tag_len > 0 {
            let mut mac = <HmacSha1 as Mac>::new_from_slice(&self.keys.rtp_auth_key)
                .map_err(|e| ZaloError::Crypto(format!("SRTP HMAC-SHA1 key error: {e}")))?;
            mac.update(&buf);
            mac.update(&roc.to_be_bytes());
            let tag = mac.finalize().into_bytes();
            buf.extend_from_slice(&tag[..tag_len]);
        }

        if self.config.no_seq {
            buf[2..4].copy_from_slice(&saved_seq);
        }
        if self.config.no_ssrc {
            buf[8..12].copy_from_slice(&saved_ssrc);
        }

        Ok(buf)
    }

    /// Verifies and decrypts an SRTP packet into a plaintext RTP packet.
    pub fn unprotect_rtp(&mut self, srtp: &[u8]) -> Result<Vec<u8>> {
        if self.config.mode == SrtpMode::Disabled {
            let _ = rtp_header_len(srtp)?;
            return Ok(srtp.to_vec());
        }

        let tag_len = self.config.mode.rtp_tag_len();
        if srtp.len() < 12 + tag_len {
            return Err(ZaloError::Crypto(format!(
                "SRTP packet too short for auth tag: {} bytes (need >= {})",
                srtp.len(),
                12 + tag_len
            )));
        }

        let auth_end = srtp.len() - tag_len;
        let hdr_len = rtp_header_len(&srtp[..auth_end])?;
        let mut buf = srtp[..auth_end].to_vec();
        let tag = &srtp[auth_end..];

        let saved_seq = [buf[2], buf[3]];
        let saved_ssrc = [buf[8], buf[9], buf[10], buf[11]];

        if self.config.no_seq {
            buf[2] = 0;
            buf[3] = 0;
        }
        if self.config.no_ssrc {
            buf[8..12].fill(0);
        }

        let seq = u16::from_be_bytes([buf[2], buf[3]]);
        let ssrc = u32::from_be_bytes([buf[8], buf[9], buf[10], buf[11]]);

        let roc = if self.config.no_seq {
            0
        } else {
            self.rx_roc.get(&ssrc).copied().unwrap_or_default().estimate(seq)
        };
        let index_48 = (u64::from(roc) << 16) | u64::from(seq);

        if !self.config.no_seq
            && let Some(state) = self.rx_roc.get(&ssrc)
        {
            state.check_replay(index_48)?;
        }

        if tag_len > 0 {
            let mut mac = <HmacSha1 as Mac>::new_from_slice(&self.keys.rtp_auth_key)
                .map_err(|e| ZaloError::Crypto(format!("SRTP HMAC-SHA1 key error: {e}")))?;
            mac.update(&buf);
            mac.update(&roc.to_be_bytes());
            mac.verify_truncated_left(tag)
                .map_err(|_| ZaloError::Crypto("SRTP authentication tag mismatch".into()))?;
        }

        if !self.config.no_seq {
            self.rx_roc.entry(ssrc).or_default().record_replay(seq, roc, index_48);
        }

        apply_aes_cm(
            &self.keys.rtp_enc_key,
            &self.keys.rtp_salt_key,
            ssrc,
            index_48,
            &mut buf[hdr_len..],
        );

        if self.config.no_seq {
            buf[2..4].copy_from_slice(&saved_seq);
        }
        if self.config.no_ssrc {
            buf[8..12].copy_from_slice(&saved_ssrc);
        }

        Ok(buf)
    }

    /// Encrypts and authenticates an RTCP packet into an SRTCP packet (when `protect_rtcp` is enabled).
    pub fn protect_rtcp(&mut self, rtcp: &[u8]) -> Result<Vec<u8>> {
        if self.config.mode == SrtpMode::Disabled || !self.config.protect_rtcp {
            return Ok(rtcp.to_vec());
        }
        if rtcp.len() < 8 {
            return Err(ZaloError::InvalidArgument(format!(
                "RTCP packet too short: expected >= 8 bytes, got {}",
                rtcp.len()
            )));
        }

        let saved_ssrc = [rtcp[4], rtcp[5], rtcp[6], rtcp[7]];
        let idx = self.tx_srtcp_index & 0x7fff_ffff;
        self.tx_srtcp_index = self.tx_srtcp_index.wrapping_add(1) & 0x7fff_ffff;

        let tag_len = self.config.mode.rtcp_tag_len();
        let mut buf = Vec::with_capacity(rtcp.len() + 4 + tag_len);
        buf.extend_from_slice(rtcp);
        if self.config.no_ssrc {
            buf[4..8].fill(0);
        }
        let ssrc = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]);

        apply_aes_cm(
            &self.keys.rtcp_enc_key,
            &self.keys.rtcp_salt_key,
            ssrc,
            u64::from(idx),
            &mut buf[8..],
        );
        buf.extend_from_slice(&(0x8000_0000 | idx).to_be_bytes());

        if tag_len > 0 {
            let mut mac = <HmacSha1 as Mac>::new_from_slice(&self.keys.rtcp_auth_key)
                .map_err(|e| ZaloError::Crypto(format!("SRTCP HMAC-SHA1 key error: {e}")))?;
            mac.update(&buf);
            let tag = mac.finalize().into_bytes();
            buf.extend_from_slice(&tag[..tag_len]);
        }

        if self.config.no_ssrc {
            buf[4..8].copy_from_slice(&saved_ssrc);
        }

        Ok(buf)
    }

    /// Verifies and decrypts an SRTCP packet into a plaintext RTCP packet (when `protect_rtcp` is enabled).
    pub fn unprotect_rtcp(&mut self, srtcp: &[u8]) -> Result<Vec<u8>> {
        if self.config.mode == SrtpMode::Disabled || !self.config.protect_rtcp {
            return Ok(srtcp.to_vec());
        }

        let tag_len = self.config.mode.rtcp_tag_len();
        let min_len = 8 + 4 + tag_len;
        if srtcp.len() < min_len {
            return Err(ZaloError::Crypto(format!(
                "SRTCP packet too short: expected >= {min_len} bytes, got {}",
                srtcp.len()
            )));
        }

        let auth_end = srtcp.len() - tag_len;
        let mut auth_buf = srtcp[..auth_end].to_vec();
        let saved_ssrc = [auth_buf[4], auth_buf[5], auth_buf[6], auth_buf[7]];
        if self.config.no_ssrc {
            auth_buf[4..8].fill(0);
        }
        let tag = &srtcp[auth_end..];

        let trailer_start = auth_buf.len() - 4;
        let trailer = u32::from_be_bytes([
            auth_buf[trailer_start],
            auth_buf[trailer_start + 1],
            auth_buf[trailer_start + 2],
            auth_buf[trailer_start + 3],
        ]);
        let encrypted = (trailer & 0x8000_0000) != 0;
        let idx = trailer & 0x7fff_ffff;

        if self.rx_srtcp_init && idx <= self.rx_srtcp_max_idx {
            let delta = self.rx_srtcp_max_idx - idx;
            if delta >= 64 {
                return Err(ZaloError::Crypto("SRTCP packet too old (replay window)".into()));
            }
            if (self.rx_srtcp_replay_mask & (1u64 << delta)) != 0 {
                return Err(ZaloError::Crypto("SRTCP duplicate packet (replay)".into()));
            }
        }

        if tag_len > 0 {
            let mut mac = <HmacSha1 as Mac>::new_from_slice(&self.keys.rtcp_auth_key)
                .map_err(|e| ZaloError::Crypto(format!("SRTCP HMAC-SHA1 key error: {e}")))?;
            mac.update(&auth_buf);
            mac.verify_truncated_left(tag)
                .map_err(|_| ZaloError::Crypto("SRTCP authentication tag mismatch".into()))?;
        }

        if !self.rx_srtcp_init {
            self.rx_srtcp_init = true;
            self.rx_srtcp_max_idx = idx;
            self.rx_srtcp_replay_mask = 1;
        } else if idx > self.rx_srtcp_max_idx {
            let shift = idx - self.rx_srtcp_max_idx;
            self.rx_srtcp_replay_mask = if shift >= 64 {
                1
            } else {
                (self.rx_srtcp_replay_mask << shift) | 1
            };
            self.rx_srtcp_max_idx = idx;
        } else {
            let delta = self.rx_srtcp_max_idx - idx;
            if delta < 64 {
                self.rx_srtcp_replay_mask |= 1u64 << delta;
            }
        }

        let mut plain = auth_buf[..trailer_start].to_vec();
        if encrypted {
            let ssrc = u32::from_be_bytes([plain[4], plain[5], plain[6], plain[7]]);
            apply_aes_cm(
                &self.keys.rtcp_enc_key,
                &self.keys.rtcp_salt_key,
                ssrc,
                u64::from(idx),
                &mut plain[8..],
            );
        }

        if self.config.no_ssrc {
            plain[4..8].copy_from_slice(&saved_ssrc);
        }

        Ok(plain)
    }
}

fn derive_key_material(master_key: &[u8; 16], master_salt: &[u8; 14], label: u8, out: &mut [u8]) {
    let mut iv = [0u8; 16];
    iv[..14].copy_from_slice(master_salt);
    iv[7] ^= label;
    out.fill(0);
    let mut cipher = Aes128Ctr::new(master_key.into(), (&iv).into());
    cipher.apply_keystream(out);
}

fn apply_aes_cm(
    enc_key: &[u8; 16],
    salt_key: &[u8; 14],
    ssrc: u32,
    index_48: u64,
    payload: &mut [u8],
) {
    if payload.is_empty() {
        return;
    }
    let mut iv = [0u8; 16];
    iv[..14].copy_from_slice(salt_key);
    let ssrc_be = ssrc.to_be_bytes();
    for (slot, b) in iv[4..8].iter_mut().zip(ssrc_be) {
        *slot ^= b;
    }
    let idx_be = index_48.to_be_bytes();
    for (slot, b) in iv[8..14].iter_mut().zip(idx_be[2..8].iter().copied()) {
        *slot ^= b;
    }
    let mut cipher = Aes128Ctr::new(enc_key.into(), (&iv).into());
    cipher.apply_keystream(payload);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_hex_fixed<const N: usize>(s: &str) -> [u8; N] {
        hex::decode(s).unwrap().try_into().unwrap()
    }

    fn sample_rtp(seq: u16, ssrc: u32, payload: &[u8]) -> Vec<u8> {
        let mut pkt = vec![0x80, 0x6f];
        pkt.extend_from_slice(&seq.to_be_bytes());
        pkt.extend_from_slice(&0x0102_0304u32.to_be_bytes());
        pkt.extend_from_slice(&ssrc.to_be_bytes());
        pkt.extend_from_slice(payload);
        pkt
    }

    fn sample_rtcp(ssrc: u32, body: &[u8]) -> Vec<u8> {
        let mut pkt = vec![0x81, 201, 0x00, 0x07];
        pkt.extend_from_slice(&ssrc.to_be_bytes());
        pkt.extend_from_slice(body);
        pkt
    }

    fn test_config(mode: SrtpMode, protect_rtcp: bool, no_seq: bool, no_ssrc: bool) -> SrtpConfig {
        let key_str = "0123456789abcdef0123456789abcd";
        SrtpConfig::from_zalo_key(mode, protect_rtcp, no_seq, no_ssrc, key_str, "").unwrap()
    }

    #[test]
    fn rfc3711_appendix_b3_key_derivation_vectors() {
        let master_key: [u8; 16] = decode_hex_fixed("e1f97a0d3e018be0d64fa32c06de4139");
        let master_salt: [u8; 14] = decode_hex_fixed("0ec675ad498afeebb6960b3aabe6");

        let keys = SrtpSessionKeys::derive(&master_key, &master_salt);
        assert_eq!(
            keys.rtp_enc_key,
            decode_hex_fixed::<16>("c61e7a93744f39ee10734afe3ff7a087")
        );
        assert_eq!(
            keys.rtp_auth_key,
            decode_hex_fixed::<20>("cebe321f6ff7716b6fd4ab49af256a156d38baa4")
        );
        assert_eq!(
            keys.rtp_salt_key,
            decode_hex_fixed::<14>("30cbbc08863d8c85d49db34a9ae1")
        );
    }

    #[test]
    fn rfc3711_appendix_b2_aes_cm_keystream_vector() {
        let session_key: [u8; 16] = decode_hex_fixed("2b7e151628aed2a6abf7158809cf4f3c");
        let session_salt: [u8; 14] = decode_hex_fixed("f0f1f2f3f4f5f6f7f8f9fafbfcfd");

        let mut buf = vec![0u8; 48];
        apply_aes_cm(&session_key, &session_salt, 0, 0, &mut buf);
        assert_eq!(
            &buf[0..16],
            &decode_hex_fixed::<16>("e03ead0935c95e80e166b16dd92b4eb4")
        );
        assert_eq!(
            &buf[16..32],
            &decode_hex_fixed::<16>("d23513162b02d0f72a43a2fe4a5f97ab")
        );
        assert_eq!(
            &buf[32..48],
            &decode_hex_fixed::<16>("41e95b3bb0a2e8dd477901e4fca894c0")
        );
    }

    #[test]
    fn roundtrip_all_srtp_modes_and_srtcp() {
        let plain_rtp = sample_rtp(100, 0x1122_3344, b"opus-frame-payload-data");
        let plain_rtcp = sample_rtcp(0x1122_3344, &[0xaa; 24]);

        for mode in [
            SrtpMode::Disabled,
            SrtpMode::AesCm128HmacSha1_80,
            SrtpMode::AesCm128HmacSha1_32,
            SrtpMode::AesCm128NullAuth,
        ] {
            let mut ctx = SrtpContext::new(test_config(mode, true, false, false));
            let srtp = ctx.protect_rtp(&plain_rtp).unwrap();
            assert_eq!(srtp.len(), plain_rtp.len() + mode.rtp_tag_len());
            if mode.is_enabled() {
                assert_ne!(&srtp[12..plain_rtp.len()], &plain_rtp[12..]);
            }
            let dec_rtp = ctx.unprotect_rtp(&srtp).unwrap();
            assert_eq!(dec_rtp, plain_rtp);

            let srtcp = ctx.protect_rtcp(&plain_rtcp).unwrap();
            if mode.is_enabled() {
                assert_eq!(srtcp.len(), plain_rtcp.len() + 4 + mode.rtcp_tag_len());
            } else {
                assert_eq!(srtcp, plain_rtcp);
            }
            let dec_rtcp = ctx.unprotect_rtcp(&srtcp).unwrap();
            assert_eq!(dec_rtcp, plain_rtcp);
        }

        // Unprotected RTCP when protect_rtcp = false returns clone unchanged.
        let mut rtcp_off = SrtpContext::new(test_config(
            SrtpMode::AesCm128HmacSha1_80,
            false,
            false,
            false,
        ));
        assert_eq!(rtcp_off.protect_rtcp(&plain_rtcp).unwrap(), plain_rtcp);
        assert_eq!(rtcp_off.unprotect_rtcp(&plain_rtcp).unwrap(), plain_rtcp);
    }

    #[test]
    fn no_seq_and_no_ssrc_sfu_rewrite_survival() {
        let cfg = test_config(SrtpMode::AesCm128HmacSha1_80, true, true, true);
        assert_eq!(cfg.mode, SrtpMode::AesCm128NullAuth);

        let mut tx = SrtpContext::new(cfg.clone());
        let mut rx = SrtpContext::new(cfg);

        let plain = sample_rtp(42, 0x1234_5678, b"sfu-encrypted-audio-bytes");
        let mut srtp = tx.protect_rtp(&plain).unwrap();
        assert_eq!(srtp.len(), plain.len());
        assert_eq!(&srtp[2..4], &42u16.to_be_bytes());
        assert_eq!(&srtp[8..12], &0x1234_5678u32.to_be_bytes());

        // Simulate SFU rewriting sequence number and SSRC in transit.
        srtp[2..4].copy_from_slice(&9999u16.to_be_bytes());
        srtp[8..12].copy_from_slice(&0xdead_beefu32.to_be_bytes());

        let dec = rx.unprotect_rtp(&srtp).unwrap();
        assert_eq!(&dec[2..4], &9999u16.to_be_bytes());
        assert_eq!(&dec[8..12], &0xdead_beefu32.to_be_bytes());
        assert_eq!(&dec[12..], &plain[12..]);
    }

    #[test]
    fn sequence_rollover_increments_roc() {
        let cfg = test_config(SrtpMode::AesCm128HmacSha1_80, true, false, false);
        let mut tx = SrtpContext::new(cfg.clone());
        let mut rx = SrtpContext::new(cfg);
        let ssrc = 0x5566_7788;

        for (idx, seq) in [65534u16, 65535, 0, 1].into_iter().enumerate() {
            let payload = format!("pkt-{idx}");
            let plain = sample_rtp(seq, ssrc, payload.as_bytes());
            let srtp = tx.protect_rtp(&plain).unwrap();
            let dec = rx.unprotect_rtp(&srtp).unwrap();
            assert_eq!(dec, plain);
        }
        assert_eq!(tx.tx_roc[&ssrc].roc, 1);
        assert_eq!(rx.rx_roc[&ssrc].roc, 1);
    }

    #[test]
    fn tamper_rejection_for_mode_1_and_2() {
        let plain_rtp = sample_rtp(7, 0x0a0b_0c0d, b"sensitive-media");
        let plain_rtcp = sample_rtcp(0x0a0b_0c0d, &[0x33; 24]);

        for mode in [SrtpMode::AesCm128HmacSha1_80, SrtpMode::AesCm128HmacSha1_32] {
            let mut ctx = SrtpContext::new(test_config(mode, true, false, false));

            let mut srtp_ct = ctx.protect_rtp(&plain_rtp).unwrap();
            srtp_ct[12] ^= 0x01;
            assert!(ctx.unprotect_rtp(&srtp_ct).is_err());

            let mut srtp_tag = ctx.protect_rtp(&plain_rtp).unwrap();
            let last = srtp_tag.len() - 1;
            srtp_tag[last] ^= 0x80;
            assert!(ctx.unprotect_rtp(&srtp_tag).is_err());

            let mut srtcp_ct = ctx.protect_rtcp(&plain_rtcp).unwrap();
            srtcp_ct[8] ^= 0x01;
            assert!(ctx.unprotect_rtcp(&srtcp_ct).is_err());

            let mut srtcp_tag = ctx.protect_rtcp(&plain_rtcp).unwrap();
            let last_rtcp = srtcp_tag.len() - 1;
            srtcp_tag[last_rtcp] ^= 0x40;
            assert!(ctx.unprotect_rtcp(&srtcp_tag).is_err());
        }
    }

    #[test]
    fn session_id_fallback_and_header_extension() {
        let session_id = "0123456789abcdef0123456789abcd_extra_suffix";
        let cfg = SrtpConfig::from_zalo_key(
            SrtpMode::AesCm128HmacSha1_80,
            true,
            false,
            false,
            "",
            session_id,
        )
        .unwrap();
        assert_eq!(&cfg.master_key, &session_id.as_bytes()[..16]);
        assert_eq!(&cfg.master_salt, &session_id.as_bytes()[16..30]);

        assert!(
            SrtpConfig::from_zalo_key(
                SrtpMode::AesCm128HmacSha1_80,
                true,
                false,
                false,
                "too_short",
                session_id,
            )
            .is_err()
        );
        assert!(
            SrtpConfig::from_zalo_key(
                SrtpMode::AesCm128HmacSha1_80,
                true,
                false,
                false,
                "",
                "short_session",
            )
            .is_err()
        );

        let mut ext_rtp = vec![
            0x90, 0x60, 0x00, 0x05, 0x00, 0x00, 0x00, 0x10, 0x11, 0x22, 0x33, 0x44,
            0xbe, 0xde, 0x00, 0x01, 0x10, 0xff, 0x00, 0x00,
        ];
        ext_rtp.extend_from_slice(b"ext-payload");
        let mut ctx = SrtpContext::new(cfg);
        let srtp = ctx.protect_rtp(&ext_rtp).unwrap();
        assert_eq!(&srtp[..20], &ext_rtp[..20]);
        assert_eq!(ctx.unprotect_rtp(&srtp).unwrap(), ext_rtp);

        assert_eq!(SrtpMode::from_i32(1), SrtpMode::AesCm128HmacSha1_80);
        assert_eq!(SrtpMode::from_i32(2), SrtpMode::AesCm128HmacSha1_32);
        assert_eq!(SrtpMode::from_i32(3), SrtpMode::AesCm128NullAuth);
        assert_eq!(SrtpMode::from_i32(99), SrtpMode::Disabled);
    }

    #[test]
    fn srtp_and_srtcp_anti_replay_and_rtcp_no_ssrc() {
        let cfg = test_config(SrtpMode::AesCm128HmacSha1_80, true, false, false);
        let mut tx = SrtpContext::new(cfg.clone());
        let mut rx = SrtpContext::new(cfg);
        let ssrc = 0x2233_4455;

        let mut pkts = Vec::new();
        for seq in 10u16..80u16 {
            pkts.push(tx.protect_rtp(&sample_rtp(seq, ssrc, &[seq as u8; 8])).unwrap());
        }
        // Tampered packet for seq=79 must fail auth without poisoning seq=79 in replay window.
        let mut bad = pkts[69].clone();
        let last = bad.len() - 1;
        bad[last] ^= 0xff;
        assert!(rx.unprotect_rtp(&bad).is_err());

        // Accept valid seq=79, then reject duplicate seq=79.
        assert!(rx.unprotect_rtp(&pkts[69]).is_ok());
        assert!(rx.unprotect_rtp(&pkts[69]).is_err());
        // Out-of-order seq=60 is inside 64-packet window -> accepted once.
        assert!(rx.unprotect_rtp(&pkts[50]).is_ok());
        assert!(rx.unprotect_rtp(&pkts[50]).is_err());
        // Too-old seq=10 (delta 69 >= 64) -> rejected.
        assert!(rx.unprotect_rtp(&pkts[0]).is_err());

        // SRTCP anti-replay window.
        let mut rtcp_pkts = Vec::new();
        for i in 0u8..70 {
            rtcp_pkts.push(tx.protect_rtcp(&sample_rtcp(ssrc, &[i; 16])).unwrap());
        }
        let mut bad_rtcp = rtcp_pkts[69].clone();
        let rlast = bad_rtcp.len() - 1;
        bad_rtcp[rlast] ^= 0x0f;
        assert!(rx.unprotect_rtcp(&bad_rtcp).is_err());
        assert!(rx.unprotect_rtcp(&rtcp_pkts[69]).is_ok());
        assert!(rx.unprotect_rtcp(&rtcp_pkts[69]).is_err());
        assert!(rx.unprotect_rtcp(&rtcp_pkts[50]).is_ok());
        assert!(rx.unprotect_rtcp(&rtcp_pkts[0]).is_err());

        // RTCP with no_ssrc=true tolerates SFU rewriting bytes [4..8].
        let ns_cfg = test_config(SrtpMode::AesCm128HmacSha1_80, true, false, true);
        let mut ns_tx = SrtpContext::new(ns_cfg.clone());
        let mut ns_rx = SrtpContext::new(ns_cfg);
        let orig_rtcp = sample_rtcp(0x1122_3344, &[0x42; 20]);
        let mut srtcp = ns_tx.protect_rtcp(&orig_rtcp).unwrap();
        srtcp[4..8].copy_from_slice(&0xdead_beefu32.to_be_bytes());
        let dec = ns_rx.unprotect_rtcp(&srtcp).unwrap();
        assert_eq!(&dec[4..8], &0xdead_beefu32.to_be_bytes());
        assert_eq!(&dec[8..], &orig_rtcp[8..]);
    }
}
