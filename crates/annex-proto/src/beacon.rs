//! Discovery beacon, broadcast by the PC to UDP 47800 once a second (PLAN 4.1).
//!
//! ```text
//! "ANNX" | version u8 | flags u8 | tcp_port u16 | public_key [u8; 32] | name_len u8 | name
//! ```
//!
//! Not authenticated: it only says where to connect. The Noise handshake proves the key (a
//! viewer checks that the key it handshook with is the beacon's). The public key is sent
//! whole (it is public) so no hash is needed for a fingerprint. No flags are defined yet
//! (M1's `INSECURE` is gone: everything is encrypted from M2).

use crate::bytes::{Reader, put_str};
use crate::{Error, PROTOCOL_VERSION};

pub const MAGIC: [u8; 4] = *b"ANNX";
pub const MAX_NAME: usize = 63;
/// Beacons are sent this often.
pub const INTERVAL_US: u64 = 1_000_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Beacon {
    pub flags: u8,
    pub tcp_port: u16,
    pub public_key: [u8; 32],
    /// The PC's name, shown when choosing a PC. At most 63 bytes on the wire.
    pub name: String,
}

impl Beacon {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(41 + MAX_NAME);
        out.extend_from_slice(&MAGIC);
        out.push(PROTOCOL_VERSION);
        out.push(self.flags);
        out.extend_from_slice(&self.tcp_port.to_le_bytes());
        out.extend_from_slice(&self.public_key);
        put_str(&mut out, &self.name, MAX_NAME);
        out
    }

    pub fn decode(buf: &[u8]) -> Result<Self, Error> {
        let mut r = Reader::new(buf);
        if r.array::<4>()? != MAGIC {
            return Err(Error::BadMagic);
        }
        let version = r.u8()?;
        if version != PROTOCOL_VERSION {
            return Err(Error::Version(version));
        }
        let flags = r.u8()?;
        let tcp_port = r.u16()?;
        let public_key = r.array()?;
        let name = r.str(MAX_NAME, "name")?;
        r.finish()?;
        Ok(Self {
            flags,
            tcp_port,
            public_key,
            name,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Beacon {
        Beacon {
            flags: 0,
            tcp_port: 47801,
            public_key: [7; 32],
            name: "arch-pc".into(),
        }
    }

    #[test]
    fn round_trip() {
        let b = sample();
        assert_eq!(Beacon::decode(&b.encode()), Ok(b));
    }

    #[test]
    fn long_name_truncated_on_char_boundary() {
        let b = Beacon {
            name: "é".repeat(40),
            ..sample()
        }; // 80 bytes
        let d = Beacon::decode(&b.encode()).unwrap();
        assert_eq!(d.name, "é".repeat(31)); // 62 bytes, not a split character
    }

    #[test]
    fn rejects_bad_input() {
        let enc = sample().encode();
        let mut d = enc.clone();
        d[0] = b'X';
        assert_eq!(Beacon::decode(&d), Err(Error::BadMagic));
        let mut d = enc.clone();
        d[4] = 0;
        assert_eq!(Beacon::decode(&d), Err(Error::Version(0)));
        assert_eq!(Beacon::decode(&enc[..enc.len() - 1]), Err(Error::Truncated));
        let mut d = enc.clone();
        d.push(0);
        assert_eq!(Beacon::decode(&d), Err(Error::Trailing));
        let mut d = enc.clone();
        let last = d.len() - 1;
        d[last] = 0xff;
        assert_eq!(Beacon::decode(&d), Err(Error::Invalid("name")));
    }
}
