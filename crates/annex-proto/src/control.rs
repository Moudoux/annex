//! The TCP control channel (`TCP_NODELAY`).
//!
//! Framing: `u16` little-endian body length, then the body. The first three bodies are the
//! Noise handshake messages ([`crate::noise`]); every later body is one Noise transport
//! message whose plaintext starts with a type byte, fields following at fixed offsets.

use crate::Error;
use crate::bytes::{Reader, put_str};

/// Largest body accepted. Control messages are small; a full touch frame is 70 B.
pub const MAX_BODY: usize = 1024;
/// Either side drops the session after this long without receiving anything.
pub const TIMEOUT_US: u64 = 3_000_000;
/// The viewer pings this often, so the PC always hears from it.
pub const PING_INTERVAL_US: u64 = 1_000_000;
/// How long the PC waits for `Sleeping` before it goes to sleep anyway (PLAN 4.8).
pub const SLEEP_ANSWER_US: u64 = 1_000_000;
/// Longest device name in `Hello`.
pub const MAX_NAME: usize = 63;
/// Most touch contacts in one frame (PLAN 4.3).
pub const MAX_CONTACTS: usize = 10;
/// Most ranges in one `Nack` (322 B body).
pub const MAX_NACK_RANGES: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ByeReason {
    Normal = 0,
    /// Another viewer is connected.
    Busy = 1,
    /// Protocol versions differ.
    Version = 2,
    /// Capture or encoding failed on the PC.
    Failed = 3,
    /// Pairing was rejected on the PC or timed out; the PC ignores this key until it
    /// restarts.
    Rejected = 4,
}

/// What happened to one touch contact in a frame (as `wl_touch`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Phase {
    Down = 0,
    Motion = 1,
    Up = 2,
    /// The touch was taken away (e.g. by a compositor gesture): lift without effect.
    Cancel = 3,
}

/// Consecutive datagram counters `[first, first + len)`, `len >= 1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CounterRange {
    pub first: u64,
    pub len: u16,
}

/// One contact in a touch frame. Positions are normalised to the viewer's surface in its
/// current orientation: 0 = left/top edge, 65535 = right/bottom edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Contact {
    pub id: u8,
    pub phase: Phase,
    pub x: u16,
    pub y: u16,
}

impl Contact {
    /// Normalise a position in a `width` x `height` surface (clamped to it).
    pub fn normalise(pos: f64, size: f64) -> u16 {
        if size <= 0.0 {
            return 0;
        }
        ((pos / size).clamp(0.0, 1.0) * 65535.0).round() as u16
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    /// Viewer -> PC, first message after the handshake: where to send video, and a name for
    /// the pairing notification. `wake_mac`: the address a magic packet wakes it by; without
    /// one the PC never puts it to sleep.
    Hello {
        version: u8,
        udp_port: u16,
        name: String,
        wake_mac: Option<[u8; 6]>,
    },
    /// PC -> viewer: the viewer's key is new; the PC asks the user (up to 60 s). The viewer
    /// shows the pairing code meanwhile and keeps pinging.
    PairPending,
    /// PC -> viewer: the stream is starting; video datagrams carry `session`.
    Welcome {
        session: u32,
        width: u16,
        height: u16,
    },
    /// Viewer -> PC: decoding is stuck until a keyframe. `last_good` = last decoded frame.
    KeyframeRequest { last_good: Option<u32> },
    /// Viewer -> PC, every second. `t_us` is the viewer's clock.
    Ping { t_us: u64 },
    /// PC -> viewer: echoes `t_us` and adds the PC's clock, for the clock offset.
    Pong { t_us: u64, pc_us: u64 },
    /// Either side, before closing.
    Bye { reason: ByeReason },
    /// Viewer -> PC: one touch frame (every contact that changed). `t_us` = viewer clock.
    Touch { t_us: u64, contacts: Vec<Contact> },
    /// Viewer -> PC: these video datagrams (by counter) didn't arrive; send them again.
    /// 1 to [`MAX_NACK_RANGES`] ranges; extra ranges are not encoded.
    Nack { ranges: Vec<CounterRange> },
    /// PC -> viewer, while streaming only: the PC is going to sleep, go to sleep too. Nothing
    /// else does that (not `Bye`, not a lost connection). The PC ends the session after the
    /// answer and wakes the viewer when it is back.
    Sleep,
    /// Viewer -> PC: got `Sleep`, trying to.
    Sleeping,
}

const HELLO: u8 = 1;
const WELCOME: u8 = 2;
const KEYFRAME_REQUEST: u8 = 3;
const PING: u8 = 4;
const PONG: u8 = 5;
const BYE: u8 = 6;
const PAIR_PENDING: u8 = 7;
const TOUCH: u8 = 8;
const NACK: u8 = 9;
const SLEEP: u8 = 10;
const SLEEPING: u8 = 11;

impl Message {
    /// Append the body (no length prefix, not encrypted).
    pub fn encode_body(&self, out: &mut Vec<u8>) {
        match self {
            Message::Hello {
                version,
                udp_port,
                name,
                wake_mac,
            } => {
                out.push(HELLO);
                out.push(*version);
                out.extend_from_slice(&udp_port.to_le_bytes());
                put_str(out, name, MAX_NAME);
                out.push(wake_mac.is_some() as u8);
                out.extend_from_slice(&wake_mac.unwrap_or_default());
            }
            Message::PairPending => out.push(PAIR_PENDING),
            Message::Welcome {
                session,
                width,
                height,
            } => {
                out.push(WELCOME);
                out.extend_from_slice(&session.to_le_bytes());
                out.extend_from_slice(&width.to_le_bytes());
                out.extend_from_slice(&height.to_le_bytes());
            }
            Message::KeyframeRequest { last_good } => {
                out.push(KEYFRAME_REQUEST);
                out.push(last_good.is_some() as u8);
                out.extend_from_slice(&last_good.unwrap_or(0).to_le_bytes());
            }
            Message::Ping { t_us } => {
                out.push(PING);
                out.extend_from_slice(&t_us.to_le_bytes());
            }
            Message::Pong { t_us, pc_us } => {
                out.push(PONG);
                out.extend_from_slice(&t_us.to_le_bytes());
                out.extend_from_slice(&pc_us.to_le_bytes());
            }
            Message::Bye { reason } => {
                out.push(BYE);
                out.push(*reason as u8);
            }
            Message::Touch { t_us, contacts } => {
                out.push(TOUCH);
                out.extend_from_slice(&t_us.to_le_bytes());
                let n = contacts.len().min(MAX_CONTACTS);
                out.push(n as u8);
                for c in &contacts[..n] {
                    out.push(c.id);
                    out.push(c.phase as u8);
                    out.extend_from_slice(&c.x.to_le_bytes());
                    out.extend_from_slice(&c.y.to_le_bytes());
                }
            }
            Message::Nack { ranges } => {
                out.push(NACK);
                let n = ranges.len().min(MAX_NACK_RANGES);
                out.push(n as u8);
                for r in &ranges[..n] {
                    out.extend_from_slice(&r.first.to_le_bytes());
                    out.extend_from_slice(&r.len.to_le_bytes());
                }
            }
            Message::Sleep => out.push(SLEEP),
            Message::Sleeping => out.push(SLEEPING),
        }
    }

    pub fn decode_body(body: &[u8]) -> Result<Self, Error> {
        let mut r = Reader::new(body);
        let msg = match r.u8()? {
            HELLO => Message::Hello {
                version: r.u8()?,
                udp_port: r.u16()?,
                name: r.str(MAX_NAME, "name")?,
                wake_mac: wake_mac(&mut r)?,
            },
            PAIR_PENDING => Message::PairPending,
            WELCOME => Message::Welcome {
                session: r.u32()?,
                width: r.u16()?,
                height: r.u16()?,
            },
            KEYFRAME_REQUEST => {
                let has = r.u8()?;
                let frame = r.u32()?;
                let last_good = match has {
                    0 => None,
                    1 => Some(frame),
                    _ => return Err(Error::Invalid("keyframe request flag")),
                };
                Message::KeyframeRequest { last_good }
            }
            PING => Message::Ping { t_us: r.u64()? },
            PONG => Message::Pong {
                t_us: r.u64()?,
                pc_us: r.u64()?,
            },
            BYE => {
                let reason = match r.u8()? {
                    0 => ByeReason::Normal,
                    1 => ByeReason::Busy,
                    2 => ByeReason::Version,
                    3 => ByeReason::Failed,
                    4 => ByeReason::Rejected,
                    _ => return Err(Error::Invalid("bye reason")),
                };
                Message::Bye { reason }
            }
            TOUCH => {
                let t_us = r.u64()?;
                let n = r.u8()? as usize;
                if n == 0 || n > MAX_CONTACTS {
                    return Err(Error::Invalid("touch contact count"));
                }
                let mut contacts = Vec::with_capacity(n);
                for _ in 0..n {
                    let id = r.u8()?;
                    let phase = match r.u8()? {
                        0 => Phase::Down,
                        1 => Phase::Motion,
                        2 => Phase::Up,
                        3 => Phase::Cancel,
                        _ => return Err(Error::Invalid("touch phase")),
                    };
                    contacts.push(Contact {
                        id,
                        phase,
                        x: r.u16()?,
                        y: r.u16()?,
                    });
                }
                Message::Touch { t_us, contacts }
            }
            NACK => {
                let n = r.u8()? as usize;
                if n == 0 || n > MAX_NACK_RANGES {
                    return Err(Error::Invalid("nack range count"));
                }
                let mut ranges = Vec::with_capacity(n);
                for _ in 0..n {
                    let first = r.u64()?;
                    let len = r.u16()?;
                    if len == 0 || first.checked_add(u64::from(len)).is_none() {
                        return Err(Error::Invalid("nack range"));
                    }
                    ranges.push(CounterRange { first, len });
                }
                Message::Nack { ranges }
            }
            SLEEP => Message::Sleep,
            SLEEPING => Message::Sleeping,
            t => return Err(Error::Kind(t)),
        };
        r.finish()?;
        Ok(msg)
    }
}

fn wake_mac(r: &mut Reader<'_>) -> Result<Option<[u8; 6]>, Error> {
    let has = r.u8()?;
    let mut mac = [0; 6];
    for b in &mut mac {
        *b = r.u8()?;
    }
    match has {
        0 => Ok(None),
        // A device's own address is never a group address, nor zero.
        1 if mac[0] & 1 == 0 && mac != [0; 6] => Ok(Some(mac)),
        _ => Err(Error::Invalid("wake address")),
    }
}

/// Body length from a frame's 2-byte prefix.
pub fn body_len(prefix: [u8; 2]) -> Result<usize, Error> {
    let len = u16::from_le_bytes(prefix) as usize;
    if len == 0 {
        return Err(Error::Invalid("empty control message"));
    }
    if len > MAX_BODY {
        return Err(Error::TooLarge(len));
    }
    Ok(len)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all() -> Vec<Message> {
        vec![
            Message::Hello {
                version: 1,
                udp_port: 50_123,
                name: "surface".into(),
                wake_mac: Some([0x02, 1, 2, 3, 4, 0xff]),
            },
            Message::Hello {
                version: 4,
                udp_port: 1,
                name: String::new(),
                wake_mac: None,
            },
            Message::PairPending,
            Message::Welcome {
                session: 0xabcd_0123,
                width: 1366,
                height: 768,
            },
            Message::KeyframeRequest { last_good: None },
            Message::KeyframeRequest {
                last_good: Some(u32::MAX),
            },
            Message::Ping { t_us: 1 << 40 },
            Message::Pong {
                t_us: 7,
                pc_us: u64::MAX,
            },
            Message::Bye {
                reason: ByeReason::Busy,
            },
            Message::Bye {
                reason: ByeReason::Rejected,
            },
            Message::Touch {
                t_us: 3,
                contacts: (0..MAX_CONTACTS as u8)
                    .map(|id| Contact {
                        id,
                        phase: [Phase::Down, Phase::Motion, Phase::Up, Phase::Cancel]
                            [id as usize % 4],
                        x: u16::from(id) * 1000,
                        y: u16::MAX - u16::from(id),
                    })
                    .collect(),
            },
            Message::Nack {
                ranges: vec![CounterRange { first: 5, len: 1 }],
            },
            Message::Nack {
                ranges: (0..MAX_NACK_RANGES as u64)
                    .map(|i| CounterRange {
                        first: u64::MAX / 2 + i * 1000,
                        len: u16::MAX,
                    })
                    .collect(),
            },
            Message::Sleep,
            Message::Sleeping,
        ]
    }

    fn body(m: &Message) -> Vec<u8> {
        let mut b = Vec::new();
        m.encode_body(&mut b);
        b
    }

    #[test]
    fn round_trip() {
        for m in all() {
            let b = body(&m);
            assert!(b.len() <= MAX_BODY - 16);
            assert_eq!(Message::decode_body(&b), Ok(m));
        }
    }

    #[test]
    fn rejects_truncated_trailing_and_unknown() {
        for m in all() {
            let b = body(&m);
            if b.len() > 1 {
                assert!(Message::decode_body(&b[..b.len() - 1]).is_err(), "{m:?}");
            }
            let mut long = b.clone();
            long.push(0);
            assert_eq!(Message::decode_body(&long), Err(Error::Trailing), "{m:?}");
        }
        assert_eq!(Message::decode_body(&[99]), Err(Error::Kind(99)));
        assert_eq!(Message::decode_body(&[]), Err(Error::Truncated));
        assert_eq!(
            Message::decode_body(&[BYE, 9]),
            Err(Error::Invalid("bye reason"))
        );
        assert_eq!(
            Message::decode_body(&[KEYFRAME_REQUEST, 2, 0, 0, 0, 0]),
            Err(Error::Invalid("keyframe request flag"))
        );
        let mut t = vec![TOUCH];
        t.extend_from_slice(&0u64.to_le_bytes());
        t.push(0);
        assert_eq!(
            Message::decode_body(&t),
            Err(Error::Invalid("touch contact count"))
        );
        t.pop();
        t.extend_from_slice(&[1, 0, 9, 0, 0, 0, 0]);
        assert_eq!(Message::decode_body(&t), Err(Error::Invalid("touch phase")));
        assert_eq!(
            Message::decode_body(&[NACK, 0]),
            Err(Error::Invalid("nack range count"))
        );
        let mut n = vec![NACK, 1];
        n.extend_from_slice(&7u64.to_le_bytes());
        n.extend_from_slice(&0u16.to_le_bytes());
        assert_eq!(Message::decode_body(&n), Err(Error::Invalid("nack range")));
    }

    #[test]
    fn hello_name_is_cut_on_a_char_boundary() {
        let m = Message::Hello {
            version: 2,
            udp_port: 1,
            name: "é".repeat(40),
            wake_mac: None,
        };
        let Message::Hello { name, .. } = Message::decode_body(&body(&m)).unwrap() else {
            panic!()
        };
        assert_eq!(name, "é".repeat(31));
    }

    #[test]
    fn wake_addresses_belong_to_one_device() {
        let hello = |has: u8, mac: [u8; 6]| {
            let mut b = vec![HELLO, 4, 1, 0];
            put_str(&mut b, "x", MAX_NAME);
            b.push(has);
            b.extend_from_slice(&mac);
            Message::decode_body(&b)
        };
        let bad = Err(Error::Invalid("wake address"));
        assert!(hello(1, [0x28, 0, 0, 0, 0, 1]).is_ok());
        assert_eq!(hello(1, [0xff; 6]), bad);
        assert_eq!(hello(1, [0x01, 0, 0x5e, 0, 0, 1]), bad);
        assert_eq!(hello(1, [0; 6]), bad);
        assert_eq!(hello(2, [0x28, 0, 0, 0, 0, 1]), bad);
    }

    #[test]
    fn normalise_clamps() {
        assert_eq!(Contact::normalise(0.0, 1366.0), 0);
        assert_eq!(Contact::normalise(1366.0, 1366.0), 65535);
        assert_eq!(Contact::normalise(-5.0, 1366.0), 0);
        assert_eq!(Contact::normalise(2000.0, 1366.0), 65535);
        assert_eq!(Contact::normalise(683.0, 1366.0), 32768);
        assert_eq!(Contact::normalise(1.0, 0.0), 0);
    }

    #[test]
    fn length_limits() {
        assert!(body_len([0, 0]).is_err());
        assert_eq!(body_len((MAX_BODY as u16).to_le_bytes()), Ok(MAX_BODY));
        assert_eq!(
            body_len((MAX_BODY as u16 + 1).to_le_bytes()),
            Err(Error::TooLarge(MAX_BODY + 1))
        );
    }
}
