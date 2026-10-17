//! A CPU reference renderer for kui's primitive stream.

mod blur;
mod canvas;
mod compare;
mod raster;

pub use compare::{OracleFailure, OracleReport, OracleTolerance, PixelClass};
pub use raster::LINE_FRINGE_PX;
