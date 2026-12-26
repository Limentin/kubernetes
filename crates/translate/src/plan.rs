use std::collections::{BTreeMap, BTreeSet};

use limentin_kube_api::{
  Address, CONTROLLER, Gateway, GatewayClass, GatewayParametersSpec, GatewayStatus, ListenerSet,
  ListenerSetStatus, OWN_GROUP, ObjectRef,
};
use serde_json::Value;

use crate::attach::{Head, attach, leads_to};
use crate::files::{Files, hash};
use crate::gateway::{Attached, Routes, Writer, Written, drain_seconds, http_head, sorted};
use crate::http::{self, Route};
use crate::inference::{self, find_inference, is_inference};
use crate::listener::{Listener, Owner, find_pair, listeners, sets_of};
use crate::names::peers_of;
use crate::policy::{BackendPolicies, RoutePolicies, TlsPolicies, route_key};
use crate::pool::{Pools, find_service};
use crate::status::{Problem, StatusChange, condition, parent, stated};
use crate::world::{Key, Report, World, key_of};

/// What the controller has to bring about.
#[derive(Debug, Default)]
pub struct Plan {
  pub gateways: BTreeMap<Key, GatewayPlan>,
  pub statuses: Vec<StatusChange>,
}

/// What one gateway needs.
#[derive(Debug)]
pub struct GatewayPlan {
  pub uid: String,
  /// In TOML.
  pub config: String,
  pub files: Files,
  /// Changes with the config.
  pub version: String,
  /// The generations of the gateway and its listener sets that this config is made from.
  pub generations: BTreeMap<String, i64>,
  /// What the service needs, with `true` for UDP.
  pub ports: BTreeSet<(u16, bool)>,
  /// The addresses that the gateway should get.
  pub addresses: Vec<String>,
  pub labels: BTreeMap<String, String>,
  pub annotations: BTreeMap<String, String>,
  pub parameters: GatewayParametersSpec,
  pub drain_seconds: u32,
}

/// The features of the Gateway API that work, by the names of its official tests.
const FEATURES: [&str; 49] = [
  "BackendTLSPolicy",
  "BackendTLSPolicySANValidation",
  "GRPCRoute",
  "GRPCRouteNamedRouteRule",
  "GRPCRouteRequestHeaderModifier",
  "Gateway",
  "GatewayAddressEmpty",
  "GatewayBackendClientCertificate",
  "GatewayFrontendClientCertificateValidation",
  "GatewayFrontendClientCertificateValidationInsecureFallback",
  "GatewayHTTPListenerIsolation",
  "GatewayHTTPSListenerDetectMisdirectedRequests",
  "GatewayInfrastructure",
  "GatewayPort8080",
  "GatewayRouteHostnameIntersectionPrecedence",
  "GatewayStaticAddresses",
  "HTTPRoute",
  "HTTPRoute303RedirectStatusCode",
  "HTTPRoute307RedirectStatusCode",
  "HTTPRoute308RedirectStatusCode",
  "HTTPRouteBackendProtocolH2C",
  "HTTPRouteBackendProtocolWebSocket",
  "HTTPRouteBackendRequestHeaderModification",
  "HTTPRouteBackendTimeout",
  "HTTPRouteBackendURLRewrite",
  "HTTPRouteCORS",
  "HTTPRouteHostRewrite",
  "HTTPRouteMethodMatching",
  "HTTPRouteNamedRouteRule",
  "HTTPRouteParentRefPort",
  "HTTPRoutePathRedirect",
  "HTTPRoutePathRewrite",
  "HTTPRoutePortRedirect",
  "HTTPRouteQueryParamMatching",
  "HTTPRouteRequestMirror",
  "HTTPRouteRequestMultipleMirrors",
  "HTTPRouteRequestPercentageMirror",
  "HTTPRouteRequestTimeout",
  "HTTPRouteResponseHeaderModification",
  "HTTPRouteRetryCodes",
  "HTTPRouteRetryConnectionError",
  "HTTPRouteSchemeRedirect",
  "ListenerSet",
  "ReferenceGrant",
  "TCPRoute",
  "TLSRoute",
  "TLSRouteModeMixed",
  "TLSRouteModeTerminate",
  "UDPRoute",
];

/// A gateway of ours while its plan is made.
struct Draft<'a> {
  key: Key,
  gateway: &'a Gateway,
  sets: Vec<&'a ListenerSet>,
  refused_sets: Vec<&'a ListenerSet>,
  set_keys: Vec<Key>,
  listeners: Vec<Listener<'a>>,
  files: Files,
  parameters: Result<GatewayParametersSpec, Problem>,
  routes: Routes<'a>,
}

/// Makes the configs of all gateways of our classes, and the statuses of everything that is about
/// them.
#[must_use]
pub fn translate(world: &World) -> Plan {
  let tls = TlsPolicies::new(world);
  let backend_policies = BackendPolicies::new(world);
  let route_policies = RoutePolicies::new(world);
  let mut plan = Plan::default();
  let mut classes = BTreeMap::new();
  for class in world.classes.iter() {
    if class.spec.controller_name == CONTROLLER {
      let name = class.metadata.name.clone().unwrap_or_default();
      plan.statuses.push(class_status(world, class, &name));
      classes.insert(name, class);
    }
  }
  let mut drafts: Vec<Draft<'_>> = Vec::new();
  for gateway in world.gateways.iter() {
    let Some(class) = classes.get(&gateway.spec.gateway_class_name) else {
      continue;
    };
    let (sets, refused_sets) = sets_of(world, gateway);
    let mut files = Files::default();
    drafts.push(Draft {
      key: key_of(&gateway.metadata),
      gateway,
      set_keys: sets.iter().map(|set| key_of(&set.metadata)).collect(),
      listeners: listeners(world, gateway, &sets, &mut files),
      sets,
      refused_sets,
      files,
      parameters: parameters(world, gateway, class),
      routes: Routes::default(),
    });
  }
  let users = add_routes(world, &mut drafts, &mut plan.statuses);
  plan.statuses.extend(inference::statuses(world, &users));

  // Which gateways use a service, or a route. Their policies say so.
  let mut users: BTreeMap<Key, Vec<Key>> = BTreeMap::new();
  for draft in drafts {
    for attached in &draft.routes.requests {
      let key = route_key(attached.head.kind, &key_of(attached.head.meta));
      users.entry(key).or_default().push(draft.key.clone());
    }
    let key = draft.key.clone();
    let (services, gateway) = finish(
      world,
      draft,
      (&tls, &backend_policies, &route_policies),
      &mut plan.statuses,
    );
    for service in services {
      users.entry(service).or_default().push(key.clone());
    }
    plan.gateways.extend(gateway.map(|gateway| (key, gateway)));
  }
  plan.statuses.extend(tls.statuses(&users));
  plan.statuses.extend(backend_policies.statuses(&users));
  plan.statuses.extend(route_policies.statuses(&users));
  plan
}

fn class_status(world: &World, class: &GatewayClass, name: &str) -> StatusChange {
  let parameters = class.spec.parameters_ref.as_ref();
  let accepted = parameters.map_or(Ok(()), |reference| {
    let namespace = reference.namespace.as_deref().unwrap_or("");
    find_parameters(world, reference, namespace).map(drop)
  });
  let generation = class.metadata.generation;
  StatusChange::Class {
    name: name.to_owned(),
    conditions: vec![condition("Accepted", &accepted, "Accepted", generation)],
    features: FEATURES.to_vec(),
  }
}

fn find_parameters(
  world: &World,
  reference: &ObjectRef,
  namespace: &str,
) -> Result<GatewayParametersSpec, Problem> {
  let wrong = |text: String| Err(Problem::new("InvalidParameters", text));
  let (group, kind) = (reference.group.as_deref(), reference.kind.as_deref());
  if (group, kind) != (Some(OWN_GROUP), Some("GatewayParameters")) {
    return wrong(format!(
      "parametersRef needs the group {OWN_GROUP} and the kind GatewayParameters"
    ));
  }
  match world.parameters.get(namespace, &reference.name) {
    Some(parameters) => Ok(parameters.spec.clone()),
    None => wrong(format!(
      "there are no GatewayParameters {namespace}/{}",
      reference.name
    )),
  }
}

/// The ones of the gateway itself, or else those of its class.
fn parameters(
  world: &World,
  gateway: &Gateway,
  class: &GatewayClass,
) -> Result<GatewayParametersSpec, Problem> {
  let own = gateway.spec.infrastructure.as_ref();
  if let Some(reference) = own.and_then(|own| own.parameters_ref.as_ref()) {
    let namespace = gateway.metadata.namespace.as_deref().unwrap_or("");
    return find_parameters(world, reference, namespace);
  }
  let Some(reference) = &class.spec.parameters_ref else {
    return Ok(GatewayParametersSpec::default());
  };
  let namespace = reference.namespace.as_deref().unwrap_or("");
  find_parameters(world, reference, namespace)
}

/// Gives every route to the listeners that it names, and says in its status how that went.
/// Returns which gateways have a route to an inference pool.
fn add_routes<'a>(
  world: &'a World,
  drafts: &mut [Draft<'a>],
  statuses: &mut Vec<StatusChange>,
) -> BTreeMap<Key, BTreeSet<Key>> {
  let mut users: BTreeMap<Key, BTreeSet<Key>> = BTreeMap::new();
  let mut requests: Vec<(Head<'a>, Route<'a>)> = Vec::new();
  let http = world.http_routes.iter();
  requests.extend(http.map(|route| (http_head(route), Route::Http(route))));
  requests.extend(world.grpc_routes.iter().map(|route| {
    let head = Head {
      kind: "GRPCRoute",
      meta: &route.metadata,
      parents: &route.spec.parent_refs,
      hosts: &route.spec.hostnames,
    };
    (head, Route::Grpc(route))
  }));
  for (head, route) in sorted(requests) {
    let health = http::check(world, route);
    let places = place(world, &head, drafts, &health, statuses);
    for (number, places) in places {
      if let Some(draft) = drafts.get_mut(number) {
        for pool in inference_pools(world, &head, route) {
          users.entry(pool).or_default().insert(draft.key.clone());
        }
        draft.routes.requests.push(Attached {
          route,
          head,
          places,
        });
      }
    }
  }

  let mut streams = Vec::new();
  streams.extend(world.tls_routes.iter().map(|route| {
    let head = Head {
      kind: "TLSRoute",
      meta: &route.metadata,
      parents: &route.spec.parent_refs,
      hosts: &route.spec.hostnames,
    };
    (head, route.spec.rules.as_slice())
  }));
  streams.extend(world.tcp_routes.iter().map(|route| {
    let head = Head {
      kind: "TCPRoute",
      meta: &route.metadata,
      parents: &route.spec.parent_refs,
      hosts: &[],
    };
    (head, route.spec.rules.as_slice())
  }));
  streams.extend(world.udp_routes.iter().map(|route| {
    let head = Head {
      kind: "UDPRoute",
      meta: &route.metadata,
      parents: &route.spec.parent_refs,
      hosts: &[],
    };
    (head, route.spec.rules.as_slice())
  }));
  for (head, rules) in sorted(streams) {
    let backends = rules.iter().flat_map(|rule| &rule.backend_refs);
    let mut resolved = Ok(());
    for backend in backends {
      let found = find_service(world, head.kind, head.namespace(), &backend.object);
      resolved = resolved.and(found.map(|_| ()));
    }
    let health = http::Health {
      resolved,
      left_out: None,
    };
    let places = place(world, &head, drafts, &health, statuses);
    for (number, places) in places {
      if let Some(draft) = drafts.get_mut(number) {
        draft.routes.streams.push(Attached {
          route: rules,
          head,
          places,
        });
      }
    }
  }
  users
}

/// The inference pools that a route may send something to.
fn inference_pools<'a>(
  world: &'a World,
  head: &Head<'a>,
  route: Route<'a>,
) -> impl Iterator<Item = Key> {
  let (kind, namespace) = (head.kind, head.namespace());
  let backends = route.backends().into_iter();
  backends
    .filter(move |one| is_inference(kind, one))
    .filter_map(move |one| find_inference(world, kind, namespace, one).ok())
    .map(|pool| key_of(&pool.metadata))
}

/// The listeners that a route gets, by the number of the draft.
fn place(
  world: &World,
  head: &Head<'_>,
  drafts: &mut [Draft<'_>],
  health: &http::Health,
  statuses: &mut Vec<StatusChange>,
) -> BTreeMap<usize, Vec<crate::attach::Place>> {
  let mut all: BTreeMap<usize, Vec<crate::attach::Place>> = BTreeMap::new();
  let mut parents: Vec<Value> = Vec::new();
  let generation = head.meta.generation;
  for reference in head.parents {
    for (number, draft) in drafts.iter_mut().enumerate() {
      let owner = leads_to(reference, head.namespace(), &draft.key, &draft.set_keys);
      let Some(owner) = owner else { continue };
      let accepted = match &health.left_out {
        Some((true, problem)) => Err(problem.clone()),
        _ => attach(world, head, reference, &owner, &draft.listeners),
      };
      let result = accepted.as_ref().map(|_| ()).map_err(Clone::clone);
      let mut conditions = vec![
        condition("Accepted", &result, "Accepted", generation),
        condition("ResolvedRefs", &health.resolved, "ResolvedRefs", generation),
      ];
      if let Some((false, problem)) = &health.left_out {
        let (reason, message) = (problem.reason, problem.message.as_str());
        conditions.push(stated(
          "PartiallyInvalid",
          true,
          reason,
          message,
          generation,
        ));
      }
      parents.push(parent(reference, &conditions));
      let Ok(places) = accepted else { continue };
      let of_gateway = all.entry(number).or_default();
      for place in places {
        // Two references can lead to the same listener.
        if of_gateway.iter().any(|one| one.listener == place.listener) {
          continue;
        }
        if let Some(listener) = draft.listeners.get_mut(place.listener) {
          listener.attached += 1;
        }
        of_gateway.push(place);
      }
    }
  }
  statuses.push(StatusChange::Route {
    kind: head.kind,
    key: key_of(head.meta),
    parents,
  });
  all
}

type Policies<'a> = (
  &'a TlsPolicies<'a>,
  &'a BackendPolicies<'a>,
  &'a RoutePolicies<'a>,
);

/// The config and the status of one gateway, and the services that it uses.
fn finish(
  world: &World,
  mut draft: Draft<'_>,
  (tls, backend_policies, route_policies): Policies<'_>,
  statuses: &mut Vec<StatusChange>,
) -> (BTreeSet<Key>, Option<GatewayPlan>) {
  let gateway = draft.gateway;
  let namespace = draft.key.0.as_str();
  let of_backends = gateway
    .spec
    .tls
    .as_ref()
    .and_then(|tls| tls.backend.as_ref());
  let reference = of_backends.and_then(|one| one.client_certificate_ref.as_ref());
  let mut resolved = Ok(());
  let mut certificate = None;
  if let Some(reference) = reference {
    match find_pair(world, "Gateway", namespace, reference) {
      Ok(pair) => {
        let chain = draft.files.add(&pair.chain, "pem");
        certificate = Some((chain, draft.files.add(&pair.key, "key")));
      }
      Err(problem) => {
        let reason = match problem.reason {
          "InvalidCertificateRef" => "InvalidClientCertificateRef",
          reason => reason,
        };
        resolved = Err(Problem::new(reason, problem.message));
      }
    }
  }
  let empty = Report::default();
  let report = world.reports.get(&draft.key).unwrap_or(&empty);
  let accepted = is_accepted(&draft);
  let works = is_programmed(gateway, report, &accepted);
  let status = gateway_status(&draft, report, &accepted, &works, resolved);
  statuses.push(StatusChange::Gateway {
    key: draft.key.clone(),
    status: Box::new(status),
  });
  for set in &draft.sets {
    let key = key_of(&set.metadata);
    let status = set_status(&draft, set, &key, report, &works);
    statuses.push(StatusChange::ListenerSet { key, status });
  }
  for set in &draft.refused_sets {
    let text = "the gateway doesn't let listener sets of this namespace in";
    let problem = Err(Problem::new("NotAllowed", text));
    let generation = set.metadata.generation;
    let conditions = vec![
      condition("Accepted", &problem, "Accepted", generation),
      condition("Programmed", &problem, "Programmed", generation),
    ];
    statuses.push(StatusChange::ListenerSet {
      key: key_of(&set.metadata),
      status: ListenerSetStatus {
        conditions,
        listeners: Vec::new(),
      },
    });
  }

  let Ok(parameters) = &draft.parameters else {
    return (BTreeSet::new(), None);
  };
  if accepted
    .as_ref()
    .is_err_and(|problem| problem.reason == "UnsupportedAddress")
  {
    return (BTreeSet::new(), None);
  }
  let uid = gateway.metadata.uid.as_deref().unwrap_or_default();
  let written = Writer {
    listeners: &draft.listeners,
    routes: &draft.routes,
    parameters,
    policies: route_policies,
    pools: Pools::new(world, tls, backend_policies, certificate),
    cookie_secret: hash(format!("cookies {} {uid}", world.secret).as_bytes()),
    cluster_secret: hash(format!("cluster {} {uid}", world.secret).as_bytes()),
    peers: format!("{}.{}.svc", peers_of(&draft.key.1), draft.key.0),
    files: draft.files.clone(),
  }
  .write();
  let services = written.services.clone();
  (services, Some(gateway_plan(&draft, parameters, written)))
}

fn gateway_plan(
  draft: &Draft<'_>,
  parameters: &GatewayParametersSpec,
  written: Written,
) -> GatewayPlan {
  let gateway = draft.gateway;
  let metas = std::iter::once(&gateway.metadata).chain(draft.sets.iter().map(|set| &set.metadata));
  let generation = |meta: &k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta| {
    Some((meta.uid.clone()?, meta.generation?))
  };
  // JSON keeps the order of its names, so the same config always is the same text.
  let config = toml::to_string(&written.config).unwrap_or_default();
  let infrastructure = gateway.spec.infrastructure.clone().unwrap_or_default();
  GatewayPlan {
    uid: gateway.metadata.uid.clone().unwrap_or_default(),
    version: hash(config.as_bytes()),
    config,
    files: written.files,
    generations: metas.filter_map(generation).collect(),
    ports: written.ports,
    addresses: gateway
      .spec
      .addresses
      .iter()
      .filter_map(|address| address.value.clone())
      .filter(|value| !value.is_empty())
      .collect(),
    labels: infrastructure.labels,
    annotations: infrastructure.annotations,
    drain_seconds: drain_seconds(parameters),
    parameters: parameters.clone(),
  }
}

fn is_accepted(draft: &Draft<'_>) -> Result<(), Problem> {
  if let Err(problem) = &draft.parameters {
    return Err(problem.clone());
  }
  let mut addresses = draft.gateway.spec.addresses.iter();
  let is_known = |kind: &str| matches!(kind, "IPAddress" | "Hostname");
  let strange = addresses.find(|address| !is_known(address.kind.as_deref().unwrap_or("IPAddress")));
  if let Some(address) = strange {
    let kind = address.kind.as_deref().unwrap_or_default();
    let text = format!("an address of the type {kind} isn't known, only IPAddress and Hostname");
    return Err(Problem::new("UnsupportedAddress", text));
  }
  let mut own = draft.listeners.iter();
  if !draft.gateway.spec.listeners.is_empty()
    && !own.any(|one| one.owner == Owner::Gateway && one.is_accepted())
  {
    let text = "no listener of the gateway is valid";
    return Err(Problem::new("ListenersNotValid", text));
  }
  Ok(())
}

/// Whether the newest form of an object is in use.
fn in_use(report: &Report, uid: Option<&String>, generation: Option<i64>) -> bool {
  let used = uid.and_then(|uid| report.in_use.get(uid));
  used.copied() >= generation && used.is_some()
}

fn is_programmed(
  gateway: &Gateway,
  report: &Report,
  accepted: &Result<(), Problem>,
) -> Result<(), Problem> {
  if let Err(problem) = accepted {
    return Err(Problem::new("Invalid", problem.message.clone()));
  }
  if let Some(error) = &report.refused {
    return Err(Problem::new(
      "Invalid",
      format!("the gateway keeps its last good config, because of the new one: {error}"),
    ));
  }
  let meta = &gateway.metadata;
  if !in_use(report, meta.uid.as_ref(), meta.generation) {
    return Err(Problem::new(
      "Pending",
      "no copy of the gateway has this config yet",
    ));
  }
  let wanted = gateway.spec.addresses.iter();
  let wanted = wanted.filter_map(|address| address.value.as_ref());
  let missing: Vec<&str> = wanted
    .filter(|value| !value.is_empty() && !report.addresses.contains(*value))
    .map(String::as_str)
    .collect();
  if !missing.is_empty() {
    let text = format!(
      "the cluster didn't give it the address {}",
      missing.join(", ")
    );
    return Err(Problem::new("AddressNotUsable", text));
  }
  if report.addresses.is_empty() {
    let text = "its service has no address yet";
    return Err(Problem::new("AddressNotAssigned", text));
  }
  Ok(())
}

fn gateway_status(
  draft: &Draft<'_>,
  report: &Report,
  accepted: &Result<(), Problem>,
  works: &Result<(), Problem>,
  resolved: Result<(), Problem>,
) -> GatewayStatus {
  let gateway = draft.gateway;
  let generation = gateway.metadata.generation;
  let own = || {
    let own = draft.listeners.iter();
    own.filter(|one| one.owner == Owner::Gateway)
  };
  let good = if own().all(Listener::is_accepted) {
    "Accepted"
  } else {
    "ListenersNotValid"
  };
  let resolved = resolved.and_then(|()| {
    if own().all(Listener::is_resolved) {
      return Ok(());
    }
    let text = "a listener names something that can't be used";
    Err(Problem::new("ListenersNotResolved", text))
  });
  let mut conditions = vec![
    condition("Accepted", accepted, good, generation),
    condition("Programmed", works, "Programmed", generation),
    condition("ResolvedRefs", &resolved, "ResolvedRefs", generation),
  ];
  if own().any(|one| one.clients.as_ref().is_some_and(|clients| clients.insecure)) {
    conditions.push(stated(
      "InsecureFrontendValidationMode",
      true,
      "ConfigurationChanged",
      "clients get in without a valid certificate",
      generation,
    ));
  }
  let address = |value: &String| Address {
    kind: Some(
      if value.parse::<std::net::IpAddr>().is_ok() {
        "IPAddress"
      } else {
        "Hostname"
      }
      .to_owned(),
    ),
    value: Some(value.clone()),
  };
  let attached = draft
    .set_keys
    .iter()
    .filter(|key| {
      let mut all = draft.listeners.iter();
      all.any(|one| one.owner == Owner::Set((*key).clone()) && one.is_accepted())
    })
    .count();
  GatewayStatus {
    addresses: report.addresses.iter().map(address).collect(),
    conditions,
    listeners: own().map(|one| one.status(works)).collect(),
    attached_listener_sets: Some(i32::try_from(attached).unwrap_or(i32::MAX)),
  }
}

fn set_status(
  draft: &Draft<'_>,
  set: &ListenerSet,
  key: &Key,
  report: &Report,
  gateway_works: &Result<(), Problem>,
) -> ListenerSetStatus {
  let owner = Owner::Set(key.clone());
  let own = || draft.listeners.iter().filter(|one| one.owner == owner);
  let meta = &set.metadata;
  let accepted = if own().any(Listener::is_served) {
    Ok(())
  } else {
    let text = "none of its listeners is valid";
    Err(Problem::new("ListenersNotValid", text))
  };
  let works = accepted.clone().and_then(|()| {
    if in_use(report, meta.uid.as_ref(), meta.generation) {
      return gateway_works.clone();
    }
    let text = "no copy of the gateway has these listeners yet";
    Err(Problem::new("Pending", text))
  });
  let generation = meta.generation;
  ListenerSetStatus {
    conditions: vec![
      condition("Accepted", &accepted, "Accepted", generation),
      condition("Programmed", &works, "Programmed", generation),
    ],
    listeners: own().map(|one| one.status(&works)).collect(),
  }
}
