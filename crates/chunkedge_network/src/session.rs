//! Login key agreement and session authentication.

use anyhow::{Context, ensure};
use chunkedge_protocol::PROTOCOL_VERSION;
use chunkedge_protocol::packets::login::{KeyC2s, KeyS2c};
use ring::agreement::{self, EphemeralPrivateKey, UnparsedPublicKey, X25519};
use ring::rand::{SecureRandom, SystemRandom};
use ring::{hkdf, hmac};

use crate::packet_io::PacketIo;

// X.509 SubjectPublicKeyInfo header for an X25519 public key.
const HEADER: &[u8] = &[0x30, 0x2a, 0x30, 5, 6, 3, 0x2b, 0x65, 0x6e, 3, 0x21, 0];

pub(super) struct Session {
    pub auth_digest: String,
    pub outbound: [u8; 16],
    pub inbound: [u8; 16],
    pub outbound_iv: [u8; 16],
    pub inbound_iv: [u8; 16],
}

/// Negotiate a fresh key pair and verify the client's login transcript.
pub(super) async fn negotiate(io: &mut PacketIo, username: &str) -> anyhow::Result<Session> {
    let rng = SystemRandom::new();
    let mut nonce = [0; 8];
    rng.fill(&mut nonce)?;
    let private = EphemeralPrivateKey::generate(&X25519, &rng)?;
    let public = [HEADER, private.compute_public_key()?.as_ref()].concat();
    io.send_packet(&KeyS2c {
        salt: i64::from_be_bytes(nonce),
        server_id: "server".into(),
        public_key: public.as_slice().into(),
        should_authenticate: true,
    })
    .await?;
    let KeyC2s {
        public_key,
        signature,
    } = io.recv_packet().await?;
    let client = public_key.0;
    let raw = client
        .strip_prefix(HEADER)
        .context("expected X25519 public key")?;
    let peer = UnparsedPublicKey::new(&X25519, raw);
    agreement::agree_ephemeral(private, &peer, |secret| {
        derive_session(secret, nonce, username, &public, client, &signature)
    })?
}

struct KeyLength(usize);
impl hkdf::KeyType for KeyLength {
    fn len(&self) -> usize {
        self.0
    }
}

fn expand<const N: usize>(prk: &hkdf::Prk, label: &str) -> anyhow::Result<[u8; N]> {
    let mut bytes = [0; N];
    prk.expand(&[label.as_bytes()], KeyLength(N))?
        .fill(&mut bytes)?;
    Ok(bytes)
}

/// Bind both public keys and peer names to the authenticated session.
fn derive_session(
    secret: &[u8],
    nonce: [u8; 8],
    username: &str,
    public: &[u8],
    client: &[u8],
    signature: &[u8; 32],
) -> anyhow::Result<Session> {
    // Vanilla uses the nonce followed by three fixed constants as the HKDF salt
    let salt = [
        nonce,
        3195254534265565831_u64.to_be_bytes(),
        8302438179253405948_u64.to_be_bytes(),
        6794457759077931664_u64.to_be_bytes(),
    ]
    .concat();
    let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, &salt).extract(secret);
    let peers = format!("a=server;b={username}");
    let connection = format!("{peers};protocol={PROTOCOL_VERSION}");
    let verify = hmac::Key::new(
        hmac::HMAC_SHA256,
        &expand::<32>(&prk, &format!("verify;{peers}"))?,
    );
    let transcript = [
        PROTOCOL_VERSION.to_be_bytes().as_slice(),
        b"+",
        &nonce,
        b"+\x01+server+",
        public,
        b"+",
        username.as_bytes(),
        b"+",
        client,
    ]
    .concat();
    ensure!(
        hmac::verify(&verify, &transcript, signature).is_ok(),
        "invalid session signature"
    );
    let auth = hmac::Key::new(
        hmac::HMAC_SHA256,
        &expand::<32>(&prk, &format!("authenticate;{peers}"))?,
    );
    let digest = hmac::sign(&auth, &[public, b"+", client].concat());
    let [outbound_iv, inbound_iv] = stream_ivs(signature);
    Ok(Session {
        auth_digest: data_encoding::BASE32HEX_NOPAD.encode(&digest.as_ref()[..25]),
        outbound: expand(&prk, &format!("a_to_b;{connection}"))?,
        inbound: expand(&prk, &format!("b_to_a;{connection}"))?,
        outbound_iv,
        inbound_iv,
    })
}

/// Reproduce Arrays.hashCode(byte[]) followed by two Java Random.nextBytes calls.
fn stream_ivs(signature: &[u8; 32]) -> [[u8; 16]; 2] {
    const MULTIPLIER: u64 = 0x5deece66d;
    let hash = signature.iter().fold(1_i32, |h, &b| {
        h.wrapping_mul(31).wrapping_add(i32::from(b as i8))
    });
    let mut seed = hash as u64 ^ MULTIPLIER;
    let mut ivs = [[0; 16]; 2];
    for iv in &mut ivs {
        for word in iv.chunks_exact_mut(4) {
            seed = seed.wrapping_mul(MULTIPLIER).wrapping_add(11) & ((1 << 48) - 1);
            word.copy_from_slice(&((seed >> 16) as u32).to_le_bytes());
        }
    }
    ivs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vanilla_session_keys() {
        // Captured from SessionKeyExchange and StreamCryptoUtils with a disposable key pair.
        fn bytes<const N: usize>(hex: &str) -> [u8; N] {
            data_encoding::HEXLOWER
                .decode(hex.as_bytes())
                .unwrap()
                .try_into()
                .unwrap()
        }
        let secret =
            bytes::<32>("f83f39eff9ad771c8ab39c85081ae56f6debd335cf68208d0fd3ce2d8c80d06d");
        let server = bytes::<44>(
            "302a300506032b656e0321000909d8df7efb20219487998cd05201c71f9b60fcc512a5324bc916bd9f00c343",
        );
        let client = bytes::<44>(
            "302a300506032b656e0321009d8e1f69d429c9cea252ac883aa38f8f1de693bdb502f2c03fe0899c1a843776",
        );
        let signature =
            bytes::<32>("9fce28c426ec517968bc6da06c78810bf7fe45ba7a66923527418a1bd71a996e");
        let outbound = bytes::<16>("24b8bae1f705d6c7860673ee543968e5");
        let inbound = bytes::<16>("f65a2235eef8900602e7c035e54c589f");
        let outbound_iv = bytes::<16>("f677a6728fa7b65de0a27ba6e190ca7b");
        let inbound_iv = bytes::<16>("e9f14fd3d97a81629d6bea9049e20585");
        let derive = |sig| {
            derive_session(
                &secret,
                42_i64.to_be_bytes(),
                "Tester",
                &server,
                &client,
                sig,
            )
        };
        let session = derive(&signature).unwrap();
        assert_eq!(session.outbound, outbound);
        assert_eq!(session.inbound, inbound);
        assert_eq!(session.outbound_iv, outbound_iv);
        assert_eq!(session.inbound_iv, inbound_iv);
        assert_eq!(
            session.auth_digest,
            "HSDBAU0E8D5B48VFRRJU2372GG16OU49V72S5T3M"
        );
        assert!(derive(&[0; 32]).is_err());
    }
}
