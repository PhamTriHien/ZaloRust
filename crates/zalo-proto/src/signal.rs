use std::collections::BTreeMap;

use aes::Aes256;
use aes::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit, StreamCipher, block_padding::Pkcs7};
use aes_gcm::{
    Aes256Gcm, KeyInit,
    aead::AeadInPlace,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use ctr::Ctr128BE;
use curve25519_dalek::{
    edwards::{CompressedEdwardsY, EdwardsPoint},
    montgomery::MontgomeryPoint,
    scalar::Scalar,
};
use hmac::{Hmac, Mac};
use percent_encoding::percent_decode_str;
use rand::{CryptoRng, Rng, RngCore};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256, Sha512};

use crate::error::{Result, ZaloError};

/// Alias matching Signal protocol error semantics within `zalo-proto`.
pub type SignalError = ZaloError;

type HmacSha256 = Hmac<Sha256>;
type Aes256CbcEnc = cbc::Encryptor<Aes256>;
type Aes256CbcDec = cbc::Decryptor<Aes256>;
type Aes256Ctr = Ctr128BE<Aes256>;

/// Signal Protocol v3 version nibble byte (`(3 << 4) | 3`).
pub const SIGNAL_VERSION_BYTE: u8 = 0x33;
/// Outer wire prefix for `WhisperMessage`.
pub const WIRE_TYPE_WHISPER: u8 = 1;
/// Outer wire prefix for `PreKeyWhisperMessage`.
pub const WIRE_TYPE_PREKEY: u8 = 3;
/// Outer wire prefix for `SenderKeyMessage`.
pub const WIRE_TYPE_SENDER_KEY: u8 = 4;
/// Outer wire prefix for `SenderKeyDistributionMessage`.
pub const WIRE_TYPE_SENDER_KEY_DISTRIBUTION: u8 = 5;
/// Length of the trailing XEdDSA signature on a `SenderKeyMessage`.
pub const SENDER_KEY_SIGNATURE_LEN: usize = 64;
/// Maximum skipped Sender Key message keys retained per state.
pub const SENDER_KEY_MAX_MESSAGE_KEYS: usize = 2000;
/// Maximum Sender Key states retained per `(group, sender, device)` record.
pub const SENDER_KEY_MAX_STATES: usize = 5;
/// HKDF info label used to derive Sender Key AES-256-CBC IV and cipher key.
pub const SENDER_KEY_KDF_INFO: &[u8] = b"ZaloGroup";

/// Maximum skipped message keys retained per receiving chain.
pub const MAX_MESSAGE_KEYS: usize = 10_000;
/// Maximum archived closed sessions retained per peer session record.
pub const MAX_CLOSED_SESSIONS: usize = 40;
/// Maximum receiving chains retained per open session state.
pub const MAX_RECEIVING_CHAINS: usize = 10;

/// Zalo device type constant for mobile clients.
pub const DEVICE_MOBILE: i32 = 0;
/// Zalo device type constant for web clients.
pub const DEVICE_WEB: i32 = 1;
/// Zalo device type constant for desktop PC clients.
pub const DEVICE_PC: i32 = 2;

/// `e2esession` media algorithm: AES-256-GCM over the entire blob (`version=1`).
pub const E2EE_MEDIA_ALGO_LINEAR: u8 = 1;
/// `e2esession` media algorithm: AES-256-CTR per 4096-byte block (`version=2`).
pub const E2EE_MEDIA_ALGO_BLOCK_CTR: u8 = 2;

const BLOCK_CTR_CHUNK_SIZE: usize = 4096;
const SIGNAL_KEY_TYPE: u8 = 0x05;
const MAC_LEN: usize = 8;

/// Curve25519 key pair in Signal wire representation (`0x05`-prefixed 33-byte public key).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EcKeyPair {
    #[serde(with = "serde_bytes_33")]
    pub pub_key: [u8; 33],
    pub priv_key: [u8; 32],
}

/// Decoded Signal `WhisperMessage` protobuf payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WhisperMessage {
    pub ephemeral_key: [u8; 33],
    pub counter: u32,
    pub previous_counter: u32,
    pub ciphertext: Vec<u8>,
}

/// Decoded Signal `PreKeyWhisperMessage` protobuf payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreKeyWhisperMessage {
    pub registration_id: u32,
    pub pre_key_id: Option<u32>,
    pub signed_pre_key_id: u32,
    pub base_key: [u8; 33],
    pub identity_key: [u8; 33],
    pub message: Vec<u8>,
}

/// Remote peer pre-key bundle used to initiate a Signal X3DH session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreKeyBundleInput {
    pub registration_id: u32,
    pub identity_key: Vec<u8>,
    pub signed_pre_key_id: u32,
    pub signed_pre_key: Vec<u8>,
    pub signed_pre_key_sig: Vec<u8>,
    pub pre_key_id: Option<u32>,
    pub pre_key: Option<Vec<u8>>,
}

/// Whether the session's X3DH `base_key` was generated locally or received from the peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BaseKeyType {
    Ours,
    Theirs,
}

/// Pending pre-key metadata attached to outgoing messages until the peer responds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingPreKey {
    pub pre_key_id: Option<u32>,
    pub signed_pre_key_id: u32,
    #[serde(with = "serde_bytes_33")]
    pub base_key: [u8; 33],
}

/// Session indexing metadata for matching archived sessions by `base_key`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexInfo {
    #[serde(with = "serde_bytes_33")]
    pub base_key: [u8; 33],
    pub base_key_type: BaseKeyType,
    #[serde(with = "serde_bytes_33")]
    pub remote_identity_key: [u8; 33],
    pub closed: i64,
}

/// Double Ratchet root state and active DH ephemeral key pair.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CurrentRatchet {
    pub root_key: [u8; 32],
    pub ephemeral_key_pair: EcKeyPair,
    #[serde(with = "serde_bytes_33_opt")]
    pub last_remote_ephemeral_key: Option<[u8; 33]>,
    pub previous_counter: u32,
}

/// Symmetric ratchet chain state with skipped message keys indexed by counter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChainState {
    pub chain_key: [u8; 32],
    pub counter: u32,
    pub message_keys: BTreeMap<u32, [u8; 32]>,
}

/// Receiving chain bound to a remote ephemeral public key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReceivingChain {
    #[serde(with = "serde_bytes_33")]
    pub ephemeral_key: [u8; 33],
    pub chain: ChainState,
}

/// Serializable state for a single Double Ratchet session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionState {
    pub registration_id: u32,
    pub local_registration_id: u32,
    #[serde(with = "serde_bytes_33")]
    pub remote_identity_key: [u8; 33],
    #[serde(with = "serde_bytes_33")]
    pub local_identity_key: [u8; 33],
    pub pending_pre_key: Option<PendingPreKey>,
    pub index_info: IndexInfo,
    pub current_ratchet: CurrentRatchet,
    pub sending_chain: Option<ChainState>,
    pub receiving_chains: Vec<ReceivingChain>,
}

/// Persistent session record containing one active session and up to [`MAX_CLOSED_SESSIONS`] archived sessions.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRecord {
    #[serde(default)]
    pub active_session: Option<SessionState>,
    #[serde(default)]
    pub previous_sessions: Vec<SessionState>,
}

impl SessionRecord {
    /// Creates an empty [`SessionRecord`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns `true` if there is an active open session.
    pub fn has_open_session(&self) -> bool {
        self.active_session.is_some()
    }

    /// Moves the current active session into `previous_sessions`, truncating to [`MAX_CLOSED_SESSIONS`].
    pub fn archive_active_session(&mut self, closed_at: i64) {
        if let Some(mut old) = self.active_session.take() {
            old.index_info.closed = closed_at;
            self.previous_sessions.insert(0, old);
            if self.previous_sessions.len() > MAX_CLOSED_SESSIONS {
                self.previous_sessions.truncate(MAX_CLOSED_SESSIONS);
            }
        }
    }

    /// Serializes this record as compact JSON.
    pub fn to_json_string(&self) -> Result<String> {
        Ok(serde_json::to_string(self)?)
    }

    /// Deserializes a record from JSON.
    pub fn from_json_str(json: &str) -> Result<Self> {
        Ok(serde_json::from_str(json)?)
    }
}

/// Result of decrypting an incoming Signal wire message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecryptOutcome {
    pub plaintext: Vec<u8>,
    pub wire_type: u8,
    pub consumed_pre_key_id: Option<u32>,
    pub remote_identity_key: [u8; 33],
    pub remote_registration_id: u32,
}

/// Computes Signal HKDF-SHA256 outputting three 32-byte blocks `(T1, T2, T3)`.
pub fn hkdf_sha256(ikm: &[u8], salt: &[u8], info: &[u8]) -> Result<([u8; 32], [u8; 32], [u8; 32])> {
    let prk = hmac_sha256(salt, ikm)?;
    let t1 = hmac_sha256_chunks(&prk, &[info, &[0x01]])?;
    let t2 = hmac_sha256_chunks(&prk, &[&t1, info, &[0x02]])?;
    let t3 = hmac_sha256_chunks(&prk, &[&t2, info, &[0x03]])?;
    Ok((t1, t2, t3))
}

/// Clamps a 32-byte Curve25519 private scalar according to X25519 / `curve25519_donna`.
pub fn clamp_private_key(mut priv_key: [u8; 32]) -> [u8; 32] {
    priv_key[0] &= 248;
    priv_key[31] &= 127;
    priv_key[31] |= 64;
    priv_key
}

/// Computes the `0x05`-prefixed 33-byte Signal Curve25519 public key for `priv_key`.
pub fn public_key_from_private(priv_key: &[u8; 32]) -> [u8; 33] {
    let mont = MontgomeryPoint::mul_base_clamped(*priv_key);
    let mut out = [0u8; 33];
    out[0] = SIGNAL_KEY_TYPE;
    out[1..33].copy_from_slice(mont.as_bytes());
    out
}

/// Derives Zalo's deterministic Signal identity key pair from `SHA-256("${uid}:{device_id}")`.
pub fn derive_identity_key_pair(uid: &str, device_id: i32) -> EcKeyPair {
    let input = format!("{uid}:{device_id}");
    let digest: [u8; 32] = Sha256::digest(input.as_bytes()).into();
    let priv_key = clamp_private_key(digest);
    let pub_key = public_key_from_private(&priv_key);
    EcKeyPair { pub_key, priv_key }
}

/// Generates a random clamped Curve25519 key pair.
pub fn generate_random_key_pair() -> EcKeyPair {
    let mut raw = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut raw);
    let priv_key = clamp_private_key(raw);
    let pub_key = public_key_from_private(&priv_key);
    EcKeyPair { pub_key, priv_key }
}

/// Generates a 14-bit Signal registration ID (`0..=16383`).
pub fn generate_registration_id() -> u32 {
    u32::from(rand::thread_rng().r#gen::<u16>() & 0x3FFF)
}

/// Parses a 32-byte raw or `0x05`-prefixed 33-byte Curve25519 public key into 32 bytes.
pub fn parse_curve25519_public_key(pub_key: &[u8]) -> Result<[u8; 32]> {
    match pub_key.len() {
        32 => {
            let mut out = [0u8; 32];
            out.copy_from_slice(pub_key);
            Ok(out)
        }
        33 if pub_key[0] == SIGNAL_KEY_TYPE => {
            let mut out = [0u8; 32];
            out.copy_from_slice(&pub_key[1..33]);
            Ok(out)
        }
        33 => Err(ZaloError::Crypto(format!(
            "Invalid Signal public key type byte: 0x{:02x}",
            pub_key[0]
        ))),
        n => Err(ZaloError::Crypto(format!(
            "Invalid Curve25519 public key length: {n} (expected 32 or 33)"
        ))),
    }
}

/// Normalizes a 32-byte or 33-byte Curve25519 public key to `0x05`-prefixed 33-byte Signal format.
pub fn to_signal_pub33(pub_key: &[u8]) -> Result<[u8; 33]> {
    let raw = parse_curve25519_public_key(pub_key)?;
    let mut out = [0u8; 33];
    out[0] = SIGNAL_KEY_TYPE;
    out[1..33].copy_from_slice(&raw);
    Ok(out)
}

/// Performs X25519 Diffie-Hellman between `priv_key` and a 32- or 33-byte `pub_key`.
pub fn x25519_dh(priv_key: &[u8; 32], pub_key: &[u8]) -> Result<[u8; 32]> {
    let pk32 = parse_curve25519_public_key(pub_key)?;
    Ok(MontgomeryPoint(pk32).mul_clamped(*priv_key).to_bytes())
}

/// Signs `msg` with a Curve25519 private key using Signal's `curve25519_sign` (XEdDSA) convention.
pub fn xeddsa_sign(priv_key: &[u8; 32], msg: &[u8], random64: &[u8; 64]) -> [u8; 64] {
    let clamped = clamp_private_key(*priv_key);
    let a_point = EdwardsPoint::mul_base_clamped(clamped);
    let a_bytes = a_point.compress().to_bytes();
    let sign_bit = a_bytes[31] & 0x80;

    let mut nonce_hasher = Sha512::new();
    nonce_hasher.update([0xFEu8]);
    nonce_hasher.update([0xFFu8; 31]);
    nonce_hasher.update(clamped);
    nonce_hasher.update(msg);
    nonce_hasher.update(random64);
    let nonce_digest: [u8; 64] = nonce_hasher.finalize().into();
    let r = Scalar::from_bytes_mod_order_wide(&nonce_digest);

    let r_bytes = EdwardsPoint::mul_base(&r).compress().to_bytes();

    let mut h_hasher = Sha512::new();
    h_hasher.update(r_bytes);
    h_hasher.update(a_bytes);
    h_hasher.update(msg);
    let h_digest: [u8; 64] = h_hasher.finalize().into();
    let h = Scalar::from_bytes_mod_order_wide(&h_digest);

    let a_scalar = Scalar::from_bytes_mod_order(clamped);
    let s = r + h * a_scalar;
    let mut s_bytes = s.to_bytes();
    s_bytes[31] |= sign_bit;

    let mut sig = [0u8; 64];
    sig[..32].copy_from_slice(&r_bytes);
    sig[32..].copy_from_slice(&s_bytes);
    sig
}

/// Verifies a Signal `curve25519_sign` (XEdDSA) 64-byte signature against a 32- or 33-byte Curve25519 public key.
pub fn xeddsa_verify(pub_key: &[u8], msg: &[u8], sig: &[u8; 64]) -> bool {
    let Ok(pk32) = parse_curve25519_public_key(pub_key) else {
        return false;
    };
    let sign_bit = sig[63] >> 7;
    let mut r_bytes = [0u8; 32];
    r_bytes.copy_from_slice(&sig[..32]);

    let mut s_bytes = [0u8; 32];
    s_bytes.copy_from_slice(&sig[32..64]);
    s_bytes[31] &= 0x7F;

    let Some(s) = Option::<Scalar>::from(Scalar::from_canonical_bytes(s_bytes)) else {
        return false;
    };
    let Some(a_point) = MontgomeryPoint(pk32).to_edwards(sign_bit) else {
        return false;
    };
    let r_compressed = CompressedEdwardsY(r_bytes);
    if r_compressed.decompress().is_none() {
        return false;
    }

    let a_bytes = a_point.compress().to_bytes();
    let mut h_hasher = Sha512::new();
    h_hasher.update(r_bytes);
    h_hasher.update(a_bytes);
    h_hasher.update(msg);
    let h_digest: [u8; 64] = h_hasher.finalize().into();
    let h = Scalar::from_bytes_mod_order_wide(&h_digest);

    let check = EdwardsPoint::vartime_double_scalar_mul_basepoint(&(-h), &a_point, &s);
    check.compress() == r_compressed
}

/// Encodes a [`WhisperMessage`] into proto2 binary bytes.
pub fn encode_whisper_message(msg: &WhisperMessage) -> Vec<u8> {
    let mut out = Vec::with_capacity(48 + msg.ciphertext.len());
    write_proto_bytes(&mut out, 1, &msg.ephemeral_key);
    write_proto_varint(&mut out, 2, u64::from(msg.counter));
    write_proto_varint(&mut out, 3, u64::from(msg.previous_counter));
    write_proto_bytes(&mut out, 4, &msg.ciphertext);
    out
}

/// Decodes a [`WhisperMessage`] from proto2 binary bytes.
pub fn decode_whisper_message(data: &[u8]) -> Result<WhisperMessage> {
    let mut pos = 0;
    let mut ephemeral_key: Option<[u8; 33]> = None;
    let mut counter: u32 = 0;
    let mut previous_counter: u32 = 0;
    let mut ciphertext: Option<Vec<u8>> = None;

    while pos < data.len() {
        let tag = read_varint(data, &mut pos)?;
        let field_num = tag >> 3;
        let wire_type = tag & 0x07;
        match (field_num, wire_type) {
            (1, 2) => {
                let bytes = read_len_delimited(data, &mut pos)?;
                ephemeral_key = Some(to_signal_pub33(bytes)?);
            }
            (2, 0) => {
                counter = u32::try_from(read_varint(data, &mut pos)?)
                    .map_err(|_| ZaloError::Crypto("WhisperMessage counter overflow".into()))?;
            }
            (3, 0) => {
                previous_counter = u32::try_from(read_varint(data, &mut pos)?).map_err(|_| {
                    ZaloError::Crypto("WhisperMessage previous_counter overflow".into())
                })?;
            }
            (4, 2) => {
                ciphertext = Some(read_len_delimited(data, &mut pos)?.to_vec());
            }
            (_, wt) => skip_proto_field(data, &mut pos, wt)?,
        }
    }

    Ok(WhisperMessage {
        ephemeral_key: ephemeral_key
            .ok_or_else(|| ZaloError::Crypto("WhisperMessage missing ephemeral_key".into()))?,
        counter,
        previous_counter,
        ciphertext: ciphertext
            .ok_or_else(|| ZaloError::Crypto("WhisperMessage missing ciphertext".into()))?,
    })
}

/// Encodes a [`PreKeyWhisperMessage`] into proto2 binary bytes.
pub fn encode_prekey_whisper_message(msg: &PreKeyWhisperMessage) -> Vec<u8> {
    let mut out = Vec::with_capacity(96 + msg.message.len());
    write_proto_varint(&mut out, 5, u64::from(msg.registration_id));
    if let Some(pre_key_id) = msg.pre_key_id {
        write_proto_varint(&mut out, 1, u64::from(pre_key_id));
    }
    write_proto_varint(&mut out, 6, u64::from(msg.signed_pre_key_id));
    write_proto_bytes(&mut out, 2, &msg.base_key);
    write_proto_bytes(&mut out, 3, &msg.identity_key);
    write_proto_bytes(&mut out, 4, &msg.message);
    out
}

/// Decodes a [`PreKeyWhisperMessage`] from proto2 binary bytes.
pub fn decode_prekey_whisper_message(data: &[u8]) -> Result<PreKeyWhisperMessage> {
    let mut pos = 0;
    let mut registration_id: u32 = 0;
    let mut pre_key_id: Option<u32> = None;
    let mut signed_pre_key_id: u32 = 0;
    let mut base_key: Option<[u8; 33]> = None;
    let mut identity_key: Option<[u8; 33]> = None;
    let mut message: Option<Vec<u8>> = None;

    while pos < data.len() {
        let tag = read_varint(data, &mut pos)?;
        let field_num = tag >> 3;
        let wire_type = tag & 0x07;
        match (field_num, wire_type) {
            (5, 0) => {
                registration_id = u32::try_from(read_varint(data, &mut pos)?).map_err(|_| {
                    ZaloError::Crypto("PreKeyWhisperMessage registration_id overflow".into())
                })?;
            }
            (1, 0) => {
                let id = u32::try_from(read_varint(data, &mut pos)?).map_err(|_| {
                    ZaloError::Crypto("PreKeyWhisperMessage pre_key_id overflow".into())
                })?;
                pre_key_id = Some(id);
            }
            (6, 0) => {
                signed_pre_key_id = u32::try_from(read_varint(data, &mut pos)?).map_err(|_| {
                    ZaloError::Crypto("PreKeyWhisperMessage signed_pre_key_id overflow".into())
                })?;
            }
            (2, 2) => {
                let bytes = read_len_delimited(data, &mut pos)?;
                base_key = Some(to_signal_pub33(bytes)?);
            }
            (3, 2) => {
                let bytes = read_len_delimited(data, &mut pos)?;
                identity_key = Some(to_signal_pub33(bytes)?);
            }
            (4, 2) => {
                message = Some(read_len_delimited(data, &mut pos)?.to_vec());
            }
            (_, wt) => skip_proto_field(data, &mut pos, wt)?,
        }
    }

    Ok(PreKeyWhisperMessage {
        registration_id,
        pre_key_id,
        signed_pre_key_id,
        base_key: base_key
            .ok_or_else(|| ZaloError::Crypto("PreKeyWhisperMessage missing base_key".into()))?,
        identity_key: identity_key
            .ok_or_else(|| ZaloError::Crypto("PreKeyWhisperMessage missing identity_key".into()))?,
        message: message
            .ok_or_else(|| ZaloError::Crypto("PreKeyWhisperMessage missing message".into()))?,
    })
}

/// Encodes Signal wire bytes as standard Base64.
pub fn encode_wire_b64(wire_bytes: &[u8]) -> String {
    STANDARD.encode(wire_bytes)
}

/// Decodes standard Base64 Signal wire bytes.
pub fn decode_wire_b64(wire_b64: &str) -> Result<Vec<u8>> {
    STANDARD
        .decode(wire_b64.trim())
        .map_err(|e| ZaloError::Crypto(format!("Invalid base64 Signal wire message: {e}")))
}

/// Initializes a new initiator Signal X3DH + Double Ratchet session from a peer's [`PreKeyBundleInput`].
pub fn init_initiator_session(
    our_ik: &EcKeyPair,
    our_reg_id: u32,
    bundle: &PreKeyBundleInput,
) -> Result<SessionRecord> {
    let their_ik33 = to_signal_pub33(&bundle.identity_key)?;
    let spk33 = to_signal_pub33(&bundle.signed_pre_key)?;
    if bundle.signed_pre_key_sig.len() != 64 {
        return Err(ZaloError::Crypto(format!(
            "Invalid signed pre-key signature length: {} (expected 64)",
            bundle.signed_pre_key_sig.len()
        )));
    }
    let mut sig64 = [0u8; 64];
    sig64.copy_from_slice(&bundle.signed_pre_key_sig);
    if !xeddsa_verify(&their_ik33, &spk33, &sig64) {
        return Err(ZaloError::Crypto(
            "Signed pre-key XEdDSA signature verification failed".into(),
        ));
    }

    let opk33 = match (&bundle.pre_key_id, &bundle.pre_key) {
        (Some(_), Some(pk)) => Some(to_signal_pub33(pk)?),
        (None, None) => None,
        _ => {
            return Err(ZaloError::InvalidArgument(
                "PreKeyBundleInput pre_key_id and pre_key must both be present or absent".into(),
            ));
        }
    };

    let our_base_key = generate_random_key_pair();
    let dh1 = x25519_dh(&our_ik.priv_key, &spk33)?;
    let dh2 = x25519_dh(&our_base_key.priv_key, &their_ik33)?;
    let dh3 = x25519_dh(&our_base_key.priv_key, &spk33)?;

    let mut master = Vec::with_capacity(if opk33.is_some() { 160 } else { 128 });
    master.extend_from_slice(&[0xFFu8; 32]);
    master.extend_from_slice(&dh1);
    master.extend_from_slice(&dh2);
    master.extend_from_slice(&dh3);
    if let Some(opk) = opk33 {
        let dh4 = x25519_dh(&our_base_key.priv_key, &opk)?;
        master.extend_from_slice(&dh4);
    }

    let (root_key0, _, _) = hkdf_sha256(&master, &[0u8; 32], b"ZaloText")?;
    let sending_ephemeral = generate_random_key_pair();
    let dh_ratchet = x25519_dh(&sending_ephemeral.priv_key, &spk33)?;
    let (root_key1, sending_chain_key, _) = hkdf_sha256(&dh_ratchet, &root_key0, b"ZaloRatchet")?;

    let state = SessionState {
        registration_id: bundle.registration_id,
        local_registration_id: our_reg_id,
        remote_identity_key: their_ik33,
        local_identity_key: our_ik.pub_key,
        pending_pre_key: Some(PendingPreKey {
            pre_key_id: bundle.pre_key_id,
            signed_pre_key_id: bundle.signed_pre_key_id,
            base_key: our_base_key.pub_key,
        }),
        index_info: IndexInfo {
            base_key: our_base_key.pub_key,
            base_key_type: BaseKeyType::Ours,
            remote_identity_key: their_ik33,
            closed: -1,
        },
        current_ratchet: CurrentRatchet {
            root_key: root_key1,
            ephemeral_key_pair: sending_ephemeral,
            last_remote_ephemeral_key: Some(spk33),
            previous_counter: 0,
        },
        sending_chain: Some(ChainState {
            chain_key: sending_chain_key,
            counter: 0,
            message_keys: BTreeMap::new(),
        }),
        receiving_chains: Vec::new(),
    };

    Ok(SessionRecord {
        active_session: Some(state),
        previous_sessions: Vec::new(),
    })
}

/// Encrypts `plaintext` with the active Signal session, returning `(wire_type, full_wire_bytes, remote_registration_id)`.
pub fn encrypt_message(
    record: &mut SessionRecord,
    plaintext: &[u8],
    our_ik: &EcKeyPair,
    our_reg_id: u32,
) -> Result<(u8, Vec<u8>, u32)> {
    let session = record
        .active_session
        .as_mut()
        .ok_or_else(|| ZaloError::Crypto("No open Signal session for encryption".into()))?;

    if session.sending_chain.is_none() {
        let remote_eph = session
            .current_ratchet
            .last_remote_ephemeral_key
            .ok_or_else(|| ZaloError::Crypto("Missing remote ephemeral key for ratchet".into()))?;
        let next_eph = generate_random_key_pair();
        let dh = x25519_dh(&next_eph.priv_key, &remote_eph)?;
        let (new_rk, new_ck, _) =
            hkdf_sha256(&dh, &session.current_ratchet.root_key, b"ZaloRatchet")?;
        session.current_ratchet.root_key = new_rk;
        session.current_ratchet.ephemeral_key_pair = next_eph;
        session.sending_chain = Some(ChainState {
            chain_key: new_ck,
            counter: 0,
            message_keys: BTreeMap::new(),
        });
    }

    let chain = session
        .sending_chain
        .as_mut()
        .ok_or_else(|| ZaloError::Crypto("Missing sending chain".into()))?;
    let counter = chain.counter;
    let mk = hmac_sha256(&chain.chain_key, &[0x01])?;
    let next_ck = hmac_sha256(&chain.chain_key, &[0x02])?;
    chain.chain_key = next_ck;
    chain.counter = counter
        .checked_add(1)
        .ok_or_else(|| ZaloError::Crypto("Sending chain counter overflow".into()))?;

    let (enc_key, mac_key, iv_full) = hkdf_sha256(&mk, &[0u8; 32], b"ZaloMessageKeys")?;
    let iv: [u8; 16] = iv_full[..16]
        .try_into()
        .map_err(|_| ZaloError::Crypto("Invalid IV slice".into()))?;
    let ciphertext = Aes256CbcEnc::new(&enc_key.into(), &iv.into())
        .encrypt_padded_vec_mut::<Pkcs7>(plaintext);

    let whisper = WhisperMessage {
        ephemeral_key: session.current_ratchet.ephemeral_key_pair.pub_key,
        counter,
        previous_counter: session.current_ratchet.previous_counter,
        ciphertext,
    };
    let proto_whisper = encode_whisper_message(&whisper);
    let mac = compute_signal_mac(
        &mac_key,
        &our_ik.pub_key,
        &session.remote_identity_key,
        &proto_whisper,
    )?;

    let mut inner = Vec::with_capacity(1 + proto_whisper.len() + MAC_LEN);
    inner.push(SIGNAL_VERSION_BYTE);
    inner.extend_from_slice(&proto_whisper);
    inner.extend_from_slice(&mac);

    if let Some(ref ppk) = session.pending_pre_key {
        let prekey = PreKeyWhisperMessage {
            registration_id: our_reg_id,
            pre_key_id: ppk.pre_key_id,
            signed_pre_key_id: ppk.signed_pre_key_id,
            base_key: ppk.base_key,
            identity_key: our_ik.pub_key,
            message: inner,
        };
        let proto_prekey = encode_prekey_whisper_message(&prekey);
        let mut wire = Vec::with_capacity(2 + proto_prekey.len());
        wire.push(WIRE_TYPE_PREKEY);
        wire.push(SIGNAL_VERSION_BYTE);
        wire.extend_from_slice(&proto_prekey);
        Ok((WIRE_TYPE_PREKEY, wire, session.registration_id))
    } else {
        let mut wire = Vec::with_capacity(1 + inner.len());
        wire.push(WIRE_TYPE_WHISPER);
        wire.extend_from_slice(&inner);
        Ok((WIRE_TYPE_WHISPER, wire, session.registration_id))
    }
}

/// Encrypts `plaintext` and returns `(wire_type, wire_b64, remote_registration_id)`.
pub fn encrypt_message_b64(
    record: &mut SessionRecord,
    plaintext: &[u8],
    our_ik: &EcKeyPair,
    our_reg_id: u32,
) -> Result<(u8, String, u32)> {
    let (wt, bytes, reg_id) = encrypt_message(record, plaintext, our_ik, our_reg_id)?;
    Ok((wt, encode_wire_b64(&bytes), reg_id))
}

/// Decrypts an incoming full-wire Signal message (`WIRE_TYPE_PREKEY` or `WIRE_TYPE_WHISPER`).
pub fn decrypt_message<FSpk, FOpk>(
    record: &mut SessionRecord,
    full_wire_bytes: &[u8],
    our_ik: &EcKeyPair,
    mut lookup_spk: FSpk,
    mut lookup_opk: FOpk,
) -> Result<DecryptOutcome>
where
    FSpk: FnMut(u32) -> Option<EcKeyPair>,
    FOpk: FnMut(u32) -> Option<EcKeyPair>,
{
    let Some(&outer_type) = full_wire_bytes.first() else {
        return Err(ZaloError::Crypto("Empty Signal wire payload".into()));
    };

    match outer_type {
        WIRE_TYPE_PREKEY => {
            if full_wire_bytes.len() < 2 || full_wire_bytes[1] != SIGNAL_VERSION_BYTE {
                return Err(ZaloError::Crypto(
                    "Invalid PreKeyWhisperMessage version header".into(),
                ));
            }
            let prekey = decode_prekey_whisper_message(&full_wire_bytes[2..])?;

            if let Some(ref active) = record.active_session
                && active.index_info.base_key == prekey.base_key
            {
                let mut candidate = active.clone();
                let plaintext = decrypt_whisper_inner(&mut candidate, &prekey.message, our_ik)?;
                let remote_ik = candidate.remote_identity_key;
                let remote_reg = candidate.registration_id;
                record.active_session = Some(candidate);
                return Ok(DecryptOutcome {
                    plaintext,
                    wire_type: WIRE_TYPE_PREKEY,
                    consumed_pre_key_id: None,
                    remote_identity_key: remote_ik,
                    remote_registration_id: remote_reg,
                });
            }

            if let Some(idx) = record
                .previous_sessions
                .iter()
                .position(|s| s.index_info.base_key == prekey.base_key)
            {
                let mut candidate = record.previous_sessions[idx].clone();
                let plaintext = decrypt_whisper_inner(&mut candidate, &prekey.message, our_ik)?;
                let remote_ik = candidate.remote_identity_key;
                let remote_reg = candidate.registration_id;
                record.previous_sessions[idx] = candidate;
                return Ok(DecryptOutcome {
                    plaintext,
                    wire_type: WIRE_TYPE_PREKEY,
                    consumed_pre_key_id: None,
                    remote_identity_key: remote_ik,
                    remote_registration_id: remote_reg,
                });
            }

            let our_spk = lookup_spk(prekey.signed_pre_key_id).ok_or_else(|| {
                ZaloError::Crypto(format!(
                    "Missing signed pre-key id {}",
                    prekey.signed_pre_key_id
                ))
            })?;
            let our_opk = match prekey.pre_key_id {
                Some(opk_id) => Some(lookup_opk(opk_id).ok_or_else(|| {
                    ZaloError::Crypto(format!("Missing one-time pre-key id {opk_id}"))
                })?),
                None => None,
            };

            let mut new_session =
                init_responder_session(our_ik, &our_spk, our_opk.as_ref(), &prekey)?;
            let plaintext = decrypt_whisper_inner(&mut new_session, &prekey.message, our_ik)?;
            let remote_ik = new_session.remote_identity_key;
            let remote_reg = new_session.registration_id;

            let closed_ts = chrono::Utc::now().timestamp_millis();
            record.archive_active_session(closed_ts);
            record.active_session = Some(new_session);

            Ok(DecryptOutcome {
                plaintext,
                wire_type: WIRE_TYPE_PREKEY,
                consumed_pre_key_id: prekey.pre_key_id,
                remote_identity_key: remote_ik,
                remote_registration_id: remote_reg,
            })
        }
        WIRE_TYPE_WHISPER => {
            let inner = &full_wire_bytes[1..];
            let mut active_err: Option<ZaloError> = None;

            if let Some(ref active) = record.active_session {
                let mut candidate = active.clone();
                match decrypt_whisper_inner(&mut candidate, inner, our_ik) {
                    Ok(plaintext) => {
                        let remote_ik = candidate.remote_identity_key;
                        let remote_reg = candidate.registration_id;
                        record.active_session = Some(candidate);
                        return Ok(DecryptOutcome {
                            plaintext,
                            wire_type: WIRE_TYPE_WHISPER,
                            consumed_pre_key_id: None,
                            remote_identity_key: remote_ik,
                            remote_registration_id: remote_reg,
                        });
                    }
                    Err(e) => active_err = Some(e),
                }
            }

            for idx in 0..record.previous_sessions.len() {
                let mut candidate = record.previous_sessions[idx].clone();
                if let Ok(plaintext) = decrypt_whisper_inner(&mut candidate, inner, our_ik) {
                    let remote_ik = candidate.remote_identity_key;
                    let remote_reg = candidate.registration_id;
                    record.previous_sessions[idx] = candidate;
                    return Ok(DecryptOutcome {
                        plaintext,
                        wire_type: WIRE_TYPE_WHISPER,
                        consumed_pre_key_id: None,
                        remote_identity_key: remote_ik,
                        remote_registration_id: remote_reg,
                    });
                }
            }

            Err(active_err
                .unwrap_or_else(|| ZaloError::Crypto("No open Signal session to decrypt".into())))
        }
        other => Err(ZaloError::Crypto(format!(
            "Unsupported Signal wire type: {other}"
        ))),
    }
}

/// Decrypts a Base64-encoded full-wire Signal message.
pub fn decrypt_message_b64<FSpk, FOpk>(
    record: &mut SessionRecord,
    wire_b64: &str,
    our_ik: &EcKeyPair,
    lookup_spk: FSpk,
    lookup_opk: FOpk,
) -> Result<DecryptOutcome>
where
    FSpk: FnMut(u32) -> Option<EcKeyPair>,
    FOpk: FnMut(u32) -> Option<EcKeyPair>,
{
    let raw = decode_wire_b64(wire_b64)?;
    decrypt_message(record, &raw, our_ik, lookup_spk, lookup_opk)
}

/// Encrypts a media buffer with `e2esession` algorithm 1 (`AES-256-GCM`, 32B key + 12B IV + 16B tag).
///
/// The returned ciphertext contains no appended tag; `session_b64 = base64(key || iv || tag)`.
pub fn encrypt_media_linear(plain: &[u8]) -> Result<(Vec<u8>, String)> {
    let mut key = [0u8; 32];
    let mut iv = [0u8; 12];
    let mut rng = rand::thread_rng();
    rng.fill_bytes(&mut key);
    rng.fill_bytes(&mut iv);

    let cipher = Aes256Gcm::new_from_slice(&key)
        .map_err(|e| ZaloError::Crypto(format!("AES-256-GCM init error: {e}")))?;
    let mut buf = plain.to_vec();
    let tag = cipher
        .encrypt_in_place_detached((&iv).into(), b"", &mut buf)
        .map_err(|e| ZaloError::Crypto(format!("AES-256-GCM encrypt error: {e}")))?;

    let mut session = Vec::with_capacity(60);
    session.extend_from_slice(&key);
    session.extend_from_slice(&iv);
    session.extend_from_slice(&tag);
    Ok((buf, STANDARD.encode(session)))
}

/// Decrypts a media buffer produced by [`encrypt_media_linear`] (`version=1`).
pub fn decrypt_media_linear(cipher: &[u8], session_b64: &str) -> Result<Vec<u8>> {
    let raw = STANDARD
        .decode(session_b64.trim())
        .map_err(|e| ZaloError::Crypto(format!("Invalid e2esession base64: {e}")))?;
    if raw.len() != 60 {
        return Err(ZaloError::Crypto(format!(
            "Invalid linear e2esession length: {} (expected 60)",
            raw.len()
        )));
    }
    let key = &raw[0..32];
    let iv = &raw[32..44];
    let tag = &raw[44..60];

    let aes = Aes256Gcm::new_from_slice(key)
        .map_err(|e| ZaloError::Crypto(format!("AES-256-GCM key error: {e}")))?;
    let mut buf = cipher.to_vec();
    aes.decrypt_in_place_detached(iv.into(), b"", &mut buf, tag.into())
        .map_err(|_| ZaloError::Crypto("AES-256-GCM media authentication failed".into()))?;
    Ok(buf)
}

/// Encrypts a media buffer with `e2esession` algorithm 2 (`AES-256-CTR` per 4096-byte block).
///
/// Each full 4096-byte block resets the counter to `iv = rand12 || [0,0,0,0]`, and any trailing
/// `< 4096`-byte remainder is copied verbatim without encryption. `session_b64 = base64(key || iv)`.
pub fn encrypt_media_block_ctr(plain: &[u8]) -> Result<(Vec<u8>, String)> {
    let mut key = [0u8; 32];
    let mut iv = [0u8; 16];
    let mut rng = rand::thread_rng();
    rng.fill_bytes(&mut key);
    rng.fill_bytes(&mut iv[..12]);

    let out = apply_block_ctr(plain, &key, &iv);
    let mut session = Vec::with_capacity(48);
    session.extend_from_slice(&key);
    session.extend_from_slice(&iv);
    Ok((out, STANDARD.encode(session)))
}

/// Decrypts a media buffer produced by [`encrypt_media_block_ctr`] (`version=2`).
pub fn decrypt_media_block_ctr(cipher: &[u8], session_b64: &str) -> Result<Vec<u8>> {
    let raw = STANDARD
        .decode(session_b64.trim())
        .map_err(|e| ZaloError::Crypto(format!("Invalid e2esession base64: {e}")))?;
    if raw.len() != 48 {
        return Err(ZaloError::Crypto(format!(
            "Invalid block-CTR e2esession length: {} (expected 48)",
            raw.len()
        )));
    }
    let key: [u8; 32] = raw[0..32]
        .try_into()
        .map_err(|_| ZaloError::Crypto("Invalid CTR key slice".into()))?;
    let iv: [u8; 16] = raw[32..48]
        .try_into()
        .map_err(|_| ZaloError::Crypto("Invalid CTR IV slice".into()))?;
    Ok(apply_block_ctr(cipher, &key, &iv))
}

fn split_url_parts(url_str: &str) -> (&str, Option<&str>, Option<&str>) {
    let (before_frag, fragment) = match url_str.split_once('#') {
        Some((before, frag)) => (before, Some(frag)),
        None => (url_str, None),
    };
    let (base, query) = match before_frag.split_once('?') {
        Some((b, q)) => (b, Some(q)),
        None => (before_frag, None),
    };
    (base, query, fragment)
}

fn query_segment_key(segment: &str) -> &str {
    segment.split_once('=').map_or(segment, |(k, _)| k)
}

fn has_e2esession_segment(query: Option<&str>) -> bool {
    query.is_some_and(|q| {
        q.split('&')
            .any(|seg| !seg.is_empty() && query_segment_key(seg) == "e2esession")
    })
}

fn collect_non_e2e_segments(query: Option<&str>, strip_version: bool) -> Vec<String> {
    let Some(q) = query else {
        return Vec::new();
    };
    q.split('&')
        .filter(|seg| {
            if seg.is_empty() {
                return false;
            }
            let key = query_segment_key(seg);
            key != "e2esession" && !(strip_version && key == "version")
        })
        .map(str::to_string)
        .collect()
}

fn assemble_url_parts(base: &str, segments: &[String], fragment: Option<&str>) -> String {
    let mut out = String::from(base);
    if !segments.is_empty() {
        out.push('?');
        out.push_str(&segments.join("&"));
    }
    if let Some(frag) = fragment {
        out.push('#');
        out.push_str(frag);
    }
    out
}

/// Extracts `(e2esession, algo_version)` query parameters from a media URL.
///
/// Preserves raw Base64 characters (`+`, `/`, `=`) verbatim when unencoded, and percent-decodes
/// only the `e2esession` segment when it contains `%`. Defaults `algo_version` to
/// [`E2EE_MEDIA_ALGO_LINEAR`] (`1`) if `version` is omitted.
pub fn extract_e2esession_params(url_str: &str) -> Option<(String, u8)> {
    let (_, query, _) = split_url_parts(url_str);
    let query = query?;
    let mut session: Option<String> = None;
    let mut version: u8 = E2EE_MEDIA_ALGO_LINEAR;
    for seg in query.split('&') {
        if let Some((k, v)) = seg.split_once('=') {
            if k == "e2esession" && !v.is_empty() {
                let decoded = if v.contains('%') {
                    percent_decode_str(v).decode_utf8_lossy().into_owned()
                } else {
                    v.to_string()
                };
                if !decoded.is_empty() {
                    session = Some(decoded);
                }
            } else if k == "version"
                && let Ok(parsed_ver) = v.parse::<u8>()
            {
                version = parsed_ver;
            }
        }
    }
    session.map(|s| (s, version))
}

/// Removes `e2esession` (and paired `version` when `e2esession` is present) query parameters from
/// `url_str`, preserving raw query segments and any `#fragment`.
pub fn strip_e2esession_from_url(url_str: &str) -> String {
    let (base, query, fragment) = split_url_parts(url_str);
    let strip_version = has_e2esession_segment(query);
    let kept = collect_non_e2e_segments(query, strip_version);
    assemble_url_parts(base, &kept, fragment)
}

/// Attaches `e2esession` (and `version` when `algo_version > 1`) query parameters to `url_str`
/// without percent-encoding Base64 characters, preserving existing query parameters and `#fragment`.
/// Returns an empty string immediately when `url_str` is empty or whitespace-only.
pub fn attach_e2esession_to_url(url_str: &str, session_b64: &str, algo_version: u8) -> String {
    if url_str.trim().is_empty() {
        return String::new();
    }
    let (base, query, fragment) = split_url_parts(url_str);
    let mut segments = collect_non_e2e_segments(query, true);
    segments.push(format!("e2esession={session_b64}"));
    if algo_version > E2EE_MEDIA_ALGO_LINEAR {
        segments.push(format!("version={algo_version}"));
    }
    assemble_url_parts(base, &segments, fragment)
}

/// Decrypts downloaded media bytes using `e2esession` and `version` embedded in `url_str`.
pub fn decrypt_media_by_url(url_str: &str, encrypted_bytes: &[u8]) -> Result<Vec<u8>> {
    let (session_b64, version) = extract_e2esession_params(url_str).ok_or_else(|| {
        ZaloError::InvalidArgument("Missing e2esession query parameter in media URL".into())
    })?;
    match version {
        E2EE_MEDIA_ALGO_LINEAR => decrypt_media_linear(encrypted_bytes, &session_b64),
        E2EE_MEDIA_ALGO_BLOCK_CTR => decrypt_media_block_ctr(encrypted_bytes, &session_b64),
        other => Err(ZaloError::Crypto(format!(
            "Unsupported e2esession algorithm version: {other}"
        ))),
    }
}

fn apply_block_ctr(data: &[u8], key: &[u8; 32], iv: &[u8; 16]) -> Vec<u8> {
    let mut out = data.to_vec();
    for chunk in out.chunks_mut(BLOCK_CTR_CHUNK_SIZE) {
        if chunk.len() == BLOCK_CTR_CHUNK_SIZE {
            let mut cipher = Aes256Ctr::new(key.into(), iv.into());
            cipher.apply_keystream(chunk);
        }
    }
    out
}

fn init_responder_session(
    our_ik: &EcKeyPair,
    our_spk: &EcKeyPair,
    our_opk: Option<&EcKeyPair>,
    prekey: &PreKeyWhisperMessage,
) -> Result<SessionState> {
    let dh1 = x25519_dh(&our_spk.priv_key, &prekey.identity_key)?;
    let dh2 = x25519_dh(&our_ik.priv_key, &prekey.base_key)?;
    let dh3 = x25519_dh(&our_spk.priv_key, &prekey.base_key)?;

    let mut master = Vec::with_capacity(if our_opk.is_some() { 160 } else { 128 });
    master.extend_from_slice(&[0xFFu8; 32]);
    master.extend_from_slice(&dh1);
    master.extend_from_slice(&dh2);
    master.extend_from_slice(&dh3);
    if let Some(opk) = our_opk {
        let dh4 = x25519_dh(&opk.priv_key, &prekey.base_key)?;
        master.extend_from_slice(&dh4);
    }

    let (root_key0, _, _) = hkdf_sha256(&master, &[0u8; 32], b"ZaloText")?;

    Ok(SessionState {
        registration_id: prekey.registration_id,
        local_registration_id: 0,
        remote_identity_key: prekey.identity_key,
        local_identity_key: our_ik.pub_key,
        pending_pre_key: None,
        index_info: IndexInfo {
            base_key: prekey.base_key,
            base_key_type: BaseKeyType::Theirs,
            remote_identity_key: prekey.identity_key,
            closed: -1,
        },
        current_ratchet: CurrentRatchet {
            root_key: root_key0,
            ephemeral_key_pair: our_spk.clone(),
            last_remote_ephemeral_key: None,
            previous_counter: 0,
        },
        sending_chain: None,
        receiving_chains: Vec::new(),
    })
}

fn decrypt_whisper_inner(
    session: &mut SessionState,
    inner: &[u8],
    our_ik: &EcKeyPair,
) -> Result<Vec<u8>> {
    if inner.len() < 1 + MAC_LEN {
        return Err(ZaloError::Crypto("Whisper wire payload too short".into()));
    }
    if inner[0] != SIGNAL_VERSION_BYTE {
        return Err(ZaloError::Crypto(format!(
            "Unsupported Signal version byte: 0x{:02x}",
            inner[0]
        )));
    }

    let body_end = inner.len() - MAC_LEN;
    let proto_whisper = &inner[1..body_end];
    let wire_mac = &inner[body_end..];
    let whisper = decode_whisper_message(proto_whisper)?;

    let chain_idx = match session
        .receiving_chains
        .iter()
        .position(|rc| rc.ephemeral_key == whisper.ephemeral_key)
    {
        Some(idx) => idx,
        None => step_receiving_ratchet(session, &whisper.ephemeral_key)?,
    };

    let mk = advance_or_lookup_message_key(&mut session.receiving_chains[chain_idx].chain, whisper.counter)?;
    let (enc_key, mac_key, iv_full) = hkdf_sha256(&mk, &[0u8; 32], b"ZaloMessageKeys")?;

    verify_signal_mac(
        &mac_key,
        &session.remote_identity_key,
        &our_ik.pub_key,
        proto_whisper,
        wire_mac,
    )?;

    let iv: [u8; 16] = iv_full[..16]
        .try_into()
        .map_err(|_| ZaloError::Crypto("Invalid IV slice".into()))?;
    let plaintext = Aes256CbcDec::new(&enc_key.into(), &iv.into())
        .decrypt_padded_vec_mut::<Pkcs7>(&whisper.ciphertext)
        .map_err(|e| ZaloError::Crypto(format!("AES-256-CBC Signal decrypt failed: {e}")))?;

    session.pending_pre_key = None;
    Ok(plaintext)
}

fn step_receiving_ratchet(session: &mut SessionState, their_ephemeral: &[u8; 33]) -> Result<usize> {
    if let Some(old_send) = session.sending_chain.take() {
        session.current_ratchet.previous_counter = old_send.counter;
    }

    let dh_recv = x25519_dh(
        &session.current_ratchet.ephemeral_key_pair.priv_key,
        their_ephemeral,
    )?;
    let (rk_recv, recv_ck, _) =
        hkdf_sha256(&dh_recv, &session.current_ratchet.root_key, b"ZaloRatchet")?;

    session.receiving_chains.push(ReceivingChain {
        ephemeral_key: *their_ephemeral,
        chain: ChainState {
            chain_key: recv_ck,
            counter: 0,
            message_keys: BTreeMap::new(),
        },
    });
    if session.receiving_chains.len() > MAX_RECEIVING_CHAINS {
        session.receiving_chains.remove(0);
    }

    let next_eph = generate_random_key_pair();
    let dh_send = x25519_dh(&next_eph.priv_key, their_ephemeral)?;
    let (rk_send, send_ck, _) = hkdf_sha256(&dh_send, &rk_recv, b"ZaloRatchet")?;

    session.current_ratchet.root_key = rk_send;
    session.current_ratchet.ephemeral_key_pair = next_eph;
    session.current_ratchet.last_remote_ephemeral_key = Some(*their_ephemeral);
    session.sending_chain = Some(ChainState {
        chain_key: send_ck,
        counter: 0,
        message_keys: BTreeMap::new(),
    });

    Ok(session.receiving_chains.len() - 1)
}

fn advance_or_lookup_message_key(chain: &mut ChainState, target_counter: u32) -> Result<[u8; 32]> {
    if target_counter < chain.counter {
        return chain.message_keys.remove(&target_counter).ok_or_else(|| {
            ZaloError::Crypto(format!(
                "Message key for counter {target_counter} already consumed or missing"
            ))
        });
    }

    let delta = target_counter - chain.counter;
    if delta as usize > MAX_MESSAGE_KEYS {
        return Err(ZaloError::Crypto(format!(
            "Skipped {delta} messages exceeds MAX_MESSAGE_KEYS ({MAX_MESSAGE_KEYS})"
        )));
    }

    while chain.counter < target_counter {
        let mk = hmac_sha256(&chain.chain_key, &[0x01])?;
        let next_ck = hmac_sha256(&chain.chain_key, &[0x02])?;
        chain.message_keys.insert(chain.counter, mk);
        chain.chain_key = next_ck;
        chain.counter += 1;
    }

    while chain.message_keys.len() > MAX_MESSAGE_KEYS {
        if let Some(&oldest_key) = chain.message_keys.keys().next() {
            chain.message_keys.remove(&oldest_key);
        } else {
            break;
        }
    }

    let mk = hmac_sha256(&chain.chain_key, &[0x01])?;
    let next_ck = hmac_sha256(&chain.chain_key, &[0x02])?;
    chain.chain_key = next_ck;
    chain.counter = target_counter
        .checked_add(1)
        .ok_or_else(|| ZaloError::Crypto("Receiving chain counter overflow".into()))?;
    Ok(mk)
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Result<[u8; 32]> {
    let mut mac = <HmacSha256 as hmac::Mac>::new_from_slice(key)
        .map_err(|e| ZaloError::Crypto(format!("HMAC-SHA256 init error: {e}")))?;
    mac.update(data);
    Ok(mac.finalize().into_bytes().into())
}

fn hmac_sha256_chunks(key: &[u8], chunks: &[&[u8]]) -> Result<[u8; 32]> {
    let mut mac = <HmacSha256 as hmac::Mac>::new_from_slice(key)
        .map_err(|e| ZaloError::Crypto(format!("HMAC-SHA256 init error: {e}")))?;
    for chunk in chunks {
        mac.update(chunk);
    }
    Ok(mac.finalize().into_bytes().into())
}

fn compute_signal_mac(
    mac_key: &[u8; 32],
    sender_ik33: &[u8; 33],
    receiver_ik33: &[u8; 33],
    proto_whisper: &[u8],
) -> Result<[u8; MAC_LEN]> {
    let full = hmac_sha256_chunks(
        mac_key,
        &[
            sender_ik33,
            receiver_ik33,
            &[SIGNAL_VERSION_BYTE],
            proto_whisper,
        ],
    )?;
    let mut out = [0u8; MAC_LEN];
    out.copy_from_slice(&full[..MAC_LEN]);
    Ok(out)
}

fn verify_signal_mac(
    mac_key: &[u8; 32],
    sender_ik33: &[u8; 33],
    receiver_ik33: &[u8; 33],
    proto_whisper: &[u8],
    wire_mac: &[u8],
) -> Result<()> {
    let expected = compute_signal_mac(mac_key, sender_ik33, receiver_ik33, proto_whisper)?;
    let mut diff = 0u8;
    for (a, b) in expected.iter().zip(wire_mac.iter()) {
        diff |= a ^ b;
    }
    if wire_mac.len() != MAC_LEN || diff != 0 {
        return Err(ZaloError::Crypto(
            "Signal message MAC verification failed".into(),
        ));
    }
    Ok(())
}

fn write_varint(buf: &mut Vec<u8>, mut val: u64) {
    loop {
        let byte = (val & 0x7F) as u8;
        val >>= 7;
        if val == 0 {
            buf.push(byte);
            break;
        } else {
            buf.push(byte | 0x80);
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

fn read_varint(data: &[u8], pos: &mut usize) -> Result<u64> {
    let mut val = 0u64;
    let mut shift = 0u32;
    loop {
        if *pos >= data.len() {
            return Err(ZaloError::Crypto("Truncated protobuf varint".into()));
        }
        let b = data[*pos];
        *pos += 1;
        val |= u64::from(b & 0x7F) << shift;
        if (b & 0x80) == 0 {
            return Ok(val);
        }
        shift += 7;
        if shift >= 64 {
            return Err(ZaloError::Crypto("Protobuf varint overflow".into()));
        }
    }
}

fn read_len_delimited<'a>(data: &'a [u8], pos: &mut usize) -> Result<&'a [u8]> {
    let len = usize::try_from(read_varint(data, pos)?)
        .map_err(|_| ZaloError::Crypto("Protobuf length overflow".into()))?;
    let end = pos
        .checked_add(len)
        .ok_or_else(|| ZaloError::Crypto("Protobuf length overflow".into()))?;
    if end > data.len() {
        return Err(ZaloError::Crypto(
            "Truncated protobuf length-delimited field".into(),
        ));
    }
    let slice = &data[*pos..end];
    *pos = end;
    Ok(slice)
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
                .ok_or_else(|| ZaloError::Crypto("Truncated 64-bit protobuf field".into()))?;
            *pos = end;
        }
        2 => {
            let _ = read_len_delimited(data, pos)?;
        }
        5 => {
            let end = pos
                .checked_add(4)
                .filter(|&e| e <= data.len())
                .ok_or_else(|| ZaloError::Crypto("Truncated 32-bit protobuf field".into()))?;
            *pos = end;
        }
        other => {
            return Err(ZaloError::Crypto(format!(
                "Unsupported protobuf wire type: {other}"
            )));
        }
    }
    Ok(())
}

/// Decoded Signal `SenderKeyMessage` payload and its signed serialized wire bytes (`0x33 || proto || sig64`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SenderKeyMessage {
    pub id: u32,
    pub iteration: u32,
    pub ciphertext: Vec<u8>,
    pub serialized: Vec<u8>,
}

impl SenderKeyMessage {
    /// Encodes `SenderKeyMessage` fields into proto2 binary bytes (`id=1, iteration=2, ciphertext=3`).
    pub fn encode_proto(id: u32, iteration: u32, ciphertext: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(16 + ciphertext.len());
        write_proto_varint(&mut out, 1, u64::from(id));
        write_proto_varint(&mut out, 2, u64::from(iteration));
        write_proto_bytes(&mut out, 3, ciphertext);
        out
    }

    /// Serializes and signs a `SenderKeyMessage` (`0x33 || proto || sig64`) with `signing_key_priv`.
    pub fn serialize_signed(
        id: u32,
        iteration: u32,
        ciphertext: &[u8],
        signing_key_priv: &[u8; 32],
    ) -> Self {
        let proto = Self::encode_proto(id, iteration, ciphertext);
        let mut serialized = Vec::with_capacity(1 + proto.len() + SENDER_KEY_SIGNATURE_LEN);
        serialized.push(SIGNAL_VERSION_BYTE);
        serialized.extend_from_slice(&proto);

        let mut random64 = [0u8; 64];
        rand::thread_rng().fill_bytes(&mut random64);
        let sig = xeddsa_sign(signing_key_priv, &serialized, &random64);
        serialized.extend_from_slice(&sig);

        Self {
            id,
            iteration,
            ciphertext: ciphertext.to_vec(),
            serialized,
        }
    }

    /// Decodes a signed `SenderKeyMessage` from `0x33 || proto || sig64` bytes.
    pub fn decode(serialized: &[u8]) -> Result<Self> {
        if serialized.len() < 1 + SENDER_KEY_SIGNATURE_LEN {
            return Err(ZaloError::Crypto(
                "SenderKeyMessage wire payload too short".into(),
            ));
        }
        if serialized[0] != SIGNAL_VERSION_BYTE {
            return Err(ZaloError::Crypto(format!(
                "Unsupported SenderKeyMessage version byte: 0x{:02x}",
                serialized[0]
            )));
        }

        let proto = &serialized[1..serialized.len() - SENDER_KEY_SIGNATURE_LEN];
        let mut pos = 0;
        let mut id: u32 = 0;
        let mut iteration: u32 = 0;
        let mut ciphertext: Option<Vec<u8>> = None;

        while pos < proto.len() {
            let tag = read_varint(proto, &mut pos)?;
            let field_num = tag >> 3;
            let wire_type = tag & 0x07;
            match (field_num, wire_type) {
                (1, 0) => {
                    id = u32::try_from(read_varint(proto, &mut pos)?)
                        .map_err(|_| ZaloError::Crypto("SenderKeyMessage id overflow".into()))?;
                }
                (2, 0) => {
                    iteration = u32::try_from(read_varint(proto, &mut pos)?).map_err(|_| {
                        ZaloError::Crypto("SenderKeyMessage iteration overflow".into())
                    })?;
                }
                (3, 2) => {
                    ciphertext = Some(read_len_delimited(proto, &mut pos)?.to_vec());
                }
                (_, wt) => skip_proto_field(proto, &mut pos, wt)?,
            }
        }

        Ok(Self {
            id,
            iteration,
            ciphertext: ciphertext
                .ok_or_else(|| ZaloError::Crypto("SenderKeyMessage missing ciphertext".into()))?,
            serialized: serialized.to_vec(),
        })
    }

    /// Verifies the trailing 64-byte XEdDSA signature over `0x33 || proto`.
    pub fn verify_signature(&self, signing_key_pub: &[u8]) -> Result<()> {
        if self.serialized.len() < 1 + SENDER_KEY_SIGNATURE_LEN {
            return Err(ZaloError::Crypto(
                "SenderKeyMessage wire payload too short for signature".into(),
            ));
        }
        let body_end = self.serialized.len() - SENDER_KEY_SIGNATURE_LEN;
        let signed_body = &self.serialized[..body_end];
        let sig: [u8; SENDER_KEY_SIGNATURE_LEN] = self.serialized[body_end..]
            .try_into()
            .map_err(|_| ZaloError::Crypto("Invalid SenderKeyMessage signature length".into()))?;
        if !xeddsa_verify(signing_key_pub, signed_body, &sig) {
            return Err(ZaloError::Crypto(
                "SenderKeyMessage XEdDSA signature verification failed".into(),
            ));
        }
        Ok(())
    }
}

/// Decoded Signal `SenderKeyDistributionMessage` and its serialized wire bytes (`0x33 || proto`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SenderKeyDistributionMessage {
    pub id: u32,
    pub iteration: u32,
    pub chain_key: [u8; 32],
    pub signing_key_pub: [u8; 32],
    pub serialized: Vec<u8>,
}

impl SenderKeyDistributionMessage {
    /// Encodes a `SenderKeyDistributionMessage` into `0x33 || proto` with a 33-byte `0x05`-prefixed signing key.
    pub fn encode(
        id: u32,
        iteration: u32,
        chain_key: [u8; 32],
        signing_key_pub: [u8; 32],
    ) -> Self {
        let mut signing_pub33 = [0u8; 33];
        signing_pub33[0] = SIGNAL_KEY_TYPE;
        signing_pub33[1..33].copy_from_slice(&signing_key_pub);

        let mut serialized = Vec::with_capacity(80);
        serialized.push(SIGNAL_VERSION_BYTE);
        write_proto_varint(&mut serialized, 1, u64::from(id));
        write_proto_varint(&mut serialized, 2, u64::from(iteration));
        write_proto_bytes(&mut serialized, 3, &chain_key);
        write_proto_bytes(&mut serialized, 4, &signing_pub33);

        Self {
            id,
            iteration,
            chain_key,
            signing_key_pub,
            serialized,
        }
    }

    /// Decodes a `SenderKeyDistributionMessage` from `0x33 || proto` bytes.
    pub fn decode(serialized: &[u8]) -> Result<Self> {
        if serialized.is_empty() {
            return Err(ZaloError::Crypto(
                "Empty SenderKeyDistributionMessage payload".into(),
            ));
        }
        if serialized[0] != SIGNAL_VERSION_BYTE {
            return Err(ZaloError::Crypto(format!(
                "Unsupported SenderKeyDistributionMessage version byte: 0x{:02x}",
                serialized[0]
            )));
        }

        let proto = &serialized[1..];
        let mut pos = 0;
        let mut id: u32 = 0;
        let mut iteration: u32 = 0;
        let mut chain_key: Option<[u8; 32]> = None;
        let mut signing_key_pub: Option<[u8; 32]> = None;

        while pos < proto.len() {
            let tag = read_varint(proto, &mut pos)?;
            let field_num = tag >> 3;
            let wire_type = tag & 0x07;
            match (field_num, wire_type) {
                (1, 0) => {
                    id = u32::try_from(read_varint(proto, &mut pos)?).map_err(|_| {
                        ZaloError::Crypto("SenderKeyDistributionMessage id overflow".into())
                    })?;
                }
                (2, 0) => {
                    iteration = u32::try_from(read_varint(proto, &mut pos)?).map_err(|_| {
                        ZaloError::Crypto("SenderKeyDistributionMessage iteration overflow".into())
                    })?;
                }
                (3, 2) => {
                    let bytes = read_len_delimited(proto, &mut pos)?;
                    let ck: [u8; 32] = bytes.try_into().map_err(|_| {
                        ZaloError::Crypto(format!(
                            "Invalid SenderKeyDistributionMessage chain_key length: {} (expected 32)",
                            bytes.len()
                        ))
                    })?;
                    chain_key = Some(ck);
                }
                (4, 2) => {
                    let bytes = read_len_delimited(proto, &mut pos)?;
                    signing_key_pub = Some(parse_curve25519_public_key(bytes)?);
                }
                (_, wt) => skip_proto_field(proto, &mut pos, wt)?,
            }
        }

        Ok(Self {
            id,
            iteration,
            chain_key: chain_key.ok_or_else(|| {
                ZaloError::Crypto("SenderKeyDistributionMessage missing chain_key".into())
            })?,
            signing_key_pub: signing_key_pub.ok_or_else(|| {
                ZaloError::Crypto("SenderKeyDistributionMessage missing signing_key".into())
            })?,
            serialized: serialized.to_vec(),
        })
    }
}

/// Cached out-of-order Sender Key message seed indexed by chain iteration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SenderMessageKeyState {
    pub iteration: u32,
    pub seed: [u8; 32],
}

/// Single Sender Key chain and Curve25519 signing state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SenderKeyState {
    pub key_id: u32,
    pub iteration: u32,
    pub chain_key: [u8; 32],
    pub signing_key_pub: [u8; 32],
    pub signing_key_priv: Option<[u8; 32]>,
    #[serde(default)]
    pub message_keys: Vec<SenderMessageKeyState>,
}

/// Persistent Sender Key record holding up to [`SENDER_KEY_MAX_STATES`] key states.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SenderKeyRecord {
    #[serde(default)]
    pub states: Vec<SenderKeyState>,
}

impl SenderKeyRecord {
    /// Creates an empty [`SenderKeyRecord`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns `true` when no Sender Key states are stored.
    pub fn is_empty(&self) -> bool {
        self.states.is_empty()
    }

    /// Prepends a received Sender Key state (keeping an existing local signing state at index 0),
    /// deduping matching unused remote `(key_id, iteration)` states and pruning beyond
    /// [`SENDER_KEY_MAX_STATES`].
    pub fn add_sender_key_state(
        &mut self,
        key_id: u32,
        iteration: u32,
        chain_key: [u8; 32],
        signing_key_pub: [u8; 32],
    ) {
        self.states.retain(|s| {
            !(s.signing_key_priv.is_none()
                && s.key_id == key_id
                && s.iteration == iteration
                && s.message_keys.is_empty())
        });
        let insert_idx = if self
            .states
            .first()
            .is_some_and(|s| s.signing_key_priv.is_some())
        {
            1
        } else {
            0
        };
        self.states.insert(
            insert_idx,
            SenderKeyState {
                key_id,
                iteration,
                chain_key,
                signing_key_pub,
                signing_key_priv: None,
                message_keys: Vec::new(),
            },
        );
        if self.states.len() > SENDER_KEY_MAX_STATES {
            self.states.truncate(SENDER_KEY_MAX_STATES);
        }
    }

    /// Replaces all stored states with a single Sender Key state.
    pub fn set_sender_key_state(
        &mut self,
        key_id: u32,
        iteration: u32,
        chain_key: [u8; 32],
        signing_key_pub: [u8; 32],
        signing_key_priv: Option<[u8; 32]>,
    ) {
        self.states = vec![SenderKeyState {
            key_id,
            iteration,
            chain_key,
            signing_key_pub,
            signing_key_priv,
            message_keys: Vec::new(),
        }];
    }

    /// Serializes this record as compact JSON.
    pub fn to_json_string(&self) -> Result<String> {
        Ok(serde_json::to_string(self)?)
    }

    /// Deserializes a record from JSON.
    pub fn from_json_str(json: &str) -> Result<Self> {
        Ok(serde_json::from_str(json)?)
    }
}

/// Derives `(iv, aes256_key)` from a 32-byte Sender Key message seed via HKDF-SHA256 (`"ZaloGroup"`).
pub fn derive_sender_message_iv_and_key(
    seed: &[u8; 32],
) -> std::result::Result<([u8; 16], [u8; 32]), SignalError> {
    let (t1, t2, _) = hkdf_sha256(seed, &[0u8; 32], SENDER_KEY_KDF_INFO)?;
    let mut iv = [0u8; 16];
    iv.copy_from_slice(&t1[..16]);
    let mut key = [0u8; 32];
    key[..16].copy_from_slice(&t1[16..32]);
    key[16..32].copy_from_slice(&t2[..16]);
    Ok((iv, key))
}

/// Advances a Sender Key chain by one step, returning `(message_seed, next_chain_key)`.
pub fn sender_chain_step(chain_key: &[u8; 32]) -> ([u8; 32], [u8; 32]) {
    let mut msg_mac =
        <HmacSha256 as hmac::Mac>::new_from_slice(chain_key).expect("HMAC accepts 32-byte key");
    msg_mac.update(&[0x01]);
    let msg_seed: [u8; 32] = msg_mac.finalize().into_bytes().into();

    let mut chain_mac =
        <HmacSha256 as hmac::Mac>::new_from_slice(chain_key).expect("HMAC accepts 32-byte key");
    chain_mac.update(&[0x02]);
    let next_chain_key: [u8; 32] = chain_mac.finalize().into_bytes().into();

    (msg_seed, next_chain_key)
}

/// Creates a Sender Key sending state if `record` is empty or lacks a private signing key,
/// returning the current [`SenderKeyDistributionMessage`].
pub fn create_sender_key_session<R: CryptoRng + RngCore>(
    rng: &mut R,
    record: &mut SenderKeyRecord,
) -> SenderKeyDistributionMessage {
    if let Some(state) = record.states.first()
        && state.signing_key_priv.is_some()
    {
        return SenderKeyDistributionMessage::encode(
            state.key_id,
            state.iteration,
            state.chain_key,
            state.signing_key_pub,
        );
    }
    reset_sender_key_session(rng, record)
}

/// Rotates `record` to a fresh Sender Key state (`iteration = 0`) and returns its [`SenderKeyDistributionMessage`].
pub fn reset_sender_key_session<R: CryptoRng + RngCore>(
    rng: &mut R,
    record: &mut SenderKeyRecord,
) -> SenderKeyDistributionMessage {
    let key_id = u32::from(rng.r#gen::<u16>());
    let mut chain_key = [0u8; 32];
    rng.fill_bytes(&mut chain_key);

    let mut raw_priv = [0u8; 32];
    rng.fill_bytes(&mut raw_priv);
    let priv_key = clamp_private_key(raw_priv);
    let pub33 = public_key_from_private(&priv_key);
    let mut pub32 = [0u8; 32];
    pub32.copy_from_slice(&pub33[1..33]);

    record.set_sender_key_state(key_id, 0, chain_key, pub32, Some(priv_key));
    SenderKeyDistributionMessage::encode(key_id, 0, chain_key, pub32)
}

/// Stores a received [`SenderKeyDistributionMessage`] state into the peer's [`SenderKeyRecord`].
pub fn process_sender_key_distribution(
    record: &mut SenderKeyRecord,
    dist: &SenderKeyDistributionMessage,
) {
    record.add_sender_key_state(dist.id, dist.iteration, dist.chain_key, dist.signing_key_pub);
}

/// Encrypts `plaintext` with the active Sender Key state and returns Base64(`[4] || SenderKeyMessage`).
pub fn encrypt_group_message_b64(
    record: &mut SenderKeyRecord,
    plaintext: &[u8],
) -> std::result::Result<String, SignalError> {
    let state = record
        .states
        .first_mut()
        .ok_or_else(|| ZaloError::Crypto("No SenderKeyState available for encryption".into()))?;
    let signing_priv = state.signing_key_priv.ok_or_else(|| {
        ZaloError::Crypto("SenderKeyState missing private signing key for encryption".into())
    })?;

    let (msg_seed, next_chain_key) = sender_chain_step(&state.chain_key);
    let (iv, cipher_key) = derive_sender_message_iv_and_key(&msg_seed)?;
    let ciphertext = Aes256CbcEnc::new(&cipher_key.into(), &iv.into())
        .encrypt_padded_vec_mut::<Pkcs7>(plaintext);

    let msg =
        SenderKeyMessage::serialize_signed(state.key_id, state.iteration, &ciphertext, &signing_priv);
    state.chain_key = next_chain_key;
    state.iteration = state
        .iteration
        .checked_add(1)
        .ok_or_else(|| ZaloError::Crypto("SenderKey chain iteration overflow".into()))?;

    let mut wire = Vec::with_capacity(1 + msg.serialized.len());
    wire.push(WIRE_TYPE_SENDER_KEY);
    wire.extend_from_slice(&msg.serialized);
    Ok(encode_wire_b64(&wire))
}

/// Decrypts a Base64(`[4] || SenderKeyMessage`) group E2EE payload using the sender's [`SenderKeyRecord`].
pub fn decrypt_group_message_b64(
    record: &mut SenderKeyRecord,
    payload_b64: &str,
) -> std::result::Result<Vec<u8>, SignalError> {
    let wire = decode_wire_b64(payload_b64)?;
    let Some(&outer_type) = wire.first() else {
        return Err(ZaloError::Crypto("Empty group Signal wire payload".into()));
    };
    if outer_type != WIRE_TYPE_SENDER_KEY {
        return Err(ZaloError::Crypto(format!(
            "Invalid group Signal wire type: {outer_type} (expected {WIRE_TYPE_SENDER_KEY})"
        )));
    }

    let msg = SenderKeyMessage::decode(&wire[1..])?;
    let matching_indices: Vec<usize> = record
        .states
        .iter()
        .enumerate()
        .filter_map(|(idx, s)| (s.key_id == msg.id).then_some(idx))
        .collect();
    if matching_indices.is_empty() {
        return Err(ZaloError::Crypto(format!(
            "No SenderKeyState found for key id {}",
            msg.id
        )));
    }

    let mut first_err: Option<ZaloError> = None;
    for idx in matching_indices {
        let mut candidate = record.states[idx].clone();
        match decrypt_sender_key_with_state(&mut candidate, &msg) {
            Ok(plaintext) => {
                record.states[idx] = candidate;
                return Ok(plaintext);
            }
            Err(err) => {
                if first_err.is_none() {
                    first_err = Some(err);
                }
            }
        }
    }

    Err(first_err.unwrap_or_else(|| ZaloError::Crypto("No SenderKeyState decrypted message".into())))
}

fn decrypt_sender_key_with_state(
    state: &mut SenderKeyState,
    msg: &SenderKeyMessage,
) -> Result<Vec<u8>> {
    msg.verify_signature(&state.signing_key_pub)?;
    let seed = advance_or_lookup_sender_message_seed(state, msg.iteration)?;
    let (iv, cipher_key) = derive_sender_message_iv_and_key(&seed)?;
    Aes256CbcDec::new(&cipher_key.into(), &iv.into())
        .decrypt_padded_vec_mut::<Pkcs7>(&msg.ciphertext)
        .map_err(|e| ZaloError::Crypto(format!("AES-256-CBC SenderKey decrypt failed: {e}")))
}

fn advance_or_lookup_sender_message_seed(
    state: &mut SenderKeyState,
    target_iteration: u32,
) -> Result<[u8; 32]> {
    if state.iteration > target_iteration {
        if let Some(pos) = state
            .message_keys
            .iter()
            .position(|mk| mk.iteration == target_iteration)
        {
            return Ok(state.message_keys.remove(pos).seed);
        }
        return Err(ZaloError::Crypto(format!(
            "SenderKey message key for iteration {target_iteration} already consumed or missing"
        )));
    }

    let delta = target_iteration - state.iteration;
    if delta as usize > SENDER_KEY_MAX_MESSAGE_KEYS {
        return Err(ZaloError::Crypto(format!(
            "Skipped {delta} group messages exceeds SENDER_KEY_MAX_MESSAGE_KEYS ({SENDER_KEY_MAX_MESSAGE_KEYS})"
        )));
    }

    while state.iteration < target_iteration {
        let (skipped_seed, next_ck) = sender_chain_step(&state.chain_key);
        state.message_keys.push(SenderMessageKeyState {
            iteration: state.iteration,
            seed: skipped_seed,
        });
        if state.message_keys.len() > SENDER_KEY_MAX_MESSAGE_KEYS {
            state.message_keys.remove(0);
        }
        state.chain_key = next_ck;
        state.iteration += 1;
    }

    let (target_seed, next_ck) = sender_chain_step(&state.chain_key);
    state.chain_key = next_ck;
    state.iteration = state
        .iteration
        .checked_add(1)
        .ok_or_else(|| ZaloError::Crypto("SenderKey chain iteration overflow".into()))?;
    Ok(target_seed)
}

mod serde_bytes_33 {
    use serde::{Deserializer, Serializer, de, ser::SerializeTuple};

    pub fn serialize<S>(bytes: &[u8; 33], serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut tup = serializer.serialize_tuple(33)?;
        for b in bytes {
            tup.serialize_element(b)?;
        }
        tup.end()
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<[u8; 33], D::Error>
    where
        D: Deserializer<'de>,
    {
        struct Visitor33;
        impl<'de> de::Visitor<'de> for Visitor33 {
            type Value = [u8; 33];

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a 33-byte array")
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: de::SeqAccess<'de>,
            {
                let mut out = [0u8; 33];
                for (i, slot) in out.iter_mut().enumerate() {
                    *slot = seq
                        .next_element()?
                        .ok_or_else(|| de::Error::invalid_length(i, &self))?;
                }
                Ok(out)
            }
        }
        deserializer.deserialize_tuple(33, Visitor33)
    }
}

mod serde_bytes_33_opt {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Serialize)]
    struct KeyRef<'a>(#[serde(with = "super::serde_bytes_33")] &'a [u8; 33]);

    #[derive(Deserialize)]
    struct KeyOwned(#[serde(with = "super::serde_bytes_33")] [u8; 33]);

    pub fn serialize<S>(opt: &Option<[u8; 33]>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match opt {
            Some(k) => serializer.serialize_some(&KeyRef(k)),
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Option<[u8; 33]>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let opt = Option::<KeyOwned>::deserialize(deserializer)?;
        Ok(opt.map(|k| k.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALICE_IK_PUB_B64: &str = "BZoXFcbVUMZoKCtGje0pZxpxg3O49Wg8XXM0ApKLQp0o";
    const ALICE_IK_PRIV_B64: &str = "MBFWjgtCwIIjvdTibWvnorzWWLVFNHKyb1JMRtxBcnc=";
    const BOB_IK_PUB_B64: &str = "BTWQrE2av5zDQrPzCYWPzCL4wmb0W25i7Pz7kdCwZ419";
    const BOB_IK_PRIV_B64: &str = "eOgCEwt5P9XCzl8I5WvdIRH+UzmvOip0Ani1QFcBR3w=";

    const BOB_SPK_ID: u32 = 8485;
    const BOB_SPK_PUB_B64: &str = "BaijyikFRCV+lJvIVazjBdNAYQZOqcclrtcPZhJanSwY";
    const BOB_SPK_PRIV_B64: &str = "0C7TUNk1A57d3+L+99b2A9BWXEQzDybj1CFqhXWBKkc=";
    const BOB_SPK_SIG_B64: &str =
        "VTPDSsdkTmpx4WzHTIpZ+IzumPuH+CFVBxDo0WiB8dL58xI9wffbMUEnTlNC83laOE+jBnhzvPpm/Xl7CCn0iQ==";

    const BOB_OPK_ID: u32 = 8487;
    const BOB_OPK_PUB_B64: &str = "BX2IIl0IPZ3q2KG/zU35MPPrpbVEYXKbbAxNp2J9zCd3";
    const BOB_OPK_PRIV_B64: &str = "+Pw/6QlCf0IKJwM3a7TPjjBJWoSyh+dPVpr6fyPZxnI=";

    const MSG1_WIRE_B64: &str = "AzMokiEIp0IwpUISIQXXUjmaCXB4ey/vB6L+VH0WKyei4yux3dSg/nDwyXCkBBohBZoXFcbVUMZoKCtGje0pZxpxg3O49Wg8XXM0ApKLQp0oIlIzCiEFKMQ4/fr8y9vX/P/cYdBdclLrRCbRdKov7utY811Q8SoQABgAIiDm9j1EaW7zv5lCfE0vMBa10/zS/hviCQbvP3ERYwZGES81i32Eb3Sf";
    const MSG2_WIRE_B64: &str = "ATMKIQUVy9HpOtPCpt7mT+wbstJB09nM97aVUzHEIcaVRGPxNxAAGAAiIHbNe1gd8vNEvLv3/PKlbhjR4s9T1hTL9rrGdbbc0R2TLnKyUhsupTs=";

    fn b64_key33(s: &str) -> [u8; 33] {
        STANDARD.decode(s).unwrap().try_into().unwrap()
    }

    fn b64_key32(s: &str) -> [u8; 32] {
        STANDARD.decode(s).unwrap().try_into().unwrap()
    }

    #[test]
    fn zalo_golden_identity_keys_match() {
        let alice = derive_identity_key_pair("111111", DEVICE_PC);
        assert_eq!(STANDARD.encode(alice.pub_key), ALICE_IK_PUB_B64);
        assert_eq!(STANDARD.encode(alice.priv_key), ALICE_IK_PRIV_B64);

        let bob = derive_identity_key_pair("222222", DEVICE_PC);
        assert_eq!(STANDARD.encode(bob.pub_key), BOB_IK_PUB_B64);
        assert_eq!(STANDARD.encode(bob.priv_key), BOB_IK_PRIV_B64);
    }

    #[test]
    fn zalo_golden_hkdf_zalotext_matches() {
        let ikm: Vec<u8> = (1u8..=32).collect();
        let (t1, t2, t3) = hkdf_sha256(&ikm, &[0u8; 32], b"ZaloText").unwrap();
        assert_eq!(
            [
                STANDARD.encode(t1),
                STANDARD.encode(t2),
                STANDARD.encode(t3)
            ],
            [
                "f2e/h7HX6EM6sYon2u3+eKfYKn9bsP7D7WgSremGAag=",
                "1cNCU9tp9boJodzz+kGKCgfX0/QT+7OAkfDB8wgY/2I=",
                "6XZUPtSJPkEZZ7YpaRwP1tI08QJxI26VbOtPOHCe9xA=",
            ]
        );
    }

    #[test]
    fn zalo_golden_xeddsa_verify_and_sign_roundtrip() {
        let bob_ik = derive_identity_key_pair("222222", DEVICE_PC);
        let spk_pub = b64_key33(BOB_SPK_PUB_B64);
        let sig: [u8; 64] = STANDARD.decode(BOB_SPK_SIG_B64).unwrap().try_into().unwrap();
        assert!(xeddsa_verify(&bob_ik.pub_key, &spk_pub, &sig));

        let mut tampered = spk_pub;
        tampered[5] ^= 0x01;
        assert!(!xeddsa_verify(&bob_ik.pub_key, &tampered, &sig));

        let random64 = [0x42u8; 64];
        let rust_sig = xeddsa_sign(&bob_ik.priv_key, &spk_pub, &random64);
        assert!(xeddsa_verify(&bob_ik.pub_key, &spk_pub, &rust_sig));
    }

    #[test]
    fn zalo_golden_msg1_decrypts_and_msg2_wire_parses() {
        let bob_ik = derive_identity_key_pair("222222", DEVICE_PC);
        let bob_spk = EcKeyPair {
            pub_key: b64_key33(BOB_SPK_PUB_B64),
            priv_key: b64_key32(BOB_SPK_PRIV_B64),
        };
        let bob_opk = EcKeyPair {
            pub_key: b64_key33(BOB_OPK_PUB_B64),
            priv_key: b64_key32(BOB_OPK_PRIV_B64),
        };

        let mut bob_record = SessionRecord::new();
        let outcome = decrypt_message_b64(
            &mut bob_record,
            MSG1_WIRE_B64,
            &bob_ik,
            |id| (id == BOB_SPK_ID).then(|| bob_spk.clone()),
            |id| (id == BOB_OPK_ID).then(|| bob_opk.clone()),
        )
        .unwrap();

        assert_eq!(outcome.wire_type, WIRE_TYPE_PREKEY);
        assert_eq!(outcome.consumed_pre_key_id, Some(BOB_OPK_ID));
        assert_eq!(STANDARD.encode(outcome.remote_identity_key), ALICE_IK_PUB_B64);
        assert_eq!(
            String::from_utf8(outcome.plaintext).unwrap(),
            "Xin chào Zalo E2EE 1!"
        );

        let msg2_raw = decode_wire_b64(MSG2_WIRE_B64).unwrap();
        assert_eq!(msg2_raw[0], WIRE_TYPE_WHISPER);
        assert_eq!(msg2_raw[1], SIGNAL_VERSION_BYTE);
        let msg2_proto = decode_whisper_message(&msg2_raw[2..msg2_raw.len() - MAC_LEN]).unwrap();
        assert_eq!(msg2_proto.counter, 0);
        assert_eq!(msg2_proto.previous_counter, 0);
    }

    #[test]
    fn rust_initiator_responder_bidirectional_ratchet_and_out_of_order() {
        let alice_ik = derive_identity_key_pair("111111", DEVICE_PC);
        let bob_ik = derive_identity_key_pair("222222", DEVICE_PC);
        let bob_spk = EcKeyPair {
            pub_key: b64_key33(BOB_SPK_PUB_B64),
            priv_key: b64_key32(BOB_SPK_PRIV_B64),
        };
        let bob_opk = EcKeyPair {
            pub_key: b64_key33(BOB_OPK_PUB_B64),
            priv_key: b64_key32(BOB_OPK_PRIV_B64),
        };

        let bundle = PreKeyBundleInput {
            registration_id: 7777,
            identity_key: bob_ik.pub_key.to_vec(),
            signed_pre_key_id: BOB_SPK_ID,
            signed_pre_key: bob_spk.pub_key.to_vec(),
            signed_pre_key_sig: STANDARD.decode(BOB_SPK_SIG_B64).unwrap(),
            pre_key_id: Some(BOB_OPK_ID),
            pre_key: Some(bob_opk.pub_key.to_vec()),
        };

        let mut alice_rec = init_initiator_session(&alice_ik, 4242, &bundle).unwrap();
        let mut bob_rec = SessionRecord::new();

        let (wt1, w1, _) =
            encrypt_message(&mut alice_rec, b"hello 1", &alice_ik, 4242).unwrap();
        let (wt2, w2, _) =
            encrypt_message(&mut alice_rec, b"hello 2", &alice_ik, 4242).unwrap();
        assert_eq!(wt1, WIRE_TYPE_PREKEY);
        assert_eq!(wt2, WIRE_TYPE_PREKEY);

        // Deliver out-of-order: msg 2 first, then msg 1.
        let dec2 = decrypt_message(
            &mut bob_rec,
            &w2,
            &bob_ik,
            |id| (id == BOB_SPK_ID).then(|| bob_spk.clone()),
            |id| (id == BOB_OPK_ID).then(|| bob_opk.clone()),
        )
        .unwrap();
        assert_eq!(dec2.plaintext, b"hello 2");
        assert_eq!(dec2.consumed_pre_key_id, Some(BOB_OPK_ID));

        let dec1 = decrypt_message(
            &mut bob_rec,
            &w1,
            &bob_ik,
            |id| (id == BOB_SPK_ID).then(|| bob_spk.clone()),
            |id| (id == BOB_OPK_ID).then(|| bob_opk.clone()),
        )
        .unwrap();
        assert_eq!(dec1.plaintext, b"hello 1");

        // Bob replies -> Alice transitions from PreKey to Whisper.
        let (wt3, w3, _) = encrypt_message(&mut bob_rec, b"reply from bob", &bob_ik, 7777).unwrap();
        assert_eq!(wt3, WIRE_TYPE_WHISPER);
        let dec3 = decrypt_message(&mut alice_rec, &w3, &alice_ik, |_| None, |_| None).unwrap();
        assert_eq!(dec3.plaintext, b"reply from bob");

        let (wt4, w4, _) =
            encrypt_message(&mut alice_rec, b"follow-up whisper", &alice_ik, 4242).unwrap();
        assert_eq!(wt4, WIRE_TYPE_WHISPER);
        let dec4 = decrypt_message(&mut bob_rec, &w4, &bob_ik, |_| None, |_| None).unwrap();
        assert_eq!(dec4.plaintext, b"follow-up whisper");

        // Serialization roundtrip preserves session continuity.
        let json = alice_rec.to_json_string().unwrap();
        let mut restored = SessionRecord::from_json_str(&json).unwrap();
        let (_, w5, _) = encrypt_message(&mut restored, b"after reload", &alice_ik, 4242).unwrap();
        let dec5 = decrypt_message(&mut bob_rec, &w5, &bob_ik, |_| None, |_| None).unwrap();
        assert_eq!(dec5.plaintext, b"after reload");
    }

    #[test]
    fn e2esession_media_linear_and_block_ctr_roundtrip_and_urls() {
        let payload = vec![0xABu8; 9000];
        let (cipher_lin, sess_lin) = encrypt_media_linear(&payload).unwrap();
        assert_eq!(cipher_lin.len(), payload.len());
        assert_eq!(STANDARD.decode(&sess_lin).unwrap().len(), 60);
        assert_eq!(decrypt_media_linear(&cipher_lin, &sess_lin).unwrap(), payload);

        let url_lin = attach_e2esession_to_url(
            "https://cdn.zalo.me/file/abc?dl=1",
            &sess_lin,
            E2EE_MEDIA_ALGO_LINEAR,
        );
        assert_eq!(
            extract_e2esession_params(&url_lin),
            Some((sess_lin.clone(), E2EE_MEDIA_ALGO_LINEAR))
        );
        assert_eq!(decrypt_media_by_url(&url_lin, &cipher_lin).unwrap(), payload);
        assert_eq!(
            strip_e2esession_from_url(&url_lin),
            "https://cdn.zalo.me/file/abc?dl=1"
        );

        let (cipher_ctr, sess_ctr) = encrypt_media_block_ctr(&payload).unwrap();
        assert_eq!(cipher_ctr.len(), payload.len());
        assert_eq!(STANDARD.decode(&sess_ctr).unwrap().len(), 48);
        // Remainder (< 4096 bytes after 8192) is preserved unencrypted verbatim.
        assert_eq!(&cipher_ctr[8192..], &payload[8192..]);
        assert_ne!(&cipher_ctr[..4096], &payload[..4096]);
        assert_eq!(
            decrypt_media_block_ctr(&cipher_ctr, &sess_ctr).unwrap(),
            payload
        );

        let url_ctr = attach_e2esession_to_url(
            "https://cdn.zalo.me/file/xyz",
            &sess_ctr,
            E2EE_MEDIA_ALGO_BLOCK_CTR,
        );
        assert_eq!(decrypt_media_by_url(&url_ctr, &cipher_ctr).unwrap(), payload);
    }

    #[test]
    fn e2esession_url_preserves_raw_base64_and_fragments() {
        let raw_b64 = "Ab+Cd/Ef=GhIj+/K=";
        let url_v1 = attach_e2esession_to_url(
            "https://cdn.zalo.me/file/img.jpg?dl=1#preview?keep=1",
            raw_b64,
            E2EE_MEDIA_ALGO_LINEAR,
        );
        assert_eq!(
            url_v1,
            "https://cdn.zalo.me/file/img.jpg?dl=1&e2esession=Ab+Cd/Ef=GhIj+/K=#preview?keep=1"
        );
        assert!(!url_v1.contains("version="));
        assert!(!url_v1.contains("%2B"));
        assert!(!url_v1.contains("%2F"));
        assert!(!url_v1.contains("%3D"));

        assert_eq!(
            extract_e2esession_params(&url_v1),
            Some((raw_b64.to_string(), E2EE_MEDIA_ALGO_LINEAR))
        );

        let stripped = strip_e2esession_from_url(&url_v1);
        assert_eq!(stripped, "https://cdn.zalo.me/file/img.jpg?dl=1#preview?keep=1");
        assert_eq!(extract_e2esession_params(&stripped), None);

        let url_v2 = attach_e2esession_to_url(&stripped, raw_b64, E2EE_MEDIA_ALGO_BLOCK_CTR);
        assert_eq!(
            url_v2,
            "https://cdn.zalo.me/file/img.jpg?dl=1&e2esession=Ab+Cd/Ef=GhIj+/K=&version=2#preview?keep=1"
        );
        assert_eq!(
            extract_e2esession_params(&url_v2),
            Some((raw_b64.to_string(), E2EE_MEDIA_ALGO_BLOCK_CTR))
        );

        let new_b64 = "Xy+Zw/01==";
        let reattached_v1 = attach_e2esession_to_url(&url_v2, new_b64, E2EE_MEDIA_ALGO_LINEAR);
        assert_eq!(
            reattached_v1,
            "https://cdn.zalo.me/file/img.jpg?dl=1&e2esession=Xy+Zw/01==#preview?keep=1"
        );
        assert_eq!(
            extract_e2esession_params(&reattached_v1),
            Some((new_b64.to_string(), 1))
        );

        let only_e2e = attach_e2esession_to_url(
            "https://cdn.zalo.me/file/only#frag",
            raw_b64,
            E2EE_MEDIA_ALGO_LINEAR,
        );
        assert_eq!(
            only_e2e,
            "https://cdn.zalo.me/file/only?e2esession=Ab+Cd/Ef=GhIj+/K=#frag"
        );
        assert_eq!(
            strip_e2esession_from_url(&only_e2e),
            "https://cdn.zalo.me/file/only#frag"
        );
        assert_eq!(
            extract_e2esession_params("https://cdn.zalo.me/file/none?dl=1"),
            None
        );
        assert_eq!(
            extract_e2esession_params("https://cdn.zalo.me/file/empty?e2esession="),
            None
        );
    }

    #[test]
    fn session_record_empty_json_and_e2esession_url_edge_cases() {
        let empty_rec = SessionRecord::from_json_str("{}").unwrap();
        assert_eq!(empty_rec, SessionRecord::default());
        assert!(!empty_rec.has_open_session());
        assert!(empty_rec.previous_sessions.is_empty());

        let partial_rec = SessionRecord::from_json_str(r#"{"previous_sessions": []}"#).unwrap();
        assert_eq!(partial_rec, SessionRecord::default());

        let pct_url = "https://cdn.zalo.me/file/img.jpg?dl=1&e2esession=Ab%2BCd%2FEf%3DGh%2B%2F%3D&version=2#frag";
        assert_eq!(
            extract_e2esession_params(pct_url),
            Some(("Ab+Cd/Ef=Gh+/=".to_string(), E2EE_MEDIA_ALGO_BLOCK_CTR))
        );

        let mixed_url = "https://cdn.zalo.me/file/img.jpg?e2esession=Ab+Cd%2FEf%3D";
        assert_eq!(
            extract_e2esession_params(mixed_url),
            Some(("Ab+Cd/Ef=".to_string(), E2EE_MEDIA_ALGO_LINEAR))
        );

        let cdn_version_only = "https://cdn.zalo.me/file/img.jpg?version=3&dl=1#frag";
        assert_eq!(strip_e2esession_from_url(cdn_version_only), cdn_version_only);

        let with_e2e_and_version =
            "https://cdn.zalo.me/file/img.jpg?version=2&e2esession=abc&dl=1#frag";
        assert_eq!(
            strip_e2esession_from_url(with_e2e_and_version),
            "https://cdn.zalo.me/file/img.jpg?dl=1#frag"
        );

        assert_eq!(attach_e2esession_to_url("", "Ab+Cd=", 1), "");
        assert_eq!(attach_e2esession_to_url("   \t\n", "Ab+Cd=", 2), "");
    }

    #[test]
    fn sender_key_distribution_message_roundtrip() {
        let mut rng = rand::thread_rng();
        let mut alice_rec = SenderKeyRecord::new();
        let dist = create_sender_key_session(&mut rng, &mut alice_rec);

        assert_eq!(dist.iteration, 0);
        assert_eq!(dist.serialized[0], SIGNAL_VERSION_BYTE);

        let decoded = SenderKeyDistributionMessage::decode(&dist.serialized).unwrap();
        assert_eq!(decoded, dist);
        assert_eq!(decoded.id, alice_rec.states[0].key_id);
        assert_eq!(decoded.chain_key, alice_rec.states[0].chain_key);
        assert_eq!(decoded.signing_key_pub, alice_rec.states[0].signing_key_pub);

        let mut wire_pub33_pos = None;
        let proto = &dist.serialized[1..];
        let mut pos = 0;
        while pos < proto.len() {
            let tag = read_varint(proto, &mut pos).unwrap();
            match (tag >> 3, tag & 0x07) {
                (4, 2) => {
                    let bytes = read_len_delimited(proto, &mut pos).unwrap();
                    wire_pub33_pos = Some(bytes.to_vec());
                }
                (_, wt) => skip_proto_field(proto, &mut pos, wt).unwrap(),
            }
        }
        let wire_pub = wire_pub33_pos.expect("signingKey field 4 present");
        assert_eq!(wire_pub.len(), 33);
        assert_eq!(wire_pub[0], SIGNAL_KEY_TYPE);
        assert_eq!(&wire_pub[1..33], &dist.signing_key_pub);

        let mut bad_ver = dist.serialized.clone();
        bad_ver[0] = 0x22;
        assert!(SenderKeyDistributionMessage::decode(&bad_ver).is_err());
        assert!(SenderKeyDistributionMessage::decode(&[]).is_err());
    }

    #[test]
    fn sender_key_group_encrypt_decrypt_in_order_and_out_of_order() {
        let mut rng = rand::thread_rng();
        let mut alice_rec = SenderKeyRecord::new();
        let dist1 = create_sender_key_session(&mut rng, &mut alice_rec);
        let dist2 = create_sender_key_session(&mut rng, &mut alice_rec);
        assert_eq!(dist1, dist2);

        let mut bob_rec = SenderKeyRecord::new();
        process_sender_key_distribution(&mut bob_rec, &dist1);

        let messages = [
            "msg-0",
            "msg-1",
            "msg-2",
            "msg-3",
            "msg-4",
            "Xin chào nhóm Zalo E2EE 5!",
            "msg-6",
        ];
        let mut encrypted = Vec::with_capacity(messages.len());
        for m in &messages {
            let b64 = encrypt_group_message_b64(&mut alice_rec, m.as_bytes()).unwrap();
            let raw = decode_wire_b64(&b64).unwrap();
            assert_eq!(raw[0], WIRE_TYPE_SENDER_KEY);
            assert_eq!(raw[1], SIGNAL_VERSION_BYTE);
            encrypted.push(b64);
        }

        // Deliver out of order: jump to 5 (gap 5), then 2, 0, 1, 4, 3, 6.
        for idx in [5usize, 2, 0, 1, 4, 3, 6] {
            let pt = decrypt_group_message_b64(&mut bob_rec, &encrypted[idx]).unwrap();
            assert_eq!(pt, messages[idx].as_bytes());
        }
        assert!(bob_rec.states[0].message_keys.is_empty());
        assert_eq!(bob_rec.states[0].iteration, 7);
    }

    #[test]
    fn sender_key_rejects_duplicate_tampered_missing_key_and_large_gap() {
        let mut rng = rand::thread_rng();
        let mut alice_rec = SenderKeyRecord::new();
        let dist = create_sender_key_session(&mut rng, &mut alice_rec);

        let mut bob_rec = SenderKeyRecord::new();
        assert!(encrypt_group_message_b64(&mut bob_rec, b"empty").is_err());

        process_sender_key_distribution(&mut bob_rec, &dist);
        assert!(encrypt_group_message_b64(&mut bob_rec, b"no priv key").is_err());

        let m0 = encrypt_group_message_b64(&mut alice_rec, b"first").unwrap();
        let m1 = encrypt_group_message_b64(&mut alice_rec, b"second").unwrap();
        let m2 = encrypt_group_message_b64(&mut alice_rec, b"third").unwrap();

        // Tamper signature byte -> fails without consuming Bob's state.
        let mut raw_m0 = decode_wire_b64(&m0).unwrap();
        let last = raw_m0.len() - 1;
        raw_m0[last] ^= 0x01;
        let tampered_sig_b64 = encode_wire_b64(&raw_m0);
        assert!(decrypt_group_message_b64(&mut bob_rec, &tampered_sig_b64).is_err());
        assert_eq!(bob_rec.states[0].iteration, 0);

        // Tamper payload byte inside ciphertext -> signature check fails.
        let mut raw_m0_body = decode_wire_b64(&m0).unwrap();
        let ct_byte_idx = raw_m0_body.len() - SENDER_KEY_SIGNATURE_LEN - 1;
        raw_m0_body[ct_byte_idx] ^= 0x01;
        assert!(decrypt_group_message_b64(&mut bob_rec, &encode_wire_b64(&raw_m0_body)).is_err());

        // Out-of-order m2 caches 0 & 1, then m0 consumes 0, duplicate m0 rejected.
        assert_eq!(decrypt_group_message_b64(&mut bob_rec, &m2).unwrap(), b"third");
        assert_eq!(decrypt_group_message_b64(&mut bob_rec, &m0).unwrap(), b"first");
        assert!(decrypt_group_message_b64(&mut bob_rec, &m0).is_err());
        assert!(decrypt_group_message_b64(&mut bob_rec, &m2).is_err());
        assert_eq!(decrypt_group_message_b64(&mut bob_rec, &m1).unwrap(), b"second");

        // Gap > SENDER_KEY_MAX_MESSAGE_KEYS (2000) must be rejected; gap == 2000 succeeds.
        for _ in 0..2000 {
            let _ = encrypt_group_message_b64(&mut alice_rec, b"skip").unwrap();
        }
        let m_at_2003 = encrypt_group_message_b64(&mut alice_rec, b"at-2003").unwrap();
        let m_at_2004 = encrypt_group_message_b64(&mut alice_rec, b"at-2004").unwrap();
        // Bob is at iteration 3; m_at_2004 is delta = 2001 > 2000 -> rejected.
        assert!(decrypt_group_message_b64(&mut bob_rec, &m_at_2004).is_err());
        // m_at_2003 is delta = 2000 -> succeeds and caches 2000 skipped keys.
        assert_eq!(
            decrypt_group_message_b64(&mut bob_rec, &m_at_2003).unwrap(),
            b"at-2003"
        );
        assert_eq!(bob_rec.states[0].message_keys.len(), SENDER_KEY_MAX_MESSAGE_KEYS);
        assert_eq!(
            decrypt_group_message_b64(&mut bob_rec, &m_at_2004).unwrap(),
            b"at-2004"
        );
    }

    #[test]
    fn sender_key_state_pruning_and_key_rotation() {
        let mut rng = rand::thread_rng();
        let mut alice_rec = SenderKeyRecord::new();
        let mut bob_rec = SenderKeyRecord::new();

        let initial_dist = create_sender_key_session(&mut rng, &mut alice_rec);
        process_sender_key_distribution(&mut bob_rec, &initial_dist);
        // Re-processing identical unused distribution dedupes instead of duplicating state.
        process_sender_key_distribution(&mut bob_rec, &initial_dist);
        assert_eq!(bob_rec.states.len(), 1);

        let old_msg_0 = encrypt_group_message_b64(&mut alice_rec, b"before-rotation-0").unwrap();
        let old_msg_1 = encrypt_group_message_b64(&mut alice_rec, b"before-rotation-1").unwrap();
        assert_eq!(
            decrypt_group_message_b64(&mut bob_rec, &old_msg_0).unwrap(),
            b"before-rotation-0"
        );

        // Rotate Alice's Sender Key; Bob processes new distribution and can still decrypt old_msg_1.
        let rotated_dist = reset_sender_key_session(&mut rng, &mut alice_rec);
        assert_eq!(rotated_dist.iteration, 0);
        assert_eq!(alice_rec.states.len(), 1);
        assert_ne!(rotated_dist.signing_key_pub, initial_dist.signing_key_pub);

        process_sender_key_distribution(&mut bob_rec, &rotated_dist);
        assert_eq!(bob_rec.states.len(), 2);

        let new_msg = encrypt_group_message_b64(&mut alice_rec, b"after-rotation").unwrap();
        assert_eq!(
            decrypt_group_message_b64(&mut bob_rec, &new_msg).unwrap(),
            b"after-rotation"
        );
        assert_eq!(
            decrypt_group_message_b64(&mut bob_rec, &old_msg_1).unwrap(),
            b"before-rotation-1"
        );

        // Pruning beyond SENDER_KEY_MAX_STATES (5) drops oldest states.
        let mut extra_dists = Vec::new();
        for _ in 0..6 {
            let d = reset_sender_key_session(&mut rng, &mut alice_rec);
            process_sender_key_distribution(&mut bob_rec, &d);
            extra_dists.push(d);
        }
        assert_eq!(bob_rec.states.len(), SENDER_KEY_MAX_STATES);
        assert_eq!(bob_rec.states[0].signing_key_pub, extra_dists[5].signing_key_pub);
        assert_eq!(bob_rec.states[4].signing_key_pub, extra_dists[1].signing_key_pub);

        let json = bob_rec.to_json_string().unwrap();
        let restored = SenderKeyRecord::from_json_str(&json).unwrap();
        assert_eq!(restored, bob_rec);
    }

    #[test]
    fn sender_key_remote_distribution_preserves_own_signing_priv() {
        let mut rng = rand::thread_rng();
        let mut own_rec = SenderKeyRecord::new();
        let own_dist = create_sender_key_session(&mut rng, &mut own_rec);
        let own_priv = own_rec.states[0]
            .signing_key_priv
            .expect("own signing key must be present");

        let mut peer_rec = SenderKeyRecord::new();
        let peer_dist = create_sender_key_session(&mut rng, &mut peer_rec);

        // Also test a remote distribution whose (key_id, iteration) collides with own_rec.
        let colliding_dist = SenderKeyDistributionMessage::encode(
            own_dist.id,
            own_dist.iteration,
            peer_dist.chain_key,
            peer_dist.signing_key_pub,
        );

        process_sender_key_distribution(&mut own_rec, &colliding_dist);
        process_sender_key_distribution(&mut own_rec, &peer_dist);

        assert_eq!(own_rec.states[0].signing_key_priv, Some(own_priv));
        assert_eq!(own_rec.states[0].key_id, own_dist.id);
        assert_eq!(own_rec.states[1].key_id, peer_dist.id);
        assert!(own_rec.states[1].signing_key_priv.is_none());

        // Local encryption and peer decryption both still work.
        let own_ct = encrypt_group_message_b64(&mut own_rec, b"local-after-remote").unwrap();
        let mut remote_reader = SenderKeyRecord::new();
        process_sender_key_distribution(&mut remote_reader, &own_dist);
        assert_eq!(
            decrypt_group_message_b64(&mut remote_reader, &own_ct).unwrap(),
            b"local-after-remote"
        );

        let peer_ct = encrypt_group_message_b64(&mut peer_rec, b"from-peer").unwrap();
        assert_eq!(
            decrypt_group_message_b64(&mut own_rec, &peer_ct).unwrap(),
            b"from-peer"
        );
    }
}
