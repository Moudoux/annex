//! UDP video datagrams (PC -> viewer) and the packetiser.
//!
//! ```text
//! clear text, 16 B   kind u8 | version u8 | reserved u16 | session u32 | counter u64
//! inner, 20 B        frame u32 | index u16 | count u16 | flags u8 | pad [u8; 3] | capture_us u64
//! payload            <= 1200 B: bytes [index * 1200, ...) of the encoded frame
//! tag, 16 B          Poly1305; the clear 16 B are authenticated as associated data
//! ```
//!
//! Only what the receiver needs before decrypting is in clear text; the inner header and
//! payload are encrypted with `2^63 + counter` as nonce ([`crate::noise::Link`]), so frame
//! number, index and flags can't be tampered with. Fragment `i` always starts at byte
//! `i * MAX_PAYLOAD`, so a receiver writes each one straight into place.
//!
//! A keep-alive (kind 2) has the same inner header with `frame` = the last frame sent (flag
//! [`FLAG_HAS_FRAME`]), `index = count = 0` and no payload.

use crate::bytes::Reader;
use crate::{Error, PROTOCOL_VERSION};

/// Largest payload per datagram (PLAN 4.2).
pub const MAX_PAYLOAD: usize = 1200;
pub const OUTER_LEN: usize = 16;
pub const INNER_LEN: usize = 20;
/// Authentication tag added by encryption.
pub const TAG_LEN: usize = 16;
/// Largest datagram: 1252 B, 1280 B with IPv4 + UDP headers, so it never fragments.
pub const MAX_DATAGRAM: usize = OUTER_LEN + INNER_LEN + MAX_PAYLOAD + TAG_LEN;
/// Largest encoded frame: the Surface decodes from a 2 MiB bitstream buffer.
pub const MAX_FRAME: usize = 2 * 1024 * 1024;
pub const MAX_FRAGMENTS: u16 = MAX_FRAME.div_ceil(MAX_PAYLOAD) as u16;

/// Video: this frame is a keyframe (IDR).
pub const FLAG_KEYFRAME: u8 = 1;
/// Keep-alive: `frame` names the last frame sent (clear before the first frame).
pub const FLAG_HAS_FRAME: u8 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    Video = 1,
    KeepAlive = 2,
}

/// The clear-text part of a datagram.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Outer {
    pub kind: Kind,
    /// Random per connection: packets of an earlier session are dropped.
    pub session: u32,
    /// Strictly increasing per session; the nonce is `2^63 + counter`.
    pub counter: u64,
}

/// The part of a datagram that is encrypted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Inner {
    pub frame: u32,
    pub index: u16,
    pub count: u16,
    pub flags: u8,
    /// When the PC captured the frame: CLOCK_MONOTONIC on the PC, in microseconds.
    pub capture_us: u64,
}

impl Inner {
    /// Video: the frame is a keyframe.
    pub fn keyframe(&self) -> bool {
        self.flags & FLAG_KEYFRAME != 0
    }

    /// Keep-alive: the last frame sent, if any.
    pub fn last_sent(&self) -> Option<u32> {
        (self.flags & FLAG_HAS_FRAME != 0).then_some(self.frame)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Packet<'a> {
    pub outer: Outer,
    pub inner: Inner,
    pub payload: &'a [u8],
}

/// Parse the clear-text header; returns it and the (possibly encrypted) rest.
pub fn parse_outer(datagram: &[u8]) -> Result<(Outer, &[u8]), Error> {
    let mut r = Reader::new(datagram);
    let kind = match r.u8()? {
        1 => Kind::Video,
        2 => Kind::KeepAlive,
        k => return Err(Error::Kind(k)),
    };
    let version = r.u8()?;
    if version != PROTOCOL_VERSION {
        return Err(Error::Version(version));
    }
    let _reserved = r.u16()?;
    let session = r.u32()?;
    let counter = r.u64()?;
    Ok((
        Outer {
            kind,
            session,
            counter,
        },
        r.rest(),
    ))
}

/// Parse and validate the inner header and payload (after decryption).
pub fn parse_inner(kind: Kind, plain: &[u8]) -> Result<(Inner, &[u8]), Error> {
    let mut r = Reader::new(plain);
    let frame = r.u32()?;
    let index = r.u16()?;
    let count = r.u16()?;
    let flags = r.u8()?;
    let _pad = r.take(3)?;
    let capture_us = r.u64()?;
    let payload = r.rest();
    let inner = Inner {
        frame,
        index,
        count,
        flags,
        capture_us,
    };
    match kind {
        Kind::Video => {
            if count == 0 || count > MAX_FRAGMENTS {
                return Err(Error::Invalid("fragment count"));
            }
            if index >= count {
                return Err(Error::Invalid("fragment index"));
            }
            if payload.is_empty() || payload.len() > MAX_PAYLOAD {
                return Err(Error::Invalid("payload length"));
            }
            if index + 1 < count && payload.len() != MAX_PAYLOAD {
                return Err(Error::Invalid("short fragment before the last"));
            }
        }
        Kind::KeepAlive => {
            if index != 0 || count != 0 || !payload.is_empty() {
                return Err(Error::Invalid("keep-alive"));
            }
        }
    }
    Ok((inner, payload))
}

/// Parse a datagram before encryption / after decryption (tests; the wire is encrypted).
pub fn parse(datagram: &[u8]) -> Result<Packet<'_>, Error> {
    let (outer, rest) = parse_outer(datagram)?;
    let (inner, payload) = parse_inner(outer.kind, rest)?;
    Ok(Packet {
        outer,
        inner,
        payload,
    })
}

fn write(out: &mut Vec<u8>, outer: &Outer, inner: &Inner, payload: &[u8]) {
    out.clear();
    out.push(outer.kind as u8);
    out.push(PROTOCOL_VERSION);
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&outer.session.to_le_bytes());
    out.extend_from_slice(&outer.counter.to_le_bytes());
    out.extend_from_slice(&inner.frame.to_le_bytes());
    out.extend_from_slice(&inner.index.to_le_bytes());
    out.extend_from_slice(&inner.count.to_le_bytes());
    out.push(inner.flags);
    out.extend_from_slice(&[0; 3]);
    out.extend_from_slice(&inner.capture_us.to_le_bytes());
    out.extend_from_slice(payload);
}

/// Splits encoded frames into datagrams and numbers them. One per session.
#[derive(Debug)]
pub struct Packetiser {
    session: u32,
    counter: u64,
    next_frame: u32,
}

impl Packetiser {
    pub fn new(session: u32) -> Self {
        Self {
            session,
            counter: 0,
            next_frame: 0,
        }
    }

    pub fn session(&self) -> u32 {
        self.session
    }

    /// Number the next frame will get.
    pub fn next_frame(&self) -> u32 {
        self.next_frame
    }

    /// Last frame number handed out, if any.
    pub fn last_frame(&self) -> Option<u32> {
        (self.counter > 0).then(|| self.next_frame.wrapping_sub(1))
    }

    /// Split one encoded frame into datagrams, appended to `out` in send order (existing
    /// entries are reused). Returns the frame number and the number of datagrams.
    pub fn frame(
        &mut self,
        data: &[u8],
        keyframe: bool,
        capture_us: u64,
        out: &mut Vec<Vec<u8>>,
    ) -> Result<(u32, usize), Error> {
        if data.is_empty() {
            return Err(Error::Invalid("empty frame"));
        }
        if data.len() > MAX_FRAME {
            return Err(Error::TooLarge(data.len()));
        }
        let count = data.len().div_ceil(MAX_PAYLOAD);
        let frame = self.next_frame;
        self.next_frame = self.next_frame.wrapping_add(1);
        out.resize_with(count, || Vec::with_capacity(MAX_DATAGRAM));
        for (index, (chunk, buf)) in data.chunks(MAX_PAYLOAD).zip(out.iter_mut()).enumerate() {
            let outer = Outer {
                kind: Kind::Video,
                session: self.session,
                counter: self.counter,
            };
            let inner = Inner {
                frame,
                index: index as u16,
                count: count as u16,
                flags: if keyframe { FLAG_KEYFRAME } else { 0 },
                capture_us,
            };
            self.counter += 1;
            write(buf, &outer, &inner, chunk);
        }
        Ok((frame, count))
    }

    /// A keep-alive naming the last frame sent, so a viewer notices a lost last frame.
    pub fn keep_alive(&mut self, now_us: u64, out: &mut Vec<u8>) {
        let outer = Outer {
            kind: Kind::KeepAlive,
            session: self.session,
            counter: self.counter,
        };
        let last = self.last_frame();
        let inner = Inner {
            frame: last.unwrap_or(0),
            index: 0,
            count: 0,
            flags: if last.is_some() { FLAG_HAS_FRAME } else { 0 },
            capture_us: now_us,
        };
        self.counter += 1;
        write(out, &outer, &inner, &[]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame_bytes(len: usize, seed: u8) -> Vec<u8> {
        (0..len)
            .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
            .collect()
    }

    #[test]
    fn sizes() {
        assert_eq!(MAX_DATAGRAM, 1252);
        assert_eq!(MAX_FRAGMENTS, 1748);
    }

    #[test]
    fn packetise_and_parse_round_trip() {
        let mut p = Packetiser::new(0xdead_beef);
        let data = frame_bytes(MAX_PAYLOAD * 2 + 17, 3);
        let mut out = Vec::new();
        let (frame, n) = p.frame(&data, true, 123_456, &mut out).unwrap();
        assert_eq!((frame, n, out.len()), (0, 3, 3));
        let mut joined = Vec::new();
        for (i, d) in out.iter().enumerate() {
            assert!(d.len() <= MAX_DATAGRAM - TAG_LEN);
            let pk = parse(d).unwrap();
            assert_eq!(
                pk.outer,
                Outer {
                    kind: Kind::Video,
                    session: 0xdead_beef,
                    counter: i as u64
                }
            );
            assert_eq!(pk.inner.frame, 0);
            assert_eq!(pk.inner.index as usize, i);
            assert_eq!(pk.inner.count, 3);
            assert!(pk.inner.keyframe());
            assert_eq!(pk.inner.capture_us, 123_456);
            joined.extend_from_slice(pk.payload);
        }
        assert_eq!(joined, data);
        // Next frame continues the counter and frame number.
        let (frame, n) = p.frame(&data[..10], false, 0, &mut out).unwrap();
        assert_eq!((frame, n, out.len()), (1, 1, 1));
        let pk = parse(&out[0]).unwrap();
        assert_eq!(pk.outer.counter, 3);
        assert!(!pk.inner.keyframe());
        assert_eq!(p.last_frame(), Some(1));
    }

    #[test]
    fn exact_multiple_has_no_empty_fragment() {
        let mut p = Packetiser::new(1);
        let mut out = Vec::new();
        let (_, n) = p
            .frame(&frame_bytes(MAX_PAYLOAD * 4, 0), false, 0, &mut out)
            .unwrap();
        assert_eq!(n, 4);
        assert_eq!(parse(&out[3]).unwrap().payload.len(), MAX_PAYLOAD);
    }

    #[test]
    fn rejects_empty_and_oversized_frames() {
        let mut p = Packetiser::new(1);
        let mut out = Vec::new();
        assert_eq!(
            p.frame(&[], false, 0, &mut out),
            Err(Error::Invalid("empty frame"))
        );
        let big = vec![0; MAX_FRAME + 1];
        assert_eq!(
            p.frame(&big, false, 0, &mut out),
            Err(Error::TooLarge(MAX_FRAME + 1))
        );
        assert_eq!(p.next_frame(), 0, "a rejected frame uses no number");
    }

    #[test]
    fn keep_alive_round_trip() {
        let mut p = Packetiser::new(9);
        let mut buf = Vec::new();
        p.keep_alive(5, &mut buf);
        let pk = parse(&buf).unwrap();
        assert_eq!(pk.outer.kind, Kind::KeepAlive);
        assert_eq!((pk.inner.frame, pk.inner.flags), (0, 0));
        let mut out = Vec::new();
        p.frame(&[1, 2, 3], true, 0, &mut out).unwrap();
        p.keep_alive(6, &mut buf);
        let pk = parse(&buf).unwrap();
        assert_eq!(
            (pk.inner.frame, pk.inner.flags, pk.outer.counter),
            (0, FLAG_HAS_FRAME, 2)
        );
    }

    #[test]
    fn parse_rejects_bad_input() {
        let mut p = Packetiser::new(1);
        let mut out = Vec::new();
        p.frame(&frame_bytes(MAX_PAYLOAD + 5, 0), false, 0, &mut out)
            .unwrap();
        let good = out[0].clone();

        assert_eq!(parse(&good[..10]), Err(Error::Truncated));
        assert_eq!(
            parse(&good[..OUTER_LEN + INNER_LEN - 1]),
            Err(Error::Truncated)
        );

        let mut d = good.clone();
        d[0] = 7;
        assert_eq!(parse(&d), Err(Error::Kind(7)));

        let mut d = good.clone();
        d[1] = PROTOCOL_VERSION + 1;
        assert_eq!(parse(&d), Err(Error::Version(PROTOCOL_VERSION + 1)));

        // First fragment cut short: not the last, so it must be full.
        assert_eq!(
            parse(&good[..good.len() - 1]),
            Err(Error::Invalid("short fragment before the last"))
        );

        // index >= count
        let mut d = good.clone();
        d[OUTER_LEN + 4] = 2;
        assert_eq!(parse(&d), Err(Error::Invalid("fragment index")));

        // count = 0
        let mut d = good.clone();
        d[OUTER_LEN + 6] = 0;
        d[OUTER_LEN + 7] = 0;
        assert_eq!(parse(&d), Err(Error::Invalid("fragment count")));

        // No payload.
        assert_eq!(
            parse(&good[..OUTER_LEN + INNER_LEN]),
            Err(Error::Invalid("payload length"))
        );
    }
}
