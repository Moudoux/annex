//! `--verify DIR`: proof that the hardware decodes bit-exactly. Writes every decoded frame's
//! access unit to `DIR/stream.h264` and the MD5 of its visible picture (tight I420, as
//! FFmpeg's `framemd5` hashes it) to `DIR/annex.md5`, one per line. Compare on the Surface:
//!
//! ```sh
//! ffmpeg -loglevel error -i DIR/stream.h264 -f framemd5 - | grep -v '^#' | awk -F', *' '{print $6}' > DIR/ffmpeg.md5
//! md5sum DIR/ffmpeg.md5 DIR/annex.md5   # the same sum = bit-exact (the Surface has no diff)
//! ```
//!
//! Only frames that were decoded go in, so the file is a valid stream (a loss is followed by
//! a keyframe). Reading the picture back through an uncached mapping is slow: debugging only.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

pub struct Verifier {
    stream: BufWriter<File>,
    md5s: BufWriter<File>,
    pub frames: u64,
}

impl Verifier {
    pub fn create(dir: &Path) -> std::io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        Ok(Self {
            stream: BufWriter::new(File::create(dir.join("stream.h264"))?),
            md5s: BufWriter::new(File::create(dir.join("annex.md5"))?),
            frames: 0,
        })
    }

    pub fn frame(&mut self, au: &[u8], picture: &[u8]) -> std::io::Result<()> {
        self.stream.write_all(au)?;
        writeln!(self.md5s, "{}", hex(&md5(picture)))?;
        self.frames += 1;
        Ok(())
    }

    pub fn flush(&mut self) -> std::io::Result<()> {
        self.stream.flush()?;
        self.md5s.flush()
    }
}

fn hex(d: &[u8]) -> String {
    d.iter().map(|b| format!("{b:02x}")).collect()
}

/// MD5 (RFC 1321). Only to compare with FFmpeg's `framemd5`; not for security.
pub fn md5(data: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    let k: [u32; 64] =
        std::array::from_fn(|i| ((i as f64 + 1.0).sin().abs() * 4_294_967_296.0) as u32);
    let mut h: [u32; 4] = [0x6745_2301, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476];
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&((data.len() as u64).wrapping_mul(8)).to_le_bytes());
    for chunk in msg.chunks_exact(64) {
        let m: [u32; 16] = std::array::from_fn(|i| {
            u32::from_le_bytes(chunk[i * 4..i * 4 + 4].try_into().unwrap())
        });
        let [mut a, mut b, mut c, mut d] = h;
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let t = d;
            d = c;
            c = b;
            b = b.wrapping_add(
                a.wrapping_add(f)
                    .wrapping_add(k[i])
                    .wrapping_add(m[g])
                    .rotate_left(S[i]),
            );
            a = t;
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d]) {
            *x = x.wrapping_add(y);
        }
    }
    let mut out = [0; 16];
    for (i, w) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn md5_rfc1321_vectors() {
        assert_eq!(hex(&md5(b"")), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(hex(&md5(b"abc")), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(
            hex(&md5(
                b"12345678901234567890123456789012345678901234567890123456789012345678901234567890"
            )),
            "57edf4a22be3c955ac49da2e2107b67a"
        );
    }
}
