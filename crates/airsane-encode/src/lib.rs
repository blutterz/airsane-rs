//! Row-at-a-time encoders fed by SANE scan data. Implemented in M3/M4.

/// Color modes as exposed to eSCL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorMode {
    Lineart,
    Gray,
    Color,
}
