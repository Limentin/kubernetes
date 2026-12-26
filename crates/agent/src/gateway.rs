use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use http::Request;
use http_body_util::{BodyExt, Empty, Limited};
use hyper::body::Bytes;
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use limentin_kube_api::wire::Config;
use tokio::fs;
use tokio::io::AsyncWriteExt;
use tokio::net::UnixStream;
use tokio::process::Command;
use tokio::time::{sleep, timeout};

use crate::Settings;

const PATIENCE: Duration = Duration::from_secs(20);
const LARGEST_ANSWER: usize = 1024 * 1024;
/// What a gateway runs with when not even its first config is good, so that it can be told a
/// better one.
const NOTHING: &str = r#"
[admin]
socket = "/run/limentin/admin.sock"
[[virtual_servers]]
name = "nobody"
listen = "127.0.0.1:19144"
routes = [{ path = "/", rules = [{ answer = { status = 404 } }] }]
"#;

/// Why a gateway doesn't use a config.
pub enum Failure {
  /// The config is wrong for it, and stays so.
  Refused(String),
  /// It doesn't run, or something else went wrong that may pass.
  Silent(String),
}

/// The gateway in the same pod.
pub struct Gateway {
  folder: PathBuf,
  program: PathBuf,
}

impl Gateway {
  pub fn new(settings: &Settings) -> Self {
    Self {
      folder: settings.folder.clone(),
      program: settings.program.clone(),
    }
  }

  fn config_file(&self) -> PathBuf {
    self.folder.join("config.toml")
  }

  pub fn has_config(&self) -> bool {
    self.config_file().exists()
  }

  /// Makes the gateway use a config. If it refuses that, it keeps the one that it has.
  pub async fn bring(&self, config: &Config) -> Result<(), Failure> {
    let broken = |error: io::Error| Failure::Silent(format!("its files: {error}"));
    let names = self.write_files(&config.files).await.map_err(broken)?;
    let new = self.folder.join("new.toml");
    write(&new, config.config.as_bytes())
      .await
      .map_err(broken)?;
    if let Err(error) = self.check(&new).await {
      if !self.has_config() {
        write(&self.config_file(), NOTHING.as_bytes())
          .await
          .map_err(broken)?;
      }
      return Err(error);
    }
    let old = fs::read(self.config_file()).await.ok();
    // The first config lets the gateway start, so this comes before asking it.
    fs::rename(&new, self.config_file()).await.map_err(broken)?;
    let result = self.reload().await;
    if let (Err(Failure::Refused(_)), Some(old)) = (&result, old) {
      // Such as a port that somebody else has. After a new start, the old one has to be there.
      write(&self.config_file(), &old).await.map_err(broken)?;
      return result;
    }
    result?;
    self.forget_files(&names).await;
    Ok(())
  }

  /// The names of the files say what is in them, so those that are there are right.
  async fn write_files(&self, files: &BTreeMap<String, String>) -> io::Result<Vec<String>> {
    let folder = self.folder.join("files");
    fs::create_dir_all(&folder).await?;
    let mut names = Vec::new();
    for (name, content) in files {
      if name.contains('/') || name.starts_with('.') {
        return Err(io::Error::other(format!("{name:?} is no name for a file")));
      }
      let path = folder.join(name);
      if !fs::try_exists(&path).await? {
        let content = STANDARD.decode(content).map_err(io::Error::other)?;
        write(&path, &content).await?;
      }
      names.push(name.clone());
    }
    Ok(names)
  }

  async fn forget_files(&self, names: &[String]) {
    let Ok(mut there) = fs::read_dir(self.folder.join("files")).await else {
      return;
    };
    while let Ok(Some(file)) = there.next_entry().await {
      let is_used = file
        .file_name()
        .to_str()
        .is_some_and(|name| names.iter().any(|one| one == name));
      if !is_used {
        let _ = fs::remove_file(file.path()).await;
      }
    }
  }

  async fn check(&self, file: &Path) -> Result<(), Failure> {
    let output = Command::new(&self.program)
      .arg("check")
      .arg(file)
      .stdin(Stdio::null())
      .kill_on_drop(true)
      .output();
    let output = timeout(PATIENCE, output)
      .await
      .map_err(|_| Failure::Silent("its check takes too long".to_owned()))?
      .map_err(|error| Failure::Silent(format!("{}: {error}", self.program.display())))?;
    if output.status.success() {
      return Ok(());
    }
    let text = String::from_utf8_lossy(&output.stderr);
    let text = text.trim().chars().take(2000).collect();
    Err(Failure::Refused(text))
  }

  /// Waits for the gateway, which may only just have started.
  async fn reload(&self) -> Result<(), Failure> {
    let until = tokio::time::Instant::now() + PATIENCE;
    loop {
      match self.ask("POST", "/config/reload").await {
        Ok((true, _)) => return Ok(()),
        Ok((false, text)) => {
          let error = serde_json::from_str::<serde_json::Value>(&text).ok();
          let error = error.and_then(|all| all.get("error")?.as_str().map(str::to_owned));
          return Err(Failure::Refused(error.unwrap_or(text)));
        }
        Err(error) if tokio::time::Instant::now() > until => {
          let text = format!("the gateway doesn't answer: {error}");
          return Err(Failure::Silent(text));
        }
        Err(_) => sleep(Duration::from_millis(20)).await,
      }
    }
  }

  pub async fn answers(&self) -> bool {
    matches!(self.ask("GET", "/history").await, Ok((true, _)))
  }

  /// One request to the config API of the gateway.
  async fn ask(&self, method: &str, path: &str) -> io::Result<(bool, String)> {
    let ask = async {
      let stream = UnixStream::connect(self.folder.join("admin.sock")).await?;
      let (mut sender, connection) = http1::handshake(TokioIo::new(stream))
        .await
        .map_err(io::Error::other)?;
      let connection = tokio::spawn(connection);
      let request = Request::builder()
        .method(method)
        .uri(path)
        .header("host", "limentin")
        .body(Empty::<Bytes>::new())
        .map_err(io::Error::other)?;
      let response = sender
        .send_request(request)
        .await
        .map_err(io::Error::other)?;
      let is_good = response.status().is_success();
      let body = Limited::new(response.into_body(), LARGEST_ANSWER)
        .collect()
        .await;
      connection.abort();
      let body = body.map_err(io::Error::other)?.to_bytes();
      Ok((is_good, String::from_utf8_lossy(&body).into_owned()))
    };
    timeout(PATIENCE, ask).await?
  }
}

/// Only for this user, and there as a whole or not at all.
async fn write(path: &Path, content: &[u8]) -> io::Result<()> {
  let new = path.with_extension("part");
  let _ = fs::remove_file(&new).await;
  let mut file = fs::OpenOptions::new()
    .write(true)
    .create_new(true)
    .mode(0o600)
    .open(&new)
    .await?;
  file.write_all(content).await?;
  file.flush().await?;
  drop(file);
  fs::rename(&new, path).await
}
