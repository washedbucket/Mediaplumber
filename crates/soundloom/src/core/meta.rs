//! Metadata options and the `Tag` the readers fill from ID3v2, Vorbis comments, MP4 `ilst` and WAV `LIST INFO`.

#[derive(Clone, Copy, Debug, Default)]
pub struct MetadataOptions {
    pub limit_metadata_bytes: Limit,
    pub limit_visual_bytes: Limit,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Limit {
    None,
    #[default]
    Default,
    Maximum(usize),
}

/// One tag read from a file. Keys are upper-case Vorbis-comment names (`TITLE`, `ARTIST`, `ALBUM`, `ALBUMARTIST`,
/// `DATE`, `GENRE`, `TRACKNUMBER`, `DISCNUMBER`, `COMPOSER`, `COMMENT`); other keys keep the file's own name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tag {
    pub key: String,
    pub value: String,
}
