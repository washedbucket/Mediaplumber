//! Tag parsers shared by the format readers: ID3v2 (2.2, 2.3, 2.4) and Vorbis comments.

use crate::core::meta::Tag;

fn tag(key: &str, value: String) -> Option<Tag> {
    let value = value.trim_matches(|c: char| c == '\0' || c.is_whitespace()).to_string();
    (!value.is_empty()).then(|| Tag { key: key.to_string(), value })
}

fn syncsafe(b: &[u8]) -> usize {
    b.iter().take(4).fold(0, |v, &x| v << 7 | (x & 0x7f) as usize)
}

/// Text in an ID3v2 encoding: 0 Latin-1, 1 UTF-16 with a byte order mark, 2 UTF-16BE, 3 UTF-8.
fn text(enc: u8, b: &[u8]) -> String {
    match enc {
        1 | 2 => {
            let (little, b) = match b {
                [0xff, 0xfe, rest @ ..] => (true, rest),
                [0xfe, 0xff, rest @ ..] => (false, rest),
                _ => (enc == 1, b),
            };
            let units: Vec<u16> = b
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| if little { u16::from_le_bytes([c[0], c[1]]) } else { u16::from_be_bytes([c[0], c[1]]) })
                .collect();
            String::from_utf16_lossy(&units)
        }
        3 => String::from_utf8_lossy(b).into_owned(),
        _ => b.iter().map(|&c| c as char).collect(),
    }
}

/// The index just past the first terminator of an encoding (one zero byte, or two for UTF-16).
fn terminator(enc: u8, b: &[u8]) -> usize {
    if matches!(enc, 1 | 2) {
        (0..b.len().saturating_sub(1)).step_by(2).find(|&i| b[i] == 0 && b[i + 1] == 0).map_or(b.len(), |i| i + 2)
    } else {
        b.iter().position(|&c| c == 0).map_or(b.len(), |i| i + 1)
    }
}

fn id3_key(id: &str) -> Option<&'static str> {
    Some(match id {
        "TIT2" | "TT2" => "TITLE",
        "TPE1" | "TP1" => "ARTIST",
        "TALB" | "TAL" => "ALBUM",
        "TPE2" | "TP2" => "ALBUMARTIST",
        "TRCK" | "TRK" => "TRACKNUMBER",
        "TPOS" | "TPA" => "DISCNUMBER",
        "TYER" | "TYE" | "TDRC" => "DATE",
        "TCON" | "TCO" => "GENRE",
        "TCOM" | "TCM" => "COMPOSER",
        "COMM" | "COM" => "COMMENT",
        _ => return None,
    })
}

/// The tags of an ID3v2 block at the start of `d`. Current limit: unsynchronisation is not undone and embedded pictures,
/// lyrics and chapter frames are skipped; upgrade when such frames matter.
pub(crate) fn id3v2(d: &[u8]) -> Vec<Tag> {
    let mut out = Vec::new();
    if d.len() < 10 || &d[..3] != b"ID3" {
        return out;
    }
    let (version, size) = (d[3], syncsafe(&d[6..10]));
    let body = &d[10..(10 + size).min(d.len())];
    let id_len = if version == 2 { 3 } else { 4 };
    let head = if version == 2 { 6 } else { 10 };
    let mut at = 0;
    while at + head <= body.len() && body[at] != 0 {
        let id = String::from_utf8_lossy(&body[at..at + id_len]).into_owned();
        let len = match version {
            2 => (body[at + 3] as usize) << 16 | (body[at + 4] as usize) << 8 | body[at + 5] as usize,
            4 => syncsafe(&body[at + 4..at + 8]),
            _ => u32::from_be_bytes([body[at + 4], body[at + 5], body[at + 6], body[at + 7]]) as usize,
        };
        let Some(frame) = body.get(at + head..at + head + len) else { break };
        at += head + len;
        let Some((&enc, rest)) = frame.split_first() else { continue };
        if id == "TXXX" || id == "TXX" {
            let split = terminator(enc, rest);
            let key = text(enc, &rest[..split]);
            out.extend(tag(&key.trim_matches('\0').to_ascii_uppercase(), text(enc, &rest[split..])));
        } else if id == "COMM" || id == "COM" {
            let rest = rest.get(3..).unwrap_or_default();
            let split = terminator(enc, rest);
            out.extend(tag("COMMENT", text(enc, &rest[split..])));
        } else if let Some(key) = id3_key(&id).filter(|_| id.starts_with('T')) {
            // Several values are separated by a zero.
            for part in text(enc, rest).split('\0') {
                out.extend(tag(key, part.to_string()));
            }
        }
    }
    out
}

/// The comments of a Vorbis comment block (also the body of a FLAC `VORBIS_COMMENT` block): length-prefixed
/// `KEY=value` strings after the vendor string.
pub(crate) fn vorbis_comment(d: &[u8]) -> Vec<Tag> {
    let u32le = |at: usize| d.get(at..at + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()) as usize);
    let mut out = Vec::new();
    let Some(vendor) = u32le(0) else { return out };
    let Some(count) = u32le(4 + vendor) else { return out };
    let mut at = 8 + vendor;
    for _ in 0..count {
        let Some(len) = u32le(at) else { break };
        let Some(item) = d.get(at + 4..at + 4 + len) else { break };
        at += 4 + len;
        let s = String::from_utf8_lossy(item);
        if let Some((k, v)) = s.split_once('=') {
            out.extend(tag(&k.to_ascii_uppercase(), v.to_string()));
        }
    }
    out
}
