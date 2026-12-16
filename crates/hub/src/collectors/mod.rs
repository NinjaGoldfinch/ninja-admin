//! Collectors: each reads one source through its trait and stores what it
//! reads as snapshots in the database.

pub mod cloudflare;
pub mod cloudflare_zones;
pub mod contract;
pub mod github;
pub mod hosts;
