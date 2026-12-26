//! Runs next to a gateway, and brings it the configs of the controller.
//!
//! The agent writes a config with its files into a folder that both share, and asks the gateway to
//! read it. A config that the gateway refuses stays outside, so a gateway that starts again always
//! finds one that works.

mod controller;
mod gateway;
mod probe;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use limentin_kube_api::wire::Report;
use tokio::time::sleep;

use crate::controller::Controller;
use crate::gateway::{Failure, Gateway};

const SHORTEST_PAUSE: Duration = Duration::from_millis(200);
const LONGEST_PAUSE: Duration = Duration::from_secs(5);

/// Where everything is.
#[derive(Clone, Debug)]
pub struct Settings {
  /// The host and the port of the controller.
  pub controller: String,
  /// In PEM: who vouches for the certificate of the controller.
  pub authority: String,
  /// The file with the token that says who this is. It changes from time to time.
  pub token: PathBuf,
  /// What the agent and the gateway share.
  pub folder: PathBuf,
  /// The program of the gateway, to check a config before it is used.
  pub program: PathBuf,
}

/// What the probes of the cluster ask.
#[derive(Debug)]
struct State {
  config: PathBuf,
  /// The gateway runs with a config of the controller.
  is_ready: AtomicBool,
}

fn log(text: &str) {
  use std::io::Write as _;
  let _ = writeln!(std::io::stderr(), "agent: {text}");
}

/// Runs until the program is stopped.
///
/// # Errors
/// When the settings make no sense, or the port for the probes is taken.
pub async fn run(settings: Settings) -> Result<(), String> {
  let state = Arc::new(State {
    config: settings.folder.join("config.toml"),
    is_ready: AtomicBool::new(false),
  });
  probe::listen(Arc::clone(&state))
    .await
    .map_err(|error| format!("the port for probes: {error}"))?;
  let controller = Controller::new(&settings)?;
  let gateway = Gateway::new(&settings);
  let mut seen = String::new();
  let mut used = String::new();
  let mut pause = SHORTEST_PAUSE;
  // The container may have started again next to a gateway that kept running.
  if gateway.has_config() {
    state
      .is_ready
      .store(gateway.answers().await, Ordering::Relaxed);
  }
  loop {
    let config = match controller.config(&seen, &used).await {
      Ok(Some(config)) => config,
      Ok(None) => {
        pause = SHORTEST_PAUSE;
        continue;
      }
      Err(error) => {
        log(&format!("the controller: {error}"));
        sleep(pause).await;
        pause = (pause * 2).min(LONGEST_PAUSE);
        continue;
      }
    };
    pause = SHORTEST_PAUSE;
    seen.clone_from(&config.version);
    match gateway.bring(&config).await {
      Ok(()) => {
        used.clone_from(&config.version);
        state.is_ready.store(true, Ordering::Relaxed);
      }
      Err(failure) => {
        let (error, may_pass) = match failure {
          Failure::Refused(error) => (error, false),
          Failure::Silent(error) => (error, true),
        };
        log(&format!("the gateway doesn't use a config: {error}"));
        let report = Report {
          version: config.version,
          error,
        };
        let told = controller.report(&report).await;
        if let Err(error) = &told {
          log(&format!("the controller: {error}"));
        }
        if may_pass || told.is_err() {
          // Then the controller offers the same config again.
          seen.clear();
          sleep(LONGEST_PAUSE).await;
        }
      }
    }
  }
}
