use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
use limentin_kube_api::wire::AGENT_PORT;
use limentin_kube_api::{self as api, Allowed, GROUP, Gateway, ListenerSet, ObjectRef, RouteKind};

use crate::files::{Files, Pair, authorities};
use crate::gateway::{METRICS_PORT, PEER_PORT};
use crate::host::{covers, precision};
use crate::status::{Problem, condition, stated};
use crate::world::{Key, Named, World, age, key_of};

/// Where a listener is written.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Owner {
  Gateway,
  Set(Key),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Protocol {
  Http,
  Https,
  /// The gateway ends TLS, and passes on what was inside.
  Tls,
  /// The server ends TLS.
  TlsPassed,
  Tcp,
  Udp,
}

impl Protocol {
  /// Those that can share a port, if their hosts differ.
  fn family(self) -> u8 {
    match self {
      Self::Http => 0,
      Self::Https | Self::Tls | Self::TlsPassed => 1,
      Self::Tcp => 2,
      Self::Udp => 3,
    }
  }

  pub fn is_udp(self) -> bool {
    self == Self::Udp
  }

  fn has_hosts(self) -> bool {
    !matches!(self, Self::Tcp | Self::Udp)
  }

  fn ends_tls(self) -> bool {
    matches!(self, Self::Https | Self::Tls)
  }

  fn kinds(self) -> &'static [&'static str] {
    match self {
      Self::Http | Self::Https => &["HTTPRoute", "GRPCRoute"],
      Self::Tls | Self::TlsPassed => &["TLSRoute"],
      Self::Tcp => &["TCPRoute"],
      Self::Udp => &["UDPRoute"],
    }
  }
}

/// Which certificates of clients a port wants.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Clients {
  /// A file.
  pub authorities: String,
  pub insecure: bool,
}

/// A certificate, and who gets it.
#[derive(Clone, Debug)]
pub(crate) struct Served {
  pub chain: String,
  pub key: String,
  pub serve: Vec<String>,
}

#[derive(Debug)]
pub(crate) struct Listener<'a> {
  pub owner: Owner,
  /// Of the object where it is written.
  pub namespace: &'a str,
  pub generation: Option<i64>,
  pub spec: &'a api::Listener,
  pub host: Option<String>,
  pub protocol: Option<Protocol>,
  pub kinds: Vec<&'static str>,
  pub certificates: Vec<Served>,
  pub clients: Option<Clients>,
  accepted: Result<(), Problem>,
  resolved: Result<(), Problem>,
  conflict: Option<Problem>,
  /// Another listener of the port has some of its hosts.
  overlaps: bool,
  pub attached: i32,
}

impl<'a> Listener<'a> {
  fn new(
    world: &World,
    owner: Owner,
    from: (&'static str, &'a str, Option<i64>),
    spec: &'a api::Listener,
    files: &mut Files,
  ) -> Self {
    let (owner_kind, namespace, generation) = from;
    let mode = spec.tls.as_ref().and_then(|tls| tls.mode.as_deref());
    let protocol = match (spec.protocol.as_str(), mode.unwrap_or("Terminate")) {
      ("HTTP", _) => Ok(Protocol::Http),
      ("HTTPS", "Terminate") => Ok(Protocol::Https),
      ("HTTPS", mode) => Err(Problem::new(
        "UnsupportedValue",
        format!("HTTPS needs the TLS mode Terminate, not {mode}"),
      )),
      ("TLS", "Terminate") => Ok(Protocol::Tls),
      ("TLS", "Passthrough") => Ok(Protocol::TlsPassed),
      ("TLS", mode) => Err(Problem::new(
        "UnsupportedValue",
        format!("there is no TLS mode {mode}"),
      )),
      ("TCP", _) => Ok(Protocol::Tcp),
      ("UDP", _) => Ok(Protocol::Udp),
      (other, _) => Err(Problem::new(
        "UnsupportedProtocol",
        format!("{other} is not HTTP, HTTPS, TLS, TCP or UDP"),
      )),
    };
    let accepted = protocol
      .clone()
      .and_then(|one| check_port(&owner, one, spec.port));
    let protocol = protocol.ok();
    let (kinds, wrong_kinds) = supported_kinds(protocol, spec.allowed_routes.as_ref());
    let mut listener = Self {
      owner,
      namespace,
      generation,
      host: spec
        .hostname
        .as_ref()
        .filter(|host| !host.is_empty() && protocol.is_none_or(Protocol::has_hosts))
        .map(|host| host.to_ascii_lowercase()),
      spec,
      protocol,
      kinds,
      certificates: Vec::new(),
      clients: None,
      accepted,
      resolved: wrong_kinds.map_or(Ok(()), Err),
      conflict: None,
      overlaps: false,
      attached: 0,
    };
    if protocol.is_some_and(Protocol::ends_tls)
      && let Err(problem) = listener.load_certificates(world, owner_kind, files)
    {
      listener.resolved = Err(problem);
    }
    listener
  }

  /// Every certificate that is good is used, even if another one isn't.
  fn load_certificates(
    &mut self,
    world: &World,
    owner_kind: &str,
    files: &mut Files,
  ) -> Result<(), Problem> {
    let references = self
      .spec
      .tls
      .iter()
      .flat_map(|tls| tls.certificate_refs.iter());
    let mut pairs = Vec::new();
    let mut result = Ok(());
    for reference in references {
      match find_pair(world, owner_kind, self.namespace, reference) {
        Ok(pair) => pairs.push(pair),
        Err(problem) => result = result.and(Err(problem)),
      }
    }
    if pairs.is_empty() && result.is_ok() {
      result = Err(Problem::new(
        "InvalidCertificateRef",
        "a listener that ends TLS needs a certificate",
      ));
    }
    let everybody = self.host.clone().unwrap_or_else(|| "*".to_owned());
    let several = pairs.len() > 1;
    for (number, pair) in pairs.into_iter().enumerate() {
      let mut serve = Vec::new();
      if number == 0 {
        serve.push(everybody.clone());
      }
      if several {
        // Then what the certificates say themselves decides between them.
        let ours = |host: &&String| covers(self.host.as_deref(), Some(host));
        serve.extend(pair.hosts.iter().filter(ours).cloned());
        if serve.is_empty() {
          serve.push(everybody.clone());
        }
      }
      serve.dedup();
      self.certificates.push(Served {
        chain: files.add(&pair.chain, "pem"),
        key: files.add(&pair.key, "key"),
        serve,
      });
    }
    result
  }

  /// Whether the gateway listens for it.
  pub fn is_served(&self) -> bool {
    let has_certificate = !self.certificates.is_empty();
    self.accepted.is_ok()
      && self.conflict.is_none()
      && self
        .protocol
        .is_some_and(|one| !one.ends_tls() || has_certificate)
  }

  /// Whether routes of this kind and namespace may use it.
  pub fn allows(&self, world: &World, kind: &str, namespace: &str) -> bool {
    let namespaces = self.spec.allowed_routes.as_ref();
    let namespaces = namespaces.and_then(|allowed| allowed.namespaces.as_ref());
    self.kinds.contains(&kind)
      && match namespaces.and_then(|one| one.from.as_deref()) {
        None | Some("Same") => namespace == self.namespace,
        Some("All") => true,
        Some("Selector") => namespaces
          .and_then(|one| one.selector.as_ref())
          .is_some_and(|selector| world.namespace_fits(namespace, selector)),
        Some(_) => false,
      }
  }

  pub fn status(&self, programmed: &Result<(), Problem>) -> api::ListenerStatus {
    let generation = self.generation;
    let accepted = match &self.conflict {
      Some(problem) => Err(problem.clone()),
      None => self.accepted.clone(),
    };
    let works = if self.is_served() {
      programmed.clone()
    } else {
      let own = accepted.clone().and_then(|()| self.resolved.clone());
      let reason = if self.conflict.is_some() {
        None
      } else {
        Some("Invalid")
      };
      own.map_err(|problem| Problem::new(reason.unwrap_or(problem.reason), problem.message))
    };
    let mut conditions: Vec<Condition> = vec![
      condition("Accepted", &accepted, "Accepted", generation),
      condition("Programmed", &works, "Programmed", generation),
      condition("ResolvedRefs", &self.resolved, "ResolvedRefs", generation),
      match &self.conflict {
        Some(problem) => stated(
          "Conflicted",
          true,
          problem.reason,
          &problem.message,
          generation,
        ),
        None => stated("Conflicted", false, "NoConflicts", "", generation),
      },
    ];
    if self.overlaps {
      conditions.push(stated(
        "OverlappingTLSConfig",
        true,
        "OverlappingHostnames",
        "another listener of this port has some of its hosts, so a browser may use one connection \
         for both. Such a request gets status 421 and is sent again on a connection of its own",
        generation,
      ));
    }
    api::ListenerStatus {
      name: self.spec.name.clone(),
      supported_kinds: self
        .kinds
        .iter()
        .map(|&kind| RouteKind {
          group: Some(GROUP.to_owned()),
          kind: kind.to_owned(),
        })
        .collect(),
      attached_routes: self.attached,
      conditions,
    }
  }

  pub fn is_accepted(&self) -> bool {
    self.accepted.is_ok() && self.conflict.is_none()
  }

  pub fn is_resolved(&self) -> bool {
    self.resolved.is_ok()
  }
}

/// Whether a listener can have its port. The agent in the same pod already has one, and a gateway
/// that can't listen refuses its whole config. Two others are for the metrics and for the talk
/// between the copies, and only the gateway itself may give them up.
fn check_port(owner: &Owner, protocol: Protocol, port: u16) -> Result<(), Problem> {
  let is_taken = match port {
    AGENT_PORT => !protocol.is_udp(),
    METRICS_PORT => !protocol.is_udp() && *owner != Owner::Gateway,
    PEER_PORT => *owner != Owner::Gateway,
    _ => false,
  };
  if is_taken {
    let text = format!("the gateway needs port {port} itself");
    return Err(Problem::new("PortUnavailable", text));
  }
  Ok(())
}

/// The kinds of routes that a listener takes, and what is wrong with the ones that it asks for.
fn supported_kinds(
  protocol: Option<Protocol>,
  allowed: Option<&Allowed>,
) -> (Vec<&'static str>, Option<Problem>) {
  let possible = protocol.map_or(&[][..], Protocol::kinds);
  let wanted = allowed.map_or(&[][..], |allowed| allowed.kinds.as_slice());
  if wanted.is_empty() || protocol.is_none() {
    return (possible.to_vec(), None);
  }
  let mut kinds = Vec::new();
  let mut problem = None;
  for kind in wanted {
    let is_ours = kind.group.as_deref().unwrap_or(GROUP) == GROUP;
    match possible.iter().find(|name| is_ours && **name == kind.kind) {
      Some(name) if kinds.contains(name) => {}
      Some(name) => kinds.push(*name),
      None => {
        problem = Some(Problem::new(
          "InvalidRouteKinds",
          format!("{} doesn't fit to the protocol of the listener", kind.kind),
        ));
      }
    }
  }
  (kinds, problem)
}

/// The certificate behind a reference of a gateway or a listener set.
pub(crate) fn find_pair(
  world: &World,
  from_kind: &str,
  namespace: &str,
  reference: &ObjectRef,
) -> Result<Pair, Problem> {
  let wrong = |text: String| Problem::new("InvalidCertificateRef", text);
  let (group, kind) = (
    reference.group.as_deref().unwrap_or(""),
    reference.kind.as_deref().unwrap_or("Secret"),
  );
  let to = Named {
    group,
    kind,
    namespace: reference.namespace.as_deref().unwrap_or(namespace),
    name: &reference.name,
  };
  let place = format!("secret {}/{}", to.namespace, to.name);
  if (group, kind) != ("", "Secret") {
    return Err(wrong(format!("{group}/{kind} is not a Secret")));
  }
  if !world.permits(GROUP, from_kind, namespace, to) {
    return Err(Problem::new(
      "RefNotPermitted",
      format!("{place}: no ReferenceGrant there allows it"),
    ));
  }
  let secret = world.secrets.get(to.namespace, to.name);
  let secret = secret.ok_or_else(|| {
    wrong(format!(
      "{place}: there is none of the type kubernetes.io/tls"
    ))
  })?;
  Pair::of(secret).map_err(|error| wrong(format!("{place}: {error}")))
}

/// The certificates of clients that a port believes, from `spec.tls.frontend`.
fn load_clients(
  world: &World,
  gateway: &Gateway,
  namespace: &str,
  port: u16,
  files: &mut Files,
) -> (Option<Clients>, Result<(), Problem>, Result<(), Problem>) {
  let frontend = gateway
    .spec
    .tls
    .as_ref()
    .and_then(|tls| tls.frontend.as_ref());
  let Some(frontend) = frontend else {
    return (None, Ok(()), Ok(()));
  };
  let of_port = frontend.per_port.iter().find(|one| one.port == port);
  let tls = of_port.map_or(&frontend.default, |one| &one.tls);
  let Some(validation) = &tls.validation else {
    return (None, Ok(()), Ok(()));
  };
  let mut all = Vec::new();
  let mut resolved = Ok(());
  for reference in &validation.ca_certificate_refs {
    match find_authorities(world, GROUP, "Gateway", namespace, reference) {
      Ok(pem) => all.extend(pem),
      Err(problem) => resolved = resolved.and(Err(problem)),
    }
  }
  if all.is_empty() {
    let problem = Problem::new(
      "NoValidCACertificate",
      "no authority for the certificates of clients is valid",
    );
    return (None, Err(problem), resolved);
  }
  let clients = Clients {
    authorities: files.add(&all, "pem"),
    insecure: validation.mode.as_deref() == Some("AllowInsecureFallback"),
  };
  (Some(clients), Ok(()), resolved)
}

pub(crate) fn find_authorities(
  world: &World,
  from_group: &str,
  from_kind: &str,
  namespace: &str,
  reference: &ObjectRef,
) -> Result<Vec<u8>, Problem> {
  let to = Named {
    group: reference.group.as_deref().unwrap_or(""),
    kind: reference.kind.as_deref().unwrap_or("ConfigMap"),
    namespace: reference.namespace.as_deref().unwrap_or(namespace),
    name: &reference.name,
  };
  let place = format!("config map {}/{}", to.namespace, to.name);
  if (to.group, to.kind) != ("", "ConfigMap") {
    return Err(Problem::new(
      "InvalidCACertificateKind",
      format!("{}/{} is not a ConfigMap", to.group, to.kind),
    ));
  }
  if !world.permits(from_group, from_kind, namespace, to) {
    return Err(Problem::new(
      "RefNotPermitted",
      format!("{place}: no ReferenceGrant there allows it"),
    ));
  }
  let wrong = |text: String| Problem::new("InvalidCACertificateRef", text);
  let map = world.config_maps.get(to.namespace, to.name);
  let map = map.ok_or_else(|| wrong(format!("{place}: there is none with ca.crt")))?;
  authorities(map).map_err(|error| wrong(format!("{place}: {error}")))
}

/// All listeners of a gateway, its own and those of the sets that it lets in.
pub(crate) fn listeners<'a>(
  world: &World,
  gateway: &'a Gateway,
  sets: &[&'a ListenerSet],
  files: &mut Files,
) -> Vec<Listener<'a>> {
  let namespace = gateway.metadata.namespace.as_deref().unwrap_or("");
  let from = ("Gateway", namespace, gateway.metadata.generation);
  let mut all: Vec<Listener<'_>> = Vec::new();
  for spec in &gateway.spec.listeners {
    all.push(Listener::new(world, Owner::Gateway, from, spec, files));
  }
  for set in sets {
    let key = key_of(&set.metadata);
    let namespace = set.metadata.namespace.as_deref().unwrap_or("");
    let from = ("ListenerSet", namespace, set.metadata.generation);
    for spec in &set.spec.listeners {
      let owner = Owner::Set(key.clone());
      all.push(Listener::new(world, owner, from, spec, files));
    }
  }
  find_conflicts(&mut all);
  for listener in &mut all {
    if listener.protocol != Some(Protocol::Https) {
      continue;
    }
    let (clients, accepted, resolved) =
      load_clients(world, gateway, namespace, listener.spec.port, files);
    listener.clients = clients;
    listener.accepted = std::mem::replace(&mut listener.accepted, Ok(())).and(accepted);
    listener.resolved = std::mem::replace(&mut listener.resolved, Ok(())).and(resolved);
  }
  all
}

/// The first of two listeners that can't both be there stays. Between two of the gateway itself
/// nobody can say which one is meant, so both go.
fn find_conflicts(all: &mut [Listener<'_>]) {
  let mut conflicts: Vec<(usize, Problem)> = Vec::new();
  let mut overlaps = Vec::new();
  for (number, listener) in all.iter().enumerate() {
    let Some(protocol) = listener.protocol else {
      continue;
    };
    for (before, other) in all.iter().enumerate().take(number) {
      let Some(theirs) = other.protocol else {
        continue;
      };
      let has_lost = conflicts.iter().any(|(lost, _)| *lost == before);
      let stays = has_lost && other.owner != Owner::Gateway;
      if other.spec.port != listener.spec.port || protocol.is_udp() != theirs.is_udp() || stays {
        continue;
      }
      let named = format!("listener {:?} has the same port", other.spec.name);
      let problem = if protocol.family() != theirs.family() {
        Problem::new("ProtocolConflict", format!("{named} with another protocol"))
      } else if listener.host == other.host {
        Problem::new("HostnameConflict", format!("{named} and the same host"))
      } else {
        let (host, theirs) = (listener.host.as_deref(), other.host.as_deref());
        if protocol.family() == 1 && (covers(host, theirs) || covers(theirs, host)) {
          overlaps.extend([number, before]);
        }
        continue;
      };
      if other.owner == Owner::Gateway && listener.owner == Owner::Gateway {
        conflicts.push((before, problem.clone()));
      }
      conflicts.push((number, problem));
      break;
    }
  }
  for (number, problem) in conflicts {
    if let Some(listener) = all.get_mut(number) {
      listener.conflict.get_or_insert(problem);
    }
  }
  for number in overlaps {
    if let Some(listener) = all.get_mut(number) {
      listener.overlaps = true;
    }
  }
}

/// The listener of a port that a host belongs to: the one that names it most closely.
pub(crate) fn owner_of<'a, 'b>(
  listeners: impl Iterator<Item = (usize, &'a Listener<'b>)>,
  host: Option<&str>,
) -> Option<usize>
where
  'b: 'a,
{
  listeners
    .filter(|(_, listener)| covers(listener.host.as_deref(), host))
    .max_by_key(|(_, listener)| precision(listener.host.as_deref()))
    .map(|(number, _)| number)
}

/// The sets that name this gateway: those that it lets in, and those that it doesn't.
pub(crate) fn sets_of<'a>(
  world: &'a World,
  gateway: &Gateway,
) -> (Vec<&'a ListenerSet>, Vec<&'a ListenerSet>) {
  let (namespace, name) = key_of(&gateway.metadata);
  let is_ours = |set: &&ListenerSet| {
    let parent = &set.spec.parent_ref;
    parent.group.as_deref().unwrap_or(GROUP) == GROUP
      && parent.kind.as_deref().unwrap_or("Gateway") == "Gateway"
      && parent.name == name
      && parent
        .namespace
        .as_ref()
        .or(set.metadata.namespace.as_ref())
        .is_some_and(|one| *one == namespace)
  };
  let mut sets: Vec<&ListenerSet> = world.listener_sets.iter().filter(is_ours).collect();
  sets.sort_by_key(|set| age(&set.metadata));
  let allowed = gateway.spec.allowed_listeners.as_ref();
  let allowed = allowed.and_then(|allowed| allowed.namespaces.as_ref());
  sets.into_iter().partition(|set| {
    let of_set = set.metadata.namespace.as_deref().unwrap_or("");
    match allowed.and_then(|one| one.from.as_deref()) {
      Some("Same") => of_set == namespace,
      Some("All") => true,
      Some("Selector") => allowed
        .and_then(|one| one.selector.as_ref())
        .is_some_and(|selector| world.namespace_fits(of_set, selector)),
      _ => false,
    }
  })
}
