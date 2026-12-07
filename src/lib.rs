//! Pure-Rust, bit-exact ATRAC3 (LP2 / LP4) encoder core.
//!
//! Every module here is a 1:1 port of the frozen Python reference engines;
//! no reference data file is read at runtime (fixed tables live in
//! [`tables`], generated offline by the dev-time script).

pub mod allocator;
pub mod atrac3plus;
pub mod bandimp;
pub mod bits;
pub mod bytes;
pub mod coordinator;
pub mod decode;
pub mod decoder;
pub mod dsp;
pub mod f80;
pub mod gain;
pub mod lp2;
pub mod lp4;
pub mod metadata;
pub mod mode;
pub mod progress;
pub mod quantizer;
pub mod sha256;
pub mod stage03;
pub mod stage09;
pub mod syntax;
pub mod tables;
pub mod tables2;
pub mod tag_source;
pub mod wav;
pub mod worker;
pub mod writer;
pub mod x87asm;
