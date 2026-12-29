//! The text encoding of WinImage's list (`.wil`) and batch (`.bwz`) files.
//!
//! WinImage writes these files in the Windows ANSI code page and never as UTF-8. Reading:
//! - text with a UTF-8 byte order mark is UTF-8; when the rest is not valid UTF-8 the mark
//!   is dropped and the rest read as ANSI (saved back as ANSI, without the mark);
//! - plain ASCII is ANSI;
//! - other text is ANSI when the ANSI code page is a double-byte one (932, 936, 949, 950)
//!   and the bytes are valid in it, since many such ANSI strings are valid UTF-8 too; else
//!   valid UTF-8 (a hand-edited file) is UTF-8, and anything else is ANSI.
//!
//! "ANSI" is the system's ANSI code page on Windows, and CP-1252 elsewhere or when the
//! ANSI code page is UTF-8 (65001), so that bytes that are not UTF-8 still read and save
//! back unchanged. A file is written back in the encoding it came in. A new file is ANSI
//! when every character fits, else UTF-8 without a byte order mark: WinImage refuses a list
//! that starts with one and drops the first section of such a batch file, while plain UTF-8
//! still opens there (only the characters ANSI lacks show wrong). Valid UTF-8 reads back as
//! UTF-8, except on a double-byte code page where it is also valid ANSI.

use serde::{Deserialize, Serialize};

/// How a list or batch file's text is (or will be) stored.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextEncoding {
    /// The Windows ANSI code page (CP-1252 on other systems). Plain ASCII counts as this.
    /// Text that does not fit is written as UTF-8 without a byte order mark.
    #[default]
    Ansi,
    /// UTF-8 without a byte order mark.
    Utf8,
    /// UTF-8 with a byte order mark (only kept for files that came with one).
    Utf8Bom,
}

const BOM: &[u8] = b"\xEF\xBB\xBF";

/// The code page "ANSI" means here: the system's ANSI code page on Windows, 1252 elsewhere.
fn acp() -> u32 {
    #[cfg(windows)]
    {
        win::acp()
    }
    #[cfg(not(windows))]
    {
        1252
    }
}

/// Decode file text, and say how it was stored.
pub(crate) fn decode(bytes: &[u8]) -> (String, TextEncoding) {
    decode_in(acp(), bytes)
}

/// [`decode`] with `cp` as the ANSI code page.
fn decode_in(cp: u32, bytes: &[u8]) -> (String, TextEncoding) {
    if let Some(rest) = bytes.strip_prefix(BOM) {
        return match std::str::from_utf8(rest) {
            Ok(s) => (s.to_string(), TextEncoding::Utf8Bom),
            // Not UTF-8 after all: the rest is ANSI (the mark is not text).
            Err(_) => (ansi_decode(cp, rest), TextEncoding::Ansi),
        };
    }
    if bytes.is_ascii() {
        // Valid in every encoding: ANSI, so that new text added later is ANSI too.
        return (
            String::from_utf8_lossy(bytes).into_owned(),
            TextEncoding::Ansi,
        );
    }
    if is_dbcs(cp)
        && let Some(s) = ansi_decode_strict(cp, bytes)
    {
        return (s, TextEncoding::Ansi);
    }
    match std::str::from_utf8(bytes) {
        Ok(s) => (s.to_string(), TextEncoding::Utf8),
        Err(_) => (ansi_decode(cp, bytes), TextEncoding::Ansi),
    }
}

/// The double-byte ANSI code pages: Japanese, simplified Chinese, Korean, traditional
/// Chinese.
fn is_dbcs(cp: u32) -> bool {
    matches!(cp, 932 | 936 | 949 | 950)
}

/// Encode text as `encoding` gives; ANSI text with a character the code page lacks is
/// written as UTF-8 (without a byte order mark) instead.
pub(crate) fn encode(text: &str, encoding: TextEncoding) -> Vec<u8> {
    encode_as(text, encoding).0
}

/// [`encode`], and the encoding the bytes are in (`Utf8` for ANSI text that did not fit).
pub(crate) fn encode_as(text: &str, encoding: TextEncoding) -> (Vec<u8>, TextEncoding) {
    encode_in(acp(), text, encoding)
}

fn encode_in(cp: u32, text: &str, encoding: TextEncoding) -> (Vec<u8>, TextEncoding) {
    let utf8 = || (text.as_bytes().to_vec(), TextEncoding::Utf8);
    match encoding {
        TextEncoding::Ansi => ansi_encode(cp, text)
            .map(|b| (b, TextEncoding::Ansi))
            .unwrap_or_else(utf8),
        TextEncoding::Utf8 => utf8(),
        TextEncoding::Utf8Bom => ([BOM, text.as_bytes()].concat(), TextEncoding::Utf8Bom),
    }
}

/// `text` in the ANSI code page, or `None` when a character does not fit.
pub(crate) fn encode_ansi(text: &str) -> Option<Vec<u8>> {
    ansi_encode(acp(), text)
}

/// A ZIP member name: UTF-8 when the entry says so (general purpose flag bit 11), else
/// read like list text (ANSI, or UTF-8 when it is that and not double-byte ANSI).
pub(crate) fn decode_name(raw: &[u8], utf8_flag: bool) -> String {
    if utf8_flag {
        String::from_utf8_lossy(raw).into_owned()
    } else {
        decode(raw).0
    }
}

/// CP-1252 characters for the bytes 0x80 to 0x9F. The five bytes CP-1252 leaves undefined
/// keep their C1 code point (as Windows does), so every byte decodes and encodes back.
const CP1252_HIGH: [char; 32] = [
    '\u{20AC}', '\u{0081}', '\u{201A}', '\u{0192}', '\u{201E}', '\u{2026}', '\u{2020}', '\u{2021}',
    '\u{02C6}', '\u{2030}', '\u{0160}', '\u{2039}', '\u{0152}', '\u{008D}', '\u{017D}', '\u{008F}',
    '\u{0090}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}', '\u{2022}', '\u{2013}', '\u{2014}',
    '\u{02DC}', '\u{2122}', '\u{0161}', '\u{203A}', '\u{0153}', '\u{009D}', '\u{017E}', '\u{0178}',
];

pub(crate) fn cp1252_decode(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|&b| match b {
            0x80..=0x9F => CP1252_HIGH[(b - 0x80) as usize],
            _ => b as char,
        })
        .collect()
}

/// `None` when a character is not in CP-1252.
pub(crate) fn cp1252_encode(text: &str) -> Option<Vec<u8>> {
    text.chars()
        .map(|c| match c as u32 {
            0..=0x7F | 0xA0..=0xFF => Some(c as u8),
            _ => CP1252_HIGH
                .iter()
                .position(|&h| h == c)
                .map(|i| 0x80 + i as u8),
        })
        .collect()
}

/// Bytes in the ANSI code page `cp` (CP-1252 off Windows, and for code page 65001: the
/// bytes come here only when they are not valid UTF-8).
fn ansi_decode(cp: u32, bytes: &[u8]) -> String {
    #[cfg(windows)]
    if cp != CP_UTF8 {
        return win::decode(cp, bytes);
    }
    let _ = cp;
    cp1252_decode(bytes)
}

/// [`ansi_decode`], or `None` when the bytes are not valid in the code page.
fn ansi_decode_strict(cp: u32, bytes: &[u8]) -> Option<String> {
    #[cfg(windows)]
    if cp != CP_UTF8 {
        return win::decode_strict(cp, bytes);
    }
    let _ = cp;
    Some(cp1252_decode(bytes))
}

/// Text in the ANSI code page `cp`, or `None` when a character does not fit.
fn ansi_encode(cp: u32, text: &str) -> Option<Vec<u8>> {
    if text.is_ascii() {
        return Some(text.as_bytes().to_vec());
    }
    #[cfg(windows)]
    if cp != CP_UTF8 {
        return win::encode(cp, text);
    }
    let _ = cp;
    cp1252_encode(text)
}

// Off Windows only the tests use it.
#[cfg_attr(not(windows), allow(dead_code))]
const CP_UTF8: u32 = 65001;

#[cfg(windows)]
mod win {
    use windows_sys::Win32::Globalization::{
        GetACP, MB_ERR_INVALID_CHARS, MultiByteToWideChar, WC_NO_BEST_FIT_CHARS,
        WideCharToMultiByte,
    };

    pub(super) fn acp() -> u32 {
        // SAFETY: no arguments; returns the process's ANSI code page.
        unsafe { GetACP() }
    }

    /// Bytes in code page `cp` (not 65001); what does not decode becomes the code page's
    /// default character.
    pub(super) fn decode(cp: u32, bytes: &[u8]) -> String {
        to_wide(cp, bytes, 0).unwrap_or_else(|| super::cp1252_decode(bytes))
    }

    /// Bytes in code page `cp` (not 65001), or `None` when they are not valid in it.
    pub(super) fn decode_strict(cp: u32, bytes: &[u8]) -> Option<String> {
        to_wide(cp, bytes, MB_ERR_INVALID_CHARS)
    }

    fn to_wide(cp: u32, bytes: &[u8], flags: u32) -> Option<String> {
        if bytes.is_empty() {
            return Some(String::new());
        }
        let len = i32::try_from(bytes.len()).ok()?;
        // SAFETY: the input pointer and length describe `bytes`; the first call only
        // measures, the second writes at most `n` UTF-16 units into `wide`.
        unsafe {
            let n = MultiByteToWideChar(cp, flags, bytes.as_ptr(), len, std::ptr::null_mut(), 0);
            if n <= 0 {
                return None;
            }
            let mut wide = vec![0u16; n as usize];
            let got = MultiByteToWideChar(cp, flags, bytes.as_ptr(), len, wide.as_mut_ptr(), n);
            if got <= 0 {
                return None;
            }
            wide.truncate(got as usize);
            Some(String::from_utf16_lossy(&wide))
        }
    }

    /// Text in code page `cp` (not 65001), or `None` when a character is not in it.
    pub(super) fn encode(cp: u32, text: &str) -> Option<Vec<u8>> {
        if text.is_ascii() {
            return Some(text.as_bytes().to_vec());
        }
        let wide: Vec<u16> = text.encode_utf16().collect();
        let len = i32::try_from(wide.len()).ok()?;
        let mut used_default = 0;
        // SAFETY: the input pointer and length describe `wide`; the first call only
        // measures, the second writes at most `n` bytes into `out`.
        let out = unsafe {
            let n = WideCharToMultiByte(
                cp,
                WC_NO_BEST_FIT_CHARS,
                wide.as_ptr(),
                len,
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
                &mut used_default,
            );
            if n <= 0 || used_default != 0 {
                return None;
            }
            let mut out = vec![0u8; n as usize];
            let got = WideCharToMultiByte(
                cp,
                WC_NO_BEST_FIT_CHARS,
                wide.as_ptr(),
                len,
                out.as_mut_ptr(),
                n,
                std::ptr::null(),
                &mut used_default,
            );
            if got <= 0 || used_default != 0 {
                return None;
            }
            out.truncate(got as usize);
            out
        };
        // Only text that reads back the same counts as fitting.
        (decode(cp, &out) == text).then_some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cp1252_every_byte_round_trips() {
        let all: Vec<u8> = (0..=255).collect();
        let text = cp1252_decode(&all);
        assert_eq!(text.chars().count(), 256);
        assert_eq!(cp1252_encode(&text).unwrap(), all);
        assert_eq!(cp1252_decode(b"\xC9\x92\x80\x8C"), "É’€Œ");
        assert_eq!(cp1252_encode("DONNÉES’").unwrap(), b"DONN\xC9ES\x92");
        assert_eq!(cp1252_encode("Диск"), None);
    }

    #[test]
    fn decoding_and_encoding() {
        assert_eq!(decode(b"abc"), ("abc".into(), TextEncoding::Ansi));
        assert_eq!(
            decode(b"\xEF\xBB\xBFabc"),
            ("abc".into(), TextEncoding::Utf8Bom)
        );
        assert_eq!(encode("abc", TextEncoding::Utf8Bom), b"\xEF\xBB\xBFabc");
        assert_eq!(encode("é", TextEncoding::Utf8), "é".as_bytes());
        // Never lost: what ANSI cannot hold is written as UTF-8, without a BOM (WinImage
        // cannot read a list or batch file that starts with one).
        let rare = "\u{1F4BE} disk";
        assert_eq!(
            encode_as(rare, TextEncoding::Ansi),
            (rare.as_bytes().to_vec(), TextEncoding::Utf8)
        );
        assert_eq!(decode(rare.as_bytes()), (rare.into(), TextEncoding::Utf8));
    }

    #[test]
    fn single_byte_code_pages() {
        for cp in [1252, CP_UTF8] {
            assert_eq!(
                decode_in(cp, "é".as_bytes()),
                ("é".into(), TextEncoding::Utf8)
            );
            // ANSI text reads back as it was written, also when the ANSI code page is
            // UTF-8: bytes that are not UTF-8 are CP-1252 then.
            let (text, enc) = decode_in(cp, b"DONN\xC9ES");
            assert_eq!((text.as_str(), enc), ("DONNÉES", TextEncoding::Ansi));
            assert_eq!(encode_in(cp, &text, enc).0, b"DONN\xC9ES");
            // A BOM followed by text that is not UTF-8: the BOM goes, the rest is ANSI.
            let (text, enc) = decode_in(cp, b"\xEF\xBB\xBF[General]\r\nCaf\xE9");
            assert_eq!(
                (text.as_str(), enc),
                ("[General]\r\nCafé", TextEncoding::Ansi)
            );
            assert_eq!(encode_in(cp, &text, enc).0, b"[General]\r\nCaf\xE9");
            assert_eq!(
                encode_in(cp, "\u{414}", TextEncoding::Ansi),
                ("\u{414}".as_bytes().to_vec(), TextEncoding::Utf8)
            );
        }
    }

    /// GBK and Korean ANSI text that happens to be valid UTF-8 too is ANSI on such systems.
    #[cfg(windows)]
    #[test]
    fn double_byte_code_pages() {
        let gbk = b"D:\\\xCF\xB5\xCD\xB3\\DISK1.IMA"; // D:\系统\DISK1.IMA
        assert!(std::str::from_utf8(gbk).is_ok());
        assert_eq!(
            decode_in(936, gbk),
            ("D:\\系统\\DISK1.IMA".into(), TextEncoding::Ansi)
        );
        assert_eq!(decode_in(1252, gbk).1, TextEncoding::Utf8);
        assert_eq!(
            encode_in(936, "D:\\系统\\DISK1.IMA", TextEncoding::Ansi).0,
            gbk
        );
        // UTF-8 that is not valid GBK stays UTF-8: '中' (E4 B8 AD) ends in a lone lead byte.
        assert_eq!(
            decode_in(936, "中".as_bytes()),
            ("中".into(), TextEncoding::Utf8)
        );
        // Korean: '가' in CP-949 is B0 A1, which is not UTF-8; '중' read as UTF-8 is not
        // valid CP-949 either.
        assert_eq!(
            decode_in(949, b"\xB0\xA1"),
            ("가".into(), TextEncoding::Ansi)
        );
    }
}
