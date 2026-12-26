use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use limentin_kube_api::{GROUP, ObjectRef};

use crate::host::{covers, precision, shared};
use crate::listener::{Listener, Owner};
use crate::status::Problem;
use crate::world::{Key, World};

/// What all kinds of routes have.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Head<'a> {
  pub kind: &'static str,
  pub meta: &'a ObjectMeta,
  pub parents: &'a [ObjectRef],
  pub hosts: &'a [String],
}

impl<'a> Head<'a> {
  pub fn namespace(&self) -> &'a str {
    self.meta.namespace.as_deref().unwrap_or("")
  }

  /// The closest of its own hosts, which says how the route compares to others for a host.
  pub fn closest_host(&self, host: Option<&str>) -> Option<&'a str> {
    let hosts = self.hosts.iter().map(String::as_str);
    hosts
      .filter(|one| covers(Some(one), host))
      .max_by_key(|one| precision(Some(one)))
  }
}

/// A listener that a route uses, and the hosts that it answers for there.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Place {
  pub listener: usize,
  pub hosts: Vec<Option<String>>,
}

/// Whether a reference of a route leads to this gateway, and there to the listeners of whom.
pub(crate) fn leads_to(
  parent: &ObjectRef,
  route_namespace: &str,
  gateway: &Key,
  sets: &[Key],
) -> Option<Owner> {
  if parent.group.as_deref().unwrap_or(GROUP) != GROUP {
    return None;
  }
  let namespace = parent.namespace.as_deref().unwrap_or(route_namespace);
  let is = |key: &Key| key.0 == namespace && key.1 == parent.name;
  match parent.kind.as_deref().unwrap_or("Gateway") {
    "Gateway" => is(gateway).then_some(Owner::Gateway),
    "ListenerSet" => sets.iter().find(|key| is(key)).cloned().map(Owner::Set),
    _ => None,
  }
}

/// The listeners that a route gets with one of its references.
pub(crate) fn attach(
  world: &World,
  route: &Head<'_>,
  parent: &ObjectRef,
  owner: &Owner,
  listeners: &[Listener<'_>],
) -> Result<Vec<Place>, Problem> {
  let named: Vec<(usize, &Listener<'_>)> = listeners
    .iter()
    .enumerate()
    .filter(|(_, one)| {
      one.owner == *owner
        && parent
          .section_name
          .as_ref()
          .is_none_or(|name| *name == one.spec.name)
        && parent.port.is_none_or(|port| port == one.spec.port)
    })
    .collect();
  if named.is_empty() {
    return Err(Problem::new(
      "NoMatchingParent",
      "no listener there has this name and port",
    ));
  }
  let allowed: Vec<_> = named
    .into_iter()
    .filter(|(_, one)| one.allows(world, route.kind, route.namespace()))
    .collect();
  if allowed.is_empty() {
    return Err(Problem::new(
      "NotAllowedByListeners",
      format!(
        "no listener there takes a {} from namespace {}",
        route.kind,
        route.namespace()
      ),
    ));
  }
  let places: Vec<Place> = allowed
    .into_iter()
    .map(|(number, one)| Place {
      listener: number,
      hosts: shared(one.host.as_deref(), route.hosts),
    })
    .filter(|place| !place.hosts.is_empty())
    .collect();
  if places.is_empty() {
    return Err(Problem::new(
      "NoMatchingListenerHostname",
      "no listener there has one of its hosts",
    ));
  }
  Ok(places)
}
