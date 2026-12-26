//! The objects of Kubernetes that the controller reads, as far as it needs them.
//!
//! The Gateway API is written out here instead of taken from generated code. Where that has a fixed
//! list of words, a newer version of the API with one more word would make a whole list of objects
//! unreadable. Here only the object with the unknown word is refused, with a status that says so.

mod gateway;
mod inference;
mod policy;
mod route;
pub mod wire;

pub use gateway::*;
pub use inference::*;
pub use policy::*;
pub use route::*;

/// The group of the Gateway API.
pub const GROUP: &str = "gateway.networking.k8s.io";
/// The group of our own objects.
pub const OWN_GROUP: &str = "limentin.io";
/// A `GatewayClass` with this controller is ours.
pub const CONTROLLER: &str = "limentin.io/gateway-controller";
/// What a gateway made has the name of the gateway under this label.
pub const GATEWAY_NAME: &str = "gateway.networking.k8s.io/gateway-name";
