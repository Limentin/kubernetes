//! Reads objects from YAML, translates them, and shows every config to the real gateway.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
use limentin_kube_translate::{FOLDER, GatewayPlan, Objects, Plan, StatusChange, World, translate};
use serde_json::Value;
use serde_yaml_ng::Deserializer;

/// The objects that every test has.
const BASE: &str = include_str!("../worlds/base.yaml");

/// The objects of the base and those of the test, which replace others with the same name.
pub fn world(yaml: &str) -> World {
  let mut objects: Vec<Value> = Vec::new();
  for text in [BASE, yaml] {
    for one in Deserializer::from_str(text) {
      let one: Value = serde::Deserialize::deserialize(one).expect("the YAML is wrong");
      if !one.is_null() {
        objects.push(one);
      }
    }
  }
  World {
    classes: of(&objects, "GatewayClass"),
    gateways: of(&objects, "Gateway"),
    listener_sets: of(&objects, "ListenerSet"),
    http_routes: of(&objects, "HTTPRoute"),
    grpc_routes: of(&objects, "GRPCRoute"),
    tls_routes: of(&objects, "TLSRoute"),
    tcp_routes: of(&objects, "TCPRoute"),
    udp_routes: of(&objects, "UDPRoute"),
    backend_tls_policies: of(&objects, "BackendTLSPolicy"),
    grants: of(&objects, "ReferenceGrant"),
    parameters: of(&objects, "GatewayParameters"),
    backend_policies: of(&objects, "BackendPolicy"),
    route_policies: of(&objects, "RoutePolicy"),
    inference_pools: of(&objects, "InferencePool"),
    pods: of(&objects, "Pod"),
    services: of(&objects, "Service"),
    slices: of(&objects, "EndpointSlice"),
    secrets: of(&objects, "Secret"),
    config_maps: of(&objects, "ConfigMap"),
    namespaces: of(&objects, "Namespace"),
    ..World::default()
  }
}

fn of<K>(objects: &[Value], kind: &str) -> Objects<K>
where
  K: kube::Resource + serde::de::DeserializeOwned,
{
  let mine = objects.iter().filter(|one| one["kind"] == kind);
  mine
    .map(|one| Arc::new(serde_json::from_value(one.clone()).expect("not such an object")))
    .collect()
}

/// The plan for these objects. The gateway has to take every config in it.
pub fn plan(yaml: &str) -> Plan {
  let plan = translate(&world(yaml));
  for gateway in plan.gateways.values() {
    check(gateway);
  }
  plan
}

/// The config of the gateway `main`.
pub fn config(plan: &Plan) -> Value {
  let key = ("shop".to_owned(), "main".to_owned());
  let gateway = plan.gateways.get(&key).expect("main has no plan");
  toml::from_str(&gateway.config).expect("the config is no TOML")
}

fn program() -> PathBuf {
  if let Some(path) = std::env::var_os("LIMENTIN") {
    return path.into();
  }
  let engine = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../engine/target");
  let found = ["release/limentin", "debug/limentin"].map(|end| engine.join(end));
  let found = found.into_iter().find(|path| path.exists());
  found.expect("build the engine next to this repository, or name the program in LIMENTIN")
}

fn check(gateway: &GatewayPlan) {
  static NUMBER: AtomicU32 = AtomicU32::new(0);
  let number = NUMBER.fetch_add(1, Ordering::Relaxed);
  let folder = std::env::temp_dir().join(format!("limentin-{}-{number}", std::process::id()));
  std::fs::create_dir_all(&folder).expect("no folder");
  for (name, content) in &gateway.files.0 {
    std::fs::write(folder.join(name), content).expect("no file");
  }
  let file = folder.join("config.toml");
  let text = gateway.config.replace(FOLDER, &folder.to_string_lossy());
  std::fs::write(&file, text).expect("no file");
  let output = Command::new(program()).arg("check").arg(&file).output();
  let output = output.expect("the gateway doesn't start");
  let error = String::from_utf8_lossy(&output.stderr);
  assert!(output.status.success(), "{error}\n{}", gateway.config);
  std::fs::remove_dir_all(&folder).expect("the folder stays");
}

/// `True ResolvedRefs`, for the condition of this kind in the status of a route for one parent.
pub fn route_condition(plan: &Plan, route: &str, kind: &str) -> Option<String> {
  let parents = plan.statuses.iter().find_map(|status| match status {
    StatusChange::Route { key, parents, .. } if key.1 == route => parents.first(),
    _ => None,
  });
  let conditions = &parents?["conditions"];
  let one = conditions
    .as_array()?
    .iter()
    .find(|one| one["type"] == kind)?;
  Some(format!(
    "{} {}",
    one["status"].as_str()?,
    one["reason"].as_str()?
  ))
}

/// The same for a listener of the gateway `main`.
pub fn listener_condition(plan: &Plan, listener: &str, kind: &str) -> Option<String> {
  let status = plan.statuses.iter().find_map(|status| match status {
    StatusChange::Gateway { key, status } if key.1 == "main" => Some(status),
    _ => None,
  });
  let all = serde_json::to_value(status?).ok()?;
  let listeners = all["listeners"].as_array()?.clone();
  let one = listeners.into_iter().find(|one| one["name"] == listener)?;
  let conditions: Vec<Condition> = serde_json::from_value(one["conditions"].clone()).ok()?;
  let one = conditions.into_iter().find(|one| one.type_ == kind)?;
  Some(format!("{} {}", one.status, one.reason))
}

/// The rules of one route of the config, by the port and the host of the virtual server.
pub fn rules(config: &Value, host: Option<&str>, path: &str) -> Vec<Value> {
  let servers = config["virtual_servers"].as_array().expect("no servers");
  let server = servers.iter().find(|one| match host {
    Some(host) => one["hosts"][0] == host,
    None => one["hosts"].is_null(),
  });
  let routes = server.expect("no such host")["routes"].as_array();
  let route = routes.into_iter().flatten().find(|one| one["path"] == path);
  let rules = route.expect("no such path")["rules"].as_array();
  rules.expect("no rules").clone()
}

pub fn certificate(hosts: &[&str]) -> rcgen::CertifiedKey<rcgen::KeyPair> {
  let hosts: Vec<String> = hosts.iter().map(|&host| host.to_owned()).collect();
  let made = rcgen::generate_simple_self_signed(hosts);
  made.expect("no certificate")
}
