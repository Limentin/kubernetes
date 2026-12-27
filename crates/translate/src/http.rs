use std::cmp::Reverse;
use std::collections::BTreeMap;

use jiff::Timestamp;
use limentin_kube_api::{
  BackendRef, Cors, Filter, GrpcMatch, GrpcRoute, HttpMatch, HttpRoute, ObjectRef, PathChange,
  Redirect, Retry, RoutePolicySpec, Timeouts, ValueMatch,
};
use serde_json::{Map, Value, json};

use crate::duration;
use crate::files::{Files, short_hash};
use crate::headers::{self, Headers};
use crate::host::precision;
use crate::inference::is_inference;
use crate::policy::{Own, RoutePolicies};
use crate::pool::{Pools, Target, Use, check_backend};
use crate::status::Problem;
use crate::text::{self, equals, fits, plain};
use crate::world::{Key, World, age, key_of};

/// Which paths a match is for.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum PathMatch {
  Exact(String),
  /// Without a slash at the end, except for `/`.
  Prefix(String),
  /// A condition.
  Fits(String),
}

/// When one of a route's rules is for a request.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Match {
  path: PathMatch,
  method: Option<String>,
  /// Conditions about headers and the query.
  headers: Vec<String>,
  query: Vec<String>,
}

impl Match {
  fn everything() -> Self {
    Self {
      path: PathMatch::Prefix("/".to_owned()),
      method: None,
      headers: Vec::new(),
      query: Vec::new(),
    }
  }

  fn conditions(&self) -> Vec<String> {
    let method = self.method.iter().map(|method| equals("method", method));
    let path = match &self.path {
      PathMatch::Fits(condition) => Some(condition.clone()),
      _ => None,
    };
    method
      .chain(self.headers.iter().cloned())
      .chain(self.query.iter().cloned())
      .chain(path)
      .collect()
  }
}

/// Some actions of the gateway, and what must hold besides the match.
#[derive(Clone, Debug, Default)]
struct Step {
  when: Vec<String>,
  /// A condition with a regular expression, whose finds the actions use. It has to come last.
  finds: Option<String>,
  actions: Map<String, Value>,
}

impl Step {
  fn new(actions: impl IntoIterator<Item = (&'static str, Value)>) -> Self {
    let named = |(name, value): (&str, Value)| (name.to_owned(), value);
    Self {
      actions: actions.into_iter().map(named).collect(),
      ..Self::default()
    }
  }

  fn when(mut self, condition: impl Into<String>) -> Self {
    self.when.push(condition.into());
    self
  }

  fn put(&mut self, name: &str, value: Value) {
    self.actions.insert(name.to_owned(), value);
  }
}

/// In this order the first match that fits wins: the closest host, then the path, the method, the
/// headers and the query, then the older route and the earlier rule.
type Order = (
  Reverse<usize>,
  u8,
  Reverse<usize>,
  bool,
  Reverse<usize>,
  Reverse<usize>,
  (Timestamp, Key),
  usize,
);

/// One match of one rule, with everything that the gateway has to do for it.
#[derive(Clone, Debug)]
pub(crate) struct Candidate<'a> {
  order: Order,
  pub path: PathMatch,
  conditions: Vec<String>,
  steps: Vec<Step>,
  pub options: Options<'a>,
}

/// What the gateway sets for a path, not for one request.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Options<'a> {
  pub policy: Option<&'a RoutePolicySpec>,
  /// How long an answer may be silent, if the rule says so.
  pub idle_seconds: Option<u32>,
}

/// A rule of an `HTTPRoute` or a `GRPCRoute`.
struct Rule<'a> {
  name: Option<&'a str>,
  matches: Vec<Result<Match, Problem>>,
  filters: &'a [Filter],
  backends: &'a [BackendRef],
  timeouts: Option<&'a Timeouts>,
  retry: Option<&'a Retry>,
}

/// A route about requests, of either kind.
#[derive(Clone, Copy)]
pub(crate) enum Route<'a> {
  Http(&'a HttpRoute),
  Grpc(&'a GrpcRoute),
}

impl<'a> Route<'a> {
  fn kind(self) -> &'static str {
    match self {
      Self::Http(_) => "HTTPRoute",
      Self::Grpc(_) => "GRPCRoute",
    }
  }

  fn meta(self) -> &'a k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta {
    match self {
      Self::Http(route) => &route.metadata,
      Self::Grpc(route) => &route.metadata,
    }
  }

  /// Everything that gets a part of the requests.
  pub fn backends(self) -> Vec<&'a ObjectRef> {
    let rules = self.rules().into_iter();
    let backends = rules.flat_map(|rule| rule.backends);
    backends.map(|backend| &backend.object).collect()
  }

  fn rules(self) -> Vec<Rule<'a>> {
    match self {
      Self::Http(route) => {
        let rules = route.spec.rules.iter();
        rules
          .map(|rule| Rule {
            name: rule.name.as_deref(),
            matches: rule.matches.iter().map(http_match).collect(),
            filters: &rule.filters,
            backends: &rule.backend_refs,
            timeouts: rule.timeouts.as_ref(),
            retry: rule.retry.as_ref(),
          })
          .collect()
      }
      Self::Grpc(route) => {
        let rules = route.spec.rules.iter();
        rules
          .map(|rule| Rule {
            name: rule.name.as_deref(),
            matches: rule.matches.iter().map(grpc_match).collect(),
            filters: &rule.filters,
            backends: &rule.backend_refs,
            timeouts: None,
            retry: None,
          })
          .collect()
      }
    }
  }
}

impl Rule<'_> {
  /// What the gateway can't do. Such a rule is left out as a whole, because doing only a part of
  /// it could let somebody in.
  fn check(&self) -> Result<(), Problem> {
    if let Some(Err(problem)) = self.matches.iter().find(|one| one.is_err()) {
      return Err(problem.clone());
    }
    let of_backends = self.backends.iter().flat_map(|backend| &backend.filters);
    for filter in self.filters.iter().chain(of_backends) {
      check_filter(filter)?;
    }
    let times = self.timeouts.iter();
    let times = times.flat_map(|times| [&times.request, &times.backend_request]);
    let times = times.chain(self.retry.iter().map(|retry| &retry.backoff));
    for time in times.flatten() {
      if duration::milliseconds(time).is_none() {
        let text = format!("{time:?} is not a time");
        return Err(Problem::new("UnsupportedValue", text));
      }
    }
    Ok(())
  }
}

fn check_filter(filter: &Filter) -> Result<(), Problem> {
  let missing = || {
    let text = format!("the filter {} isn't known, or has no values", filter.kind);
    Err(Problem::new("UnsupportedValue", text))
  };
  let check_path = |change: Option<&PathChange>| {
    let new = change.and_then(|change| {
      let full = change.replace_full_path.as_ref();
      full.or(change.replace_prefix_match.as_ref())
    });
    match new {
      Some(new) if !new.is_empty() => text::check_new_path(new),
      _ => Ok(()),
    }
  };
  match filter.kind.as_str() {
    "RequestHeaderModifier" => filter
      .request_header_modifier
      .as_ref()
      .map_or_else(missing, headers::check),
    "ResponseHeaderModifier" => filter
      .response_header_modifier
      .as_ref()
      .map_or_else(missing, headers::check),
    "RequestMirror" if filter.request_mirror.is_some() => Ok(()),
    "RequestRedirect" => match &filter.request_redirect {
      Some(redirect) => match redirect.status_code.unwrap_or(302) {
        301 | 302 | 303 | 307 | 308 => check_path(redirect.path.as_ref()),
        other => {
          let text = format!("{other} is not the status of a redirect");
          Err(Problem::new("UnsupportedValue", text))
        }
      },
      None => missing(),
    },
    "URLRewrite" => match &filter.url_rewrite {
      Some(rewrite) => check_path(rewrite.path.as_ref()),
      None => missing(),
    },
    "CORS" => match &filter.cors {
      Some(cors) => {
        let texts = cors.allow_origins.iter().chain(&cors.allow_headers);
        let mut texts = texts.chain(&cors.expose_headers).chain(&cors.allow_methods);
        if texts.any(|text| !text.bytes().all(|b| b.is_ascii_graphic())) {
          let text = "the filter CORS has a value that can't be in a header";
          return Err(Problem::new("UnsupportedValue", text));
        }
        Ok(())
      }
      None => missing(),
    },
    // It leads nowhere, which its own condition says, and such requests get an error.
    "ExtensionRef" => Ok(()),
    _ => missing(),
  }
}

/// What is wrong with a route: with the objects that it names, and with rules that are left out.
pub(crate) struct Health {
  pub resolved: Result<(), Problem>,
  /// Some rules, or all of them.
  pub left_out: Option<(bool, Problem)>,
}

pub(crate) fn check(world: &World, route: Route<'_>) -> Health {
  let namespace = route.meta().namespace.as_deref().unwrap_or("");
  let rules = route.rules();
  let mut resolved = Ok(());
  let mut left_out: Option<Problem> = None;
  let mut count = 0;
  for (number, rule) in rules.iter().enumerate() {
    let backend_filters = rule.backends.iter().flat_map(|backend| &backend.filters);
    let filters = rule.filters.iter().chain(backend_filters);
    let mut objects: Vec<&ObjectRef> = rule.backends.iter().map(|one| &one.object).collect();
    for filter in filters {
      objects.extend(filter.request_mirror.as_ref().map(|one| &one.backend_ref));
      if filter.kind == "ExtensionRef" && resolved.is_ok() {
        let text = format!("rule {}: there are no filters of other kinds", number + 1);
        resolved = Err(Problem::new("InvalidKind", text));
      }
    }
    for object in objects {
      resolved = resolved.and(check_backend(world, route.kind(), namespace, object));
    }
    if let Err(problem) = rule.check() {
      count += 1;
      let text = format!("rule {} is left out: {}", number + 1, problem.message);
      left_out.get_or_insert(Problem::new(problem.reason, text));
    }
  }
  Health {
    resolved,
    left_out: left_out.map(|problem| (count == rules.len(), problem)),
  }
}

fn http_match(one: &HttpMatch) -> Result<Match, Problem> {
  let path = match &one.path {
    None => PathMatch::Prefix("/".to_owned()),
    Some(path) => {
      let value = path.value.as_deref().unwrap_or("/");
      match path.kind.as_deref().unwrap_or("PathPrefix") {
        "Exact" => PathMatch::Exact(text::path(value)?),
        "PathPrefix" => {
          let path = text::path(value)?;
          let short = path.trim_end_matches('/');
          PathMatch::Prefix(if short.is_empty() { "/" } else { short }.to_owned())
        }
        "RegularExpression" => PathMatch::Fits(fits("path", value)?),
        other => return Err(unknown("path", other)),
      }
    }
  };
  Ok(Match {
    path,
    method: one.method.clone(),
    headers: values("header", &one.headers)?,
    query: values("query", &one.query_params)?,
  })
}

fn unknown(what: &str, kind: &str) -> Problem {
  let text = format!("{kind} is no way to compare a {what} that the gateway knows");
  Problem::new("UnsupportedValue", text)
}

fn values(kind: &str, all: &[ValueMatch]) -> Result<Vec<String>, Problem> {
  let mut conditions = Vec::new();
  let mut seen = Vec::new();
  for one in all {
    let name = if kind == "header" {
      one.name.to_ascii_lowercase()
    } else {
      one.name.clone()
    };
    // The API wants only the first one with the same name to count.
    if seen.contains(&name) {
      continue;
    }
    let field = text::field(kind, &name)?;
    let value = one.value.as_deref().unwrap_or_default();
    conditions.push(match one.kind.as_deref().unwrap_or("Exact") {
      "Exact" => equals(&field, value),
      "RegularExpression" => fits(&field, value)?,
      other => return Err(unknown(kind, other)),
    });
    seen.push(name);
  }
  Ok(conditions)
}

fn grpc_match(one: &GrpcMatch) -> Result<Match, Problem> {
  let path = match &one.method {
    None => PathMatch::Prefix("/".to_owned()),
    Some(method) => {
      let service = method.service.as_deref().filter(|name| !name.is_empty());
      let name = method.method.as_deref().filter(|name| !name.is_empty());
      match (method.kind.as_deref().unwrap_or("Exact"), service, name) {
        ("Exact", Some(service), Some(name)) => {
          PathMatch::Exact(text::path(&format!("/{service}/{name}"))?)
        }
        ("Exact", Some(service), None) => PathMatch::Prefix(text::path(&format!("/{service}"))?),
        ("Exact", None, Some(name)) => {
          PathMatch::Fits(fits("path", &format!("/[^/]+/{}", regex::escape(name)))?)
        }
        ("RegularExpression", service, name) if service.or(name).is_some() => {
          let part = |part: Option<&str>| part.map_or_else(|| "[^/]+".to_owned(), wrapped);
          PathMatch::Fits(fits("path", &format!("/{}/{}", part(service), part(name)))?)
        }
        ("Exact" | "RegularExpression", ..) => PathMatch::Prefix("/".to_owned()),
        (other, ..) => return Err(unknown("method", other)),
      }
    }
  };
  Ok(Match {
    path,
    method: None,
    headers: values("header", &one.headers)?,
    query: Vec::new(),
  })
}

fn wrapped(expression: &str) -> String {
  format!("(?:{expression})")
}

/// What candidates need besides pools.
#[derive(Default)]
pub(crate) struct Extras {
  pub splits: BTreeMap<String, Value>,
  pub limiters: BTreeMap<String, Value>,
}

/// Where the requests come in.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Door {
  pub port: u16,
  pub https: bool,
}

const MODEL_THINKS: u32 = 600;

/// Everything that is needed to translate the rules of a route for one gateway.
pub(crate) struct Compiler<'a, 'b> {
  pub pools: &'b mut Pools<'a>,
  pub files: &'b mut Files,
  pub policies: &'a RoutePolicies<'a>,
  pub extras: &'b mut Extras,
}

impl<'a> Compiler<'a, '_> {
  /// All matches of a route. The host comes into their order later, because a route can have
  /// several.
  pub fn candidates(&mut self, route: Route<'a>, door: Door) -> Vec<Candidate<'a>> {
    let mut candidates = Vec::new();
    let key = key_of(route.meta());
    let mut number = 0;
    for rule in route.rules() {
      if rule.check().is_err() {
        continue;
      }
      let policy = self.policies.of(route.kind(), &key, rule.name);
      let mut matches: Vec<Match> = rule.matches.iter().flatten().cloned().collect();
      if matches.is_empty() {
        matches.push(Match::everything());
      }
      // A model can think for a long time before it says anything.
      let mut backends = rule.backends.iter();
      let silent = backends
        .any(|one| is_inference(route.kind(), &one.object))
        .then_some(MODEL_THINKS);
      for one in matches {
        let steps = self.steps(route, &rule, &one.path, policy, door);
        let (kind, length) = match &one.path {
          PathMatch::Exact(path) => (0, path.len()),
          PathMatch::Fits(condition) => (1, condition.len()),
          PathMatch::Prefix(path) => (2, path.len()),
        };
        candidates.push(Candidate {
          order: (
            Reverse(0),
            kind,
            Reverse(length),
            one.method.is_none(),
            Reverse(one.headers.len()),
            Reverse(one.query.len()),
            age(route.meta()),
            number,
          ),
          conditions: one.conditions(),
          path: one.path,
          steps,
          options: Options {
            policy: policy.map(|policy| policy.spec),
            idle_seconds: idle(rule.timeouts).or(silent),
          },
        });
        number += 1;
      }
    }
    candidates
  }

  fn steps(
    &mut self,
    route: Route<'_>,
    rule: &Rule<'_>,
    path: &PathMatch,
    policy: Option<&Own<'_, RoutePolicySpec>>,
    door: Door,
  ) -> Vec<Step> {
    let mut steps = Vec::new();
    let mut base = Work::default();
    for filter in rule.filters {
      if let Some(cors) = &filter.cors {
        cors_steps(cors, &mut steps);
      }
    }
    if let Some(policy) = policy {
      self.limits(policy, &mut steps);
    }
    self.apply(route, rule.filters, path, door, &mut base);
    if let Some(redirect) = base.redirect.take() {
      // The query of the client goes along, if there is one.
      let (to, status) = redirect;
      let with_query = Step::new([redirect_to(&format!("{to}?${{query}}"), status)]);
      let without = Step::new([redirect_to(&to, status)]);
      for step in [with_query.when("query"), without] {
        steps.push(base.finish(step));
      }
      return steps;
    }
    for copy in base.copies.drain(..) {
      steps.push(Step::new([("copy_to", copy)]));
    }
    let shares = self.shares(route, rule);
    let split = self.split(&shares);
    let last = shares.len().saturating_sub(1);
    for (number, (target, _, filters)) in shares.into_iter().enumerate() {
      let mut work = base.clone();
      self.apply(route, filters, path, door, &mut work);
      let condition = split
        .as_ref()
        .filter(|_| number < last)
        .map(|name| format!("split.{name} == '{number}'"));
      for copy in work.copies.drain(..) {
        let mut step = Step::new([("copy_to", copy)]);
        step.when.extend(condition.clone());
        steps.push(step);
      }
      let target = if work.is_broken {
        Target::Wrong
      } else {
        target
      };
      let mut step = match target {
        Target::Pool(pool) => Step::new([("pool", json!(pool))]),
        Target::Nobody => own_answer(503, "no server is available"),
        Target::Wrong => own_answer(500, "this route leads nowhere"),
      };
      if let Some(timeouts) = rule.timeouts.and_then(times) {
        step.put("timeouts", timeouts);
      }
      step.when.extend(condition);
      steps.push(work.finish(step));
    }
    steps
  }

  /// Where the requests of a rule go, and how much to each place.
  fn shares<'r>(&mut self, route: Route<'_>, rule: &Rule<'r>) -> Vec<(Target, u32, &'r [Filter])> {
    let namespace = route.meta().namespace.as_deref().unwrap_or("");
    let what_for = match route {
      Route::Http(_) => Use::Http,
      Route::Grpc(_) => Use::Grpc,
    };
    let mut shares: Vec<(Target, u32, &[Filter])> = Vec::new();
    for backend in rule.backends {
      let weight = backend.weight.unwrap_or(1);
      if weight == 0 {
        continue;
      }
      let object = &backend.object;
      let target = self.pools.target(
        route.kind(),
        namespace,
        object,
        what_for,
        rule.retry,
        self.files,
      );
      shares.push((target, weight, &backend.filters));
    }
    if shares.is_empty() {
      shares.push((Target::Wrong, 1, &[]));
    }
    shares
  }

  fn split(&mut self, shares: &[(Target, u32, &[Filter])]) -> Option<String> {
    if shares.len() < 2 {
      return None;
    }
    let weights: Vec<u32> = shares.iter().map(|(_, weight, _)| *weight).collect();
    Some(random_split(&weights, &mut self.extras.splits))
  }

  /// Each policy counts for itself. Two that say the same are still about different routes, maybe
  /// of different people.
  fn limits(&mut self, policy: &Own<'_, RoutePolicySpec>, steps: &mut Vec<Step>) {
    for limit in &policy.spec.limits {
      let mut limiter = Map::new();
      let mut put = |name: &str, value: Value| limiter.insert(name.to_owned(), value);
      if let Some(requests) = limit.requests {
        put("requests", json!(requests));
        put("seconds", json!(limit.seconds));
        put("burst", json!(limit.burst));
      }
      if let Some(concurrent) = limit.concurrent {
        put("concurrent", json!(concurrent));
      }
      if limit.requests.or(limit.concurrent).is_none() {
        continue;
      }
      let header = limit.header.as_ref().map(|name| name.to_ascii_lowercase());
      let field = header.and_then(|name| text::field("header", &name).ok());
      let keys = match &field {
        // Leaving the header out must not be a way around the limit.
        Some(field) => vec![
          (field.as_str(), Some(field.clone())),
          ("client", Some(format!("!{field}"))),
        ],
        None => vec![("client", None)],
      };
      for (by, condition) in keys {
        let mut limiter = limiter.clone();
        limiter.insert("by".to_owned(), json!(format!("${{{by}}}")));
        let limiter = Value::Object(limiter);
        let name = format!(
          "l-{}",
          short_hash(format!("{limiter} {:?}", key_of(policy.meta)).as_bytes())
        );
        let mut step = Step::new([("limit", json!(name))]);
        step.when.extend(condition);
        steps.push(step);
        if let Value::Object(mut limiter) = limiter {
          limiter.insert("name".to_owned(), json!(name));
          self.extras.limiters.insert(name, Value::Object(limiter));
        }
      }
    }
  }

  fn apply(
    &mut self,
    route: Route<'_>,
    filters: &[Filter],
    path: &PathMatch,
    door: Door,
    work: &mut Work,
  ) {
    let namespace = route.meta().namespace.as_deref().unwrap_or("");
    for filter in filters {
      if let Some(change) = &filter.request_header_modifier {
        work.headers.apply(change);
      }
      if let Some(change) = &filter.response_header_modifier {
        work.answer_headers.apply(change);
      }
      if let Some(mirror) = &filter.request_mirror {
        let what_for = match route {
          Route::Http(_) => Use::Http,
          Route::Grpc(_) => Use::Grpc,
        };
        let object = &mirror.backend_ref;
        let target = self
          .pools
          .target(route.kind(), namespace, object, what_for, None, self.files);
        let percent = match (&mirror.percent, &mirror.fraction) {
          (Some(percent), _) => f64::from(*percent),
          (None, Some(part)) => {
            f64::from(part.numerator) * 100.0 / f64::from(part.denominator.unwrap_or(100).max(1))
          }
          (None, None) => 100.0,
        };
        if let Target::Pool(pool) = target
          && percent > 0.0
        {
          let copy = json!({ "pool": pool, "percent": percent.min(100.0) });
          work.copies.push(copy);
        }
      }
      if let Some(redirect) = &filter.request_redirect {
        let (to, finds) = redirect_target(redirect, path, door);
        work.redirect = Some((to, redirect.status_code.unwrap_or(302)));
        work.finds = finds;
      }
      if let Some(rewrite) = &filter.url_rewrite {
        if let Some(host) = &rewrite.hostname {
          work.headers.set("host", plain(host));
        }
        if let Some(change) = &rewrite.path {
          let (to, finds) = new_path(change, path);
          work.rewrite = Some(to);
          work.finds = finds;
        }
      }
      if filter.kind == "ExtensionRef" {
        work.is_broken = true;
      }
    }
  }
}

/// A split by chance, in which a request always gets the same part.
pub(crate) fn random_split(weights: &[u32], splits: &mut BTreeMap<String, Value>) -> String {
  let name = format!("s-{}", short_hash(format!("{weights:?}").as_bytes()));
  let part =
    |(number, weight): (usize, &u32)| json!({ "value": number.to_string(), "weight": weight });
  let parts: Vec<Value> = weights.iter().enumerate().map(part).collect();
  splits.insert(
    name.clone(),
    json!({ "name": name, "by": "${random}", "parts": parts }),
  );
  name
}

/// What the filters of a rule and of a backend make of a request.
#[derive(Clone, Debug, Default)]
struct Work {
  headers: Headers,
  answer_headers: Headers,
  copies: Vec<Value>,
  rewrite: Option<String>,
  redirect: Option<(String, u16)>,
  finds: Option<String>,
  is_broken: bool,
}

impl Work {
  /// The last step for a request, with all changes in it.
  fn finish(&self, mut step: Step) -> Step {
    let goes_on = step.actions.contains_key("pool");
    if goes_on {
      if let Some(headers) = self.headers.clone().into_config() {
        step.put("headers", headers);
      }
      if let Some(path) = &self.rewrite {
        step.put("rewrite", json!(path));
      }
    }
    if goes_on || step.actions.contains_key("redirect") {
      step.finds.clone_from(&self.finds);
    }
    if let Some(headers) = self.answer_headers.clone().into_config() {
      step.put("answer_headers", headers);
    }
    step.put("last", json!(true));
    step
  }
}

fn own_answer(status: u16, text: &str) -> Step {
  Step::new([("answer", json!({ "status": status, "text": text }))])
}

fn redirect_to(to: &str, status: u16) -> (&'static str, Value) {
  ("redirect", json!({ "to": to, "status": status }))
}

fn times(timeouts: &Timeouts) -> Option<Value> {
  let time = |time: &Option<String>| {
    let time = time.as_deref().and_then(duration::milliseconds);
    // 0 is no limit.
    time.filter(|time| *time > 0)
  };
  let mut all = Map::new();
  if let Some(time) = time(&timeouts.request) {
    all.insert("answer_ms".to_owned(), json!(time));
  }
  if let Some(time) = time(&timeouts.backend_request) {
    all.insert("try_ms".to_owned(), json!(time));
  }
  (!all.is_empty()).then_some(Value::Object(all))
}

/// A route that lets a request take long must not fail because the answer is silent until then.
fn idle(timeouts: Option<&Timeouts>) -> Option<u32> {
  const USUAL: u32 = 60;
  const LONGEST: u32 = 24 * 60 * 60;
  let timeouts = timeouts?;
  let longest = [&timeouts.request, &timeouts.backend_request]
    .into_iter()
    .flatten()
    .filter_map(|time| duration::milliseconds(time))
    .map(|time| match time {
      0 => LONGEST,
      time => time.div_ceil(1000),
    })
    .max()?;
  (longest > USUAL).then_some(longest.min(LONGEST))
}

/// The new path as a text for the gateway, and the condition that finds what it needs.
fn new_path(change: &PathChange, path: &PathMatch) -> (String, Option<String>) {
  let slash = |path: &str| if path.is_empty() { "/" } else { path }.to_owned();
  if change.kind == "ReplaceFullPath" {
    let new = change.replace_full_path.as_deref().unwrap_or("/");
    return (slash(&plain(new)), None);
  }
  let new = change.replace_prefix_match.as_deref().unwrap_or("/");
  let new = plain(new.trim_end_matches('/'));
  let prefix = match path {
    PathMatch::Prefix(prefix) | PathMatch::Exact(prefix) => prefix.trim_end_matches('/'),
    PathMatch::Fits(_) => "",
  };
  let prefix = regex::escape(prefix);
  // `/old/a` with `/` instead of `/old` is `/a`, not `//a`.
  let (expression, new) = if new.is_empty() {
    (format!("^{prefix}/?(.*)$"), "/${1}".to_owned())
  } else {
    (format!("^{prefix}(/.*)?$"), format!("{new}${{1}}"))
  };
  let condition = format!("path ~ '{}'", expression.replace('\'', "\\'"));
  (new, Some(condition))
}

fn redirect_target(redirect: &Redirect, path: &PathMatch, door: Door) -> (String, Option<String>) {
  let host = redirect.hostname.as_deref().map(plain);
  let host = host.unwrap_or_else(|| "${host}".to_owned());
  let scheme = redirect.scheme.as_deref();
  // Without a port in the route, a new scheme brings its usual one.
  let port = match (redirect.port, scheme) {
    (Some(port), _) => Some(port),
    (None, Some(_)) => None,
    (None, None) => Some(door.port),
  };
  let is_https = scheme.map_or(door.https, |scheme| scheme == "https");
  let usual = if is_https { 443 } else { 80 };
  let port = port.filter(|port| *port != usual);
  let port = port.map_or_else(String::new, |port| format!(":{port}"));
  let (path, finds) = match &redirect.path {
    Some(change) => new_path(change, path),
    None => ("${path}".to_owned(), None),
  };
  let scheme = scheme.unwrap_or("${scheme}");
  (format!("{scheme}://{host}{port}{path}"), finds)
}

/// The condition that a page of this origin may read the answers.
fn origin_fits(cors: &Cors) -> String {
  let mut conditions = Vec::new();
  for origin in &cors.allow_origins {
    if origin == "*" {
      return "header.origin".to_owned();
    }
    let origin = origin.to_ascii_lowercase();
    if origin.contains('*') {
      let expression: Vec<String> = origin.split('*').map(regex::escape).collect();
      let expression = format!("^{}$", expression.join("[a-z0-9._-]+"));
      let expression = expression.replace('\'', "\\'");
      conditions.push(format!("header.origin ~ '{expression}'"));
    } else {
      conditions.push(equals("header.origin", &origin));
    }
  }
  if conditions.is_empty() {
    // Nothing is allowed.
    return "header.origin == ''".to_owned();
  }
  format!("({})", conditions.join(" || "))
}

/// The gateway answers the question of a browser whether it may send a request, and says about the
/// answer to a request who may read it.
fn cors_steps(cors: &Cors, steps: &mut Vec<Step>) {
  let credentials = cors.allow_credentials == Some(true);
  let allows_all = cors.allow_origins.iter().any(|origin| origin == "*");
  let origin = if allows_all && !credentials {
    "*"
  } else {
    "${header.origin}"
  };
  let list = |values: &[String], asked: &str| {
    let has_star = values.iter().any(|value| value == "*");
    match has_star {
      // With credentials, a browser takes `*` as a name like any other.
      true if credentials => format!("${{header.{asked}}}"),
      true => "*".to_owned(),
      false => plain(&values.join(", ")),
    }
  };
  let mut known = Map::new();
  let mut put = |name: &str, value: String| {
    if !value.is_empty() {
      known.insert(name.to_owned(), json!(value));
    }
  };
  put("access-control-allow-origin", origin.to_owned());
  if credentials {
    put("access-control-allow-credentials", "true".to_owned());
  }
  if origin != "*" {
    // Or a cache would give the answer for one origin to another one.
    put("vary", "Origin".to_owned());
  }
  // For an answer nobody can list what the browser would have liked to know.
  let has_star = cors.expose_headers.iter().any(|name| name == "*");
  let exposed = if has_star {
    "*".to_owned()
  } else {
    plain(&cors.expose_headers.join(", "))
  };
  put("access-control-expose-headers", exposed);
  let mut asked = known.clone();
  let mut put = |name: &str, value: String| {
    if !value.is_empty() {
      asked.insert(name.to_owned(), json!(value));
    }
  };
  let methods = list(&cors.allow_methods, "access-control-request-method");
  put("access-control-allow-methods", methods);
  let headers = list(&cors.allow_headers, "access-control-request-headers");
  put("access-control-allow-headers", headers);
  put(
    "access-control-max-age",
    cors.max_age.unwrap_or(5).to_string(),
  );
  let fits = origin_fits(cors);
  let question = "method == 'OPTIONS' && header.origin && header.access-control-request-method";
  let mut yes = Step::new([
    ("answer", json!({ "status": 204 })),
    ("answer_headers", json!({ "set": asked })),
  ]);
  yes.when.extend([question.to_owned(), fits.clone()]);
  let no = Step::new([("answer", json!({ "status": 204 }))]).when(question);
  steps.extend([yes, no]);
  let mut allowed = Step::new([("answer_headers", json!({ "set": known }))]);
  allowed.when.push(fits);
  steps.push(allowed);
}

/// The routes of the gateway for one host. `candidates` are all that are for this host, each with
/// the host that its route names.
pub(crate) fn routes<'a>(
  candidates: Vec<(Option<&str>, Candidate<'a>)>,
) -> Vec<(Value, Options<'a>)> {
  let mut candidates: Vec<Candidate<'_>> = candidates
    .into_iter()
    .map(|(host, mut candidate)| {
      candidate.order.0 = Reverse(precision(host));
      candidate
    })
    .collect();
  candidates.sort_by(|one, other| one.order.cmp(&other.order));
  let mut paths = vec![PathMatch::Prefix("/".to_owned())];
  for candidate in &candidates {
    let is_new = !paths.contains(&candidate.path);
    if is_new && !matches!(candidate.path, PathMatch::Fits(_)) {
      paths.push(candidate.path.clone());
    }
  }
  paths.iter().map(|path| route(path, &candidates)).collect()
}

/// The gateway chooses the route with the longest path. In it, the matches of all shorter paths
/// come again, because a longer one can still say no.
fn route<'a>(path: &PathMatch, candidates: &[Candidate<'a>]) -> (Value, Options<'a>) {
  let fits = |candidate: &&Candidate<'_>| match (&candidate.path, path) {
    (PathMatch::Fits(_), _) => true,
    (PathMatch::Exact(one), PathMatch::Exact(other)) => one == other,
    (PathMatch::Exact(_), _) | (_, PathMatch::Fits(_)) => false,
    (PathMatch::Prefix(one), PathMatch::Exact(other) | PathMatch::Prefix(other)) => {
      one == "/"
        || other
          .strip_prefix(one)
          .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    }
  };
  let mut rules = Vec::new();
  let mut options = None;
  let mut is_complete = false;
  for candidate in candidates.iter().filter(fits) {
    options.get_or_insert(candidate.options);
    for step in &candidate.steps {
      let mut rule = step.actions.clone();
      let all = candidate.conditions.iter().chain(&step.when);
      let all: Vec<&str> = all.chain(&step.finds).map(String::as_str).collect();
      if !all.is_empty() {
        rule.insert("when".to_owned(), json!(all.join(" && ")));
      }
      rules.push(Value::Object(rule));
    }
    if candidate.conditions.is_empty() {
      is_complete = true;
      break;
    }
  }
  if !is_complete {
    rules.push(json!({ "answer": nothing() }));
  } else if let Some(last) = rules.last_mut().and_then(Value::as_object_mut) {
    // The gateway wants to see that every request gets an answer.
    let is_sure = !last.contains_key("when");
    if !is_sure {
      rules.push(json!({ "answer": nothing() }));
    }
  }
  let (path, exact) = match path {
    PathMatch::Exact(path) => (path, true),
    PathMatch::Prefix(path) | PathMatch::Fits(path) => (path, false),
  };
  (
    json!({ "path": path, "exact": exact, "rules": rules }),
    options.unwrap_or_default(),
  )
}

pub(crate) fn nothing() -> Value {
  json!({ "status": 404, "text": "no route is for this request" })
}
