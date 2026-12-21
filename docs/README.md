# Mediaplumber

A multimedia framework in pure Rust: containers, audio and video codecs, processors, a command line tool and a transcoding API.

The source is the documentation: every file starts with a comment that says what it does, and the details are in the comments next to the code. Setup and build commands are in the [repository README](../README.md).

The whole media stack lives in `crates/`: the `plumb-*` crates, Opus (`ropus`), AAC encoding (`aacraft`), audio decoding (`soundloom`), video decoders (`framecodec`) and the core media types (`framecore`).
