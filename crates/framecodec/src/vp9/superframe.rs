//! Splits a packet with a trailing superframe index into its frames.

use super::bits::invalid;
use crate::error::CodecResult;

pub struct SuperframeIndex {
    pub frame_count: usize,
    pub frame_sizes: Vec<usize>,
    pub bytes_per_size: usize,
    pub index_size: usize,
}

impl SuperframeIndex {
    pub fn parse(data: &[u8]) -> CodecResult<Option<Self>> {
        let Some(&marker) = data.last() else { return Ok(None) };
        if marker & 0xE0 != 0xC0 {
            return Ok(None);
        }
        let frame_count = usize::from(marker & 7) + 1;
        let bytes_per_size = usize::from((marker >> 3) & 3) + 1;
        let index_size = 2 + frame_count * bytes_per_size;
        if data.len() < index_size || data[data.len() - index_size] != marker {
            return Ok(None);
        }
        let frame_sizes: Vec<usize> = data[data.len() - index_size + 1..data.len() - 1]
            .chunks_exact(bytes_per_size)
            .map(|bytes| bytes.iter().rev().fold(0, |size, &b| size << 8 | usize::from(b)))
            .collect();
        Ok(Some(Self { frame_count, frame_sizes, bytes_per_size, index_size }))
    }

    #[must_use]
    pub fn total_frame_size(&self) -> usize {
        self.frame_sizes.iter().sum()
    }
}

pub struct Superframe {
    pub frames: Vec<Vec<u8>>,
}

impl Superframe {
    pub fn parse(data: &[u8]) -> CodecResult<Self> {
        let Some(index) = SuperframeIndex::parse(data)? else {
            return Ok(Self { frames: vec![data.to_vec()] });
        };
        let mut rest = &data[..data.len() - index.index_size];
        let mut frames = Vec::with_capacity(index.frame_count);
        for size in index.frame_sizes {
            if size == 0 || size > rest.len() {
                return Err(invalid("superframe index does not match the packet"));
            }
            let (frame, tail) = rest.split_at(size);
            frames.push(frame.to_vec());
            rest = tail;
        }
        Ok(Self { frames })
    }

    #[must_use]
    pub fn is_superframe(&self) -> bool {
        self.frames.len() > 1
    }

    #[must_use]
    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    pub fn iter(&self) -> impl Iterator<Item = &[u8]> {
        self.frames.iter().map(Vec::as_slice)
    }
}
