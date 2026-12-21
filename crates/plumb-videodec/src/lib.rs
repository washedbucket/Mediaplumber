//! Part of `media-framework`, which re-exports it.
#![allow(clippy::type_complexity)]

pub(crate) use plumb_av1::av1;
/// The AV1 frame headers a VA-API or Vulkan decoder is given in place of the codec's parsing.
#[cfg(all(any(windows, target_os = "linux", target_os = "freebsd"), target_pointer_width = "64"))]
#[allow(dead_code)]
use plumb_av1::dec::headers as av1headers;
pub(crate) use plumb_core::core;
pub(crate) use plumb_h264::h264dec;
pub(crate) use plumb_hevc::hevc;
pub(crate) use plumb_mkv::mkv;
pub(crate) use plumb_mp4::mp4;
/// VideoToolbox reads fewer of the fields than the Vulkan decoder does.
#[cfg(all(any(windows, target_os = "linux", target_os = "freebsd", target_os = "macos"), target_pointer_width = "64"))]
#[cfg_attr(target_os = "macos", allow(dead_code))]
mod h264dpb;
pub mod hw;
#[cfg(all(windows, target_pointer_width = "64"))]
mod mediafoundation;
#[cfg(all(any(windows, target_os = "linux"), target_pointer_width = "64"))]
mod nvdec;
#[cfg(all(any(windows, target_os = "linux"), target_pointer_width = "64"))]
mod nvenc;
#[cfg(all(any(target_os = "linux", target_os = "freebsd"), target_pointer_width = "64"))]
mod vaapi;
pub mod videodec;
#[cfg(target_os = "macos")]
mod videotoolbox;
#[cfg(all(any(windows, target_os = "linux", target_os = "freebsd", target_os = "macos"), target_pointer_width = "64"))]
#[allow(dead_code)]
mod vpxheaders;
#[cfg(all(any(windows, target_os = "linux", target_os = "freebsd"), target_pointer_width = "64"))]
mod vulkan;
#[cfg(all(any(windows, target_os = "linux", target_os = "freebsd"), target_pointer_width = "64"))]
mod vulkan_abi;
#[cfg(all(any(windows, target_os = "linux", target_os = "freebsd"), target_pointer_width = "64"))]
mod vulkan_abi2;
