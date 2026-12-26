use std::fmt::Debug;
use std::hash::Hash;
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::core::v1::{ConfigMap, Namespace, Pod, Secret, Service};
use k8s_openapi::api::discovery::v1::EndpointSlice;
use kube::api::Api;
use kube::runtime::reflector::{Store, store};
use kube::runtime::{WatchStreamExt, watcher};
use kube::{Client, Resource};
use limentin_kube_api::{
  BackendPolicy, BackendTlsPolicy, GATEWAY_NAME, Gateway, GatewayClass, GatewayParameters,
  GrpcRoute, HttpRoute, InferencePool, ListenerSet, ReferenceGrant, RoutePolicy, TcpRoute,
  TlsRoute, UdpRoute,
};
use limentin_kube_translate::{Objects, World};
use serde::de::DeserializeOwned;
use tokio::sync::Notify;

use crate::log::log;

/// How often a cluster is asked whether it knows a kind that it didn't know before.
const ASK_AGAIN: Duration = Duration::from_secs(60);

/// A copy of all objects that matter, which the cluster keeps up to date.
pub(crate) struct Watched {
  classes: Store<GatewayClass>,
  gateways: Store<Gateway>,
  listener_sets: Store<ListenerSet>,
  http_routes: Store<HttpRoute>,
  grpc_routes: Store<GrpcRoute>,
  tls_routes: Store<TlsRoute>,
  tcp_routes: Store<TcpRoute>,
  udp_routes: Store<UdpRoute>,
  backend_tls_policies: Store<BackendTlsPolicy>,
  grants: Store<ReferenceGrant>,
  parameters: Store<GatewayParameters>,
  backend_policies: Store<BackendPolicy>,
  route_policies: Store<RoutePolicy>,
  inference_pools: Store<InferencePool>,
  /// Those that run, if there can be inference pools. Everything else is known from the slices.
  pods: Store<Pod>,
  services: Store<Service>,
  slices: Store<EndpointSlice>,
  secrets: Store<Secret>,
  config_maps: Store<ConfigMap>,
  namespaces: Store<Namespace>,
  /// Those that the controller made itself.
  pub deployments: Store<Deployment>,
}

struct Watcher {
  client: Client,
  changed: Arc<Notify>,
}

impl Watcher {
  /// Follows all objects of a kind that the settings fit.
  async fn follow<K>(&self, settings: watcher::Config) -> Store<K>
  where
    K: Resource<DynamicType = ()> + Clone + Debug + DeserializeOwned + Send + Sync + 'static,
    K::DynamicType: Eq + Hash,
  {
    let api: Api<K> = Api::all(self.client.clone());
    self.follow_if(api, settings, |_| {}).await
  }

  /// Follows them from when the cluster knows the kind of `needed`. `shorten` takes away what
  /// nobody needs.
  async fn follow_if<K, N>(
    &self,
    needed: Api<N>,
    settings: watcher::Config,
    shorten: fn(&mut K),
  ) -> Store<K>
  where
    K: Resource<DynamicType = ()> + Clone + Debug + DeserializeOwned + Send + Sync + 'static,
    K::DynamicType: Eq + Hash,
    N: Resource<DynamicType = ()> + Clone + Debug + DeserializeOwned + Send + Sync + 'static,
  {
    let (reader, writer) = store::<K>();
    let api: Api<K> = Api::all(self.client.clone());
    let changed = Arc::clone(&self.changed);
    let settings = settings.any_semantic();
    // A cluster without the newest version of the Gateway API lacks some kinds.
    let is_known = is_known(&needed).await;
    let first = reader.clone();
    tokio::spawn(async move {
      if !is_known {
        let kind = K::kind(&());
        let missing = N::kind(&());
        log(&format!(
          "the cluster doesn't know the kind {missing}, so no {kind} is read for now"
        ));
        while !self::is_known(&needed).await {
          tokio::time::sleep(ASK_AGAIN).await;
        }
        log(&format!("the cluster knows the kind {} now", N::kind(&())));
      }
      let objects = watcher(api, settings)
        .default_backoff()
        .modify(move |object| {
          // They can be longer than everything else together.
          object.meta_mut().managed_fields = None;
          shorten(object);
        })
        .reflect(writer);
      let mut objects = std::pin::pin!(objects);
      while let Some(event) = objects.next().await {
        match event {
          Ok(_) => changed.notify_one(),
          Err(error) => log(&format!("{}: {error}", K::kind(&()))),
        }
      }
    });
    if is_known {
      let _ = first.wait_until_ready().await;
    }
    reader
  }
}

async fn is_known<K>(api: &Api<K>) -> bool
where
  K: Clone + Debug + DeserializeOwned,
{
  let one = kube::api::ListParams::default().limit(1);
  match api.list_metadata(&one).await {
    Err(kube::Error::Api(error)) => error.code != 404,
    // Anything else is no answer to the question, and the watcher tries again by itself.
    _ => true,
  }
}

impl Watched {
  /// Returns once everything is there. `changed` hears of every change after that.
  pub async fn start(client: Client, changed: Arc<Notify>) -> Self {
    let all = Watcher { client, changed };
    let usual = watcher::Config::default;
    // Other secrets are none of our business.
    let certificates = usual().fields("type=kubernetes.io/tls");
    let ours = usual().labels(GATEWAY_NAME);
    let needed: Api<InferencePool> = Api::all(all.client.clone());
    let running = usual().fields("status.phase=Running");
    let pods = all.follow_if(needed, running, |pod: &mut Pod| {
      pod.spec = None;
      pod.metadata.annotations = None;
      if let Some(status) = &mut pod.status {
        status.container_statuses = None;
        status.init_container_statuses = None;
      }
    });
    let pods = pods.await;
    Self {
      pods,
      inference_pools: all.follow(usual()).await,
      classes: all.follow(usual()).await,
      gateways: all.follow(usual()).await,
      listener_sets: all.follow(usual()).await,
      http_routes: all.follow(usual()).await,
      grpc_routes: all.follow(usual()).await,
      tls_routes: all.follow(usual()).await,
      tcp_routes: all.follow(usual()).await,
      udp_routes: all.follow(usual()).await,
      backend_tls_policies: all.follow(usual()).await,
      grants: all.follow(usual()).await,
      parameters: all.follow(usual()).await,
      backend_policies: all.follow(usual()).await,
      route_policies: all.follow(usual()).await,
      services: all.follow(usual()).await,
      slices: all.follow(usual()).await,
      secrets: all.follow(certificates).await,
      config_maps: all.follow(usual()).await,
      namespaces: all.follow(usual()).await,
      deployments: all.follow(ours).await,
    }
  }

  pub fn world(&self) -> World {
    fn all<K>(store: &Store<K>) -> Objects<K>
    where
      K: Resource<DynamicType = ()> + Clone + 'static,
    {
      store.state().into_iter().collect()
    }
    World {
      classes: all(&self.classes),
      gateways: all(&self.gateways),
      listener_sets: all(&self.listener_sets),
      http_routes: all(&self.http_routes),
      grpc_routes: all(&self.grpc_routes),
      tls_routes: all(&self.tls_routes),
      tcp_routes: all(&self.tcp_routes),
      udp_routes: all(&self.udp_routes),
      backend_tls_policies: all(&self.backend_tls_policies),
      grants: all(&self.grants),
      parameters: all(&self.parameters),
      backend_policies: all(&self.backend_policies),
      route_policies: all(&self.route_policies),
      inference_pools: all(&self.inference_pools),
      pods: all(&self.pods),
      services: all(&self.services),
      slices: all(&self.slices),
      secrets: all(&self.secrets),
      config_maps: all(&self.config_maps),
      namespaces: all(&self.namespaces),
      ..World::default()
    }
  }
}
