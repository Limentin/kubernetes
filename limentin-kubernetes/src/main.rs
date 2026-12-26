//! The command line. Wiring only: behaviour belongs to the crates.

use std::io::{self, Write};
use std::process::ExitCode;

use kube::CustomResourceExt;
use limentin_kube_api::{BackendPolicy, GatewayParameters, RoutePolicy};
use limentin_kube_controller::Settings;
use serde_json::Value;
use tokio::signal::unix::{SignalKind, signal};

const USAGE: &str = "\
usage: limentin-kubernetes controller   watches the cluster, runs in it
       limentin-kubernetes agent        brings configs to the gateway in the same pod
       limentin-kubernetes crds         prints the definitions of our own objects
       limentin-kubernetes --version";

fn main() -> ExitCode {
  let arguments: Vec<String> = std::env::args().skip(1).collect();
  let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
  let done = match arguments.as_slice() {
    ["--version"] => say(&format!(
      "limentin-kubernetes {}",
      env!("CARGO_PKG_VERSION")
    )),
    ["crds"] => crds().and_then(|text| say(&text)),
    ["controller"] => controller(),
    ["agent"] => agent(),
    _ => Err(USAGE.to_owned()),
  };
  match done {
    Ok(()) => ExitCode::SUCCESS,
    Err(error) => {
      let _ = writeln!(io::stderr(), "{error}");
      ExitCode::FAILURE
    }
  }
}

fn say(text: &str) -> Result<(), String> {
  writeln!(io::stdout(), "{text}").map_err(|error| error.to_string())
}

fn crds() -> Result<String, String> {
  let mut all = [
    GatewayParameters::crd(),
    BackendPolicy::crd(),
    RoutePolicy::crd(),
  ];
  for one in &mut all {
    // Without its definition, the cluster deletes every object of a kind.
    let keep = ("helm.sh/resource-policy".to_owned(), "keep".to_owned());
    one.metadata.annotations = Some([keep].into());
  }
  let texts = all.iter().map(|one| {
    let mut one = serde_json::to_value(one).map_err(|error| error.to_string())?;
    simplify(&mut one);
    serde_yaml_ng::to_string(&one).map_err(|error| error.to_string())
  });
  let texts: Vec<String> = texts.collect::<Result<_, _>>()?;
  Ok(texts.join("---\n").trim_end().to_owned())
}

/// Takes out what the cluster would only warn about: formats that it doesn't know.
fn simplify(value: &mut Value) {
  match value {
    Value::Object(all) => {
      if all.get("format").is_some_and(Value::is_string) {
        all.remove("format");
      }
      all.values_mut().for_each(simplify);
    }
    Value::Array(all) => all.iter_mut().for_each(simplify),
    _ => {}
  }
}

fn variable(name: &str) -> Result<String, String> {
  std::env::var(name).map_err(|_| format!("the variable {name} is missing"))
}

fn controller() -> Result<(), String> {
  let secrets = std::env::var("LIMENTIN_PULL_SECRETS").unwrap_or_default();
  let settings = Settings {
    image: variable("LIMENTIN_IMAGE")?,
    pull_policy: std::env::var("LIMENTIN_PULL_POLICY").unwrap_or("IfNotPresent".to_owned()),
    pull_secrets: secrets
      .split(',')
      .filter(|name| !name.is_empty())
      .map(str::to_owned)
      .collect(),
    namespace: variable("POD_NAMESPACE")?,
    pod: variable("POD_NAME")?,
    name: variable("LIMENTIN_NAME")?,
  };
  run(limentin_kube_controller::run(settings))
}

fn agent() -> Result<(), String> {
  let settings = limentin_kube_agent::Settings {
    controller: variable("LIMENTIN_CONTROLLER")?,
    authority: variable("LIMENTIN_AUTHORITY")?,
    token: "/run/limentin-token/token".into(),
    folder: "/run/limentin".into(),
    program: "/limentin".into(),
  };
  run(limentin_kube_agent::run(settings))
}

/// Until it fails, or the program is asked to stop.
fn run(work: impl Future<Output = Result<(), String>>) -> Result<(), String> {
  rustls::crypto::aws_lc_rs::default_provider()
    .install_default()
    .map_err(|_| "there is another library for cryptography".to_owned())?;
  let runtime = tokio::runtime::Runtime::new().map_err(|error| error.to_string())?;
  runtime.block_on(async {
    let mut stop = signal(SignalKind::terminate()).map_err(|error| error.to_string())?;
    tokio::select! {
      result = work => result,
      _ = stop.recv() => Ok(()),
      _ = tokio::signal::ctrl_c() => Ok(()),
    }
  })
}
