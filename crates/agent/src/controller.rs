use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use http::{Request, StatusCode, header};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Bytes;
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use limentin_kube_api::wire::{CONFIG_PATH, Config, REPORT_PATH, Report};
use rustls::crypto::aws_lc_rs;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, RootCertStore};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::TlsConnector;

use crate::Settings;

const CONNECT: Duration = Duration::from_secs(5);
/// Longer than the controller keeps a question open.
const ANSWER: Duration = Duration::from_secs(60);
const LARGEST: usize = 256 * 1024 * 1024;

/// The way to the controller.
pub struct Controller {
  address: String,
  name: ServerName<'static>,
  tls: TlsConnector,
  token: PathBuf,
}

impl Controller {
  pub fn new(settings: &Settings) -> Result<Self, String> {
    let host = settings.controller.rsplit_once(':');
    let host = host.map_or(settings.controller.as_str(), |(host, _)| host);
    let mut authorities = RootCertStore::empty();
    for one in CertificateDer::pem_slice_iter(settings.authority.as_bytes()) {
      let one = one.map_err(|error| format!("the authority of the controller: {error}"))?;
      authorities
        .add(one)
        .map_err(|error| format!("the authority of the controller: {error}"))?;
    }
    let mut tls = ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
      .with_safe_default_protocol_versions()
      .map_err(|error| error.to_string())?
      .with_root_certificates(authorities)
      .with_no_client_auth();
    tls.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Self {
      name: ServerName::try_from(host.to_owned())
        .map_err(|_| format!("{host:?} is no host for the controller"))?,
      address: settings.controller.clone(),
      tls: TlsConnector::from(Arc::new(tls)),
      token: settings.token.clone(),
    })
  }

  /// Waits for another config than the one that was seen last. `None` if there is none for now.
  pub async fn config(&self, seen: &str, used: &str) -> io::Result<Option<Config>> {
    let path = format!("{CONFIG_PATH}?seen={seen}&used={used}");
    let (status, body) = self.ask(Request::get(path), Bytes::new()).await?;
    match status {
      StatusCode::NO_CONTENT => Ok(None),
      StatusCode::OK => serde_json::from_slice(&body)
        .map(Some)
        .map_err(io::Error::other),
      status => Err(io::Error::other(format!("status {status}"))),
    }
  }

  pub async fn report(&self, report: &Report) -> io::Result<()> {
    let body = serde_json::to_vec(report).map_err(io::Error::other)?;
    let (status, _) = self.ask(Request::post(REPORT_PATH), body.into()).await?;
    if status == StatusCode::NO_CONTENT {
      return Ok(());
    }
    Err(io::Error::other(format!("status {status}")))
  }

  async fn ask(
    &self,
    request: http::request::Builder,
    body: Bytes,
  ) -> io::Result<(StatusCode, Bytes)> {
    let token = tokio::fs::read_to_string(&self.token).await?;
    let request = request
      .header(header::HOST, self.address.as_str())
      .header(header::AUTHORIZATION, format!("Bearer {}", token.trim()))
      .body(Full::<Bytes>::new(body))
      .map_err(io::Error::other)?;
    let connect = async {
      let stream = TcpStream::connect(&self.address).await?;
      stream.set_nodelay(true)?;
      self.tls.connect(self.name.clone(), stream).await
    };
    let stream = timeout(CONNECT, connect).await??;
    let (mut sender, connection) = http1::handshake(TokioIo::new(stream))
      .await
      .map_err(io::Error::other)?;
    let connection = tokio::spawn(connection);
    let answer = async {
      let response = sender
        .send_request(request)
        .await
        .map_err(io::Error::other)?;
      let status = response.status();
      let body = Limited::new(response.into_body(), LARGEST).collect().await;
      Ok((status, body.map_err(io::Error::other)?.to_bytes()))
    };
    let answer = timeout(ANSWER, answer).await;
    connection.abort();
    answer?
  }
}
