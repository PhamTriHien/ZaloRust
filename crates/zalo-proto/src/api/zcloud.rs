use std::collections::HashMap;

use aes::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
use aes_gcm::{Aes256Gcm, KeyInit, aead::Aead};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use ctr::cipher::StreamCipher;
use http::{HeaderMap, HeaderValue};
use rand::RngCore;
use reqwest::multipart::{Form, Part};
use rsa::pkcs1::DecodeRsaPrivateKey;
use rsa::pkcs8::{DecodePrivateKey, DecodePublicKey, EncodePrivateKey};
use rsa::{Oaep, RsaPrivateKey, RsaPublicKey};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use url::Url;

use crate::auth::DEFAULT_AUTH_BASE;
use crate::client::ZaloClient;
use crate::crypto;
use crate::error::{Result, ZaloError};
use crate::models::{
    ZpwServiceMap, de_bool_from_any, de_i32_from_any, de_i64_from_any, de_opt_i32_from_any,
    de_string_from_any, de_vec_lenient,
};

const DEFAULT_ZCLOUD_BASE: &str = "https://zcld.chat.zalo.me";
const DEFAULT_ZFAMILY_BASE: &str = "https://zfml.chat.zalo.me";
const DEFAULT_BACKUP_PC2MB_BASE: &str = "https://bkpc2mb.zaloapp.com";

const ZCLOUD_ERR_VIEWER_EXPIRED: i64 = -1;
const ZCLOUD_ERR_INVALID_VIEWER_KEY: i64 = -205;
const ZCLOUD_CODE_CHUNK_ACK: i64 = -600;
const ZCLOUD_CODE_FILE_IS_DONE: i64 = -904;
const PCLOUD_CTR_BLOCK_SIZE: usize = 4096;

// ---------------------------------------------------------------------------
// ZCloud/ZFamily Envelope Cipher (98yS)
// ---------------------------------------------------------------------------

/// Encrypts `plaintext` with ZCloud/ZFamily `98yS` envelope format:
/// random 16-byte IV + AES-CBC + PKCS7, encoded as `Base64(iv[16] || ciphertext)`.
pub fn encrypt_zcloud_envelope(enk_b64: &str, plaintext: &str) -> Result<String> {
    let key = decode_b64(enk_b64, "ZCloud envelope key")?;
    let mut iv = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut iv);
    let ct = encrypt_aes_cbc_with_iv(&key, &iv, plaintext.as_bytes())?;
    let mut out = Vec::with_capacity(16 + ct.len());
    out.extend_from_slice(&iv);
    out.extend_from_slice(&ct);
    Ok(STANDARD.encode(out))
}

/// Decrypts a ZCloud/ZFamily `98yS` envelope (`Base64(iv[16] || ciphertext)`) into UTF-8.
pub fn decrypt_zcloud_envelope(enk_b64: &str, encoded_b64: &str) -> Result<String> {
    let key = decode_b64(enk_b64, "ZCloud envelope key")?;
    let raw = decode_b64(encoded_b64, "ZCloud envelope payload")?;
    if raw.len() < 16 {
        return Err(ZaloError::Crypto(format!(
            "ZCloud envelope payload too short: {} bytes (expected >= 16)",
            raw.len()
        )));
    }
    let iv: [u8; 16] = raw[..16]
        .try_into()
        .map_err(|_| ZaloError::Crypto("Invalid ZCloud envelope IV slice".into()))?;
    let ct = &raw[16..];
    let pt = decrypt_aes_cbc_with_iv(&key, &iv, ct)?;
    String::from_utf8(pt)
        .map_err(|e| ZaloError::Crypto(format!("Invalid UTF-8 in ZCloud envelope: {e}")))
}

// ---------------------------------------------------------------------------
// RSA-2048 OAEP SHA-256 & PKCS#1 -> PKCS#8 DER Wrapper (Ivja)
// ---------------------------------------------------------------------------

/// Converts a Base64-encoded PKCS#1 `RSAPrivateKey` DER into canonical PKCS#8 `PrivateKeyInfo` DER.
pub fn wrap_pkcs1_to_pkcs8_der(pkcs1_b64: &str) -> Result<Vec<u8>> {
    let pkcs1_der = decode_b64(pkcs1_b64, "PKCS#1 RSA private key")?;
    let private_key = RsaPrivateKey::from_pkcs1_der(&pkcs1_der)
        .map_err(|e| ZaloError::Crypto(format!("Invalid PKCS#1 RSA private key: {e}")))?;
    let pkcs8_doc = private_key
        .to_pkcs8_der()
        .map_err(|e| ZaloError::Crypto(format!("Failed to encode RSA private key as PKCS#8: {e}")))?;
    Ok(pkcs8_doc.as_bytes().to_vec())
}

/// Encrypted `mediaExtInfo` bundle produced by [`PCloudRsaKeyPair::encrypt_media_ext_info`].
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct EncryptedMediaExtInfo {
    #[serde(rename = "encInfo", alias = "enc_info", default, deserialize_with = "de_string_from_any")]
    pub enc_info: String,
    #[serde(rename = "encKey", alias = "enc_key", default, deserialize_with = "de_string_from_any")]
    pub enc_key: String,
    #[serde(rename = "keyVer", alias = "key_version", default, deserialize_with = "de_i32_from_any")]
    pub key_version: i32,
}

/// Personal-cloud RSA-2048 OAEP SHA-256 keypair used for ZCloud media key wrapping/unwrapping.
#[derive(Debug, Clone)]
pub struct PCloudRsaKeyPair {
    pub public_key: RsaPublicKey,
    pub private_key: RsaPrivateKey,
    pub version: i32,
}

impl PCloudRsaKeyPair {
    /// Builds a [`PCloudRsaKeyPair`] from Base64-encoded SPKI public key and PKCS#8 (or PKCS#1 fallback) private key.
    pub fn from_spki_and_private_b64(
        pub_spki_b64: &str,
        priv_b64: &str,
        version: i32,
    ) -> Result<Self> {
        let pub_der = decode_b64(pub_spki_b64, "SPKI RSA public key")?;
        let public_key = RsaPublicKey::from_public_key_der(&pub_der)
            .map_err(|e| ZaloError::Crypto(format!("Invalid SPKI RSA public key: {e}")))?;

        let priv_der = decode_b64(priv_b64, "RSA private key")?;
        let private_key = match RsaPrivateKey::from_pkcs8_der(&priv_der) {
            Ok(key) => key,
            Err(pkcs8_err) => RsaPrivateKey::from_pkcs1_der(&priv_der).map_err(|pkcs1_err| {
                ZaloError::Crypto(format!(
                    "Invalid RSA private key (PKCS#8: {pkcs8_err}; PKCS#1: {pkcs1_err})"
                ))
            })?,
        };

        Ok(Self {
            public_key,
            private_key,
            version,
        })
    }

    /// Generates a fresh RSA-2048 keypair for unit tests.
    #[cfg(test)]
    pub fn generate_for_test() -> Self {
        let mut rng = rand::thread_rng();
        let private_key = RsaPrivateKey::new(&mut rng, 2048).expect("RSA-2048 keygen");
        let public_key = RsaPublicKey::from(&private_key);
        Self {
            public_key,
            private_key,
            version: 1,
        }
    }

    /// Encrypts raw bytes using RSA-OAEP (SHA-256) and returns standard Base64.
    pub fn encrypt_oaep_sha256_b64(&self, raw_bytes: &[u8]) -> Result<String> {
        let mut rng = rand::thread_rng();
        let ct = self
            .public_key
            .encrypt(&mut rng, Oaep::new::<Sha256>(), raw_bytes)
            .map_err(|e| ZaloError::Crypto(format!("RSA-OAEP SHA-256 encrypt failed: {e}")))?;
        Ok(STANDARD.encode(ct))
    }

    /// Decodes standard Base64 and decrypts using RSA-OAEP (SHA-256).
    pub fn decrypt_oaep_sha256_b64(&self, b64: &str) -> Result<Vec<u8>> {
        let ct = decode_b64(b64, "RSA-OAEP ciphertext")?;
        self.private_key
            .decrypt(Oaep::new::<Sha256>(), &ct)
            .map_err(|e| ZaloError::Crypto(format!("RSA-OAEP SHA-256 decrypt failed: {e}")))
    }

    /// Encrypts `json_str` with AES-256-GCM (32-byte key, 12-byte IV, no AAD) and wraps `key[32] || iv[12] || tag[16]` with RSA-OAEP-SHA256.
    pub fn encrypt_media_ext_info(&self, json_str: &str) -> Result<EncryptedMediaExtInfo> {
        let mut rng = rand::thread_rng();
        let mut key = [0u8; 32];
        let mut iv = [0u8; 12];
        rng.fill_bytes(&mut key);
        rng.fill_bytes(&mut iv);

        let cipher = Aes256Gcm::new_from_slice(&key)
            .map_err(|e| ZaloError::Crypto(format!("AES-256-GCM init error: {e}")))?;
        let mut ct_and_tag = cipher
            .encrypt((&iv).into(), json_str.as_bytes())
            .map_err(|_| ZaloError::Crypto("AES-256-GCM encryption failed".into()))?;
        let split_at = ct_and_tag
            .len()
            .checked_sub(16)
            .ok_or_else(|| ZaloError::Crypto("Missing AES-GCM auth tag".into()))?;
        let tag = ct_and_tag.split_off(split_at);

        let mut key_blob = [0u8; 60];
        key_blob[..32].copy_from_slice(&key);
        key_blob[32..44].copy_from_slice(&iv);
        key_blob[44..60].copy_from_slice(&tag);

        let enc_key = self.encrypt_oaep_sha256_b64(&key_blob)?;
        Ok(EncryptedMediaExtInfo {
            enc_info: STANDARD.encode(ct_and_tag),
            enc_key,
            key_version: self.version,
        })
    }

    /// Unwraps `enc_key_b64` via RSA-OAEP-SHA256 (accepting 60 raw bytes or Base64-wrapped 60 bytes) and decrypts `enc_info_b64` with AES-256-GCM.
    pub fn decrypt_media_ext_info(&self, enc_info_b64: &str, enc_key_b64: &str) -> Result<String> {
        let key_blob = self.unwrap_pcloud_key_blob(enc_key_b64, &[60])?;
        let key = &key_blob[..32];
        let iv: [u8; 12] = key_blob[32..44]
            .try_into()
            .map_err(|_| ZaloError::Crypto("Invalid AES-GCM IV slice".into()))?;
        let tag = &key_blob[44..60];

        let ct = decode_b64(enc_info_b64, "mediaExtInfo ciphertext")?;
        let pt = decrypt_aes256_gcm_detached(key, &iv, &ct, tag)?;
        String::from_utf8(pt)
            .map_err(|e| ZaloError::Crypto(format!("Invalid UTF-8 in mediaExtInfo: {e}")))
    }

    /// Decrypts ZCloud media bytes using an RSA-OAEP-SHA256 wrapped `pcloudsession` key
    /// (60 bytes for AES-256-GCM `key[32]||iv[12]||tag[16]` or 48 bytes for AES-256-CTR `key[32]||iv[16]`
    /// reset independently per full 4096-byte block with any trailing `< 4096`-byte remainder left plain).
    pub fn decrypt_pcloud_media(
        &self,
        pcloud_session_b64: &str,
        encrypted_bytes: &[u8],
    ) -> Result<Vec<u8>> {
        let key_blob = self.unwrap_pcloud_key_blob(pcloud_session_b64, &[60, 48])?;
        if key_blob.len() == 60 {
            let key = &key_blob[..32];
            let iv: [u8; 12] = key_blob[32..44]
                .try_into()
                .map_err(|_| ZaloError::Crypto("Invalid AES-GCM IV slice".into()))?;
            let tag = &key_blob[44..60];
            decrypt_aes256_gcm_detached(key, &iv, encrypted_bytes, tag)
        } else {
            let key = &key_blob[..32];
            let iv = &key_blob[32..48];
            let mut out = encrypted_bytes.to_vec();
            for chunk in out.chunks_mut(PCLOUD_CTR_BLOCK_SIZE) {
                if chunk.len() == PCLOUD_CTR_BLOCK_SIZE {
                    let mut cipher = ctr::Ctr128BE::<aes::Aes256>::new_from_slices(key, iv)
                        .map_err(|e| ZaloError::Crypto(format!("AES-256-CTR init error: {e}")))?;
                    cipher.apply_keystream(chunk);
                }
            }
            Ok(out)
        }
    }

    fn unwrap_pcloud_key_blob(&self, enc_key_b64: &str, expected_lens: &[usize]) -> Result<Vec<u8>> {
        let raw = self.decrypt_oaep_sha256_b64(enc_key_b64)?;
        if expected_lens.contains(&raw.len()) {
            return Ok(raw);
        }
        if let Ok(text) = std::str::from_utf8(&raw)
            && let Ok(decoded) = STANDARD.decode(text.trim())
            && expected_lens.contains(&decoded.len())
        {
            return Ok(decoded);
        }
        Err(ZaloError::Crypto(format!(
            "Unexpected unwrapped key blob length: {} bytes (expected {:?})",
            raw.len(),
            expected_lens
        )))
    }
}

// ---------------------------------------------------------------------------
// ZCloud & ZFamily Models
// ---------------------------------------------------------------------------

/// Temporary viewer credentials (`viewer_key` + `enk`) for ZCloud or ZFamily envelope requests.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ZCloudViewerKeys {
    #[serde(
        rename = "viewerKey",
        alias = "viewer_key",
        alias = "cloudViewerKey",
        alias = "familyViewerKey",
        alias = "token",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub viewer_key: String,
    #[serde(
        alias = "cloudEnk",
        alias = "familyEnk",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub enk: String,
}

/// ZCloud / MyCloud quota and usage breakdown (`plan`: `-1` free, `0` paid, `100` grace, `69` expired grace).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(from = "ZCloudUsageWire")]
pub struct ZCloudUsage {
    pub plan: i32,
    pub quota: i64,
    pub usage: i64,
    #[serde(rename = "cloudMedia")]
    pub cloud_media: i64,
    #[serde(rename = "messageBackup")]
    pub message_backup: i64,
    #[serde(rename = "myCloud")]
    pub my_cloud: i64,
}

impl Default for ZCloudUsage {
    fn default() -> Self {
        Self {
            plan: -1,
            quota: 0,
            usage: 0,
            cloud_media: 0,
            message_backup: 0,
            my_cloud: 0,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
struct ZCloudServiceUsageWire {
    #[serde(
        alias = "cloudMedia",
        alias = "cloud_media",
        default,
        deserialize_with = "de_opt_i64_from_any"
    )]
    cloud_media: Option<i64>,
    #[serde(
        alias = "messageBackup",
        alias = "message_backup",
        alias = "msgBackup",
        default,
        deserialize_with = "de_opt_i64_from_any"
    )]
    message_backup: Option<i64>,
    #[serde(
        alias = "myCloud",
        alias = "my_cloud",
        default,
        deserialize_with = "de_opt_i64_from_any"
    )]
    my_cloud: Option<i64>,
    #[serde(
        alias = "totalQuota",
        alias = "maxQuota",
        default,
        deserialize_with = "de_opt_i64_from_any"
    )]
    quota: Option<i64>,
    #[serde(
        alias = "totalUsage",
        alias = "used",
        default,
        deserialize_with = "de_opt_i64_from_any"
    )]
    usage: Option<i64>,
}

#[derive(Debug, Default, Deserialize)]
struct ZCloudUsageWire {
    #[serde(alias = "planType", default, deserialize_with = "de_opt_i32_from_any")]
    plan: Option<i32>,
    #[serde(
        alias = "totalQuota",
        alias = "maxQuota",
        default,
        deserialize_with = "de_opt_i64_from_any"
    )]
    quota: Option<i64>,
    #[serde(
        alias = "totalUsage",
        alias = "used",
        default,
        deserialize_with = "de_opt_i64_from_any"
    )]
    usage: Option<i64>,
    #[serde(
        alias = "cloudMedia",
        alias = "cloud_media",
        default,
        deserialize_with = "de_opt_i64_from_any"
    )]
    cloud_media: Option<i64>,
    #[serde(
        alias = "messageBackup",
        alias = "message_backup",
        alias = "msgBackup",
        default,
        deserialize_with = "de_opt_i64_from_any"
    )]
    message_backup: Option<i64>,
    #[serde(
        alias = "myCloud",
        alias = "my_cloud",
        default,
        deserialize_with = "de_opt_i64_from_any"
    )]
    my_cloud: Option<i64>,
    #[serde(alias = "serviceUsage", default, deserialize_with = "de_opt_json_struct")]
    service_usage: Option<ZCloudServiceUsageWire>,
}

impl From<ZCloudUsageWire> for ZCloudUsage {
    fn from(wire: ZCloudUsageWire) -> Self {
        let su = wire.service_usage.as_ref();
        Self {
            plan: wire.plan.unwrap_or(-1),
            quota: wire.quota.or(su.and_then(|s| s.quota)).unwrap_or(0),
            usage: wire.usage.or(su.and_then(|s| s.usage)).unwrap_or(0),
            cloud_media: su
                .and_then(|s| s.cloud_media)
                .or(wire.cloud_media)
                .unwrap_or(0),
            message_backup: su
                .and_then(|s| s.message_backup)
                .or(wire.message_backup)
                .unwrap_or(0),
            my_cloud: su.and_then(|s| s.my_cloud).or(wire.my_cloud).unwrap_or(0),
        }
    }
}

/// ZCloud subscription and migration state returned by `/zalocloud/cloudinfopcweb/v1/info`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(from = "ZCloudInfoWire")]
pub struct ZCloudInfo {
    #[serde(rename = "expireTime")]
    pub expire_time: i64,
    #[serde(rename = "subscriptionTime")]
    pub subscription_time: i64,
    #[serde(rename = "subscriptionGw")]
    pub subscription_gw: i32,
    #[serde(rename = "migrateStatus")]
    pub migrate_status: i32,
    #[serde(rename = "migrateLastUpdate")]
    pub migrate_last_update: i64,
}

#[derive(Debug, Default, Deserialize)]
struct ZCloudSubscriptionInfoWire {
    #[serde(
        alias = "expireTime",
        alias = "expire_time",
        default,
        deserialize_with = "de_opt_i64_from_any"
    )]
    expire_time: Option<i64>,
    #[serde(
        alias = "subscriptionTime",
        alias = "subscription_time",
        default,
        deserialize_with = "de_opt_i64_from_any"
    )]
    subscription_time: Option<i64>,
    #[serde(
        alias = "subscriptionGw",
        alias = "subscription_gw",
        default,
        deserialize_with = "de_opt_i32_from_any"
    )]
    subscription_gw: Option<i32>,
}

#[derive(Debug, Default, Deserialize)]
struct ZCloudMigrateInfoWire {
    #[serde(
        alias = "migrateStatus",
        alias = "migrate_status",
        alias = "status",
        default,
        deserialize_with = "de_opt_i32_from_any"
    )]
    migrate_status: Option<i32>,
    #[serde(
        alias = "migrateLastUpdate",
        alias = "migrate_last_update",
        alias = "lastUpdate",
        alias = "last_update",
        default,
        deserialize_with = "de_opt_i64_from_any"
    )]
    migrate_last_update: Option<i64>,
}

#[derive(Debug, Default, Deserialize)]
struct ZCloudInfoWire {
    #[serde(
        alias = "expireTime",
        alias = "expire_time",
        default,
        deserialize_with = "de_opt_i64_from_any"
    )]
    expire_time: Option<i64>,
    #[serde(
        alias = "subscriptionTime",
        alias = "subscription_time",
        default,
        deserialize_with = "de_opt_i64_from_any"
    )]
    subscription_time: Option<i64>,
    #[serde(
        alias = "subscriptionGw",
        alias = "subscription_gw",
        default,
        deserialize_with = "de_opt_i32_from_any"
    )]
    subscription_gw: Option<i32>,
    #[serde(
        alias = "migrateStatus",
        alias = "migrate_status",
        default,
        deserialize_with = "de_opt_i32_from_any"
    )]
    migrate_status: Option<i32>,
    #[serde(
        alias = "migrateLastUpdate",
        alias = "migrate_last_update",
        default,
        deserialize_with = "de_opt_i64_from_any"
    )]
    migrate_last_update: Option<i64>,
    #[serde(
        alias = "subscriptionInfo",
        default,
        deserialize_with = "de_opt_json_struct"
    )]
    subscription_info: Option<ZCloudSubscriptionInfoWire>,
    #[serde(alias = "migrateInfo", default, deserialize_with = "de_opt_json_struct")]
    migrate_info: Option<ZCloudMigrateInfoWire>,
}

impl From<ZCloudInfoWire> for ZCloudInfo {
    fn from(wire: ZCloudInfoWire) -> Self {
        let sub = wire.subscription_info.as_ref();
        let mig = wire.migrate_info.as_ref();
        Self {
            expire_time: sub
                .and_then(|s| s.expire_time)
                .or(wire.expire_time)
                .unwrap_or(0),
            subscription_time: sub
                .and_then(|s| s.subscription_time)
                .or(wire.subscription_time)
                .unwrap_or(0),
            subscription_gw: sub
                .and_then(|s| s.subscription_gw)
                .or(wire.subscription_gw)
                .unwrap_or(0),
            migrate_status: mig
                .and_then(|m| m.migrate_status)
                .or(wire.migrate_status)
                .unwrap_or(0),
            migrate_last_update: mig
                .and_then(|m| m.migrate_last_update)
                .or(wire.migrate_last_update)
                .unwrap_or(0),
        }
    }
}

/// ZCloud client settings returned by `/cloudmedia/info/pc/v1/cloud-settings`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ZCloudSettings {
    #[serde(
        rename = "optIn",
        alias = "opt_in",
        default,
        deserialize_with = "de_i32_from_any"
    )]
    pub opt_in: i32,
    #[serde(
        rename = "enableCommunity",
        alias = "enable_community",
        default,
        deserialize_with = "de_bool_from_any"
    )]
    pub enable_community: bool,
}

/// Paginated ZCloud media queue page returned by `/cloudmedia/queue/pc/verify`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ZCloudVerifyPage {
    #[serde(
        alias = "listItems",
        alias = "list",
        alias = "mediaItems",
        default,
        deserialize_with = "de_vec_lenient"
    )]
    pub items: Vec<ZCloudItemRaw>,
    #[serde(
        rename = "lastNoiseId",
        alias = "last_noise_id",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub last_noise_id: String,
    #[serde(
        rename = "hasMore",
        alias = "has_more",
        default,
        deserialize_with = "de_bool_from_any"
    )]
    pub has_more: bool,
}

/// Single queued or migrated ZCloud media item.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ZCloudItemRaw {
    #[serde(
        rename = "noiseId",
        alias = "noise_id",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub noise_id: String,
    #[serde(default, deserialize_with = "de_i32_from_any")]
    pub action: i32,
    #[serde(
        rename = "actionType",
        alias = "action_type",
        default,
        deserialize_with = "de_i32_from_any"
    )]
    pub action_type: i32,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub ts: i64,
    #[serde(
        rename = "cliTs",
        alias = "cli_ts",
        default,
        deserialize_with = "de_i64_from_any"
    )]
    pub cli_ts: i64,
    #[serde(rename = "msgInfo", alias = "msg_info", default)]
    pub msg_info: serde_json::Value,
    #[serde(rename = "mediaInfo", alias = "media_info", default)]
    pub media_info: serde_json::Value,
    #[serde(rename = "encryptInfo", alias = "encrypt_info", default)]
    pub encrypt_info: serde_json::Value,
}

/// Member entry inside [`ZFamilyProfile`].
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ZFamilyMember {
    #[serde(alias = "userId", alias = "user_id", default, deserialize_with = "de_string_from_any")]
    pub uid: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub status: String,
    #[serde(
        rename = "displayName",
        alias = "display_name",
        alias = "dName",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub display_name: String,
    #[serde(alias = "avt", default, deserialize_with = "de_string_from_any")]
    pub avatar: String,
}

/// ZFamily shared cloud group profile returned by `/zfamily/pc/family-profile/v1/family`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ZFamilyProfile {
    #[serde(
        rename = "managerUid",
        alias = "manager_uid",
        alias = "ownerUid",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub manager_uid: String,
    #[serde(default, deserialize_with = "de_vec_lenient")]
    pub members: Vec<ZFamilyMember>,
}

/// Per-member storage consumption item returned by `/cloudmedia/info/pc/v1/family-usage`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ZFamilyUsageItem {
    #[serde(alias = "userId", alias = "user_id", default, deserialize_with = "de_string_from_any")]
    pub uid: String,
    #[serde(alias = "totalUsage", default, deserialize_with = "de_i64_from_any")]
    pub usage: i64,
}

// ---------------------------------------------------------------------------
// ZaloClient ZCloud / ZFamily Methods
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
enum ZCloudScope {
    ZCloud,
    ZFamily,
}

#[derive(Debug, Clone, Copy)]
enum EnvelopeHttpMethod {
    Get,
    PostForm,
}

#[derive(Debug, Deserialize)]
struct ZCloudEnvelope {
    #[serde(
        alias = "error",
        alias = "errorCode",
        default,
        deserialize_with = "de_i64_from_any"
    )]
    error_code: i64,
    #[serde(
        alias = "errorMessage",
        alias = "msg",
        default,
        deserialize_with = "de_string_from_any"
    )]
    error_message: String,
    #[serde(default)]
    data: serde_json::Value,
}

impl ZaloClient {
    fn zcloud_base(&self) -> &str {
        resolve_service_base(
            self.service_map(),
            &self.service_map().zcloud,
            "zcloud",
            DEFAULT_ZCLOUD_BASE,
        )
    }

    fn zfamily_base(&self) -> &str {
        resolve_service_base(
            self.service_map(),
            &self.service_map().zfamily,
            "zfamily",
            DEFAULT_ZFAMILY_BASE,
        )
    }

    fn backup_pc2mb_base(&self) -> &str {
        resolve_service_base(
            self.service_map(),
            &self.service_map().backuppcmobile,
            "backuppcmobile",
            DEFAULT_BACKUP_PC2MB_BASE,
        )
    }

    fn auth_base(&self) -> &str {
        resolve_service_base(self.service_map(), &[], "auth", DEFAULT_AUTH_BASE)
    }

    /// Fetches and caches ZCloud temporary viewer credentials (`GET {auth}/api/getCloudViewerKey`).
    pub async fn fetch_cloud_viewer_keys(&self) -> Result<ZCloudViewerKeys> {
        let url_str = format!("{}/api/getCloudViewerKey", self.auth_base());
        let val = self.get_plain_value(&url_str).await?;
        let keys = parse_viewer_keys(val)?;
        self.store_zcloud_keys(keys.viewer_key.clone(), keys.enk.clone());
        Ok(keys)
    }

    /// Fetches and caches ZFamily temporary viewer credentials (`GET {auth}/api/getFamilyViewerKey`).
    pub async fn fetch_family_viewer_keys(&self) -> Result<ZCloudViewerKeys> {
        let url_str = format!("{}/api/getFamilyViewerKey", self.auth_base());
        let val = self.get_plain_value(&url_str).await?;
        let keys = parse_viewer_keys(val)?;
        self.store_zfamily_keys(keys.viewer_key.clone(), keys.enk.clone());
        Ok(keys)
    }

    /// Requests the personal cloud RSA key bundle (`GET {zcloud}/personalcloud_key/req_cloud_key`, encrypted with `zpw_enk`).
    pub async fn request_cloud_key(
        &self,
        device_name: &str,
        session_id: &str,
    ) -> Result<serde_json::Value> {
        let url_str = format!("{}/personalcloud_key/req_cloud_key", self.zcloud_base());
        let params = build_request_cloud_key_params(device_name, session_id, self.imei());
        self.get_encrypted_value(&url_str, &params, &[]).await
    }

    /// Verifies and paginates ZCloud media queue items (`GET {zcloud}/cloudmedia/queue/pc/verify`).
    pub async fn verify_cloud_queue(
        &self,
        last_noise_id: &str,
        load_type: i32,
        list_noise_ids: &[String],
        tracking_source: i32,
    ) -> Result<ZCloudVerifyPage> {
        let url_str = format!("{}/cloudmedia/queue/pc/verify", self.zcloud_base());
        let params = build_verify_cloud_queue_params(
            last_noise_id,
            load_type,
            list_noise_ids,
            tracking_source,
        );
        let val = self
            .zcloud_envelope_request(ZCloudScope::ZCloud, EnvelopeHttpMethod::Get, &url_str, &params)
            .await?;
        parse_verify_page(val)
    }

    /// Resolves download URLs for queued ZCloud `noise_ids` (`GET {zcloud}/cloudmedia/downloadurls/pc/v1`).
    pub async fn get_cloud_download_urls(
        &self,
        noise_ids: &[String],
    ) -> Result<HashMap<String, String>> {
        if noise_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let url_str = format!("{}/cloudmedia/downloadurls/pc/v1", self.zcloud_base());
        let params = build_download_urls_params(noise_ids);
        let val = self
            .zcloud_envelope_request(ZCloudScope::ZCloud, EnvelopeHttpMethod::Get, &url_str, &params)
            .await?;
        Ok(parse_download_urls_map(val))
    }

    /// Resets the ZCloud verification queue state (`GET {zcloud}/cloudmedia/queue/pc/reset`).
    pub async fn reset_zcloud_queue(&self) -> Result<serde_json::Value> {
        let url_str = format!("{}/cloudmedia/queue/pc/reset", self.zcloud_base());
        self.zcloud_envelope_request(
            ZCloudScope::ZCloud,
            EnvelopeHttpMethod::Get,
            &url_str,
            &serde_json::json!({}),
        )
        .await
    }

    /// Submits encrypted `mediaExtInfo` entries (`POST {zcloud}/cloudmedia/queue/pc/submitMediaExtInfo`), returning failed `noiseIdsErr`.
    pub async fn submit_cloud_media_ext_info(
        &self,
        info: &[serde_json::Value],
    ) -> Result<Vec<String>> {
        let url_str = format!("{}/cloudmedia/queue/pc/submitMediaExtInfo", self.zcloud_base());
        let params = serde_json::json!({ "info": info });
        let val = self
            .zcloud_envelope_request(
                ZCloudScope::ZCloud,
                EnvelopeHttpMethod::PostForm,
                &url_str,
                &params,
            )
            .await?;
        Ok(parse_noise_ids_err(val))
    }

    /// Acknowledges a ZCloud verification onboarding action (`POST {zcloud}/cloudmedia/onboarding/pc/ack/v2`).
    pub async fn submit_cloud_verify_action(
        &self,
        action_type: &str,
    ) -> Result<serde_json::Value> {
        let params = build_submit_cloud_verify_action_params(action_type)?;
        let url_str = format!("{}/cloudmedia/onboarding/pc/ack/v2", self.zcloud_base());
        self.zcloud_envelope_request(
            ZCloudScope::ZCloud,
            EnvelopeHttpMethod::PostForm,
            &url_str,
            &params,
        )
        .await
    }

    /// Fetches overall ZCloud plan and storage usage (`GET {zcloud}/cloudmedia/info/pc/v2/usage`).
    pub async fn get_zcloud_usage_v2(&self) -> Result<ZCloudUsage> {
        let url_str = format!("{}/cloudmedia/info/pc/v2/usage", self.zcloud_base());
        let val = self
            .zcloud_envelope_request(
                ZCloudScope::ZCloud,
                EnvelopeHttpMethod::Get,
                &url_str,
                &serde_json::json!({}),
            )
            .await?;
        parse_unwrapped_json(val)
    }

    /// Fetches MyCloud storage usage (`GET {zcloud}/cloudmedia/info/pc/v1/usage-mycloud`).
    pub async fn get_mycloud_usage(&self) -> Result<ZCloudUsage> {
        let url_str = format!("{}/cloudmedia/info/pc/v1/usage-mycloud", self.zcloud_base());
        let val = self
            .zcloud_envelope_request(
                ZCloudScope::ZCloud,
                EnvelopeHttpMethod::Get,
                &url_str,
                &serde_json::json!({}),
            )
            .await?;
        parse_unwrapped_json(val)
    }

    /// Fetches ZCloud subscription and migration metadata (`GET {zcloud}/zalocloud/cloudinfopcweb/v1/info`).
    pub async fn get_cloud_info(&self) -> Result<ZCloudInfo> {
        let url_str = format!("{}/zalocloud/cloudinfopcweb/v1/info", self.zcloud_base());
        let val = self
            .zcloud_envelope_request(
                ZCloudScope::ZCloud,
                EnvelopeHttpMethod::Get,
                &url_str,
                &serde_json::json!({}),
            )
            .await?;
        parse_unwrapped_json(val)
    }

    /// Fetches ZCloud client opt-in and community settings (`GET {zcloud}/cloudmedia/info/pc/v1/cloud-settings`).
    pub async fn get_cloud_settings(&self) -> Result<ZCloudSettings> {
        let url_str = format!("{}/cloudmedia/info/pc/v1/cloud-settings", self.zcloud_base());
        let val = self
            .zcloud_envelope_request(
                ZCloudScope::ZCloud,
                EnvelopeHttpMethod::Get,
                &url_str,
                &serde_json::json!({}),
            )
            .await?;
        parse_unwrapped_json(val)
    }

    /// Fetches ZFamily group profile using `zfamily-viewer-key` and `familyEnk` (`GET {zfamily}/zfamily/pc/family-profile/v1/family`).
    pub async fn get_family_profile(&self) -> Result<ZFamilyProfile> {
        let url_str = format!("{}/zfamily/pc/family-profile/v1/family", self.zfamily_base());
        let val = self
            .zcloud_envelope_request(
                ZCloudScope::ZFamily,
                EnvelopeHttpMethod::Get,
                &url_str,
                &serde_json::json!({}),
            )
            .await?;
        parse_unwrapped_json(val)
    }

    /// Fetches per-member ZFamily storage usage (`GET {zcloud}/cloudmedia/info/pc/v1/family-usage`).
    pub async fn get_family_usage(&self) -> Result<Vec<ZFamilyUsageItem>> {
        let url_str = format!("{}/cloudmedia/info/pc/v1/family-usage", self.zcloud_base());
        let val = self
            .zcloud_envelope_request(
                ZCloudScope::ZCloud,
                EnvelopeHttpMethod::Get,
                &url_str,
                &serde_json::json!({}),
            )
            .await?;
        parse_family_usage(val)
    }

    /// Allocates upload endpoint URLs for ZCloud migration (`GET {zcloud}/zalocloud/migration/v1/getuploadurl`).
    pub async fn get_cloud_upload_urls(&self, count: usize) -> Result<Vec<String>> {
        if count == 0 {
            return Ok(Vec::new());
        }
        let url_str = format!("{}/zalocloud/migration/v1/getuploadurl", self.zcloud_base());
        let params = build_upload_urls_params(count);
        let val = self
            .zcloud_envelope_request(ZCloudScope::ZCloud, EnvelopeHttpMethod::Get, &url_str, &params)
            .await?;
        Ok(parse_upload_urls(val))
    }

    /// Uploads one migration chunk (`POST {upload_url}?{common}&params={98yS}`), handling `-600` chunk ack and `-904 FileIsDone` encrypted `data`.
    #[allow(clippy::too_many_arguments)]
    pub async fn upload_cloud_chunk(
        &self,
        upload_url: &str,
        filesize: u64,
        offset: u64,
        chunk_bytes: Vec<u8>,
        msi_json: &str,
        ex_inf_b64: &str,
        ex_eci: &str,
        final_mdck_json: Option<&str>,
        final_eci: Option<&str>,
    ) -> Result<serde_json::Value> {
        if upload_url.trim().is_empty() {
            return Err(ZaloError::InvalidArgument(
                "upload_url cannot be empty".into(),
            ));
        }

        let params_str = build_upload_chunk_params(filesize, offset).to_string();

        let (mut viewer_key, mut enk) = self.ensure_scope_keys(ZCloudScope::ZCloud, false).await?;
        for attempt in 0..2 {
            let enc = encrypt_zcloud_envelope(&enk, &params_str)?;
            let url = self
                .http
                .make_url(upload_url.trim(), &[("params", enc.as_str())], true)?;
            let headers = build_upload_chunk_headers(
                &viewer_key,
                msi_json,
                ex_inf_b64,
                ex_eci,
                final_mdck_json,
                final_eci,
            )?;
            let part = Part::bytes(chunk_bytes.clone())
                .file_name("chunk.bin")
                .mime_str("application/octet-stream")
                .map_err(|e| ZaloError::InvalidArgument(e.to_string()))?;
            let form = Form::new().part("chunkContent", part);
            let resp = self.http.post_multipart(url, form, Some(headers)).await?;

            let status = resp.status();
            let text = resp.text().await?;
            if (status.as_u16() == 401 || status.as_u16() == 403) && attempt == 0 {
                (viewer_key, enk) = self.ensure_scope_keys(ZCloudScope::ZCloud, true).await?;
                continue;
            }
            if !status.is_success() {
                return Err(ZaloError::api(
                    Some(i64::from(status.as_u16())),
                    format!("HTTP request failed with status {status}: {text}"),
                ));
            }
            let outer: ZCloudEnvelope = serde_json::from_str(&text)?;
            if is_viewer_key_expired_code(outer.error_code) && attempt == 0 {
                (viewer_key, enk) = self.ensure_scope_keys(ZCloudScope::ZCloud, true).await?;
                continue;
            }
            if !matches!(
                outer.error_code,
                0 | ZCLOUD_CODE_CHUNK_ACK | ZCLOUD_CODE_FILE_IS_DONE
            ) {
                return Err(ZaloError::api(Some(outer.error_code), outer.error_message));
            }

            let decoded_data = match decrypt_envelope_data_if_string(&enk, outer.data) {
                Ok(val) => val,
                Err(_) if attempt == 0 => {
                    (viewer_key, enk) = self.ensure_scope_keys(ZCloudScope::ZCloud, true).await?;
                    continue;
                }
                Err(err) => return Err(err),
            };
            let (effective_code, effective_message, effective_data) = if let Some(inner_code) =
                decoded_data
                    .get("error_code")
                    .or_else(|| decoded_data.get("errorCode"))
                    .and_then(value_to_i64_opt)
            {
                if !matches!(
                    inner_code,
                    0 | ZCLOUD_CODE_CHUNK_ACK | ZCLOUD_CODE_FILE_IS_DONE
                ) {
                    if is_viewer_key_expired_code(inner_code) && attempt == 0 {
                        (viewer_key, enk) =
                            self.ensure_scope_keys(ZCloudScope::ZCloud, true).await?;
                        continue;
                    }
                    let msg = decoded_data
                        .get("error_message")
                        .or_else(|| decoded_data.get("errorMessage"))
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| {
                            if outer.error_message.trim().is_empty() {
                                "ZCloud upload chunk failed"
                            } else {
                                outer.error_message.as_str()
                            }
                        });
                    return Err(ZaloError::api(Some(inner_code), msg));
                }
                let inner_msg = decoded_data
                    .get("error_message")
                    .or_else(|| decoded_data.get("errorMessage"))
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
                    .unwrap_or_else(|| outer.error_message.clone());
                let code = if outer.error_code == 0 {
                    inner_code
                } else {
                    outer.error_code
                };
                let data = match decoded_data.get("data") {
                    Some(inner_data) => normalize_empty_value(inner_data.clone()),
                    None => decoded_data,
                };
                (code, inner_msg, data)
            } else {
                (outer.error_code, outer.error_message, decoded_data)
            };
            return match effective_code {
                0 => Ok(serde_json::json!({
                    "error_code": 0,
                    "error_message": effective_message,
                    "data": effective_data,
                })),
                ZCLOUD_CODE_CHUNK_ACK => Ok(serde_json::json!({
                    "error_code": ZCLOUD_CODE_CHUNK_ACK,
                    "error_message": effective_message,
                    "chunk_ack": true,
                    "offset": offset,
                    "data": effective_data,
                })),
                ZCLOUD_CODE_FILE_IS_DONE => Ok(serde_json::json!({
                    "error_code": ZCLOUD_CODE_FILE_IS_DONE,
                    "error_message": effective_message,
                    "file_is_done": true,
                    "data": effective_data,
                })),
                code => Err(ZaloError::api(Some(code), effective_message)),
            };
        }

        Err(ZaloError::api(
            Some(ZCLOUD_ERR_VIEWER_EXPIRED),
            "ZCloud viewer key expired after retry",
        ))
    }

    /// Triggers recent-message migration to ZCloud (`POST {zcloud}/zalocloud/migration/v1/migraterecent`).
    pub async fn migrate_recent_to_zcloud(
        &self,
        payload: &serde_json::Value,
    ) -> Result<Option<ZCloudItemRaw>> {
        let url_str = format!("{}/zalocloud/migration/v1/migraterecent", self.zcloud_base());
        let val = self
            .zcloud_envelope_request(
                ZCloudScope::ZCloud,
                EnvelopeHttpMethod::PostForm,
                &url_str,
                payload,
            )
            .await?;
        parse_migrate_recent_item(val)
    }

    /// Downloads raw ZCloud media bytes, stripping any `pcloudsession` query parameter and attaching `cloud-viewer-key`.
    pub async fn download_zcloud_bytes(&self, download_url: &str) -> Result<Vec<u8>> {
        if download_url.trim().is_empty() {
            return Err(ZaloError::InvalidArgument(
                "download_url cannot be empty".into(),
            ));
        }
        let clean_url = strip_pcloudsession_query(download_url)?;
        let (mut viewer_key, _) = self.ensure_scope_keys(ZCloudScope::ZCloud, false).await?;
        for attempt in 0..2 {
            let headers = build_viewer_headers(ZCloudScope::ZCloud, &viewer_key)?;
            let resp = self.http.get(clean_url.clone(), Some(headers)).await?;
            let status = resp.status();
            if (status.as_u16() == 401 || status.as_u16() == 403) && attempt == 0 {
                (viewer_key, _) = self.ensure_scope_keys(ZCloudScope::ZCloud, true).await?;
                continue;
            }
            if !status.is_success() {
                let text = resp.text().await.unwrap_or_default();
                return Err(ZaloError::api(
                    Some(i64::from(status.as_u16())),
                    format!("ZCloud download failed with status {status}: {text}"),
                ));
            }
            return Ok(resp.bytes().await?.to_vec());
        }
        Err(ZaloError::api(
            Some(401),
            "ZCloud download unauthorized after viewer key refresh",
        ))
    }

    /// Uploads an original-quality photo chunk to ZCloud (`POST {zcloud_up_file}/api/{message|group}/zcloud-upload/photo`).
    #[allow(clippy::too_many_arguments)]
    pub async fn upload_zcloud_original_photo(
        &self,
        dest_id: &str,
        is_group: bool,
        chunk_id: i32,
        total_chunk: i32,
        total_size: u64,
        client_id: i64,
        filename: &str,
        bytes: Vec<u8>,
    ) -> Result<serde_json::Value> {
        let clean_dest = dest_id.trim();
        let clean_name = filename.trim();
        if clean_dest.is_empty() || clean_name.is_empty() || bytes.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "dest_id, filename, and bytes are required".into(),
            ));
        }
        let base = self
            .service_map()
            .pick_with_extra(&self.service_map().zcloud_up_file, "zcloud_up_file")?
            .trim_end_matches('/');

        let mut params = serde_json::Map::new();
        let (endpoint, type_param) = if is_group {
            let gid = clean_dest.strip_prefix('g').unwrap_or(clean_dest);
            params.insert("grid".into(), serde_json::json!(gid));
            (format!("{base}/api/group/zcloud-upload/photo"), "11")
        } else {
            params.insert("toid".into(), serde_json::json!(clean_dest));
            (format!("{base}/api/message/zcloud-upload/photo"), "2")
        };
        params.insert("chunkId".into(), serde_json::json!(chunk_id));
        params.insert("totalChunk".into(), serde_json::json!(total_chunk));
        params.insert("totalSize".into(), serde_json::json!(total_size));
        params.insert("clientId".into(), serde_json::json!(client_id));
        params.insert("fileName".into(), serde_json::json!(clean_name));
        params.insert("imei".into(), serde_json::json!(self.imei()));

        let encrypted =
            crypto::encode_aes(self.secret_key(), &serde_json::Value::Object(params).to_string())?;
        let url = self.http.make_url(
            &endpoint,
            &[("type", type_param), ("params", encrypted.as_str())],
            true,
        )?;
        let part = Part::bytes(bytes)
            .file_name(clean_name.to_string())
            .mime_str("application/octet-stream")
            .map_err(|e| ZaloError::InvalidArgument(e.to_string()))?;
        let form = Form::new().part("chunkContent", part);
        let resp = self.http.post_multipart(url, form, None).await?;
        self.http
            .resolve_zalo_value(resp, Some(self.secret_key()))
            .await
    }

    /// Uploads one backup chunk for PC-to-mobile backup (`POST {backuppcmobile}/api/backuppc2mb/upload`).
    #[allow(clippy::too_many_arguments)]
    pub async fn upload_backup_pc2mb_chunk(
        &self,
        bkid: &str,
        chunk_id: usize,
        total_chunk: usize,
        size: usize,
        is_last: bool,
        bytes: Vec<u8>,
    ) -> Result<serde_json::Value> {
        let clean_bkid = bkid.trim();
        if clean_bkid.is_empty() || bytes.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "bkid and bytes are required".into(),
            ));
        }
        let endpoint = format!("{}/api/backuppc2mb/upload", self.backup_pc2mb_base());
        let params = build_backup_pc2mb_params(
            clean_bkid,
            chunk_id,
            total_chunk,
            size,
            is_last,
            self.imei(),
        );
        let encrypted = crypto::encode_aes(self.secret_key(), &params.to_string())?;
        let url = self.http.make_url(&endpoint, &[], true)?;
        let part = Part::bytes(bytes)
            .file_name(format!("{clean_bkid}_{chunk_id}.bin"))
            .mime_str("application/octet-stream")
            .map_err(|e| ZaloError::InvalidArgument(e.to_string()))?;
        let form = Form::new()
            .text("param", encrypted)
            .part("file_data", part);
        let resp = self.http.post_multipart(url, form, None).await?;
        self.http
            .resolve_zalo_value(resp, Some(self.secret_key()))
            .await
    }

    async fn ensure_scope_keys(
        &self,
        scope: ZCloudScope,
        force_refresh: bool,
    ) -> Result<(String, String)> {
        if !force_refresh {
            let cached = match scope {
                ZCloudScope::ZCloud => self.cached_zcloud_keys(),
                ZCloudScope::ZFamily => self.cached_zfamily_keys(),
            };
            if let Some((vk, enk)) = cached
                && !vk.trim().is_empty()
                && !enk.trim().is_empty()
            {
                return Ok((vk, enk));
            }
        }

        let keys = match scope {
            ZCloudScope::ZCloud => self.fetch_cloud_viewer_keys().await?,
            ZCloudScope::ZFamily => self.fetch_family_viewer_keys().await?,
        };
        Ok((keys.viewer_key, keys.enk))
    }

    async fn zcloud_envelope_request(
        &self,
        scope: ZCloudScope,
        method: EnvelopeHttpMethod,
        base_url: &str,
        params: &serde_json::Value,
    ) -> Result<serde_json::Value> {
        let params_str = params.to_string();
        let (mut viewer_key, mut enk) = self.ensure_scope_keys(scope, false).await?;

        for attempt in 0..2 {
            let headers = build_viewer_headers(scope, &viewer_key)?;
            let resp = match method {
                EnvelopeHttpMethod::Get => {
                    let url =
                        build_zcloud_envelope_get_url(&self.http, base_url, &enk, params)?;
                    self.http.get(url, Some(headers)).await?
                }
                EnvelopeHttpMethod::PostForm => {
                    let encrypted_params = encrypt_zcloud_envelope(&enk, &params_str)?;
                    let url = self.http.make_url(base_url, &[], true)?;
                    self.http
                        .post_form(url, &[("params", encrypted_params.as_str())], Some(headers))
                        .await?
                }
            };

            let status = resp.status();
            let text = resp.text().await?;
            if (status.as_u16() == 401 || status.as_u16() == 403) && attempt == 0 {
                (viewer_key, enk) = self.ensure_scope_keys(scope, true).await?;
                continue;
            }
            if !status.is_success() {
                return Err(ZaloError::api(
                    Some(i64::from(status.as_u16())),
                    format!("HTTP request failed with status {status}: {text}"),
                ));
            }

            let outer: ZCloudEnvelope = serde_json::from_str(&text)?;
            if outer.error_code != 0 {
                if is_viewer_key_expired_code(outer.error_code) && attempt == 0 {
                    (viewer_key, enk) = self.ensure_scope_keys(scope, true).await?;
                    continue;
                }
                return Err(ZaloError::api(Some(outer.error_code), outer.error_message));
            }

            let inner_val = match decrypt_envelope_data_if_string(&enk, outer.data) {
                Ok(val) => val,
                Err(_) if attempt == 0 => {
                    (viewer_key, enk) = self.ensure_scope_keys(scope, true).await?;
                    continue;
                }
                Err(err) => return Err(err),
            };
            if let Some(inner_code) = inner_val
                .get("error_code")
                .or_else(|| inner_val.get("errorCode"))
                .and_then(value_to_i64_opt)
            {
                if inner_code != 0 {
                    if is_viewer_key_expired_code(inner_code) && attempt == 0 {
                        (viewer_key, enk) = self.ensure_scope_keys(scope, true).await?;
                        continue;
                    }
                    let msg = inner_val
                        .get("error_message")
                        .or_else(|| inner_val.get("errorMessage"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("ZCloud request failed");
                    return Err(ZaloError::api(Some(inner_code), msg));
                }
                if let Some(inner_data) = inner_val.get("data") {
                    return Ok(normalize_empty_value(inner_data.clone()));
                }
            }

            return Ok(normalize_empty_value(inner_val));
        }

        Err(ZaloError::api(
            Some(ZCLOUD_ERR_VIEWER_EXPIRED),
            "ZCloud viewer key expired after retry",
        ))
    }
}

// ---------------------------------------------------------------------------
// Internal Crypto & Parsing Helpers
// ---------------------------------------------------------------------------

fn de_opt_i64_from_any<'de, D>(deserializer: D) -> std::result::Result<Option<i64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let opt = Option::<serde_json::Value>::deserialize(deserializer)?;
    match opt {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(ref s)) if s.trim().is_empty() => Ok(None),
        Some(val) => de_i64_from_any(val)
            .map(Some)
            .map_err(serde::de::Error::custom),
    }
}

fn de_opt_json_struct<'de, D, T>(deserializer: D) -> std::result::Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    let opt = Option::<serde_json::Value>::deserialize(deserializer)?;
    match opt {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(ref s)) if s.trim().is_empty() => Ok(None),
        Some(serde_json::Value::String(s)) => {
            serde_json::from_str::<T>(s.trim()).map(Some).map_err(serde::de::Error::custom)
        }
        Some(val) => serde_json::from_value::<T>(val)
            .map(Some)
            .map_err(serde::de::Error::custom),
    }
}

fn build_request_cloud_key_params(
    device_name: &str,
    session_id: &str,
    imei: &str,
) -> serde_json::Value {
    serde_json::json!({
        "device_name": device_name.trim(),
        "session_id": session_id.trim(),
        "imei": imei,
    })
}

fn build_verify_cloud_queue_params(
    last_noise_id: &str,
    load_type: i32,
    list_noise_ids: &[String],
    tracking_source: i32,
) -> serde_json::Value {
    serde_json::json!({
        "lastNoiseId": last_noise_id,
        "loadType": load_type,
        "listNoiseIds": list_noise_ids,
        "tracking_source": tracking_source,
    })
}

fn build_download_urls_params(noise_ids: &[String]) -> serde_json::Value {
    serde_json::json!({ "list_noise_ids": noise_ids })
}

fn build_submit_cloud_verify_action_params(action_type: &str) -> Result<serde_json::Value> {
    let clean = action_type.trim();
    if clean.is_empty() {
        return Err(ZaloError::InvalidArgument(
            "action_type cannot be empty".into(),
        ));
    }
    Ok(serde_json::json!({ "type": clean }))
}

fn build_upload_urls_params(count: usize) -> serde_json::Value {
    serde_json::json!({ "number_of_files": count })
}

fn build_upload_chunk_params(filesize: u64, offset: u64) -> serde_json::Value {
    serde_json::json!({
        "filesize": filesize,
        "offset": offset,
    })
}

fn build_upload_chunk_headers(
    viewer_key: &str,
    msi_json: &str,
    ex_inf_b64: &str,
    ex_eci: &str,
    final_mdck_json: Option<&str>,
    final_eci: Option<&str>,
) -> Result<HeaderMap> {
    let mut headers = build_viewer_headers(ZCloudScope::ZCloud, viewer_key)?;
    insert_header(&mut headers, "x-zl-msi", msi_json)?;
    insert_header(&mut headers, "x-zl-ex-inf", ex_inf_b64)?;
    insert_header(&mut headers, "x-zl-ex-eci", ex_eci)?;
    if let Some(mdck) = final_mdck_json {
        insert_header(&mut headers, "x-zl-mdck", mdck)?;
    }
    if let Some(eci) = final_eci {
        insert_header(&mut headers, "x-zl-eci", eci)?;
    }
    Ok(headers)
}

fn insert_header(headers: &mut HeaderMap, name: &'static str, value: &str) -> Result<()> {
    let header_name = http::header::HeaderName::from_static(name);
    let header_val = HeaderValue::from_str(value)
        .map_err(|e| ZaloError::InvalidArgument(format!("Invalid {name} header: {e}")))?;
    headers.insert(header_name, header_val);
    Ok(())
}

fn build_backup_pc2mb_params(
    bkid: &str,
    chunk_id: usize,
    total_chunk: usize,
    size: usize,
    is_last: bool,
    imei: &str,
) -> serde_json::Value {
    serde_json::json!({
        "bkid": bkid,
        "chunkId": chunk_id,
        "totalChunk": total_chunk,
        "size": size,
        "isLast": is_last,
        "imei": imei,
    })
}

fn is_empty_params(params: &serde_json::Value) -> bool {
    match params {
        serde_json::Value::Null => true,
        serde_json::Value::Object(map) => map.is_empty(),
        serde_json::Value::String(s) => s.trim().is_empty() || s.trim() == "{}",
        _ => false,
    }
}

fn build_zcloud_envelope_get_url(
    http: &crate::http::ZaloHttp,
    base_url: &str,
    enk: &str,
    params: &serde_json::Value,
) -> Result<Url> {
    if is_empty_params(params) {
        http.make_url(base_url, &[], true)
    } else {
        let encrypted_params = encrypt_zcloud_envelope(enk, &params.to_string())?;
        http.make_url(base_url, &[("params", encrypted_params.as_str())], true)
    }
}

fn decode_b64(input: &str, label: &str) -> Result<Vec<u8>> {
    STANDARD
        .decode(input.trim())
        .map_err(|e| ZaloError::Crypto(format!("Invalid base64 {label}: {e}")))
}

fn encrypt_aes_cbc_with_iv(key: &[u8], iv: &[u8; 16], plaintext: &[u8]) -> Result<Vec<u8>> {
    match key.len() {
        16 => Ok(cbc::Encryptor::<aes::Aes128>::new_from_slices(key, iv)
            .map_err(|e| ZaloError::Crypto(format!("AES-128-CBC init error: {e}")))?
            .encrypt_padded_vec_mut::<Pkcs7>(plaintext)),
        24 => Ok(cbc::Encryptor::<aes::Aes192>::new_from_slices(key, iv)
            .map_err(|e| ZaloError::Crypto(format!("AES-192-CBC init error: {e}")))?
            .encrypt_padded_vec_mut::<Pkcs7>(plaintext)),
        32 => Ok(cbc::Encryptor::<aes::Aes256>::new_from_slices(key, iv)
            .map_err(|e| ZaloError::Crypto(format!("AES-256-CBC init error: {e}")))?
            .encrypt_padded_vec_mut::<Pkcs7>(plaintext)),
        n => Err(ZaloError::Crypto(format!(
            "Unsupported ZCloud AES-CBC key length: {n} bytes (expected 16, 24, or 32)"
        ))),
    }
}

fn decrypt_aes_cbc_with_iv(key: &[u8], iv: &[u8; 16], ciphertext: &[u8]) -> Result<Vec<u8>> {
    match key.len() {
        16 => cbc::Decryptor::<aes::Aes128>::new_from_slices(key, iv)
            .map_err(|e| ZaloError::Crypto(format!("AES-128-CBC init error: {e}")))?
            .decrypt_padded_vec_mut::<Pkcs7>(ciphertext)
            .map_err(|e| ZaloError::Crypto(format!("AES-128-CBC decrypt error: {e}"))),
        24 => cbc::Decryptor::<aes::Aes192>::new_from_slices(key, iv)
            .map_err(|e| ZaloError::Crypto(format!("AES-192-CBC init error: {e}")))?
            .decrypt_padded_vec_mut::<Pkcs7>(ciphertext)
            .map_err(|e| ZaloError::Crypto(format!("AES-192-CBC decrypt error: {e}"))),
        32 => cbc::Decryptor::<aes::Aes256>::new_from_slices(key, iv)
            .map_err(|e| ZaloError::Crypto(format!("AES-256-CBC init error: {e}")))?
            .decrypt_padded_vec_mut::<Pkcs7>(ciphertext)
            .map_err(|e| ZaloError::Crypto(format!("AES-256-CBC decrypt error: {e}"))),
        n => Err(ZaloError::Crypto(format!(
            "Unsupported ZCloud AES-CBC key length: {n} bytes (expected 16, 24, or 32)"
        ))),
    }
}

fn decrypt_aes256_gcm_detached(
    key: &[u8],
    iv: &[u8; 12],
    ct: &[u8],
    tag: &[u8],
) -> Result<Vec<u8>> {
    let cipher = Aes256Gcm::new_from_slice(key)
        .map_err(|e| ZaloError::Crypto(format!("AES-256-GCM key error: {e}")))?;
    let mut combined = Vec::with_capacity(ct.len() + tag.len());
    combined.extend_from_slice(ct);
    combined.extend_from_slice(tag);
    cipher
        .decrypt(iv.into(), combined.as_slice())
        .map_err(|_| ZaloError::Crypto("AES-256-GCM authentication failed".into()))
}

fn resolve_service_base<'a>(
    map: &'a ZpwServiceMap,
    urls: &'a [String],
    extra_key: &str,
    default: &'a str,
) -> &'a str {
    if let Some(u) = urls.iter().map(String::as_str).find(|s| !s.trim().is_empty()) {
        return u.trim().trim_end_matches('/');
    }
    if let Some(serde_json::Value::Array(arr)) = map.extra.get(extra_key)
        && let Some(u) = arr
            .iter()
            .filter_map(|v| v.as_str())
            .find(|s| !s.trim().is_empty())
    {
        return u.trim().trim_end_matches('/');
    }
    default
}

fn build_viewer_headers(scope: ZCloudScope, viewer_key: &str) -> Result<HeaderMap> {
    let header_name = match scope {
        ZCloudScope::ZCloud => "cloud-viewer-key",
        ZCloudScope::ZFamily => "zfamily-viewer-key",
    };
    let val = HeaderValue::from_str(viewer_key.trim())
        .map_err(|e| ZaloError::InvalidArgument(format!("Invalid viewer key header: {e}")))?;
    let mut headers = HeaderMap::new();
    headers.insert(header_name, val);
    Ok(headers)
}

fn is_viewer_key_expired_code(code: i64) -> bool {
    code == ZCLOUD_ERR_VIEWER_EXPIRED || code == ZCLOUD_ERR_INVALID_VIEWER_KEY
}

fn decrypt_envelope_data_if_string(enk: &str, data: serde_json::Value) -> Result<serde_json::Value> {
    match data {
        serde_json::Value::String(ref s) if !s.trim().is_empty() => {
            let plain = decrypt_zcloud_envelope(enk, s.trim())?;
            let trimmed = plain.trim();
            if trimmed.is_empty() {
                Ok(serde_json::Value::Null)
            } else {
                Ok(serde_json::from_str(trimmed)?)
            }
        }
        other => Ok(normalize_empty_value(other)),
    }
}

fn normalize_empty_value(val: serde_json::Value) -> serde_json::Value {
    match val {
        serde_json::Value::String(ref s) if s.trim().is_empty() => serde_json::Value::Null,
        other => other,
    }
}

fn value_to_i64_opt(val: &serde_json::Value) -> Option<i64> {
    match val {
        serde_json::Value::Number(n) => n.as_i64(),
        serde_json::Value::String(s) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn parse_value_if_json_str(val: serde_json::Value) -> Result<Option<serde_json::Value>> {
    match val {
        serde_json::Value::Null => Ok(None),
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(serde_json::from_str(trimmed)?))
            }
        }
        other => Ok(Some(other)),
    }
}

fn parse_unwrapped_json<T: Default + serde::de::DeserializeOwned>(
    val: serde_json::Value,
) -> Result<T> {
    let Some(parsed) = parse_value_if_json_str(val)? else {
        return Ok(T::default());
    };
    Ok(serde_json::from_value(parsed)?)
}

fn parse_viewer_keys(val: serde_json::Value) -> Result<ZCloudViewerKeys> {
    let Some(parsed) = parse_value_if_json_str(val)? else {
        return Err(ZaloError::api(
            None,
            "Empty response when fetching ZCloud/ZFamily viewer keys",
        ));
    };
    let keys: ZCloudViewerKeys = serde_json::from_value(parsed)?;
    if keys.viewer_key.trim().is_empty() || keys.enk.trim().is_empty() {
        return Err(ZaloError::api(
            None,
            "Missing viewer_key or enk in viewer key response",
        ));
    }
    Ok(keys)
}

fn parse_verify_page(val: serde_json::Value) -> Result<ZCloudVerifyPage> {
    let Some(parsed) = parse_value_if_json_str(val)? else {
        return Ok(ZCloudVerifyPage::default());
    };
    if let serde_json::Value::Array(_) = &parsed {
        let items: Vec<ZCloudItemRaw> = serde_json::from_value(parsed)?;
        return Ok(ZCloudVerifyPage {
            items,
            last_noise_id: String::new(),
            has_more: false,
        });
    }
    Ok(serde_json::from_value(parsed)?)
}

fn parse_download_urls_map(val: serde_json::Value) -> HashMap<String, String> {
    let Some(parsed) = parse_value_if_json_str(val).ok().flatten() else {
        return HashMap::new();
    };
    let obj = ["download_urls", "downloadUrls", "urls", "data"]
        .iter()
        .find_map(|k| parsed.get(*k).and_then(|v| v.as_object()))
        .or_else(|| parsed.as_object());
    let Some(map) = obj else {
        return HashMap::new();
    };

    let mut out = HashMap::with_capacity(map.len());
    for (k, v) in map {
        let url_opt = v.as_str().map(str::to_string).or_else(|| {
            v.get("url")
                .or_else(|| v.get("downloadUrl"))
                .or_else(|| v.get("download_url"))
                .and_then(|u| u.as_str())
                .map(str::to_string)
        });
        if let Some(u) = url_opt
            && !u.trim().is_empty()
        {
            out.insert(k.clone(), u);
        }
    }
    out
}

fn parse_migrate_recent_item(val: serde_json::Value) -> Result<Option<ZCloudItemRaw>> {
    let Some(parsed) = parse_value_if_json_str(val)? else {
        return Ok(None);
    };
    let candidate = if let Some(inner) = parsed
        .get("cloud_item")
        .or_else(|| parsed.get("cloudItem"))
        .cloned()
    {
        match parse_value_if_json_str(inner)? {
            Some(v) => v,
            None => return Ok(None),
        }
    } else {
        parsed
    };
    if let serde_json::Value::Object(ref map) = candidate
        && map.is_empty()
    {
        return Ok(None);
    }
    let item: ZCloudItemRaw = serde_json::from_value(candidate)?;
    if item.noise_id.is_empty()
        && item.ts == 0
        && item.msg_info.is_null()
        && item.media_info.is_null()
    {
        return Ok(None);
    }
    Ok(Some(item))
}

fn parse_noise_ids_err(val: serde_json::Value) -> Vec<String> {
    let Some(parsed) = parse_value_if_json_str(val).ok().flatten() else {
        return Vec::new();
    };
    let arr_opt = parsed
        .as_array()
        .or_else(|| parsed.get("noiseIdsErr").and_then(|v| v.as_array()))
        .or_else(|| parsed.get("noise_ids_err").and_then(|v| v.as_array()));
    arr_opt
        .map(|arr| {
            arr.iter()
                .filter_map(|v| match v {
                    serde_json::Value::String(s) => Some(s.clone()),
                    serde_json::Value::Number(n) => Some(n.to_string()),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_family_usage(val: serde_json::Value) -> Result<Vec<ZFamilyUsageItem>> {
    let Some(parsed) = parse_value_if_json_str(val)? else {
        return Ok(Vec::new());
    };
    if let serde_json::Value::Array(_) = &parsed {
        return Ok(serde_json::from_value(parsed)?);
    }
    let arr_opt = ["items", "members", "usages", "list"]
        .iter()
        .find_map(|k| parsed.get(*k).and_then(|v| v.as_array()));
    let Some(arr) = arr_opt else {
        return Ok(Vec::new());
    };
    Ok(arr
        .iter()
        .filter_map(|v| serde_json::from_value::<ZFamilyUsageItem>(v.clone()).ok())
        .collect())
}

fn parse_upload_urls(val: serde_json::Value) -> Vec<String> {
    let Some(parsed) = parse_value_if_json_str(val).ok().flatten() else {
        return Vec::new();
    };
    let arr_opt = parsed
        .as_array()
        .or_else(|| parsed.get("listUrls").and_then(|v| v.as_array()))
        .or_else(|| parsed.get("list_urls").and_then(|v| v.as_array()))
        .or_else(|| parsed.get("urls").and_then(|v| v.as_array()))
        .or_else(|| parsed.get("uploadUrls").and_then(|v| v.as_array()));
    arr_opt
        .map(|arr| {
            arr.iter()
                .filter_map(|v| {
                    v.as_str()
                        .or_else(|| v.get("url").and_then(|u| u.as_str()))
                        .map(str::to_string)
                })
                .filter(|s| !s.trim().is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// Extracts the `pcloudsession` query parameter value from a ZCloud download URL, if present and non-empty.
pub fn extract_pcloudsession_from_url(url_str: &str) -> Option<String> {
    let trimmed = url_str.trim();
    let without_frag = trimmed.split_once('#').map_or(trimmed, |(base, _)| base);
    let (_, query) = without_frag.split_once('?')?;
    for seg in query.split('&') {
        if seg.is_empty() {
            continue;
        }
        let Some((key, val)) = seg.split_once('=') else {
            continue;
        };
        if key == "pcloudsession" {
            let decoded = percent_encoding::percent_decode_str(val)
                .decode_utf8()
                .map(|cow| cow.into_owned())
                .unwrap_or_else(|_| val.to_string());
            let clean = decoded.trim();
            if !clean.is_empty() {
                return Some(clean.to_string());
            }
        }
    }
    None
}

pub(crate) fn strip_pcloudsession_query(raw_url: &str) -> Result<Url> {
    let trimmed = raw_url.trim();
    let (before_frag, frag) = match trimmed.split_once('#') {
        Some((base, fragment)) => (base, Some(fragment)),
        None => (trimmed, None),
    };
    let Some((base, query)) = before_frag.split_once('?') else {
        return Ok(Url::parse(trimmed)?);
    };

    let mut has_session = false;
    let mut kept = Vec::new();
    for seg in query.split('&') {
        if seg.is_empty() {
            continue;
        }
        let key = seg.split_once('=').map_or(seg, |(k, _)| k);
        if key == "pcloudsession" {
            has_session = true;
        } else {
            kept.push(seg);
        }
    }
    if !has_session {
        return Ok(Url::parse(trimmed)?);
    }

    let mut rebuilt = String::with_capacity(trimmed.len());
    rebuilt.push_str(base);
    if !kept.is_empty() {
        rebuilt.push('?');
        rebuilt.push_str(&kept.join("&"));
    }
    if let Some(fragment) = frag {
        rebuilt.push('#');
        rebuilt.push_str(fragment);
    }
    Ok(Url::parse(&rebuilt)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rsa::pkcs1::EncodeRsaPrivateKey as _;
    use rsa::pkcs8::EncodePublicKey as _;

    #[test]
    fn zcloud_envelope_roundtrip_and_random_iv() {
        let plaintext = r#"{"lastNoiseId":"n-42","note":"Xin chào ZCloud!"}"#;
        let keys = [
            STANDARD.encode([0x11u8; 16]),
            STANDARD.encode([0x22u8; 24]),
            STANDARD.encode([0x33u8; 32]),
        ];

        for key_b64 in keys {
            let enc1 = encrypt_zcloud_envelope(&key_b64, plaintext).unwrap();
            let enc2 = encrypt_zcloud_envelope(&key_b64, plaintext).unwrap();
            assert_ne!(enc1, enc2, "random 16-byte IV must vary across calls");

            let raw1 = STANDARD.decode(&enc1).unwrap();
            let raw2 = STANDARD.decode(&enc2).unwrap();
            assert!(raw1.len() > 16);
            assert_ne!(&raw1[..16], &raw2[..16]);

            assert_eq!(decrypt_zcloud_envelope(&key_b64, &enc1).unwrap(), plaintext);
            assert_eq!(decrypt_zcloud_envelope(&key_b64, &enc2).unwrap(), plaintext);
        }

        let short_b64 = STANDARD.encode([1u8; 15]);
        assert!(decrypt_zcloud_envelope(&STANDARD.encode([0x11u8; 16]), &short_b64).is_err());
        assert!(encrypt_zcloud_envelope(&STANDARD.encode([0x11u8; 12]), plaintext).is_err());
    }

    #[test]
    fn pkcs1_to_pkcs8_wrapper_matches_ivja_layout() {
        let kp = PCloudRsaKeyPair::generate_for_test();
        let pkcs1_doc = kp.private_key.to_pkcs1_der().unwrap();
        let pkcs1_bytes = pkcs1_doc.as_bytes();
        let pkcs1_b64 = STANDARD.encode(pkcs1_bytes);

        // Verify PKCS#1 starts with SEQUENCE (30 82 xx xx) + INTEGER 0 (02 01 00).
        assert_eq!(pkcs1_bytes[0], 0x30);
        assert_eq!(pkcs1_bytes[1], 0x82);
        assert_eq!(&pkcs1_bytes[4..7], &[0x02, 0x01, 0x00]);

        // Build exact Ivja h() PKCS#8 PrivateKeyInfo DER layout.
        let pkcs1_len = pkcs1_bytes.len();
        let total_inner_len = 3 + 15 + 4 + pkcs1_len;
        let mut expected_ivja = Vec::with_capacity(4 + total_inner_len);
        expected_ivja.extend_from_slice(&[
            0x30,
            0x82,
            ((total_inner_len >> 8) & 0xff) as u8,
            (total_inner_len & 0xff) as u8,
            0x02,
            0x01,
            0x00,
            0x30,
            0x0d,
            0x06,
            0x09,
            0x2a,
            0x86,
            0x48,
            0x86,
            0xf7,
            0x0d,
            0x01,
            0x01,
            0x01,
            0x05,
            0x00,
            0x04,
            0x82,
            ((pkcs1_len >> 8) & 0xff) as u8,
            (pkcs1_len & 0xff) as u8,
        ]);
        expected_ivja.extend_from_slice(pkcs1_bytes);

        let wrapped = wrap_pkcs1_to_pkcs8_der(&pkcs1_b64).unwrap();
        assert_eq!(wrapped, expected_ivja);

        let parsed = RsaPrivateKey::from_pkcs8_der(&wrapped).unwrap();
        assert_eq!(parsed, kp.private_key);
    }

    #[test]
    fn rsa_oaep_sha256_and_keypair_constructors() {
        let kp = PCloudRsaKeyPair::generate_for_test();
        let spki_b64 = STANDARD.encode(kp.public_key.to_public_key_der().unwrap().as_bytes());
        let pkcs8_b64 = STANDARD.encode(kp.private_key.to_pkcs8_der().unwrap().as_bytes());
        let pkcs1_b64 = STANDARD.encode(kp.private_key.to_pkcs1_der().unwrap().as_bytes());

        let kp_pkcs8 = PCloudRsaKeyPair::from_spki_and_private_b64(&spki_b64, &pkcs8_b64, 3).unwrap();
        let kp_pkcs1 = PCloudRsaKeyPair::from_spki_and_private_b64(&spki_b64, &pkcs1_b64, 3).unwrap();
        assert_eq!(kp_pkcs8.version, 3);
        assert_eq!(kp_pkcs1.private_key, kp.private_key);

        let payload = [0xABu8; 60];
        let enc_b64 = kp_pkcs8.encrypt_oaep_sha256_b64(&payload).unwrap();
        let dec = kp_pkcs1.decrypt_oaep_sha256_b64(&enc_b64).unwrap();
        assert_eq!(dec, payload);
    }

    #[test]
    fn media_ext_info_roundtrip_and_pcloud_media_decryption() {
        let kp = PCloudRsaKeyPair::generate_for_test();
        let json_str = r#"{"fileName":"ảnh_du_lịch.jpg","size":123456,"width":1920,"height":1080}"#;

        let encrypted = kp.encrypt_media_ext_info(json_str).unwrap();
        assert_eq!(encrypted.key_version, 1);

        let raw_key_blob = kp.decrypt_oaep_sha256_b64(&encrypted.enc_key).unwrap();
        assert_eq!(raw_key_blob.len(), 60);

        let decrypted = kp
            .decrypt_media_ext_info(&encrypted.enc_info, &encrypted.enc_key)
            .unwrap();
        assert_eq!(decrypted, json_str);

        // Mobile variant: OAEP encrypts Base64-encoded 60-byte blob instead of raw 60 bytes.
        let b64_wrapped_key = kp
            .encrypt_oaep_sha256_b64(STANDARD.encode(&raw_key_blob).as_bytes())
            .unwrap();
        assert_eq!(
            kp.decrypt_media_ext_info(&encrypted.enc_info, &b64_wrapped_key)
                .unwrap(),
            json_str
        );

        // Test pcloudsession AES-256-GCM (60-byte) decryption.
        let ct_bytes = STANDARD.decode(&encrypted.enc_info).unwrap();
        let gcm_plain = kp
            .decrypt_pcloud_media(&encrypted.enc_key, &ct_bytes)
            .unwrap();
        assert_eq!(String::from_utf8(gcm_plain).unwrap(), json_str);

        // Test pcloudsession AES-256-CTR (48-byte) per-4096B block decryption + trailing plain bytes.
        let ctr_key = [0x5Au8; 32];
        let ctr_iv = [0x9Cu8; 16];
        let mut ctr_blob = [0u8; 48];
        ctr_blob[..32].copy_from_slice(&ctr_key);
        ctr_blob[32..48].copy_from_slice(&ctr_iv);
        let ctr_session_b64 = kp.encrypt_oaep_sha256_b64(&ctr_blob).unwrap();

        // Trailing < 4096 bytes alone must remain unencrypted verbatim.
        let short_plain = b"hello zcloud ctr trailing bytes";
        assert_eq!(
            kp.decrypt_pcloud_media(&ctr_session_b64, short_plain).unwrap(),
            short_plain
        );

        // Two full 4096-byte blocks (independent CTR reset per block) + 137-byte unencrypted tail.
        let mut multi_plain = vec![0u8; 2 * 4096 + 137];
        for (i, b) in multi_plain.iter_mut().enumerate() {
            *b = (i % 251) as u8;
        }
        let mut multi_ct = multi_plain.clone();
        for block in multi_ct.chunks_mut(4096) {
            if block.len() == 4096 {
                ctr::Ctr128BE::<aes::Aes256>::new_from_slices(&ctr_key, &ctr_iv)
                    .unwrap()
                    .apply_keystream(block);
            }
        }
        assert_ne!(&multi_ct[..4096], &multi_plain[..4096]);
        assert_ne!(&multi_ct[4096..8192], &multi_plain[4096..8192]);
        assert_eq!(&multi_ct[8192..], &multi_plain[8192..]);
        assert_eq!(
            kp.decrypt_pcloud_media(&ctr_session_b64, &multi_ct).unwrap(),
            multi_plain
        );

        // Cross-check compatibility with signal::encrypt_media_block_ctr.
        let (sig_ct, sig_sess_b64) = crate::signal::encrypt_media_block_ctr(&multi_plain).unwrap();
        let sig_sess_raw = STANDARD.decode(&sig_sess_b64).unwrap();
        let sig_wrapped = kp.encrypt_oaep_sha256_b64(&sig_sess_raw).unwrap();
        assert_eq!(
            kp.decrypt_pcloud_media(&sig_wrapped, &sig_ct).unwrap(),
            multi_plain
        );
    }

    #[test]
    fn zcloud_models_and_response_parsers() {
        let usage: ZCloudUsage = serde_json::from_value(serde_json::json!({
            "plan": -1,
            "quota": "5368709120",
            "usage": 1073741824,
            "cloudMedia": 500000,
            "messageBackup": "200000",
            "myCloud": 300000
        }))
        .unwrap();
        assert_eq!(usage.plan, -1);
        assert_eq!(usage.quota, 5_368_709_120);
        assert_eq!(usage.message_backup, 200_000);

        // Nested service_usage deserialization (object and stringified JSON).
        let nested_usage: ZCloudUsage = serde_json::from_value(serde_json::json!({
            "plan": 0,
            "quota": 107374182400i64,
            "usage": 900000,
            "service_usage": {
                "cloud_media": 450000,
                "message_backup": "250000",
                "my_cloud": 200000
            }
        }))
        .unwrap();
        assert_eq!(nested_usage.plan, 0);
        assert_eq!(nested_usage.quota, 107_374_182_400);
        assert_eq!(nested_usage.usage, 900_000);
        assert_eq!(nested_usage.cloud_media, 450_000);
        assert_eq!(nested_usage.message_backup, 250_000);
        assert_eq!(nested_usage.my_cloud, 200_000);

        let str_nested_usage: ZCloudUsage = serde_json::from_value(serde_json::json!({
            "plan": 100,
            "service_usage": r#"{"cloudMedia":11,"messageBackup":22,"myCloud":33}"#
        }))
        .unwrap();
        assert_eq!(str_nested_usage.cloud_media, 11);
        assert_eq!(str_nested_usage.message_backup, 22);
        assert_eq!(str_nested_usage.my_cloud, 33);

        let default_usage = ZCloudUsage::default();
        assert_eq!(default_usage.plan, -1);
        assert_eq!(default_usage.quota, 0);
        assert_eq!(default_usage.usage, 0);

        let missing_plan_usage: ZCloudUsage = serde_json::from_value(serde_json::json!({
            "quota": 5_368_709_120i64
        }))
        .unwrap();
        assert_eq!(missing_plan_usage.plan, -1);
        assert_eq!(missing_plan_usage.quota, 5_368_709_120);

        let explicit_paid_usage: ZCloudUsage = serde_json::from_value(serde_json::json!({
            "plan": 0
        }))
        .unwrap();
        assert_eq!(explicit_paid_usage.plan, 0);

        let info: ZCloudInfo = serde_json::from_value(serde_json::json!({
            "expireTime": 1750000000,
            "subscriptionTime": 1700000000,
            "subscriptionGw": 2,
            "migrateStatus": 1,
            "migrateLastUpdate": "1710000000"
        }))
        .unwrap();
        assert_eq!(info.migrate_status, 1);
        assert_eq!(info.migrate_last_update, 1_710_000_000);

        // Nested subscription_info + migrate_info deserialization.
        let nested_info: ZCloudInfo = serde_json::from_value(serde_json::json!({
            "subscription_info": {
                "expire_time": 1760000000,
                "subscription_time": "1705000000",
                "subscription_gw": 5
            },
            "migrate_info": {
                "migrate_status": 2,
                "migrate_last_update": "1715000000"
            }
        }))
        .unwrap();
        assert_eq!(nested_info.expire_time, 1_760_000_000);
        assert_eq!(nested_info.subscription_time, 1_705_000_000);
        assert_eq!(nested_info.subscription_gw, 5);
        assert_eq!(nested_info.migrate_status, 2);
        assert_eq!(nested_info.migrate_last_update, 1_715_000_000);

        let settings: ZCloudSettings = serde_json::from_value(serde_json::json!({
            "optIn": 1,
            "enableCommunity": "1"
        }))
        .unwrap();
        assert_eq!(settings.opt_in, 1);
        assert!(settings.enable_community);

        let page = parse_verify_page(serde_json::json!({
            "items": [{
                "noiseId": "noise-1",
                "action": 1,
                "actionType": 2,
                "ts": 1700000001,
                "cliTs": 1700000000,
                "msgInfo": {"msgId": "m1"},
                "mediaInfo": {"size": 42},
                "encryptInfo": {"keyVer": 1}
            }],
            "lastNoiseId": "noise-1",
            "hasMore": true
        }))
        .unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].noise_id, "noise-1");
        assert!(page.has_more);

        // ZCloudVerifyPage mediaItems alias.
        let media_items_page = parse_verify_page(serde_json::json!({
            "mediaItems": [{
                "noise_id": "noise-2",
                "action": 1,
                "action_type": 3,
                "ts": 1700000002
            }],
            "last_noise_id": "noise-2",
            "has_more": false
        }))
        .unwrap();
        assert_eq!(media_items_page.items.len(), 1);
        assert_eq!(media_items_page.items[0].noise_id, "noise-2");
        assert_eq!(media_items_page.last_noise_id, "noise-2");
        assert!(!media_items_page.has_more);

        let family: ZFamilyProfile = serde_json::from_value(serde_json::json!({
            "managerUid": 1001,
            "members": [{
                "uid": "1001",
                "status": "ACTIVE",
                "displayName": "Hien",
                "avatar": "https://cdn.zalo.me/avt.jpg"
            }]
        }))
        .unwrap();
        assert_eq!(family.manager_uid, "1001");
        assert_eq!(family.members[0].display_name, "Hien");

        let dl_map = parse_download_urls_map(serde_json::json!({
            "download_urls": {
                "n1": "https://cdn.zalo.me/1?pcloudsession=abc",
                "n2": { "download_url": "https://cdn.zalo.me/2" }
            }
        }));
        assert_eq!(
            dl_map.get("n1").map(String::as_str),
            Some("https://cdn.zalo.me/1?pcloudsession=abc")
        );
        assert_eq!(
            dl_map.get("n2").map(String::as_str),
            Some("https://cdn.zalo.me/2")
        );

        let dl_map_camel = parse_download_urls_map(serde_json::json!({
            "downloadUrls": {
                "n3": { "url": "https://cdn.zalo.me/3" }
            }
        }));
        assert_eq!(
            dl_map_camel.get("n3").map(String::as_str),
            Some("https://cdn.zalo.me/3")
        );

        let upload_urls = parse_upload_urls(serde_json::json!({
            "listUrls": ["https://up1.zalo.me/u", "https://up2.zalo.me/u"]
        }));
        assert_eq!(
            upload_urls,
            vec!["https://up1.zalo.me/u", "https://up2.zalo.me/u"]
        );

        let migrated_wrapped = parse_migrate_recent_item(serde_json::json!({
            "cloud_item": {
                "noiseId": "n-wrapped",
                "ts": 1700000100,
                "msgInfo": {"msgId": "m9"}
            }
        }))
        .unwrap()
        .unwrap();
        assert_eq!(migrated_wrapped.noise_id, "n-wrapped");
        assert_eq!(migrated_wrapped.ts, 1_700_000_100);

        let migrated_unwrapped = parse_migrate_recent_item(serde_json::json!({
            "noiseId": "n-direct",
            "ts": 1700000200
        }))
        .unwrap()
        .unwrap();
        assert_eq!(migrated_unwrapped.noise_id, "n-direct");

        assert!(
            parse_migrate_recent_item(serde_json::json!({ "cloud_item": null }))
                .unwrap()
                .is_none()
        );
        assert!(parse_migrate_recent_item(serde_json::json!({})).unwrap().is_none());

        assert_eq!(
            strip_pcloudsession_query("https://cdn.zalo.me/f?pcloudsession=xyz")
                .unwrap()
                .as_str(),
            "https://cdn.zalo.me/f"
        );
        assert_eq!(
            strip_pcloudsession_query("https://cdn.zalo.me/f?a=1&pcloudsession=xyz&b=2")
                .unwrap()
                .as_str(),
            "https://cdn.zalo.me/f?a=1&b=2"
        );
    }

    #[test]
    fn zcloud_request_serializers_headers_and_empty_get_urls() {
        let req_key = build_request_cloud_key_params(" MyPC ", " sess-123 ", "imei-1");
        assert_eq!(
            req_key,
            serde_json::json!({
                "device_name": "MyPC",
                "session_id": "sess-123",
                "imei": "imei-1"
            })
        );

        let noise_ids = vec!["n1".to_string(), "n2".to_string()];
        let verify_params = build_verify_cloud_queue_params("n0", 1, &noise_ids, 2);
        assert_eq!(verify_params["lastNoiseId"], "n0");
        assert_eq!(verify_params["loadType"], 1);
        assert_eq!(verify_params["listNoiseIds"], serde_json::json!(["n1", "n2"]));
        assert_eq!(verify_params["tracking_source"], 2);
        assert!(verify_params.get("trackingSource").is_none());

        let dl_params = build_download_urls_params(&noise_ids);
        assert_eq!(
            dl_params,
            serde_json::json!({ "list_noise_ids": ["n1", "n2"] })
        );

        assert!(build_submit_cloud_verify_action_params("   ").is_err());
        assert_eq!(
            build_submit_cloud_verify_action_params(" cloud_queue ").unwrap(),
            serde_json::json!({ "type": "cloud_queue" })
        );

        assert_eq!(
            build_upload_urls_params(3),
            serde_json::json!({ "number_of_files": 3 })
        );

        let chunk_params = build_upload_chunk_params(8192, 4096);
        assert_eq!(
            chunk_params,
            serde_json::json!({ "filesize": 8192, "offset": 4096 })
        );
        assert_eq!(chunk_params.as_object().unwrap().len(), 2);

        let mid_headers = build_upload_chunk_headers(
            "vk-1",
            r#"{"zKey":"z1"}"#,
            "exinf-b64",
            r#"{"keyVer":1}"#,
            None,
            None,
        )
        .unwrap();
        assert_eq!(mid_headers.get("cloud-viewer-key").unwrap(), "vk-1");
        assert_eq!(mid_headers.get("x-zl-msi").unwrap(), r#"{"zKey":"z1"}"#);
        assert_eq!(mid_headers.get("x-zl-ex-inf").unwrap(), "exinf-b64");
        assert_eq!(mid_headers.get("x-zl-ex-eci").unwrap(), r#"{"keyVer":1}"#);
        assert!(mid_headers.get("x-zl-mdck").is_none());
        assert!(mid_headers.get("x-zl-eci").is_none());

        let final_headers = build_upload_chunk_headers(
            "vk-1",
            r#"{"zKey":"z1"}"#,
            "exinf-b64",
            r#"{"keyVer":1}"#,
            Some(r#"{"checksum":"abc"}"#),
            Some(r#"{"algoVersion":2}"#),
        )
        .unwrap();
        assert_eq!(final_headers.get("x-zl-mdck").unwrap(), r#"{"checksum":"abc"}"#);
        assert_eq!(final_headers.get("x-zl-eci").unwrap(), r#"{"algoVersion":2}"#);

        let backup_params = build_backup_pc2mb_params("bk-1", 0, 2, 1024, false, "imei-1");
        assert_eq!(
            backup_params,
            serde_json::json!({
                "bkid": "bk-1",
                "chunkId": 0,
                "totalChunk": 2,
                "size": 1024,
                "isLast": false,
                "imei": "imei-1"
            })
        );

        let http = crate::http::ZaloHttp::new(
            crate::cookies::CookieJar::new(),
            Some("ua".into()),
            crate::version::ApiVersionInfo::default(),
        )
        .unwrap();
        let enk_b64 = STANDARD.encode([0x44u8; 32]);
        let empty_url = build_zcloud_envelope_get_url(
            &http,
            "https://zcld.chat.zalo.me/cloudmedia/info/pc/v2/usage",
            &enk_b64,
            &serde_json::json!({}),
        )
        .unwrap();
        assert!(!empty_url.query_pairs().any(|(k, _)| k == "params"));

        let non_empty_url = build_zcloud_envelope_get_url(
            &http,
            "https://zcld.chat.zalo.me/zalocloud/migration/v1/getuploadurl",
            &enk_b64,
            &build_upload_urls_params(2),
        )
        .unwrap();
        let enc_param = non_empty_url
            .query_pairs()
            .find(|(k, _)| k == "params")
            .map(|(_, v)| v.into_owned())
            .unwrap();
        let dec_param: serde_json::Value =
            serde_json::from_str(&decrypt_zcloud_envelope(&enk_b64, &enc_param).unwrap()).unwrap();
        assert_eq!(dec_param, serde_json::json!({ "number_of_files": 2 }));
    }

    async fn read_http_request(
        sock: &mut tokio::net::TcpStream,
    ) -> (String, HashMap<String, String>, Vec<u8>) {
        use tokio::io::AsyncReadExt;

        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        let header_end = loop {
            let n = sock.read(&mut tmp).await.unwrap();
            assert!(n > 0);
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
        };

        let head_str = String::from_utf8_lossy(&buf[..header_end]).to_string();
        let mut lines = head_str.lines();
        let request_line = lines.next().unwrap_or("").to_string();
        let mut headers = HashMap::new();
        let mut content_length = 0usize;
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                let key = k.trim().to_ascii_lowercase();
                let val = v.trim().to_string();
                if key == "content-length" {
                    content_length = val.parse::<usize>().unwrap_or(0);
                }
                headers.insert(key, val);
            }
        }
        while buf.len() < header_end + content_length {
            let n = sock.read(&mut tmp).await.unwrap();
            assert!(n > 0);
            buf.extend_from_slice(&tmp[..n]);
        }
        let body = buf[header_end..header_end + content_length].to_vec();
        (request_line, headers, body)
    }

    fn http_json_response(status: u16, reason: &str, json_body: &str) -> String {
        format!(
            "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            json_body.len(),
            json_body
        )
    }

    fn make_loopback_zcloud_client(base_url: &str, secret_key: String) -> ZaloClient {
        let mut login_info = crate::models::LoginInfo::default();
        login_info.zpw_service_map_v3.zcloud = vec![base_url.to_string()];
        login_info.zpw_service_map_v3.zfamily = vec![base_url.to_string()];
        login_info.zpw_service_map_v3.backuppcmobile = vec![base_url.to_string()];
        login_info
            .zpw_service_map_v3
            .extra
            .insert("auth".into(), serde_json::json!([base_url]));

        let session = crate::auth::ZaloSession {
            uid: "10001".into(),
            imei: "imei-test".into(),
            secret_key,
            language: "vi".into(),
            user_agent: "ua".into(),
            api_version: crate::version::ApiVersionInfo::default(),
            computer_name: String::new(),
            cookies: Vec::new(),
            login_info,
            server_info: crate::models::ServerInfo::default(),
            zpw_chts_new: Vec::new(),
            zpw_ctrs_new: Vec::new(),
        };
        ZaloClient::from_session(session).unwrap()
    }

    #[tokio::test]
    async fn zcloud_loopback_empty_gets_retries_chunk_headers_and_backup_multipart() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let secret_key = STANDARD.encode([0x12u8; 16]);
        let enk_1 = STANDARD.encode([0x34u8; 32]);
        let enk_2 = STANDARD.encode([0x56u8; 32]);
        let enk_fam = STANDARD.encode([0x78u8; 32]);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");

        let sk_srv = secret_key.clone();
        let enk_1_srv = enk_1.clone();
        let enk_2_srv = enk_2.clone();
        let enk_fam_srv = enk_fam.clone();

        let srv = tokio::spawn(async move {
            // 1. GET /api/getCloudViewerKey (must omit params)
            let (mut sock, _) = listener.accept().await.unwrap();
            let (req_line, _, _) = read_http_request(&mut sock).await;
            assert!(req_line.starts_with("GET /api/getCloudViewerKey?"));
            assert!(!req_line.contains("params="));
            let inner = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": { "viewerKey": "vk-1", "enk": enk_1_srv }
            });
            let resp_body = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": crypto::encode_aes(&sk_srv, &inner.to_string()).unwrap()
            })
            .to_string();
            sock.write_all(http_json_response(200, "OK", &resp_body).as_bytes())
                .await
                .unwrap();

            // 2. GET /api/getFamilyViewerKey (must omit params)
            let (mut sock, _) = listener.accept().await.unwrap();
            let (req_line, _, _) = read_http_request(&mut sock).await;
            assert!(req_line.starts_with("GET /api/getFamilyViewerKey?"));
            assert!(!req_line.contains("params="));
            let inner = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": { "viewerKey": "fvk-1", "enk": enk_fam_srv }
            });
            let resp_body = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": crypto::encode_aes(&sk_srv, &inner.to_string()).unwrap()
            })
            .to_string();
            sock.write_all(http_json_response(200, "OK", &resp_body).as_bytes())
                .await
                .unwrap();

            // 3. GET /cloudmedia/info/pc/v2/usage -> 401 (no params in query)
            let (mut sock, _) = listener.accept().await.unwrap();
            let (req_line, hdrs, _) = read_http_request(&mut sock).await;
            assert!(req_line.starts_with("GET /cloudmedia/info/pc/v2/usage?"));
            assert!(!req_line.contains("params="));
            assert_eq!(hdrs.get("cloud-viewer-key").map(String::as_str), Some("vk-1"));
            sock.write_all(http_json_response(401, "Unauthorized", r#"{"error_code":-1}"#).as_bytes())
                .await
                .unwrap();

            // 4. Refresh GET /api/getCloudViewerKey -> vk-2, enk-2
            let (mut sock, _) = listener.accept().await.unwrap();
            let (req_line, _, _) = read_http_request(&mut sock).await;
            assert!(req_line.starts_with("GET /api/getCloudViewerKey?"));
            let inner = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": { "viewerKey": "vk-2", "enk": enk_2_srv }
            });
            let resp_body = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": crypto::encode_aes(&sk_srv, &inner.to_string()).unwrap()
            })
            .to_string();
            sock.write_all(http_json_response(200, "OK", &resp_body).as_bytes())
                .await
                .unwrap();

            // 5. Retry GET /cloudmedia/info/pc/v2/usage with vk-2 -> 200 nested service_usage
            let (mut sock, _) = listener.accept().await.unwrap();
            let (req_line, hdrs, _) = read_http_request(&mut sock).await;
            assert!(req_line.starts_with("GET /cloudmedia/info/pc/v2/usage?"));
            assert!(!req_line.contains("params="));
            assert_eq!(hdrs.get("cloud-viewer-key").map(String::as_str), Some("vk-2"));
            let usage_enc = encrypt_zcloud_envelope(
                &enk_2_srv,
                &serde_json::json!({
                    "plan": 0,
                    "quota": 1000,
                    "usage": 400,
                    "service_usage": {
                        "cloud_media": 250,
                        "message_backup": 100,
                        "my_cloud": 50
                    }
                })
                .to_string(),
            )
            .unwrap();
            let resp_body = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": usage_enc
            })
            .to_string();
            sock.write_all(http_json_response(200, "OK", &resp_body).as_bytes())
                .await
                .unwrap();

            // 6. GET /cloudmedia/queue/pc/verify -> decrypt failure triggers refresh
            let (mut sock, _) = listener.accept().await.unwrap();
            let (req_line, _, _) = read_http_request(&mut sock).await;
            assert!(req_line.starts_with("GET /cloudmedia/queue/pc/verify?"));
            let bad_enc = STANDARD.encode([0xFFu8; 15]);
            let resp_body = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": bad_enc
            })
            .to_string();
            sock.write_all(http_json_response(200, "OK", &resp_body).as_bytes())
                .await
                .unwrap();

            // 7. Refresh GET /api/getCloudViewerKey -> vk-3, enk-2
            let (mut sock, _) = listener.accept().await.unwrap();
            let (req_line, _, _) = read_http_request(&mut sock).await;
            assert!(req_line.starts_with("GET /api/getCloudViewerKey?"));
            let inner = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": { "viewerKey": "vk-3", "enk": enk_2_srv }
            });
            let resp_body = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": crypto::encode_aes(&sk_srv, &inner.to_string()).unwrap()
            })
            .to_string();
            sock.write_all(http_json_response(200, "OK", &resp_body).as_bytes())
                .await
                .unwrap();

            // 8. Retry GET /cloudmedia/queue/pc/verify -> 200 with mediaItems
            let (mut sock, _) = listener.accept().await.unwrap();
            let (req_line, hdrs, _) = read_http_request(&mut sock).await;
            assert_eq!(hdrs.get("cloud-viewer-key").map(String::as_str), Some("vk-3"));
            let path_q = req_line.split_whitespace().nth(1).unwrap();
            let full_url = Url::parse(&format!("http://localhost{path_q}")).unwrap();
            let enc_q = full_url
                .query_pairs()
                .find(|(k, _)| k == "params")
                .map(|(_, v)| v.into_owned())
                .unwrap();
            let dec_q: serde_json::Value =
                serde_json::from_str(&decrypt_zcloud_envelope(&enk_2_srv, &enc_q).unwrap())
                    .unwrap();
            assert_eq!(dec_q["tracking_source"], 2);
            let verify_enc = encrypt_zcloud_envelope(
                &enk_2_srv,
                &serde_json::json!({
                    "mediaItems": [{ "noiseId": "n-verify", "ts": 123 }],
                    "lastNoiseId": "n-verify",
                    "hasMore": false
                })
                .to_string(),
            )
            .unwrap();
            let resp_body = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": verify_enc
            })
            .to_string();
            sock.write_all(http_json_response(200, "OK", &resp_body).as_bytes())
                .await
                .unwrap();

            // 9. POST upload_cloud_chunk -> 403 triggers refresh
            let (mut sock, _) = listener.accept().await.unwrap();
            let (req_line, _, _) = read_http_request(&mut sock).await;
            assert!(req_line.starts_with("POST /upload_target?"));
            sock.write_all(http_json_response(403, "Forbidden", r#"{"error_code":-1}"#).as_bytes())
                .await
                .unwrap();

            // 10. Refresh GET /api/getCloudViewerKey -> vk-4, enk-2
            let (mut sock, _) = listener.accept().await.unwrap();
            let (req_line, _, _) = read_http_request(&mut sock).await;
            assert!(req_line.starts_with("GET /api/getCloudViewerKey?"));
            let inner = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": { "viewerKey": "vk-4", "enk": enk_2_srv }
            });
            let resp_body = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": crypto::encode_aes(&sk_srv, &inner.to_string()).unwrap()
            })
            .to_string();
            sock.write_all(http_json_response(200, "OK", &resp_body).as_bytes())
                .await
                .unwrap();

            // 11. Retry POST upload_cloud_chunk -> 200 FileIsDone (-904)
            let (mut sock, _) = listener.accept().await.unwrap();
            let (req_line, hdrs, body) = read_http_request(&mut sock).await;
            assert_eq!(hdrs.get("cloud-viewer-key").map(String::as_str), Some("vk-4"));
            assert_eq!(hdrs.get("x-zl-msi").map(String::as_str), Some(r#"{"zKey":"zk1"}"#));
            assert_eq!(hdrs.get("x-zl-ex-inf").map(String::as_str), Some("ext-b64"));
            assert_eq!(hdrs.get("x-zl-ex-eci").map(String::as_str), Some(r#"{"keyVer":1}"#));
            assert_eq!(hdrs.get("x-zl-mdck").map(String::as_str), Some(r#"{"checksum":"md5"}"#));
            assert_eq!(hdrs.get("x-zl-eci").map(String::as_str), Some(r#"{"algoVersion":2}"#));
            let path_q = req_line.split_whitespace().nth(1).unwrap();
            let full_url = Url::parse(&format!("http://localhost{path_q}")).unwrap();
            let enc_q = full_url
                .query_pairs()
                .find(|(k, _)| k == "params")
                .map(|(_, v)| v.into_owned())
                .unwrap();
            let dec_q: serde_json::Value =
                serde_json::from_str(&decrypt_zcloud_envelope(&enk_2_srv, &enc_q).unwrap())
                    .unwrap();
            assert_eq!(dec_q, serde_json::json!({ "filesize": 12, "offset": 0 }));
            let body_str = String::from_utf8_lossy(&body);
            assert!(body_str.contains(r#"name="chunkContent""#));

            let done_enc = encrypt_zcloud_envelope(
                &enk_2_srv,
                &serde_json::json!({ "noiseId": "n-done" }).to_string(),
            )
            .unwrap();
            let resp_body = serde_json::json!({
                "error_code": -904,
                "error_message": "FileIsDone",
                "data": done_enc
            })
            .to_string();
            sock.write_all(http_json_response(200, "OK", &resp_body).as_bytes())
                .await
                .unwrap();

            // 12. POST /api/backuppc2mb/upload -> verify param & file_data multipart fields and no params query
            let (mut sock, _) = listener.accept().await.unwrap();
            let (req_line, _, body) = read_http_request(&mut sock).await;
            assert!(req_line.starts_with("POST /api/backuppc2mb/upload?"));
            assert!(!req_line.contains("params="));
            let body_str = String::from_utf8_lossy(&body);
            assert!(body_str.contains(r#"name="param""#));
            assert!(body_str.contains(r#"name="file_data""#));
            assert!(body_str.contains("backup-bytes"));
            let inner = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": { "uploaded": true }
            });
            let resp_body = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": crypto::encode_aes(&sk_srv, &inner.to_string()).unwrap()
            })
            .to_string();
            sock.write_all(http_json_response(200, "OK", &resp_body).as_bytes())
                .await
                .unwrap();
        });

        let client = make_loopback_zcloud_client(&base_url, secret_key);

        let cloud_keys = client.fetch_cloud_viewer_keys().await.unwrap();
        assert_eq!(cloud_keys.viewer_key, "vk-1");
        let fam_keys = client.fetch_family_viewer_keys().await.unwrap();
        assert_eq!(fam_keys.viewer_key, "fvk-1");

        let usage = client.get_zcloud_usage_v2().await.unwrap();
        assert_eq!(usage.cloud_media, 250);
        assert_eq!(usage.message_backup, 100);
        assert_eq!(usage.my_cloud, 50);

        let page = client.verify_cloud_queue("", 1, &[], 2).await.unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].noise_id, "n-verify");

        let chunk_res = client
            .upload_cloud_chunk(
                &format!("{base_url}/upload_target"),
                12,
                0,
                b"hello-zcloud".to_vec(),
                r#"{"zKey":"zk1"}"#,
                "ext-b64",
                r#"{"keyVer":1}"#,
                Some(r#"{"checksum":"md5"}"#),
                Some(r#"{"algoVersion":2}"#),
            )
            .await
            .unwrap();
        assert_eq!(chunk_res["file_is_done"], true);
        assert_eq!(chunk_res["data"]["noiseId"], "n-done");

        let backup_res = client
            .upload_backup_pc2mb_chunk("bk-42", 0, 1, 12, true, b"backup-bytes".to_vec())
            .await
            .unwrap();
        assert_eq!(backup_res["uploaded"], true);

        srv.await.unwrap();
    }

    #[test]
    fn extract_pcloudsession_from_url_and_strip_preserves_signed_query_and_fragment() {
        assert_eq!(
            extract_pcloudsession_from_url("https://cdn.zalo.me/1?pcloudsession=abc").as_deref(),
            Some("abc")
        );
        assert_eq!(
            extract_pcloudsession_from_url(
                "https://cdn.zalo.me/f?Expires=1700&pcloudsession=a%2Bb%2Fc%3D%3D&Signature=X%2BY%2FZ%3D#frag"
            )
            .as_deref(),
            Some("a+b/c==")
        );
        assert_eq!(
            extract_pcloudsession_from_url("https://cdn.zalo.me/f?pcloudsession=abc+def==").as_deref(),
            Some("abc+def==")
        );
        assert_eq!(
            extract_pcloudsession_from_url("https://cdn.zalo.me/f?a=1#pcloudsession=ignored"),
            None
        );
        assert_eq!(
            extract_pcloudsession_from_url("https://cdn.zalo.me/f?pcloudsession="),
            None
        );
        assert_eq!(
            extract_pcloudsession_from_url("https://cdn.zalo.me/f?pcloudsession=%20#frag"),
            None
        );

        let signed = "https://cdn.zalo.me/f?Expires=1700000000&Signature=Ab%2BC%2FD%3D%3D&pcloudsession=sess%2B1&Policy=eyJ+a%20b==#section-1";
        assert_eq!(
            strip_pcloudsession_query(signed).unwrap().as_str(),
            "https://cdn.zalo.me/f?Expires=1700000000&Signature=Ab%2BC%2FD%3D%3D&Policy=eyJ+a%20b==#section-1"
        );
        assert_eq!(
            strip_pcloudsession_query("https://cdn.zalo.me/f?pcloudsession=xyz#frag")
                .unwrap()
                .as_str(),
            "https://cdn.zalo.me/f#frag"
        );
        assert_eq!(
            strip_pcloudsession_query("https://cdn.zalo.me/f?a=1&sig=X%2FY%3D#frag")
                .unwrap()
                .as_str(),
            "https://cdn.zalo.me/f?a=1&sig=X%2FY%3D#frag"
        );
    }

    #[tokio::test]
    async fn upload_cloud_chunk_inner_error_code_retry_file_is_done_and_rejection() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let secret_key = STANDARD.encode([0x14u8; 16]);
        let enk_1 = STANDARD.encode([0x35u8; 32]);
        let enk_2 = STANDARD.encode([0x57u8; 32]);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");

        let sk_srv = secret_key.clone();
        let enk_1_srv = enk_1.clone();
        let enk_2_srv = enk_2.clone();

        let srv = tokio::spawn(async move {
            let send_viewer_keys = |sock: tokio::net::TcpStream, vk: &str, enk: &str| {
                let sk = sk_srv.clone();
                let vk = vk.to_string();
                let enk = enk.to_string();
                async move {
                    let mut sock = sock;
                    let (req_line, _, _) = read_http_request(&mut sock).await;
                    assert!(req_line.starts_with("GET /api/getCloudViewerKey?"));
                    let inner = serde_json::json!({
                        "error_code": 0,
                        "error_message": "",
                        "data": { "viewerKey": vk, "enk": enk }
                    });
                    let resp_body = serde_json::json!({
                        "error_code": 0,
                        "error_message": "",
                        "data": crypto::encode_aes(&sk, &inner.to_string()).unwrap()
                    })
                    .to_string();
                    sock.write_all(http_json_response(200, "OK", &resp_body).as_bytes())
                        .await
                        .unwrap();
                }
            };

            // 1. Initial GET /api/getCloudViewerKey -> vk-1, enk-1
            let (sock, _) = listener.accept().await.unwrap();
            send_viewer_keys(sock, "vk-1", &enk_1_srv).await;

            // 2. First upload_cloud_chunk -> outer 0, inner -205 triggers refresh
            let (mut sock, _) = listener.accept().await.unwrap();
            let (req_line, hdrs, _) = read_http_request(&mut sock).await;
            assert!(req_line.starts_with("POST /upload_target?"));
            assert_eq!(hdrs.get("cloud-viewer-key").map(String::as_str), Some("vk-1"));
            let inner_205 = encrypt_zcloud_envelope(
                &enk_1_srv,
                &serde_json::json!({
                    "error_code": -205,
                    "error_message": "Invalid viewer key"
                })
                .to_string(),
            )
            .unwrap();
            let resp_body = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": inner_205
            })
            .to_string();
            sock.write_all(http_json_response(200, "OK", &resp_body).as_bytes())
                .await
                .unwrap();

            // 3. Refresh GET /api/getCloudViewerKey -> vk-2, enk-2
            let (sock, _) = listener.accept().await.unwrap();
            send_viewer_keys(sock, "vk-2", &enk_2_srv).await;

            // 4. Retry upload_cloud_chunk -> outer 0, inner -904 FileIsDone
            let (mut sock, _) = listener.accept().await.unwrap();
            let (req_line, hdrs, _) = read_http_request(&mut sock).await;
            assert!(req_line.starts_with("POST /upload_target?"));
            assert_eq!(hdrs.get("cloud-viewer-key").map(String::as_str), Some("vk-2"));
            let inner_done = encrypt_zcloud_envelope(
                &enk_2_srv,
                &serde_json::json!({
                    "error_code": -904,
                    "error_message": "FileIsDone",
                    "data": { "noiseId": "n-inner-done" }
                })
                .to_string(),
            )
            .unwrap();
            let resp_body = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": inner_done
            })
            .to_string();
            sock.write_all(http_json_response(200, "OK", &resp_body).as_bytes())
                .await
                .unwrap();

            // 5. Next upload_cloud_chunk -> outer 0, inner 0
            let (mut sock, _) = listener.accept().await.unwrap();
            let (req_line, hdrs, _) = read_http_request(&mut sock).await;
            assert!(req_line.starts_with("POST /upload_target?"));
            assert_eq!(hdrs.get("cloud-viewer-key").map(String::as_str), Some("vk-2"));
            let inner_ok = encrypt_zcloud_envelope(
                &enk_2_srv,
                &serde_json::json!({
                    "error_code": 0,
                    "error_message": "",
                    "data": { "noiseId": "n-inner-ok" }
                })
                .to_string(),
            )
            .unwrap();
            let resp_body = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": inner_ok
            })
            .to_string();
            sock.write_all(http_json_response(200, "OK", &resp_body).as_bytes())
                .await
                .unwrap();

            // 6. Next upload_cloud_chunk -> outer 0, inner -500 API error (no retry)
            let (mut sock, _) = listener.accept().await.unwrap();
            let (req_line, _, _) = read_http_request(&mut sock).await;
            assert!(req_line.starts_with("POST /upload_target?"));
            let inner_err = encrypt_zcloud_envelope(
                &enk_2_srv,
                &serde_json::json!({
                    "error_code": -500,
                    "error_message": "Chunk checksum mismatch"
                })
                .to_string(),
            )
            .unwrap();
            let resp_body = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": inner_err
            })
            .to_string();
            sock.write_all(http_json_response(200, "OK", &resp_body).as_bytes())
                .await
                .unwrap();

            // 7. Next upload_cloud_chunk -> outer 0, inner -1 twice fails after bounded retry
            let (mut sock, _) = listener.accept().await.unwrap();
            let (_, hdrs, _) = read_http_request(&mut sock).await;
            assert_eq!(hdrs.get("cloud-viewer-key").map(String::as_str), Some("vk-2"));
            let inner_exp_1 = encrypt_zcloud_envelope(
                &enk_2_srv,
                &serde_json::json!({
                    "error_code": -1,
                    "error_message": "Viewer expired"
                })
                .to_string(),
            )
            .unwrap();
            let resp_body = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": inner_exp_1
            })
            .to_string();
            sock.write_all(http_json_response(200, "OK", &resp_body).as_bytes())
                .await
                .unwrap();

            let (sock, _) = listener.accept().await.unwrap();
            send_viewer_keys(sock, "vk-3", &enk_2_srv).await;

            let (mut sock, _) = listener.accept().await.unwrap();
            let (_, hdrs, _) = read_http_request(&mut sock).await;
            assert_eq!(hdrs.get("cloud-viewer-key").map(String::as_str), Some("vk-3"));
            let inner_exp_2 = encrypt_zcloud_envelope(
                &enk_2_srv,
                &serde_json::json!({
                    "error_code": -1,
                    "error_message": "Still expired"
                })
                .to_string(),
            )
            .unwrap();
            let resp_body = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": inner_exp_2
            })
            .to_string();
            sock.write_all(http_json_response(200, "OK", &resp_body).as_bytes())
                .await
                .unwrap();
        });

        let client = make_loopback_zcloud_client(&base_url, secret_key);

        let done_res = client
            .upload_cloud_chunk(
                &format!("{base_url}/upload_target"),
                12,
                0,
                b"hello-zcloud".to_vec(),
                r#"{"zKey":"zk1"}"#,
                "ext-b64",
                r#"{"keyVer":1}"#,
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(done_res["error_code"], -904);
        assert_eq!(done_res["file_is_done"], true);
        assert_eq!(done_res["data"]["noiseId"], "n-inner-done");

        let ok_res = client
            .upload_cloud_chunk(
                &format!("{base_url}/upload_target"),
                12,
                0,
                b"hello-zcloud".to_vec(),
                r#"{"zKey":"zk1"}"#,
                "ext-b64",
                r#"{"keyVer":1}"#,
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(ok_res["error_code"], 0);
        assert_eq!(ok_res["data"]["noiseId"], "n-inner-ok");

        let err = client
            .upload_cloud_chunk(
                &format!("{base_url}/upload_target"),
                12,
                0,
                b"hello-zcloud".to_vec(),
                r#"{"zKey":"zk1"}"#,
                "ext-b64",
                r#"{"keyVer":1}"#,
                None,
                None,
            )
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            ZaloError::Api {
                code: Some(-500),
                ref message
            } if message == "Chunk checksum mismatch"
        ));

        let expired_err = client
            .upload_cloud_chunk(
                &format!("{base_url}/upload_target"),
                12,
                0,
                b"hello-zcloud".to_vec(),
                r#"{"zKey":"zk1"}"#,
                "ext-b64",
                r#"{"keyVer":1}"#,
                None,
                None,
            )
            .await
            .unwrap_err();
        assert!(matches!(
            expired_err,
            ZaloError::Api {
                code: Some(-1),
                ref message
            } if message == "Still expired"
        ));

        srv.await.unwrap();
    }

    #[tokio::test]
    async fn upload_cloud_chunk_accepts_inner_chunk_ack() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let secret_key = STANDARD.encode([0x18u8; 16]);
        let enk = STANDARD.encode([0x39u8; 32]);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");

        let sk_srv = secret_key.clone();
        let enk_srv = enk.clone();

        let srv = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let (req_line, _, _) = read_http_request(&mut sock).await;
            assert!(req_line.starts_with("GET /api/getCloudViewerKey?"));
            let inner = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": { "viewerKey": "vk-ack", "enk": enk_srv }
            });
            let resp_body = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": crypto::encode_aes(&sk_srv, &inner.to_string()).unwrap()
            })
            .to_string();
            sock.write_all(http_json_response(200, "OK", &resp_body).as_bytes())
                .await
                .unwrap();

            let (mut sock, _) = listener.accept().await.unwrap();
            let (req_line, hdrs, _) = read_http_request(&mut sock).await;
            assert!(req_line.starts_with("POST /upload_target?"));
            assert_eq!(hdrs.get("cloud-viewer-key").map(String::as_str), Some("vk-ack"));
            let inner_ack = encrypt_zcloud_envelope(
                &enk_srv,
                &serde_json::json!({
                    "error_code": -600,
                    "error_message": "ChunkAck",
                    "data": { "noiseId": "n-inner-ack" }
                })
                .to_string(),
            )
            .unwrap();
            let resp_body = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": inner_ack
            })
            .to_string();
            sock.write_all(http_json_response(200, "OK", &resp_body).as_bytes())
                .await
                .unwrap();
        });

        let client = make_loopback_zcloud_client(&base_url, secret_key);

        let ack_res = client
            .upload_cloud_chunk(
                &format!("{base_url}/upload_target"),
                2_097_152,
                1_048_576,
                b"hello-chunk".to_vec(),
                r#"{"zKey":"zk1"}"#,
                "ext-b64",
                r#"{"keyVer":1}"#,
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(ack_res["error_code"], ZCLOUD_CODE_CHUNK_ACK);
        assert_eq!(ack_res["chunk_ack"], true);
        assert_eq!(ack_res["offset"], 1_048_576);
        assert_eq!(ack_res["data"]["noiseId"], "n-inner-ack");

        srv.await.unwrap();
    }
}
