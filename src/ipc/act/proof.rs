//! The signature primitives of the Act tier: a device's P-256 public key, the
//! canonical bytes it signs, and the check.
//!
//! Every field that goes into canonical bytes is refused when it holds a
//! control character, so no two different field lists can encode to the same
//! bytes.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ring::signature::{UnparsedPublicKey, ECDSA_P256_SHA256_ASN1};
use sha2::{Digest, Sha256};

/// An X9.63 uncompressed P-256 point: `0x04` then X and Y (65 bytes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicKey(Vec<u8>);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProofError {
    /// A field holds a control character.
    ControlCharacter,
}

impl PublicKey {
    /// Parse raw bytes: exactly 65 long and starting `0x04`.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        (bytes.len() == 65 && bytes[0] == 0x04).then(|| Self(bytes.to_vec()))
    }

    /// Parse the base64url form carried on the wire and in `devices.json`.
    pub fn parse(b64url: &str) -> Option<Self> {
        Self::from_bytes(&URL_SAFE_NO_PAD.decode(b64url).ok()?)
    }

    pub fn to_b64(&self) -> String {
        URL_SAFE_NO_PAD.encode(&self.0)
    }

    /// Is this a point on the P-256 curve? `from_bytes` checks only the shape;
    /// ring rejects an off-curve peer key when it agrees, so a throwaway
    /// agreement is the check (a roster entry is rare and small).
    pub fn is_on_curve(&self) -> bool {
        use ring::agreement::{agree_ephemeral, EphemeralPrivateKey, UnparsedPublicKey, ECDH_P256};
        let rng = ring::rand::SystemRandom::new();
        let Ok(private) = EphemeralPrivateKey::generate(&ECDH_P256, &rng) else {
            return false;
        };
        agree_ephemeral(
            private,
            &UnparsedPublicKey::new(&ECDH_P256, &self.0),
            |_| (),
        )
        .is_ok()
    }

    fn digest(&self) -> [u8; 32] {
        Sha256::digest(&self.0).into()
    }
}

/// The first 16 characters of base64url(SHA-256(key)): names a key on the wire.
pub fn key_id(key: &PublicKey) -> String {
    URL_SAFE_NO_PAD.encode(key.digest())[..16].to_string()
}

/// What a human compares: the first 64 bits of SHA-256(key) as 16 upper-case
/// hex digits in four groups (`4F2A 91C3 7B10 E5D2`). The one function behind
/// every fingerprint shown or sent: the CLI, the roster view and every frame.
///
/// Work factor: it is the only defence when the network, the primary or an
/// agent on the primary is hostile and a human compares it with the phone, so
/// an attacker must find a key of their own with the **same** fingerprint as
/// the real phone's (a second preimage on 64 bits). That takes about 2^64 key
/// generations, which cannot be precomputed or done while a raise is open. The
/// earlier 32 bits took about 2^32, within reach of a precomputed table.
pub fn fingerprint(key: &PublicKey) -> String {
    fingerprint_of_digest(&key.digest())
}

/// The human-compared form of a SHA-256 digest: its first 64 bits as 16
/// upper-case hex digits in four groups (`4F2A 91C3 7B10 E5D2`). The one
/// formatter for every fingerprint a person compares (an Act key here, the
/// daemon's TLS key in `ipc::tls`).
pub fn fingerprint_of_digest(digest: &[u8; 32]) -> String {
    let hex: String = digest[..8].iter().map(|b| format!("{b:02X}")).collect();
    hex.as_bytes()
        .chunks(4)
        .map(|g| std::str::from_utf8(g).unwrap_or_default())
        .collect::<Vec<_>>()
        .join(" ")
}

fn clean(field: &str) -> Result<&str, ProofError> {
    if field.chars().any(char::is_control) {
        Err(ProofError::ControlCharacter)
    } else {
        Ok(field)
    }
}

/// `"nostromo-act-grant/1\n{device_id}\n{grant_id}\n{challenge}\n{key_id}"`.
pub fn grant_bytes(
    device_id: &str,
    grant_id: &str,
    challenge: &str,
    key_id: &str,
) -> Result<Vec<u8>, ProofError> {
    Ok(format!(
        "nostromo-act-grant/1\n{}\n{}\n{}\n{}",
        clean(device_id)?,
        clean(grant_id)?,
        clean(challenge)?,
        clean(key_id)?
    )
    .into_bytes())
}

/// `"nostromo-rotate/1\n{device_id}\n{request_id}\n{server_pin}"`: what a device
/// holding an Act grant signs to rotate its token. `server_pin` is the
/// listener's own `sha256/…` pin, so a proof made for one server is no proof
/// for another.
pub fn rotate_bytes(
    device_id: &str,
    request_id: &str,
    server_pin: &str,
) -> Result<Vec<u8>, ProofError> {
    Ok(format!(
        "nostromo-rotate/1\n{}\n{}\n{}",
        clean(device_id)?,
        clean(request_id)?,
        clean(server_pin)?
    )
    .into_bytes())
}

/// `"nostromo-act/1\n{kind}\n{device_id}\n{host}\n{tag}\n{action_id}\n{created_at_ms}\n{body_sha256_b64url}"`.
pub fn action_bytes(
    kind: &str,
    device_id: &str,
    host: &str,
    tag: &str,
    action_id: &str,
    created_at_ms: u64,
    body_sha256: &str,
) -> Result<Vec<u8>, ProofError> {
    Ok(format!(
        "nostromo-act/1\n{}\n{}\n{}\n{}\n{}\n{}\n{}",
        clean(kind)?,
        clean(device_id)?,
        clean(host)?,
        clean(tag)?,
        clean(action_id)?,
        created_at_ms,
        clean(body_sha256)?
    )
    .into_bytes())
}

/// Does `sig_der_b64` (ECDSA P-256/SHA-256, DER, base64url) sign `msg` under `key`?
pub fn verify(key: &PublicKey, msg: &[u8], sig_der_b64: &str) -> bool {
    let Ok(sig) = URL_SAFE_NO_PAD.decode(sig_der_b64) else {
        return false;
    };
    UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, &key.0)
        .verify(msg, &sig)
        .is_ok()
}

/// A lowercase UUID v4 (`xxxxxxxx-xxxx-4xxx-[89ab]xxx-xxxxxxxxxxxx`), nothing else.
pub fn is_action_id(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 36 {
        return false;
    }
    b.iter().enumerate().all(|(i, &c)| match i {
        8 | 13 | 18 | 23 => c == b'-',
        14 => c == b'4',
        19 => matches!(c, b'8' | b'9' | b'a' | b'b'),
        _ => c.is_ascii_digit() || (b'a'..=b'f').contains(&c),
    })
}

#[cfg(test)]
pub(crate) mod testing {
    //! A software P-256 key standing in for the phone's Secure Enclave.
    use super::*;
    use ring::rand::SystemRandom;
    use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};

    pub struct TestKey {
        pair: EcdsaKeyPair,
        rng: SystemRandom,
    }

    impl TestKey {
        pub fn new() -> Self {
            let rng = SystemRandom::new();
            let pkcs8 =
                EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
            let pair =
                EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng)
                    .unwrap();
            Self { pair, rng }
        }

        pub fn public(&self) -> PublicKey {
            PublicKey::from_bytes(self.pair.public_key().as_ref()).unwrap()
        }

        pub fn sign(&self, msg: &[u8]) -> String {
            URL_SAFE_NO_PAD.encode(self.pair.sign(&self.rng, msg).unwrap().as_ref())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::TestKey;
    use super::*;

    const ACTION: &str = "6f1b0f6e-6f0c-4a39-8d55-0c4b1f0a9a11";

    fn action(
        kind: &str,
        dev: &str,
        host: &str,
        tag: &str,
        id: &str,
        ms: u64,
        body: &str,
    ) -> Vec<u8> {
        action_bytes(kind, dev, host, tag, id, ms, body).unwrap()
    }

    #[test]
    fn a_valid_grant_signature_verifies_and_a_flipped_field_fails() {
        let key = TestKey::new();
        let kid = key_id(&key.public());
        let msg = grant_bytes("dev_a", "grant1", "chal", &kid).unwrap();
        let sig = key.sign(&msg);
        assert!(verify(&key.public(), &msg, &sig));
        for flipped in [
            grant_bytes("dev_b", "grant1", "chal", &kid),
            grant_bytes("dev_a", "grant2", "chal", &kid),
            grant_bytes("dev_a", "grant1", "chaL", &kid),
            grant_bytes("dev_a", "grant1", "chal", "0000000000000000"),
        ] {
            assert!(!verify(&key.public(), &flipped.unwrap(), &sig));
        }
    }

    #[test]
    fn a_valid_action_signature_verifies_and_a_flipped_field_fails() {
        let key = TestKey::new();
        let msg = action(
            "send",
            "dev_a",
            "kobe",
            "cody-1",
            ACTION,
            1_700_000_000_000,
            "Ym9keQ",
        );
        let sig = key.sign(&msg);
        assert!(verify(&key.public(), &msg, &sig));
        let other = "6f1b0f6e-6f0c-4a39-8d55-0c4b1f0a9a12";
        for flipped in [
            action(
                "stop",
                "dev_a",
                "kobe",
                "cody-1",
                ACTION,
                1_700_000_000_000,
                "Ym9keQ",
            ),
            action(
                "send",
                "dev_b",
                "kobe",
                "cody-1",
                ACTION,
                1_700_000_000_000,
                "Ym9keQ",
            ),
            action(
                "send",
                "dev_a",
                "sendai",
                "cody-1",
                ACTION,
                1_700_000_000_000,
                "Ym9keQ",
            ),
            action(
                "send",
                "dev_a",
                "kobe",
                "cody-2",
                ACTION,
                1_700_000_000_000,
                "Ym9keQ",
            ),
            action(
                "send",
                "dev_a",
                "kobe",
                "cody-1",
                other,
                1_700_000_000_000,
                "Ym9keQ",
            ),
            action(
                "send",
                "dev_a",
                "kobe",
                "cody-1",
                ACTION,
                1_700_000_000_001,
                "Ym9keQ",
            ),
            action(
                "send",
                "dev_a",
                "kobe",
                "cody-1",
                ACTION,
                1_700_000_000_000,
                "Ym9keR",
            ),
        ] {
            assert!(!verify(&key.public(), &flipped, &sig));
        }
    }

    #[test]
    fn a_signature_by_another_key_or_garbage_fails() {
        let (a, b) = (TestKey::new(), TestKey::new());
        let msg = b"hello";
        assert!(!verify(&a.public(), msg, &b.sign(msg)));
        assert!(!verify(&a.public(), msg, "not base64 !!"));
        assert!(!verify(&a.public(), msg, ""));
    }

    #[test]
    fn only_a_65_byte_uncompressed_point_is_a_key() {
        let key = TestKey::new().public();
        let raw = URL_SAFE_NO_PAD.decode(key.to_b64()).unwrap();
        assert_eq!(raw.len(), 65);
        assert!(PublicKey::from_bytes(&raw[..64]).is_none());
        assert!(PublicKey::from_bytes(&raw[1..]).is_none());
        let mut long = raw.clone();
        long.push(0);
        assert!(PublicKey::from_bytes(&long).is_none());
        let mut compressed_tag = raw;
        compressed_tag[0] = 0x02;
        assert!(PublicKey::from_bytes(&compressed_tag).is_none());
        assert!(PublicKey::parse("???").is_none());
        assert_eq!(PublicKey::parse(&key.to_b64()), Some(key));
    }

    #[test]
    fn key_id_and_fingerprint_come_from_the_key_hash() {
        let key = TestKey::new().public();
        let digest = Sha256::digest(URL_SAFE_NO_PAD.decode(key.to_b64()).unwrap());
        assert_eq!(key_id(&key), URL_SAFE_NO_PAD.encode(digest)[..16]);
        let fp = fingerprint(&key);
        assert_eq!(fp.len(), 19, "16 hex digits in four groups: {fp}");
        assert!([4, 9, 14].iter().all(|&i| fp.as_bytes()[i] == b' '));
        assert_eq!(fp.replace(' ', ""), hex_upper(&digest[..8]));
        assert_ne!(fp, fingerprint(&TestKey::new().public()));
    }

    fn hex_upper(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02X}")).collect()
    }

    /// 0x04 then 1..=64: the right shape, but not a point on the curve.
    const OFF_CURVE_B64: &str =
        "BAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8gISIjJCUmJygpKissLS4vMDEyMzQ1Njc4OTo7PD0-P0A";

    #[test]
    fn the_fingerprint_of_a_known_key_is_64_bits_of_its_hash_in_four_groups() {
        // The expected strings were computed outside this code (SHA-256 of the
        // 65 bytes), so a shorter or differently grouped fingerprint fails here.
        let key = PublicKey::parse(OFF_CURVE_B64).expect("the right shape");
        assert_eq!(fingerprint(&key), "0ED3 A6AB 957F F6F5");
        assert_eq!(key_id(&key), "DtOmq5V_9vWaljCk");
    }

    #[test]
    fn every_fingerprint_is_sixteen_upper_case_hex_digits_in_four_groups() {
        for _ in 0..20 {
            let fp = fingerprint(&TestKey::new().public());
            let groups: Vec<&str> = fp.split(' ').collect();
            assert_eq!(groups.len(), 4, "{fp}");
            assert!(
                groups.iter().all(|g| g.len() == 4
                    && g.chars()
                        .all(|c| c.is_ascii_digit() || ('A'..='F').contains(&c))),
                "{fp}"
            );
        }
    }

    #[test]
    fn only_a_point_on_the_curve_passes_the_on_curve_check() {
        assert!(TestKey::new().public().is_on_curve());
        let off = PublicKey::parse(OFF_CURVE_B64).expect("the shape is all `parse` checks");
        assert!(!off.is_on_curve());
    }

    #[test]
    fn a_control_character_in_any_field_is_refused() {
        assert_eq!(
            grant_bytes("dev\na", "g", "c", "k"),
            Err(ProofError::ControlCharacter)
        );
        assert_eq!(
            action_bytes("send", "d", "kobe", "t\nag", ACTION, 1, "b"),
            Err(ProofError::ControlCharacter)
        );
        assert!(action_bytes("send", "d\u{7}", "h", "t", ACTION, 1, "b").is_err());
        assert!(action_bytes("send", "d", "h\r", "t", ACTION, 1, "b").is_err());
    }

    #[test]
    fn an_action_id_is_a_lowercase_v4_uuid_only() {
        assert!(is_action_id(ACTION));
        assert!(!is_action_id(&ACTION.to_uppercase()));
        assert!(
            !is_action_id("6f1b0f6e-6f0c-1a39-8d55-0c4b1f0a9a11"),
            "version 1"
        );
        assert!(
            !is_action_id("6f1b0f6e-6f0c-4a39-cd55-0c4b1f0a9a11"),
            "variant"
        );
        assert!(!is_action_id("6f1b0f6e6f0c4a398d550c4b1f0a9a11"));
        assert!(!is_action_id(""));
        assert!(!is_action_id("6f1b0f6e-6f0c-4a39-8d55-0c4b1f0a9a1g"));
    }
}
