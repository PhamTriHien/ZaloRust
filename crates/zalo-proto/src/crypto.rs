use std::collections::BTreeMap;
use std::io::Read;

use aes::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
use aes_gcm::{
    AesGcm, KeyInit,
    aead::{Aead, Payload, consts::U16},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use flate2::read::{DeflateDecoder, MultiGzDecoder, ZlibDecoder};
use md5::{Digest, Md5};
use percent_encoding::percent_decode_str;
use rand::Rng;
use sha2::Sha256;

use crate::error::{Result, ZaloError};

const ZCID_MASTER_KEY: &str = "3FC4F0D2AB50057BCE0D90D9187A22B1";
const PASSWORD_CIPHER_PUBKEY: &str = "9fc5vEW3";
const ZERO_IV: [u8; 16] = [0u8; 16];

/// Computes lowercase hex MD5 digest.
pub fn md5_hex(data: &[u8]) -> String {
    let mut hasher = Md5::new();
    hasher.update(data);
    hex::encode(hasher.finalize())
}

/// Computes lowercase hex SHA-256 digest.
pub fn sha256_hex(input: &[u8]) -> String {
    let digest = <Sha256 as sha2::Digest>::digest(input);
    hex::encode(digest)
}

/// Generates a Zalo client device identifier (`<uuid-v4>-<md5(user_agent)>`).
pub fn generate_zalo_uuid(user_agent: &str) -> String {
    format!("{}-{}", uuid::Uuid::new_v4(), md5_hex(user_agent.as_bytes()))
}

/// Computes `signkey = md5("zsecure" + req_type + sorted_param_values)`.
pub fn get_sign_key(req_type: &str, params: &BTreeMap<String, String>) -> String {
    let mut input = String::from("zsecure");
    input.push_str(req_type);
    for val in params.values() {
        input.push_str(val);
    }
    md5_hex(input.as_bytes())
}

/// Handles `zcid`, `zcid_ext`, `enc_ver`, and session-derived AES-CBC encryption for login requests.
#[derive(Debug, Clone)]
pub struct ParamsEncryptor {
    pub zcid: String,
    pub zcid_ext: String,
    pub enc_ver: String,
    pub encrypt_key: String,
}

impl ParamsEncryptor {
    /// Creates a new [`ParamsEncryptor`] with a random `zcid_ext`.
    pub fn new(api_type: u32, imei: &str, first_launch_ms: i64) -> Result<Self> {
        let zcid_ext = random_hex_string(6, 12);
        Self::new_with_ext(api_type, imei, first_launch_ms, &zcid_ext)
    }

    /// Creates a [`ParamsEncryptor`] using a caller-supplied `zcid_ext` (useful for deterministic vectors).
    pub fn new_with_ext(
        api_type: u32,
        imei: &str,
        first_launch_ms: i64,
        zcid_ext: &str,
    ) -> Result<Self> {
        if api_type == 0 || imei.is_empty() || first_launch_ms == 0 || zcid_ext.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "ParamsEncryptor requires non-empty type, imei, first_launch_ms, and zcid_ext"
                    .into(),
            ));
        }

        let msg = format!("{api_type},{imei},{first_launch_ms}");
        let zcid_bytes = encrypt_aes_cbc_raw(ZCID_MASTER_KEY.as_bytes(), msg.as_bytes())?;
        let zcid = hex::encode_upper(zcid_bytes);
        let encrypt_key = derive_encrypt_key(&zcid, zcid_ext)?;

        Ok(Self {
            zcid,
            zcid_ext: zcid_ext.to_string(),
            enc_ver: "v2".to_string(),
            encrypt_key,
        })
    }

    /// Encrypts a UTF-8 JSON payload using `encrypt_key` and returns standard base64.
    pub fn encode_resp_aes_base64(&self, plaintext: &str) -> Result<String> {
        let ct = encrypt_aes_cbc_raw(self.encrypt_key.as_bytes(), plaintext.as_bytes())?;
        Ok(STANDARD.encode(ct))
    }

    /// URL-decodes and decrypts a base64 response payload using `encrypt_key`.
    pub fn decode_resp_aes(&self, encoded: &str) -> Result<String> {
        let url_decoded = percent_decode_str(encoded)
            .decode_utf8()
            .map_err(|e| ZaloError::Crypto(format!("Invalid UTF-8 in encoded response: {e}")))?;
        let ct = STANDARD
            .decode(url_decoded.trim())
            .map_err(|e| ZaloError::Crypto(format!("Invalid base64 in encoded response: {e}")))?;
        let pt = decrypt_aes_cbc_raw(self.encrypt_key.as_bytes(), &ct)?;
        String::from_utf8(pt)
            .map_err(|e| ZaloError::Crypto(format!("Invalid UTF-8 plaintext: {e}")))
    }

    /// Returns `(zcid, zcid_ext, enc_ver)` entries ready for query/signkey construction.
    pub fn params_map(&self) -> BTreeMap<String, String> {
        let mut map = BTreeMap::new();
        map.insert("zcid".to_string(), self.zcid.clone());
        map.insert("zcid_ext".to_string(), self.zcid_ext.clone());
        map.insert("enc_ver".to_string(), self.enc_ver.clone());
        map
    }
}

/// Derives and applies Zalo Desktop `26.11.12` `PasswordCipher` AES-256-CBC password encryption.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasswordCipher {
    pub salt: String,
    pub encrypt_key: String,
}

impl PasswordCipher {
    /// Creates a new [`PasswordCipher`] with a random 8..=12-char lowercase hex salt.
    pub fn new(phone: &str, imei: &str) -> Result<Self> {
        let salt = random_hex_string(8, 12);
        Self::new_with_salt(phone, imei, salt)
    }

    /// Creates a [`PasswordCipher`] using a caller-supplied `salt` (useful for deterministic tests).
    pub fn new_with_salt(phone: &str, imei: &str, salt: impl Into<String>) -> Result<Self> {
        let salt = salt.into();
        if phone.trim().is_empty() || imei.trim().is_empty() || salt.trim().is_empty() {
            return Err(ZaloError::InvalidArgument(
                "PasswordCipher requires non-empty phone, imei, and salt".into(),
            ));
        }

        let raw = format!("{PASSWORD_CIPHER_PUBKEY}-{phone}-{imei}-{salt}");
        let hash_upper = sha256_hex(raw.as_bytes()).to_ascii_uppercase();
        let (even, mut odd) = split_even_odd(&hash_upper);
        if even.len() < 16 || odd.len() < 16 {
            return Err(ZaloError::Crypto(
                "Insufficient characters to derive PasswordCipher key".into(),
            ));
        }
        odd.reverse();

        let mut encrypt_key = String::with_capacity(32);
        for ch in &even[..16] {
            encrypt_key.push(*ch);
        }
        for ch in &odd[..16] {
            encrypt_key.push(*ch);
        }

        Ok(Self { salt, encrypt_key })
    }

    /// Reverses `password` characters, prepends `self.salt`, and encrypts with AES-256-CBC + PKCS7.
    pub fn encrypt_password(&self, password: &str) -> Result<String> {
        let rev_pw: String = password.chars().rev().collect();
        let pt = format!("{}{rev_pw}", self.salt);
        let ct = encrypt_aes_cbc_raw(self.encrypt_key.as_bytes(), pt.as_bytes())?;
        Ok(STANDARD.encode(ct))
    }
}

/// Encrypts `plaintext` with base64-encoded AES key (16, 24, or 32 bytes), zero IV, and PKCS7 padding.
pub fn encode_aes(secret_key_b64: &str, plaintext: &str) -> Result<String> {
    let key = STANDARD
        .decode(secret_key_b64.trim())
        .map_err(|e| ZaloError::Crypto(format!("Invalid base64 secret key: {e}")))?;
    let ct = encrypt_aes_cbc_raw(&key, plaintext.as_bytes())?;
    Ok(STANDARD.encode(ct))
}

/// URL-decodes (preserving `+`), base64-decodes, and decrypts `encoded` using `secret_key_b64`.
pub fn decode_aes(secret_key_b64: &str, encoded: &str) -> Result<String> {
    let key = STANDARD
        .decode(secret_key_b64.trim())
        .map_err(|e| ZaloError::Crypto(format!("Invalid base64 secret key: {e}")))?;
    let url_decoded = percent_decode_str(encoded)
        .decode_utf8()
        .map_err(|e| ZaloError::Crypto(format!("Invalid UTF-8 in encrypted payload: {e}")))?;
    let ct = STANDARD
        .decode(url_decoded.trim())
        .map_err(|e| ZaloError::Crypto(format!("Invalid base64 ciphertext: {e}")))?;
    let pt = decrypt_aes_cbc_raw(&key, &ct)?;
    String::from_utf8(pt)
        .map_err(|e| ZaloError::Crypto(format!("Invalid UTF-8 decrypted payload: {e}")))
}

/// Decodes WebSocket event payload according to Zalo's `encrypt` mode (`0..=3`).
///
/// - `0`: plain JSON string
/// - `1`: base64 + auto-inflate (zlib / raw deflate / gzip) -> JSON
/// - `2`: URL-decode + base64 + AES-GCM (16-byte nonce, 16-byte AAD) + auto-inflate -> JSON
/// - `3`: URL-decode + base64 + AES-GCM (16-byte nonce, 16-byte AAD) -> JSON
pub fn decode_event_data(
    encrypt: u8,
    data: &str,
    cipher_key: Option<&str>,
) -> Result<serde_json::Value> {
    match encrypt {
        0 => Ok(serde_json::from_str(data)?),
        1 => {
            let raw = STANDARD
                .decode(data.trim())
                .map_err(|e| ZaloError::Crypto(format!("Invalid base64 event data: {e}")))?;
            let inflated = auto_inflate(&raw)?;
            Ok(serde_json::from_slice(&inflated)?)
        }
        2 | 3 => {
            let url_decoded = percent_decode_str(data)
                .decode_utf8()
                .map_err(|e| ZaloError::Crypto(format!("Invalid UTF-8 in event data: {e}")))?;
            let buf = STANDARD
                .decode(url_decoded.trim())
                .map_err(|e| ZaloError::Crypto(format!("Invalid base64 in event data: {e}")))?;
            if buf.len() < 48 {
                return Err(ZaloError::Crypto(format!(
                    "Encrypted event payload too short: {} bytes (expected >= 48)",
                    buf.len()
                )));
            }
            let ck_b64 = cipher_key.ok_or_else(|| {
                ZaloError::Crypto("Missing WebSocket cipher_key for encrypted event".into())
            })?;
            let key_bytes = STANDARD
                .decode(ck_b64.trim())
                .map_err(|e| ZaloError::Crypto(format!("Invalid base64 cipher_key: {e}")))?;

            let iv: &[u8; 16] = buf[0..16]
                .try_into()
                .map_err(|_| ZaloError::Crypto("Invalid GCM nonce slice".into()))?;
            let aad = &buf[16..32];
            let ciphertext_and_tag = &buf[32..];

            let decrypted = decrypt_aes_gcm_16nonce(&key_bytes, iv, aad, ciphertext_and_tag)?;
            if encrypt == 2 {
                let inflated = auto_inflate(&decrypted)?;
                Ok(serde_json::from_slice(&inflated)?)
            } else {
                Ok(serde_json::from_slice(&decrypted)?)
            }
        }
        other => Err(ZaloError::Crypto(format!(
            "Invalid encrypt type: expected 0..=3, got {other}"
        ))),
    }
}

fn derive_encrypt_key(zcid: &str, zcid_ext: &str) -> Result<String> {
    let md5_upper = md5_hex(zcid_ext.as_bytes()).to_ascii_uppercase();
    let (n_even, _) = split_even_odd(&md5_upper);
    let (a_even, mut s_odd) = split_even_odd(zcid);

    if n_even.len() < 8 || a_even.len() < 12 || s_odd.len() < 12 {
        return Err(ZaloError::Crypto(
            "Insufficient characters to derive ParamsEncryptor key".into(),
        ));
    }

    s_odd.reverse();
    let mut key = String::with_capacity(32);
    for ch in &n_even[..8] {
        key.push(*ch);
    }
    for ch in &a_even[..12] {
        key.push(*ch);
    }
    for ch in &s_odd[..12] {
        key.push(*ch);
    }
    Ok(key)
}

fn split_even_odd(s: &str) -> (Vec<char>, Vec<char>) {
    let mut even = Vec::with_capacity(s.len().div_ceil(2));
    let mut odd = Vec::with_capacity(s.len() / 2);
    for (idx, ch) in s.chars().enumerate() {
        if idx % 2 == 0 {
            even.push(ch);
        } else {
            odd.push(ch);
        }
    }
    (even, odd)
}

fn random_hex_string(min_len: usize, max_len: usize) -> String {
    let mut rng = rand::thread_rng();
    let len = rng.gen_range(min_len..=max_len);
    let mut out = String::with_capacity(len);
    const HEX_CHARS: &[u8] = b"0123456789abcdef";
    for _ in 0..len {
        let idx = rng.gen_range(0..16);
        out.push(HEX_CHARS[idx] as char);
    }
    out
}

fn encrypt_aes_cbc_raw(key: &[u8], plaintext: &[u8]) -> Result<Vec<u8>> {
    match key.len() {
        16 => Ok(cbc::Encryptor::<aes::Aes128>::new_from_slices(key, &ZERO_IV)
            .map_err(|e| ZaloError::Crypto(format!("AES-128-CBC init error: {e}")))?
            .encrypt_padded_vec_mut::<Pkcs7>(plaintext)),
        24 => Ok(cbc::Encryptor::<aes::Aes192>::new_from_slices(key, &ZERO_IV)
            .map_err(|e| ZaloError::Crypto(format!("AES-192-CBC init error: {e}")))?
            .encrypt_padded_vec_mut::<Pkcs7>(plaintext)),
        32 => Ok(cbc::Encryptor::<aes::Aes256>::new_from_slices(key, &ZERO_IV)
            .map_err(|e| ZaloError::Crypto(format!("AES-256-CBC init error: {e}")))?
            .encrypt_padded_vec_mut::<Pkcs7>(plaintext)),
        n => Err(ZaloError::Crypto(format!(
            "Unsupported AES-CBC key length: {n} bytes (expected 16, 24, or 32)"
        ))),
    }
}

fn decrypt_aes_cbc_raw(key: &[u8], ciphertext: &[u8]) -> Result<Vec<u8>> {
    match key.len() {
        16 => cbc::Decryptor::<aes::Aes128>::new_from_slices(key, &ZERO_IV)
            .map_err(|e| ZaloError::Crypto(format!("AES-128-CBC init error: {e}")))?
            .decrypt_padded_vec_mut::<Pkcs7>(ciphertext)
            .map_err(|e| ZaloError::Crypto(format!("AES-128-CBC decrypt error: {e}"))),
        24 => cbc::Decryptor::<aes::Aes192>::new_from_slices(key, &ZERO_IV)
            .map_err(|e| ZaloError::Crypto(format!("AES-192-CBC init error: {e}")))?
            .decrypt_padded_vec_mut::<Pkcs7>(ciphertext)
            .map_err(|e| ZaloError::Crypto(format!("AES-192-CBC decrypt error: {e}"))),
        32 => cbc::Decryptor::<aes::Aes256>::new_from_slices(key, &ZERO_IV)
            .map_err(|e| ZaloError::Crypto(format!("AES-256-CBC init error: {e}")))?
            .decrypt_padded_vec_mut::<Pkcs7>(ciphertext)
            .map_err(|e| ZaloError::Crypto(format!("AES-256-CBC decrypt error: {e}"))),
        n => Err(ZaloError::Crypto(format!(
            "Unsupported AES-CBC key length: {n} bytes (expected 16, 24, or 32)"
        ))),
    }
}

fn decrypt_aes_gcm_16nonce(
    key: &[u8],
    iv: &[u8; 16],
    aad: &[u8],
    ciphertext_and_tag: &[u8],
) -> Result<Vec<u8>> {
    let payload = Payload {
        msg: ciphertext_and_tag,
        aad,
    };
    match key.len() {
        16 => {
            let cipher = AesGcm::<aes::Aes128, U16>::new_from_slice(key)
                .map_err(|e| ZaloError::Crypto(format!("AES-128-GCM key error: {e}")))?;
            cipher
                .decrypt(iv.into(), payload)
                .map_err(|_| ZaloError::Crypto("AES-128-GCM authentication failed".into()))
        }
        24 => {
            let cipher = AesGcm::<aes::Aes192, U16>::new_from_slice(key)
                .map_err(|e| ZaloError::Crypto(format!("AES-192-GCM key error: {e}")))?;
            cipher
                .decrypt(iv.into(), payload)
                .map_err(|_| ZaloError::Crypto("AES-192-GCM authentication failed".into()))
        }
        32 => {
            let cipher = AesGcm::<aes::Aes256, U16>::new_from_slice(key)
                .map_err(|e| ZaloError::Crypto(format!("AES-256-GCM key error: {e}")))?;
            cipher
                .decrypt(iv.into(), payload)
                .map_err(|_| ZaloError::Crypto("AES-256-GCM authentication failed".into()))
        }
        n => Err(ZaloError::Crypto(format!(
            "Unsupported AES-GCM key length: {n} bytes (expected 16, 24, or 32)"
        ))),
    }
}

#[derive(Clone, Copy)]
enum InflateFormat {
    Zlib,
    Deflate,
    Gzip,
}

fn inflate_with(data: &[u8], format: InflateFormat) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    match format {
        InflateFormat::Zlib => ZlibDecoder::new(data).read_to_end(&mut out)?,
        InflateFormat::Deflate => DeflateDecoder::new(data).read_to_end(&mut out)?,
        InflateFormat::Gzip => MultiGzDecoder::new(data).read_to_end(&mut out)?,
    };
    Ok(out)
}

fn auto_inflate(data: &[u8]) -> Result<Vec<u8>> {
    if data.is_empty() {
        return Ok(Vec::new());
    }

    let order = if data.len() >= 2 && data[0] == 0x1f && data[1] == 0x8b {
        [
            InflateFormat::Gzip,
            InflateFormat::Zlib,
            InflateFormat::Deflate,
        ]
    } else {
        [
            InflateFormat::Zlib,
            InflateFormat::Deflate,
            InflateFormat::Gzip,
        ]
    };

    let mut last_err = None;
    for format in order {
        match inflate_with(data, format) {
            Ok(out) => return Ok(out),
            Err(err) => last_err = Some(err),
        }
    }

    let last_err = last_err.expect("inflate order is non-empty");
    Err(ZaloError::Compression(format!(
        "Decompression failed (len={}, head={:02x?}): {last_err}",
        data.len(),
        &data[..data.len().min(8)]
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    const IMEI: &str = "550e8400-e29b-41d4-a716-446655440000-0123456789abcdef0123456789abcdef";
    const FIRST_LAUNCH_MS: i64 = 1_700_000_000_000;
    const ZCID_EXT: &str = "abc123def456";

    #[test]
    fn node_parity_params_encryptor_and_sign_key() {
        let enc = ParamsEncryptor::new_with_ext(30, IMEI, FIRST_LAUNCH_MS, ZCID_EXT).unwrap();
        assert_eq!(
            enc.zcid,
            "3BC3744DB883A775BC6CD223BCA97FDB5C9E6D8D71DA3011DED45EA60A04F93305195CAD6FDF2B1B29150F3BAB837E864010CEB92042C25E78D118D52B2FF168F9D56A8C1408D87114810FFFAA2A4070114D76A24AB0871692536DFDC4B3D41D"
        );
        assert_eq!(enc.encrypt_key, "3C726F743C74B8A7B6D2D434DD32670A");
        assert_eq!(enc.enc_ver, "v2");

        let login_json = format!(
            "{{\"computer_name\":\"Web\",\"imei\":\"{IMEI}\",\"language\":\"vi\",\"ts\":{FIRST_LAUNCH_MS}}}"
        );
        let ct_b64 = enc.encode_resp_aes_base64(&login_json).unwrap();
        assert_eq!(
            ct_b64,
            "Pdx4EHHbsJcFe6rhaxYKDtnENibpDUpnbDEWdY+yPyv/U59DdyurT2w2MmdfTFk2HOfjmps9+80WjPVgp4iZ9BRM/WhqFl7UT13lTiL0mWwuW7YSnwoeirE5i4LPFD6xTKQ+oFs/vXfc6GSjvVB8yyaDu8+lht7k7IGr3NyPZC/NOVo5Pd2LDOg2VSsgZhDV"
        );

        let resp_dec = enc
            .decode_resp_aes("tzClAUeverfeYc2BeXZAunVhNaeEX0wCm2C12bsyui%2BE1qHn7CDrV9FOw%2BUrhMn9kKqsGr4gxRSU%2F2OUwa0XQA%3D%3D")
            .unwrap();
        assert_eq!(
            resp_dec,
            "{\"error_code\":0,\"error_message\":\"OK\",\"data\":{\"uid\":\"123456\"}}"
        );

        let mut sign_params = BTreeMap::new();
        sign_params.insert("imei".into(), IMEI.into());
        sign_params.insert("type".into(), "30".into());
        sign_params.insert("client_version".into(), "695".into());
        sign_params.insert("computer_name".into(), "Web".into());
        assert_eq!(
            get_sign_key("getserverinfo", &sign_params),
            "2ba27b7abd66d77fe510cf7d4344a963"
        );
    }

    #[test]
    fn node_parity_encode_decode_aes_16_24_32() {
        let plain = "{\"imei\":\"test-imei\",\"msg\":\"Xin chào\"}";

        let key16 = "ABEiM0RVZneImaq7zN3u/w==";
        let expected16 = "7tTjPmMf5/pR8IQ4HODTnY5UAO2VYjhIXGl+Arp+hg+GGNv1mHkCbVMuJyUiuSs3";
        assert_eq!(encode_aes(key16, plain).unwrap(), expected16);
        assert_eq!(decode_aes(key16, expected16).unwrap(), plain);
        // Verify URL-decoding preserves '+' and decodes '%2F'
        let url_encoded16 = expected16.replace('/', "%2F").replace('+', "%2B");
        assert_eq!(decode_aes(key16, &url_encoded16).unwrap(), plain);
        let plus_preserved16 = expected16.replace('/', "%2F");
        assert_eq!(decode_aes(key16, &plus_preserved16).unwrap(), plain);

        let key24 = "ABEiM0RVZneImaq7zN3u/wARIjNEVWZ3";
        let expected24 = "ObTgOHRylzcfOBOcetCD8yloPSJGpNKBZ6Ndr4ei/KdlbMo6iGkuQa0Mm0FaMday";
        assert_eq!(encode_aes(key24, plain).unwrap(), expected24);
        assert_eq!(decode_aes(key24, expected24).unwrap(), plain);

        let key32 = "ABEiM0RVZneImaq7zN3u/wARIjNEVWZ3iJmqu8zd7v8=";
        let expected32 = "Grdq5/h5rWyhq/8SuNp2JUG5VCbPqvM4oa2WwvQy8DCd4JL9F1whHt5mMxXF0GRE";
        assert_eq!(encode_aes(key32, plain).unwrap(), expected32);
        assert_eq!(decode_aes(key32, expected32).unwrap(), plain);
    }

    #[test]
    fn node_parity_decode_event_data_modes_0_1_2_3() {
        let key16 = "ABEiM0RVZneImaq7zN3u/w==";
        let key32 = "ABEiM0RVZneImaq7zN3u/wARIjNEVWZ3iJmqu8zd7v8=";

        let ev0 = "{\"error_code\":0,\"data\":{\"msg\":\"Xin chào Zalo!\",\"num\":9007199254740992}}";
        let v0 = decode_event_data(0, ev0, None).unwrap();
        assert_eq!(v0["data"]["msg"], "Xin chào Zalo!");
        assert_eq!(v0["data"]["num"], 9_007_199_254_740_992_i64);

        let ev1 = "eJyrVkotKsovik/OT0lVsjLQUUpJLElUsqpWyi1OV7JSisjMU0jOOLwgXyEqMSdfUUlHKa80V8nK0sDA3NDS0sjUxNzEwNLSqLYWAFsvFho=";
        let v1 = decode_event_data(1, ev1, None).unwrap();
        assert_eq!(v1, v0);

        let ev2_16 = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh%2FB45e5Hxfq1sN0eJAyaoobGaKE6fupx99tJGuMetkq6JogWQM8sts%2Fm%2B4lz4xALpDO51u%2Fv9HX8eXkX0hMcdSOI0v9cmj4BhqLVFiYOb8b1uLZkq7lKcWdiA%2B%2BNfqM2rw%3D";
        let v2_16 = decode_event_data(2, ev2_16, Some(key16)).unwrap();
        assert_eq!(v2_16, v0);

        let ev3_16 = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh%2FCXVmdJ1WyQ4%2BRUztfGe%2BFCRa019OntPD9404hda1fAqHEsawHObVoB5QbgslQK%2BO9wGn7Mt%2B5CB8BrrGpkzNo3KsJl5UKqbUa6T8VuolCTznHDNAxUf8U";
        let v3_16 = decode_event_data(3, ev3_16, Some(key16)).unwrap();
        assert_eq!(v3_16, v0);

        let ev2_32 = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh%2BcHSrPlZoD9orkb%2FsQYt624cT4WrOf9WhsJciC%2FYzChUGWS0EnenfdJca%2Bn3WJ1x600pF4S4ay8lQ6WTxjGuwG05C4%2Bx1K4JHJD2NcDbQqixEJKPAxM31QUFqApyT6QYU%3D";
        let v2_32 = decode_event_data(2, ev2_32, Some(key32)).unwrap();
        assert_eq!(v2_32, v0);

        let ev3_32 = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh%2Bfo%2BTrrdhbY8YBRFB9Ebso8XDIZJuRhkf84u0v8vi3b3pyo%2B4c8RmKubyA0jCZ0m3H9aM8xojcC67fqMWG%2BAvgLHBMHuC4Tz6SCqbbQ9jaspi0%2FBgmBkn3";
        let v3_32 = decode_event_data(3, ev3_32, Some(key32)).unwrap();
        assert_eq!(v3_32, v0);

        assert!(decode_event_data(2, ev2_16, None).is_err());
        assert!(decode_event_data(4, "{}", None).is_err());
    }

    #[test]
    fn generate_zalo_uuid_format() {
        let uuid = generate_zalo_uuid("Mozilla/5.0");
        let (left, right) = uuid.rsplit_once('-').unwrap();
        assert_eq!(right.len(), 32);
        assert!(right.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(left.len(), 36);
    }

    #[test]
    fn auto_inflate_supports_gzip_zlib_and_raw_deflate() {
        use flate2::{
            Compression,
            write::{DeflateEncoder, GzEncoder, ZlibEncoder},
        };
        use std::io::Write;

        assert!(auto_inflate(&[]).unwrap().is_empty());

        let payload = serde_json::json!({
            "error_code": 0,
            "data": { "msg": "Xin chào Zalo!", "count": 42 }
        });
        let raw_bytes = payload.to_string().into_bytes();

        let mut gz_enc = GzEncoder::new(Vec::new(), Compression::default());
        gz_enc.write_all(&raw_bytes).unwrap();
        let gz_bytes = gz_enc.finish().unwrap();

        let mut zlib_enc = ZlibEncoder::new(Vec::new(), Compression::default());
        zlib_enc.write_all(&raw_bytes).unwrap();
        let zlib_bytes = zlib_enc.finish().unwrap();

        let mut deflate_enc = DeflateEncoder::new(Vec::new(), Compression::default());
        deflate_enc.write_all(&raw_bytes).unwrap();
        let deflate_bytes = deflate_enc.finish().unwrap();

        assert_eq!(
            decode_event_data(1, &STANDARD.encode(&gz_bytes), None).unwrap(),
            payload
        );
        assert_eq!(
            decode_event_data(1, &STANDARD.encode(&zlib_bytes), None).unwrap(),
            payload
        );

        let key16 = "ABEiM0RVZneImaq7zN3u/w==";
        let key_bytes = STANDARD.decode(key16).unwrap();
        let cipher = AesGcm::<aes::Aes128, U16>::new_from_slice(&key_bytes).unwrap();
        let iv = [5u8; 16];
        let aad = [11u8; 16];

        for compressed in [&gz_bytes, &zlib_bytes, &deflate_bytes] {
            let ct = cipher
                .encrypt(
                    (&iv).into(),
                    Payload {
                        msg: compressed,
                        aad: &aad,
                    },
                )
                .unwrap();
            let mut framed = Vec::with_capacity(32 + ct.len());
            framed.extend_from_slice(&iv);
            framed.extend_from_slice(&aad);
            framed.extend_from_slice(&ct);
            let encoded = STANDARD.encode(framed);
            assert_eq!(decode_event_data(2, &encoded, Some(key16)).unwrap(), payload);
        }

        let err = auto_inflate(&[0xff, 0x00, 0xab, 0xcd]).unwrap_err();
        assert!(matches!(err, ZaloError::Compression(_)));
        assert!(err.to_string().contains("Decompression failed (len=4, head=[ff, 00, ab, cd])"));
    }

    #[test]
    fn password_cipher_matches_zalo_desktop_spec() {
        let cipher = PasswordCipher::new_with_salt("0912345678", IMEI, "a1b2c3d4").unwrap();
        assert_eq!(cipher.encrypt_key.len(), 32);
        assert!(cipher.encrypt_key.is_ascii());

        let cipher2 = PasswordCipher::new_with_salt("0912345678", IMEI, "a1b2c3d4").unwrap();
        assert_eq!(cipher, cipher2);

        let raw = format!("{PASSWORD_CIPHER_PUBKEY}-0912345678-{IMEI}-a1b2c3d4");
        let digest_upper = sha256_hex(raw.as_bytes()).to_ascii_uppercase();
        assert_eq!(digest_upper.len(), 64);
        let (even, mut odd) = split_even_odd(&digest_upper);
        odd.reverse();
        let expected_key: String = even[..16].iter().chain(&odd[..16]).collect();
        assert_eq!(cipher.encrypt_key, expected_key);

        let password = "P@ssw0rd!XinChào";
        let encrypted_b64 = cipher.encrypt_password(password).unwrap();
        let ct = STANDARD.decode(&encrypted_b64).unwrap();
        let pt = decrypt_aes_cbc_raw(cipher.encrypt_key.as_bytes(), &ct).unwrap();
        let pt_str = String::from_utf8(pt).unwrap();
        let rev_pw: String = password.chars().rev().collect();
        assert_eq!(pt_str, format!("a1b2c3d4{rev_pw}"));

        let random_cipher = PasswordCipher::new("0912345678", IMEI).unwrap();
        assert!((8..=12).contains(&random_cipher.salt.len()));
        assert!(random_cipher.salt.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(random_cipher.encrypt_key.len(), 32);

        assert!(PasswordCipher::new_with_salt("", IMEI, "a1b2c3d4").is_err());
        assert!(PasswordCipher::new_with_salt("0912345678", "", "a1b2c3d4").is_err());
        assert!(PasswordCipher::new_with_salt("0912345678", IMEI, "").is_err());
    }
}
