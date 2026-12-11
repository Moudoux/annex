//! The annex wire format, shared by `annexd` (PC) and the viewers (`annex-view`, `annex`).
//!
//! No I/O happens here: every type turns bytes into values and back, or decides what to do
//! next from the packets and times it is given. That keeps it testable without sockets.
//!
//! - [`video`]: UDP video datagrams and the packetiser that splits an encoded frame.
//! - [`pace`]: when to send each datagram of a frame, so a keyframe isn't one burst.
//! - [`reassembly`]: rebuilding frames on the viewer, loss detection, decodability.
//! - [`nack`]: which missing datagrams the viewer asks for again, and when it gives up.
//! - [`retransmit`]: the PC's copy of recent datagrams, to answer those requests.
//! - [`keyframe`]: how often a viewer asks for a keyframe and when the PC honours it.
//! - [`control`]: messages on the TCP control channel.
//! - [`beacon`]: the discovery broadcast.
//! - [`noise`]: the Noise XX handshake with the pairing commitment and code, and the
//!   encryption of both channels.
//! - [`replay`]: replay protection for datagrams.
//!
//! All integers are little-endian; layouts are fixed and written by hand (see PLAN.md 4.2).
#![forbid(unsafe_code)]

pub mod beacon;
mod bytes;
pub mod control;
pub mod keyframe;
pub mod nack;
pub mod noise;
pub mod pace;
pub mod reassembly;
pub mod replay;
pub mod retransmit;
pub mod video;

/// Version carried in the beacon, the video header and `Hello`. Bump on any wire change.
pub const PROTOCOL_VERSION: u8 = 3;
/// UDP port the PC broadcasts its beacon to.
pub const BEACON_PORT: u16 = 47800;
/// TCP port of annexd's control channel.
pub const CONTROL_PORT: u16 = 47801;
/// Size of the stream in panel orientation. The PC rotates the monitor, never the stream.
pub const WIDTH: u16 = 1366;
pub const HEIGHT: u16 = 768;

/// Errors from parsing anything that came off the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("message truncated")]
    Truncated,
    #[error("trailing bytes after message")]
    Trailing,
    #[error("bad magic")]
    BadMagic,
    #[error("unsupported protocol version {0}")]
    Version(u8),
    #[error("unknown kind {0}")]
    Kind(u8),
    #[error("invalid field: {0}")]
    Invalid(&'static str),
    #[error("frame too large: {0} bytes")]
    TooLarge(usize),
    #[error("handshake or decryption failed")]
    Crypto,
    #[error("the peer's static key doesn't match its commitment")]
    Commitment,
}

/// Wrapping order of u32 sequence numbers: `true` when `a` comes after `b`.
/// Correct as long as the two are less than 2^31 apart (years at 60 fps).
pub fn seq_after(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) > 0
}

#[cfg(test)]
mod tests {
    use super::seq_after;

    #[test]
    fn seq_order_wraps() {
        assert!(seq_after(1, 0));
        assert!(!seq_after(0, 0));
        assert!(!seq_after(0, 1));
        assert!(seq_after(0, u32::MAX));
        assert!(seq_after(5, u32::MAX - 5));
        assert!(!seq_after(u32::MAX, 0));
    }
}
