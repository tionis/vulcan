//! The lib0 encoding primitives Yjs messages use: variable-length unsigned
//! integers (seven bits per byte, least significant first), length-prefixed
//! buffers and UTF-8 strings.
//!
//! The collab code reads untrusted frames with these instead of `yrs`'s
//! decoders, which assert (and so panic in debug builds) on client ids wider
//! than 53 bits.

/// A frame or update did not decode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Malformed(pub &'static str);

impl std::fmt::Display for Malformed {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "malformed message: {}", self.0)
    }
}

/// Reads lib0 values from a byte slice.
#[derive(Debug, Clone)]
pub struct Reader<'a> {
    bytes: &'a [u8],
    position: usize,
}

impl<'a> Reader<'a> {
    #[must_use]
    pub fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, position: 0 }
    }

    /// Bytes not read yet.
    #[must_use]
    pub fn remaining(&self) -> usize {
        self.bytes.len() - self.position
    }

    pub fn read_u8(&mut self) -> Result<u8, Malformed> {
        let byte = *self
            .bytes
            .get(self.position)
            .ok_or(Malformed("unexpected end"))?;
        self.position += 1;
        Ok(byte)
    }

    /// A variable-length unsigned integer of at most 64 bits.
    pub fn read_var(&mut self) -> Result<u64, Malformed> {
        let mut value = 0_u64;
        let mut shift = 0_u32;
        loop {
            let byte = self.read_u8()?;
            let low = u64::from(byte & 0x7f);
            if shift >= 64 || (shift > 0 && low >> (64 - shift) != 0) {
                return Err(Malformed("integer overflows 64 bits"));
            }
            value |= low << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
            shift += 7;
        }
    }

    /// A variable-length integer that must fit in 32 bits.
    pub fn read_var_u32(&mut self) -> Result<u32, Malformed> {
        u32::try_from(self.read_var()?).map_err(|_| Malformed("integer overflows 32 bits"))
    }

    /// A count, bounded by the bytes left (each counted thing takes at
    /// least `min_bytes`), so a forged count cannot drive a long loop.
    pub fn read_count(&mut self, min_bytes: usize) -> Result<usize, Malformed> {
        let count = usize::try_from(self.read_var()?).map_err(|_| Malformed("count too large"))?;
        if count.saturating_mul(min_bytes.max(1)) > self.remaining() {
            return Err(Malformed("count exceeds the message"));
        }
        Ok(count)
    }

    pub fn read_buf(&mut self) -> Result<&'a [u8], Malformed> {
        let length =
            usize::try_from(self.read_var()?).map_err(|_| Malformed("length too large"))?;
        if length > self.remaining() {
            return Err(Malformed("length exceeds the message"));
        }
        let slice = &self.bytes[self.position..self.position + length];
        self.position += length;
        Ok(slice)
    }

    pub fn read_str(&mut self) -> Result<&'a str, Malformed> {
        std::str::from_utf8(self.read_buf()?).map_err(|_| Malformed("string is not UTF-8"))
    }

    /// The bytes not read yet, consuming them.
    pub fn rest(&mut self) -> &'a [u8] {
        let rest = &self.bytes[self.position..];
        self.position = self.bytes.len();
        rest
    }
}

/// Writes lib0 values.
#[derive(Debug, Default, Clone)]
pub struct Writer {
    bytes: Vec<u8>,
}

impl Writer {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(test)]
    pub fn write_u8(&mut self, byte: u8) -> &mut Self {
        self.bytes.push(byte);
        self
    }

    pub fn write_var(&mut self, mut value: u64) -> &mut Self {
        while value >= 0x80 {
            self.bytes
                .push(u8::try_from(value & 0x7f).unwrap_or_default() | 0x80);
            value >>= 7;
        }
        self.bytes.push(u8::try_from(value).unwrap_or_default());
        self
    }

    pub fn write_buf(&mut self, buf: &[u8]) -> &mut Self {
        self.write_var(buf.len() as u64);
        self.bytes.extend_from_slice(buf);
        self
    }

    pub fn write_str(&mut self, text: &str) -> &mut Self {
        self.write_buf(text.as_bytes())
    }

    #[must_use]
    pub fn finish(self) -> Vec<u8> {
        self.bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integers_round_trip_and_overflow_is_refused() {
        for value in [
            0,
            1,
            127,
            128,
            300,
            u64::from(u32::MAX),
            (1 << 53) - 1,
            u64::MAX,
        ] {
            let mut writer = Writer::new();
            writer.write_var(value);
            let bytes = writer.finish();
            assert_eq!(Reader::new(&bytes).read_var().unwrap(), value);
        }
        let too_long = [0xff_u8; 11];
        assert!(Reader::new(&too_long).read_var().is_err());
        let mut writer = Writer::new();
        writer.write_var(u64::from(u32::MAX) + 1);
        assert!(Reader::new(&writer.finish()).read_var_u32().is_err());
        assert!(Reader::new(&[0x80]).read_var().is_err());
    }

    #[test]
    fn buffers_and_counts_are_bounded_by_the_message() {
        let mut writer = Writer::new();
        writer.write_str("héllo").write_var(1_000_000);
        let bytes = writer.finish();
        let mut reader = Reader::new(&bytes);
        assert_eq!(reader.read_str().unwrap(), "héllo");
        assert!(reader.read_count(1).is_err());
        assert!(Reader::new(&[5, 1]).read_buf().is_err());
        assert!(Reader::new(&[1, 0xff]).read_str().is_err());
    }
}
