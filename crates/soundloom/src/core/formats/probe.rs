//! Picks a format reader for a byte stream by its leading bytes, helped by a file extension or MIME type.

use crate::core::errors::{Error, Result};
use crate::core::formats::{FormatOptions, FormatReader};
use crate::core::io::MediaSourceStream;
use crate::core::meta::MetadataOptions;

/// Hints about a stream's format.
#[derive(Clone, Debug, Default)]
pub struct Hint {
    extension: Option<String>,
    mime_type: Option<String>,
}

impl Hint {
    pub fn new() -> Hint {
        Hint::default()
    }

    pub fn with_extension(&mut self, extension: &str) -> &mut Self {
        self.extension = Some(extension.to_ascii_lowercase());
        self
    }

    pub fn mime_type(&mut self, mime_type: &str) -> &mut Self {
        self.mime_type = Some(mime_type.to_ascii_lowercase());
        self
    }
}

type Open = fn(Vec<u8>) -> Result<Box<dyn FormatReader>>;

/// A format the probe can recognize.
struct Candidate {
    /// Whether the data starts like this format.
    sniff: fn(&[u8]) -> bool,
    extensions: &'static [&'static str],
    open: Open,
}

/// Finds and opens the right reader for a stream.
pub struct Probe {
    candidates: &'static [Candidate],
}

impl Probe {
    pub(crate) const fn builtin() -> Probe {
        Probe {
            candidates: &[
                Candidate {
                    sniff: crate::impls::wav::sniff,
                    extensions: &["wav", "wave"],
                    open: crate::impls::wav::open,
                },
                Candidate {
                    sniff: crate::impls::aiff::sniff,
                    extensions: &["aiff", "aif", "aifc"],
                    open: crate::impls::aiff::open,
                },
                Candidate { sniff: crate::impls::caf::sniff, extensions: &["caf"], open: crate::impls::caf::open },
                Candidate { sniff: crate::impls::flac::sniff, extensions: &["flac"], open: crate::impls::flac::open },
                Candidate {
                    sniff: crate::impls::mkv::sniff,
                    extensions: &["mkv", "mka", "webm"],
                    open: crate::impls::mkv::open,
                },
                Candidate {
                    sniff: crate::impls::ogg::sniff,
                    extensions: &["ogg", "oga"],
                    open: crate::impls::ogg::open,
                },
                Candidate {
                    sniff: crate::impls::mp4::sniff,
                    extensions: &["m4a", "mp4", "m4b", "mov", "m4r"],
                    open: crate::impls::mp4::open,
                },
                Candidate { sniff: crate::impls::adts::sniff, extensions: &["aac"], open: crate::impls::adts::open },
                Candidate {
                    sniff: crate::impls::mp3::sniff,
                    extensions: &["mp3", "mp2", "mp1", "mpa"],
                    open: crate::impls::mp3::open,
                },
            ],
        }
    }

    pub fn probe(
        &self,
        hint: &Hint,
        mut mss: MediaSourceStream,
        _format_options: FormatOptions,
        _metadata_options: MetadataOptions,
    ) -> Result<Box<dyn FormatReader>> {
        // Current limit: the whole stream is read into memory, upgrade to streaming reads for files larger than RAM.
        let data = mss.read_all()?;
        if let Some(c) = self.candidates.iter().find(|c| (c.sniff)(&data)) {
            return (c.open)(data);
        }
        let ext = hint.extension.as_deref().unwrap_or_default();
        if let Some(c) = self.candidates.iter().find(|c| c.extensions.contains(&ext)) {
            return (c.open)(data);
        }
        Err(Error::Unsupported("core (probe): no suitable format reader found"))
    }
}
