use std::time::Duration;

use jiff::Timestamp;
use k8s_openapi::api::coordination::v1::{Lease, LeaseSpec};
use k8s_openapi::api::core::v1::Pod;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{MicroTime, ObjectMeta};
use kube::api::{Api, Patch, PatchParams, PostParams};
use kube::{Client, Error};
use serde_json::json;
use tokio::sync::watch;
use tokio::time::{Instant, sleep, timeout};

use crate::log::log;

/// How long a leader stays the leader without saying that it is still there.
const LASTS: Duration = Duration::from_secs(15);
const RENEW: Duration = Duration::from_secs(5);
/// A leader that can't reach the cluster stops before another one may begin.
const GIVE_UP: Duration = Duration::from_secs(10);
/// Agents talk to the copy with this label.
pub(crate) const ROLE: &str = "limentin.io/role";

/// Which copy of the controller this is.
#[derive(Clone, Debug)]
pub(crate) struct Me {
  pub namespace: String,
  pub pod: String,
  pub lease: String,
}

/// Takes part in choosing the one copy that writes to the cluster. The value is `true` while it is
/// this one.
pub(crate) fn take_part(client: Client, me: Me) -> watch::Receiver<bool> {
  let (sender, receiver) = watch::channel(false);
  tokio::spawn(async move {
    let leases: Api<Lease> = Api::namespaced(client.clone(), &me.namespace);
    let mut confirmed: Option<Instant> = None;
    let mut is_labelled = true;
    loop {
      // Counted from before the question, because nobody knows when the answer was made.
      let asked = Instant::now();
      match timeout(RENEW, hold(&leases, &me)).await {
        Ok(Ok(true)) => confirmed = Some(asked),
        Ok(Ok(false)) => confirmed = None,
        Ok(Err(error)) => log(&format!("who leads: {error}")),
        Err(_) => log("who leads: the cluster doesn't answer"),
      }
      let leads = confirmed.is_some_and(|since| since.elapsed() < GIVE_UP);
      if leads != *sender.borrow() {
        log(if leads {
          "this copy leads now"
        } else {
          "another copy leads, this one waits"
        });
        // Whoever stops leading stops writing at once, whatever becomes of the label.
        if !leads && sender.send(false).is_err() {
          return;
        }
        is_labelled = false;
      }
      if !is_labelled {
        let labelled = timeout(RENEW, label(&client, &me, leads)).await;
        if let Err(error) = labelled.map_or_else(|_| Err("no answer".to_owned()), said) {
          log(&format!("the label of this pod: {error}"));
          // Without it no agent finds this copy, so it tries again.
          confirmed = None;
          sleep(Duration::from_secs(1)).await;
          continue;
        }
        is_labelled = true;
        if leads && sender.send(true).is_err() {
          return;
        }
      }
      sleep(if leads { RENEW } else { RENEW / 2 }).await;
    }
  });
  receiver
}

/// Whether the lease is ours after this.
async fn hold(leases: &Api<Lease>, me: &Me) -> Result<bool, Error> {
  let now = Timestamp::now();
  let Some(mut lease) = leases.get_opt(&me.lease).await? else {
    let lease = Lease {
      metadata: ObjectMeta {
        name: Some(me.lease.clone()),
        ..ObjectMeta::default()
      },
      spec: Some(claim(None, me, now)),
    };
    return taken(leases.create(&PostParams::default(), &lease).await);
  };
  let old = lease.spec.take();
  if !is_free(old.as_ref(), &me.pod, now) {
    return Ok(false);
  }
  lease.spec = Some(claim(old, me, now));
  // The version in it makes sure that nobody else took it in between.
  taken(
    leases
      .replace(&me.lease, &PostParams::default(), &lease)
      .await,
  )
}

fn taken(result: Result<Lease, Error>) -> Result<bool, Error> {
  match result {
    Ok(_) => Ok(true),
    Err(Error::Api(error)) if error.code == 409 => Ok(false),
    Err(error) => Err(error),
  }
}

fn is_free(lease: Option<&LeaseSpec>, pod: &str, now: Timestamp) -> bool {
  let Some(lease) = lease else { return true };
  let holder = lease.holder_identity.as_deref().unwrap_or("");
  if holder.is_empty() || holder == pod {
    return true;
  }
  let Some(renewed) = &lease.renew_time else {
    return true;
  };
  let seconds = lease.lease_duration_seconds.unwrap_or(0);
  now.duration_since(renewed.0).as_secs() >= i64::from(seconds)
}

fn claim(old: Option<LeaseSpec>, me: &Me, now: Timestamp) -> LeaseSpec {
  let old = old.unwrap_or_default();
  let is_ours = old.holder_identity.as_deref() == Some(me.pod.as_str());
  let changes = old.lease_transitions.unwrap_or(0);
  LeaseSpec {
    holder_identity: Some(me.pod.clone()),
    lease_duration_seconds: i32::try_from(LASTS.as_secs()).ok(),
    acquire_time: if is_ours {
      old.acquire_time
    } else {
      Some(MicroTime(now))
    },
    renew_time: Some(MicroTime(now)),
    lease_transitions: Some(if is_ours { changes } else { changes + 1 }),
    ..LeaseSpec::default()
  }
}

fn said(result: Result<(), Error>) -> Result<(), String> {
  result.map_err(|error| error.to_string())
}

async fn label(client: &Client, me: &Me, leads: bool) -> Result<(), Error> {
  let pods: Api<Pod> = Api::namespaced(client.clone(), &me.namespace);
  let role = if leads { "leader" } else { "standby" };
  let patch = json!({ "metadata": { "labels": { ROLE: role } } });
  pods
    .patch(&me.pod, &PatchParams::default(), &Patch::Merge(&patch))
    .await
    .map(drop)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn a_lease_is_free_when_its_holder_is_silent_for_too_long() {
    let now = Timestamp::now();
    let me = |pod: &str| Me {
      namespace: "n".to_owned(),
      pod: pod.to_owned(),
      lease: "l".to_owned(),
    };
    let lease = claim(None, &me("a"), now);
    assert!(is_free(Some(&lease), "a", now));
    assert!(!is_free(Some(&lease), "b", now));
    let later = |seconds| now + jiff::SignedDuration::from_secs(seconds);
    assert!(!is_free(Some(&lease), "b", later(14)));
    assert!(is_free(Some(&lease), "b", later(15)));
    let second = claim(Some(lease.clone()), &me("a"), later(5));
    assert_eq!(second.acquire_time, lease.acquire_time);
    assert_eq!(second.lease_transitions, Some(1));
    let other = claim(Some(lease), &me("b"), later(20));
    assert_eq!(other.lease_transitions, Some(2));
  }
}
