use std::collections::{BTreeMap, BTreeSet};

use k8s_openapi::api::core::v1::{Service, ServicePort};
use k8s_openapi::api::discovery::v1::EndpointSlice;
use limentin_kube_api::{BackendPolicySpec, Balance, GROUP, InferencePool, ObjectRef, Retry};
use serde_json::{Map, Value, json};

use crate::duration;
use crate::files::{Files, short_hash};
use crate::inference::{self, find_inference, find_picker, is_inference};
use crate::policy::{BackendPolicies, TlsPolicies};
use crate::status::Problem;
use crate::world::{Key, Named, World, key_of};

/// The gateway takes at most so many servers in one pool.
const MOST_SERVERS: usize = 1000;
const MOST_ATTEMPTS: u32 = 100;
const LONGEST_PAUSE_MS: u32 = 10_000;

/// Where a share of the requests goes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Target {
  Pool(String),
  /// The service has no pod that could answer.
  Nobody,
  /// The reference leads nowhere.
  Wrong,
}

/// What a pool is used for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Use {
  Http,
  Grpc,
  /// The bytes of a connection.
  Stream,
  /// The same, with TLS of the client inside.
  TlsPassed,
  Udp,
}

/// What is wrong with a reference of a route.
pub(crate) fn check_backend(
  world: &World,
  route_kind: &str,
  namespace: &str,
  reference: &ObjectRef,
) -> Result<(), Problem> {
  if is_inference(route_kind, reference) {
    return find_inference(world, route_kind, namespace, reference).map(drop);
  }
  find_service(world, route_kind, namespace, reference).map(drop)
}

/// The service behind a reference of a route, and its port.
pub(crate) fn find_service<'a>(
  world: &'a World,
  route_kind: &str,
  namespace: &str,
  reference: &ObjectRef,
) -> Result<(&'a Service, &'a ServicePort), Problem> {
  let to = Named {
    group: reference.group.as_deref().unwrap_or(""),
    kind: reference.kind.as_deref().unwrap_or("Service"),
    namespace: reference.namespace.as_deref().unwrap_or(namespace),
    name: &reference.name,
  };
  let place = format!("service {}/{}", to.namespace, to.name);
  if (to.group, to.kind) != ("", "Service") {
    let text = format!("{}/{} is not a Service", to.group, to.kind);
    return Err(Problem::new("InvalidKind", text));
  }
  if !world.permits(GROUP, route_kind, namespace, to) {
    let text = format!("{place}: no ReferenceGrant there allows it");
    return Err(Problem::new("RefNotPermitted", text));
  }
  let missing = |text: &str| Problem::new("BackendNotFound", format!("{place}: {text}"));
  let service = world
    .services
    .get(to.namespace, to.name)
    .ok_or_else(|| missing("there is none"))?;
  let spec = service.spec.as_ref();
  if spec.and_then(|spec| spec.type_.as_deref()) == Some("ExternalName") {
    return Err(missing(
      "its type ExternalName could lead anywhere, so it isn't used",
    ));
  }
  let number = reference
    .port
    .ok_or_else(|| missing("the route has to name a port"))?;
  let wanted = if route_kind == "UDPRoute" {
    "UDP"
  } else {
    "TCP"
  };
  let mut ports = spec
    .into_iter()
    .flat_map(|spec| spec.ports.iter().flatten());
  let port = ports.find(|port| {
    port.port == i32::from(number) && port.protocol.as_deref().unwrap_or("TCP") == wanted
  });
  let port = port.ok_or_else(|| missing(&format!("it has no {wanted} port {number}")))?;
  Ok((service, port))
}

/// The pools of one gateway.
pub(crate) struct Pools<'a> {
  world: &'a World,
  tls: &'a TlsPolicies<'a>,
  policies: &'a BackendPolicies<'a>,
  slices: BTreeMap<Key, Vec<&'a EndpointSlice>>,
  /// What the gateway shows to servers that want a certificate: two files.
  pub certificate: Option<(String, String)>,
  made: BTreeMap<String, Value>,
  /// The services that the gateway sends something to, so that their policies can say so.
  pub services: BTreeSet<Key>,
}

impl<'a> Pools<'a> {
  pub fn new(
    world: &'a World,
    tls: &'a TlsPolicies<'a>,
    policies: &'a BackendPolicies<'a>,
    certificate: Option<(String, String)>,
  ) -> Self {
    let mut slices: BTreeMap<Key, Vec<&EndpointSlice>> = BTreeMap::new();
    for slice in world.slices.iter() {
      let labels = slice.metadata.labels.as_ref();
      if let Some(service) = labels.and_then(|all| all.get("kubernetes.io/service-name")) {
        let key = (key_of(&slice.metadata).0, service.clone());
        slices.entry(key).or_default().push(slice);
      }
    }
    Self {
      world,
      tls,
      policies,
      slices,
      certificate,
      made: BTreeMap::new(),
      services: BTreeSet::new(),
    }
  }

  pub fn target(
    &mut self,
    route_kind: &str,
    namespace: &str,
    reference: &ObjectRef,
    what_for: Use,
    retry: Option<&Retry>,
    files: &mut Files,
  ) -> Target {
    if is_inference(route_kind, reference) {
      return match find_inference(self.world, route_kind, namespace, reference) {
        Ok(pool) => self.inference(pool, retry, files),
        Err(_) => Target::Wrong,
      };
    }
    let Ok((service, port)) = find_service(self.world, route_kind, namespace, reference) else {
      return Target::Wrong;
    };
    let key = key_of(&service.metadata);
    self.services.insert(key.clone());
    let slices = self.slices.get(&key).map_or(&[][..], Vec::as_slice);
    let servers = servers(slices, port.name.as_deref().unwrap_or(""));
    let mut pool = Map::new();
    if what_for != Use::TlsPassed && what_for != Use::Udp {
      match self.tls_of(&key, port, files) {
        Ok(tls) => pool.extend(tls.map(|tls| ("tls".to_owned(), tls))),
        Err(()) => return Target::Wrong,
      }
    }
    if servers.is_empty() {
      return Target::Nobody;
    }
    let speaks_h2c = port.app_protocol.as_deref() == Some("kubernetes.io/h2c");
    if what_for == Use::Grpc || (what_for == Use::Http && speaks_h2c) {
      pool.insert("http2".to_owned(), json!(true));
    }
    if let Some(retry) = retry {
      pool.insert("retry".to_owned(), retries(retry));
    }
    let mut most = None;
    if let Some(policy) = self.policies.of(&key) {
      most = policy.connections;
      add_policy(&mut pool, policy, what_for);
    }
    // The name depends on everything but the servers. So a pool stays the same one, with its
    // counts and its open connections, while pods come and go.
    let what = format!("{what_for:?} {key:?} {} {pool:?}", port.port);
    let name = name(
      &format!("{}-{}-{}", key.0, key.1, port.port),
      what.as_bytes(),
    );
    pool.insert("name".to_owned(), json!(name));
    pool.insert("servers".to_owned(), servers_of_pool(servers, most));
    self.made.insert(name.clone(), Value::Object(pool));
    Target::Pool(name)
  }

  /// How a service wants TLS, if a policy says so. An error is a policy that can't be used.
  fn tls_of(&self, key: &Key, port: &ServicePort, files: &mut Files) -> Result<Option<Value>, ()> {
    let Some(validation) = self.tls.of(key, port.name.as_deref()) else {
      return Ok(None);
    };
    let validation = validation?;
    let mut tls = Map::new();
    tls.insert("name".to_owned(), json!(validation.host));
    if !validation.names.is_empty() {
      tls.insert("names".to_owned(), json!(validation.names));
    }
    if let Some(pem) = &validation.authorities {
      tls.insert("authorities".to_owned(), json!(files.add(pem, "pem")));
    }
    if let Some((chain, private)) = &self.certificate {
      tls.insert("certificate".to_owned(), json!(chain));
      tls.insert("key".to_owned(), json!(private));
    }
    Ok(Some(Value::Object(tls)))
  }

  /// A pool of model servers, and the one of the program that chooses among them.
  fn inference(
    &mut self,
    from: &InferencePool,
    retry: Option<&Retry>,
    files: &mut Files,
  ) -> Target {
    let key = key_of(&from.metadata);
    let servers = inference::servers(self.world, from);
    let picker = match find_picker(self.world, from) {
      Ok(None) => None,
      Ok(Some((service, port))) => Some(self.picker(service, port, files)),
      Err(_) => return Target::Wrong,
    };
    let mode = from.spec.endpoint_picker_ref.as_ref();
    let is_open = mode.and_then(|picker| picker.failure_mode.as_deref()) == Some("FailOpen");
    let mut pool = Map::new();
    // For when nobody else chooses. Answers of models take very different times.
    pool.insert("balance".to_owned(), json!("least-connections"));
    match picker {
      Some(Target::Pool(picker)) => {
        let picker = json!({ "pool": picker, "open": is_open });
        pool.insert("picker".to_owned(), picker);
      }
      Some(target) if !is_open => return target,
      _ => {}
    }
    if servers.is_empty() {
      return Target::Nobody;
    }
    if from.spec.app_protocol.as_deref() == Some("kubernetes.io/h2c") {
      pool.insert("http2".to_owned(), json!(true));
    }
    if let Some(retry) = retry {
      pool.insert("retry".to_owned(), retries(retry));
    }
    let what = format!("inference {key:?} {pool:?}");
    let name = name(&format!("{}-{}-ai", key.0, key.1), what.as_bytes());
    pool.insert("name".to_owned(), json!(name));
    pool.insert("servers".to_owned(), servers_of_pool(servers, None));
    self.made.insert(name.clone(), Value::Object(pool));
    Target::Pool(name)
  }

  fn picker(&mut self, service: &Service, port: &ServicePort, files: &mut Files) -> Target {
    let key = key_of(&service.metadata);
    self.services.insert(key.clone());
    let slices = self.slices.get(&key).map_or(&[][..], Vec::as_slice);
    let servers = servers(slices, port.name.as_deref().unwrap_or(""));
    let mut pool = Map::from_iter([("http2".to_owned(), json!(true))]);
    match self.tls_of(&key, port, files) {
      Ok(Some(tls)) => {
        pool.insert("tls".to_owned(), tls);
      }
      // Pickers make a certificate for themselves at each start, which nobody can check. A
      // `BackendTLSPolicy` for the service says how to do better.
      Ok(None) if port.app_protocol.as_deref() != Some("kubernetes.io/h2c") => {
        pool.insert("tls".to_owned(), json!({ "verify": false }));
      }
      Ok(None) => {}
      Err(()) => return Target::Wrong,
    }
    if servers.is_empty() {
      return Target::Nobody;
    }
    let what = format!("picker {key:?} {} {pool:?}", port.port);
    let name = name(&format!("{}-{}-picker", key.0, key.1), what.as_bytes());
    pool.insert("name".to_owned(), json!(name));
    pool.insert("servers".to_owned(), servers_of_pool(servers, None));
    self.made.insert(name.clone(), Value::Object(pool));
    Target::Pool(name)
  }

  pub fn into_config(self) -> Vec<Value> {
    self.made.into_values().collect()
  }
}

/// `most`: the requests at the same time for each.
fn servers_of_pool(servers: BTreeMap<String, &'static str>, most: Option<u32>) -> Value {
  let servers = servers.into_iter().take(MOST_SERVERS);
  let servers = servers.map(|(address, state)| {
    let mut server = json!({ "address": address, "state": state });
    if let (Some(most), Some(server)) = (most, server.as_object_mut()) {
      server.insert("connections".to_owned(), json!(most));
    }
    server
  });
  servers.collect()
}

/// A name for the config: readable, valid and different for every other `what`.
pub(crate) fn name(readable: &str, what: &[u8]) -> String {
  let mut name = String::new();
  for letter in readable.chars().take(40) {
    let letter = letter.to_ascii_lowercase();
    let is_fine = letter.is_ascii_alphanumeric();
    if is_fine || !name.ends_with('-') {
      name.push(if is_fine { letter } else { '-' });
    }
  }
  let hash: String = short_hash(what).chars().take(10).collect();
  format!("{}-{hash}", name.trim_matches('-'))
    .trim_start_matches('-')
    .to_owned()
}

/// The pods behind one port of a service, with the state that each has for the gateway.
fn servers(slices: &[&EndpointSlice], port_name: &str) -> BTreeMap<String, &'static str> {
  let mut ready = BTreeMap::new();
  let mut ending = BTreeMap::new();
  for slice in slices {
    let is_ipv6 = slice.address_type == "IPv6";
    if !is_ipv6 && slice.address_type != "IPv4" {
      continue;
    }
    let mut ports = slice.ports.iter().flatten();
    let port = ports.find(|port| port.name.as_deref().unwrap_or("") == port_name);
    let Some(port) = port.and_then(|port| port.port) else {
      continue;
    };
    for endpoint in &slice.endpoints {
      let conditions = endpoint.conditions.as_ref();
      let is_ready = conditions.and_then(|all| all.ready).unwrap_or(true);
      let is_ending = conditions.and_then(|all| all.terminating).unwrap_or(false);
      let still_answers = conditions.and_then(|all| all.serving).unwrap_or(is_ready);
      let addresses = endpoint.addresses.iter().map(|address| {
        if is_ipv6 {
          format!("[{address}]:{port}")
        } else {
          format!("{address}:{port}")
        }
      });
      if is_ready && !is_ending {
        ready.extend(addresses.map(|address| (address, "enabled")));
      } else if is_ending && still_answers {
        ending.extend(addresses.map(|address| (address, "drain")));
      }
    }
  }
  if ready.is_empty() {
    // Those that are about to stop still answer, which is better than nobody.
    return ending
      .into_keys()
      .map(|address| (address, "enabled"))
      .collect();
  }
  ending.extend(ready);
  ending
}

fn retries(retry: &Retry) -> Value {
  let pause = retry.backoff.as_deref().and_then(duration::milliseconds);
  let mut statuses = retry.codes.clone();
  statuses.retain(|code| (400..=599).contains(code));
  statuses.sort_unstable();
  statuses.dedup();
  json!({
    "attempts": retry.attempts.unwrap_or(1).saturating_add(1).min(MOST_ATTEMPTS),
    "statuses": statuses,
    "again": true,
    "pause_ms": pause.unwrap_or(0).min(LONGEST_PAUSE_MS),
    // The route says how often. Its time limits say how long.
    "percent": 100,
    "within_seconds": 3600,
  })
}

fn add_policy(pool: &mut Map<String, Value>, policy: &BackendPolicySpec, what_for: Use) {
  let is_http = matches!(what_for, Use::Http | Use::Grpc);
  let mut put = |name: &str, value: Value| pool.insert(name.to_owned(), value);
  if let Some(balance) = policy.balance {
    let balance = match balance {
      Balance::RoundRobin => "round-robin",
      Balance::LeastConnections => "least-connections",
      Balance::Fastest => "least-time",
      Balance::Random => "random",
    };
    put("balance", json!(balance));
  }
  if let Some(sticky) = policy.sticky.as_ref().filter(|_| is_http) {
    let mut value = json!({ "by": "own-cookie", "cookie": sticky.cookie });
    if let (Some(seconds), Some(value)) = (sticky.seconds, value.as_object_mut()) {
      value.insert("seconds".to_owned(), json!(seconds));
    }
    put("sticky", value);
  }
  if let Some(health) = policy.health.as_ref().filter(|_| what_for != Use::Udp) {
    let mut value = Map::new();
    if let Some(path) = health.path.as_ref().filter(|_| is_http) {
      value.insert("path".to_owned(), json!(path));
    }
    let interval = health.interval_seconds.unwrap_or(5);
    value.insert("interval_seconds".to_owned(), json!(interval));
    let timeout = health.timeout_seconds.unwrap_or(2);
    value.insert("timeout_seconds".to_owned(), json!(timeout));
    put("health", Value::Object(value));
  }
  if let Some(queue) = policy.queue.as_ref().filter(|_| is_http) {
    let value = json!({ "length": queue.length, "timeout_seconds": queue.timeout_seconds });
    put("queue", value);
  }
  if let Some(seconds) = policy.slow_start_seconds {
    put("slow_start_seconds", json!(seconds));
  }
  if let Some(passive) = &policy.passive {
    let value = json!({ "failures": passive.failures, "pause_seconds": passive.pause_seconds });
    put("passive", value);
  }
}
