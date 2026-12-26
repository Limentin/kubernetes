//! The connection between the agents and the controller has a certificate, because keys go through
//! it. A small authority signs it. It is made once, kept in a secret, and the agents get its public
//! part from their deployment.

use std::sync::Arc;

use k8s_openapi::ByteString;
use k8s_openapi::api::core::v1::Secret;
use kube::api::{Api, ObjectMeta, PostParams};
use kube::{Client, Error};
use rcgen::{
  BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair, KeyUsagePurpose,
  date_time_ymd,
};
use rustls::ServerConfig;
use rustls::crypto::aws_lc_rs;
use rustls::pki_types::PrivateKeyDer;
use sha2::{Digest, Sha256};

const CERTIFICATE: &str = "authority.crt";
const KEY: &str = "authority.key";

pub(crate) struct Authority {
  /// In PEM.
  pub certificate: String,
  key: String,
}

impl Authority {
  /// The one of the secret. Without one, it is made now.
  pub async fn load(client: &Client, namespace: &str, name: &str) -> Result<Self, String> {
    let secrets: Api<Secret> = Api::namespaced(client.clone(), namespace);
    let wrong = |error: Error| format!("secret {namespace}/{name}: {error}");
    for _ in 0..3 {
      if let Some(secret) = secrets.get_opt(name).await.map_err(wrong)? {
        return Self::read(&secret).ok_or_else(|| {
          format!(
            "secret {namespace}/{name}: it needs {CERTIFICATE} and {KEY}, delete it for a new one"
          )
        });
      }
      let new = Self::new().map_err(|error| format!("a new authority: {error}"))?;
      let secret = Secret {
        metadata: ObjectMeta {
          name: Some(name.to_owned()),
          ..ObjectMeta::default()
        },
        type_: Some("limentin.io/authority".to_owned()),
        data: Some(
          [
            (
              CERTIFICATE.to_owned(),
              ByteString(new.certificate.clone().into()),
            ),
            (KEY.to_owned(), ByteString(new.key.clone().into())),
          ]
          .into(),
        ),
        ..Secret::default()
      };
      match secrets.create(&PostParams::default(), &secret).await {
        Ok(_) => return Ok(new),
        // Another copy was faster, so take that one.
        Err(Error::Api(error)) if error.code == 409 => {}
        Err(error) => return Err(wrong(error)),
      }
    }
    Err(format!("secret {namespace}/{name} comes and goes"))
  }

  fn read(secret: &Secret) -> Option<Self> {
    let data = secret.data.as_ref()?;
    let text = |name: &str| String::from_utf8(data.get(name)?.0.clone()).ok();
    Some(Self {
      certificate: text(CERTIFICATE)?,
      key: text(KEY)?,
    })
  }

  fn new() -> Result<Self, rcgen::Error> {
    let key = KeyPair::generate()?;
    let mut parameters = CertificateParams::default();
    let name = &mut parameters.distinguished_name;
    name.push(DnType::CommonName, "Limentin controller");
    parameters.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    parameters.key_usages = vec![KeyUsagePurpose::KeyCertSign];
    // Changing it would restart every gateway, so it lasts.
    parameters.not_after = date_time_ymd(2090, 1, 1);
    let certificate = parameters.self_signed(&key)?;
    Ok(Self {
      certificate: certificate.pem(),
      key: key.serialize_pem(),
    })
  }

  /// For everything else that has to stay the same in all copies and after every start.
  pub fn secret(&self) -> String {
    let digest = Sha256::new()
      .chain_update("limentin secret\n")
      .chain_update(&self.key)
      .finalize();
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
  }

  /// A certificate for one host, with a key that only this program has.
  pub fn serve(&self, host: &str) -> Result<Arc<ServerConfig>, String> {
    let wrong = |error: rcgen::Error| error.to_string();
    let authority = KeyPair::from_pem(&self.key).map_err(wrong)?;
    let issuer = Issuer::from_ca_cert_pem(&self.certificate, authority).map_err(wrong)?;
    let key = KeyPair::generate().map_err(wrong)?;
    let mut parameters = CertificateParams::new([host.to_owned()]).map_err(wrong)?;
    parameters.not_after = date_time_ymd(2090, 1, 1);
    let certificate = parameters.signed_by(&key, &issuer).map_err(wrong)?;
    let key = PrivateKeyDer::try_from(key.serialize_der()).map_err(str::to_owned)?;
    let mut config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
      .with_safe_default_protocol_versions()
      .map_err(|error| error.to_string())?
      .with_no_client_auth()
      .with_single_cert(vec![certificate.der().clone()], key)
      .map_err(|error| error.to_string())?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(config))
  }
}
