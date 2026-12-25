//! LZ-String's `decompressFromBase64`, the encoding the Obsidian Excalidraw
//! plugin stores drawings in (` ```compressed-json ` blocks).
//!
//! A port of the decoder of pieroxy's `lz-string` (MIT): the input is
//! base64 text carrying an LZW bit stream of UTF-16 code units. Only
//! decoding is needed, so only decoding is here.

const BASE64_ALPHABET: &[u8; 65] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/=";

/// Decodes `input` as `LZString.decompressFromBase64` does, ignoring
/// whitespace (the plugin breaks long blocks into lines). `None` when the
/// input is empty, holds a character outside base64, or is not a valid or
/// complete stream.
#[must_use]
pub fn decompress_from_base64(input: &str) -> Option<String> {
    let values = input
        .bytes()
        .filter(|byte| !byte.is_ascii_whitespace())
        .map(|byte| {
            BASE64_ALPHABET
                .iter()
                .position(|candidate| *candidate == byte)
                .map(|index| u32::try_from(index).unwrap_or(0))
        })
        .collect::<Option<Vec<_>>>()?;
    if values.is_empty() {
        return None;
    }
    decompress(&values, 32).map(|units| String::from_utf16_lossy(&units))
}

/// Reads bits from the values, each holding `reset` worth of bits, lowest
/// first as lz-string writes them. Reading past the end reads zeros.
struct BitReader<'a> {
    values: &'a [u32],
    reset: u32,
    value: u32,
    position: u32,
    index: usize,
}

impl BitReader<'_> {
    fn read(&mut self, bits: u32) -> u32 {
        let mut result = 0;
        for bit in 0..bits {
            if self.value & self.position != 0 {
                result |= 1 << bit;
            }
            self.position >>= 1;
            if self.position == 0 {
                self.position = self.reset;
                self.value = self.values.get(self.index).copied().unwrap_or(0);
                self.index += 1;
            }
        }
        result
    }
}

#[allow(clippy::cast_possible_truncation)]
fn decompress(values: &[u32], reset: u32) -> Option<Vec<u16>> {
    let mut reader = BitReader {
        values,
        reset,
        value: values[0],
        position: reset,
        index: 1,
    };
    // Codes 0–2 are the markers (8-bit char, 16-bit char, end of stream).
    let mut dictionary: Vec<Vec<u16>> = vec![Vec::new(), Vec::new(), Vec::new()];
    let mut enlarge_in: u32 = 4;
    let mut bits: u32 = 3;
    let first = match reader.read(2) {
        0 => vec![reader.read(8) as u16],
        1 => vec![reader.read(16) as u16],
        _ => return Some(Vec::new()),
    };
    dictionary.push(first.clone());
    let mut previous = first.clone();
    let mut result = first;
    loop {
        if reader.index > values.len() {
            // The stream ended without its end marker.
            return None;
        }
        let mut code = reader.read(bits) as usize;
        match code {
            0 | 1 => {
                let width = if code == 0 { 8 } else { 16 };
                dictionary.push(vec![reader.read(width) as u16]);
                code = dictionary.len() - 1;
                enlarge_in -= 1;
            }
            2 => return Some(result),
            _ => {}
        }
        if enlarge_in == 0 {
            enlarge_in = 1 << bits;
            bits += 1;
        }
        let entry = if let Some(entry) = dictionary.get(code) {
            entry.clone()
        } else if code == dictionary.len() {
            let mut entry = previous.clone();
            entry.push(previous[0]);
            entry
        } else {
            return None;
        };
        result.extend_from_slice(&entry);
        let mut addition = previous;
        addition.push(entry[0]);
        dictionary.push(addition);
        enlarge_in -= 1;
        previous = entry;
        if enlarge_in == 0 {
            if bits >= 31 {
                return None;
            }
            enlarge_in = 1 << bits;
            bits += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Vectors written by lz-string's own `compressToBase64`.
    #[test]
    fn decodes_what_lz_string_encodes() {
        assert_eq!(
            decompress_from_base64("BYUwNmD2AEDukCcwBMg=").as_deref(),
            Some("hello world")
        );
        assert_eq!(
            decompress_from_base64("OIJwPw+wpgBIfBuAzdmBDArgZxgaQG8BsA7IA===").as_deref(),
            Some("Grüße 🦘 aus Köln")
        );
        assert_eq!(
            decompress_from_base64("IYI17SOrKA==").as_deref(),
            Some("abababababababababababababab")
        );
        assert_eq!(decompress_from_base64("Q===").as_deref(), Some(""));
    }

    #[test]
    fn ignores_the_line_breaks_the_plugin_inserts() {
        assert_eq!(
            decompress_from_base64("BYUwNmD2\n\nAEDukCcw\r\nBMg=").as_deref(),
            Some("hello world")
        );
    }

    #[test]
    fn rejects_empty_foreign_and_truncated_input() {
        assert_eq!(decompress_from_base64(""), None);
        assert_eq!(decompress_from_base64("  \n"), None);
        assert_eq!(decompress_from_base64("BYUw*mD2"), None);
        assert_eq!(decompress_from_base64("BYUwNmD2AE"), None);
    }
}
