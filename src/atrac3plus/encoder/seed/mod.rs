//! Seed stage: the frame-level decisions the R179 backend takes before the
//! iterative bit allocation runs.
//!
//! Layer map (reference module -> Rust module):
//!
//! * `front_seed_r82.py` -> [`front_seed`] (the stateful frame stage that ties
//!   the three decisions together and carries the lagged band and score history)
//! * `native_score_seed.py` -> [`score_seed`] (floor metrics, floor-control
//!   widths, score factors, codebook families and initial float scores)
//! * `native_seed_budget.py` -> [`budget`] (direct-CT cost, the initial
//!   side-information budget tuple and the frame capacity helper)
//! * `native_seed_sharing.py` -> [`sharing`] (the seven-stage stereo sharing
//!   decision and the state filter that runs inside it)
//!
//! `score_seed`, `budget` and `sharing` are leaves: they consume the spectral
//! report and the front-side control vectors and never call back into them.
//! `front_seed` is the only module here that owns state across frames.

pub mod budget;
pub mod front_seed;
pub mod score_seed;
pub mod sharing;

pub use budget::{
    frame_capacity, frame_capacity_default, initial_budget, initial_ct, BudgetInputs,
    InitialBudget, ToneBudget, ToneFields,
};
pub use front_seed::{FrontSeedR82, Seed, SeedFrame};
pub use score_seed::{
    abs_sum, floor_constants, floor_metrics, score_seed, FloorConstants, ScoreSeed,
};
pub use sharing::{
    bound_table, floor_table, gate_table, geometry_table, scalar_table, sharing, state_filter,
    tiny, Sharing, SharingStages, StageSnapshot,
};
