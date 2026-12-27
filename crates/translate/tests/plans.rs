//! What comes out for whole sets of objects.

#[cfg(test)]
mod common;

use common::{certificate, config, listener_condition, plan, route_condition, rules, world};
use limentin_kube_translate::{StatusChange, translate};
use serde_json::{Value, json};

/// A route of `shop` to `main` with these rules, as YAML in one line each.
fn route(name: &str, hosts: &str, rules: &str) -> String {
  format!(
    "---
apiVersion: gateway.networking.k8s.io/v1
kind: HTTPRoute
metadata: {{ name: {name}, namespace: shop, generation: 1 }}
spec:
  parentRefs: [{{ name: main }}]
  hostnames: [{hosts}]
  rules: {rules}
"
  )
}

/// The servers of all pools.
fn servers(config: &Value) -> Vec<Value> {
  let pools = config["pools"].as_array().into_iter().flatten();
  let servers = pools.flat_map(|pool| pool["servers"].as_array().into_iter().flatten());
  servers.cloned().collect()
}

#[test]
fn a_service_becomes_a_pool_of_its_pods() {
  let plan = plan(&route(
    "a",
    "",
    "[{ backendRefs: [{ name: one, port: 80 }] }]",
  ));
  let config = config(&plan);
  assert_eq!(
    servers(&config),
    [
      json!({ "address": "10.0.0.1:8080", "state": "enabled" }),
      // It stops, but still finishes what it has. The third pod isn't ready and gets nothing.
      json!({ "address": "10.0.0.2:8080", "state": "drain" }),
    ]
  );
  assert_eq!(rules(&config, None, "/").len(), 1);
  let resolved = route_condition(&plan, "a", "ResolvedRefs");
  assert_eq!(resolved.as_deref(), Some("True ResolvedRefs"));
}

#[test]
fn shares_go_where_they_belong_even_if_nobody_is_there() {
  let backends = "[{ name: one, port: 80, weight: 2 }, { name: empty, port: 80 }, \
                  { name: missing, port: 80 }, { name: two, port: 80, weight: 0 }]";
  let plan = plan(&route("a", "", &format!("[{{ backendRefs: {backends} }}]")));
  let config = config(&plan);
  let rules = rules(&config, None, "/");
  let statuses: Vec<&Value> = rules.iter().map(|one| &one["answer"]["status"]).collect();
  // A service without pods is a matter of time, a missing one is a mistake.
  assert_eq!(statuses, [&Value::Null, &json!(503), &json!(500)]);
  let weights: Vec<&Value> = config["splits"][0]["parts"]
    .as_array()
    .into_iter()
    .flatten()
    .map(|part| &part["weight"])
    .collect();
  assert_eq!(weights, [2, 1, 1]);
  let resolved = route_condition(&plan, "a", "ResolvedRefs");
  assert_eq!(resolved.as_deref(), Some("False BackendNotFound"));
}

#[test]
fn other_namespaces_have_to_agree() {
  let route = route(
    "a",
    "",
    "[{ backendRefs: [{ name: far, namespace: other, port: 80 }] }]",
  );
  let refused = plan(&route);
  let resolved = route_condition(&refused, "a", "ResolvedRefs");
  assert_eq!(resolved.as_deref(), Some("False RefNotPermitted"));
  assert!(servers(&config(&refused)).is_empty());
  let grant = "---
kind: ReferenceGrant
apiVersion: gateway.networking.k8s.io/v1
metadata: { name: let-shop-in, namespace: other }
spec:
  from: [{ group: gateway.networking.k8s.io, kind: HTTPRoute, namespace: shop }]
  to: [{ group: '', kind: Service, name: far }]
";
  let agreed = plan(&format!("{route}{grant}"));
  assert_eq!(servers(&config(&agreed)).len(), 1);
}

#[test]
fn the_closest_match_comes_first() {
  let rules_of = "
    - { matches: [{ path: { value: /a } }], backendRefs: [{ name: one, port: 80 }] }
    - matches: [{ path: { value: /a }, headers: [{ name: x, value: '1' }] }]
      backendRefs: [{ name: two, port: 80 }]
    - { matches: [{ path: { value: /a/b } }], backendRefs: [{ name: one, port: 80 }] }
    - { matches: [{ method: POST }], backendRefs: [{ name: two, port: 80 }] }
";
  let config = config(&plan(&route("a", "", rules_of)));
  let whens = |path: &str| -> Vec<Option<String>> {
    let rules = rules(&config, None, path);
    let when = rules.iter().map(|rule| rule["when"].as_str());
    when.map(|when| when.map(str::to_owned)).collect()
  };
  // Of two with the same path, the one with a header.
  assert_eq!(whens("/a"), [Some("header.x == '1'".to_owned()), None]);
  assert_eq!(whens("/a/b"), [None]);
  assert_eq!(whens("/"), [Some("method == 'POST'".to_owned()), None]);
}

#[test]
fn a_mistake_in_one_rule_leaves_the_others_alone() {
  let rules_of = "
    - matches: [{ path: { type: RegularExpression, value: '(' } }]
      backendRefs: [{ name: one, port: 80 }]
    - { matches: [{ path: { value: /good } }], backendRefs: [{ name: two, port: 80 }] }
";
  let plan = plan(&route("a", "", rules_of));
  assert_eq!(rules(&config(&plan), None, "/good").len(), 1);
  let accepted = route_condition(&plan, "a", "Accepted");
  assert_eq!(accepted.as_deref(), Some("True Accepted"));
  let partly = route_condition(&plan, "a", "PartiallyInvalid");
  assert_eq!(partly.as_deref(), Some("True UnsupportedValue"));
}

#[test]
fn what_people_write_stays_a_value() {
  // Each of these would change the config if it got out of its quotes.
  let evil = r#"a' || method == 'GET"]
[[pools]]"#;
  let value = serde_json::to_string(evil).expect("no JSON");
  let rules_of = format!(
    "
    - matches: [{{ headers: [{{ name: x, value: {value} }}] }}]
      filters:
        - type: ResponseHeaderModifier
          responseHeaderModifier: {{ set: [{{ name: y, value: '${{path}}' }}] }}
      backendRefs: [{{ name: one, port: 80 }}]
"
  );
  let config = config(&plan(&route("a", "", &rules_of)));
  let rules = rules(&config, None, "/");
  assert_eq!(rules.len(), 2, "{rules:?}");
  let text = rules.first().map(Value::to_string).unwrap_or_default();
  assert!(text.contains("$${path}"), "{text}");
}

#[test]
fn a_host_belongs_to_the_listener_that_names_it_most_closely() {
  let gateway = "---
apiVersion: gateway.networking.k8s.io/v1
kind: Gateway
metadata: { name: main, namespace: shop, uid: main-uid, generation: 3 }
spec:
  gatewayClassName: limentin
  listeners:
    - { name: all, protocol: HTTP, port: 80 }
    - { name: one-host, protocol: HTTP, port: 80, hostname: a.example.com }
";
  let mut everywhere = route("a", "", "[{ backendRefs: [{ name: one, port: 80 }] }]");
  everywhere = everywhere.replace("{ name: main }", "{ name: main, sectionName: all }");
  let config = config(&plan(&format!("{gateway}{everywhere}")));
  let answer = |host| {
    rules(&config, host, "/")
      .first()
      .map(|one| one["answer"]["status"].clone())
  };
  assert_eq!(answer(Some("a.example.com")), Some(json!(404)));
  assert_eq!(answer(None), Some(Value::Null));
}

#[test]
fn a_certificate_is_for_the_host_of_its_listener() {
  let made = certificate(&["elsewhere.example"]);
  let secret = |key: String| secret("shop/cert", &made.cert.pem(), &key);
  let gateway = "---
apiVersion: gateway.networking.k8s.io/v1
kind: Gateway
metadata: { name: main, namespace: shop, uid: main-uid, generation: 3 }
spec:
  gatewayClassName: limentin
  listeners:
    - name: safe
      protocol: HTTPS
      port: 443
      hostname: a.example.com
      tls: { certificateRefs: [{ name: cert }] }
";
  let good = plan(&format!(
    "{gateway}{}",
    secret(made.signing_key.serialize_pem())
  ));
  let certificate = &config(&good)["certificates"][0];
  assert_eq!(certificate["serve"], json!(["a.example.com"]));
  let resolved = listener_condition(&good, "safe", "ResolvedRefs");
  assert_eq!(resolved.as_deref(), Some("True ResolvedRefs"));
  // The key of another certificate.
  let other = rcgen::KeyPair::generate().expect("no key");
  for wrong in [secret(other.serialize_pem()), String::new()] {
    let bad = plan(&format!("{gateway}{wrong}"));
    let resolved = listener_condition(&bad, "safe", "ResolvedRefs");
    assert_eq!(resolved.as_deref(), Some("False InvalidCertificateRef"));
    assert!(
      config(&bad)["certificates"]
        .as_array()
        .is_none_or(Vec::is_empty)
    );
  }
}

/// `place` is its namespace and its name.
fn secret(place: &str, chain: &str, key: &str) -> String {
  let (namespace, name) = place.split_once('/').unwrap_or(("default", place));
  let data = json!({ "tls.crt": encode(chain), "tls.key": encode(key) });
  format!(
    "---
{{ apiVersion: v1, kind: Secret, metadata: {{ name: {name}, namespace: {namespace} }}, \
     type: kubernetes.io/tls, data: {data} }}
"
  )
}

fn encode(text: &str) -> String {
  use base64::Engine as _;
  base64::engine::general_purpose::STANDARD.encode(text)
}

#[test]
fn streams_get_the_first_route_and_may_wait_for_one() {
  let gateway = "---
apiVersion: gateway.networking.k8s.io/v1
kind: Gateway
metadata: { name: main, namespace: shop, uid: main-uid, generation: 3 }
spec:
  gatewayClassName: limentin
  listeners:
    - { name: db, protocol: TCP, port: 5432 }
    - { name: dns, protocol: UDP, port: 53 }
    - { name: passed, protocol: TLS, port: 8443, tls: { mode: Passthrough } }
    - { name: waits, protocol: TCP, port: 6000 }
---
apiVersion: v1
kind: Service
metadata: { name: names, namespace: shop }
spec: { ports: [{ name: dns, port: 53, protocol: UDP }] }
---
apiVersion: discovery.k8s.io/v1
kind: EndpointSlice
metadata: { name: names-a, namespace: shop, labels: { kubernetes.io/service-name: names } }
addressType: IPv4
ports: [{ name: dns, port: 5353, protocol: UDP }]
endpoints: [{ addresses: [10.0.3.1], conditions: { ready: true } }]
";
  let mut all = gateway.to_owned();
  for (kind, listener, service, port, hosts) in [
    ("TCPRoute", "db", "one", 80, ""),
    ("UDPRoute", "dns", "names", 53, ""),
    (
      "TLSRoute",
      "passed",
      "two",
      80,
      "hostnames: ['*.example.com']",
    ),
  ] {
    all.push_str(&format!(
      "---
apiVersion: gateway.networking.k8s.io/v1
kind: {kind}
metadata: {{ name: {listener}, namespace: shop, generation: 1 }}
spec:
  parentRefs: [{{ name: main, sectionName: {listener} }}]
  {hosts}
  rules: [{{ backendRefs: [{{ name: {service}, port: {port} }}] }}]
"
    ));
  }
  let plan = plan(&all);
  let config = config(&plan);
  let streams = config["streams"].as_array().cloned().unwrap_or_default();
  assert_eq!(streams.len(), 3, "{streams:?}");
  let passed = streams.iter().find(|one| one["pass_tls"] == true);
  let hosts = passed.map(|one| one["hosts"].clone());
  assert_eq!(hosts, Some(json!(["*.example.com"])));
}

#[test]
fn our_policies_change_what_the_gateway_api_has_no_words_for() {
  let policies = "---
apiVersion: limentin.io/v1alpha1
kind: BackendPolicy
metadata: { name: careful, namespace: shop, generation: 1 }
spec:
  targetRefs: [{ kind: Service, name: one }]
  balance: LeastConnections
  sticky: { cookie: seat }
  health: { path: /health }
  connections: 20
  queue: { length: 10, timeoutSeconds: 3 }
  slowStartSeconds: 10
  passive: { failures: 3, pauseSeconds: 10 }
---
apiVersion: limentin.io/v1alpha1
kind: RoutePolicy
metadata: { name: fair, namespace: shop, generation: 1 }
spec:
  targetRefs: [{ group: gateway.networking.k8s.io, kind: HTTPRoute, name: a }]
  limits: [{ requests: 10 }, { header: api-key, concurrent: 5 }]
  maxRequestBytes: 1000
  compression: true
";
  let route = route("a", "", "[{ backendRefs: [{ name: one, port: 80 }] }]");
  let plan = plan(&format!("{route}{policies}"));
  let config = config(&plan);
  let pool = &config["pools"][0];
  assert_eq!(pool["balance"], "least-connections");
  assert_eq!(pool["servers"][0]["connections"], 20);
  // All copies sign the cookies of their visitors in the same way.
  assert!(config["cookie_secret_file"].is_string());
  let of_route = &config["virtual_servers"][0]["routes"][0];
  assert_eq!(of_route["max_request_bytes"], 1000);
  // Who leaves the header out gets no way around its limit, but one for the address.
  assert_eq!(config["limiters"].as_array().map(Vec::len), Some(3));
  let told = plan.statuses.iter().filter(|status| match status {
    StatusChange::Policy { ancestors, .. } => !ancestors.is_empty(),
    _ => false,
  });
  assert_eq!(told.count(), 2);
}

#[test]
fn only_a_change_makes_a_new_version() {
  let yaml = route("a", "", "[{ backendRefs: [{ name: one, port: 80 }] }]");
  let version = |yaml: &str| {
    let plan = translate(&world(yaml));
    let config = config(&plan);
    let gateway = plan.gateways.into_values().next().expect("no gateway");
    (gateway.version, config["pools"][0]["name"].clone())
  };
  let (first, pool) = version(&yaml);
  assert_eq!(version(&yaml).0, first);
  let pods = "---
apiVersion: discovery.k8s.io/v1
kind: EndpointSlice
metadata: { name: one-b, namespace: shop, labels: { kubernetes.io/service-name: one } }
addressType: IPv4
ports: [{ name: web, port: 8080, protocol: TCP }]
endpoints: [{ addresses: [10.0.0.9], conditions: { ready: true } }]
";
  let (second, same) = version(&format!("{yaml}{pods}"));
  assert_ne!(first, second);
  // With the same name, it keeps its counts and its open connections.
  assert_eq!(same, pool);
}

#[test]
fn sessions_and_calls_need_the_gateway_and_the_route() {
  let made = certificate(&["elsewhere.example"]);
  let objects = |parameters: &str| {
    let secret = secret(
      "shop/cert",
      &made.cert.pem(),
      &made.signing_key.serialize_pem(),
    );
    let route = route("a", "", "[{ backendRefs: [{ name: one, port: 80 }] }]");
    format!(
      "{route}{secret}---
apiVersion: gateway.networking.k8s.io/v1
kind: Gateway
metadata: {{ name: main, namespace: shop, uid: main-uid, generation: 3 }}
spec:
  gatewayClassName: limentin
  infrastructure:
    parametersRef: {{ group: limentin.io, kind: GatewayParameters, name: live }}
  listeners:
    - {{ name: safe, protocol: HTTPS, port: 443, tls: {{ certificateRefs: [{{ name: cert }}] }} }}
---
apiVersion: limentin.io/v1alpha1
kind: GatewayParameters
metadata: {{ name: live, namespace: shop }}
spec: {parameters}
---
apiVersion: limentin.io/v1alpha1
kind: RoutePolicy
metadata: {{ name: live, namespace: shop, generation: 1 }}
spec:
  targetRefs: [{{ group: gateway.networking.k8s.io, kind: HTTPRoute, name: a }}]
  webTransport: {{ streams: 5 }}
  webRtc: true
"
    )
  };
  let on = plan(&objects(
    "{ http3: true, webRtc: { port: 3478, public: [192.0.2.1] } }",
  ));
  let route = &config(&on)["virtual_servers"][0]["routes"][0];
  assert_eq!(route["webtransport"]["streams"], 5);
  assert_eq!(route["webrtc"], "calls");
  let ports = on.gateways.values().map(|one| one.ports.clone()).next();
  let ports: Vec<_> = ports.into_iter().flatten().collect();
  assert_eq!(ports, [(443, false), (443, true), (3478, true)]);

  let off = plan(&objects("{}"));
  let route = &config(&off)["virtual_servers"][0]["routes"][0];
  assert!(route["webtransport"].is_null() && route["webrtc"].is_null());
}

#[test]
fn the_most_extreme_values_that_the_cluster_takes_are_no_danger_for_the_gateway() {
  let long = "a".repeat(1000);
  let rules_of = format!(
    "
    - name: times
      matches: [{{ path: {{ value: /{long} }} }}, {{ path: {{ type: Exact, value: / }} }}]
      timeouts: {{ request: 99999h, backendRequest: 1ms }}
      retry: {{ codes: [400, 404, 599], attempts: 2000000000, backoff: 99999h }}
      backendRefs: [{{ name: one, port: 80, weight: 1000000 }}, {{ name: two, port: 80 }}]
    - matches: [{{ path: {{ value: /none }} }}]
      timeouts: {{ request: 0s, backendRequest: 0s }}
      retry: {{ attempts: 0 }}
      backendRefs: [{{ name: one, port: 80, weight: 0 }}]
    - matches: [{{ path: {{ value: /filters/ }} }}]
      filters:
        - type: CORS
          cors: {{ allowOrigins: ['*'], maxAge: 2147483647, allowCredentials: true }}
        - type: RequestMirror
          requestMirror:
            backendRef: {{ name: two, port: 80 }}
            fraction: {{ numerator: 1, denominator: 2147483647 }}
        - type: RequestHeaderModifier
          requestHeaderModifier:
            set: [{{ name: x, value: '{long}' }}]
            add: [{{ name: y, value: ' a b ' }}]
            remove: [host, content-length, z]
        - type: URLRewrite
          urlRewrite: {{ hostname: b.example.com, path: {{ type: ReplacePrefixMatch, replacePrefixMatch: '' }} }}
      backendRefs: [{{ name: one, port: 80 }}]
    - matches: [{{ path: {{ value: /go }} }}]
      filters:
        - type: RequestRedirect
          requestRedirect: {{ port: 65535, statusCode: 308, path: {{ type: ReplaceFullPath, replaceFullPath: '/$a?b' }} }}
"
  );
  let policies = "---
apiVersion: limentin.io/v1alpha1
kind: RoutePolicy
metadata: { name: most, namespace: shop }
spec:
  targetRefs: [{ group: gateway.networking.k8s.io, kind: HTTPRoute, name: a }]
  limits: [{ requests: 1000000, seconds: 86400, burst: 1000000 }, { requests: 1, seconds: 86400 }]
  idleSeconds: 86400
  maxRequestBytes: 1
---
apiVersion: limentin.io/v1alpha1
kind: BackendPolicy
metadata: { name: most, namespace: shop }
spec:
  targetRefs: [{ kind: Service, name: one }]
  sticky: { cookie: a, seconds: 31536000 }
  health: { path: /, intervalSeconds: 3600, timeoutSeconds: 3600 }
  connections: 1000000
  queue: { length: 100000, timeoutSeconds: 3600 }
  slowStartSeconds: 3600
  passive: { failures: 1000, pauseSeconds: 3600 }
";
  let route = route("a", "'*.example.com', a.example.com", &rules_of);
  let plan = plan(&format!("{route}{policies}"));
  let accepted = route_condition(&plan, "a", "Accepted");
  assert_eq!(accepted.as_deref(), Some("True Accepted"));
}

/// Two pods with a model server each, one that isn't ready, and somebody else's.
const MODELS: &str = "---
apiVersion: v1
kind: Pod
metadata: { name: m1, namespace: shop, labels: { app: llm, x: y } }
status: { podIP: 10.0.1.1, conditions: [{ type: Ready, status: 'True' }] }
---
apiVersion: v1
kind: Pod
metadata: { name: m2, namespace: shop, labels: { app: llm }, deletionTimestamp: '2026-01-01T00:00:00Z' }
status: { podIP: 10.0.1.2, conditions: [{ type: Ready, status: 'True' }] }
---
apiVersion: v1
kind: Pod
metadata: { name: m3, namespace: shop, labels: { app: llm } }
status: { podIP: 10.0.1.3, conditions: [{ type: Ready, status: 'False' }] }
---
apiVersion: v1
kind: Pod
metadata: { name: m4, namespace: other, labels: { app: llm } }
status: { podIP: 10.0.1.4, conditions: [{ type: Ready, status: 'True' }] }
";

/// A pool of them, and a route to it.
fn models(spec: &str) -> String {
  let route = route(
    "a",
    "",
    "[{ backendRefs: [{ group: inference.networking.k8s.io, kind: InferencePool, name: llm }] }]",
  );
  format!(
    "{MODELS}---
apiVersion: inference.networking.k8s.io/v1
kind: InferencePool
metadata: {{ name: llm, namespace: shop }}
spec: {{ selector: {{ matchLabels: {{ app: llm }} }}, targetPorts: [{{ number: 8000 }}], {spec} }}
{route}"
  )
}

fn pool<'a>(config: &'a Value, start: &str) -> Option<&'a Value> {
  let mut pools = config["pools"].as_array()?.iter();
  pools.find(|pool| {
    pool["name"]
      .as_str()
      .is_some_and(|name| name.starts_with(start))
  })
}

#[test]
fn an_inference_pool_has_its_pods_and_its_picker() {
  let plan = plan(&models(
    "endpointPickerRef: { name: one, port: { number: 80 }, failureMode: FailOpen }",
  ));
  let config = config(&plan);
  let models = pool(&config, "shop-llm-ai").expect("a pool");
  assert_eq!(
    models["servers"],
    json!([
      { "address": "10.0.1.1:8000", "state": "enabled" },
      { "address": "10.0.1.2:8000", "state": "drain" },
    ])
  );
  let picker = pool(&config, "shop-one-picker").expect("a picker");
  assert_eq!(
    models["picker"],
    json!({ "pool": picker["name"], "open": true })
  );
  assert_eq!(picker["tls"]["verify"], false);
  for kind in ["Accepted", "ResolvedRefs"] {
    let resolved = route_condition(&plan, "a", kind);
    assert_eq!(resolved.as_deref(), Some(format!("True {kind}").as_str()));
    let resolved = route_condition(&plan, "llm", kind);
    assert_eq!(resolved.as_deref(), Some(format!("True {kind}").as_str()));
  }
}

#[test]
fn without_its_picker_a_pool_is_closed_or_open() {
  let status = |spec: &str| {
    let plan = plan(&models(spec));
    let config = config(&plan);
    let rules = rules(&config, None, "/");
    let resolved = route_condition(&plan, "llm", "ResolvedRefs");
    (
      rules[0]["answer"]["status"].as_u64(),
      resolved.unwrap_or_default(),
    )
  };
  // Nobody is meant to choose, so the gateway does.
  assert_eq!(status(""), (None, "True ResolvedRefs".to_owned()));
  let empty = "endpointPickerRef: { name: empty, port: { number: 80 }";
  assert_eq!(status(&format!("{empty} }}")).0, Some(503));
  assert_eq!(
    status(&format!("{empty}, failureMode: FailOpen }}")).0,
    None
  );
  let (answer, resolved) = status("endpointPickerRef: { name: gone, port: { number: 80 } }");
  assert_eq!(
    (answer, resolved.as_str()),
    (Some(500), "False InvalidExtensionRef")
  );
}

#[test]
fn a_pool_without_a_route_names_no_gateway() {
  let all = models("");
  let (only_pool, _) = all.rsplit_once("---").expect("a route");
  let plan = plan(only_pool);
  assert_eq!(route_condition(&plan, "llm", "Accepted"), None);
}

#[test]
fn the_copies_of_a_gateway_find_each_other_and_nobody_else() {
  let route = route("a", "", "[{ backendRefs: [{ name: one, port: 80 }] }]");
  let plan = plan(&route);
  let config = config(&plan);
  let cluster = &config["cluster"];
  let from = cluster["members_from"].as_str().expect("a name");
  assert!(from.ends_with("-limentin-peers.shop.svc:19148"), "{from}");
  assert_eq!(cluster["same_config"], false);
  // Another secret than that of the cookies, because every visitor sees what that one signs.
  assert!(cluster["secret_file"].is_string());
  assert_ne!(cluster["secret_file"], config["cookie_secret_file"]);
}

/// A gateway with these listeners, which lets in what other namespaces add.
fn gateway(listeners: &str) -> String {
  format!(
    "---
apiVersion: gateway.networking.k8s.io/v1
kind: Gateway
metadata: {{ name: main, namespace: shop, uid: main-uid, generation: 3 }}
spec:
  gatewayClassName: limentin
  allowedListeners: {{ namespaces: {{ from: All }} }}
  listeners: {listeners}
"
  )
}

/// Listeners that somebody else adds to it.
fn listener_set(listeners: &str) -> String {
  format!(
    "---
apiVersion: gateway.networking.k8s.io/v1
kind: ListenerSet
metadata: {{ name: more, namespace: other, uid: more-uid, generation: 1 }}
spec:
  parentRef: {{ name: main, namespace: shop }}
  listeners: {listeners}
"
  )
}

fn set_listener_reason(plan: &limentin_kube_translate::Plan) -> Option<String> {
  let status = plan.statuses.iter().find_map(|status| match status {
    StatusChange::ListenerSet { status, .. } => status.listeners.first(),
    _ => None,
  });
  let mut conditions = status?.conditions.iter();
  let accepted = conditions.find(|one| one.type_ == "Accepted")?;
  Some(accepted.reason.clone())
}

#[test]
fn a_certificate_of_somebody_else_does_no_harm() {
  let pair = |place: &str, hosts: &[&str]| {
    let made = certificate(hosts);
    secret(place, &made.cert.pem(), &made.signing_key.serialize_pem())
  };
  let ours = gateway(
    "[{ name: bank, protocol: HTTPS, port: 443, hostname: '*.bank.example', \
       tls: { certificateRefs: [{ name: cert }] } }]",
  );
  let theirs = listener_set(
    "[{ name: any, protocol: HTTPS, port: 443, \
       tls: { certificateRefs: [{ name: first }, { name: second }] } }]",
  );
  // The gateway would refuse its whole config because of such names.
  let strange = ["f*o.example", "a..b", "", ".", "**.a.example", "a.example."];
  let mut names = vec!["login.bank.example", "good.example"];
  names.extend(strange);
  let route = route("a", "", "[{ backendRefs: [{ name: one, port: 80 }] }]");
  let plan = plan(&format!(
    "{ours}{theirs}{route}{}{}{}",
    pair("shop/cert", &["bank.example"]),
    pair("other/first", &["first.example"]),
    pair("other/second", &names),
  ));
  let config = config(&plan);
  let certificates = config["certificates"].as_array().expect("no certificates");
  let mut serve: Vec<String> = certificates
    .iter()
    .map(|one| one["serve"].to_string())
    .collect();
  serve.sort();
  // `login.bank.example` belongs to the listener of the gateway, which has a certificate for it.
  assert_eq!(
    serve,
    [
      r#"["*","first.example"]"#,
      r#"["*.bank.example"]"#,
      r#"["good.example"]"#
    ]
  );
}

#[test]
fn nobody_takes_the_ports_that_the_gateway_needs() {
  let http =
    |port: u16, protocol: &str| format!("[{{ name: a, port: {port}, protocol: {protocol} }}]");
  // The agent has it, so the gateway couldn't listen, and would keep its old config forever.
  let own = plan(&gateway(&http(19146, "HTTP")));
  let accepted = listener_condition(&own, "a", "Accepted");
  assert_eq!(accepted.as_deref(), Some("False PortUnavailable"));
  let udp = plan(&gateway(&http(19146, "UDP")));
  let accepted = listener_condition(&udp, "a", "Accepted");
  assert_eq!(accepted.as_deref(), Some("True Accepted"));

  let main = gateway(&http(80, "HTTP"));
  for (port, protocol, reason) in [
    (19145, "HTTP", "PortUnavailable"),
    (19146, "TCP", "PortUnavailable"),
    (19148, "UDP", "PortUnavailable"),
    (19147, "HTTP", "Accepted"),
  ] {
    let plan = plan(&format!("{main}{}", listener_set(&http(port, protocol))));
    assert_eq!(
      set_listener_reason(&plan).as_deref(),
      Some(reason),
      "{port}"
    );
    let config = config(&plan);
    assert!(config["metrics"].is_object() && config["cluster"].is_object());
  }
}

#[test]
fn what_the_gateway_would_refuse_stays_out_of_its_config() {
  let backend = "backendRefs: [{ name: one, port: 80 }]";
  let good = format!("{{ matches: [{{ path: {{ value: /good }} }}], {backend} }}");
  let redirect = |what: &str| {
    format!("{{ filters: [{{ type: RequestRedirect, requestRedirect: {{ {what} }} }}] }}")
  };
  for bad in [
    format!("{{ matches: [{{ path: {{ value: '/a%+5' }} }}], {backend} }}"),
    redirect("statusCode: 200"),
    redirect("path: { type: ReplaceFullPath, replaceFullPath: \"/a?b\\r\\nx: y\" }"),
  ] {
    let plan = plan(&route("a", "", &format!("[{good}, {bad}]")));
    let partly = route_condition(&plan, "a", "PartiallyInvalid");
    assert_eq!(partly.as_deref(), Some("True UnsupportedValue"), "{bad}");
  }
}

#[test]
fn a_name_that_no_certificate_has_closes_only_its_service() {
  let policy = |name: &str| {
    format!(
      "---
apiVersion: gateway.networking.k8s.io/v1
kind: BackendTLSPolicy
metadata: {{ name: p, namespace: shop, generation: 1 }}
spec:
  targetRefs: [{{ group: '', kind: Service, name: one }}]
  validation:
    wellKnownCACertificates: System
    hostname: one.example
    subjectAltNames: [{{ type: URI, uri: '{name}' }}]
"
    )
  };
  let route = route("a", "", "[{ backendRefs: [{ name: one, port: 80 }] }]");
  let good = plan(&format!("{route}{}", policy("spiffe://x/y")));
  assert_eq!(servers(&config(&good)).len(), 2);
  // Without the name, a server that isn't meant could answer.
  let bad = plan(&format!("{route}{}", policy("urn:a:b")));
  assert!(servers(&config(&bad)).is_empty());
  assert_eq!(rules(&config(&bad), None, "/")[0]["answer"]["status"], 500);
}

#[test]
fn two_policies_that_say_the_same_count_for_themselves() {
  let policy = |route: &str| {
    format!(
      "---
apiVersion: limentin.io/v1alpha1
kind: RoutePolicy
metadata: {{ name: for-{route}, namespace: shop, generation: 1 }}
spec:
  targetRefs: [{{ group: gateway.networking.k8s.io, kind: HTTPRoute, name: {route} }}]
  limits: [{{ requests: 10 }}]
"
    )
  };
  let to = |path: &str| {
    format!(
      "[{{ matches: [{{ path: {{ value: {path} }} }}], backendRefs: [{{ name: one, port: 80 }}] }}]"
    )
  };
  let routes = route("a", "", &to("/a")) + &route("b", "", &to("/b"));
  let config = config(&plan(&format!("{routes}{}{}", policy("a"), policy("b"))));
  assert_eq!(config["limiters"].as_array().map(Vec::len), Some(2));
}
