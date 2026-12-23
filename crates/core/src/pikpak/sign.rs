//! The device id and the captcha signature PikPak's web client sends.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::process;
use std::time::{SystemTime, UNIX_EPOCH};

use md5::{Digest, Md5};

pub(super) const CLIENT_ID: &str = "YUMx5nI8ZU8Ap8pm";
/// The storage key under which PikPak's web pages keep their login, a JSON object with a
/// `refresh_token`.
pub const WEB_LOGIN_KEY: &str = "credentials_YUMx5nI8ZU8Ap8pm";
pub(super) const CLIENT_VERSION: &str = "2.0.0";
pub(super) const PACKAGE_NAME: &str = "mypikpak.com";

/// The web client's salts, applied in order.
const SALTS: [&str; 15] = [
    "C9qPpZLN8ucRTaTiUMWYS9cQvWOE",
    "+r6CQVxjzJV6LCV",
    "F",
    "pFJRC",
    "9WXYIDGrwTCz2OiVlgZa90qpECPD6olt",
    "/750aCr4lm/Sly/c",
    "RB+DT/gZCrbV",
    "",
    "CyLsf7hdkIRxRm215hl",
    "7xHvLi2tOYP0Y92b",
    "ZGTXXxu8E/MIWaEDB+Sm/",
    "1UI3",
    "E7fP5Pfijd+7K+t6Tg/NhuLq0eEUVChpJSkrKxpO",
    "ihtqpG6FMt65+Xk+tWUH2",
    "NhXXU9rg4XXdzo7u5o",
];

/// A new device id: 32 lowercase hex digits. The caller stores it, so PikPak sees one device.
///
/// It only has to differ between installs, so the randomly seeded std hasher is enough.
pub fn new_device_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let half = |index: u8| {
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u128(nanos);
        hasher.write_u32(process::id());
        hasher.write_u8(index);
        hasher.finish()
    };
    format!("{:016x}{:016x}", half(0), half(1))
}

/// `timestamp_ms` is the same string the request's `timestamp` field carries.
pub(super) fn captcha_sign(device_id: &str, timestamp_ms: &str) -> String {
    let mut value = format!("{CLIENT_ID}{CLIENT_VERSION}{PACKAGE_NAME}{device_id}{timestamp_ms}");
    for salt in SALTS {
        value = hex::encode(Md5::digest(format!("{value}{salt}").as_bytes()));
    }
    format!("1.{value}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_signature_matches_an_independent_implementation() {
        // Computed with Python's hashlib from the same salts and inputs.
        assert_eq!(
            captcha_sign("0123456789abcdef0123456789abcdef", "1700000000000"),
            "1.81abef7a2a707b5e3bcb06b976d800c3"
        );
    }

    #[test]
    fn device_ids_are_32_lowercase_hex_digits_and_differ() {
        let id = new_device_id();
        assert_eq!(id.len(), 32);
        assert!(id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
        assert_ne!(id, new_device_id());
    }
}
