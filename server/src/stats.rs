//! Usage statistics: running totals kept in `<data>/stats/` across restarts.
//!
//! `stats.json` holds the start date, the succeeded, failed, reported and fixed counts, one keyed
//! hash per client network address, one keyed hash per file that still fails, and the reports
//! being tracked. `key` holds the secret for those hashes. No address, file name or file content
//! is ever stored here.

mod model;
mod persistence;
#[cfg(test)]
mod tests;
mod tracker;

pub use model::Snapshot;
pub use persistence::engine_build;
pub use tracker::Stats;
