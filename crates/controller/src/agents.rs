use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use limentin_kube_api::wire;
use limentin_kube_translate::{Key, Report};
use tokio::sync::{Notify, watch};
use tokio::time::Instant;

/// An agent asks at least once a minute. One that doesn't is gone.
const GONE: Duration = Duration::from_secs(150);
/// While pods come and go there is a new version every moment, and an agent may be behind.
const VERSIONS: usize = 200;

/// What a gateway should run with.
#[derive(Debug)]
pub(crate) struct Offer {
  pub key: Key,
  pub config: wire::Config,
}

/// By namespace and service account, because that is how an agent shows who it is.
pub(crate) type Offers = BTreeMap<Key, Arc<Offer>>;

#[derive(Debug, Default)]
struct Seen {
  used: String,
  refused: Option<wire::Report>,
  last: Option<Instant>,
}

#[derive(Debug, Default)]
struct Gateway {
  /// The newest last, each with the generations of the objects that it is made from.
  versions: VecDeque<(String, BTreeMap<String, i64>)>,
  /// By the name of the pod.
  agents: HashMap<String, Seen>,
}

/// What the agents get, and what they said.
pub(crate) struct Agents {
  pub offers: watch::Sender<Offers>,
  gateways: Mutex<HashMap<Key, Gateway>>,
  changed: Arc<Notify>,
}

impl Agents {
  pub fn new(changed: Arc<Notify>) -> Self {
    Self {
      offers: watch::Sender::default(),
      gateways: Mutex::default(),
      changed,
    }
  }

  fn with<T>(&self, key: &Key, change: impl FnOnce(&mut Gateway) -> T) -> T {
    let mut all = self.gateways.lock().unwrap_or_else(PoisonError::into_inner);
    change(all.entry(key.clone()).or_default())
  }

  pub fn remember(&self, key: &Key, version: &str, generations: &BTreeMap<String, i64>) {
    self.with(key, |gateway| {
      let versions = &mut gateway.versions;
      if versions.back().is_some_and(|(last, _)| last == version) {
        // The same config can come from newer objects.
        versions.pop_back();
      }
      versions.push_back((version.to_owned(), generations.clone()));
      if versions.len() > VERSIONS {
        versions.pop_front();
      }
    });
  }

  /// An agent is there, and its gateway runs with this version.
  pub fn uses(&self, key: &Key, pod: &str, version: &str) {
    let is_new = self.with(key, |gateway| {
      let agent = gateway.agents.entry(pod.to_owned()).or_default();
      agent.last = Some(Instant::now());
      let is_new = agent.used != version;
      version.clone_into(&mut agent.used);
      is_new
    });
    if is_new {
      self.changed.notify_one();
    }
  }

  pub fn refuses(&self, key: &Key, pod: &str, report: wire::Report) {
    self.with(key, |gateway| {
      let agent = gateway.agents.entry(pod.to_owned()).or_default();
      agent.last = Some(Instant::now());
      agent.refused = Some(report);
    });
    self.changed.notify_one();
  }

  /// Forgets gateways that aren't there any more.
  pub fn keep(&self, is_there: impl Fn(&Key) -> bool) {
    let mut all = self.gateways.lock().unwrap_or_else(PoisonError::into_inner);
    all.retain(|key, _| is_there(key));
  }

  /// What a gateway said about itself. The addresses come from elsewhere.
  pub fn report(&self, key: &Key) -> Report {
    self.with(key, |gateway| {
      gateway
        .agents
        .retain(|_, agent| agent.last.is_some_and(|last| last.elapsed() < GONE));
      let mut report = Report::default();
      let newest = gateway.versions.back().map(|(version, _)| version.as_str());
      for agent in gateway.agents.values() {
        let used = gateway
          .versions
          .iter()
          .rev()
          .find(|(version, _)| *version == agent.used);
        for (uid, generation) in used.iter().flat_map(|(_, generations)| generations) {
          let newest = report.in_use.entry(uid.clone()).or_insert(*generation);
          *newest = (*newest).max(*generation);
        }
        if let Some(refused) = &agent.refused
          && Some(refused.version.as_str()) == newest
        {
          report.refused = Some(refused.error.clone());
        }
      }
      report
    })
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[tokio::test(start_paused = true)]
  async fn knows_what_is_in_use_until_the_agents_are_gone() {
    let agents = Agents::new(Arc::default());
    let key = ("n".to_owned(), "g".to_owned());
    let generations = |number| BTreeMap::from([("uid".to_owned(), number)]);
    agents.remember(&key, "one", &generations(1));
    assert!(agents.report(&key).in_use.is_empty());
    agents.uses(&key, "pod", "one");
    assert_eq!(agents.report(&key).in_use, generations(1));
    // A new generation that changes nothing is in use as well.
    agents.remember(&key, "one", &generations(2));
    assert_eq!(agents.report(&key).in_use, generations(2));

    agents.remember(&key, "two", &generations(3));
    let refused = wire::Report {
      version: "two".to_owned(),
      error: "no".to_owned(),
    };
    agents.refuses(&key, "pod", refused);
    let report = agents.report(&key);
    assert_eq!(report.in_use, generations(2));
    assert_eq!(report.refused.as_deref(), Some("no"));
    agents.remember(&key, "three", &generations(4));
    assert_eq!(agents.report(&key).refused, None);

    tokio::time::advance(GONE).await;
    assert!(agents.report(&key).in_use.is_empty());
  }
}
