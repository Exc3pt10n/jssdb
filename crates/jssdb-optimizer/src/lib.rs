//! Plan rewrites, cardinality and cost estimates, telemetry, bounded backend
//! learning and layout advice. Nothing here can change a query's answer: rewrites
//! are validated again, and everything else only ranks exact alternatives.
//! See `docs/optimizer-design.md`.
#![forbid(unsafe_code)]

mod advisor;
mod cost;
mod early;
mod environment;
mod estimate;
mod expr;
mod learner;
mod planner;
mod reduce;
mod reorder;
mod rewrite;
mod shared;
mod stats;
mod strict;
mod sums;
mod telemetry;

pub use advisor::{Action, Advisor, AdvisorConfig, Recommendation, apply, cluster_table};
pub use cost::{
    BackendId, BackendKind, CalibrationConfig, CalibrationReport, CostModel, FitOutcome, FitReport,
    ModelStore, PlanFeatures, Prediction, Rejection, calibrate,
};
pub use expr::{children, for_each_column, substitute, substituted_size};
pub use estimate::{ColumnUse, Estimate, estimate, q_error, unpruned_features};
pub use learner::{Candidate, ChangeReason, Choice, Decision, Learner, LearnerConfig, Loaded, Outcome, PolicyChange};
pub use planner::Planner;
pub use rewrite::{rewrite, rewrite_eagerly};
pub use shared::{repeated, repeated_eagerly};
pub use stats::{CollectionCost, ColumnStatistics, Statistics, TableStatistics};
pub use telemetry::{LoadReport, MAX_LINE_BYTES, MAX_USES, Record, TelemetryLog};

/// SplitMix64's output function: a cheap, well-mixed bijection.
fn mix(mut z: u64) -> u64 {
    z = z.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// Median of the values, the lower one of two. `None` if there are none.
fn median(mut v: Vec<f64>) -> Option<f64> {
    v.sort_unstable_by(f64::total_cmp);
    v.get(v.len().saturating_sub(1) / 2).copied()
}
