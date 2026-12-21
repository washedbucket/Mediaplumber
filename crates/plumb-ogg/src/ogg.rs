//! Ogg (RFC 3533): the page container that carries Opus, Vorbis, FLAC and Speex. Pages are checked against their CRC,
//! packets are put back together across page boundaries, and each logical stream keeps its own serial number.

use crate::core::{MediaError, Result};

fn err(s: &str) -> MediaError {
    MediaError::Format(format!("Ogg: {s}"))
}

const CONTINUED: u8 = 1;
const FIRST: u8 = 2;
const LAST: u8 = 4;

fn crc_table() -> &'static [u32; 256] {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        let mut t = [0u32; 256];
        for (i, v) in t.iter_mut().enumerate() {
            let mut r = (i as u32) << 24;
            for _ in 0..8 {
                r = if r & 0x8000_0000 != 0 { (r << 1) ^ 0x04c1_1db7 } else { r << 1 };
            }
            *v = r;
        }
        t
    })
}

fn crc(data: &[u8]) -> u32 {
    let t = crc_table();
    data.iter().fold(0u32, |c, b| (c << 8) ^ t[((c >> 24) as u8 ^ b) as usize])
}

#[derive(Debug, Clone, PartialEq)]
pub struct Packet {
    pub serial: u32,
    /// Granule position of the page this packet ends on, or -1 when a later packet on the same page ends it.
    pub granule: i64,
    /// First packet of its logical stream.
    pub first: bool,
    /// Last packet of its logical stream.
    pub last: bool,
    pub data: Vec<u8>,
}

/// Every complete packet in the file, in order. Pages with a bad CRC are skipped, the way players resynchronise.
pub fn read(data: &[u8]) -> Result<Vec<Packet>> {
    let mut out = Vec::new();
    let mut partial: std::collections::HashMap<u32, (Vec<u8>, bool)> = Default::default();
    let mut at = 0;
    let mut pages = 0;
    while at + 27 <= data.len() {
        if &data[at..at + 4] != b"OggS" {
            match data[at + 1..].windows(4).position(|w| w == b"OggS") {
                Some(p) => {
                    at += 1 + p;
                    continue;
                }
                None => break,
            }
        }
        let h = &data[at..];
        let flags = h[5];
        let granule = i64::from_le_bytes(h[6..14].try_into().unwrap());
        let serial = u32::from_le_bytes(h[14..18].try_into().unwrap());
        let stored = u32::from_le_bytes(h[22..26].try_into().unwrap());
        let segments = h[26] as usize;
        if h.len() < 27 + segments {
            break;
        }
        let laces = &h[27..27 + segments];
        let body_len: usize = laces.iter().map(|l| *l as usize).sum();
        let size = 27 + segments + body_len;
        if h.len() < size {
            break;
        }
        let mut page = h[..size].to_vec();
        page[22..26].fill(0);
        if crc(&page) != stored {
            at += 1;
            continue;
        }
        pages += 1;
        let entry = partial.entry(serial).or_insert_with(|| (Vec::new(), flags & FIRST != 0));
        if flags & CONTINUED == 0 && !entry.0.is_empty() {
            entry.0.clear();
        }
        let body = &h[27 + segments..size];
        let ends: Vec<usize> = laces.iter().enumerate().filter(|(_, l)| **l < 255).map(|(i, _)| i).collect();
        let mut off = 0;
        for (i, lace) in laces.iter().enumerate() {
            let len = *lace as usize;
            entry.0.extend_from_slice(&body[off..off + len]);
            off += len;
            if len < 255 {
                let is_last_end = ends.last() == Some(&i);
                out.push(Packet {
                    serial,
                    granule: if is_last_end { granule } else { -1 },
                    first: std::mem::replace(&mut entry.1, false),
                    last: is_last_end && flags & LAST != 0,
                    data: std::mem::take(&mut entry.0),
                });
            }
        }
        at += size;
    }
    if pages == 0 {
        return Err(err("no pages found"));
    }
    Ok(out)
}

/// Builds one logical stream page by page.
pub struct Writer {
    serial: u32,
    sequence: u32,
    out: Vec<u8>,
    laces: Vec<u8>,
    body: Vec<u8>,
    granule: i64,
    continued: bool,
    started: bool,
}

impl Writer {
    pub fn new(serial: u32) -> Self {
        Self {
            serial,
            sequence: 0,
            out: Vec::new(),
            laces: Vec::new(),
            body: Vec::new(),
            granule: -1,
            continued: false,
            started: false,
        }
    }

    fn emit(&mut self, last: bool) {
        let mut flags = 0;
        if self.continued {
            flags |= CONTINUED;
        }
        if !self.started {
            flags |= FIRST;
            self.started = true;
        }
        if last {
            flags |= LAST;
        }
        let mut page = Vec::with_capacity(27 + self.laces.len() + self.body.len());
        page.extend_from_slice(b"OggS");
        page.push(0);
        page.push(flags);
        page.extend_from_slice(&self.granule.to_le_bytes());
        page.extend_from_slice(&self.serial.to_le_bytes());
        page.extend_from_slice(&self.sequence.to_le_bytes());
        page.extend_from_slice(&[0; 4]);
        page.push(self.laces.len() as u8);
        page.extend_from_slice(&self.laces);
        page.extend_from_slice(&self.body);
        let c = crc(&page);
        page[22..26].copy_from_slice(&c.to_le_bytes());
        self.out.extend_from_slice(&page);
        self.sequence += 1;
        self.laces.clear();
        self.body.clear();
        self.granule = -1;
        self.continued = false;
    }

    /// Adds a packet whose last sample sits at `granule`. `flush` closes the page right after it, which headers need.
    pub fn packet(&mut self, data: &[u8], granule: i64, flush: bool) {
        let mut rest = data;
        loop {
            if self.laces.len() == 255 {
                self.emit(false);
                self.continued = true;
            }
            let n = rest.len().min(255);
            self.laces.push(n as u8);
            self.body.extend_from_slice(&rest[..n]);
            rest = &rest[n..];
            if n < 255 {
                break;
            }
        }
        self.granule = granule;
        if flush || self.body.len() >= 4096 {
            self.emit(false);
        }
    }

    /// Writes the last page with the end-of-stream flag and returns the bytes.
    pub fn finish(mut self) -> Vec<u8> {
        if self.laces.is_empty() {
            // Nothing is waiting: an empty page carries the end-of-stream flag.
            self.granule = self.last_granule();
        }
        self.emit(true);
        self.out
    }

    fn last_granule(&self) -> i64 {
        let mut at = 0;
        let mut g = 0;
        while at + 27 <= self.out.len() {
            g = i64::from_le_bytes(self.out[at + 6..at + 14].try_into().unwrap());
            let segs = self.out[at + 26] as usize;
            let body: usize = self.out[at + 27..at + 27 + segs].iter().map(|l| *l as usize).sum();
            at += 27 + segs + body;
        }
        g
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packets_cross_pages() {
        let mut w = Writer::new(7);
        let big: Vec<u8> = (0..70_000u32).map(|i| (i % 251) as u8).collect();
        w.packet(b"head", 0, true);
        w.packet(&big, 100, false);
        w.packet(&[], 200, false);
        w.packet(&[9; 255], 300, false);
        let file = w.finish();
        let p = read(&file).unwrap();
        assert_eq!(p.len(), 4);
        assert!(p[0].first && !p[1].first);
        assert_eq!(p[1].data, big);
        assert!(p[2].data.is_empty());
        assert_eq!(p[3].data, vec![9; 255]);
        assert_eq!(p[3].granule, 300);
        assert!(p[3].last);
    }

    #[test]
    fn bad_crc_page_is_skipped() {
        let mut w = Writer::new(1);
        w.packet(b"a", 1, true);
        w.packet(b"b", 2, true);
        let mut file = w.finish();
        file[28] ^= 0xff;
        let p = read(&file).unwrap();
        assert_eq!(p.iter().map(|p| p.data.clone()).collect::<Vec<_>>(), vec![b"b".to_vec()]);
    }
}
