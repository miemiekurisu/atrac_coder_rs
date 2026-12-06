//! ATRAC3plus (ATRAC3plus_R179 reference) codec, isolated from the
//! ATRAC3 LP2/LP4 engines in the parent crate.
//!
//! Everything in this module tree is a 1:1 port of the frozen R179 audit
//! reference.  Fixed tables are baked in offline (see [`tables`]); no
//! reference `.bin` / `.json` file is read at runtime.

pub mod bits;
pub mod common;
pub mod decoder;
pub mod encoder;
pub mod extra;
pub mod frontend;
pub mod gain;
pub mod inverse;
pub mod parser;
pub mod spectrum;
pub mod stream;
pub mod synth_dct;
pub mod synthesis;
pub mod tables;
pub mod tone;
pub mod transform;
