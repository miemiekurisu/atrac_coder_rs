//! Post-budget stage: gate, quantize, cost, and re-select scalefactors.
//!
//! Port of `native_post_budget.py`.  The reference calls this stage *after* the
//! allocation has settled: the wordlengths are final, so the remaining work is
//! to describe the frame the way the bitstream writer needs it and then to spend
//! the leftover bits on scalefactors.
//!
//! The module map follows the frozen file's own responsibilities rather than its
//! line order:
//!
//! * [`threshold`] — `band_thresholds` (`native_post_budget.py:14`), the per-band
//!   gate rows, carrying the previous frame's gates forward.
//! * [`coeff`] — `quantize_channels` (`:50`), per-unit coefficients for exactly
//!   the units that survived the budget.
//! * [`cost`] — `fixed_vlc_cost` (`:46`), the VLC charge a frame pays regardless
//!   of its scalefactors, which is what the scalefactor stage gets to spend
//!   against.
//! * [`sf_energy`] — `sf_energy_candidate` (`:60`) plus the binary32 leaf
//!   `_sse_sum` (`:55`), the energy-matched scalefactor search.
//! * [`greedy`] — `post_greedy` (`:97`) and `second_quantization` (`:104`), the
//!   two seams that take a settled chain into the three questions above.
//! * [`connected`] — `finish_post_budget` (`native_post_connected.py:9`), the
//!   caller that threads a settled chain through those seams and decides whether
//!   the frame needs the second reduction at all.
//! * [`tables`] — the geometry helpers shared by those modules, and the note on
//!   why the port bakes the eighteen post tables instead of loading them.
//!
//! Every sequence read in this package goes through
//! [`crate::atrac3plus::encoder::sequence`] so that a negative or out-of-range
//! index behaves the way a Python list does, including the error text.

pub mod coeff;
pub mod connected;
pub mod cost;
pub mod greedy;
pub mod sf_energy;
pub mod tables;
pub mod threshold;

pub use coeff::{quantize_channels, UnitMap};
pub use connected::{finish_post_budget, PostConnectedInput, PostConnection, ShapeRecord};
pub use cost::fixed_vlc_cost;
pub use greedy::{
    post_greedy, second_quantization, GreedyInput, PostGreedy, SecondInput, SecondQuantization,
};
pub use sf_energy::{sf_energy_candidate, sse_sum, SfEnergyInput};
pub use tables::GROUPS;
pub use threshold::{band_thresholds, BandInput};
