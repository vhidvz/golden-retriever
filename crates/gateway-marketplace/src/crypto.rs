//! Verification and content protection for marketplace artifacts.
//!
//! The wire constructions are the server's, reproduced byte-for-byte:
//!
//! - artifact blob (`hmac-ctr-v1`): `nonce(16) || tag(32) || ciphertext`, where
//!   `tag = HMAC-SHA256(content_key, b"tag" || nonce || ciphertext)` and keystream block `i` is
//!   `HMAC-SHA256(content_key, b"stream" || nonce || u64_be(i))`;
//! - key wrap (`x25519-hmac-ctr-v1`): `ephemeral_public(32) || encrypt(wrap_key, content_key)`,
//!   with `shared = X25519(device_private, ephemeral_public)` and
//!   `wrap_key = HMAC-SHA256(shared, b"wrap" || ephemeral_public || device_public)`;
//! - version signature: Ed25519 over compact sorted-key JSON with Python's ASCII escaping:
//!   `{"artifact_hash","manifest","skill_id","version"}`.
//!
//! Sources read on 2026-12-25: `server/marketplace/crypto.py`,
//! `server/marketplace/services.py`, `server/marketplace/tests/test_marketplace.py` and
//! `docs/golden-retriever/contracts/marketplace.md`. Ed25519 verification uses `ring` 0.17.14
//! (local crates.io source; `ring::signature::ED25519`). Device key generation draws 32 bytes
//! from the operating system's secure random source through `ring::rand::SystemRandom` and
//! `SecureRandom::fill` (ring 0.17.14 local crate source); the public key is derived with the
//! RFC 7748 base point. HMAC-SHA256 uses `hmac` 0.13.0 and `sha2` 0.11.3 (RustCrypto; local
//! crate sources). Ring 0.17.14's agreement API only accepts generated ephemeral private keys,
//! not a raw device key from the credential store, so the RFC 7748 X25519 ladder is implemented
//! locally against the server's `x25519` and RFC 7748 vectors (see the crate README). Secrets
//! are zeroized on drop and redacted from `Debug`.

use crate::wire::{VersionPublic, WrappedKey};
use base64::Engine as _;
use hmac::{Hmac, KeyInit, Mac};
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::UnparsedPublicKey;
use sha2::{Digest, Sha256};
use std::fmt;
use thiserror::Error;
use zeroize::Zeroize;

pub const ARTIFACT_ALGORITHM: &str = "hmac-ctr-v1";
pub const KEY_ALGORITHM: &str = "x25519-hmac-ctr-v1";

type HmacSha256 = Hmac<Sha256>;

#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum CryptoError {
    #[error("a key or digest is not the expected length or encoding")]
    InvalidEncoding,
    #[error("the protection algorithm is not supported")]
    UnsupportedAlgorithm,
    #[error("the artifact hash does not match the encrypted blob")]
    InvalidArtifactHash,
    #[error("the version signature is not valid")]
    InvalidSignature,
    #[error("the artifact ciphertext is malformed or too short")]
    InvalidCiphertext,
    #[error("the artifact authentication tag does not match")]
    AuthenticationFailed,
    #[error("the wrapped key is malformed or cannot be unwrapped")]
    InvalidWrap,
    #[error("the manifest contains a number that cannot be canonicalized")]
    UnsupportedManifestNumber,
    #[error("the operating system's random source could not be read")]
    RandomnessUnavailable,
}

/// A 32-byte content key. Redacted from `Debug` and zeroized on drop.
pub struct ContentKey([u8; 32]);

impl ContentKey {
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        ContentKey(bytes)
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Debug for ContentKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ContentKey(<redacted>)")
    }
}

impl Drop for ContentKey {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// A device's X25519 key pair. The private key is zeroized on drop and both keys are redacted
/// from `Debug`; only the credential store or the crypto calls inside this crate see the
/// private bytes.
#[derive(Clone)]
pub struct DeviceKeyPair {
    private: [u8; 32],
    public: [u8; 32],
}

const X25519_BASEPOINT: [u8; 32] = {
    let mut point = [0u8; 32];
    point[0] = 9;
    point
};

impl DeviceKeyPair {
    /// Generates a fresh device key pair from the operating system's secure random source
    /// (`ring::rand::SystemRandom`, ring 0.17.14), never from a pseudo-random or fixed value.
    pub fn generate() -> Result<Self, CryptoError> {
        let random = SystemRandom::new();
        let mut private = [0u8; 32];
        random.fill(&mut private).map_err(|_| CryptoError::RandomnessUnavailable)?;
        Ok(Self::from_private_bytes(private))
    }

    /// Rebuilds a key pair from the 32 private bytes kept in the credential store. The public
    /// key is derived from the private key with RFC 7748's base point.
    pub fn from_private_bytes(private: [u8; 32]) -> Self {
        let public = x25519(&private, &X25519_BASEPOINT);
        Self { private, public }
    }

    /// Rebuilds a key pair from the base64 private key stored in the OS credential store.
    pub fn from_private_base64(text: &str) -> Result<Self, CryptoError> {
        let mut bytes = base64::engine::general_purpose::STANDARD.decode(text.trim().as_bytes()).map_err(|_| CryptoError::InvalidEncoding)?;
        let private: [u8; 32] = bytes.as_slice().try_into().map_err(|_| CryptoError::InvalidEncoding)?;
        bytes.zeroize();
        Ok(Self::from_private_bytes(private))
    }

    /// The base64 private key for the credential store. Never write this to a file, log or view.
    pub fn private_key_base64(&self) -> String {
        base64::engine::general_purpose::STANDARD.encode(self.private)
    }

    /// The base64 public key sent to `POST /v1/marketplace/devices`.
    pub fn public_key_base64(&self) -> String {
        base64::engine::general_purpose::STANDARD.encode(self.public)
    }

    /// The 32 private bytes for the crate's unwrap/decrypt calls.
    pub fn private_bytes(&self) -> &[u8; 32] {
        &self.private
    }

    /// The 32 public bytes for the crate's unwrap/decrypt calls.
    pub fn public_bytes(&self) -> &[u8; 32] {
        &self.public
    }
}

impl fmt::Debug for DeviceKeyPair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceKeyPair").field("private", &"<redacted>").field("public", &"<redacted>").finish()
    }
}

impl Drop for DeviceKeyPair {
    fn drop(&mut self) {
        self.private.zeroize();
        self.public.zeroize();
    }
}

/// Decrypted artifact bytes, held in memory only. Redacted from `Debug` and zeroized on drop.
pub struct Plaintext(Vec<u8>);

impl Plaintext {
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Hand the bytes to the caller, who then owns zeroizing them. Prefer keeping the
    /// [`Plaintext`] wrapper while the bytes are in use.
    pub fn into_vec(mut self) -> Vec<u8> {
        std::mem::take(&mut self.0)
    }
}

impl fmt::Debug for Plaintext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Plaintext").field("len", &self.0.len()).field("bytes", &"<redacted>").finish()
    }
}

impl Drop for Plaintext {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// Lowercase hex SHA-256 of the encrypted blob.
pub fn artifact_hash(blob: &[u8]) -> String {
    hex(&Sha256::digest(blob))
}

/// The exact bytes the server signs: compact JSON with sorted keys and no spaces, matching
/// Python's `json.dumps(..., sort_keys=True, separators=(",", ":"))` (including ASCII
/// escaping of non-ASCII strings).
pub fn canonical_signing_bytes(skill_id: &str, version: u32, manifest: &serde_json::Value, artifact_hash_hex: &str) -> Result<Vec<u8>, CryptoError> {
    let mut out = String::new();
    out.push_str("{\"artifact_hash\":");
    write_json_string(&mut out, artifact_hash_hex);
    out.push_str(",\"manifest\":");
    write_json_value(&mut out, manifest)?;
    out.push_str(",\"skill_id\":");
    write_json_string(&mut out, skill_id);
    out.push_str(",\"version\":");
    out.push_str(&version.to_string());
    out.push('}');
    Ok(out.into_bytes())
}

/// Verify the Ed25519 signature over the canonical signing bytes.
pub fn verify_version_signature(
    skill_id: &str,
    version: u32,
    manifest: &serde_json::Value,
    artifact_hash_hex: &str,
    signing_key_hex: &str,
    signature_hex: &str,
) -> Result<(), CryptoError> {
    let public = hex_decode(signing_key_hex)?;
    let signature = hex_decode(signature_hex)?;
    if public.len() != 32 || signature.len() != 64 {
        return Err(CryptoError::InvalidSignature);
    }
    let message = canonical_signing_bytes(skill_id, version, manifest, artifact_hash_hex)?;
    UnparsedPublicKey::new(&ring::signature::ED25519, &public).verify(&message, &signature).map_err(|_| CryptoError::InvalidSignature)
}

/// Verify the encrypted blob against its expected lowercase SHA-256 hex digest.
pub fn verify_artifact(blob: &[u8], expected_hash_hex: &str) -> Result<(), CryptoError> {
    let expected = hex_decode(expected_hash_hex)?;
    if expected.len() != 32 {
        return Err(CryptoError::InvalidEncoding);
    }
    let actual = Sha256::digest(blob);
    if ct_eq(&actual, &expected) { Ok(()) } else { Err(CryptoError::InvalidArtifactHash) }
}

/// Verify hash and signature for a version, in the contract's order and before any key
/// unwrapping.
pub fn verify_version(version: &VersionPublic, skill_id: &str, blob: &[u8]) -> Result<(), CryptoError> {
    if version.encryption.algorithm != ARTIFACT_ALGORITHM || version.encryption.key_algorithm != KEY_ALGORITHM {
        return Err(CryptoError::UnsupportedAlgorithm);
    }
    verify_artifact(blob, &version.artifact_hash)?;
    verify_version_signature(skill_id, version.version, &version.manifest, &version.artifact_hash, &version.signing_key, &version.signature)
}

/// Unwrap the content key from the server's wrapped-key bytes with the device's X25519 key
/// pair. The returned key is redacted and zeroized on drop.
pub fn unwrap_content_key(wrapped: &[u8], device_private_key: &[u8; 32], device_public_key: &[u8; 32]) -> Result<ContentKey, CryptoError> {
    if wrapped.len() < 32 + 48 {
        return Err(CryptoError::InvalidWrap);
    }
    let (ephemeral, encrypted) = wrapped.split_at(32);
    let ephemeral: [u8; 32] = ephemeral.try_into().map_err(|_| CryptoError::InvalidWrap)?;
    let shared = x25519(device_private_key, &ephemeral);
    if shared.iter().all(|byte| *byte == 0) {
        return Err(CryptoError::InvalidWrap);
    }
    let wrap_key = hmac_sha256(&shared, &[b"wrap", ephemeral.as_slice(), device_public_key])?;
    let mut plain = decrypt_with_key(&wrap_key, encrypted)?;
    if plain.len() != 32 {
        plain.zeroize();
        return Err(CryptoError::InvalidWrap);
    }
    let mut key = [0u8; 32];
    key.copy_from_slice(&plain);
    plain.zeroize();
    Ok(ContentKey(key))
}

/// Validate the wrapped-key algorithm and decode its base64 before unwrapping.
pub fn unwrap_wrapped_key(wrapped: &WrappedKey, device_private_key: &[u8; 32], device_public_key: &[u8; 32]) -> Result<ContentKey, CryptoError> {
    if wrapped.algorithm != KEY_ALGORITHM {
        return Err(CryptoError::UnsupportedAlgorithm);
    }
    let bytes = base64::engine::general_purpose::STANDARD.decode(wrapped.wrapped_key.as_bytes()).map_err(|_| CryptoError::InvalidEncoding)?;
    unwrap_content_key(&bytes, device_private_key, device_public_key)
}

/// Authenticate and decrypt an `hmac-ctr-v1` blob. The tag is verified before any plaintext
/// is produced.
pub fn decrypt_artifact(key: &ContentKey, blob: &[u8]) -> Result<Plaintext, CryptoError> {
    Ok(Plaintext(decrypt_with_key(key.as_bytes(), blob)?))
}

/// Verify the version (hash and signature), unwrap the key, then decrypt in memory. Nothing is
/// unwrapped before the hash and signature pass.
pub fn decrypt_version(
    version: &VersionPublic,
    skill_id: &str,
    blob: &[u8],
    wrapped: &WrappedKey,
    device_private_key: &[u8; 32],
    device_public_key: &[u8; 32],
) -> Result<Plaintext, CryptoError> {
    verify_version(version, skill_id, blob)?;
    if wrapped.algorithm != version.encryption.key_algorithm || wrapped.key_id != version.encryption.key_id || wrapped.version != version.version {
        return Err(CryptoError::UnsupportedAlgorithm);
    }
    let key = unwrap_wrapped_key(wrapped, device_private_key, device_public_key)?;
    decrypt_artifact(&key, blob)
}

// ---------- HMAC-SHA256 and the hmac-ctr-v1 stream cipher ----------

fn hmac_sha256(key: &[u8], parts: &[&[u8]]) -> Result<[u8; 32], CryptoError> {
    let mut mac = HmacSha256::new_from_slice(key).map_err(|_| CryptoError::InvalidEncoding)?;
    for part in parts {
        mac.update(part);
    }
    let bytes = mac.finalize().into_bytes();
    let mut out = [0u8; 32];
    out.copy_from_slice(&bytes);
    Ok(out)
}

fn keystream(key: &[u8], nonce: &[u8], length: usize) -> Result<Vec<u8>, CryptoError> {
    if nonce.len() != 16 {
        return Err(CryptoError::InvalidCiphertext);
    }
    let mut out = Vec::with_capacity(length);
    let mut counter: u64 = 0;
    while out.len() < length {
        let block = hmac_sha256(key, &[b"stream", nonce, &counter.to_be_bytes()])?;
        let take = (length - out.len()).min(block.len());
        out.extend_from_slice(&block[..take]);
        counter = counter.checked_add(1).ok_or(CryptoError::InvalidCiphertext)?;
    }
    Ok(out)
}

fn decrypt_with_key(key: &[u8], blob: &[u8]) -> Result<Vec<u8>, CryptoError> {
    if blob.len() < 48 {
        return Err(CryptoError::InvalidCiphertext);
    }
    let (nonce, rest) = blob.split_at(16);
    let (tag, cipher) = rest.split_at(32);
    let mut mac = HmacSha256::new_from_slice(key).map_err(|_| CryptoError::InvalidEncoding)?;
    mac.update(b"tag");
    mac.update(nonce);
    mac.update(cipher);
    mac.verify_slice(tag).map_err(|_| CryptoError::AuthenticationFailed)?;
    let stream = keystream(key, nonce, cipher.len())?;
    let mut plain = Vec::with_capacity(cipher.len());
    for (cipher_byte, stream_byte) in cipher.iter().zip(stream.iter()) {
        plain.push(cipher_byte ^ stream_byte);
    }
    Ok(plain)
}

// ---------- canonical JSON matching Python's json.dumps(sort_keys=True, separators=(",", ":")) ----------

fn write_json_value(out: &mut String, value: &serde_json::Value) -> Result<(), CryptoError> {
    match value {
        serde_json::Value::Null => out.push_str("null"),
        serde_json::Value::Bool(true) => out.push_str("true"),
        serde_json::Value::Bool(false) => out.push_str("false"),
        serde_json::Value::Number(number) => write_json_number(out, number)?,
        serde_json::Value::String(text) => write_json_string(out, text),
        serde_json::Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_json_value(out, item)?;
            }
            out.push(']');
        }
        serde_json::Value::Object(object) => {
            let mut keys: Vec<&String> = object.keys().collect();
            keys.sort();
            out.push('{');
            for (index, key) in keys.into_iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_json_string(out, key);
                out.push(':');
                write_json_value(out, &object[key])?;
            }
            out.push('}');
        }
    }
    Ok(())
}

fn write_json_number(out: &mut String, number: &serde_json::Number) -> Result<(), CryptoError> {
    if let Some(integer) = number.as_i64() {
        out.push_str(&integer.to_string());
        Ok(())
    } else if let Some(integer) = number.as_u64() {
        out.push_str(&integer.to_string());
        Ok(())
    } else if let Some(float) = number.as_f64() {
        out.push_str(&format_python_float(float)?);
        Ok(())
    } else {
        Err(CryptoError::UnsupportedManifestNumber)
    }
}

/// Format a finite float the way Python's `json.dumps`/`repr(float)` does for the common
/// thresholds: scientific notation outside `[1e-4, 1e16)` with a signed, at-least-two-digit
/// exponent; decimal notation with a trailing `.0` otherwise.
fn format_python_float(value: f64) -> Result<String, CryptoError> {
    if !value.is_finite() {
        return Err(CryptoError::UnsupportedManifestNumber);
    }
    if value == 0.0 {
        return Ok(if value.is_sign_negative() { "-0.0".to_owned() } else { "0.0".to_owned() });
    }
    let absolute = value.abs();
    if !(1e-4..1e16).contains(&absolute) {
        let rendered = format!("{value:e}");
        let (mantissa, exponent) = rendered.split_once('e').ok_or(CryptoError::UnsupportedManifestNumber)?;
        let exponent: i32 = exponent.parse().map_err(|_| CryptoError::UnsupportedManifestNumber)?;
        let sign = if exponent < 0 { '-' } else { '+' };
        let magnitude = exponent.unsigned_abs();
        let width = if magnitude < 100 { 2 } else { 3 };
        return Ok(format!("{mantissa}e{sign}{magnitude:0width$}", width = width));
    }
    let mut rendered = format!("{value}");
    if !rendered.contains('.') && !rendered.contains('e') && !rendered.contains('E') {
        rendered.push_str(".0");
    }
    Ok(rendered)
}

fn write_json_string(out: &mut String, text: &str) {
    out.push('"');
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || (c as u32) == 0x7f || !c.is_ascii() => {
                let mut units = [0u16; 2];
                for unit in c.encode_utf16(&mut units) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

// ---------- hex and constant-time comparison helpers ----------

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    out
}

fn hex_decode(text: &str) -> Result<Vec<u8>, CryptoError> {
    let bytes = text.as_bytes();
    if !bytes.len().is_multiple_of(2) {
        return Err(CryptoError::InvalidEncoding);
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for &[high, low] in bytes.as_chunks::<2>().0 {
        let high = hex_nibble(high).ok_or(CryptoError::InvalidEncoding)?;
        let low = hex_nibble(low).ok_or(CryptoError::InvalidEncoding)?;
        out.push((high << 4) | low);
    }
    Ok(out)
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut difference = 0u8;
    for (left, right) in a.iter().zip(b.iter()) {
        difference |= left ^ right;
    }
    difference == 0
}

// ---------- RFC 7748 X25519 (raw private key agreement) ----------
//
// Ring 0.17.14's `agreement::EphemeralPrivateKey` cannot be built from a raw 32-byte device
// private key, so the field arithmetic and Montgomery ladder below follow RFC 7748 and the
// server's pure-Python implementation. Field elements use five 51-bit limbs in u64 with
// u128 intermediates; the ladder is fixed-iteration and the swap is masked.

const MASK51: u64 = (1u64 << 51) - 1;
const MASK51_U128: u128 = MASK51 as u128;

#[derive(Clone, Copy)]
struct Field([u64; 5]);

impl Field {
    const ZERO: Field = Field([0; 5]);
    const ONE: Field = Field([1, 0, 0, 0, 0]);

    fn from_bytes(bytes: &[u8; 32]) -> Field {
        let mut masked = *bytes;
        masked[31] &= 127;
        let mut limbs = [0u64; 5];
        for (index, limb) in limbs.iter_mut().enumerate() {
            let mut value = 0u64;
            for bit in 0..51 {
                let bit_index = index * 51 + bit;
                let set = (masked[bit_index / 8] >> (bit_index % 8)) & 1;
                value |= (set as u64) << bit;
            }
            *limb = value;
        }
        Field(limbs)
    }

    fn to_bytes(self) -> [u8; 32] {
        // Canonical reduction: value + 19 carries out of bit 255 exactly when value >= p.
        let mut candidate = [0u64; 5];
        let mut carry = 19u64;
        for (index, slot) in candidate.iter_mut().enumerate() {
            let sum = self.0[index] + carry;
            *slot = sum & MASK51;
            carry = sum >> 51;
        }
        let limbs = if carry == 1 { candidate } else { self.0 };
        let mut out = [0u8; 32];
        for (index, limb) in limbs.iter().enumerate() {
            for bit in 0..51 {
                let bit_index = index * 51 + bit;
                if (limb >> bit) & 1 != 0 {
                    out[bit_index / 8] |= 1 << (bit_index % 8);
                }
            }
        }
        out
    }

    fn carry(t: [u128; 5]) -> Field {
        let mut t = t;
        for _ in 0..10 {
            for index in 0..5 {
                let carry = t[index] >> 51;
                t[index] &= MASK51_U128;
                if index == 4 {
                    t[0] += carry * 19;
                } else {
                    t[index + 1] += carry;
                }
            }
        }
        Field([t[0] as u64, t[1] as u64, t[2] as u64, t[3] as u64, t[4] as u64])
    }

    fn add(self, other: Field) -> Field {
        Field::carry([
            self.0[0] as u128 + other.0[0] as u128,
            self.0[1] as u128 + other.0[1] as u128,
            self.0[2] as u128 + other.0[2] as u128,
            self.0[3] as u128 + other.0[3] as u128,
            self.0[4] as u128 + other.0[4] as u128,
        ])
    }

    fn sub(self, other: Field) -> Field {
        // Add 2p before subtracting so every limb stays non-negative.
        let two_p0 = 2 * (MASK51 as u128 - 18);
        let two_p = 2 * MASK51 as u128;
        Field::carry([
            self.0[0] as u128 + two_p0 - other.0[0] as u128,
            self.0[1] as u128 + two_p - other.0[1] as u128,
            self.0[2] as u128 + two_p - other.0[2] as u128,
            self.0[3] as u128 + two_p - other.0[3] as u128,
            self.0[4] as u128 + two_p - other.0[4] as u128,
        ])
    }

    fn mul(self, other: Field) -> Field {
        let a = self.0.map(|limb| limb as u128);
        let b = other.0.map(|limb| limb as u128);
        let mut t = [0u128; 5];
        for (i, left) in a.iter().enumerate() {
            for (j, right) in b.iter().enumerate() {
                let product = left * right;
                let index = i + j;
                if index < 5 {
                    t[index] += product;
                } else {
                    t[index - 5] += product * 19;
                }
            }
        }
        Field::carry(t)
    }

    fn square(self) -> Field {
        self.mul(self)
    }

    fn mul_small(self, value: u64) -> Field {
        self.mul(Field([value, 0, 0, 0, 0]))
    }

    /// `self^(p-2) mod p`, the multiplicative inverse for a non-zero element.
    fn invert(self) -> Field {
        let mut exponent = [0xffu8; 32];
        exponent[0] = 0xeb;
        exponent[31] = 0x7f;
        let mut result = Field::ONE;
        for bit in (0..255).rev() {
            result = result.square();
            if (exponent[bit / 8] >> (bit % 8)) & 1 == 1 {
                result = result.mul(self);
            }
        }
        result
    }
}

fn cswap(left: &mut Field, right: &mut Field, swap: u8) {
    let mask = 0u64.wrapping_sub((swap & 1) as u64);
    for index in 0..5 {
        let difference = mask & (left.0[index] ^ right.0[index]);
        left.0[index] ^= difference;
        right.0[index] ^= difference;
    }
}

fn x25519(scalar: &[u8; 32], point: &[u8; 32]) -> [u8; 32] {
    let mut k = *scalar;
    k[0] &= 248;
    k[31] &= 127;
    k[31] |= 64;
    let x1 = Field::from_bytes(point);
    let mut x2 = Field::ONE;
    let mut z2 = Field::ZERO;
    let mut x3 = x1;
    let mut z3 = Field::ONE;
    let mut swap = 0u8;
    for bit in (0..255).rev() {
        let kt = (k[bit / 8] >> (bit % 8)) & 1;
        swap ^= kt;
        cswap(&mut x2, &mut x3, swap);
        cswap(&mut z2, &mut z3, swap);
        swap = kt;
        let a = x2.add(z2);
        let aa = a.square();
        let b = x2.sub(z2);
        let bb = b.square();
        let e = aa.sub(bb);
        let c = x3.add(z3);
        let d = x3.sub(z3);
        let da = d.mul(a);
        let cb = c.mul(b);
        let x3_new = da.add(cb).square();
        let z3_new = x1.mul(da.sub(cb).square());
        let x2_new = aa.mul(bb);
        let z2_new = e.mul(aa.add(e.mul_small(121665)));
        x2 = x2_new;
        z2 = z2_new;
        x3 = x3_new;
        z3 = z3_new;
    }
    cswap(&mut x2, &mut x3, swap);
    cswap(&mut z2, &mut z3, swap);
    x2.mul(z2.invert()).to_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Vectors {
        root: serde_json::Value,
    }

    impl Vectors {
        fn load() -> Vectors {
            let text = include_str!("../tests/fixtures/crypto_vectors.json");
            Vectors { root: serde_json::from_str(text).expect("fixture JSON") }
        }

        fn str(&self, key: &str) -> &str {
            self.root[key].as_str().expect(key)
        }

        fn bytes(&self, key: &str) -> Vec<u8> {
            hex_decode(self.str(key)).expect("hex fixture")
        }

        fn array32(&self, key: &str) -> [u8; 32] {
            self.bytes(key).try_into().expect("32-byte fixture")
        }
    }

    #[test]
    fn x25519_matches_rfc_7748_and_the_server_vectors() {
        let vectors = Vectors::load();
        let device_private = vectors.array32("device_private");
        let device_public = vectors.array32("device_public");
        let ephemeral_private = hex_decode("5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb").unwrap().try_into().unwrap();
        let basepoint: [u8; 32] = vectors.array32("rfc_basepoint");
        assert_eq!(x25519(&device_private, &basepoint), device_public, "Alice's public key matches RFC 7748");
        assert_eq!(x25519(&ephemeral_private, &basepoint), vectors.array32("ephemeral_public"), "Bob's public key matches RFC 7748");
        let shared = vectors.array32("shared");
        assert_eq!(x25519(&device_private, &vectors.array32("ephemeral_public")), shared);
        assert_eq!(x25519(&ephemeral_private, &device_public), shared);

        let iter_one = vectors.array32("rfc_iter_1");
        assert_eq!(x25519(&basepoint, &basepoint), iter_one);
    }

    #[test]
    fn ed25519_empty_vector_verifies_and_tampering_fails() {
        let vectors = Vectors::load();
        let public = vectors.bytes("signing_key");
        let signature = vectors.bytes("empty_signature");
        let key = UnparsedPublicKey::new(&ring::signature::ED25519, &public);
        assert!(key.verify(b"", &signature).is_ok());
        assert!(key.verify(b"tampered", &signature).is_err());
    }

    #[test]
    fn canonical_bytes_and_signature_match_the_server_fixture() {
        let vectors = Vectors::load();
        let manifest = vectors.root["manifest"].clone();
        let canonical = canonical_signing_bytes(
            vectors.str("skill_id"),
            vectors.root["version"].as_u64().unwrap() as u32,
            &manifest,
            vectors.str("artifact_hash"),
        )
        .unwrap();
        assert_eq!(String::from_utf8(canonical).unwrap(), vectors.str("manifest_canonical_json"));

        verify_version_signature(
            vectors.str("skill_id"),
            vectors.root["version"].as_u64().unwrap() as u32,
            &manifest,
            vectors.str("artifact_hash"),
            vectors.str("signing_key"),
            vectors.str("signature"),
        )
        .unwrap();
    }

    #[test]
    fn unicode_manifest_matches_python_ensure_ascii_canonical_json() {
        let vectors = Vectors::load();
        let unicode = &vectors.root["unicode"];
        let manifest = unicode["manifest"].clone();
        let canonical = canonical_signing_bytes(
            unicode["skill_id"].as_str().unwrap(),
            unicode["version"].as_u64().unwrap() as u32,
            &manifest,
            unicode["artifact_hash"].as_str().unwrap(),
        )
        .unwrap();
        assert_eq!(String::from_utf8(canonical).unwrap(), unicode["canonical_json"].as_str().unwrap());
        verify_version_signature(
            unicode["skill_id"].as_str().unwrap(),
            unicode["version"].as_u64().unwrap() as u32,
            &manifest,
            unicode["artifact_hash"].as_str().unwrap(),
            vectors.str("signing_key"),
            unicode["signature"].as_str().unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn wrong_signature_manifest_version_and_hash_are_refused() {
        let vectors = Vectors::load();
        let manifest = vectors.root["manifest"].clone();
        let version = vectors.root["version"].as_u64().unwrap() as u32;
        let skill_id = vectors.str("skill_id");
        let artifact_hash = vectors.str("artifact_hash");
        let signing_key = vectors.str("signing_key");
        let signature = vectors.str("signature");

        let wrong_signature = format!("00{}", &signature[2..]);
        assert_eq!(
            verify_version_signature(skill_id, version, &manifest, artifact_hash, signing_key, &wrong_signature),
            Err(CryptoError::InvalidSignature)
        );
        let mut changed_manifest = manifest.clone();
        changed_manifest["permissions"] = serde_json::json!(["everything"]);
        assert_eq!(
            verify_version_signature(skill_id, version, &changed_manifest, artifact_hash, signing_key, signature),
            Err(CryptoError::InvalidSignature)
        );
        assert_eq!(
            verify_version_signature(skill_id, version + 1, &manifest, artifact_hash, signing_key, signature),
            Err(CryptoError::InvalidSignature)
        );
        assert_eq!(
            verify_version_signature("other-skill", version, &manifest, artifact_hash, signing_key, signature),
            Err(CryptoError::InvalidSignature)
        );

        let blob = vectors.bytes("artifact_blob");
        assert_eq!(artifact_hash_bytes(&blob), artifact_hash);
        verify_artifact(&blob, artifact_hash).unwrap();
        let wrong_hash = format!("00{}", &artifact_hash[2..]);
        assert_eq!(verify_artifact(&blob, &wrong_hash), Err(CryptoError::InvalidArtifactHash));
        let mut tampered_blob = blob.clone();
        let last = tampered_blob.len() - 1;
        tampered_blob[last] ^= 1;
        assert_eq!(verify_artifact(&tampered_blob, artifact_hash), Err(CryptoError::InvalidArtifactHash));
        assert_eq!(verify_artifact(&blob, "zz"), Err(CryptoError::InvalidEncoding));
    }

    fn artifact_hash_bytes(blob: &[u8]) -> String {
        artifact_hash(blob)
    }

    #[test]
    fn wrapped_key_unwraps_with_the_device_key_and_fails_for_another_device() {
        let vectors = Vectors::load();
        let wrapped = vectors.bytes("wrapped_key");
        let device_private = vectors.array32("device_private");
        let device_public = vectors.array32("device_public");
        let key = unwrap_content_key(&wrapped, &device_private, &device_public).unwrap();
        assert_eq!(key.as_bytes().as_slice(), vectors.bytes("content_key"));

        let wrong_private = [7u8; 32];
        let wrong_public = x25519(&wrong_private, &vectors.array32("rfc_basepoint"));
        assert!(unwrap_content_key(&wrapped, &wrong_private, &wrong_public).is_err());
        assert!(unwrap_content_key(&wrapped, &device_private, &wrong_public).is_err());
        assert_eq!(unwrap_content_key(&wrapped[..79], &device_private, &device_public).unwrap_err(), CryptoError::InvalidWrap);
    }

    #[test]
    fn artifact_decrypts_with_the_fixture_key_and_refuses_tampering() {
        let vectors = Vectors::load();
        let key = ContentKey::from_bytes(vectors.array32("content_key"));
        let blob = vectors.bytes("artifact_blob");
        let plain = decrypt_artifact(&key, &blob).unwrap();
        assert_eq!(plain.as_bytes(), vectors.str("plaintext").as_bytes());

        let mut tampered_cipher = blob.clone();
        let last = tampered_cipher.len() - 1;
        tampered_cipher[last] ^= 1;
        assert_eq!(decrypt_artifact(&key, &tampered_cipher).unwrap_err(), CryptoError::AuthenticationFailed);
        let mut tampered_tag = blob.clone();
        tampered_tag[16] ^= 1;
        assert_eq!(decrypt_artifact(&key, &tampered_tag).unwrap_err(), CryptoError::AuthenticationFailed);
        let wrong_key = ContentKey::from_bytes([9u8; 32]);
        assert_eq!(decrypt_artifact(&wrong_key, &blob).unwrap_err(), CryptoError::AuthenticationFailed);
        assert_eq!(decrypt_artifact(&key, &blob[..47]).unwrap_err(), CryptoError::InvalidCiphertext);
    }

    #[test]
    fn version_metadata_must_match_the_wrapped_key_and_verified_version() {
        let vectors = Vectors::load();
        let mut version: VersionPublic = serde_json::from_value(serde_json::json!({
            "id": "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
            "version": vectors.root["version"],
            "manifest": vectors.root["manifest"],
            "artifact_hash": vectors.str("artifact_hash"),
            "artifact_size": vectors.bytes("artifact_blob").len(),
            "encryption": {
                "algorithm": "hmac-ctr-v1",
                "key_id": "33333333-3333-4333-8333-333333333333",
                "key_algorithm": "x25519-hmac-ctr-v1"
            },
            "signature": vectors.str("signature"),
            "signing_key": vectors.str("signing_key"),
            "review_status": "approved",
            "changelog": "first",
            "min_buddy_version": "",
            "published_at": "2026-12-25T10:00:00+00:00"
        }))
        .unwrap();
        let mut wrapped: WrappedKey = serde_json::from_value(serde_json::json!({
            "algorithm": "x25519-hmac-ctr-v1",
            "key_id": "33333333-3333-4333-8333-333333333333",
            "version": vectors.root["version"],
            "wrapped_key": vectors.str("wrapped_key_b64")
        }))
        .unwrap();
        let blob = vectors.bytes("artifact_blob");
        let device_private = vectors.array32("device_private");
        let device_public = vectors.array32("device_public");
        let plain = decrypt_version(&version, vectors.str("skill_id"), &blob, &wrapped, &device_private, &device_public).unwrap();
        assert_eq!(plain.as_bytes(), vectors.str("plaintext").as_bytes());

        wrapped.key_id = "another-key".into();
        assert_eq!(
            decrypt_version(&version, vectors.str("skill_id"), &blob, &wrapped, &device_private, &device_public).unwrap_err(),
            CryptoError::UnsupportedAlgorithm
        );
        wrapped.key_id = version.encryption.key_id.clone();

        wrapped.version = 2;
        assert_eq!(
            decrypt_version(&version, vectors.str("skill_id"), &blob, &wrapped, &device_private, &device_public).unwrap_err(),
            CryptoError::UnsupportedAlgorithm
        );
        wrapped.version = version.version;

        version.manifest["permissions"] = serde_json::json!(["everything"]);
        assert_eq!(
            decrypt_version(&version, vectors.str("skill_id"), &blob, &wrapped, &device_private, &device_public).unwrap_err(),
            CryptoError::InvalidSignature
        );
        version.manifest = vectors.root["manifest"].clone();

        version.artifact_hash = format!("00{}", &version.artifact_hash[2..]);
        assert_eq!(
            decrypt_version(&version, vectors.str("skill_id"), &blob, &wrapped, &device_private, &device_public).unwrap_err(),
            CryptoError::InvalidArtifactHash
        );
    }

    #[test]
    fn malformed_inputs_fail_without_panicking() {
        let vectors = Vectors::load();
        assert_eq!(
            unwrap_wrapped_key(
                &WrappedKey { algorithm: "other".into(), key_id: "k".into(), version: 1, wrapped_key: vectors.str("wrapped_key_b64").into() },
                &vectors.array32("device_private"),
                &vectors.array32("device_public"),
            )
            .unwrap_err(),
            CryptoError::UnsupportedAlgorithm
        );
        assert_eq!(
            unwrap_wrapped_key(
                &WrappedKey { algorithm: KEY_ALGORITHM.into(), key_id: "k".into(), version: 1, wrapped_key: "not base64!".into() },
                &vectors.array32("device_private"),
                &vectors.array32("device_public"),
            )
            .unwrap_err(),
            CryptoError::InvalidEncoding
        );
        assert_eq!(verify_version_signature("s", 1, &serde_json::json!({}), "aa", "zz", "00"), Err(CryptoError::InvalidEncoding));
        assert_eq!(verify_version_signature("s", 1, &serde_json::json!({}), "aa", "00", "00"), Err(CryptoError::InvalidSignature));
        assert_eq!(format_python_float(f64::INFINITY), Err(CryptoError::UnsupportedManifestNumber));
        assert_eq!(format_python_float(1.0).unwrap(), "1.0");
        assert_eq!(format_python_float(0.0001).unwrap(), "0.0001");
        assert_eq!(format_python_float(0.00001).unwrap(), "1e-05");
        assert_eq!(format_python_float(1e20).unwrap(), "1e+20");
    }

    #[test]
    fn generated_device_keypairs_use_real_randomness_and_derive_rfc7748_public_keys() {
        let first = DeviceKeyPair::generate().unwrap();
        let second = DeviceKeyPair::generate().unwrap();
        assert_ne!(first.private_bytes(), second.private_bytes(), "two generated keys differ");
        assert_ne!(first.public_bytes(), second.public_bytes());

        let vectors = Vectors::load();
        let from_fixture = DeviceKeyPair::from_private_bytes(vectors.array32("device_private"));
        assert_eq!(from_fixture.public_bytes(), &vectors.array32("device_public"));
        let public_b64 = from_fixture.public_key_base64();
        assert_eq!(base64::engine::general_purpose::STANDARD.decode(public_b64.as_bytes()).unwrap(), vectors.array32("device_public"));
        assert_eq!(from_fixture.private_key_base64(), base64::engine::general_purpose::STANDARD.encode(vectors.array32("device_private")));

        let restored = DeviceKeyPair::from_private_base64(&from_fixture.private_key_base64()).unwrap();
        assert_eq!(restored.private_bytes(), from_fixture.private_bytes());
        assert_eq!(restored.public_bytes(), from_fixture.public_bytes());

        // The same fixture wraps and unwraps with the pair rebuilt from the credential store.
        let wrapped = vectors.bytes("wrapped_key");
        let key = unwrap_content_key(&wrapped, restored.private_bytes(), restored.public_bytes()).unwrap();
        let blob = vectors.bytes("artifact_blob");
        let plain = decrypt_artifact(&key, &blob).unwrap();
        assert_eq!(plain.as_bytes(), vectors.str("plaintext").as_bytes());

        let debug = format!("{from_fixture:?}");
        assert!(!debug.contains(&from_fixture.private_key_base64()));
        assert!(!debug.contains(&public_b64));
        assert!(!debug.contains(vectors.str("device_private")));

        assert_eq!(DeviceKeyPair::from_private_base64("not base64!").unwrap_err(), CryptoError::InvalidEncoding);
        assert_eq!(DeviceKeyPair::from_private_base64("AAAA").unwrap_err(), CryptoError::InvalidEncoding);
    }

    #[test]
    fn debug_output_never_contains_plaintext_or_keys() {
        let vectors = Vectors::load();
        let key = ContentKey::from_bytes(vectors.array32("content_key"));
        let blob = vectors.bytes("artifact_blob");
        let plain = decrypt_artifact(&key, &blob).unwrap();
        let wrapped: WrappedKey = serde_json::from_value(serde_json::json!({
            "algorithm": KEY_ALGORITHM,
            "key_id": "k",
            "version": 1,
            "wrapped_key": vectors.str("wrapped_key_b64")
        }))
        .unwrap();
        let key_debug = format!("{key:?}");
        let plain_debug = format!("{plain:?}");
        let wrapped_debug = format!("{wrapped:?}");
        assert!(!key_debug.contains(vectors.str("content_key")));
        assert!(!key_debug.contains("00"));
        assert!(!plain_debug.contains(vectors.str("plaintext")));
        assert!(!plain_debug.contains("marketplace fixture"));
        assert!(!wrapped_debug.contains(vectors.str("wrapped_key_b64")));
        assert!(!wrapped_debug.contains("3p7bfXt9"));
        let error_debug = format!("{:?}", decrypt_artifact(&key, &blob[..1]).unwrap_err());
        assert!(!error_debug.contains(vectors.str("plaintext")));
        assert!(!error_debug.contains(vectors.str("content_key")));
    }
}
