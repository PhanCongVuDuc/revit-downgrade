//! Background workers that run queued jobs through the conversion engine.

mod executor;
mod outcome;

pub use executor::spawn_workers;
pub use outcome::NEEDS_CHECK_KIND;
