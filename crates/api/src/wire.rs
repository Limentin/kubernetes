//! What the controller and the agents in the gateways say to each other: JSON over HTTPS. The
//! agent asks with the token of its service account, which says who it is.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// `GET` with `?seen=<version>&used=<version>`: 200 with a [`Config`] as soon as there is another
/// one than the agent has seen, or 204 after a while. `used` is the one that the gateway runs with.
pub const CONFIG_PATH: &str = "/v1/config";
/// `POST` with a [`Report`] about a config that the gateway refused.
pub const REPORT_PATH: &str = "/v1/report";
/// For whom the tokens of the agents are made. The API of Kubernetes doesn't take them.
pub const AUDIENCE: &str = "limentin-controller";
/// Where the controller listens for the agents.
pub const CONTROLLER_PORT: u16 = 19_147;
/// Where an agent says whether its gateway is ready.
pub const AGENT_PORT: u16 = 19_146;

/// The config of one gateway, and the files that it names.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct Config {
  pub version: String,
  /// In TOML.
  pub config: String,
  /// By their names, in Base64.
  pub files: BTreeMap<String, String>,
}

/// Why a gateway doesn't use a config.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct Report {
  pub version: String,
  pub error: String,
}
