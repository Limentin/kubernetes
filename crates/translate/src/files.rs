use std::collections::BTreeMap;
use std::fmt::Write as _;

use k8s_openapi::api::core::v1::{ConfigMap, Secret};
use rustls::RootCertStore;
use rustls::crypto::aws_lc_rs::sign::any_supported_type;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::sign::CertifiedKey;
use sha2::{Digest, Sha256};
use x509_parser::extensions::GeneralName;
use x509_parser::prelude::{FromDer, X509Certificate};

/// Where the agent puts the files that a config names.
pub const FOLDER: &str = "/run/limentin/files";

/// The files that belong to a config. A name says what is in it, so a file never changes, and an
/// old config keeps working while the new one arrives.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Files(pub BTreeMap<String, Vec<u8>>);

impl Files {
  /// Returns the path of the file.
  pub(crate) fn add(&mut self, content: &[u8], end: &str) -> String {
    let name = format!("{}.{end}", short_hash(content));
    let path = format!("{FOLDER}/{name}");
    self.0.entry(name).or_insert_with(|| content.to_owned());
    path
  }
}

/// Enough of a hash that no two things of one gateway share it.
pub(crate) fn short_hash(content: &[u8]) -> String {
  hash(content).chars().take(20).collect()
}

/// In hexadecimal.
pub(crate) fn hash(content: &[u8]) -> String {
  let mut text = String::with_capacity(64);
  for byte in Sha256::digest(content) {
    // Writing to a text can't fail.
    let _ = write!(text, "{byte:02x}");
  }
  text
}

/// A certificate with its key, in PEM.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Pair {
  pub chain: Vec<u8>,
  pub key: Vec<u8>,
  /// Lowercase.
  pub hosts: Vec<String>,
}

impl Pair {
  /// Checked as the gateway will check it, because there one bad pair would refuse a whole config.
  pub fn of(secret: &Secret) -> Result<Self, String> {
    let part = |name: &str| {
      let data = secret.data.as_ref().and_then(|data| data.get(name));
      data.ok_or_else(|| format!("it has no {name}"))
    };
    let (chain, key) = (&part("tls.crt")?.0, &part("tls.key")?.0);
    let certificates = certificates(chain)?;
    let first = certificates.first().ok_or("tls.crt has no certificate")?;
    let (_, parsed) = X509Certificate::from_der(first)
      .map_err(|error| format!("tls.crt is not a certificate: {error}"))?;
    let hosts = hosts(&parsed);
    let parsed_key =
      PrivateKeyDer::from_pem_slice(key).map_err(|error| format!("tls.key is no key: {error}"))?;
    let parsed_key =
      any_supported_type(&parsed_key).map_err(|error| format!("tls.key is no key: {error}"))?;
    CertifiedKey::new(certificates.clone(), parsed_key)
      .keys_match()
      .map_err(|_| "tls.key belongs to another certificate")?;
    Ok(Self {
      chain: chain.clone(),
      key: key.clone(),
      hosts,
    })
  }
}

fn certificates(pem: &[u8]) -> Result<Vec<CertificateDer<'static>>, String> {
  CertificateDer::pem_slice_iter(pem)
    .collect::<Result<_, _>>()
    .map_err(|error| format!("it is not PEM: {error}"))
}

fn hosts(certificate: &X509Certificate<'_>) -> Vec<String> {
  let names = certificate.subject_alternative_name().ok().flatten();
  let names = names.map(|names| names.value.general_names.as_slice());
  let is_host = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '*');
  names
    .unwrap_or_default()
    .iter()
    .filter_map(|name| match name {
      GeneralName::DNSName(name) if name.chars().all(is_host) => Some(name.to_ascii_lowercase()),
      _ => None,
    })
    .collect()
}

/// The authorities in `ca.crt`.
pub(crate) fn authorities(map: &ConfigMap) -> Result<Vec<u8>, String> {
  let pem = map.data.as_ref().and_then(|data| data.get("ca.crt"));
  let pem = pem.ok_or("it has no ca.crt")?.as_bytes();
  let all = certificates(pem)?;
  if all.is_empty() {
    return Err("ca.crt has no certificate".to_owned());
  }
  let mut store = RootCertStore::empty();
  for one in all {
    store
      .add(one)
      .map_err(|error| format!("ca.crt has something that is no authority: {error}"))?;
  }
  let mut pem = pem.to_owned();
  // Several of them end up in one file.
  if !pem.ends_with(b"\n") {
    pem.push(b'\n');
  }
  Ok(pem)
}
