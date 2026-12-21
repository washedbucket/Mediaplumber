//! Crate root. Re-exports the public decoder, encoder and multistream types and the `OPUS_*` constants.

pub(crate) mod celt;
pub mod encoder;
pub mod multistream;
pub mod opus;
pub(crate) mod rc;
pub(crate) mod silk;

pub use encoder::OpusEncoder;
pub use multistream::{OpusMSDecoder, OpusMSEncoder};
pub use opus::{OPUS_APPLICATION_AUDIO, OPUS_OK, OpusDecoder};
