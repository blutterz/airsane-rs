//! Row-at-a-time encoders fed by SANE scan data. JPEG/PNG landed in M3, PDF in M4,
//! TIFF with the format dropdown, and ZIP with the batch of pages that have no container of
//! their own to be poured into.

pub mod filters;
pub mod jpeg;
pub mod pdf;
pub mod png;
pub mod raster;
pub mod tiff;
pub mod zip;

/// Color modes as exposed to eSCL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorMode {
    Lineart,
    Gray,
    Color,
}
