use std::collections::HashMap;
use std::time::Duration;

use futures_util::{StreamExt, stream};
use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::core::v1::{Service, ServiceAccount};
use k8s_openapi::api::policy::v1::PodDisruptionBudget;
use kube::api::{Api, ApiResource, DeleteParams, DynamicObject, Patch, PatchParams};
use kube::core::GroupVersionKind;
use kube::{Client, Error, Resource, ResourceExt};
use limentin_kube_api::{GATEWAY_NAME, GROUP, INFERENCE_GROUP, OWN_GROUP};
use limentin_kube_translate::{Key, Plan, StatusChange, World, key_of, name_of, peers_of};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::infra::{APPLIED, MANAGED_BY, OURS, Surroundings, objects};
use crate::log::log;
use crate::status::{shared, whole};

/// Requests to the cluster at the same time.
const AT_ONCE: usize = 16;
/// How often everything is written again, in case somebody changed it by hand.
const AGAIN: Duration = Duration::from_secs(600);
const OWNER: &str = "limentin";

/// Writes to the cluster.
pub(crate) struct Writer {
  client: Client,
  around: Surroundings,
  /// When which form of an object was applied, by its kind and its key.
  applied: HashMap<(String, Key), (String, Instant)>,
}

impl Writer {
  pub fn new(client: Client, around: Surroundings) -> Self {
    Self {
      client,
      around,
      applied: HashMap::new(),
    }
  }

  /// Another copy may have written since this one did.
  pub fn forget(&mut self) {
    self.applied.clear();
  }

  /// Returns whether everything worked. If not, the same should be done again soon.
  pub async fn apply(
    &mut self,
    world: &World,
    plan: &Plan,
    deployments: &[std::sync::Arc<Deployment>],
  ) -> bool {
    let mut is_good = self.apply_objects(world, plan, deployments).await;
    is_good &= self.delete_others(plan, deployments).await;
    is_good & self.write_statuses(world, plan).await
  }

  async fn apply_objects(
    &mut self,
    world: &World,
    plan: &Plan,
    deployments: &[std::sync::Arc<Deployment>],
  ) -> bool {
    let mut todo = Vec::new();
    for (key, gateway) in &plan.gateways {
      let place = (key.0.clone(), name_of(&key.1));
      for object in objects(key, gateway, &self.around) {
        let kind = object.get("kind").and_then(Value::as_str);
        let kind = kind.unwrap_or_default().to_owned();
        let name = object.pointer("/metadata/name").and_then(Value::as_str);
        let name = name.unwrap_or_default().to_owned();
        let hash = object
          .pointer("/metadata/annotations")
          .and_then(|all| all.get(APPLIED));
        let hash = hash.and_then(Value::as_str).unwrap_or_default().to_owned();
        let is_missing = match kind.as_str() {
          "Deployment" => !deployments.iter().any(|one| key_of(&one.metadata) == place),
          "Service" => world.services.get(&place.0, &name).is_none(),
          _ => false,
        };
        let name = (kind, (place.0.clone(), name));
        let is_done = self
          .applied
          .get(&name)
          .is_some_and(|(before, when)| *before == hash && when.elapsed() < AGAIN);
        if is_missing || !is_done {
          todo.push((name, hash, object));
        }
      }
    }
    let client = &self.client;
    let done: Vec<_> = stream::iter(todo)
      .map(|(name, hash, object)| async move {
        let result = apply_object(client, &name.1, &object).await;
        (name, hash, result)
      })
      .buffer_unordered(AT_ONCE)
      .collect()
      .await;
    let mut is_good = true;
    for (name, hash, result) in done {
      match result {
        Ok(()) => {
          self.applied.insert(name, (hash, Instant::now()));
        }
        Err(error) => {
          let (kind, (namespace, name)) = name;
          log(&format!("{kind} {namespace}/{name}: {error}"));
          is_good = false;
        }
      }
    }
    is_good
  }

  /// A gateway that now has another class is no longer ours. What belongs to a deleted gateway,
  /// the cluster deletes by itself.
  async fn delete_others(
    &mut self,
    plan: &Plan,
    deployments: &[std::sync::Arc<Deployment>],
  ) -> bool {
    // A gateway of ours may be without a plan because something about it is wrong.
    let ours: Vec<Key> = plan
      .statuses
      .iter()
      .filter_map(|status| match status {
        StatusChange::Gateway { key, .. } => Some((key.0.clone(), name_of(&key.1))),
        _ => None,
      })
      .collect();
    let mut is_good = true;
    for deployment in deployments {
      let key = key_of(&deployment.metadata);
      let is_made_here = deployment.labels().get(MANAGED_BY).map(String::as_str) == Some(OURS)
        && deployment.labels().contains_key(GATEWAY_NAME);
      if !is_made_here || ours.contains(&key) || deployment.metadata.deletion_timestamp.is_some() {
        continue;
      }
      log(&format!(
        "gateway of {}/{}: it is no longer ours",
        key.0, key.1
      ));
      is_good &= self.delete::<Service>(&key).await;
      let gateway = deployment.owner_references().first();
      let gateway = gateway.map(|owner| owner.name.as_str());
      let peers = peers_of(gateway.unwrap_or_default());
      is_good &= self
        .delete::<Service>(&(key.0.clone(), peers.clone()))
        .await;
      self
        .applied
        .retain(|(_, one), _| one.0 != key.0 || one.1 != peers);
      is_good &= self.delete::<PodDisruptionBudget>(&key).await;
      is_good &= self.delete::<Deployment>(&key).await;
      is_good &= self.delete::<ServiceAccount>(&key).await;
      self.applied.retain(|(_, one), _| *one != key);
    }
    is_good
  }

  async fn delete<K>(&self, (namespace, name): &Key) -> bool
  where
    K: Resource<DynamicType = (), Scope = kube::core::NamespaceResourceScope>
      + Clone
      + std::fmt::Debug
      + serde::de::DeserializeOwned,
  {
    let api: Api<K> = Api::namespaced(self.client.clone(), namespace);
    match api.delete(name, &DeleteParams::default()).await {
      Ok(_) => true,
      Err(Error::Api(error)) if error.code == 404 => true,
      Err(error) => {
        log(&format!("{} {namespace}/{name}: {error}", K::kind(&())));
        false
      }
    }
  }

  async fn write_statuses(&self, world: &World, plan: &Plan) -> bool {
    let writes = plan
      .statuses
      .iter()
      .filter_map(|change| Write::of(world, change));
    let writes: Vec<Write> = writes.collect();
    stream::iter(writes)
      .map(|write| async move {
        match write.send(&self.client).await {
          Ok(()) => true,
          // It is gone, or somebody changed it. Then the next round sees its new form.
          Err(Error::Api(error)) if error.code == 404 || error.code == 409 => error.code == 404,
          Err(error) => {
            let (namespace, name) = &write.key;
            log(&format!(
              "status of {} {namespace}/{name}: {error}",
              write.kind
            ));
            false
          }
        }
      })
      .buffer_unordered(AT_ONCE)
      .fold(true, |all, one| async move { all & one })
      .await
  }
}

async fn apply_object(client: &Client, key: &Key, object: &Value) -> Result<(), Error> {
  let text = |field: &str| {
    object
      .get(field)
      .and_then(Value::as_str)
      .unwrap_or_default()
  };
  let version = text("apiVersion");
  let (group, version) = version.split_once('/').unwrap_or(("", version));
  let kind = GroupVersionKind::gvk(group, version, text("kind"));
  let api: Api<DynamicObject> =
    Api::namespaced_with(client.clone(), &key.0, &ApiResource::from_gvk(&kind));
  let how = PatchParams::apply(OWNER).force();
  api
    .patch(&key.1, &how, &Patch::Apply(object))
    .await
    .map(drop)
}

/// A status that differs from what is there.
struct Write {
  group: &'static str,
  version: &'static str,
  kind: &'static str,
  key: Key,
  status: Value,
  /// Of the object that the difference was found with, so that nothing newer is overwritten.
  seen: Option<String>,
}

/// The status that an object has now, and the version of the object.
fn now<K: Resource>(
  object: Option<&K>,
  status: impl FnOnce(&K) -> Value,
) -> Option<(Value, Option<String>)> {
  object.map(|object| (status(object), object.meta().resource_version.clone()))
}

fn value(status: Option<&impl Serialize>) -> Value {
  let value = status.map(serde_json::to_value);
  value.and_then(Result::ok).unwrap_or_else(|| json!({}))
}

impl Write {
  /// `None` when there is nothing to write.
  fn of(world: &World, change: &StatusChange) -> Option<Self> {
    let (group, version, kind, key, status, seen) = match change {
      StatusChange::Class {
        name,
        conditions,
        features,
      } => {
        let class = world.classes.get("", name);
        let (old, seen) = now(class, |one| value(one.status.as_ref()))?;
        let features: Vec<Value> = features
          .iter()
          .map(|name| json!({ "name": name }))
          .collect();
        let new = json!({ "conditions": conditions, "supportedFeatures": features });
        let key = (String::new(), name.clone());
        (GROUP, "v1", "GatewayClass", key, whole(&old, new)?, seen)
      }
      StatusChange::Gateway { key, status } => {
        let gateway = world.gateways.get(&key.0, &key.1);
        let (old, seen) = now(gateway, |one| value(one.status.as_ref()))?;
        let new = with_lists(value(Some(status)), &["addresses", "listeners"]);
        let old = with_lists(old, &["addresses", "listeners"]);
        (GROUP, "v1", "Gateway", key.clone(), whole(&old, new)?, seen)
      }
      StatusChange::ListenerSet { key, status } => {
        let set = world.listener_sets.get(&key.0, &key.1);
        let (old, seen) = now(set, |one| value(one.status.as_ref()))?;
        let new = with_lists(value(Some(status)), &["listeners"]);
        let old = with_lists(old, &["listeners"]);
        (
          GROUP,
          "v1",
          "ListenerSet",
          key.clone(),
          whole(&old, new)?,
          seen,
        )
      }
      StatusChange::Route { kind, key, parents } => {
        let (namespace, name) = (key.0.as_str(), key.1.as_str());
        let (old, seen) = match *kind {
          "HTTPRoute" => now(world.http_routes.get(namespace, name), |one| {
            value(one.status.as_ref())
          }),
          "GRPCRoute" => now(world.grpc_routes.get(namespace, name), |one| {
            value(one.status.as_ref())
          }),
          "TLSRoute" => now(world.tls_routes.get(namespace, name), |one| {
            value(one.status.as_ref())
          }),
          "TCPRoute" => now(world.tcp_routes.get(namespace, name), |one| {
            value(one.status.as_ref())
          }),
          "InferencePool" => now(world.inference_pools.get(namespace, name), |one| {
            value(one.status.as_ref())
          }),
          _ => now(world.udp_routes.get(namespace, name), |one| {
            value(one.status.as_ref())
          }),
        }?;
        let new = shared(&old, "parents", "parentRef", parents)?;
        let group = match *kind {
          "InferencePool" => INFERENCE_GROUP,
          _ => GROUP,
        };
        (group, "v1", *kind, key.clone(), new, seen)
      }
      StatusChange::Policy {
        kind,
        key,
        ancestors,
      } => {
        let (namespace, name) = (key.0.as_str(), key.1.as_str());
        let (group, version, found) = match *kind {
          "BackendTLSPolicy" => (
            GROUP,
            "v1",
            now(world.backend_tls_policies.get(namespace, name), |one| {
              value(one.status.as_ref())
            }),
          ),
          "BackendPolicy" => (
            OWN_GROUP,
            "v1alpha1",
            now(world.backend_policies.get(namespace, name), |one| {
              value(one.status.as_ref())
            }),
          ),
          _ => (
            OWN_GROUP,
            "v1alpha1",
            now(world.route_policies.get(namespace, name), |one| {
              value(one.status.as_ref())
            }),
          ),
        };
        let (old, seen) = found?;
        let new = shared(&old, "ancestors", "ancestorRef", ancestors)?;
        (group, version, *kind, key.clone(), new, seen)
      }
    };
    Some(Self {
      group,
      version,
      kind,
      key,
      status,
      seen,
    })
  }

  async fn send(&self, client: &Client) -> Result<(), Error> {
    let kind = GroupVersionKind::gvk(self.group, self.version, self.kind);
    let mut resource = ApiResource::from_gvk(&kind);
    if self.kind.ends_with("Policy") || self.kind == "GatewayClass" {
      // The guess of the library for the plural is right for all others.
      resource.plural = match self.kind {
        "GatewayClass" => "gatewayclasses".to_owned(),
        kind => format!("{}ies", kind.trim_end_matches('y').to_lowercase()),
      };
    }
    let (namespace, name) = &self.key;
    let api: Api<DynamicObject> = if namespace.is_empty() {
      Api::all_with(client.clone(), &resource)
    } else {
      Api::namespaced_with(client.clone(), namespace, &resource)
    };
    let patch = json!({
      "metadata": { "resourceVersion": self.seen },
      "status": self.status,
    });
    api
      .patch_status(name, &PatchParams::default(), &Patch::Merge(&patch))
      .await
      .map(drop)
  }
}

/// A list that isn't there stays as it was in a patch, so an empty one has to be written out.
fn with_lists(mut status: Value, names: &[&str]) -> Value {
  if let Some(status) = status.as_object_mut() {
    for name in names {
      status.entry(*name).or_insert_with(|| json!([]));
    }
  }
  status
}

/// Where clients reach a gateway, as the cluster says.
pub(crate) fn addresses(world: &World, key: &Key) -> std::collections::BTreeSet<String> {
  let Some(service) = world.services.get(&key.0, &name_of(&key.1)) else {
    return std::collections::BTreeSet::new();
  };
  let spec = service.spec.as_ref();
  if spec.and_then(|spec| spec.type_.as_deref()) != Some("LoadBalancer") {
    let address = spec.and_then(|spec| spec.cluster_ip.clone());
    return address.into_iter().filter(|one| one != "None").collect();
  }
  let status = service.status.as_ref();
  let ingress = status
    .and_then(|status| status.load_balancer.as_ref())
    .and_then(|balancer| balancer.ingress.as_ref());
  ingress
    .into_iter()
    .flatten()
    .filter_map(|one| one.ip.clone().or_else(|| one.hostname.clone()))
    .collect()
}
