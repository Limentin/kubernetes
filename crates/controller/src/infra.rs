//! The objects that make one gateway run: a service account, a deployment, a service, and a budget
//! that keeps a drained node from stopping all copies at once.

use limentin_kube_api::wire::{AGENT_PORT, AUDIENCE, CONTROLLER_PORT};
use limentin_kube_api::{GATEWAY_NAME, ServiceType};
use limentin_kube_translate::{
  GatewayPlan, Key, METRICS_PORT, PEER_PORT, RUN_FOLDER, name_of, peers_of, short_hash,
};
use serde_json::{Map, Value, json};

/// A label on everything that the controller made.
pub(crate) const MANAGED_BY: &str = "app.kubernetes.io/managed-by";
pub(crate) const OURS: &str = "limentin";
/// What was applied last, as a hash. If it is still the same, there is nothing to do.
pub(crate) const APPLIED: &str = "limentin.io/applied";
const LONGEST_LABEL: usize = 63;
/// Load balancers and other nodes need a moment to hear that a copy stops. Until then it still
/// takes new connections.
const STOP_AFTER_SECONDS: u32 = 10;
/// The user of the image, who has no rights.
const USER: u32 = 65_532;

/// What is the same for all gateways.
#[derive(Clone, Debug)]
pub(crate) struct Surroundings {
  /// With the controller, the agent and the gateway in it.
  pub image: String,
  pub pull_policy: String,
  pub pull_secrets: Vec<String>,
  /// The namespace of the controller, and the name of its service there.
  pub namespace: String,
  pub service: String,
  /// In PEM: whom the agents have to believe.
  pub authority: String,
}

/// The value of a label has less room than a name.
fn label_of(gateway: &str) -> String {
  if gateway.len() <= LONGEST_LABEL {
    return gateway.to_owned();
  }
  let start: String = gateway.chars().take(50).collect();
  let start = start.trim_end_matches(['-', '.']);
  format!("{start}-{}", short_hash(gateway))
}

/// The objects of a gateway, ready to be applied.
pub(crate) fn objects(key: &Key, plan: &GatewayPlan, around: &Surroundings) -> Vec<Value> {
  let (namespace, gateway) = key;
  let name = name_of(gateway);
  let selector = json!({ GATEWAY_NAME: label_of(gateway), MANAGED_BY: OURS });
  let mut labels: Map<String, Value> = plan
    .labels
    .iter()
    .map(|(name, value)| (name.clone(), json!(value)))
    .collect();
  labels.insert("app.kubernetes.io/name".to_owned(), json!("limentin"));
  labels.insert("app.kubernetes.io/component".to_owned(), json!("gateway"));
  if let Some(own) = selector.as_object() {
    labels.extend(own.clone());
  }
  let metadata = json!({
    "name": name,
    "namespace": namespace,
    "labels": labels,
    "annotations": plan.annotations,
    // They go when the gateway goes.
    "ownerReferences": [{
      "apiVersion": "gateway.networking.k8s.io/v1",
      "kind": "Gateway",
      "name": gateway,
      "uid": plan.uid,
      "controller": true,
      "blockOwnerDeletion": true,
    }],
  });
  let pod_metadata = json!({ "labels": labels, "annotations": plan.annotations });
  let mut objects = vec![
    json!({
      "apiVersion": "v1",
      "kind": "ServiceAccount",
      "metadata": metadata,
      "automountServiceAccountToken": false,
    }),
    json!({
      "apiVersion": "apps/v1",
      "kind": "Deployment",
      "metadata": metadata,
      "spec": deployment(&name, &selector, &pod_metadata, plan, around),
    }),
    json!({
      "apiVersion": "policy/v1",
      "kind": "PodDisruptionBudget",
      "metadata": metadata,
      "spec": { "maxUnavailable": 1, "selector": { "matchLabels": selector } },
    }),
  ];
  if !plan.ports.is_empty() {
    objects.push(json!({
      "apiVersion": "v1",
      "kind": "Service",
      "metadata": metadata,
      "spec": service(&selector, plan),
    }));
  }
  let mut metadata = metadata;
  if let Some(name) = metadata.get_mut("name") {
    *name = json!(peers_of(gateway));
  }
  objects.push(json!({
    "apiVersion": "v1",
    "kind": "Service",
    "metadata": metadata,
    "spec": peers(&selector),
  }));
  for object in &mut objects {
    let hash = short_hash(&object.to_string());
    if let Some(annotations) = object
      .pointer_mut("/metadata/annotations")
      .and_then(Value::as_object_mut)
    {
      annotations.insert(APPLIED.to_owned(), json!(hash));
    }
  }
  objects
}

/// A name in DNS for all copies, by which they find each other.
fn peers(selector: &Value) -> Value {
  let port = |protocol: &str| {
    let name = format!("peers-{}", protocol.to_lowercase());
    json!({ "name": name, "port": PEER_PORT, "protocol": protocol })
  };
  json!({
    "clusterIP": "None",
    "selector": selector,
    // One that starts asks the others for what they know, before it is ready.
    "publishNotReadyAddresses": true,
    "ports": [port("TCP"), port("UDP")],
  })
}

fn service(selector: &Value, plan: &GatewayPlan) -> Value {
  let ports: Vec<Value> = plan
    .ports
    .iter()
    .map(|(port, is_udp)| {
      let protocol = if *is_udp { "UDP" } else { "TCP" };
      json!({
        "name": format!("{}-{port}", protocol.to_lowercase()),
        "port": port,
        "targetPort": port,
        "protocol": protocol,
      })
    })
    .collect();
  let mut spec = json!({ "selector": selector, "ports": ports });
  let kind = plan
    .parameters
    .service_type
    .unwrap_or(ServiceType::LoadBalancer);
  if let Some(spec) = spec.as_object_mut() {
    spec.insert("type".to_owned(), json!(kind));
    if kind != ServiceType::ClusterIP {
      // A connection goes straight to a node with a copy, so the gateway sees who the client is.
      spec.insert("externalTrafficPolicy".to_owned(), json!("Local"));
    }
    if kind == ServiceType::LoadBalancer {
      if let Some(address) = plan.addresses.first() {
        spec.insert("loadBalancerIP".to_owned(), json!(address));
      }
      if !plan.ports.iter().any(|(_, is_udp)| *is_udp) {
        spec.insert("allocateLoadBalancerNodePorts".to_owned(), json!(true));
      }
    }
  }
  spec
}

fn deployment(
  name: &str,
  selector: &Value,
  metadata: &Value,
  plan: &GatewayPlan,
  around: &Surroundings,
) -> Value {
  let parameters = &plan.parameters;
  let locked = json!({
    "allowPrivilegeEscalation": false,
    "readOnlyRootFilesystem": true,
    "capabilities": { "drop": ["ALL"] },
  });
  let probe = |path: &str, seconds: u32| {
    json!({
      "httpGet": { "path": path, "port": AGENT_PORT },
      "periodSeconds": seconds,
      "failureThreshold": 3,
      "timeoutSeconds": 2,
    })
  };
  let mut started = probe("/started", 1);
  if let Some(started) = started.as_object_mut() {
    // A new gateway may have to wait for a controller that starts too.
    started.insert("failureThreshold".to_owned(), json!(300));
  }
  let shared = json!({ "name": "run", "mountPath": RUN_FOLDER });
  let agent = json!({
    "name": "agent",
    "image": around.image,
    "imagePullPolicy": around.pull_policy,
    // It starts before the gateway and stops after it.
    "restartPolicy": "Always",
    "args": ["agent"],
    "env": [
      {
        "name": "LIMENTIN_CONTROLLER",
        "value": format!("{}.{}.svc:{CONTROLLER_PORT}", around.service, around.namespace),
      },
      { "name": "LIMENTIN_AUTHORITY", "value": around.authority },
    ],
    "startupProbe": started,
    "securityContext": locked,
    "resources": {
      "requests": { "cpu": "10m", "memory": "24Mi" },
      "limits": { "memory": "256Mi" },
    },
    "volumeMounts": [
      shared,
      { "name": "token", "mountPath": "/run/limentin-token", "readOnly": true },
    ],
  });
  let usual = json!({ "requests": { "cpu": "100m", "memory": "64Mi" } });
  let gateway = json!({
    "name": "gateway",
    "image": around.image,
    "imagePullPolicy": around.pull_policy,
    "command": ["/limentin"],
    "args": ["run", format!("{RUN_FOLDER}/config.toml")],
    "ports": [{ "name": "metrics", "containerPort": METRICS_PORT }],
    "readinessProbe": probe("/ready", 2),
    "lifecycle": { "preStop": { "sleep": { "seconds": STOP_AFTER_SECONDS } } },
    "securityContext": locked,
    "resources": parameters.resources.clone().unwrap_or(usual),
    "volumeMounts": [shared],
  });
  let pull_secrets: Vec<Value> = around
    .pull_secrets
    .iter()
    .map(|name| json!({ "name": name }))
    .collect();
  let pod = json!({
    "serviceAccountName": name,
    "automountServiceAccountToken": false,
    "enableServiceLinks": false,
    "imagePullSecrets": pull_secrets,
    "terminationGracePeriodSeconds": STOP_AFTER_SECONDS + plan.drain_seconds + 5,
    "securityContext": {
      "runAsNonRoot": true,
      "runAsUser": USER,
      "runAsGroup": USER,
      "fsGroup": USER,
      "seccompProfile": { "type": "RuntimeDefault" },
      // Only for this pod: it may listen on ports such as 80 without any other right.
      "sysctls": [{ "name": "net.ipv4.ip_unprivileged_port_start", "value": "0" }],
    },
    "topologySpreadConstraints": [{
      "maxSkew": 1,
      "topologyKey": "kubernetes.io/hostname",
      "whenUnsatisfiable": "ScheduleAnyway",
      "labelSelector": { "matchLabels": selector },
    }],
    "initContainers": [agent],
    "containers": [gateway],
    "volumes": [
      // Keys never reach a disk.
      { "name": "run", "emptyDir": { "medium": "Memory", "sizeLimit": "1Gi" } },
      {
        "name": "token",
        "projected": {
          "sources": [{
            "serviceAccountToken": {
              "path": "token",
              "audience": AUDIENCE,
              "expirationSeconds": 3600,
            },
          }],
        },
      },
    ],
  });
  let mut spec = json!({
    "selector": { "matchLabels": selector },
    "strategy": { "rollingUpdate": { "maxUnavailable": 0, "maxSurge": "25%" } },
    "template": { "metadata": metadata, "spec": pod },
  });
  if let (Some(replicas), Some(spec)) = (parameters.replicas, spec.as_object_mut()) {
    spec.insert("replicas".to_owned(), json!(replicas));
  }
  spec
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn names_fit_into_a_service_whatever_the_gateway_is_called() {
    assert_eq!(name_of("shop"), "shop-limentin");
    let long = "a".repeat(253);
    for gateway in [
      long.as_str(),
      "a.b.c",
      &format!("{}-b", "a".repeat(39)),
      "1",
    ] {
      for name in [name_of(gateway), peers_of(gateway)] {
        assert!(name.len() <= LONGEST_LABEL, "{name}");
        assert!(name.starts_with(|c: char| c.is_ascii_lowercase()), "{name}");
        assert!(!name.contains('.') && !name.contains("--"), "{name}");
      }
      assert!(label_of(gateway).len() <= LONGEST_LABEL);
    }
    assert_ne!(name_of(&long), name_of(&"a".repeat(252)));
    assert_ne!(label_of(&long), label_of(&"a".repeat(252)));
    // `a.b` must not take what belongs to `a-b`.
    assert_ne!(name_of("a.b"), name_of("a-b"));
  }
}
