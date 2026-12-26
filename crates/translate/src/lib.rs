//! From the objects of Kubernetes to configs of the gateway and to statuses, without any I/O.
//!
//! [`translate`] looks at everything each time. That is simple to test and can't miss a change,
//! and the caller only passes on what differs from before.

mod attach;
mod duration;
mod files;
mod gateway;
mod headers;
mod host;
mod http;
mod inference;
mod listener;
mod names;
mod plan;
mod policy;
mod pool;
mod status;
mod text;
mod world;

pub use files::{FOLDER, Files};
pub use gateway::{METRICS_PORT, PEER_PORT, RUN_FOLDER};
pub use names::{name_of, peers_of, short_hash};
pub use plan::{GatewayPlan, Plan, translate};
pub use status::StatusChange;
pub use world::{Key, Objects, Report, World, key_of};
