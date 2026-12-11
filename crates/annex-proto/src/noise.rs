//! Noise XX handshake with a pairing commitment, and the encrypted transport (PLAN 4.1, 4.2).
//!
//! `Noise_XX_25519_ChaChaPoly_BLAKE2s`, prologue `"annex" ‖ version`. The viewer (Surface) is
//! the initiator, annexd the responder.
//!
//! ```text
//! msg 1  viewer -> PC   e                payload: BLAKE2s("annex commit" ‖ s_viewer ‖ N)  (32 B)
//! msg 2  PC -> viewer   e, ee, s, es     payload: empty
//! msg 3  viewer -> PC   s, se            payload: N (16 B)
//! ```
//!
//! The 4-digit pairing code is `BLAKE2s("annex code" ‖ h)` as a little-endian u64, mod 10000,
//! where `h` is the final handshake hash. Without the commitment, a man in the middle (the
//! initiator towards the PC) could try many static keys in message 3, after seeing the PC's
//! keys, until both sides show the same code. With it, its static key and N are fixed in
//! message 1, before the PC's ephemeral and static key exist; towards the viewer it fixes
//! its keys in message 2, before learning the viewer's N. Payload lengths are fixed so no
//! other bytes can be varied.
//!
//! After the handshake both channels use snow's stateless transport with explicit nonces:
//! TCP control messages count from 0 in each direction, UDP datagrams use `2^63 + counter`
//! (PC -> viewer only). The datagram's clear 16 B header is authenticated as associated data.

use snow::params::{DHChoice, HashChoice};
use snow::resolvers::{CryptoResolver, DefaultResolver};
use snow::{Builder, HandshakeState, StatelessTransportState};

use crate::control::Message;
use crate::video::{self, OUTER_LEN, Packet, TAG_LEN};
use crate::{Error, PROTOCOL_VERSION};

pub const PARAMS: &str = "Noise_XX_25519_ChaChaPoly_BLAKE2s";
pub const KEY_LEN: usize = 32;
/// Random value the initiator commits to in message 1 and reveals in message 3.
pub const COMMIT_NONCE_LEN: usize = 16;
const COMMIT_LEN: usize = 32;
/// UDP nonces start here, TCP nonces at 0: one key per direction serves both channels.
pub const UDP_NONCE_BASE: u64 = 1 << 63;
/// Largest handshake message (message 2: 32 + 48 + 16 = 96 B).
pub const MAX_HANDSHAKE_MSG: usize = 128;
/// The pairing code is shown as 4 digits.
pub const CODE_MODULUS: u64 = 10_000;

const COMMIT_LABEL: &[u8] = b"annex commit";
const CODE_LABEL: &[u8] = b"annex code";

const PROLOGUE: [u8; 6] = [b'a', b'n', b'n', b'e', b'x', PROTOCOL_VERSION];

fn blake2s(parts: &[&[u8]]) -> [u8; 32] {
    let mut h = DefaultResolver
        .resolve_hash(&HashChoice::Blake2s)
        .expect("blake2s resolver");
    for p in parts {
        h.input(p);
    }
    let mut out = [0; 32];
    h.result(&mut out);
    out
}

fn commitment(public: &[u8], nonce: &[u8; COMMIT_NONCE_LEN]) -> [u8; COMMIT_LEN] {
    blake2s(&[COMMIT_LABEL, public, nonce])
}

fn code_from_hash(h: &[u8]) -> u16 {
    let d = blake2s(&[CODE_LABEL, h]);
    let mut n = [0; 8];
    n.copy_from_slice(&d[..8]);
    (u64::from_le_bytes(n) % CODE_MODULUS) as u16
}

fn crypto(_: snow::Error) -> Error {
    Error::Crypto
}

/// A static x25519 key pair. The private half is a secret: this type never prints it.
#[derive(Clone)]
pub struct Keypair {
    private: [u8; KEY_LEN],
    public: [u8; KEY_LEN],
}

impl std::fmt::Debug for Keypair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Keypair { .. }")
    }
}

impl Keypair {
    /// A new random key pair (getrandom).
    pub fn generate() -> Result<Self, Error> {
        let kp = Builder::new(PARAMS.parse().expect("noise params"))
            .generate_keypair()
            .map_err(crypto)?;
        let mut private = [0; KEY_LEN];
        let mut public = [0; KEY_LEN];
        private.copy_from_slice(&kp.private);
        public.copy_from_slice(&kp.public);
        Ok(Self { private, public })
    }

    /// The key pair for a stored private key.
    pub fn from_private(private: [u8; KEY_LEN]) -> Self {
        let mut dh = DefaultResolver
            .resolve_dh(&DHChoice::Curve25519)
            .expect("x25519 resolver");
        dh.set(&private);
        let mut public = [0; KEY_LEN];
        public.copy_from_slice(dh.pubkey());
        Self { private, public }
    }

    pub fn public(&self) -> &[u8; KEY_LEN] {
        &self.public
    }

    /// The private key, to store it. Never log it.
    pub fn private(&self) -> &[u8; KEY_LEN] {
        &self.private
    }

    fn builder(&self) -> Builder<'_> {
        Builder::new(PARAMS.parse().expect("noise params"))
            .local_private_key(&self.private)
            .expect("key length")
            .prologue(&PROLOGUE)
            .expect("prologue")
    }
}

/// The viewer's side of the handshake, between messages 1 and 2.
pub struct Initiator {
    hs: HandshakeState,
    nonce: [u8; COMMIT_NONCE_LEN],
}

impl Initiator {
    /// Start the handshake; returns the state and message 1. `nonce` must be random.
    pub fn start(local: &Keypair, nonce: [u8; COMMIT_NONCE_LEN]) -> Result<(Self, Vec<u8>), Error> {
        let mut hs = local.builder().build_initiator().map_err(crypto)?;
        let commit = commitment(local.public(), &nonce);
        let mut msg = vec![0; MAX_HANDSHAKE_MSG];
        let n = hs.write_message(&commit, &mut msg).map_err(crypto)?;
        msg.truncate(n);
        Ok((Self { hs, nonce }, msg))
    }

    /// Read message 2, write message 3. The link is ready once message 3 is sent.
    pub fn finish(mut self, msg2: &[u8]) -> Result<(Link, Vec<u8>), Error> {
        let mut payload = [0; MAX_HANDSHAKE_MSG];
        let n = self.hs.read_message(msg2, &mut payload).map_err(crypto)?;
        if n != 0 {
            return Err(Error::Invalid("handshake message 2 payload"));
        }
        let mut msg = vec![0; MAX_HANDSHAKE_MSG];
        let n = self
            .hs
            .write_message(&self.nonce, &mut msg)
            .map_err(crypto)?;
        msg.truncate(n);
        Ok((Link::new(self.hs)?, msg))
    }
}

impl std::fmt::Debug for Initiator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Initiator").finish_non_exhaustive()
    }
}

impl std::fmt::Debug for Responder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Responder").finish_non_exhaustive()
    }
}

/// The PC's side of the handshake, between messages 2 and 3.
pub struct Responder {
    hs: HandshakeState,
    commit: [u8; COMMIT_LEN],
}

impl Responder {
    /// Read message 1; returns the state and message 2.
    pub fn start(local: &Keypair, msg1: &[u8]) -> Result<(Self, Vec<u8>), Error> {
        let mut hs = local.builder().build_responder().map_err(crypto)?;
        let mut payload = [0; MAX_HANDSHAKE_MSG];
        let n = hs.read_message(msg1, &mut payload).map_err(crypto)?;
        if n != COMMIT_LEN {
            return Err(Error::Invalid("handshake message 1 payload"));
        }
        let mut commit = [0; COMMIT_LEN];
        commit.copy_from_slice(&payload[..COMMIT_LEN]);
        let mut msg = vec![0; MAX_HANDSHAKE_MSG];
        let n = hs.write_message(&[], &mut msg).map_err(crypto)?;
        msg.truncate(n);
        Ok((Self { hs, commit }, msg))
    }

    /// Read message 3 and check the initiator's commitment.
    pub fn finish(mut self, msg3: &[u8]) -> Result<Link, Error> {
        let mut payload = [0; MAX_HANDSHAKE_MSG];
        let n = self.hs.read_message(msg3, &mut payload).map_err(crypto)?;
        if n != COMMIT_NONCE_LEN {
            return Err(Error::Invalid("handshake message 3 payload"));
        }
        let mut nonce = [0; COMMIT_NONCE_LEN];
        nonce.copy_from_slice(&payload[..COMMIT_NONCE_LEN]);
        let remote = self.hs.get_remote_static().ok_or(Error::Crypto)?;
        if commitment(remote, &nonce) != self.commit {
            return Err(Error::Commitment);
        }
        Link::new(self.hs)
    }
}

/// An established, authenticated link. Methods take `&self`: share it between threads.
pub struct Link {
    transport: StatelessTransportState,
    remote: [u8; KEY_LEN],
    code: u16,
}

impl std::fmt::Debug for Link {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Link").finish_non_exhaustive()
    }
}

impl Link {
    fn new(hs: HandshakeState) -> Result<Self, Error> {
        let code = code_from_hash(hs.get_handshake_hash());
        let mut remote = [0; KEY_LEN];
        remote.copy_from_slice(hs.get_remote_static().ok_or(Error::Crypto)?);
        let transport = hs.into_stateless_transport_mode().map_err(crypto)?;
        Ok(Self {
            transport,
            remote,
            code,
        })
    }

    /// The peer's static public key, proven by the handshake.
    pub fn remote_key(&self) -> &[u8; KEY_LEN] {
        &self.remote
    }

    /// The pairing code both sides show on first contact (0..=9999, shown as 4 digits).
    pub fn code(&self) -> u16 {
        self.code
    }

    /// Encrypt one control message body with TCP nonce `nonce`, appending to `out`.
    fn seal(&self, nonce: u64, plain: &[u8], out: &mut Vec<u8>) -> Result<(), Error> {
        let start = out.len();
        out.resize(start + plain.len() + TAG_LEN, 0);
        let n = self
            .transport
            .write_message(nonce, plain, &mut out[start..])
            .map_err(crypto)?;
        out.truncate(start + n);
        Ok(())
    }

    /// Encrypt a datagram built in clear text by [`video::Packetiser`], in place: the inner
    /// header and payload are encrypted, the outer header authenticated, the tag appended.
    pub fn seal_datagram(
        &self,
        datagram: &mut Vec<u8>,
        scratch: &mut Vec<u8>,
    ) -> Result<(), Error> {
        let (outer, _) = video::parse_outer(datagram)?;
        if outer.counter >= UDP_NONCE_BASE {
            return Err(Error::Invalid("datagram counter"));
        }
        scratch.clear();
        scratch.extend_from_slice(&datagram[OUTER_LEN..]);
        datagram.resize(OUTER_LEN + scratch.len() + TAG_LEN, 0);
        let (ad, body) = datagram.split_at_mut(OUTER_LEN);
        self.transport
            .write_message_with_additional_data(UDP_NONCE_BASE | outer.counter, ad, scratch, body)
            .map_err(crypto)?;
        Ok(())
    }

    /// Authenticate and decrypt a datagram into `plain`; returns the parsed packet.
    pub fn open_datagram<'a>(
        &self,
        datagram: &[u8],
        plain: &'a mut Vec<u8>,
    ) -> Result<Packet<'a>, Error> {
        let (outer, body) = video::parse_outer(datagram)?;
        if outer.counter >= UDP_NONCE_BASE || body.len() < TAG_LEN {
            return Err(Error::Crypto);
        }
        plain.resize(body.len(), 0);
        let n = self
            .transport
            .read_message_with_additional_data(
                UDP_NONCE_BASE | outer.counter,
                &datagram[..OUTER_LEN],
                body,
                plain,
            )
            .map_err(crypto)?;
        plain.truncate(n);
        let (inner, payload) = video::parse_inner(outer.kind, plain)?;
        Ok(Packet {
            outer,
            inner,
            payload,
        })
    }
}

/// Encrypts control messages in order (TCP nonces 0, 1, 2, ...).
#[derive(Debug, Default)]
pub struct ControlSealer {
    next: u64,
}

impl ControlSealer {
    /// Length prefix and encrypted body, ready to write to the socket.
    pub fn frame(&mut self, link: &Link, msg: &Message) -> Result<Vec<u8>, Error> {
        let mut plain = Vec::with_capacity(64);
        msg.encode_body(&mut plain);
        let mut out = vec![0, 0];
        link.seal(self.next, &plain, &mut out)?;
        self.next += 1;
        let len = u16::try_from(out.len() - 2).map_err(|_| Error::TooLarge(out.len()))?;
        out[..2].copy_from_slice(&len.to_le_bytes());
        Ok(out)
    }
}

/// Decrypts control messages in order. A message out of order or tampered with fails, and
/// the connection must then be closed.
#[derive(Debug, Default)]
pub struct ControlOpener {
    next: u64,
}

impl ControlOpener {
    pub fn open(&mut self, link: &Link, body: &[u8]) -> Result<Message, Error> {
        if body.len() < TAG_LEN {
            return Err(Error::Crypto);
        }
        let mut plain = vec![0; body.len()];
        let n = link
            .transport
            .read_message(self.next, body, &mut plain)
            .map_err(crypto)?;
        self.next += 1;
        Message::decode_body(&plain[..n])
    }
}

/// Length-prefixed handshake message, same framing as control messages.
pub fn handshake_frame(msg: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(msg.len() + 2);
    out.extend_from_slice(&(msg.len() as u16).to_le_bytes());
    out.extend_from_slice(msg);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::ByeReason;
    use crate::video::{Kind, Packetiser};

    fn pair() -> (Keypair, Keypair) {
        (Keypair::generate().unwrap(), Keypair::generate().unwrap())
    }

    fn handshake(viewer: &Keypair, pc: &Keypair) -> (Link, Link) {
        let (init, m1) = Initiator::start(viewer, [7; 16]).unwrap();
        let (resp, m2) = Responder::start(pc, &m1).unwrap();
        let (vlink, m3) = init.finish(&m2).unwrap();
        let plink = resp.finish(&m3).unwrap();
        (vlink, plink)
    }

    #[test]
    fn handshake_sizes_and_keys() {
        let (v, p) = pair();
        let (init, m1) = Initiator::start(&v, [1; 16]).unwrap();
        assert_eq!(m1.len(), 32 + 32);
        let (resp, m2) = Responder::start(&p, &m1).unwrap();
        assert_eq!(m2.len(), 32 + 48 + 16);
        let (vlink, m3) = init.finish(&m2).unwrap();
        assert_eq!(m3.len(), 48 + 16 + 16);
        let plink = resp.finish(&m3).unwrap();
        assert_eq!(vlink.remote_key(), p.public());
        assert_eq!(plink.remote_key(), v.public());
        assert_eq!(vlink.code(), plink.code());
        assert!(u64::from(vlink.code()) < CODE_MODULUS);
    }

    #[test]
    fn keypair_from_private_matches_and_debug_hides_it() {
        let k = Keypair::generate().unwrap();
        let again = Keypair::from_private(*k.private());
        assert_eq!(again.public(), k.public());
        assert_eq!(format!("{k:?}"), "Keypair { .. }");
    }

    #[test]
    fn codes_differ_between_handshakes() {
        let (v, p) = pair();
        let codes: std::collections::HashSet<u16> =
            (0..8).map(|_| handshake(&v, &p).0.code()).collect();
        // Fresh ephemerals each time: 8 equal codes would be a 1e-28 accident.
        assert!(codes.len() > 1);
    }

    #[test]
    fn commitment_binds_the_nonce_and_static_key() {
        let (v, p) = pair();
        // The honest case.
        let (init_a, m1a) = Initiator::start(&v, [1; 16]).unwrap();
        let (resp_a, m2a) = Responder::start(&p, &m1a).unwrap();
        let (_, m3a) = init_a.finish(&m2a).unwrap();
        assert!(resp_a.finish(&m3a).is_ok());

        // An initiator that commits to one key and then sends another is caught.
        let other = Keypair::generate().unwrap();
        let mut hs = other.builder().build_initiator().unwrap();
        let fake_commit = commitment(v.public(), &[2; 16]);
        let mut m1 = vec![0; MAX_HANDSHAKE_MSG];
        let n = hs.write_message(&fake_commit, &mut m1).unwrap();
        let (resp, m2) = Responder::start(&p, &m1[..n]).unwrap();
        let mut pl = [0; MAX_HANDSHAKE_MSG];
        hs.read_message(&m2, &mut pl).unwrap();
        let mut m3 = vec![0; MAX_HANDSHAKE_MSG];
        let n = hs.write_message(&[2; 16], &mut m3).unwrap();
        assert_eq!(resp.finish(&m3[..n]).unwrap_err(), Error::Commitment);

        // Right key, wrong nonce.
        let mut hs = v.builder().build_initiator().unwrap();
        let commit = commitment(v.public(), &[3; 16]);
        let mut m1 = vec![0; MAX_HANDSHAKE_MSG];
        let n = hs.write_message(&commit, &mut m1).unwrap();
        let (resp, m2) = Responder::start(&p, &m1[..n]).unwrap();
        hs.read_message(&m2, &mut pl).unwrap();
        let mut m3 = vec![0; MAX_HANDSHAKE_MSG];
        let n = hs.write_message(&[4; 16], &mut m3).unwrap();
        assert_eq!(resp.finish(&m3[..n]).unwrap_err(), Error::Commitment);
    }

    #[test]
    fn rejects_wrong_payload_lengths_and_tampering() {
        let (v, p) = pair();
        let mut hs = v.builder().build_initiator().unwrap();
        let mut m1 = vec![0; MAX_HANDSHAKE_MSG];
        let n = hs.write_message(&[0; 31], &mut m1).unwrap();
        assert_eq!(
            Responder::start(&p, &m1[..n]).unwrap_err(),
            Error::Invalid("handshake message 1 payload")
        );

        let (init, m1) = Initiator::start(&v, [1; 16]).unwrap();
        let (_, mut m2) = Responder::start(&p, &m1).unwrap();
        m2[40] ^= 1;
        assert_eq!(init.finish(&m2).unwrap_err(), Error::Crypto);
    }

    #[test]
    fn version_is_in_the_prologue() {
        let (v, p) = pair();
        let (init, m1) = Initiator::start(&v, [1; 16]).unwrap();
        // A responder with another prologue (another version) can't finish message 2's MAC
        // check on the initiator side.
        let mut hs = Builder::new(PARAMS.parse().unwrap())
            .local_private_key(p.private())
            .unwrap()
            .prologue(b"annex\xff")
            .unwrap()
            .build_responder()
            .unwrap();
        let mut pl = [0; MAX_HANDSHAKE_MSG];
        hs.read_message(&m1, &mut pl).unwrap();
        let mut m2 = vec![0; MAX_HANDSHAKE_MSG];
        let n = hs.write_message(&[], &mut m2).unwrap();
        assert_eq!(init.finish(&m2[..n]).unwrap_err(), Error::Crypto);
    }

    #[test]
    fn control_round_trip_in_order_only() {
        let (v, p) = pair();
        let (vlink, plink) = handshake(&v, &p);
        let mut tx = ControlSealer::default();
        let mut rx = ControlOpener::default();
        let msgs = [
            Message::Ping { t_us: 5 },
            Message::Bye {
                reason: ByeReason::Normal,
            },
        ];
        let frames: Vec<_> = msgs.iter().map(|m| tx.frame(&vlink, m).unwrap()).collect();
        // Replaying the first message as the second fails (nonce 1 expected).
        let mut rx2 = ControlOpener::default();
        assert!(rx2.open(&plink, &frames[0][2..]).is_ok());
        assert_eq!(rx2.open(&plink, &frames[0][2..]), Err(Error::Crypto));
        for (m, f) in msgs.iter().zip(&frames) {
            let len = u16::from_le_bytes([f[0], f[1]]) as usize;
            assert_eq!(len, f.len() - 2);
            assert_eq!(rx.open(&plink, &f[2..]).as_ref(), Ok(m));
        }
        // Each direction has its own key: the PC can't read its own message back.
        let mut ptx = ControlSealer::default();
        let f = ptx.frame(&plink, &msgs[0]).unwrap();
        assert_eq!(
            ControlOpener::default().open(&plink, &f[2..]),
            Err(Error::Crypto)
        );
        assert_eq!(
            ControlOpener::default().open(&vlink, &f[2..]),
            Ok(msgs[0].clone())
        );
    }

    #[test]
    fn datagram_round_trip_and_tampering() {
        let (v, p) = pair();
        let (vlink, plink) = handshake(&v, &p);
        let mut pk = Packetiser::new(42);
        let data: Vec<u8> = (0..3000u32).map(|i| i as u8).collect();
        let mut out = Vec::new();
        pk.frame(&data, true, 99, &mut out).unwrap();
        let mut scratch = Vec::new();
        for d in &mut out {
            let clear_len = d.len();
            plink.seal_datagram(d, &mut scratch).unwrap();
            assert_eq!(d.len(), clear_len + TAG_LEN);
            assert!(d.len() <= video::MAX_DATAGRAM);
        }
        let mut plain = Vec::new();
        let mut joined = Vec::new();
        for (i, d) in out.iter().enumerate() {
            let pkt = vlink.open_datagram(d, &mut plain).unwrap();
            assert_eq!(pkt.outer.counter, i as u64);
            assert_eq!((pkt.inner.index as usize, pkt.inner.count), (i, 3));
            assert!(pkt.inner.keyframe());
            joined.extend_from_slice(pkt.payload);
        }
        assert_eq!(joined, data);

        // Ciphertext, tag, and every clear header byte are authenticated.
        for pos in [0usize, 2, 4, 8, OUTER_LEN, OUTER_LEN + 5, out[0].len() - 1] {
            let mut d = out[0].clone();
            d[pos] ^= 0x01;
            assert!(vlink.open_datagram(&d, &mut plain).is_err(), "byte {pos}");
        }
        // Kind changed from video to keep-alive: parses, but fails authentication.
        let mut d = out[0].clone();
        d[0] = Kind::KeepAlive as u8;
        assert_eq!(vlink.open_datagram(&d, &mut plain), Err(Error::Crypto));
        // The viewer can't make datagrams the PC would accept (one-way keys).
        assert_eq!(plink.open_datagram(&out[0], &mut plain), Err(Error::Crypto));
    }

    #[test]
    fn udp_and_tcp_nonces_never_meet() {
        let (v, p) = pair();
        let (vlink, plink) = handshake(&v, &p);
        // Control message 0 and datagram counter 0 from the PC use different nonces: a
        // datagram's ciphertext can't be passed off as a control message.
        let mut pk = Packetiser::new(1);
        let mut out = Vec::new();
        pk.frame(&[9; 10], false, 0, &mut out).unwrap();
        let mut scratch = Vec::new();
        plink.seal_datagram(&mut out[0], &mut scratch).unwrap();
        assert!(
            ControlOpener::default()
                .open(&vlink, &out[0][OUTER_LEN..])
                .is_err()
        );
    }
}
