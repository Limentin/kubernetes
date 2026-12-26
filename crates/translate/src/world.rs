use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use jiff::Timestamp;
use k8s_openapi::api::core::v1::{ConfigMap, Namespace, Pod, Secret, Service};
use k8s_openapi::api::discovery::v1::EndpointSlice;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{LabelSelector, ObjectMeta};
use kube::Resource;
use limentin_kube_api::{
  BackendPolicy, BackendTlsPolicy, Gateway, GatewayClass, GatewayParameters, GrpcRoute, HttpRoute,
  InferencePool, ListenerSet, ReferenceGrant, RoutePolicy, TcpRoute, TlsRoute, UdpRoute,
};

/// The namespace and the name of an object. Without a namespace, the first is empty.
pub type Key = (String, String);

/// All objects of one kind.
#[derive(Debug)]
pub struct Objects<K>(BTreeMap<Key, Arc<K>>);

impl<K> Default for Objects<K> {
  fn default() -> Self {
    Self(BTreeMap::new())
  }
}

impl<K: Resource> FromIterator<Arc<K>> for Objects<K> {
  fn from_iter<I: IntoIterator<Item = Arc<K>>>(objects: I) -> Self {
    let named = |object: Arc<K>| (key_of(object.meta()), object);
    Self(objects.into_iter().map(named).collect())
  }
}

impl<K> Objects<K> {
  #[must_use]
  pub fn get(&self, namespace: &str, name: &str) -> Option<&K> {
    // A borrowed pair isn't the borrowed form of a pair, so the key has to be made.
    self
      .0
      .get(&(namespace.to_owned(), name.to_owned()))
      .map(AsRef::as_ref)
  }

  pub fn iter(&self) -> impl Iterator<Item = &K> {
    self.0.values().map(AsRef::as_ref)
  }
}

/// What the gateways told about themselves, and what the cluster gave them.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Report {
  /// The generations of the objects, by their uid, whose newest form a gateway already uses.
  pub in_use: BTreeMap<String, i64>,
  /// Why the gateway refused its newest config.
  pub refused: Option<String>,
  /// Where clients reach it.
  pub addresses: BTreeSet<String>,
}

/// Everything that the controller knows about the cluster at one moment.
#[derive(Debug, Default)]
pub struct World {
  pub classes: Objects<GatewayClass>,
  pub gateways: Objects<Gateway>,
  pub listener_sets: Objects<ListenerSet>,
  pub http_routes: Objects<HttpRoute>,
  pub grpc_routes: Objects<GrpcRoute>,
  pub tls_routes: Objects<TlsRoute>,
  pub tcp_routes: Objects<TcpRoute>,
  pub udp_routes: Objects<UdpRoute>,
  pub backend_tls_policies: Objects<BackendTlsPolicy>,
  pub grants: Objects<ReferenceGrant>,
  pub parameters: Objects<GatewayParameters>,
  pub backend_policies: Objects<BackendPolicy>,
  pub route_policies: Objects<RoutePolicy>,
  pub inference_pools: Objects<InferencePool>,
  /// Only when the cluster knows inference pools.
  pub pods: Objects<Pod>,
  pub services: Objects<Service>,
  pub slices: Objects<EndpointSlice>,
  pub secrets: Objects<Secret>,
  pub config_maps: Objects<ConfigMap>,
  pub namespaces: Objects<Namespace>,
  pub reports: BTreeMap<Key, Report>,
  /// Stays the same for the whole life of the installation, and nobody else knows it.
  pub secret: String,
}

/// An object that another one names.
#[derive(Clone, Copy, Debug)]
pub struct Named<'a> {
  pub group: &'a str,
  pub kind: &'a str,
  pub namespace: &'a str,
  pub name: &'a str,
}

impl World {
  /// Whether an object of this group, kind and namespace may name `to`. Within one namespace it
  /// always may, across them the owner of the other one has to agree.
  #[must_use]
  pub fn permits(&self, group: &str, kind: &str, namespace: &str, to: Named<'_>) -> bool {
    namespace == to.namespace
      || self.grants.iter().any(|grant| {
        grant.metadata.namespace.as_deref() == Some(to.namespace)
          && grant
            .spec
            .from
            .iter()
            .any(|from| from.group == group && from.kind == kind && from.namespace == namespace)
          && grant.spec.to.iter().any(|one| {
            one.group == to.group
              && one.kind == to.kind
              && one.name.as_deref().is_none_or(|name| name == to.name)
          })
      })
  }

  /// Whether the labels of a namespace fit. A selector that nobody can read fits nothing.
  #[must_use]
  pub fn namespace_fits(&self, namespace: &str, selector: &LabelSelector) -> bool {
    let Some(namespace) = self.namespaces.get("", namespace) else {
      return false;
    };
    let empty = BTreeMap::new();
    let labels = namespace.metadata.labels.as_ref().unwrap_or(&empty);
    let mut wanted = selector.match_labels.iter().flatten();
    let mut rules = selector.match_expressions.iter().flatten();
    wanted.all(|(name, value)| labels.get(name) == Some(value))
      && rules.all(|rule| {
        let value = labels.get(&rule.key);
        let is_listed = value.is_some_and(|value| rule.values.iter().flatten().any(|v| v == value));
        match rule.operator.as_str() {
          "In" => is_listed,
          "NotIn" => !is_listed,
          "Exists" => value.is_some(),
          "DoesNotExist" => value.is_none(),
          _ => false,
        }
      })
  }
}

#[must_use]
pub fn key_of(meta: &ObjectMeta) -> Key {
  let text = |text: &Option<String>| text.clone().unwrap_or_default();
  (text(&meta.namespace), text(&meta.name))
}

/// Older objects win over newer ones, then the name decides.
#[must_use]
pub(crate) fn age(meta: &ObjectMeta) -> (Timestamp, Key) {
  let created = meta.creation_timestamp.as_ref();
  (created.map_or(Timestamp::MAX, |time| time.0), key_of(meta))
}
