//! The TCP control channel (`TCP_NODELAY`).
//!
//! Framing: `u16` little-endian body length, then the body. From M2 each body is one Noise
//! transport message. A body starts with a type byte; fields follow at fixed offsets.

use crate::Error;
use crate::bytes::Reader;

/// Largest body accepted. Control messages are small; touch frames (M2) stay well below.
pub const MAX_BODY: usize = 1024;
/// Either side drops the session after this long without receiving anything.
pub const TIMEOUT_US: u64 = 3_000_000;
/// The viewer pings this often, so the PC always hears from it.
pub const PING_INTERVAL_US: u64 = 1_000_000;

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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Message {
    /// Viewer -> PC, first message: where to send video.
    Hello { version: u8, udp_port: u16 },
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
}

const HELLO: u8 = 1;
const WELCOME: u8 = 2;
const KEYFRAME_REQUEST: u8 = 3;
const PING: u8 = 4;
const PONG: u8 = 5;
const BYE: u8 = 6;

impl Message {
    /// Append the body (no length prefix).
    pub fn encode_body(&self, out: &mut Vec<u8>) {
        match *self {
            Message::Hello { version, udp_port } => {
                out.push(HELLO);
                out.push(version);
                out.extend_from_slice(&udp_port.to_le_bytes());
            }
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
                out.push(reason as u8);
            }
        }
    }

    /// Length prefix and body, ready to write to the socket.
    pub fn to_frame(&self) -> Vec<u8> {
        let mut out = vec![0, 0];
        self.encode_body(&mut out);
        let len = (out.len() - 2) as u16;
        out[..2].copy_from_slice(&len.to_le_bytes());
        out
    }

    pub fn decode_body(body: &[u8]) -> Result<Self, Error> {
        let mut r = Reader::new(body);
        let msg = match r.u8()? {
            HELLO => Message::Hello {
                version: r.u8()?,
                udp_port: r.u16()?,
            },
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
                    _ => return Err(Error::Invalid("bye reason")),
                };
                Message::Bye { reason }
            }
            t => return Err(Error::Kind(t)),
        };
        r.finish()?;
        Ok(msg)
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

    const ALL: [Message; 8] = [
        Message::Hello {
            version: 1,
            udp_port: 50_123,
        },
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
            reason: ByeReason::Failed,
        },
    ];

    #[test]
    fn round_trip() {
        for m in ALL {
            let frame = m.to_frame();
            let len = body_len([frame[0], frame[1]]).unwrap();
            assert_eq!(len, frame.len() - 2);
            assert_eq!(Message::decode_body(&frame[2..]), Ok(m));
        }
    }

    #[test]
    fn rejects_truncated_trailing_and_unknown() {
        for m in ALL {
            let frame = m.to_frame();
            let body = &frame[2..];
            assert_eq!(
                Message::decode_body(&body[..body.len() - 1]),
                Err(Error::Truncated),
                "{m:?}"
            );
            let mut long = body.to_vec();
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
