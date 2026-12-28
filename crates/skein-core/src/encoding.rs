//! Encoding normalization, strict input encoding, and streaming output
//! decoding. Multi-byte boundaries are preserved across chunked reads.

use encoding_rs::{CoderResult, Decoder, EncoderResult};
use skein_types::{SkeinError, SkeinResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncodingSpec {
    Utf8,
    Gbk,
    Gb18030,
    Big5,
    ShiftJis,
    EucJp,
    Latin1,
    Windows1252,
}

impl EncodingSpec {
    pub const ALL: &'static [&'static str] = &[
        "utf-8",
        "gbk",
        "gb18030",
        "big5",
        "shift_jis",
        "euc-jp",
        "latin1",
        "windows-1252",
    ];

    pub fn parse(value: &str) -> SkeinResult<Self> {
        let normalized = value.trim().to_ascii_lowercase();
        let normalized = if normalized == "utf8" {
            "utf-8".to_owned()
        } else {
            normalized
        };
        match normalized.as_str() {
            "utf-8" => Ok(Self::Utf8),
            "gbk" => Ok(Self::Gbk),
            "gb18030" => Ok(Self::Gb18030),
            "big5" => Ok(Self::Big5),
            "shift_jis" => Ok(Self::ShiftJis),
            "euc-jp" => Ok(Self::EucJp),
            "latin1" => Ok(Self::Latin1),
            "windows-1252" => Ok(Self::Windows1252),
            _ => Err(SkeinError::validation(format!(
                "encoding must be one of: {}",
                Self::ALL.join(", ")
            ))),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Utf8 => "utf-8",
            Self::Gbk => "gbk",
            Self::Gb18030 => "gb18030",
            Self::Big5 => "big5",
            Self::ShiftJis => "shift_jis",
            Self::EucJp => "euc-jp",
            Self::Latin1 => "latin1",
            Self::Windows1252 => "windows-1252",
        }
    }

    fn encoding_rs(self) -> Option<&'static encoding_rs::Encoding> {
        match self {
            Self::Utf8 => Some(encoding_rs::UTF_8),
            Self::Gbk => Some(encoding_rs::GBK),
            Self::Gb18030 => Some(encoding_rs::GB18030),
            Self::Big5 => Some(encoding_rs::BIG5),
            Self::ShiftJis => Some(encoding_rs::SHIFT_JIS),
            Self::EucJp => Some(encoding_rs::EUC_JP),
            Self::Latin1 | Self::Windows1252 => Some(encoding_rs::WINDOWS_1252),
        }
    }
}

/// Stateful decoder used for live terminal output chunks. Incomplete trailing
/// sequences are buffered by the decoder and emitted when the next chunk
/// arrives.
pub struct StreamDecoder {
    spec: EncodingSpec,
    inner: Option<Decoder>,
    finished: bool,
}

impl StreamDecoder {
    pub fn new(spec: EncodingSpec) -> Self {
        let inner = match spec {
            EncodingSpec::Latin1 => None,
            _ => spec
                .encoding_rs()
                .map(|encoding| encoding.new_decoder_without_bom_handling()),
        };
        Self {
            spec,
            inner,
            finished: false,
        }
    }

    pub fn decode(&mut self, bytes: &[u8], last: bool) -> String {
        if self.finished {
            return String::new();
        }
        if self.spec == EncodingSpec::Latin1 {
            self.finished = last;
            return bytes.iter().map(|byte| char::from(*byte)).collect();
        }
        let Some(decoder) = self.inner.as_mut() else {
            return String::new();
        };
        let mut output = String::with_capacity(bytes.len().saturating_mul(2).max(16));
        let mut read = 0;
        loop {
            let remaining = &bytes[read..];
            let needed = decoder
                .max_utf8_buffer_length(remaining.len())
                .unwrap_or(remaining.len().saturating_mul(4).max(16));
            if output.capacity() - output.len() < needed {
                output.reserve(needed);
            }
            let (result, consumed, _had_errors) =
                decoder.decode_to_string(remaining, &mut output, last);
            read += consumed;
            match result {
                CoderResult::InputEmpty => break,
                CoderResult::OutputFull => {
                    output.reserve(needed.max(16));
                }
            }
        }
        self.finished = last;
        output
    }

    pub fn finish(&mut self) -> String {
        if self.finished {
            String::new()
        } else {
            self.decode(&[], true)
        }
    }
}

/// Decodes a complete byte slice. When `last` is true this flushes trailing
/// incomplete sequences as replacement characters.
pub fn decode_bytes(spec: EncodingSpec, bytes: &[u8], last: bool) -> String {
    if spec == EncodingSpec::Latin1 {
        return bytes.iter().map(|byte| char::from(*byte)).collect();
    }
    let Some(encoding) = spec.encoding_rs() else {
        return String::new();
    };
    let (decoded, _) = encoding.decode_without_bom_handling(bytes);
    let _ = last;
    decoded.into_owned()
}

/// Strictly encodes UTF-8 text into the requested session encoding. Unmappable
/// characters are rejected instead of silently changing user input.
pub fn encode_text(spec: EncodingSpec, text: &str) -> SkeinResult<Vec<u8>> {
    match spec {
        EncodingSpec::Utf8 => Ok(text.as_bytes().to_vec()),
        EncodingSpec::Latin1 => {
            let mut output = Vec::with_capacity(text.len());
            for character in text.chars() {
                if u32::from(character) > 0xFF {
                    return Err(SkeinError::validation(format!(
                        "character U+{:04X} is not representable in latin1",
                        u32::from(character)
                    )));
                }
                output.push(character as u8);
            }
            Ok(output)
        }
        _ => {
            let encoding = spec
                .encoding_rs()
                .ok_or_else(|| SkeinError::internal("encoding table is unavailable"))?;
            let mut encoder = encoding.new_encoder();
            let capacity = encoder
                .max_buffer_length_from_utf8_if_no_unmappables(text.len())
                .ok_or_else(|| SkeinError::validation("input is too large to encode"))?;
            let mut output = Vec::with_capacity(capacity);
            let (result, _) =
                encoder.encode_from_utf8_to_vec_without_replacement(text, &mut output, true);
            match result {
                EncoderResult::InputEmpty => Ok(output),
                EncoderResult::Unmappable(character) => Err(SkeinError::validation(format!(
                    "character U+{:04X} is not representable in {}",
                    u32::from(character),
                    spec.as_str()
                ))),
                EncoderResult::OutputFull => Err(SkeinError::internal(
                    "encoder buffer estimate was insufficient",
                )),
            }
        }
    }
}

/// Returns the length of the longest prefix that ends on a complete character
/// boundary for `spec`. Invalid byte sequences are treated as one-byte units so
/// decoding can replace them and make forward progress.
pub fn safe_prefix_len(spec: EncodingSpec, bytes: &[u8]) -> usize {
    match spec {
        EncodingSpec::Utf8 => scan_utf8(bytes),
        EncodingSpec::Gbk => scan_gbk(bytes, false),
        EncodingSpec::Gb18030 => scan_gbk(bytes, true),
        EncodingSpec::Big5 => scan_big5(bytes),
        EncodingSpec::ShiftJis => scan_shift_jis(bytes),
        EncodingSpec::EucJp => scan_euc_jp(bytes),
        EncodingSpec::Latin1 | EncodingSpec::Windows1252 => bytes.len(),
    }
}

fn scan_utf8(bytes: &[u8]) -> usize {
    let mut index = 0;
    while index < bytes.len() {
        let first = bytes[index];
        let width = match first {
            0x00..=0x7F => 1,
            0xC2..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF4 => 4,
            _ => {
                index += 1;
                continue;
            }
        };
        if index + width > bytes.len() {
            return index;
        }
        if bytes[index + 1..index + width]
            .iter()
            .all(|byte| (0x80..=0xBF).contains(byte))
        {
            index += width;
        } else {
            index += 1;
        }
    }
    bytes.len()
}

fn scan_gbk(bytes: &[u8], gb18030: bool) -> usize {
    let mut index = 0;
    while index < bytes.len() {
        let first = bytes[index];
        if first < 0x81 || first == 0xFF {
            index += 1;
            continue;
        }
        if index + 1 >= bytes.len() {
            return index;
        }
        let second = bytes[index + 1];
        if gb18030 && (0x30..=0x39).contains(&second) {
            if index + 3 >= bytes.len() {
                return index;
            }
            if (0x81..=0xFE).contains(&bytes[index + 2])
                && (0x30..=0x39).contains(&bytes[index + 3])
            {
                index += 4;
            } else {
                index += 1;
            }
            continue;
        }
        if (0x40..=0x7E).contains(&second) || (0x80..=0xFE).contains(&second) {
            index += 2;
        } else {
            index += 1;
        }
    }
    bytes.len()
}

fn scan_big5(bytes: &[u8]) -> usize {
    let mut index = 0;
    while index < bytes.len() {
        let first = bytes[index];
        if !(0x81..=0xFE).contains(&first) {
            index += 1;
            continue;
        }
        if index + 1 >= bytes.len() {
            return index;
        }
        let second = bytes[index + 1];
        if (0x40..=0x7E).contains(&second) || (0xA1..=0xFE).contains(&second) {
            index += 2;
        } else {
            index += 1;
        }
    }
    bytes.len()
}

fn scan_shift_jis(bytes: &[u8]) -> usize {
    let mut index = 0;
    while index < bytes.len() {
        let first = bytes[index];
        let lead = (0x81..=0x9F).contains(&first) || (0xE0..=0xFC).contains(&first);
        if !lead {
            index += 1;
            continue;
        }
        if index + 1 >= bytes.len() {
            return index;
        }
        let second = bytes[index + 1];
        if (0x40..=0x7E).contains(&second) || (0x80..=0xFC).contains(&second) {
            index += 2;
        } else {
            index += 1;
        }
    }
    bytes.len()
}

fn scan_euc_jp(bytes: &[u8]) -> usize {
    let mut index = 0;
    while index < bytes.len() {
        let first = bytes[index];
        match first {
            0x8E => {
                if index + 1 >= bytes.len() {
                    return index;
                }
                if (0xA1..=0xDF).contains(&bytes[index + 1]) {
                    index += 2;
                } else {
                    index += 1;
                }
            }
            0x8F => {
                if index + 2 >= bytes.len() {
                    return index;
                }
                if (0xA1..=0xFE).contains(&bytes[index + 1])
                    && (0xA1..=0xFE).contains(&bytes[index + 2])
                {
                    index += 3;
                } else {
                    index += 1;
                }
            }
            0xA1..=0xFE => {
                if index + 1 >= bytes.len() {
                    return index;
                }
                if (0xA1..=0xFE).contains(&bytes[index + 1]) {
                    index += 2;
                } else {
                    index += 1;
                }
            }
            _ => index += 1,
        }
    }
    bytes.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf8_stream_preserves_split_emoji() {
        let mut decoder = StreamDecoder::new(EncodingSpec::Utf8);
        let bytes = "a🚀b".as_bytes();
        let first = decoder.decode(&bytes[..3], false);
        assert_eq!(first, "a");
        let second = decoder.decode(&bytes[3..], true);
        assert_eq!(second, "🚀b");
    }

    #[test]
    fn gbk_stream_preserves_split_double_byte_character() {
        let mut decoder = StreamDecoder::new(EncodingSpec::Gbk);
        // "你好" in GBK: C4 E3 BA C3
        let bytes = [0xC4, 0xE3, 0xBA, 0xC3];
        assert_eq!(decoder.decode(&bytes[..1], false), "");
        assert_eq!(decoder.decode(&bytes[1..3], false), "你");
        assert_eq!(decoder.decode(&bytes[3..], true), "好");
        assert_eq!(decoder.finish(), "");
        assert_eq!(decoder.decode(b"ignored", true), "");
    }

    #[test]
    fn safe_prefix_never_splits_multibyte_sequences() {
        assert_eq!(safe_prefix_len(EncodingSpec::Utf8, &[b'a', 0xF0, 0x9F]), 1);
        assert_eq!(safe_prefix_len(EncodingSpec::Gbk, &[0xC4, 0xE3, 0xBA]), 2);
        assert_eq!(
            safe_prefix_len(EncodingSpec::ShiftJis, &[0x82, 0xA0, 0x82]),
            2
        );
        assert_eq!(
            safe_prefix_len(EncodingSpec::EucJp, &[0x8F, 0xA1, 0xB1, 0xA1]),
            3
        );
    }

    #[test]
    fn strict_encode_rejects_unmappable_and_round_trips_gbk() {
        let bytes = encode_text(EncodingSpec::Gbk, "你好").unwrap();
        assert_eq!(bytes, vec![0xC4, 0xE3, 0xBA, 0xC3]);
        assert_eq!(decode_bytes(EncodingSpec::Gbk, &bytes, true), "你好");
        assert!(encode_text(EncodingSpec::Gbk, "🚀").is_err());
        assert!(encode_text(EncodingSpec::Latin1, "é").is_ok());
        assert!(encode_text(EncodingSpec::Latin1, "你").is_err());
    }
}
