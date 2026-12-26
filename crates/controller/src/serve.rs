use std::collections::HashMap;
use std::convert::Infallible;
use std::io;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use http::{Method, Request, Response, StatusCode, header};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use k8s_openapi::api::authentication::v1::{TokenReview, TokenReviewSpec};
use kube::Client;
use kube::api::{Api, PostParams};
use limentin_kube_api::wire::{AUDIENCE, CONFIG_PATH, REPORT_PATH, Report};
use limentin_kube_translate::Key;
use rustls::ServerConfig;
use sha2::{Digest, Sha256};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tokio::time::{Instant, sleep, timeout};
use tokio_rustls::TlsAcceptor;

use crate::agents::Agents;
use crate::log::log;

/// How long a question stays open when there is nothing new.
const WAIT: Duration = Duration::from_secs(45);
const HANDSHAKE: Duration = Duration::from_secs(10);
/// Anybody in the cluster can connect.
const CONNECTIONS: usize = 10_000;
const LARGEST_REPORT: usize = 64 * 1024;
/// The cluster is asked about a token only now and then.
const BELIEVED: Duration = Duration::from_secs(120);
const TOKENS: usize = 10_000;

/// The service account and the pod behind a token.
#[derive(Clone, Debug)]
struct Asker {
  account: Key,
  pod: String,
}

pub(crate) struct Server {
  agents: Arc<Agents>,
  client: Client,
  /// By the hash of the token.
  known: Mutex<HashMap<[u8; 32], (Instant, Asker)>>,
}

impl Server {
  pub fn new(agents: Arc<Agents>, client: Client) -> Self {
    Self {
      agents,
      client,
      known: Mutex::default(),
    }
  }

  /// Answers agents until the program ends.
  pub async fn run(self, address: SocketAddr, tls: Arc<ServerConfig>) -> io::Result<()> {
    let listener = TcpListener::bind(address).await?;
    let acceptor = TlsAcceptor::from(tls);
    let places = Arc::new(Semaphore::new(CONNECTIONS));
    let server = Arc::new(self);
    tokio::spawn(async move {
      loop {
        let Ok(place) = Arc::clone(&places).acquire_owned().await else {
          return;
        };
        match listener.accept().await {
          Ok((stream, _)) => {
            let (server, acceptor) = (Arc::clone(&server), acceptor.clone());
            tokio::spawn(async move {
              server.connection(&acceptor, stream).await;
              drop(place);
            });
          }
          Err(error) => {
            log(&format!("agents: {error}"));
            sleep(Duration::from_millis(100)).await;
          }
        }
      }
    });
    Ok(())
  }

  async fn connection(&self, acceptor: &TlsAcceptor, stream: TcpStream) {
    let Ok(Ok(stream)) = timeout(HANDSHAKE, acceptor.accept(stream)).await else {
      return;
    };
    let answer = |request| async move { Ok::<_, Infallible>(self.answer(request).await) };
    let _ = http1::Builder::new()
      .timer(TokioTimer::new())
      .header_read_timeout(HANDSHAKE)
      .serve_connection(TokioIo::new(stream), service_fn(answer))
      .await;
  }

  async fn answer(&self, request: Request<Incoming>) -> Response<Full<Bytes>> {
    let asker = match self.asker(&request).await {
      Ok(Some(asker)) => asker,
      Ok(None) => return empty(StatusCode::UNAUTHORIZED),
      Err(error) => {
        log(&format!("who an agent is: {error}"));
        return empty(StatusCode::SERVICE_UNAVAILABLE);
      }
    };
    match (request.method(), request.uri().path()) {
      (&Method::GET, CONFIG_PATH) => {
        let query = request.uri().query().unwrap_or("");
        let value = |name: &str| {
          let mut values = query.split('&').filter_map(|part| part.split_once('='));
          let value = values.find(|(key, _)| *key == name);
          value.map_or("", |(_, value)| value).to_owned()
        };
        self.config(&asker, &value("seen"), &value("used")).await
      }
      (&Method::POST, REPORT_PATH) => self.report(&asker, request.into_body()).await,
      _ => empty(StatusCode::NOT_FOUND),
    }
  }

  async fn config(&self, asker: &Asker, seen: &str, used: &str) -> Response<Full<Bytes>> {
    let mut offers = self.agents.offers.subscribe();
    let end = Instant::now() + WAIT;
    let mut has_said = false;
    loop {
      let offer = offers.borrow_and_update().get(&asker.account).cloned();
      if let Some(offer) = offer {
        if !has_said {
          self.agents.uses(&offer.key, &asker.pod, used);
          has_said = true;
        }
        if offer.config.version != seen {
          return match serde_json::to_vec(&offer.config) {
            Ok(body) => Response::new(Full::from(body)),
            Err(_) => empty(StatusCode::INTERNAL_SERVER_ERROR),
          };
        }
      }
      match tokio::time::timeout_at(end, offers.changed()).await {
        Ok(Ok(())) => {}
        _ => return empty(StatusCode::NO_CONTENT),
      }
    }
  }

  async fn report(&self, asker: &Asker, body: Incoming) -> Response<Full<Bytes>> {
    let body = Limited::new(body, LARGEST_REPORT).collect();
    let Ok(Ok(body)) = timeout(HANDSHAKE, body).await else {
      return empty(StatusCode::BAD_REQUEST);
    };
    let Ok(report) = serde_json::from_slice::<Report>(&body.to_bytes()) else {
      return empty(StatusCode::BAD_REQUEST);
    };
    let offer = self.agents.offers.borrow().get(&asker.account).cloned();
    let Some(offer) = offer else {
      return empty(StatusCode::NOT_FOUND);
    };
    let (namespace, name) = &offer.key;
    log(&format!(
      "gateway {namespace}/{name}: {} refuses its config: {}",
      asker.pod, report.error
    ));
    self.agents.refuses(&offer.key, &asker.pod, report);
    empty(StatusCode::NO_CONTENT)
  }

  /// Who asks, as the cluster says.
  async fn asker(&self, request: &Request<Incoming>) -> Result<Option<Asker>, kube::Error> {
    let token = request.headers().get(header::AUTHORIZATION);
    let token = token.and_then(|value| value.to_str().ok()?.strip_prefix("Bearer "));
    let Some(token) = token else {
      return Ok(None);
    };
    let hash: [u8; 32] = Sha256::digest(token.as_bytes()).into();
    let now = Instant::now();
    if let Some((until, asker)) = self.lock().get(&hash)
      && *until > now
    {
      return Ok(Some(asker.clone()));
    }
    let review = TokenReview {
      spec: TokenReviewSpec {
        audiences: Some(vec![AUDIENCE.to_owned()]),
        token: Some(token.to_owned()),
      },
      ..TokenReview::default()
    };
    let reviews: Api<TokenReview> = Api::all(self.client.clone());
    let review = reviews.create(&PostParams::default(), &review).await?;
    let Some(asker) = read(&review) else {
      return Ok(None);
    };
    let mut known = self.lock();
    if known.len() >= TOKENS {
      known.retain(|_, (until, _)| *until > now);
    }
    if known.len() < TOKENS {
      known.insert(hash, (now + BELIEVED, asker.clone()));
    }
    Ok(Some(asker))
  }

  fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<[u8; 32], (Instant, Asker)>> {
    self.known.lock().unwrap_or_else(PoisonError::into_inner)
  }
}

fn read(review: &TokenReview) -> Option<Asker> {
  let status = review.status.as_ref()?;
  // A cluster that doesn't know audiences would leave them out.
  let is_for_us = status.audiences.iter().flatten().any(|one| one == AUDIENCE);
  if status.authenticated != Some(true) || !is_for_us {
    return None;
  }
  let user = status.user.as_ref()?;
  let account = user
    .username
    .as_ref()?
    .strip_prefix("system:serviceaccount:")?;
  let (namespace, name) = account.split_once(':')?;
  let pod = user.extra.as_ref()?;
  let pod = pod.get("authentication.kubernetes.io/pod-name")?.first()?;
  Some(Asker {
    account: (namespace.to_owned(), name.to_owned()),
    pod: pod.clone(),
  })
}

fn empty(status: StatusCode) -> Response<Full<Bytes>> {
  let mut response = Response::new(Full::default());
  *response.status_mut() = status;
  response
}

#[cfg(test)]
mod tests {
  use serde_json::json;

  use super::*;

  #[test]
  fn believes_only_tokens_that_are_for_the_controller() {
    let review = |authenticated: bool, audience: &str, user: &str| {
      let review = json!({
        "metadata": {},
        "spec": {},
        "status": {
          "authenticated": authenticated,
          "audiences": [audience],
          "user": {
            "username": user,
            "extra": { "authentication.kubernetes.io/pod-name": ["pod"] },
          },
        },
      });
      read(&serde_json::from_value(review).expect("a review")).map(|asker| asker.account)
    };
    let account = "system:serviceaccount:shop:web";
    let expected = ("shop".to_owned(), "web".to_owned());
    assert_eq!(review(true, AUDIENCE, account), Some(expected));
    assert_eq!(review(false, AUDIENCE, account), None);
    assert_eq!(
      review(true, "https://kubernetes.default.svc", account),
      None
    );
    assert_eq!(review(true, AUDIENCE, "admin"), None);
  }
}
