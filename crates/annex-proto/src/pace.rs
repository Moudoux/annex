//! Send pacing (PLAN 4.2): a 70 kB keyframe sent in one burst overflows the Wi-Fi queue,
//! so datagrams go out in small groups at a capped rate. Small frames still go out at once.

/// Rate-based pacing in groups.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pacer {
    bits_per_sec: u64,
    group_bytes: usize,
}

impl Default for Pacer {
    /// 150 Mbit/s in groups of about four datagrams: a 70 kB keyframe spreads over ~3.7 ms,
    /// a 25 kB frame over ~1.3 ms.
    fn default() -> Self {
        Self::new(Self::DEFAULT_BITS_PER_SEC, Self::DEFAULT_GROUP_BYTES)
    }
}

impl Pacer {
    pub const DEFAULT_BITS_PER_SEC: u64 = 150_000_000;
    pub const DEFAULT_GROUP_BYTES: usize = 4 * 1200;

    pub fn new(bits_per_sec: u64, group_bytes: usize) -> Self {
        Self {
            bits_per_sec: bits_per_sec.max(1),
            group_bytes: group_bytes.max(1),
        }
    }

    /// Send offset in microseconds (from the first datagram) for each datagram, given their
    /// sizes. A group closes once it reaches `group_bytes`; each group starts when the bytes
    /// before it have drained at the configured rate. Datagrams of a group share an offset.
    pub fn offsets(&self, sizes: impl IntoIterator<Item = usize>, out: &mut Vec<u64>) {
        out.clear();
        let mut before = 0u64; // bytes in closed groups
        let mut group = 0usize; // bytes in the current group
        let mut offset = 0u64;
        for size in sizes {
            if group >= self.group_bytes {
                before += group as u64;
                group = 0;
                offset = before * 8 * 1_000_000 / self.bits_per_sec;
            }
            out.push(offset);
            group += size;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_datagram_goes_now() {
        let mut out = Vec::new();
        Pacer::default().offsets([1236], &mut out);
        assert_eq!(out, [0]);
    }

    #[test]
    fn groups_of_four_at_rate() {
        let mut out = Vec::new();
        Pacer::new(150_000_000, 4 * 1200).offsets(std::iter::repeat_n(1236, 9), &mut out);
        // 4 x 1236 B = 4944 B = 263.68 us at 150 Mbit/s.
        assert_eq!(out, [0, 0, 0, 0, 263, 263, 263, 263, 527]);
    }

    #[test]
    fn keyframe_spreads_over_about_four_ms() {
        let mut out = Vec::new();
        Pacer::default().offsets(std::iter::repeat_n(1236, 57), &mut out);
        let last = *out.last().unwrap();
        assert!((3_400..=4_000).contains(&last), "last offset {last} us");
        assert!(out.windows(2).all(|w| w[0] <= w[1]));
    }
}
