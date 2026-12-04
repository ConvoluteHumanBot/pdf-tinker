//! Raster images written into PDF documents: JPEG images embedded as they
//! are (shared by visible signatures and appended pages) and, for appending
//! images as pages, what downsampling needs: decoding PNG (own decoder) and
//! JPEG (`zune-jpeg`), resampling, and encoding JPEG (own baseline encoder)
//! and Flate (`miniz_oxide`).

#[cfg(feature = "append")]
pub(crate) mod encode;
mod exif;
pub(crate) mod jpeg;
#[cfg(feature = "append")]
pub(crate) mod png;
#[cfg(feature = "append")]
pub(crate) mod resample;

#[cfg(feature = "sign")]
pub use jpeg::JpegImage;

/// Decoded 8-bit samples, interleaved, row by row from the top.
#[cfg(feature = "append")]
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Pixels {
    pub(crate) width: usize,
    pub(crate) height: usize,
    /// 1 (gray), 3 (RGB) or 4 (CMYK).
    pub(crate) channels: usize,
    pub(crate) data: Vec<u8>,
    /// One 8-bit opacity sample per pixel, when the image has transparency.
    pub(crate) alpha: Option<Vec<u8>>,
}
