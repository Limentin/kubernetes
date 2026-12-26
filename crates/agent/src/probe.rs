use std::convert::Infallible;
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use http::{Request, Response, StatusCode};
use http_body_util::Empty;
use hyper::body::{Bytes, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use limentin_kube_api::wire::AGENT_PORT;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio::time::sleep;

use crate::State;

/// Only the cluster asks, but everybody could.
const CONNECTIONS: usize = 64;

/// Answers the probes of the cluster.
pub async fn listen(state: Arc<State>) -> io::Result<()> {
  let listener = match TcpListener::bind((Ipv6Addr::UNSPECIFIED, AGENT_PORT)).await {
    Ok(listener) => listener,
    // Some clusters have no IPv6 at all.
    Err(_) => TcpListener::bind((Ipv4Addr::UNSPECIFIED, AGENT_PORT)).await?,
  };
  let places = Arc::new(Semaphore::new(CONNECTIONS));
  tokio::spawn(async move {
    loop {
      let Ok(place) = Arc::clone(&places).acquire_owned().await else {
        return;
      };
      let Ok((stream, _)) = listener.accept().await else {
        sleep(Duration::from_millis(100)).await;
        continue;
      };
      let state = Arc::clone(&state);
      tokio::spawn(async move {
        let answer = |request: Request<Incoming>| {
          let status = answer(&state, request.uri().path());
          let mut response = Response::new(Empty::<Bytes>::new());
          *response.status_mut() = status;
          async move { Ok::<_, Infallible>(response) }
        };
        let _ = http1::Builder::new()
          .timer(TokioTimer::new())
          .header_read_timeout(Duration::from_secs(5))
          .keep_alive(false)
          .serve_connection(TokioIo::new(stream), service_fn(answer))
          .await;
        drop(place);
      });
    }
  });
  Ok(())
}

fn answer(state: &State, path: &str) -> StatusCode {
  let is_so = match path {
    // The gateway can start as soon as there is a config for it.
    "/started" => state.config.exists(),
    "/ready" => state.is_ready.load(Ordering::Relaxed),
    _ => return StatusCode::NOT_FOUND,
  };
  if is_so {
    StatusCode::OK
  } else {
    StatusCode::SERVICE_UNAVAILABLE
  }
}
