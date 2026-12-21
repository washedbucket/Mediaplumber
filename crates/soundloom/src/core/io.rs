//! Byte sources: anything readable and seekable, wrapped in a `MediaSourceStream`.

use std::io::{Read, Seek, SeekFrom};

/// A readable, seekable source of media bytes.
pub trait MediaSource: Read + Seek + Send + Sync {
    fn is_seekable(&self) -> bool;
    fn byte_len(&self) -> Option<u64>;
}

impl MediaSource for std::fs::File {
    fn is_seekable(&self) -> bool {
        self.metadata().is_ok_and(|m| m.is_file())
    }
    fn byte_len(&self) -> Option<u64> {
        self.metadata().ok().map(|m| m.len())
    }
}

impl<T: AsRef<[u8]> + Send + Sync> MediaSource for std::io::Cursor<T> {
    fn is_seekable(&self) -> bool {
        true
    }
    fn byte_len(&self) -> Option<u64> {
        Some(self.get_ref().as_ref().len() as u64)
    }
}

/// A byte stream over a media source.
#[derive(Clone, Copy, Debug)]
pub struct MediaSourceStreamOptions {
    pub buffer_len: usize,
}

impl Default for MediaSourceStreamOptions {
    fn default() -> Self {
        MediaSourceStreamOptions { buffer_len: 64 * 1024 }
    }
}

pub struct MediaSourceStream {
    inner: Box<dyn MediaSource>,
}

impl MediaSourceStream {
    pub fn new(source: Box<dyn MediaSource>, _options: MediaSourceStreamOptions) -> MediaSourceStream {
        MediaSourceStream { inner: source }
    }

    pub fn is_seekable(&self) -> bool {
        self.inner.is_seekable()
    }

    pub fn byte_len(&self) -> Option<u64> {
        self.inner.byte_len()
    }

    pub fn into_inner(self) -> Box<dyn MediaSource> {
        self.inner
    }

    /// Reads everything from the current position.
    pub(crate) fn read_all(&mut self) -> std::io::Result<Vec<u8>> {
        let mut out = Vec::new();
        self.inner.read_to_end(&mut out)?;
        Ok(out)
    }
}

impl Read for MediaSourceStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.inner.read(buf)
    }
}

impl Seek for MediaSourceStream {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        self.inner.seek(pos)
    }
}
