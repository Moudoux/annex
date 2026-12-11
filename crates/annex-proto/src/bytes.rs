//! Little-endian reader over a byte slice.

use crate::Error;

pub(crate) struct Reader<'a> {
    buf: &'a [u8],
}

impl<'a> Reader<'a> {
    pub(crate) fn new(buf: &'a [u8]) -> Self {
        Self { buf }
    }

    pub(crate) fn take(&mut self, n: usize) -> Result<&'a [u8], Error> {
        if self.buf.len() < n {
            return Err(Error::Truncated);
        }
        let (head, tail) = self.buf.split_at(n);
        self.buf = tail;
        Ok(head)
    }

    pub(crate) fn array<const N: usize>(&mut self) -> Result<[u8; N], Error> {
        let mut a = [0; N];
        a.copy_from_slice(self.take(N)?);
        Ok(a)
    }

    pub(crate) fn u8(&mut self) -> Result<u8, Error> {
        Ok(self.take(1)?[0])
    }

    pub(crate) fn u16(&mut self) -> Result<u16, Error> {
        Ok(u16::from_le_bytes(self.array()?))
    }

    pub(crate) fn u32(&mut self) -> Result<u32, Error> {
        Ok(u32::from_le_bytes(self.array()?))
    }

    pub(crate) fn u64(&mut self) -> Result<u64, Error> {
        Ok(u64::from_le_bytes(self.array()?))
    }

    pub(crate) fn rest(&mut self) -> &'a [u8] {
        std::mem::take(&mut self.buf)
    }

    pub(crate) fn finish(&self) -> Result<(), Error> {
        if self.buf.is_empty() {
            Ok(())
        } else {
            Err(Error::Trailing)
        }
    }
}

/// `s` cut to at most `max` bytes, on a character boundary.
pub(crate) fn truncate_str(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Append `u8` length + UTF-8 bytes, cut to `max` bytes.
pub(crate) fn put_str(out: &mut Vec<u8>, s: &str, max: usize) {
    let s = truncate_str(s, max);
    out.push(s.len() as u8);
    out.extend_from_slice(s.as_bytes());
}

impl Reader<'_> {
    /// A `u8`-length-prefixed UTF-8 string of at most `max` bytes.
    pub(crate) fn str(&mut self, max: usize, what: &'static str) -> Result<String, Error> {
        let len = self.u8()? as usize;
        if len > max {
            return Err(Error::Invalid(what));
        }
        let s = std::str::from_utf8(self.take(len)?).map_err(|_| Error::Invalid(what))?;
        Ok(s.to_owned())
    }
}
