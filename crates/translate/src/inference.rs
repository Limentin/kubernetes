//! Pools of model servers: which pods are in one, and who chooses among them.

use std::collections::{BTreeMap, BTreeSet};

use k8s_openapi::api::core::v1::{Pod, Service, ServicePort};
use limentin_kube_api::{GROUP, INFERENCE_GROUP, InferencePool, ObjectRef};

use crate::pool::find_service;
use crate::status::{Problem, StatusChange, condition, parent};
use crate::world::{Key, Named, World, key_of};

/// The API has room for so many.
const MOST_PARENTS: usize = 32;

/// Whether a reference of a route names a pool of model servers. Only an `HTTPRoute` can.
pub(crate) fn is_inference(route_kind: &str, reference: &ObjectRef) -> bool {
  route_kind == "HTTPRoute"
    && reference.group.as_deref() == Some(INFERENCE_GROUP)
    && reference.kind.as_deref() == Some("InferencePool")
}

/// The port of the reference means nothing, because the pool names its own.
pub(crate) fn find_inference<'a>(
  world: &'a World,
  route_kind: &str,
  namespace: &str,
  reference: &ObjectRef,
) -> Result<&'a InferencePool, Problem> {
  let to = Named {
    group: INFERENCE_GROUP,
    kind: "InferencePool",
    namespace: reference.namespace.as_deref().unwrap_or(namespace),
    name: &reference.name,
  };
  let place = format!("inference pool {}/{}", to.namespace, to.name);
  if !world.permits(GROUP, route_kind, namespace, to) {
    let text = format!("{place}: no ReferenceGrant there allows it");
    return Err(Problem::new("RefNotPermitted", text));
  }
  let pool = world.inference_pools.get(to.namespace, to.name);
  pool.ok_or_else(|| Problem::new("BackendNotFound", format!("{place}: there is none")))
}

/// The service of the program that chooses for a pool. `None`: nobody does, so the gateway has to.
pub(crate) fn find_picker<'a>(
  world: &'a World,
  pool: &InferencePool,
) -> Result<Option<(&'a Service, &'a ServicePort)>, Problem> {
  let Some(picker) = &pool.spec.endpoint_picker_ref else {
    return Ok(None);
  };
  let reference = ObjectRef {
    group: picker.group.clone(),
    kind: picker.kind.clone(),
    name: picker.name.clone(),
    port: picker.port.as_ref().map(|port| port.number),
    ..ObjectRef::default()
  };
  let namespace = key_of(&pool.metadata).0;
  let found = find_service(world, "InferencePool", &namespace, &reference);
  let wrong = |problem: Problem| {
    let text = format!("endpointPickerRef: {}", problem.message);
    Problem::new("InvalidExtensionRef", text)
  };
  found.map(Some).map_err(wrong)
}

/// The servers of a pool, with the state that each has for the gateway.
pub(crate) fn servers(world: &World, pool: &InferencePool) -> BTreeMap<String, &'static str> {
  let namespace = key_of(&pool.metadata).0;
  let wanted = &pool.spec.selector.match_labels;
  let fits = |pod: &&Pod| {
    let labels = pod.metadata.labels.as_ref();
    pod.metadata.namespace.as_ref() == Some(&namespace)
      && !wanted.is_empty()
      && wanted
        .iter()
        .all(|(name, value)| labels.and_then(|all| all.get(name)) == Some(value))
  };
  let mut servers = BTreeMap::new();
  for pod in world.pods.iter().filter(fits) {
    let status = pod.status.as_ref();
    let conditions = status.and_then(|status| status.conditions.as_ref());
    let is_ready = conditions.into_iter().flatten().any(|one| {
      // Kubernetes keeps it true while the pod stops and still answers.
      one.type_ == "Ready" && one.status == "True"
    });
    let address = status.and_then(|status| status.pod_ip.as_deref());
    let address = address.and_then(|address| address.parse::<std::net::IpAddr>().ok());
    let (true, Some(address)) = (is_ready, address) else {
      continue;
    };
    let is_ending = pod.metadata.deletion_timestamp.is_some();
    let state = if is_ending { "drain" } else { "enabled" };
    for port in &pool.spec.target_ports {
      let address = std::net::SocketAddr::new(address, port.number);
      servers.insert(address.to_string(), state);
    }
  }
  if servers.values().all(|state| *state == "drain") {
    // Better than nobody.
    servers.values_mut().for_each(|state| *state = "enabled");
  }
  servers
}

/// The statuses of all pools. `users` says which gateways have a route to one.
pub(crate) fn statuses(
  world: &World,
  users: &BTreeMap<Key, BTreeSet<Key>>,
) -> impl Iterator<Item = StatusChange> {
  world.inference_pools.iter().map(|pool| {
    let key = key_of(&pool.metadata);
    let generation = pool.metadata.generation;
    let resolved = find_picker(world, pool).map(drop);
    let conditions = [
      condition("Accepted", &Ok(()), "Accepted", generation),
      condition("ResolvedRefs", &resolved, "ResolvedRefs", generation),
    ];
    let gateways = users.get(&key).into_iter().flatten().take(MOST_PARENTS);
    let parents = gateways.map(|gateway| {
      let gateway = ObjectRef {
        group: Some(GROUP.to_owned()),
        kind: Some("Gateway".to_owned()),
        namespace: Some(gateway.0.clone()),
        name: gateway.1.clone(),
        ..ObjectRef::default()
      };
      parent(&gateway, &conditions)
    });
    StatusChange::Route {
      kind: "InferencePool",
      parents: parents.collect(),
      key,
    }
  })
}
