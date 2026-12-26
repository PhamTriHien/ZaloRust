use std::io::Read;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use chacha20poly1305::{
    ChaCha20Poly1305, KeyInit,
    aead::{Aead, Payload},
};
use curve25519_dalek::montgomery::MontgomeryPoint;
use hmac::{Hmac, Mac};
use rand::Rng as _;
use ruzstd::StreamingDecoder;
use ruzstd::frame::ReadFrameHeaderError;
use ruzstd::frame_decoder::FrameDecoderError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{Result, ZaloError};
use crate::signal::{EcKeyPair, clamp_private_key, public_key_from_private, xeddsa_verify};

type HmacSha256 = Hmac<Sha256>;

const SIGNAL_KEY_TYPE: u8 = 0x05;
const SYNC2_SIG_PREFIX: [u8; 2] = [0x06, 0x03];
const SYNC2_TRUSTED_WRAP_AAD: &[u8] = b"\x01ZaloTrustedSync";
const SYNC2_SESSION_KEY_INFO: &[u8] = b"ZaloSyncKey";
const SYNC2_MSG_KEY_INFO: &[u8] = b"ZaloSyncMsgSecure";

/// Target device identifier for mobile (`toDevice = 0`).
pub const SYNC2_DEVICE_MOBILE: u8 = 0;
/// Sync v2 full synchronization mode (`syncType = 0`).
pub const SYNC2_SYNC_FULL: u8 = 0;
/// Sync v2 on-demand synchronization mode (`syncType = 1`).
pub const SYNC2_SYNC_ON_DEMAND: u8 = 1;
/// Sync v2 batch type for encrypted message/conversation chunks (`batchType = 1`).
pub const SYNC2_BATCH_MESSAGE: u8 = 1;
/// Sync v2 batch type for encrypted metadata header chunks (`batchType = 2`).
pub const SYNC2_BATCH_METADATA_EMBEDDED: u8 = 2;
/// Sync v2 delete-session reason: cancelled by user (`reason = 0`).
pub const SYNC2_DELETE_REASON_USER_CANCEL: u8 = 0;
/// Sync v2 delete-session reason: sync completed successfully (`reason = 1`).
pub const SYNC2_DELETE_REASON_SYNC_SUCCESS: u8 = 1;
/// Sync v2 delete-session reason: terminated due to error (`reason = 2`).
pub const SYNC2_DELETE_REASON_ERROR: u8 = 2;
/// Sync v2 delete-session reason: timed out (`reason = 3`; Android `zmq.java` maps `3` to `TIMEOUT`).
pub const SYNC2_DELETE_REASON_TIMEOUT: u8 = 3;
/// Sync v2 delete-session reason: superseded/outdated (`reason = 3`; alias of [`SYNC2_DELETE_REASON_TIMEOUT`]).
pub const SYNC2_DELETE_REASON_OUTDATED: u8 = SYNC2_DELETE_REASON_TIMEOUT;
/// Maximum allowed decompressed Zstd chunk size (64 MiB).
pub const SYNC2_MAX_DECOMPRESSED_BYTES: usize = 64 * 1024 * 1024;

/// Mobile transfer session status reported by `transfer_sync2` events.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sync2TransferStatus {
    Active = 1,
    Idle = 2,
    WaitingConfirm = 3,
    Confirmed = 4,
    BypassConfirmed = 5,
    UserReject = 6,
    UserCancel = 7,
    MasterDeviceBusy = 8,
    MasterDeviceLowStorage = 9,
    MasterDeviceLogout = 10,
}

impl Sync2TransferStatus {
    /// Converts a numeric status code into [`Sync2TransferStatus`].
    pub fn from_code(code: i64) -> Option<Self> {
        match code {
            1 => Some(Self::Active),
            2 => Some(Self::Idle),
            3 => Some(Self::WaitingConfirm),
            4 => Some(Self::Confirmed),
            5 => Some(Self::BypassConfirmed),
            6 => Some(Self::UserReject),
            7 => Some(Self::UserCancel),
            8 => Some(Self::MasterDeviceBusy),
            9 => Some(Self::MasterDeviceLowStorage),
            10 => Some(Self::MasterDeviceLogout),
            _ => None,
        }
    }
}

/// Active Sync v2 session keys recovered from a metadata chunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sync2Session {
    pub session_id: [u8; 32],
    pub session_key: [u8; 32],
    pub session_aad: u64,
}

/// Output of decrypting and verifying a Sync v2 metadata chunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecryptedSync2Metadata {
    pub session: Sync2Session,
    pub sender_identity: [u8; 33],
    pub plaintext: Vec<u8>,
}

/// Decoded `proto.Sync2.Conversation.SyncChunk`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sync2ConversationChunk {
    pub platform: i32,
    pub conversations: Vec<Sync2Conversation>,
}

/// Decoded `proto.Sync2.Conversation.Conversation`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sync2Conversation {
    pub conv_id: String,
    pub conv_type: i32,
    pub responded_by_me: bool,
    pub last_ts: u64,
    pub last_global_id: u64,
    pub last_client_id: u64,
}

/// Decoded `proto.Sync2.Message.SyncChunk`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sync2MessageChunk {
    pub platform: i32,
    pub partitions: Vec<Sync2Partition>,
}

/// Decoded `proto.Sync2.Message.Partition`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sync2Partition {
    pub id: String,
    pub messages: Vec<Sync2Message>,
}

/// Decoded `proto.Sync2.Message.Message`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sync2Message {
    pub sender_id: String,
    pub client_id: u64,
    pub msg_status: i32,
    pub msg_type: i32,
    pub timestamp: u64,
    pub global_id: i64,
    pub content: String,
    pub meta: Option<Sync2MetaData>,
}

/// Decoded `proto.Sync2.Message.MetaData`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sync2MetaData {
    pub attachs: Vec<Sync2Attach>,
    pub mentions: Vec<Sync2Mention>,
    pub reference: Option<Sync2Reference>,
    pub quote: Option<Sync2Quote>,
    pub property: Option<Sync2Property>,
    pub ttl: Option<u64>,
}

/// Decoded `proto.Sync2.Message.Attach`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sync2Attach {
    pub attach_type: Option<String>,
    pub ext_info: Option<String>,
    pub action: Option<String>,
    pub params: Option<String>,
    pub title: Option<String>,
    pub href: Option<String>,
    pub thumb: Option<String>,
    pub description: Option<String>,
    pub cat_id: Option<i32>,
    pub id: Option<i32>,
    pub child_number: Option<i32>,
    pub remains: Option<String>,
    pub zinstant_data: Option<String>,
    pub zinstant_msg: Option<String>,
}

/// Decoded `proto.Sync2.Message.Mention`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sync2Mention {
    pub uid: String,
    pub pos: i32,
    pub len: i32,
    pub mention_type: i32,
}

/// Decoded `proto.Sync2.Message.Reference`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sync2Reference {
    pub ref_type: i32,
    pub data: String,
}

/// Decoded `proto.Sync2.Message.Quote`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sync2Quote {
    pub attach: String,
    pub owner_id: String,
    pub ts: i64,
    pub from_d: String,
    pub cli_msg_id: u64,
    pub global_msg_id: u64,
    pub msg: String,
    pub cli_msg_type: i32,
    pub ttl: Option<u64>,
    pub partial_quote: Option<String>,
}

/// Decoded `proto.Sync2.Message.Properties`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sync2Property {
    pub size: Option<i32>,
    pub color: Option<i32>,
    pub prop_type: Option<i32>,
    pub sub_type: Option<i32>,
    pub ext: Option<String>,
}

/// Scope query entry in a Sync v2 `requestSync` payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sync2Query {
    pub partition: String,
    pub from: u64,
    pub to: u64,
    pub limit: u64,
}

/// Derives `(u1, u2)` from `session_aad` using PCG32 key expansion and RFC 8439 ChaCha20 block 0.
pub fn chacha20_seed_u64(session_aad: u64) -> (u64, u64) {
    let mut state = session_aad;
    let mut key = [0u8; 32];
    for chunk in key.as_chunks_mut::<4>().0 {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(11_634_580_027_462_260_723);
        let xorshifted = (((state >> 18) ^ state) >> 27) as u32;
        let rot = (state >> 59) as u32;
        chunk.copy_from_slice(&xorshifted.rotate_right(rot).to_le_bytes());
    }

    let mut init = [0u32; 16];
    init[0] = 0x6170_7865;
    init[1] = 0x3320_646e;
    init[2] = 0x7962_2d32;
    init[3] = 0x6b20_6574;
    for (idx, chunk) in key.as_chunks::<4>().0.iter().enumerate() {
        init[4 + idx] = u32::from_le_bytes(*chunk);
    }

    let mut working = init;
    for _ in 0..10 {
        quarter_round(&mut working, 0, 4, 8, 12);
        quarter_round(&mut working, 1, 5, 9, 13);
        quarter_round(&mut working, 2, 6, 10, 14);
        quarter_round(&mut working, 3, 7, 11, 15);
        quarter_round(&mut working, 0, 5, 10, 15);
        quarter_round(&mut working, 1, 6, 11, 12);
        quarter_round(&mut working, 2, 7, 8, 13);
        quarter_round(&mut working, 3, 4, 9, 14);
    }

    let mut block = [0u8; 64];
    for (idx, word) in working.iter().enumerate() {
        let sum = word.wrapping_add(init[idx]).to_le_bytes();
        block[idx * 4..idx * 4 + 4].copy_from_slice(&sum);
    }

    let u1 = u64::from_le_bytes([
        block[0], block[1], block[2], block[3], block[4], block[5], block[6], block[7],
    ]);
    let u2 = u64::from_le_bytes([
        block[8], block[9], block[10], block[11], block[12], block[13], block[14], block[15],
    ]);
    (u1, u2)
}

#[inline]
fn quarter_round(x: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
    x[a] = x[a].wrapping_add(x[b]);
    x[d] ^= x[a];
    x[d] = x[d].rotate_left(16);
    x[c] = x[c].wrapping_add(x[d]);
    x[b] ^= x[c];
    x[b] = x[b].rotate_left(12);
    x[a] = x[a].wrapping_add(x[b]);
    x[d] ^= x[a];
    x[d] = x[d].rotate_left(8);
    x[c] = x[c].wrapping_add(x[d]);
    x[b] ^= x[c];
    x[b] = x[b].rotate_left(7);
}

/// Computes single-block HKDF-SHA256 (`Extract(salt, ikm)` followed by `Expand(prk, info || 0x01)`).
pub fn hkdf_sha256_32(ikm: &[u8], salt: &[u8], info: &[u8]) -> [u8; 32] {
    let mut extract = <HmacSha256 as Mac>::new_from_slice(salt)
        .expect("HMAC-SHA256 accepts any salt length");
    extract.update(ikm);
    let prk: [u8; 32] = extract.finalize().into_bytes().into();

    let mut expand = <HmacSha256 as Mac>::new_from_slice(&prk)
        .expect("HMAC-SHA256 accepts 32-byte PRK");
    expand.update(info);
    expand.update(&[0x01]);
    expand.finalize().into_bytes().into()
}

/// Computes an X25519 shared secret between `priv_key` and a 32-byte Curve25519 `pub_key32`.
pub fn x25519_shared_secret(priv_key: &[u8; 32], pub_key32: &[u8; 32]) -> [u8; 32] {
    MontgomeryPoint(*pub_key32).mul_clamped(*priv_key).to_bytes()
}

/// Splits a downloaded Sync v2 batch buffer into its 4-byte little-endian length-prefixed frames.
/// Falls back to treating `bytes` as a single raw frame if it is not cleanly framed end-to-end.
pub fn split_sync2_batch_frames(bytes: &[u8]) -> Vec<&[u8]> {
    if bytes.is_empty() {
        return Vec::new();
    }

    let mut frames = Vec::new();
    let mut pos = 0usize;
    while pos < bytes.len() {
        if bytes.len() - pos < 4 {
            return vec![bytes];
        }
        let len = u32::from_le_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
            as usize;
        pos += 4;
        if len == 0 || bytes.len() - pos < len {
            return vec![bytes];
        }
        frames.push(&bytes[pos..pos + len]);
        pos += len;
    }
    if frames.is_empty() {
        vec![bytes]
    } else {
        frames
    }
}

/// Decrypts and authenticates a Sync v2 `MetadataCipherProto` chunk, returning the derived
/// [`Sync2Session`], sender identity key, and compressed metadata payload.
pub fn decrypt_metadata_chunk(
    ciphertext: &[u8],
    bob_ik: &EcKeyPair,
    bob_ek: &EcKeyPair,
) -> Result<DecryptedSync2Metadata> {
    if bob_ik.pub_key[0] != SIGNAL_KEY_TYPE || bob_ek.pub_key[0] != SIGNAL_KEY_TYPE {
        return Err(ZaloError::Crypto(
            "Receiver Sync2 identity/ephemeral public key missing 0x05 Signal prefix".into(),
        ));
    }

    let proto = parse_metadata_cipher_proto(ciphertext)?;
    if proto.version != 1 {
        return Err(ZaloError::Crypto(format!(
            "Unsupported Sync2 metadata cipher version: {} (expected 1)",
            proto.version
        )));
    }

    let session_id: [u8; 32] = proto.session_id.try_into().map_err(|v: Vec<u8>| {
        ZaloError::Crypto(format!(
            "Invalid Sync2 metadata session_id length: {} (expected 32)",
            v.len()
        ))
    })?;
    if proto.ssk.len() < 77 {
        return Err(ZaloError::Crypto(format!(
            "Sync2 metadata ssk too short: {} bytes (expected >= 77)",
            proto.ssk.len()
        )));
    }
    let sig: [u8; 64] = proto.signature.try_into().map_err(|v: Vec<u8>| {
        ZaloError::Crypto(format!(
            "Invalid Sync2 metadata signature length: {} (expected 64)",
            v.len()
        ))
    })?;
    let sender_identity: [u8; 33] = proto.identity_key.try_into().map_err(|v: Vec<u8>| {
        ZaloError::Crypto(format!(
            "Invalid Sync2 sender identity_key length: {} (expected 33)",
            v.len()
        ))
    })?;
    if sender_identity[0] != SIGNAL_KEY_TYPE {
        return Err(ZaloError::Crypto(format!(
            "Invalid Sync2 sender identity_key type byte: 0x{:02x}",
            sender_identity[0]
        )));
    }
    if proto.encrypted_data.len() < 28 {
        return Err(ZaloError::Crypto(format!(
            "Sync2 metadata encrypted_data too short: {} bytes (expected >= 28)",
            proto.encrypted_data.len()
        )));
    }

    let sender_ik32: &[u8; 32] = sender_identity[1..33]
        .try_into()
        .map_err(|_| ZaloError::Crypto("Invalid sender_ik32 slice".into()))?;
    let bob_ik32: &[u8; 32] = bob_ik.pub_key[1..33]
        .try_into()
        .map_err(|_| ZaloError::Crypto("Invalid bob_ik32 slice".into()))?;
    let bob_ek32: &[u8; 32] = bob_ek.pub_key[1..33]
        .try_into()
        .map_err(|_| ZaloError::Crypto("Invalid bob_ek32 slice".into()))?;

    let mut sid_hasher = Sha256::new();
    sid_hasher.update(sender_ik32);
    sid_hasher.update(bob_ik32);
    sid_hasher.update(bob_ek32);
    let expected_sid: [u8; 32] = sid_hasher.finalize().into();
    if session_id != expected_sid {
        return Err(ZaloError::Crypto(
            "Sync2 metadata session_id verification failed".into(),
        ));
    }

    let aad_le = proto.session_aad.to_le_bytes();
    let mut sig_msg = Vec::with_capacity(2 + 8 + proto.ssk.len());
    sig_msg.extend_from_slice(&SYNC2_SIG_PREFIX);
    sig_msg.extend_from_slice(&aad_le);
    sig_msg.extend_from_slice(&proto.ssk);
    if !xeddsa_verify(&sender_identity, &sig_msg, &sig) {
        return Err(ZaloError::Crypto(
            "Sync2 metadata XEdDSA signature verification failed".into(),
        ));
    }

    let (u1, u2) = chacha20_seed_u64(proto.session_aad);

    let ssk_salt = &proto.ssk[0..32];
    let enc_ssk = &proto.ssk[32..];
    if enc_ssk.len() <= 44 || enc_ssk[0] != 1 {
        return Err(ZaloError::Crypto(format!(
            "Invalid Sync2 wrapped ssk header (len={}, version={})",
            enc_ssk.len(),
            enc_ssk.first().copied().unwrap_or(0)
        )));
    }
    let epk32: &[u8; 32] = enc_ssk[1..33]
        .try_into()
        .map_err(|_| ZaloError::Crypto("Invalid epk32 slice".into()))?;
    let ssk_nonce: [u8; 12] = enc_ssk[33..45]
        .try_into()
        .map_err(|_| ZaloError::Crypto("Invalid ssk nonce slice".into()))?;
    let ssk_ct = &enc_ssk[45..];

    let dh1 = x25519_shared_secret(&bob_ek.priv_key, sender_ik32);
    let dh2 = x25519_shared_secret(&bob_ik.priv_key, sender_ik32);
    let dh3 = x25519_shared_secret(&bob_ek.priv_key, epk32);

    let mut ikm_hasher = Sha256::new();
    ikm_hasher.update(dh1);
    ikm_hasher.update(dh2);
    ikm_hasher.update(dh3);
    let ikm: [u8; 32] = ikm_hasher.finalize().into();

    let mut wrap_info = Vec::with_capacity(1 + 32 * 4 + 8);
    wrap_info.push(0x01);
    wrap_info.extend_from_slice(sender_ik32);
    wrap_info.extend_from_slice(bob_ik32);
    wrap_info.extend_from_slice(bob_ek32);
    wrap_info.extend_from_slice(epk32);
    wrap_info.extend_from_slice(&u1.to_le_bytes());

    let wrap_key = hkdf_sha256_32(&ikm, &[0u8; 32], &wrap_info);
    let raw_ssk = ChaCha20Poly1305::new((&wrap_key).into())
        .decrypt(
            (&ssk_nonce).into(),
            Payload {
                msg: ssk_ct,
                aad: SYNC2_TRUSTED_WRAP_AAD,
            },
        )
        .map_err(|_| ZaloError::Crypto("Sync2 ssk unwrap authentication failed".into()))?;

    let session_key = hkdf_sha256_32(&raw_ssk, ssk_salt, SYNC2_SESSION_KEY_INFO);

    let mut meta_aad = Vec::with_capacity(32 + 8 + 1);
    meta_aad.extend_from_slice(&session_id);
    meta_aad.extend_from_slice(&u2.to_le_bytes());
    meta_aad.push(0x01);

    let meta_nonce: [u8; 12] = proto.encrypted_data[0..12]
        .try_into()
        .map_err(|_| ZaloError::Crypto("Invalid metadata nonce slice".into()))?;
    let meta_ct = &proto.encrypted_data[12..];
    let plaintext = ChaCha20Poly1305::new((&session_key).into())
        .decrypt(
            (&meta_nonce).into(),
            Payload {
                msg: meta_ct,
                aad: &meta_aad,
            },
        )
        .map_err(|_| ZaloError::Crypto("Sync2 metadata payload authentication failed".into()))?;

    Ok(DecryptedSync2Metadata {
        session: Sync2Session {
            session_id,
            session_key,
            session_aad: proto.session_aad,
        },
        sender_identity,
        plaintext,
    })
}

/// Decrypts a Sync v2 data chunk using the established [`Sync2Session`].
pub fn decrypt_message_chunk(ciphertext: &[u8], session: &Sync2Session) -> Result<Vec<u8>> {
    if ciphertext.len() < 60 {
        return Err(ZaloError::Crypto(format!(
            "Sync2 message chunk too short: {} bytes (expected >= 60)",
            ciphertext.len()
        )));
    }
    let salt = &ciphertext[0..32];
    let nonce: [u8; 12] = ciphertext[32..44]
        .try_into()
        .map_err(|_| ZaloError::Crypto("Invalid Sync2 message nonce slice".into()))?;
    let body = &ciphertext[44..];

    let msg_key = hkdf_sha256_32(&session.session_key, salt, SYNC2_MSG_KEY_INFO);

    let mut aad = Vec::with_capacity(32 + 8 + 1 + 32);
    aad.extend_from_slice(&session.session_id);
    aad.extend_from_slice(&session.session_aad.to_le_bytes());
    aad.push(0x01);
    aad.extend_from_slice(salt);

    ChaCha20Poly1305::new((&msg_key).into())
        .decrypt(
            (&nonce).into(),
            Payload {
                msg: body,
                aad: &aad,
            },
        )
        .map_err(|_| ZaloError::Crypto("Sync2 message chunk authentication failed".into()))
}

/// Decompresses a Zstandard stream in pure Rust while enforcing a `max_bytes` output limit.
pub fn decompress_zstd(input: &[u8], max_bytes: usize) -> Result<Vec<u8>> {
    if input.is_empty() {
        return Err(ZaloError::Compression("Empty Zstd payload".into()));
    }

    let mut cursor = input;
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];

    while !cursor.is_empty() {
        let mut decoder = match StreamingDecoder::new(cursor) {
            Ok(dec) => dec,
            Err(FrameDecoderError::ReadFrameHeaderError(ReadFrameHeaderError::SkipFrame {
                length,
                ..
            })) => {
                let skip = usize::try_from(length).map_err(|_| {
                    ZaloError::Compression("Zstd skippable frame length overflow".into())
                })?;
                let total_skip = 8usize.checked_add(skip).ok_or_else(|| {
                    ZaloError::Compression("Zstd skippable frame offset overflow".into())
                })?;
                cursor = cursor.get(total_skip..).ok_or_else(|| {
                    ZaloError::Compression("Truncated Zstd skippable frame".into())
                })?;
                continue;
            }
            Err(err) => {
                return Err(ZaloError::Compression(format!(
                    "Zstd frame initialization failed: {err}"
                )));
            }
        };

        let declared_size = decoder.decoder.content_size();
        let remaining_budget = max_bytes.saturating_sub(out.len()) as u64;
        if declared_size > remaining_budget {
            return Err(ZaloError::Compression(format!(
                "Zstd frame declared size ({declared_size} B) exceeds limit ({remaining_budget} B)"
            )));
        }

        loop {
            let n = decoder
                .read(&mut buf)
                .map_err(|e| ZaloError::Compression(format!("Zstd decompression failed: {e}")))?;
            if n == 0 {
                break;
            }
            let next_len = out.len().checked_add(n).ok_or_else(|| {
                ZaloError::Compression("Zstd decompressed size overflow".into())
            })?;
            if next_len > max_bytes {
                return Err(ZaloError::Compression(format!(
                    "Zstd decompressed size exceeds limit ({next_len} > {max_bytes} bytes)"
                )));
            }
            out.extend_from_slice(&buf[..n]);
        }

        cursor = decoder.into_inner();
    }

    Ok(out)
}

/// Decodes a `proto.Sync2.Conversation.SyncChunk` protobuf message.
pub fn decode_conversation_chunk(bytes: &[u8]) -> Result<Sync2ConversationChunk> {
    let mut chunk = Sync2ConversationChunk::default();
    let mut pos = 0;
    while pos < bytes.len() {
        let (field_num, wire_type) = read_tag(bytes, &mut pos)?;
        match (field_num, wire_type) {
            (1, 0) => chunk.platform = read_i32_varint(bytes, &mut pos)?,
            (2, 2) => {
                let raw = read_len_delimited(bytes, &mut pos)?;
                chunk.conversations.push(decode_conversation(raw)?);
            }
            (1 | 2, wt) => return Err(unexpected_wire_type("Conversation.SyncChunk", field_num, wt)),
            (_, wt) => skip_proto_field(bytes, &mut pos, wt)?,
        }
    }
    Ok(chunk)
}

fn decode_conversation(bytes: &[u8]) -> Result<Sync2Conversation> {
    let mut conv = Sync2Conversation::default();
    let mut pos = 0;
    while pos < bytes.len() {
        let (field_num, wire_type) = read_tag(bytes, &mut pos)?;
        match (field_num, wire_type) {
            (1, 2) => conv.conv_id = read_string(bytes, &mut pos)?,
            (2, 0) => conv.conv_type = read_i32_varint(bytes, &mut pos)?,
            (3, 0) => conv.responded_by_me = read_bool(bytes, &mut pos)?,
            (4, 0 | 2) => conv.last_ts = read_u64_or_string_u64(bytes, &mut pos, wire_type)?,
            (5, 0 | 2) => {
                conv.last_global_id = read_u64_or_string_u64(bytes, &mut pos, wire_type)?;
            }
            (6, 0 | 2) => {
                conv.last_client_id = read_u64_or_string_u64(bytes, &mut pos, wire_type)?;
            }
            (1..=6, wt) => return Err(unexpected_wire_type("Conversation", field_num, wt)),
            (_, wt) => skip_proto_field(bytes, &mut pos, wt)?,
        }
    }
    Ok(conv)
}

/// Decodes a `proto.Sync2.Message.SyncChunk` protobuf message.
pub fn decode_message_chunk(bytes: &[u8]) -> Result<Sync2MessageChunk> {
    let mut chunk = Sync2MessageChunk::default();
    let mut pos = 0;
    while pos < bytes.len() {
        let (field_num, wire_type) = read_tag(bytes, &mut pos)?;
        match (field_num, wire_type) {
            (1, 0) => chunk.platform = read_i32_varint(bytes, &mut pos)?,
            (2, 2) => {
                let raw = read_len_delimited(bytes, &mut pos)?;
                chunk.partitions.push(decode_partition(raw)?);
            }
            (1 | 2, wt) => return Err(unexpected_wire_type("Message.SyncChunk", field_num, wt)),
            (_, wt) => skip_proto_field(bytes, &mut pos, wt)?,
        }
    }
    Ok(chunk)
}

fn decode_partition(bytes: &[u8]) -> Result<Sync2Partition> {
    let mut part = Sync2Partition::default();
    let mut pos = 0;
    while pos < bytes.len() {
        let (field_num, wire_type) = read_tag(bytes, &mut pos)?;
        match (field_num, wire_type) {
            (1, 2) => part.id = read_string(bytes, &mut pos)?,
            (2, 2) => {
                let raw = read_len_delimited(bytes, &mut pos)?;
                part.messages.push(decode_message(raw)?);
            }
            (1 | 2, wt) => return Err(unexpected_wire_type("Message.Partition", field_num, wt)),
            (_, wt) => skip_proto_field(bytes, &mut pos, wt)?,
        }
    }
    Ok(part)
}

fn decode_message(bytes: &[u8]) -> Result<Sync2Message> {
    let mut msg = Sync2Message::default();
    let mut pos = 0;
    while pos < bytes.len() {
        let (field_num, wire_type) = read_tag(bytes, &mut pos)?;
        match (field_num, wire_type) {
            (1, 2) => msg.sender_id = read_string(bytes, &mut pos)?,
            (2, 0 | 2) => msg.client_id = read_u64_or_string_u64(bytes, &mut pos, wire_type)?,
            (3, 0) => msg.msg_status = read_i32_varint(bytes, &mut pos)?,
            (4, 0) => msg.msg_type = read_i32_varint(bytes, &mut pos)?,
            (5, 0 | 2) => msg.timestamp = read_u64_or_string_u64(bytes, &mut pos, wire_type)?,
            (6, 0 | 2) => msg.global_id = read_i64_or_string_i64(bytes, &mut pos, wire_type)?,
            (7, 2) => msg.content = read_string(bytes, &mut pos)?,
            (8, 2) => {
                let raw = read_len_delimited(bytes, &mut pos)?;
                msg.meta = Some(decode_metadata(raw)?);
            }
            (1..=8, wt) => return Err(unexpected_wire_type("Message.Message", field_num, wt)),
            (_, wt) => skip_proto_field(bytes, &mut pos, wt)?,
        }
    }
    Ok(msg)
}

fn decode_metadata(bytes: &[u8]) -> Result<Sync2MetaData> {
    let mut meta = Sync2MetaData::default();
    let mut pos = 0;
    while pos < bytes.len() {
        let (field_num, wire_type) = read_tag(bytes, &mut pos)?;
        match (field_num, wire_type) {
            (1, 2) => {
                let raw = read_len_delimited(bytes, &mut pos)?;
                meta.attachs.push(decode_attach(raw)?);
            }
            (2, 2) => {
                let raw = read_len_delimited(bytes, &mut pos)?;
                meta.mentions.push(decode_mention(raw)?);
            }
            (3, 2) => {
                let raw = read_len_delimited(bytes, &mut pos)?;
                meta.reference = Some(decode_reference(raw)?);
            }
            (4, 2) => {
                let raw = read_len_delimited(bytes, &mut pos)?;
                meta.quote = Some(decode_quote(raw)?);
            }
            (5, 2) => {
                let raw = read_len_delimited(bytes, &mut pos)?;
                meta.property = Some(decode_property(raw)?);
            }
            (6, 0) => meta.ttl = Some(read_varint(bytes, &mut pos)?),
            (1..=6, wt) => return Err(unexpected_wire_type("Message.MetaData", field_num, wt)),
            (_, wt) => skip_proto_field(bytes, &mut pos, wt)?,
        }
    }
    Ok(meta)
}

fn decode_attach(bytes: &[u8]) -> Result<Sync2Attach> {
    let mut attach = Sync2Attach::default();
    let mut pos = 0;
    while pos < bytes.len() {
        let (field_num, wire_type) = read_tag(bytes, &mut pos)?;
        match (field_num, wire_type) {
            (1, 2) => attach.attach_type = Some(read_string(bytes, &mut pos)?),
            (2, 2) => attach.ext_info = Some(read_string(bytes, &mut pos)?),
            (3, 2) => attach.action = Some(read_string(bytes, &mut pos)?),
            (4, 2) => attach.params = Some(read_string(bytes, &mut pos)?),
            (5, 2) => attach.title = Some(read_string(bytes, &mut pos)?),
            (6, 2) => attach.href = Some(read_string(bytes, &mut pos)?),
            (7, 2) => attach.thumb = Some(read_string(bytes, &mut pos)?),
            (8, 2) => attach.description = Some(read_string(bytes, &mut pos)?),
            (9, 0) => attach.cat_id = Some(read_i32_varint(bytes, &mut pos)?),
            (10, 0) => attach.id = Some(read_i32_varint(bytes, &mut pos)?),
            (11, 0) => attach.child_number = Some(read_i32_varint(bytes, &mut pos)?),
            (12, 2) => attach.remains = Some(read_string(bytes, &mut pos)?),
            (13, 2) => attach.zinstant_data = Some(read_string(bytes, &mut pos)?),
            (14, 2) => attach.zinstant_msg = Some(read_string(bytes, &mut pos)?),
            (1..=14, wt) => return Err(unexpected_wire_type("Message.Attach", field_num, wt)),
            (_, wt) => skip_proto_field(bytes, &mut pos, wt)?,
        }
    }
    Ok(attach)
}

fn decode_mention(bytes: &[u8]) -> Result<Sync2Mention> {
    let mut mention = Sync2Mention::default();
    let mut pos = 0;
    while pos < bytes.len() {
        let (field_num, wire_type) = read_tag(bytes, &mut pos)?;
        match (field_num, wire_type) {
            (1, 2) => mention.uid = read_string(bytes, &mut pos)?,
            (2, 0) => mention.pos = read_i32_varint(bytes, &mut pos)?,
            (3, 0) => mention.len = read_i32_varint(bytes, &mut pos)?,
            (4, 0) => mention.mention_type = read_i32_varint(bytes, &mut pos)?,
            (1..=4, wt) => return Err(unexpected_wire_type("Message.Mention", field_num, wt)),
            (_, wt) => skip_proto_field(bytes, &mut pos, wt)?,
        }
    }
    Ok(mention)
}

fn decode_reference(bytes: &[u8]) -> Result<Sync2Reference> {
    let mut reference = Sync2Reference::default();
    let mut pos = 0;
    while pos < bytes.len() {
        let (field_num, wire_type) = read_tag(bytes, &mut pos)?;
        match (field_num, wire_type) {
            (1, 0) => reference.ref_type = read_i32_varint(bytes, &mut pos)?,
            (2, 2) => reference.data = read_string(bytes, &mut pos)?,
            (1 | 2, wt) => return Err(unexpected_wire_type("Message.Reference", field_num, wt)),
            (_, wt) => skip_proto_field(bytes, &mut pos, wt)?,
        }
    }
    Ok(reference)
}

fn decode_quote(bytes: &[u8]) -> Result<Sync2Quote> {
    let mut quote = Sync2Quote::default();
    let mut pos = 0;
    while pos < bytes.len() {
        let (field_num, wire_type) = read_tag(bytes, &mut pos)?;
        match (field_num, wire_type) {
            (1, 2) => quote.attach = read_string(bytes, &mut pos)?,
            (2, 2) => quote.owner_id = read_string(bytes, &mut pos)?,
            (3, 0 | 2) => quote.ts = read_i64_or_string_i64(bytes, &mut pos, wire_type)?,
            (4, 2) => quote.from_d = read_string(bytes, &mut pos)?,
            (5, 0 | 2) => quote.cli_msg_id = read_u64_or_string_u64(bytes, &mut pos, wire_type)?,
            (6, 0 | 2) => {
                quote.global_msg_id = read_u64_or_string_u64(bytes, &mut pos, wire_type)?;
            }
            (7, 2) => quote.msg = read_string(bytes, &mut pos)?,
            (8, 0) => quote.cli_msg_type = read_i32_varint(bytes, &mut pos)?,
            (9, 0) => quote.ttl = Some(read_varint(bytes, &mut pos)?),
            (10, 2) => quote.partial_quote = Some(read_string(bytes, &mut pos)?),
            (1..=10, wt) => return Err(unexpected_wire_type("Message.Quote", field_num, wt)),
            (_, wt) => skip_proto_field(bytes, &mut pos, wt)?,
        }
    }
    Ok(quote)
}

fn decode_property(bytes: &[u8]) -> Result<Sync2Property> {
    let mut prop = Sync2Property::default();
    let mut pos = 0;
    while pos < bytes.len() {
        let (field_num, wire_type) = read_tag(bytes, &mut pos)?;
        match (field_num, wire_type) {
            (1, 0) => prop.size = Some(read_i32_varint(bytes, &mut pos)?),
            (2, 0) => prop.color = Some(read_i32_varint(bytes, &mut pos)?),
            (3, 0) => prop.prop_type = Some(read_i32_varint(bytes, &mut pos)?),
            (4, 0) => prop.sub_type = Some(read_i32_varint(bytes, &mut pos)?),
            (5, 2) => prop.ext = Some(read_string(bytes, &mut pos)?),
            (1..=5, wt) => return Err(unexpected_wire_type("Message.Properties", field_num, wt)),
            (_, wt) => skip_proto_field(bytes, &mut pos, wt)?,
        }
    }
    Ok(prop)
}

/// Maps a numeric `proto.Sync2.Message.Message.msgType` enum into Zalo's wire message type string.
pub fn sync2_msg_type_to_str(msg_type: i32) -> &'static str {
    match msg_type {
        0 => "webchat",
        2 => "chat.doodle",
        3 | 4 | 31 => "chat.photo",
        6 => "chat.voice",
        10 => "chat.sticker",
        12 => "chat.recommended",
        15 => "chat.list.action",
        18 => "chat.location.new",
        19 => "chat.video.msg",
        21 => "chat.ecard",
        22 => "share.file",
        23 => "chat.gif",
        24 => "chat.webcontent",
        25 => "chat.video.live.msg",
        26 => "chat.poll",
        33 => "chat.delete",
        36 => "chat.undo",
        53 => "chat.webcontent.v2",
        _ => "webchat",
    }
}

/// Encodes the 32-byte private key of a Sync v2 key pair into Base64 for local persistence.
pub fn sync2_keypair_to_priv32_b64(kp: &EcKeyPair) -> String {
    STANDARD.encode(kp.priv_key)
}

/// Restores a Sync v2 [`EcKeyPair`] from a Base64-encoded 32-byte private key.
pub fn sync2_keypair_from_priv32_b64(b64: &str) -> Result<EcKeyPair> {
    let raw = STANDARD
        .decode(b64.trim())
        .map_err(|e| ZaloError::Crypto(format!("invalid sync2 private key base64: {e}")))?;
    let arr: [u8; 32] = raw.try_into().map_err(|v: Vec<u8>| {
        ZaloError::Crypto(format!("invalid sync2 private key length: {}", v.len()))
    })?;
    let priv_key = clamp_private_key(arr);
    let pub_key = public_key_from_private(&priv_key);
    Ok(EcKeyPair { priv_key, pub_key })
}

/// Generates a 32-character alphanumeric Sync v2 session identifier.
pub fn generate_sync2_id() -> String {
    const CHARSET: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let mut rng = rand::thread_rng();
    (0..32)
        .map(|_| {
            let idx = rng.gen_range(0..CHARSET.len());
            char::from(CHARSET[idx])
        })
        .collect()
}

/// Builds the JSON payload for Sync v2 `requestSync` (WS command `590` / HTTP `/api/transfer-sync-v2/request-sync`).
#[allow(clippy::too_many_arguments)]
pub fn build_sync2_request_payload(
    sync_id: &str,
    sync_type: u8,
    ek_pub: &[u8],
    ik_pub: &[u8],
    temp_key: &str,
    device_name: &str,
    db_type: &str,
    priority: u32,
    queries: &[Sync2Query],
    batch_size: u32,
    ussidx: u32,
) -> serde_json::Value {
    serde_json::json!({
        "syncId": sync_id,
        "syncType": sync_type,
        "ek": STANDARD.encode(ek_pub),
        "ik": STANDARD.encode(ik_pub),
        "toDevice": SYNC2_DEVICE_MOBILE,
        "tempKey": temp_key,
        "deviceName": device_name,
        "req": {
            "type": db_type,
            "priority": priority,
            "queries": queries,
            "batchSize": batch_size,
        },
        "ver": 1,
        "ussidx": ussidx,
    })
}

struct MetadataCipherProto {
    session_id: Vec<u8>,
    ssk: Vec<u8>,
    signature: Vec<u8>,
    identity_key: Vec<u8>,
    encrypted_data: Vec<u8>,
    version: u64,
    session_aad: u64,
}

fn parse_metadata_cipher_proto(data: &[u8]) -> Result<MetadataCipherProto> {
    let mut pos = 0;
    let mut session_id: Option<Vec<u8>> = None;
    let mut ssk: Option<Vec<u8>> = None;
    let mut signature: Option<Vec<u8>> = None;
    let mut identity_key: Option<Vec<u8>> = None;
    let mut encrypted_data: Option<Vec<u8>> = None;
    let mut version: u64 = 0;
    let mut session_aad: u64 = 0;

    while pos < data.len() {
        let (field_num, wire_type) = read_tag(data, &mut pos)?;
        match (field_num, wire_type) {
            (1, 2) => session_id = Some(read_len_delimited(data, &mut pos)?.to_vec()),
            (2, 2) => ssk = Some(read_len_delimited(data, &mut pos)?.to_vec()),
            (3, 2) => signature = Some(read_len_delimited(data, &mut pos)?.to_vec()),
            (4, 2) => identity_key = Some(read_len_delimited(data, &mut pos)?.to_vec()),
            (5, 2) => encrypted_data = Some(read_len_delimited(data, &mut pos)?.to_vec()),
            (6, 0) => version = read_varint(data, &mut pos)?,
            (7, 0) => session_aad = read_varint(data, &mut pos)?,
            (1..=7, wt) => return Err(unexpected_wire_type("MetadataCipherProto", field_num, wt)),
            (_, wt) => skip_proto_field(data, &mut pos, wt)?,
        }
    }

    Ok(MetadataCipherProto {
        session_id: session_id
            .ok_or_else(|| ZaloError::Crypto("MetadataCipherProto missing session_id".into()))?,
        ssk: ssk.ok_or_else(|| ZaloError::Crypto("MetadataCipherProto missing ssk".into()))?,
        signature: signature
            .ok_or_else(|| ZaloError::Crypto("MetadataCipherProto missing signature".into()))?,
        identity_key: identity_key
            .ok_or_else(|| ZaloError::Crypto("MetadataCipherProto missing identity_key".into()))?,
        encrypted_data: encrypted_data.ok_or_else(|| {
            ZaloError::Crypto("MetadataCipherProto missing encrypted_data".into())
        })?,
        version,
        session_aad,
    })
}

fn unexpected_wire_type(msg: &str, field_num: u64, wire_type: u64) -> ZaloError {
    ZaloError::Crypto(format!(
        "Unexpected protobuf wire type {wire_type} for {msg} field {field_num}"
    ))
}

fn read_tag(data: &[u8], pos: &mut usize) -> Result<(u64, u64)> {
    let tag = read_varint(data, pos)?;
    let field_num = tag >> 3;
    if field_num == 0 {
        return Err(ZaloError::Crypto(
            "Invalid Sync2 protobuf field number 0".into(),
        ));
    }
    Ok((field_num, tag & 0x07))
}

fn read_varint(data: &[u8], pos: &mut usize) -> Result<u64> {
    let mut val = 0u64;
    let mut shift = 0u32;
    loop {
        if *pos >= data.len() {
            return Err(ZaloError::Crypto("Truncated Sync2 protobuf varint".into()));
        }
        let b = data[*pos];
        *pos += 1;
        if shift >= 64 || (shift == 63 && b > 1) {
            return Err(ZaloError::Crypto("Sync2 protobuf varint overflow".into()));
        }
        val |= u64::from(b & 0x7F) << shift;
        if (b & 0x80) == 0 {
            return Ok(val);
        }
        shift += 7;
    }
}

fn read_len_delimited<'a>(data: &'a [u8], pos: &mut usize) -> Result<&'a [u8]> {
    let len = usize::try_from(read_varint(data, pos)?)
        .map_err(|_| ZaloError::Crypto("Sync2 protobuf length overflow".into()))?;
    let end = pos
        .checked_add(len)
        .ok_or_else(|| ZaloError::Crypto("Sync2 protobuf length overflow".into()))?;
    if end > data.len() {
        return Err(ZaloError::Crypto(
            "Truncated Sync2 protobuf length-delimited field".into(),
        ));
    }
    let slice = &data[*pos..end];
    *pos = end;
    Ok(slice)
}

fn read_string(data: &[u8], pos: &mut usize) -> Result<String> {
    let bytes = read_len_delimited(data, pos)?;
    match std::str::from_utf8(bytes) {
        Ok(s) => Ok(s.to_owned()),
        Err(err) => {
            tracing::debug!(
                valid_up_to = err.valid_up_to(),
                len = bytes.len(),
                "Sync2 protobuf string contains invalid UTF-8; decoding lossily"
            );
            Ok(String::from_utf8_lossy(bytes).into_owned())
        }
    }
}

fn read_i32_varint(data: &[u8], pos: &mut usize) -> Result<i32> {
    Ok(read_varint(data, pos)? as i32)
}

fn read_bool(data: &[u8], pos: &mut usize) -> Result<bool> {
    Ok(read_varint(data, pos)? != 0)
}

fn read_u64_or_string_u64(data: &[u8], pos: &mut usize, wire_type: u64) -> Result<u64> {
    match wire_type {
        0 => read_varint(data, pos),
        2 => {
            let s = read_string(data, pos)?;
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(0)
            } else {
                trimmed.parse::<u64>().map_err(|e| {
                    ZaloError::Crypto(format!("Invalid uint64 string '{trimmed}': {e}"))
                })
            }
        }
        other => Err(ZaloError::Crypto(format!(
            "Unsupported wire type {other} for uint64 field"
        ))),
    }
}

fn read_i64_or_string_i64(data: &[u8], pos: &mut usize, wire_type: u64) -> Result<i64> {
    match wire_type {
        0 => Ok(read_varint(data, pos)? as i64),
        2 => {
            let s = read_string(data, pos)?;
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(0)
            } else {
                trimmed.parse::<i64>().map_err(|e| {
                    ZaloError::Crypto(format!("Invalid int64 string '{trimmed}': {e}"))
                })
            }
        }
        other => Err(ZaloError::Crypto(format!(
            "Unsupported wire type {other} for int64 field"
        ))),
    }
}

fn skip_proto_field(data: &[u8], pos: &mut usize, wire_type: u64) -> Result<()> {
    match wire_type {
        0 => {
            let _ = read_varint(data, pos)?;
        }
        1 => {
            let end = pos
                .checked_add(8)
                .filter(|&e| e <= data.len())
                .ok_or_else(|| ZaloError::Crypto("Truncated 64-bit Sync2 protobuf field".into()))?;
            *pos = end;
        }
        2 => {
            let _ = read_len_delimited(data, pos)?;
        }
        5 => {
            let end = pos
                .checked_add(4)
                .filter(|&e| e <= data.len())
                .ok_or_else(|| ZaloError::Crypto("Truncated 32-bit Sync2 protobuf field".into()))?;
            *pos = end;
        }
        other => {
            return Err(ZaloError::Crypto(format!(
                "Unsupported Sync2 protobuf wire type: {other}"
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::signal::public_key_from_private;

    const BOB_IK_PUB_HEX: &str =
        "05cd1f52a15a5dc3049749133f306db96de5b67477cb87a8bea358b17dff19847f";
    const BOB_IK_PRIV_HEX: &str =
        "6021974ee607c5cd6827d272f8ebd6b18321fb2838434ffbe854a060f4708050";
    const BOB_EK_PUB_HEX: &str =
        "0530a37980910ce8ddd6886d2767b1c1dd7d0239864729faa586859e97616e0174";
    const BOB_EK_PRIV_HEX: &str =
        "082e1f853a03b49ab8edb0ade2708d99351a2293eda6b07260b65a44cb5c6752";
    const ALICE_IK_PUB_HEX: &str =
        "0578ecfe2960e986eb4a44aa63ac789f40cda9f8ebb3b74301879f9ec81f50bd78";
    const SESSION_ID_B64: &str = "FTvOu4Fuo59oVKwrbElwYa7jxwEG3dps9iOMJzlJoC4=";
    const META_PLAIN: &[u8] = b"ZALO_SYNC2_GOLDEN_META_HEADER_V1";
    const META_CT_HEX: &str = "0a20153bcebb816ea39f6854ac2b6c497061aee3c70106ddda6cf6238c273949a02e127d2e1a8f33ef0e06877076df3968f415afc70e16dcc976758704834ac67dbef59401976476c7fe449782e9ab2b949080559a154dd6d7444217609abf6a6ab47e7141597b965c320147b15a1d8e587401e43f1611db9c8058939bae7ae7a81136754b4e6a7afd219b98c8f43434c609528937052291a0bc1d4d74db2fa7fc1a40738b4b03e4f3e89d29ff3a6d2f47a339d2e992f11af6b0d802e9f3c151f0a50deab0c7c24efd4a433c3851d548479afc09c48c23f257175c827d8f53f77c848022210578ecfe2960e986eb4a44aa63ac789f40cda9f8ebb3b74301879f9ec81f50bd782a3ce773ca3cc12a7f0793dacff776bdcfef1ddc413802917dcc77309b6717bc51a9d58bb578ce8ba880135566c12c80ec765886ca2e2641a0e83c647e7c300138c893a2a68b9fb1d669";
    const MSG_PLAIN: &[u8] = b"ZALO_SYNC2_GOLDEN_MSG_CHUNK_V1_PAYLOAD";
    const MSG_CT_HEX: &str = "b83a579316d4260ee13a2407e51aaab559181e4395b43640f6ad9ce9462fb23b65528fbea8e0d2ba8be7f9b53c7df00b1148ef8aa85be5eddf3da34b08230d116468a1f8fa355d8fabfa07a324a24e07b365e434622d6808703c860260acbfd7c3a2";

    fn hex_arr32(s: &str) -> [u8; 32] {
        hex::decode(s).unwrap().try_into().unwrap()
    }

    fn hex_arr33(s: &str) -> [u8; 33] {
        hex::decode(s).unwrap().try_into().unwrap()
    }

    fn write_varint(buf: &mut Vec<u8>, mut val: u64) {
        loop {
            let b = (val & 0x7F) as u8;
            val >>= 7;
            if val == 0 {
                buf.push(b);
                break;
            } else {
                buf.push(b | 0x80);
            }
        }
    }

    fn write_proto_varint(buf: &mut Vec<u8>, field_num: u32, val: u64) {
        write_varint(buf, u64::from(field_num << 3));
        write_varint(buf, val);
    }

    fn write_proto_bytes(buf: &mut Vec<u8>, field_num: u32, bytes: &[u8]) {
        write_varint(buf, u64::from((field_num << 3) | 2));
        write_varint(buf, bytes.len() as u64);
        buf.extend_from_slice(bytes);
    }

    fn wrap_zstd_raw_frame(payload: &[u8]) -> Vec<u8> {
        let mut frame = Vec::new();
        frame.extend_from_slice(&0xFD2F_B528u32.to_le_bytes());
        // Single_Segment_flag = 1 (0x20) + FCS_Field_Size = 2 (0x80 => 4-byte LE FCS).
        frame.push(0xA0);
        frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        if payload.is_empty() {
            let hdr: u32 = 1; // last_block = 1, type = 0 (raw), size = 0
            let b = hdr.to_le_bytes();
            frame.extend_from_slice(&b[..3]);
            return frame;
        }
        let mut offset = 0usize;
        while offset < payload.len() {
            let end = (offset + 65536).min(payload.len());
            let chunk = &payload[offset..end];
            let last = u32::from(end == payload.len());
            let hdr = ((chunk.len() as u32) << 3) | last;
            let b = hdr.to_le_bytes();
            frame.extend_from_slice(&b[..3]);
            frame.extend_from_slice(chunk);
            offset = end;
        }
        frame
    }

    #[test]
    fn golden_wasm_parity_metadata_and_message_decrypt() {
        let bob_ik = EcKeyPair {
            pub_key: hex_arr33(BOB_IK_PUB_HEX),
            priv_key: hex_arr32(BOB_IK_PRIV_HEX),
        };
        let bob_ek = EcKeyPair {
            pub_key: hex_arr33(BOB_EK_PUB_HEX),
            priv_key: hex_arr32(BOB_EK_PRIV_HEX),
        };
        assert_eq!(public_key_from_private(&bob_ik.priv_key), bob_ik.pub_key);
        assert_eq!(public_key_from_private(&bob_ek.priv_key), bob_ek.pub_key);

        let meta_ct = hex::decode(META_CT_HEX).unwrap();
        let meta = decrypt_metadata_chunk(&meta_ct, &bob_ik, &bob_ek).unwrap();

        assert_eq!(STANDARD.encode(meta.session.session_id), SESSION_ID_B64);
        assert_eq!(meta.sender_identity, hex_arr33(ALICE_IK_PUB_HEX));
        assert_eq!(meta.plaintext, META_PLAIN);

        let msg_ct = hex::decode(MSG_CT_HEX).unwrap();
        let msg_pt = decrypt_message_chunk(&msg_ct, &meta.session).unwrap();
        assert_eq!(msg_pt, MSG_PLAIN);

        // Tamper checks.
        let mut bad_meta = meta_ct.clone();
        let last = bad_meta.len() - 1;
        bad_meta[last] ^= 0x01;
        assert!(decrypt_metadata_chunk(&bad_meta, &bob_ik, &bob_ek).is_err());

        // Wrong receiver EK fails session_id verification.
        assert!(decrypt_metadata_chunk(&meta_ct, &bob_ik, &bob_ik).is_err());

        let mut bad_msg = msg_ct.clone();
        bad_msg[45] ^= 0x80;
        assert!(decrypt_message_chunk(&bad_msg, &meta.session).is_err());
        assert!(decrypt_message_chunk(&msg_ct[..59], &meta.session).is_err());
    }

    #[test]
    fn zstd_decompress_decodes_frames_and_enforces_max_bytes() {
        assert!(decompress_zstd(&[], SYNC2_MAX_DECOMPRESSED_BYTES).is_err());

        let mut conv_pb = Vec::new();
        write_proto_bytes(&mut conv_pb, 1, b"10002");
        write_proto_varint(&mut conv_pb, 2, 1);
        write_proto_varint(&mut conv_pb, 3, 1);
        write_proto_varint(&mut conv_pb, 4, 1_700_000_000_123);
        write_proto_bytes(&mut conv_pb, 5, b"998877665544");
        write_proto_varint(&mut conv_pb, 6, 42);

        let mut chunk_pb = Vec::new();
        write_proto_varint(&mut chunk_pb, 1, 1);
        write_proto_bytes(&mut chunk_pb, 2, &conv_pb);

        let mut framed = Vec::new();
        // Prepend a valid Zstd skippable frame followed by the data frame.
        framed.extend_from_slice(&0x184D_2A50u32.to_le_bytes());
        framed.extend_from_slice(&4u32.to_le_bytes());
        framed.extend_from_slice(b"ZALO");
        framed.extend_from_slice(&wrap_zstd_raw_frame(&chunk_pb));

        let decompressed = decompress_zstd(&framed, SYNC2_MAX_DECOMPRESSED_BYTES).unwrap();
        assert_eq!(decompressed, chunk_pb);

        let decoded = decode_conversation_chunk(&decompressed).unwrap();
        assert_eq!(decoded.platform, 1);
        assert_eq!(decoded.conversations.len(), 1);
        assert_eq!(decoded.conversations[0].conv_id, "10002");
        assert_eq!(decoded.conversations[0].conv_type, 1);
        assert!(decoded.conversations[0].responded_by_me);
        assert_eq!(decoded.conversations[0].last_ts, 1_700_000_000_123);
        assert_eq!(decoded.conversations[0].last_global_id, 998_877_665_544);
        assert_eq!(decoded.conversations[0].last_client_id, 42);

        // Enforce output size cap.
        assert!(decompress_zstd(&framed, chunk_pb.len() - 1).is_err());
    }

    #[test]
    fn decode_conversation_and_message_chunks_cover_all_wire_tags() {
        // Conversation with varint lastGlobalId (wire=0) in addition to string (wire=2).
        let mut conv2 = Vec::new();
        write_proto_bytes(&mut conv2, 1, b"g999");
        write_proto_varint(&mut conv2, 2, 2);
        write_proto_varint(&mut conv2, 3, 0);
        write_proto_varint(&mut conv2, 4, 1_700_000_111_000);
        write_proto_varint(&mut conv2, 5, 123_456_789);
        write_proto_varint(&mut conv2, 6, 777);
        let mut conv_chunk = Vec::new();
        write_proto_varint(&mut conv_chunk, 1, 2);
        write_proto_bytes(&mut conv_chunk, 2, &conv2);

        let parsed_conv = decode_conversation_chunk(&conv_chunk).unwrap();
        assert_eq!(parsed_conv.platform, 2);
        assert_eq!(parsed_conv.conversations[0].conv_id, "g999");
        assert_eq!(parsed_conv.conversations[0].conv_type, 2);
        assert!(!parsed_conv.conversations[0].responded_by_me);
        assert_eq!(parsed_conv.conversations[0].last_global_id, 123_456_789);

        // Message chunk with MetaData (Attach, Mention, Reference, Quote, Properties, ttl).
        let mut attach_pb = Vec::new();
        write_proto_bytes(&mut attach_pb, 1, b"photo");
        write_proto_bytes(&mut attach_pb, 2, b"{}");
        write_proto_bytes(&mut attach_pb, 3, b"open");
        write_proto_bytes(&mut attach_pb, 4, b"p=1");
        write_proto_bytes(&mut attach_pb, 5, b"Title");
        write_proto_bytes(&mut attach_pb, 6, b"https://zalo.me");
        write_proto_bytes(&mut attach_pb, 7, b"https://thumb");
        write_proto_bytes(&mut attach_pb, 8, b"Desc");
        write_proto_varint(&mut attach_pb, 9, 12);
        write_proto_varint(&mut attach_pb, 10, 34);
        write_proto_varint(&mut attach_pb, 11, 2);
        write_proto_bytes(&mut attach_pb, 12, b"rem");
        write_proto_bytes(&mut attach_pb, 13, b"zdata");
        write_proto_bytes(&mut attach_pb, 14, b"zmsg");

        let mut mention_pb = Vec::new();
        write_proto_bytes(&mut mention_pb, 1, b"10003");
        write_proto_varint(&mut mention_pb, 2, 0);
        write_proto_varint(&mut mention_pb, 3, 5);
        write_proto_varint(&mut mention_pb, 4, 1);

        let mut ref_pb = Vec::new();
        write_proto_varint(&mut ref_pb, 1, 7);
        write_proto_bytes(&mut ref_pb, 2, b"ref_data");

        let mut quote_pb = Vec::new();
        write_proto_bytes(&mut quote_pb, 1, b"{}");
        write_proto_bytes(&mut quote_pb, 2, b"10004");
        write_proto_varint(&mut quote_pb, 3, 1_700_000_000_500);
        write_proto_bytes(&mut quote_pb, 4, b"Alice");
        write_proto_varint(&mut quote_pb, 5, 555);
        write_proto_bytes(&mut quote_pb, 6, b"888888888");
        write_proto_bytes(&mut quote_pb, 7, b"quoted text");
        write_proto_varint(&mut quote_pb, 8, 1);
        write_proto_varint(&mut quote_pb, 9, 60_000);
        write_proto_bytes(&mut quote_pb, 10, b"partial");

        let mut prop_pb = Vec::new();
        write_proto_varint(&mut prop_pb, 1, 14);
        write_proto_varint(&mut prop_pb, 2, 0xFF0000);
        write_proto_varint(&mut prop_pb, 3, 2);
        write_proto_varint(&mut prop_pb, 4, 3);
        write_proto_bytes(&mut prop_pb, 5, b"ext_json");

        let mut meta_pb = Vec::new();
        write_proto_bytes(&mut meta_pb, 1, &attach_pb);
        write_proto_bytes(&mut meta_pb, 2, &mention_pb);
        write_proto_bytes(&mut meta_pb, 3, &ref_pb);
        write_proto_bytes(&mut meta_pb, 4, &quote_pb);
        write_proto_bytes(&mut meta_pb, 5, &prop_pb);
        write_proto_varint(&mut meta_pb, 6, 30_000);

        let mut msg_pb = Vec::new();
        write_proto_bytes(&mut msg_pb, 1, b"10001");
        write_proto_varint(&mut msg_pb, 2, 999);
        write_proto_varint(&mut msg_pb, 3, 5);
        write_proto_varint(&mut msg_pb, 4, 53);
        write_proto_varint(&mut msg_pb, 5, 1_700_000_222_000);
        write_proto_bytes(&mut msg_pb, 6, b"444455556666");
        write_proto_bytes(&mut msg_pb, 7, b"Xin ch\xc3\xa0o");
        write_proto_bytes(&mut msg_pb, 8, &meta_pb);

        let mut part_pb = Vec::new();
        write_proto_bytes(&mut part_pb, 1, b"10002");
        write_proto_bytes(&mut part_pb, 2, &msg_pb);

        let mut msg_chunk_pb = Vec::new();
        write_proto_varint(&mut msg_chunk_pb, 1, 1);
        write_proto_bytes(&mut msg_chunk_pb, 2, &part_pb);

        let decoded = decode_message_chunk(&msg_chunk_pb).unwrap();
        assert_eq!(decoded.platform, 1);
        assert_eq!(decoded.partitions.len(), 1);
        assert_eq!(decoded.partitions[0].id, "10002");
        let msg = &decoded.partitions[0].messages[0];
        assert_eq!(msg.sender_id, "10001");
        assert_eq!(msg.client_id, 999);
        assert_eq!(msg.msg_status, 5);
        assert_eq!(msg.msg_type, 53);
        assert_eq!(sync2_msg_type_to_str(msg.msg_type), "chat.webcontent.v2");
        assert_eq!(msg.timestamp, 1_700_000_222_000);
        assert_eq!(msg.global_id, 444_455_556_666);
        assert_eq!(msg.content, "Xin chào");
        let meta = msg.meta.as_ref().unwrap();
        assert_eq!(meta.ttl, Some(30_000));
        assert_eq!(meta.attachs[0].title.as_deref(), Some("Title"));
        assert_eq!(meta.attachs[0].cat_id, Some(12));
        assert_eq!(meta.mentions[0].uid, "10003");
        assert_eq!(meta.mentions[0].mention_type, 1);
        assert_eq!(meta.reference.as_ref().unwrap().ref_type, 7);
        let quote = meta.quote.as_ref().unwrap();
        assert_eq!(quote.global_msg_id, 888_888_888);
        assert_eq!(quote.ttl, Some(60_000));
        assert_eq!(quote.partial_quote.as_deref(), Some("partial"));
        let prop = meta.property.as_ref().unwrap();
        assert_eq!(prop.size, Some(14));
        assert_eq!(prop.ext.as_deref(), Some("ext_json"));
    }

    #[test]
    fn status_codes_msg_types_and_request_payload_match_spec() {
        assert_eq!(
            Sync2TransferStatus::from_code(1),
            Some(Sync2TransferStatus::Active)
        );
        assert_eq!(
            Sync2TransferStatus::from_code(5),
            Some(Sync2TransferStatus::BypassConfirmed)
        );
        assert_eq!(
            Sync2TransferStatus::from_code(10),
            Some(Sync2TransferStatus::MasterDeviceLogout)
        );
        assert_eq!(Sync2TransferStatus::from_code(99), None);

        assert_eq!(sync2_msg_type_to_str(0), "webchat");
        assert_eq!(sync2_msg_type_to_str(3), "chat.photo");
        assert_eq!(sync2_msg_type_to_str(31), "chat.photo");
        assert_eq!(sync2_msg_type_to_str(22), "share.file");
        assert_eq!(sync2_msg_type_to_str(36), "chat.undo");

        let ek = hex_arr33(BOB_EK_PUB_HEX);
        let ik = hex_arr33(BOB_IK_PUB_HEX);
        let queries = vec![Sync2Query {
            partition: "".into(),
            from: 0,
            to: 9_007_199_254_740_991,
            limit: i32::MAX as u64,
        }];
        let payload = build_sync2_request_payload(
            "sync_abc",
            SYNC2_SYNC_FULL,
            &ek,
            &ik,
            "tmp_key",
            "ZaloRust",
            "conversation",
            1,
            &queries,
            2000,
            0,
        );
        assert_eq!(payload["syncId"], "sync_abc");
        assert_eq!(payload["syncType"], 0);
        assert_eq!(payload["toDevice"], 0);
        assert_eq!(payload["ek"], STANDARD.encode(ek));
        assert_eq!(payload["ik"], STANDARD.encode(ik));
        assert_eq!(payload["req"]["type"], "conversation");
        assert_eq!(payload["req"]["batchSize"], 2000);
        assert_eq!(payload["req"]["queries"][0]["limit"], 2_147_483_647u64);
        assert_eq!(payload["ver"], 1);
        assert_eq!(payload["ussidx"], 0);
    }

    #[test]
    fn split_sync2_batch_frames_decodes_single_and_multi_le32_frames() {
        assert_eq!(split_sync2_batch_frames(&[]), Vec::<&[u8]>::new());

        let single_payload: Vec<u8> = (0..319usize).map(|i| (i & 0xFF) as u8).collect();
        let mut single_framed = Vec::with_capacity(4 + single_payload.len());
        single_framed.extend_from_slice(&[0x3F, 0x01, 0x00, 0x00]);
        single_framed.extend_from_slice(&single_payload);
        assert_eq!(
            split_sync2_batch_frames(&single_framed),
            vec![single_payload.as_slice()]
        );

        let frame1 = b"frame-one".as_slice();
        let frame2: Vec<u8> = (0u8..73).collect();
        let frame3 = vec![0xABu8; 260];
        let mut multi_framed = Vec::new();
        for frame in [frame1, frame2.as_slice(), frame3.as_slice()] {
            multi_framed.extend_from_slice(&(frame.len() as u32).to_le_bytes());
            multi_framed.extend_from_slice(frame);
        }
        assert_eq!(
            split_sync2_batch_frames(&multi_framed),
            vec![frame1, frame2.as_slice(), frame3.as_slice()]
        );

        let raw_meta = hex::decode(META_CT_HEX).unwrap();
        assert!(raw_meta.starts_with(&[0x0A, 0x20]));
        assert_eq!(
            split_sync2_batch_frames(&raw_meta),
            vec![raw_meta.as_slice()]
        );

        let short_prefix = [0x01u8, 0x02, 0x03];
        assert_eq!(
            split_sync2_batch_frames(&short_prefix),
            vec![short_prefix.as_slice()]
        );

        let zero_len_frame = [0x00u8, 0x00, 0x00, 0x00, 0xAA];
        assert_eq!(
            split_sync2_batch_frames(&zero_len_frame),
            vec![zero_len_frame.as_slice()]
        );

        let truncated_payload = [0x10u8, 0x00, 0x00, 0x00, 0x01, 0x02];
        assert_eq!(
            split_sync2_batch_frames(&truncated_payload),
            vec![truncated_payload.as_slice()]
        );

        let mut trailing_garbage = Vec::new();
        trailing_garbage.extend_from_slice(&3u32.to_le_bytes());
        trailing_garbage.extend_from_slice(b"abc");
        trailing_garbage.extend_from_slice(&[0x05, 0x06]);
        assert_eq!(
            split_sync2_batch_frames(&trailing_garbage),
            vec![trailing_garbage.as_slice()]
        );

        let mut truncated_second_frame = Vec::new();
        truncated_second_frame.extend_from_slice(&3u32.to_le_bytes());
        truncated_second_frame.extend_from_slice(b"abc");
        truncated_second_frame.extend_from_slice(&10u32.to_le_bytes());
        truncated_second_frame.extend_from_slice(b"xy");
        assert_eq!(
            split_sync2_batch_frames(&truncated_second_frame),
            vec![truncated_second_frame.as_slice()]
        );
    }

    #[test]
    fn read_string_decodes_invalid_utf8_lossily() {
        let raw = [0x06u8, b'h', b'i', 0xFF, 0xFE, b'!', b'?'];
        let mut pos = 0;
        let decoded = read_string(&raw, &mut pos).unwrap();
        assert_eq!(pos, raw.len());
        assert_eq!(decoded, "hi\u{FFFD}\u{FFFD}!?");
        assert_eq!(SYNC2_DELETE_REASON_TIMEOUT, 3);
        assert_eq!(SYNC2_DELETE_REASON_OUTDATED, SYNC2_DELETE_REASON_TIMEOUT);
    }
}
