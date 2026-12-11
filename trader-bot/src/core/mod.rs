// The core domain types and the broker-agnostic contract live in the
// dedicated `mb-core` crate; re-exported here so `trader_bot::core::…` paths
// keep resolving.
pub use mb_core::{risk, traits, types};
pub use mb_core::*;
