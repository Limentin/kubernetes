use std::collections::{BTreeMap, BTreeSet};

use limentin_kube_api::{GatewayParametersSpec, HttpRoute, StreamRule};
use serde_json::{Map, Value, json};

use crate::attach::{Head, Place};
use crate::files::Files;
use crate::host::{covers, precision};
use crate::http::{
  Candidate, Compiler, Door, Extras, Options, Route, nothing, random_split, routes,
};
use crate::listener::{Listener, Protocol, owner_of};
use crate::policy::RoutePolicies;
use crate::pool::{Pools, Target, Use, name};
use crate::text::equals;
use crate::world::age;

/// Where the gateway and the agent share files.
pub const RUN_FOLDER: &str = "/run/limentin";
/// The metrics of the gateway, for everybody in the cluster.
pub const METRICS_PORT: u16 = 19_145;
/// Where the copies of a gateway talk to each other, over TCP and UDP.
pub const PEER_PORT: u16 = 19_148;
/// The connections of one copy. Each needs some memory, and a gateway without a limit can be
/// filled by anyone.
const MOST_CONNECTIONS: u32 = 50_000;
/// What a gateway without a listener listens on, because its config needs one. Only the pod itself
/// reaches it.
const NOBODY: &str = "127.0.0.1:19144";

/// A route with the listeners that it got.
pub(crate) struct Attached<'a, R> {
  pub route: R,
  pub head: Head<'a>,
  pub places: Vec<Place>,
}

/// All routes of one gateway, the older ones first.
#[derive(Default)]
pub(crate) struct Routes<'a> {
  pub requests: Vec<Attached<'a, Route<'a>>>,
  /// Those of TLS, TCP and UDP.
  pub streams: Vec<Attached<'a, &'a [StreamRule]>>,
}

/// Writes the config of one gateway.
pub(crate) struct Writer<'a, 'b> {
  pub listeners: &'b [Listener<'a>],
  pub routes: &'b Routes<'a>,
  pub parameters: &'b GatewayParametersSpec,
  pub policies: &'a RoutePolicies<'a>,
  pub pools: Pools<'a>,
  pub files: Files,
  /// Signs the cookies of sticky visitors. All copies of the gateway have the same.
  pub cookie_secret: String,
  /// Copies that know it belong together.
  pub cluster_secret: String,
  /// The name in DNS of all copies.
  pub peers: String,
}

/// What a gateway needs to run.
#[derive(Debug, Default)]
pub(crate) struct Written {
  pub config: Value,
  pub files: Files,
  /// With `true` for UDP.
  pub ports: BTreeSet<(u16, bool)>,
  /// The services that it sends something to.
  pub services: BTreeSet<crate::Key>,
}

impl<'a> Writer<'a, '_> {
  pub fn write(mut self) -> Written {
    let mut extras = Extras::default();
    let mut servers = Vec::new();
    let mut streams = Vec::new();
    let mut listeners = Vec::new();
    let mut certificates = BTreeMap::new();
    let mut ports = BTreeSet::new();
    let served = self.listeners.iter().enumerate();
    let served: Vec<(usize, &Listener<'_>)> = served.filter(|(_, one)| one.is_served()).collect();
    let mut doors: BTreeMap<(u16, bool), Vec<(usize, &Listener<'_>)>> = BTreeMap::new();
    for (number, listener) in served {
      let is_udp = listener.protocol.is_some_and(Protocol::is_udp);
      let door = doors.entry((listener.spec.port, is_udp)).or_default();
      door.push((number, listener));
    }
    for ((port, is_udp), door) in &doors {
      ports.insert((*port, *is_udp));
      let protocols = || door.iter().filter_map(|(_, one)| one.protocol);
      let is_http = protocols().any(|one| matches!(one, Protocol::Http | Protocol::Https));
      let https = protocols().any(|one| one == Protocol::Https);
      if is_http {
        let door_facts = Door { port: *port, https };
        servers.extend(self.virtual_servers(door_facts, door, &mut extras));
      }
      let of_door = self.streams_of(*port, *is_udp, door, &mut extras);
      let is_used = is_http || !of_door.is_empty();
      streams.extend(of_door);
      let http3 = https && self.parameters.http3 && !doors.contains_key(&(*port, true));
      if http3 {
        ports.insert((*port, true));
      }
      // Without any route, nobody listens there, and options for nobody would be a mistake.
      if !is_udp && is_used {
        listeners.push(options_of(*port, door, http3, &mut certificates));
      }
    }
    if servers.is_empty() && streams.is_empty() {
      let route = json!({ "path": "/", "rules": [{ "answer": nothing() }] });
      servers.push(json!({ "name": "nobody", "listen": NOBODY, "routes": [route] }));
    }
    let mut config = Map::new();
    let mut put = |name: &str, value: Value| config.insert(name.to_owned(), value);
    put(
      "admin",
      json!({ "socket": format!("{RUN_FOLDER}/admin.sock") }),
    );
    put(
      "limits",
      json!({
        "connections": MOST_CONNECTIONS,
        "shutdown_timeout_seconds": drain_seconds(self.parameters),
        "buffer_folder": RUN_FOLDER,
      }),
    );
    let metrics = json!({ "listen": format!("0.0.0.0:{METRICS_PORT}") });
    if let Some(webrtc) = &self.parameters.web_rtc
      && !ports.contains(&(webrtc.port, true))
    {
      let listen = format!("0.0.0.0:{}", webrtc.port);
      let calls = json!({ "name": "calls", "listen": listen, "public": webrtc.public });
      put("webrtc", json!([calls]));
      ports.insert((webrtc.port, true));
    }
    if !ports.contains(&(METRICS_PORT, false)) {
      put("metrics", metrics);
    }
    if !ports.contains(&(PEER_PORT, false)) && !ports.contains(&(PEER_PORT, true)) {
      let secret = self.files.add(self.cluster_secret.as_bytes(), "secret");
      let cluster = json!({
        "secret_file": secret,
        "members_from": format!("{}:{PEER_PORT}", self.peers),
        // Each has its config from the controller.
        "same_config": false,
      });
      put("cluster", cluster);
    }
    if self.parameters.access_log {
      put("access_logs", json!([{}]));
    }
    put("virtual_servers", Value::Array(servers));
    put("streams", Value::Array(streams));
    put("listeners", Value::Array(listeners));
    let certificates = certificates.into_values().collect();
    put("certificates", Value::Array(certificates));
    let splits = extras.splits.into_values().collect();
    put("splits", Value::Array(splits));
    let limiters = extras.limiters.into_values().collect();
    put("limiters", Value::Array(limiters));
    let services = self.pools.services.clone();
    let pools = self.pools.into_config();
    if pools.iter().any(|pool| pool.get("sticky").is_some()) {
      let file = self.files.add(self.cookie_secret.as_bytes(), "secret");
      put("cookie_secret_file", json!(file));
    }
    put("pools", Value::Array(pools));
    Written {
      config: Value::Object(config),
      files: self.files,
      ports,
      services,
    }
  }

  /// One virtual server for each host that a listener or a route of this port names. A host
  /// belongs only to the listener that names it most closely, even if that one has no route for it.
  fn virtual_servers(
    &mut self,
    door: Door,
    listeners: &[(usize, &Listener<'a>)],
    extras: &mut Extras,
  ) -> Vec<Value> {
    let of_port = |number: usize| listeners.iter().any(|(one, _)| *one == number);
    let http = listeners.iter().filter(|(_, one)| {
      let protocol = one.protocol;
      matches!(protocol, Some(Protocol::Http | Protocol::Https))
    });
    let mut hosts: BTreeSet<Option<String>> = http.map(|(_, one)| one.host.clone()).collect();
    hosts.insert(None);
    let mut compiled: Vec<(&Head<'_>, &Place, Vec<Candidate<'a>>)> = Vec::new();
    for attached in &self.routes.requests {
      let mut places = attached
        .places
        .iter()
        .filter(|place| of_port(place.listener))
        .peekable();
      if places.peek().is_none() {
        continue;
      }
      let mut compiler = Compiler {
        pools: &mut self.pools,
        files: &mut self.files,
        policies: self.policies,
        extras,
      };
      let candidates = compiler.candidates(attached.route, door);
      for place in places {
        hosts.extend(place.hosts.iter().cloned());
        compiled.push((&attached.head, place, candidates.clone()));
      }
    }
    let mut servers = Vec::new();
    for host in hosts {
      let host = host.as_deref();
      let owner = owner_of(listeners.iter().copied(), host);
      let mut candidates = Vec::new();
      for (head, place, all) in &compiled {
        let fits = |one: &Option<String>| covers(one.as_deref(), host);
        if Some(place.listener) == owner && place.hosts.iter().any(fits) {
          let closest = head.closest_host(host);
          candidates.extend(all.iter().map(|one| (closest, one.clone())));
        }
      }
      let text = host.unwrap_or("any-host");
      let name = name(&format!("{}-{text}", door.port), text.as_bytes());
      let mut server = Map::new();
      let mut put = |name: &str, value: Value| server.insert(name.to_owned(), value);
      put("name", json!(name));
      put("listen", json!(format!("0.0.0.0:{}", door.port)));
      if let Some(host) = host {
        put("hosts", json!([host]));
      }
      let owner = listeners.iter().find(|(number, _)| Some(*number) == owner);
      if door.https
        && let Some((_, owner)) = owner
        && let Some(rule) = misdirected(owner, listeners)
      {
        put("rules", json!([rule]));
      }
      let mut packs = false;
      let mut all = Vec::new();
      for (mut route, options) in routes(candidates) {
        packs |= options.policy.is_some_and(|policy| policy.compression);
        self.add_options(&mut route, options);
        all.push(route);
      }
      put("routes", Value::Array(all));
      if packs {
        put("compression", json!({}));
      }
      servers.push(Value::Object(server));
    }
    servers
  }

  fn add_options(&self, route: &mut Value, options: Options<'_>) {
    let Some(route) = route.as_object_mut() else {
      return;
    };
    let mut put = |name: &str, value: Value| route.insert(name.to_owned(), value);
    let policy = options.policy;
    put(
      "compression",
      json!(policy.is_some_and(|policy| policy.compression)),
    );
    let idle = policy.and_then(|policy| policy.idle_seconds);
    if let Some(idle) = idle.or(options.idle_seconds) {
      put("idle_seconds", json!(idle));
    }
    let Some(policy) = policy else {
      return;
    };
    if let Some(most) = policy.max_request_bytes {
      put("max_request_bytes", json!(most));
    }
    if let Some(sessions) = &policy.web_transport
      && self.parameters.http3
    {
      let mut limits = Map::new();
      limits.insert("streams".to_owned(), json!(sessions.streams.unwrap_or(100)));
      if let Some(most) = sessions.datagrams_per_second {
        limits.insert("datagrams_per_second".to_owned(), json!(most));
      }
      if let Some(idle) = sessions.idle_seconds {
        limits.insert("idle_seconds".to_owned(), json!(idle));
      }
      put("webtransport", Value::Object(limits));
    }
    if policy.web_rtc && self.parameters.web_rtc.is_some() {
      put("webrtc", json!("calls"));
    }
  }

  /// One stream for each host of TLS, or one for a whole port of TCP or UDP.
  fn streams_of(
    &mut self,
    port: u16,
    is_udp: bool,
    listeners: &[(usize, &Listener<'a>)],
    extras: &mut Extras,
  ) -> Vec<Value> {
    let mut streams: BTreeMap<Option<String>, (_, Value)> = BTreeMap::new();
    for attached in &self.routes.streams {
      for place in &attached.places {
        let listener = listeners.iter().find(|(one, _)| *one == place.listener);
        let Some((number, listener)) = listener else {
          continue;
        };
        let Some(protocol) = listener.protocol else {
          continue;
        };
        for host in &place.hosts {
          // A host belongs to its closest listener, and there to the route that names it most
          // closely, then to the oldest.
          let is_ours = owner_of(listeners.iter().copied(), host.as_deref()) == Some(*number);
          let closest = precision(attached.head.closest_host(host.as_deref()));
          let is_better = streams.get(host).is_none_or(|(other, _)| closest > *other);
          if !is_ours || !is_better {
            continue;
          }
          let text = host.as_deref().unwrap_or("any");
          let end = if is_udp { "udp" } else { "tcp" };
          let readable = format!("{port}-{end}-{text}");
          let mut stream = Map::new();
          let mut put = |name: &str, value: Value| stream.insert(name.to_owned(), value);
          put("name", json!(name(&readable, readable.as_bytes())));
          put("listen", json!(format!("0.0.0.0:{port}")));
          put("protocol", json!(end));
          if let Some(host) = host {
            put("hosts", json!([host]));
          }
          if protocol == Protocol::TlsPassed {
            put("pass_tls", json!(true));
          }
          let what_for = match protocol {
            Protocol::TlsPassed => Use::TlsPassed,
            Protocol::Udp => Use::Udp,
            _ => Use::Stream,
          };
          let rules = self.stream_rules(attached, what_for, extras);
          put("rules", Value::Array(rules));
          streams.insert(host.clone(), (closest, Value::Object(stream)));
        }
      }
    }
    streams.into_values().map(|(_, stream)| stream).collect()
  }

  fn stream_rules(
    &mut self,
    attached: &Attached<'a, &'a [StreamRule]>,
    what_for: Use,
    extras: &mut Extras,
  ) -> Vec<Value> {
    // Nothing tells connections apart, so the first rule is for all of them.
    let backends = attached.route.first().map(|rule| &rule.backend_refs);
    let mut shares = Vec::new();
    for backend in backends.into_iter().flatten() {
      let weight = backend.weight.unwrap_or(1);
      if weight > 0 {
        let (kind, namespace) = (attached.head.kind, attached.head.namespace());
        let object = &backend.object;
        let target = self
          .pools
          .target(kind, namespace, object, what_for, None, &mut self.files);
        shares.push((target, weight));
      }
    }
    let weights: Vec<u32> = shares.iter().map(|(_, weight)| *weight).collect();
    let split = (shares.len() > 1).then(|| random_split(&weights, &mut extras.splits));
    let last = shares.len().saturating_sub(1);
    let mut rules: Vec<Value> = shares
      .into_iter()
      .enumerate()
      .map(|(number, (target, _))| {
        let mut rule = match target {
          Target::Pool(pool) => json!({ "pool": pool, "last": true }),
          Target::Nobody | Target::Wrong => json!({ "refuse": true }),
        };
        if let (Some(split), Some(rule)) = (&split, rule.as_object_mut())
          && number < last
        {
          let condition = format!("split.{split} == '{number}'");
          rule.insert("when".to_owned(), json!(condition));
        }
        rule
      })
      .collect();
    if rules.is_empty() {
      rules.push(json!({ "refuse": true }));
    }
    rules
  }
}

pub(crate) fn drain_seconds(parameters: &GatewayParametersSpec) -> u32 {
  parameters.drain_seconds.unwrap_or(30)
}

/// The options of an address, with the certificates of all its listeners.
fn options_of(
  port: u16,
  door: &[(usize, &Listener<'_>)],
  http3: bool,
  certificates: &mut BTreeMap<String, Value>,
) -> Value {
  let mut options = Map::new();
  options.insert("address".to_owned(), json!(format!("0.0.0.0:{port}")));
  // The same certificate can be for several hosts.
  let mut chosen: Vec<(String, String, String, Vec<String>)> = Vec::new();
  let all = door
    .iter()
    .flat_map(|(number, one)| one.certificates.iter().map(move |served| (*number, served)));
  for (number, served) in all {
    // A certificate may name a host that belongs to another listener, which has its own for it.
    let is_ours = |host: &&String| {
      let host = Some(host.as_str()).filter(|host| *host != "*");
      owner_of(door.iter().copied(), host) == Some(number)
    };
    let serve: Vec<String> = served.serve.iter().filter(is_ours).cloned().collect();
    if serve.is_empty() {
      continue;
    }
    let name = name(&format!("{port}"), served.key.as_bytes());
    let name = format!(
      "{name}-{}",
      crate::files::short_hash(served.chain.as_bytes())
    );
    match chosen.iter_mut().find(|(other, ..)| *other == name) {
      Some((.., all)) => all.extend(serve),
      None => {
        let (chain, key) = (served.chain.clone(), served.key.clone());
        chosen.push((name, chain, key, serve));
      }
    }
  }
  if chosen.is_empty() {
    return Value::Object(options);
  }
  let names: Vec<String> = chosen.iter().map(|(name, ..)| name.clone()).collect();
  for (name, chain, key, mut serve) in chosen {
    serve.sort();
    serve.dedup();
    let one = json!({ "name": name, "certificate": chain, "key": key, "serve": serve });
    certificates.insert(name, one);
  }
  let mut tls = Map::new();
  tls.insert("certificates".to_owned(), json!(names));
  if let Some(clients) = door.iter().find_map(|(_, one)| one.clients.as_ref()) {
    let wanted = json!({
      "authorities": clients.authorities,
      "required": !clients.insecure,
      "verify": !clients.insecure,
    });
    tls.insert("client_certificates".to_owned(), wanted);
  }
  options.insert("tls".to_owned(), Value::Object(tls));
  options.insert("http3".to_owned(), json!(http3));
  Value::Object(options)
}

/// A browser may use one connection for several hosts. When the connection was opened for a host
/// of another listener, which may have asked for other certificates, the request gets 421, and the
/// browser opens a connection of its own.
fn misdirected(owner: &Listener<'_>, all: &[(usize, &Listener<'_>)]) -> Option<Value> {
  let belongs = |host: &Option<String>| {
    host.as_deref().map(|host| match host.strip_prefix('*') {
      Some(end) => format!("tls.host ends_with '{end}'"),
      None => equals("tls.host", host),
    })
  };
  let mut conditions: Vec<String> = Vec::new();
  if let Some(own) = belongs(&owner.host) {
    conditions.push(format!("!({own})"));
  }
  for (_, other) in all {
    let is_closer =
      other.host != owner.host && covers(owner.host.as_deref(), other.host.as_deref());
    if is_closer && let Some(theirs) = belongs(&other.host) {
      conditions.push(theirs);
    }
  }
  if conditions.is_empty() {
    return None;
  }
  let when = format!("tls.host && ({})", conditions.join(" || "));
  let text = "this connection is for another host";
  Some(json!({ "when": when, "answer": { "status": 421, "text": text } }))
}

/// All routes that somebody could attach, the older ones first.
pub(crate) fn sorted<'a, R>(mut all: Vec<(Head<'a>, R)>) -> Vec<(Head<'a>, R)> {
  all.sort_by_key(|(head, _)| age(head.meta));
  all
}

pub(crate) fn http_head(route: &HttpRoute) -> Head<'_> {
  Head {
    kind: "HTTPRoute",
    meta: &route.metadata,
    parents: &route.spec.parent_refs,
    hosts: &route.spec.hostnames,
  }
}
