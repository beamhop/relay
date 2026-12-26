//! The parts of WebAuthn a relying party needs: reading a new credential's public key and checking sign-ins with it.
use crate::util::sha256;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use ring::signature::{self, RsaPublicKeyComponents, UnparsedPublicKey};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Serialize, Deserialize, Debug, PartialEq)]
#[serde(tag = "alg")]
pub enum PublicKey {
    /// uncompressed P-256 point
    Es256 { point: Vec<u8> },
    Ed25519 { x: Vec<u8> },
    Rs256 { n: Vec<u8>, e: Vec<u8> },
}

/// The subset of CBOR authenticators produce.
#[derive(Debug, Clone, PartialEq)]
enum Cbor {
    Int(i64),
    Bytes(Vec<u8>),
    Text(String),
    List(Vec<Cbor>),
    Map(Vec<(Cbor, Cbor)>),
    Other,
}
fn cbor<'a>(b: &'a [u8], depth: u8) -> Option<(Cbor, &'a [u8])> {
    if depth > 8 {
        return None;
    }
    let (&h, mut b) = b.split_first()?;
    let n = match h & 31 {
        n @ 0..=23 => n as u64,
        n @ 24..=27 => {
            let (v, rest) = b.split_at_checked(1 << (n - 24))?;
            b = rest;
            v.iter().fold(0, |a, x| a << 8 | *x as u64)
        }
        _ => return None,
    };
    Some(match h >> 5 {
        0 => (Cbor::Int(n.try_into().ok()?), b),
        1 => (Cbor::Int(-1 - i64::try_from(n).ok()?), b),
        t @ (2 | 3) => {
            let (v, rest) = b.split_at_checked(n.try_into().ok()?)?;
            (if t == 2 { Cbor::Bytes(v.into()) } else { Cbor::Text(String::from_utf8(v.into()).ok()?) }, rest)
        }
        4 => {
            let mut v = vec![];
            for _ in 0..n {
                let (x, rest) = cbor(b, depth + 1)?;
                v.push(x);
                b = rest;
            }
            (Cbor::List(v), b)
        }
        5 => {
            let mut v = vec![];
            for _ in 0..n {
                let (k, rest) = cbor(b, depth + 1)?;
                let (x, rest) = cbor(rest, depth + 1)?;
                v.push((k, x));
                b = rest;
            }
            (Cbor::Map(v), b)
        }
        7 => (Cbor::Other, b),
        _ => return None,
    })
}
impl Cbor {
    fn get(&self, k: Cbor) -> Option<&Cbor> {
        if let Cbor::Map(m) = self { m.iter().find(|e| e.0 == k).map(|e| &e.1) } else { None }
    }
    fn bytes(&self, k: i64) -> Option<Vec<u8>> {
        if let Some(Cbor::Bytes(b)) = self.get(Cbor::Int(k)) { Some(b.clone()) } else { None }
    }
    fn int(&self, k: i64) -> Option<i64> {
        if let Some(Cbor::Int(n)) = self.get(Cbor::Int(k)) { Some(*n) } else { None }
    }
}

fn field(r: &Value, name: &str) -> Result<Vec<u8>, String> {
    r["response"][name].as_str().filter(|s| s.len() < 100_000).and_then(|s| B64.decode(s.trim_end_matches('=')).ok()).ok_or_else(|| format!("missing {name}"))
}
/// Checks what the browser says it signed; returns the challenge as sent.
fn client_data(raw: &[u8], kind: &str, origin: &str) -> Result<String, String> {
    let v: Value = serde_json::from_slice(raw).map_err(|_| "malformed client data")?;
    if v["type"] != kind {
        return Err("wrong kind of passkey response".into());
    }
    if v["origin"] != origin {
        return Err(format!("the passkey was used on {}, but this relay's address is {origin}", v["origin"]));
    }
    v["challenge"].as_str().map(String::from).ok_or_else(|| "missing challenge".into())
}
/// (flags, counter, rest)
fn auth_data<'a>(d: &'a [u8], rp: &str) -> Result<(u8, u32, &'a [u8]), String> {
    if d.len() < 37 || d[..32] != sha256(rp.as_bytes()) {
        return Err("the passkey belongs to another site".into());
    }
    if d[32] & 1 == 0 {
        return Err("the passkey wasn't confirmed by a person".into());
    }
    Ok((d[32], u32::from_be_bytes(d[33..37].try_into().unwrap()), &d[37..]))
}

/// Returns the credential id, its public key and its counter.
pub fn verify_registration(r: &Value, challenge: &str, origin: &str, rp: &str) -> Result<(String, PublicKey, u32), String> {
    let cd = field(r, "clientDataJSON")?;
    if client_data(&cd, "webauthn.create", origin)? != challenge {
        return Err("wrong challenge".into());
    }
    let att = field(r, "attestationObject")?;
    let (att, _) = cbor(&att, 0).ok_or("malformed attestation")?;
    let Some(Cbor::Bytes(ad)) = att.get(Cbor::Text("authData".into())) else { return Err("malformed attestation".into()) };
    let (flags, counter, rest) = auth_data(ad, rp)?;
    if flags & 0x40 == 0 || rest.len() < 18 {
        return Err("no credential in the response".into());
    }
    let n = u16::from_be_bytes([rest[16], rest[17]]) as usize;
    let (id, key) = rest[18..].split_at_checked(n).ok_or("malformed credential")?;
    let (key, _) = cbor(key, 0).ok_or("malformed public key")?;
    let pk = match (key.int(1), key.int(3)) {
        (Some(2), Some(-7)) => {
            let (x, y) = (key.bytes(-2).unwrap_or_default(), key.bytes(-3).unwrap_or_default());
            if key.int(-1) != Some(1) || x.len() != 32 || y.len() != 32 {
                return Err("malformed public key".into());
            }
            PublicKey::Es256 { point: [&[4][..], &x, &y].concat() }
        }
        (Some(1), Some(-8)) => PublicKey::Ed25519 { x: key.bytes(-2).filter(|x| x.len() == 32).ok_or("malformed public key")? },
        (Some(3), Some(-257)) => PublicKey::Rs256 { n: key.bytes(-1).ok_or("malformed public key")?, e: key.bytes(-2).ok_or("malformed public key")? },
        _ => return Err("this kind of passkey isn't supported".into()),
    };
    Ok((B64.encode(id), pk, counter))
}

/// Returns the challenge the caller must recognise, and the counter.
pub fn verify_login(r: &Value, key: &PublicKey, origin: &str, rp: &str) -> Result<(String, u32), String> {
    let cd = field(r, "clientDataJSON")?;
    let c = client_data(&cd, "webauthn.get", origin)?;
    let c = B64.decode(c).ok().and_then(|b| String::from_utf8(b).ok()).ok_or("wrong challenge")?;
    let ad = field(r, "authenticatorData")?;
    let (_, counter, _) = auth_data(&ad, rp)?;
    let signed = [&ad[..], &sha256(&cd)].concat();
    let sig = field(r, "signature")?;
    let ok = match key {
        PublicKey::Es256 { point } => UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_ASN1, point).verify(&signed, &sig),
        PublicKey::Ed25519 { x } => UnparsedPublicKey::new(&signature::ED25519, x).verify(&signed, &sig),
        PublicKey::Rs256 { n, e } => {
            let strip = |b: &[u8]| b.iter().skip_while(|x| **x == 0).copied().collect::<Vec<u8>>();
            RsaPublicKeyComponents { n: strip(n), e: strip(e) }.verify(&signature::RSA_PKCS1_2048_8192_SHA256, &signed, &sig)
        }
    };
    ok.map_err(|_| "bad passkey signature")?;
    Ok((c, counter))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::rand::SystemRandom;
    use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};
    use serde_json::json;
    #[test]
    fn register_then_sign_in() {
        let rng = SystemRandom::new();
        let doc = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
        let kp = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, doc.as_ref(), &rng).unwrap();
        let p = kp.public_key().as_ref();
        let cose = [&[0xa5, 1, 2, 3, 0x26, 0x20, 1, 0x21, 0x58, 32][..], &p[1..33], &[0x22, 0x58, 32], &p[33..]].concat();
        let ad = [&sha256(b"r.example")[..], &[0x41], &[0, 0, 0, 0], &[0; 16], &[0, 3], b"abc", &cose].concat();
        let att = [&[0xa3, 0x63][..], b"fmt", &[0x64], b"none", &[0x67], b"attStmt", &[0xa0, 0x68], b"authData", &[0x58, ad.len() as u8], &ad].concat();
        let cd = |t: &str, c: &str| json!({ "type": t, "challenge": c, "origin": "https://r.example" }).to_string();
        let reg = json!({ "response": { "clientDataJSON": B64.encode(cd("webauthn.create", "xyz")), "attestationObject": B64.encode(&att) } });
        let (id, key, _) = verify_registration(&reg, "xyz", "https://r.example", "r.example").unwrap();
        assert_eq!(id, B64.encode(b"abc"));
        assert!(verify_registration(&reg, "other", "https://r.example", "r.example").is_err());
        assert!(verify_registration(&reg, "xyz", "https://evil.example", "r.example").is_err());
        assert!(verify_registration(&reg, "xyz", "https://r.example", "evil").is_err());
        let ad = [&sha256(b"r.example")[..], &[1], &[0, 0, 0, 7]].concat();
        let c = cd("webauthn.get", &B64.encode("chal"));
        let sig = kp.sign(&rng, &[&ad[..], &sha256(c.as_bytes())].concat()).unwrap();
        let mut login = json!({ "response": { "clientDataJSON": B64.encode(&c), "authenticatorData": B64.encode(&ad), "signature": B64.encode(sig.as_ref()) } });
        assert_eq!(verify_login(&login, &key, "https://r.example", "r.example"), Ok(("chal".into(), 7)));
        login["response"]["signature"] = B64.encode([0u8; 70]).into();
        assert!(verify_login(&login, &key, "https://r.example", "r.example").is_err());
    }
}
