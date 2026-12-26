//! Watches the cluster, and brings about what the translation asks for: a deployment and a service
//! for each gateway, a config for each of its copies, and a status for each object.

mod agents;
mod apply;
mod authority;
mod infra;
mod leader;
mod log;
mod serve;
mod status;
mod watch;

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use kube::Client;
use limentin_kube_api::wire::{self, CONTROLLER_PORT};
use limentin_kube_translate::{GatewayPlan, World, translate};
use tokio::sync::Notify;
use tokio::time::{Instant, sleep, timeout};

use crate::agents::{Agents, Offer, Offers};
use crate::apply::{Writer, addresses};
use crate::authority::Authority;
use crate::infra::{Surroundings, name_of};
use crate::leader::{Me, take_part};
use crate::log::log;
use crate::serve::Server;
use crate::watch::Watched;

/// Changes rarely come alone. So the controller waits a moment and does all of them at once.
const TOGETHER: Duration = Duration::from_millis(20);
/// Without a change, everything is looked at again after this time.
const LOOK_AGAIN: Duration = Duration::from_secs(60);
const AFTER_AN_ERROR: Duration = Duration::from_secs(2);
/// After a start, the gateways need a moment to say that they are there. Before that, their
/// statuses would claim that nothing works.
const LISTEN_FIRST: Duration = Duration::from_secs(4);

/// What the controller has to know about the place where it runs.
#[derive(Clone, Debug)]
pub struct Settings {
  /// The image for the gateways, which has the gateway and the agent in it.
  pub image: String,
  pub pull_policy: String,
  pub pull_secrets: Vec<String>,
  /// Of this copy of the controller.
  pub namespace: String,
  pub pod: String,
  /// The service in front of the controller. Its lease and its secret have this name too.
  pub name: String,
}

/// Runs until the program is stopped.
///
/// # Errors
/// When the cluster can't be reached at the start, or something is missing there.
pub async fn run(settings: Settings) -> Result<(), String> {
  let client = Client::try_default()
    .await
    .map_err(|error| format!("the cluster can't be reached: {error}"))?;
  let authority = Authority::load(&client, &settings.namespace, &settings.name).await?;
  let tls = authority.serve(&format!("{}.{}.svc", settings.name, settings.namespace))?;
  let secret = authority.secret();
  let changed = Arc::new(Notify::new());
  let agents = Arc::new(Agents::new(Arc::clone(&changed)));
  let watched = Watched::start(client.clone(), Arc::clone(&changed)).await;
  let server = Server::new(Arc::clone(&agents), client.clone());
  listen(server, tls)
    .await
    .map_err(|error| format!("port {CONTROLLER_PORT}: {error}"))?;
  let me = Me {
    namespace: settings.namespace.clone(),
    pod: settings.pod.clone(),
    lease: settings.name.clone(),
  };
  let mut leads = take_part(client.clone(), me);
  let around = Surroundings {
    image: settings.image,
    pull_policy: settings.pull_policy,
    pull_secrets: settings.pull_secrets,
    namespace: settings.namespace,
    service: settings.name,
    authority: authority.certificate,
  };
  let mut writer = Writer::new(client, around);
  log("the controller has seen the whole cluster");

  let mut writes_from: Option<Instant> = None;
  let mut wait = Duration::ZERO;
  loop {
    tokio::select! {
      () = changed.notified() => sleep(TOGETHER).await,
      result = leads.changed() => {
        if result.is_err() {
          return Err("nobody takes care of the lease any more".to_owned());
        }
        let is_leader = *leads.borrow_and_update();
        writes_from = is_leader.then(|| Instant::now() + LISTEN_FIRST);
        writer.forget();
      }
      () = sleep(wait) => {}
    }
    let mut world = watched.world();
    world.secret.clone_from(&secret);
    let plan = tokio::task::block_in_place(|| {
      add_reports(&mut world, &agents);
      translate(&world)
    });
    publish(&plan.gateways, &agents);
    wait = LOOK_AGAIN;
    if !*leads.borrow() {
      continue;
    }
    match writes_from {
      Some(from) if from > Instant::now() => wait = from - Instant::now(),
      _ => {
        let deployments = watched.deployments.state();
        // Another copy may lead before a slow cluster has answered everything.
        let done = timeout(
          Duration::from_secs(30),
          writer.apply(&world, &plan, &deployments),
        );
        if !done.await.unwrap_or(false) {
          wait = AFTER_AN_ERROR;
        }
      }
    }
  }
}

/// On IPv6 with IPv4 inside, or on IPv4 alone where there is no IPv6.
async fn listen(server: Server, tls: Arc<rustls::ServerConfig>) -> std::io::Result<()> {
  let six = SocketAddr::from((Ipv6Addr::UNSPECIFIED, CONTROLLER_PORT));
  let four = SocketAddr::from((Ipv4Addr::UNSPECIFIED, CONTROLLER_PORT));
  let has_six = std::net::TcpListener::bind((Ipv6Addr::UNSPECIFIED, 0)).is_ok();
  server.run(if has_six { six } else { four }, tls).await
}

fn add_reports(world: &mut World, agents: &Agents) {
  let keys: Vec<_> = world
    .gateways
    .iter()
    .map(|gateway| limentin_kube_translate::key_of(&gateway.metadata))
    .collect();
  agents.keep(|key| keys.contains(key));
  for key in keys {
    let mut report = agents.report(&key);
    report.addresses = addresses(world, &key);
    world.reports.insert(key, report);
  }
}

fn publish(
  gateways: &std::collections::BTreeMap<limentin_kube_translate::Key, GatewayPlan>,
  agents: &Agents,
) {
  let mut offers = Offers::new();
  let before = agents.offers.borrow().clone();
  let mut is_new = before.len() != gateways.len();
  for (key, plan) in gateways {
    agents.remember(key, &plan.version, &plan.generations);
    let account = (key.0.clone(), name_of(&key.1));
    let offer = match before.get(&account) {
      Some(offer) if offer.config.version == plan.version && offer.key == *key => Arc::clone(offer),
      _ => {
        is_new = true;
        Arc::new(offer(key.clone(), plan))
      }
    };
    offers.insert(account, offer);
  }
  if is_new {
    agents.offers.send_replace(offers);
  }
}

fn offer(key: limentin_kube_translate::Key, plan: &GatewayPlan) -> Offer {
  let files = plan.files.0.iter();
  Offer {
    key,
    config: wire::Config {
      version: plan.version.clone(),
      config: plan.config.clone(),
      files: files
        .map(|(name, content)| (name.clone(), STANDARD.encode(content)))
        .collect(),
    },
  }
}
