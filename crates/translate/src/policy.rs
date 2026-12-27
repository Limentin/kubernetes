use std::collections::BTreeMap;

use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use limentin_kube_api::{
  BackendPolicy, BackendPolicySpec, BackendTlsPolicy, GROUP, ObjectRef, RoutePolicy,
  RoutePolicySpec, Target,
};

use crate::host::is_host;
use crate::listener::find_authorities;
use crate::status::{Problem, StatusChange, ancestor, condition};
use crate::world::{Key, World, age, key_of};

/// What the gateway checks about the certificate of a server.
#[derive(Clone, Debug)]
pub(crate) struct Validation {
  pub host: String,
  pub names: Vec<String>,
  /// `None` for those that the system believes.
  pub authorities: Option<Vec<u8>>,
}

/// For how many of its targets a policy lost against an older one.
fn conflicted(lost: &[String]) -> Result<(), Problem> {
  if lost.is_empty() {
    return Ok(());
  }
  let text = format!("an older policy already is for {}", lost.join(", "));
  Err(Problem::new("Conflicted", text))
}

struct TlsPolicy<'a> {
  meta: &'a ObjectMeta,
  validation: Option<Validation>,
  accepted: Result<(), Problem>,
  resolved: Result<(), Problem>,
  services: Vec<Key>,
}

/// All objects of the kind `BackendTLSPolicy`.
pub(crate) struct TlsPolicies<'a> {
  all: Vec<TlsPolicy<'a>>,
  /// By service and name of the port. The empty name is for every port.
  by_target: BTreeMap<(Key, String), usize>,
}

impl<'a> TlsPolicies<'a> {
  pub fn new(world: &'a World) -> Self {
    let mut policies: Vec<&BackendTlsPolicy> = world.backend_tls_policies.iter().collect();
    policies.sort_by_key(|policy| age(&policy.metadata));
    let mut all = Vec::new();
    let mut by_target = BTreeMap::new();
    for (number, policy) in policies.into_iter().enumerate() {
      let namespace = policy.metadata.namespace.as_deref().unwrap_or("");
      let mut lost = Vec::new();
      let mut services = Vec::new();
      for target in &policy.spec.target_refs {
        if (
          target.group.as_deref().unwrap_or(""),
          target.kind.as_deref(),
        ) != ("", Some("Service"))
        {
          continue;
        }
        let key = (namespace.to_owned(), target.name.clone());
        services.push(key.clone());
        let place = (key, target.section_name.clone().unwrap_or_default());
        if let std::collections::btree_map::Entry::Vacant(e) = by_target.entry(place) {
          e.insert(number);
        } else {
          lost.push(format!("service {}", target.name));
        }
      }
      let (validation, resolved) = validation(world, policy, namespace);
      let (validation, wrong) = match validation {
        Ok(validation) => (Some(validation), Ok(())),
        Err(problem) => (None, Err(problem)),
      };
      let accepted = conflicted(&lost).and(wrong);
      all.push(TlsPolicy {
        meta: &policy.metadata,
        validation,
        accepted,
        resolved,
        services,
      });
    }
    Self { all, by_target }
  }

  /// An error is a policy that nobody can follow. Then nothing may be sent at all, because without
  /// TLS everybody could read it.
  pub fn of(&self, service: &Key, port: Option<&str>) -> Option<Result<&Validation, ()>> {
    let find = |port: &str| self.by_target.get(&(service.clone(), port.to_owned()));
    let number = port.and_then(find).or_else(|| find(""))?;
    let policy = self.all.get(*number)?;
    Some(policy.validation.as_ref().ok_or(()))
  }

  /// `users` says which gateways send something to a service.
  pub fn statuses(&self, users: &BTreeMap<Key, Vec<Key>>) -> impl Iterator<Item = StatusChange> {
    self.all.iter().map(|policy| {
      let generation = policy.meta.generation;
      let conditions = [
        condition("Accepted", &policy.accepted, "Accepted", generation),
        condition("ResolvedRefs", &policy.resolved, "ResolvedRefs", generation),
      ];
      StatusChange::Policy {
        kind: "BackendTLSPolicy",
        key: key_of(policy.meta),
        ancestors: gateways_of(&policy.services, users)
          .iter()
          .map(|gateway| ancestor(gateway, &conditions))
          .collect(),
      }
    })
  }
}

/// The API has room for 16.
fn gateways_of(services: &[Key], users: &BTreeMap<Key, Vec<Key>>) -> Vec<Key> {
  let mut gateways: Vec<Key> = services
    .iter()
    .filter_map(|service| users.get(service))
    .flatten()
    .cloned()
    .collect();
  gateways.sort();
  gateways.dedup();
  gateways.truncate(16);
  gateways
}

fn validation(
  world: &World,
  policy: &BackendTlsPolicy,
  namespace: &str,
) -> (Result<Validation, Problem>, Result<(), Problem>) {
  let wanted = &policy.spec.validation;
  let mut resolved = Ok(());
  let mut pem = Vec::new();
  for reference in &wanted.ca_certificate_refs {
    let reference = ObjectRef {
      namespace: None,
      ..reference.clone()
    };
    let found = find_authorities(world, GROUP, "BackendTLSPolicy", namespace, &reference);
    match found {
      Ok(one) => pem.extend(one),
      Err(problem) => {
        let reason = match problem.reason {
          "InvalidCACertificateKind" => "InvalidKind",
          reason => reason,
        };
        resolved = resolved.and(Err(Problem::new(reason, problem.message)));
      }
    }
  }
  let believes_system = wanted.ca_certificate_refs.is_empty()
    && wanted
      .well_known
      .as_deref()
      .is_some_and(|one| one == "System");
  if pem.is_empty() && !believes_system {
    let text = "no authority for the certificate of the server is valid";
    let problem = Problem::new("NoValidCACertificate", text);
    return (Err(problem), resolved);
  }
  let names = wanted.subject_alt_names.iter();
  let names = names.filter_map(|name| name.uri.clone().or_else(|| name.hostname.clone()));
  let names: Vec<String> = names.collect();
  if let Some(name) = names.iter().find(|name| !is_name(name)) {
    let text = format!("subjectAltNames: {name:?} is not a name that the gateway can look for");
    return (Err(Problem::new("Invalid", text)), resolved);
  }
  let validation = Validation {
    host: wanted.hostname.clone(),
    names,
    authorities: (!pem.is_empty()).then_some(pem),
  };
  (Ok(validation), resolved)
}

/// A host, or an address such as `spiffe://cluster.local/ns/shop`, as the gateway reads it.
fn is_name(name: &str) -> bool {
  is_host(name)
    || name
      .parse::<http::Uri>()
      .is_ok_and(|uri| uri.scheme().is_some())
}

/// A policy of our own, and whether it lost against older ones.
pub(crate) struct Own<'a, S> {
  pub meta: &'a ObjectMeta,
  pub spec: &'a S,
  lost: Vec<String>,
  targets: Vec<Key>,
}

/// All objects of the kind `BackendPolicy`.
pub(crate) struct BackendPolicies<'a> {
  all: Vec<Own<'a, BackendPolicySpec>>,
  by_service: BTreeMap<Key, usize>,
}

impl<'a> BackendPolicies<'a> {
  pub fn new(world: &'a World) -> Self {
    let mut policies: Vec<&BackendPolicy> = world.backend_policies.iter().collect();
    policies.sort_by_key(|policy| age(&policy.metadata));
    let mut all = Vec::new();
    let mut by_service = BTreeMap::new();
    for (number, policy) in policies.into_iter().enumerate() {
      let mut own = Own {
        meta: &policy.metadata,
        spec: &policy.spec,
        lost: Vec::new(),
        targets: Vec::new(),
      };
      let targets = policy.spec.target_refs.iter();
      for target in targets.filter(|target| target.group.is_empty() && target.kind == "Service") {
        let key = (key_of(&policy.metadata).0, target.name.clone());
        own.targets.push(key.clone());
        if let std::collections::btree_map::Entry::Vacant(e) = by_service.entry(key) {
          e.insert(number);
        } else {
          own.lost.push(format!("service {}", target.name));
        }
      }
      all.push(own);
    }
    Self { all, by_service }
  }

  pub fn of(&self, service: &Key) -> Option<&BackendPolicySpec> {
    let policy = self.all.get(*self.by_service.get(service)?)?;
    Some(policy.spec)
  }

  pub fn statuses(&self, users: &BTreeMap<Key, Vec<Key>>) -> impl Iterator<Item = StatusChange> {
    statuses("BackendPolicy", &self.all, users)
  }
}

fn statuses<S>(
  kind: &'static str,
  all: &[Own<'_, S>],
  users: &BTreeMap<Key, Vec<Key>>,
) -> impl Iterator<Item = StatusChange> {
  all.iter().map(move |policy| {
    let accepted = conflicted(&policy.lost);
    let conditions = [condition(
      "Accepted",
      &accepted,
      "Accepted",
      policy.meta.generation,
    )];
    StatusChange::Policy {
      kind,
      key: key_of(policy.meta),
      ancestors: gateways_of(&policy.targets, users)
        .iter()
        .map(|gateway| ancestor(gateway, &conditions))
        .collect(),
    }
  })
}

/// All objects of the kind `RoutePolicy`.
pub(crate) struct RoutePolicies<'a> {
  all: Vec<Own<'a, RoutePolicySpec>>,
  /// By the route and the name of one rule. The empty name is for all rules.
  by_target: BTreeMap<(Key, String), usize>,
}

/// A route as the key of a policy. Two kinds can have routes with the same name.
pub(crate) fn route_key(kind: &str, route: &Key) -> Key {
  (route.0.clone(), format!("{kind}/{}", route.1))
}

impl<'a> RoutePolicies<'a> {
  pub fn new(world: &'a World) -> Self {
    let mut policies: Vec<&RoutePolicy> = world.route_policies.iter().collect();
    policies.sort_by_key(|policy| age(&policy.metadata));
    let mut all = Vec::new();
    let mut by_target = BTreeMap::new();
    for (number, policy) in policies.into_iter().enumerate() {
      let mut own = Own {
        meta: &policy.metadata,
        spec: &policy.spec,
        lost: Vec::new(),
        targets: Vec::new(),
      };
      let is_route = |target: &&Target| {
        target.group == GROUP && matches!(target.kind.as_str(), "HTTPRoute" | "GRPCRoute")
      };
      for target in policy.spec.target_refs.iter().filter(is_route) {
        let route = (key_of(&policy.metadata).0, target.name.clone());
        let key = route_key(&target.kind, &route);
        own.targets.push(key.clone());
        let place = (key, target.section_name.clone().unwrap_or_default());
        if let std::collections::btree_map::Entry::Vacant(e) = by_target.entry(place) {
          e.insert(number);
        } else {
          own.lost.push(format!("{} {}", target.kind, target.name));
        }
      }
      all.push(own);
    }
    Self { all, by_target }
  }

  pub fn of(
    &self,
    kind: &str,
    route: &Key,
    rule: Option<&str>,
  ) -> Option<&Own<'a, RoutePolicySpec>> {
    let key = route_key(kind, route);
    let find = |rule: &str| self.by_target.get(&(key.clone(), rule.to_owned()));
    let number = rule.and_then(find).or_else(|| find(""))?;
    self.all.get(*number)
  }

  /// `users` says which gateways have a route, by its [`route_key`].
  pub fn statuses(&self, users: &BTreeMap<Key, Vec<Key>>) -> impl Iterator<Item = StatusChange> {
    statuses("RoutePolicy", &self.all, users)
  }
}
