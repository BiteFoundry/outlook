//! Shared HTTP client setup backed by [`bitefoundry_runtime::tls`]: trusts bundled Mozilla
//! roots, the OS trust store, and extra PEM CAs configured via `OUTLOOK_EXTRA_CA_PEM` (file path
//! or inline `-----BEGIN CERTIFICATE-----` PEM), `SSL_CERT_FILE`, and `NODE_EXTRA_CA_CERTS`.

use anyhow::Result;
use bitefoundry_runtime::tls::{self, CaReport, ExtraCaConfig};

pub(crate) const EXTRA_CA_ENV: &str = "OUTLOOK_EXTRA_CA_PEM";
pub(crate) const USER_AGENT: &str = concat!("outlook-cli/", env!("CARGO_PKG_VERSION"));

pub(crate) fn extra_ca_config() -> ExtraCaConfig {
    ExtraCaConfig::new(EXTRA_CA_ENV).with_user_agent(USER_AGENT)
}

/// `reqwest::Client::builder()` trusting the bundled Mozilla roots, the OS store, and the extra
/// CAs from the environment.
pub(crate) fn client_builder() -> Result<reqwest::ClientBuilder> {
    tls::client_builder(&extra_ca_config())
}

/// Inspects configured extra CA sources in precedence order (for `outlook doctor`).
pub(crate) fn inspect_ca_sources() -> std::result::Result<Vec<CaReport>, String> {
    tls::inspect_extra_cas(&extra_ca_config()).map_err(|err| format!("{err:#}"))
}

/// Adds an actionable TLS trust recovery hint as outer context when `err` failed due to an
/// untrusted server certificate issuer.
pub(crate) fn with_tls_hint(err: anyhow::Error) -> anyhow::Error {
    tls::annotate_tls_error(err, EXTRA_CA_ENV)
}

/// `.tls_hint()` on a result: [`with_tls_hint`] on its error.
pub(crate) trait TlsHintExt<T> {
    fn tls_hint(self) -> anyhow::Result<T>;
}

impl<T> TlsHintExt<T> for anyhow::Result<T> {
    fn tls_hint(self) -> anyhow::Result<T> {
        self.map_err(with_tls_hint)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        collections::HashMap,
        fs,
        io::{Read, Write},
        net::TcpListener,
        path::PathBuf,
        sync::Arc,
    };

    struct TestPki {
        ca_pem: String,
        server_config: Arc<rustls::ServerConfig>,
    }

    /// A root CA and a `localhost` server certificate it signed.
    fn test_pki() -> TestPki {
        use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, KeyPair, KeyUsagePurpose};

        let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        ca_params
            .distinguished_name
            .push(DnType::CommonName, "outlook-cli test root");
        ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        let ca_key = KeyPair::generate().unwrap();
        let ca = ca_params.self_signed(&ca_key).unwrap();

        let leaf_params = CertificateParams::new(vec!["localhost".to_string()]).unwrap();
        let leaf_key = KeyPair::generate().unwrap();
        let leaf = leaf_params.signed_by(&leaf_key, &ca, &ca_key).unwrap();

        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let server_config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![leaf.der().clone()],
                rustls::pki_types::PrivateKeyDer::Pkcs8(leaf_key.serialize_der().into()),
            )
            .unwrap();
        TestPki {
            ca_pem: ca.pem(),
            server_config: Arc::new(server_config),
        }
    }

    /// An HTTPS server on 127.0.0.1 answering `ok` to every request; returns its port.
    fn spawn_tls_server(config: Arc<rustls::ServerConfig>) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for tcp in listener.incoming().flatten() {
                let Ok(conn) = rustls::ServerConnection::new(config.clone()) else {
                    continue;
                };
                let mut tls = rustls::StreamOwned::new(conn, tcp);
                let mut request = Vec::new();
                let mut buf = [0u8; 1024];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    match tls.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => request.extend_from_slice(&buf[..n]),
                    }
                }
                let _ = tls.write_all(
                    b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok",
                );
                let _ = tls.flush();
                tls.conn.send_close_notify();
                let _ = tls.flush();
            }
        });
        port
    }

    fn temp_file(name: &str, contents: &[u8]) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(name);
        fs::write(&path, contents).unwrap();
        (dir, path)
    }

    fn lookup(vars: &[(&str, String)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = vars
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect();
        move |name| map.get(name).cloned()
    }

    #[test]
    fn pem_bundles_and_inline_pem_load_and_bad_shared_vars_are_skipped() {
        let cfg = extra_ca_config();
        let bundle = format!("{}\n{}", test_pki().ca_pem, test_pki().ca_pem);
        let (_dir, good) = temp_file("bundle.pem", bundle.as_bytes());
        let (_dir2, garbage) = temp_file("garbage.pem", b"this is not a certificate\n");
        let missing = good.with_file_name("missing.pem");

        let (builder, reports) = tls::client_builder_with(
            &cfg,
            lookup(&[
                (EXTRA_CA_ENV, good.display().to_string()),
                ("NODE_EXTRA_CA_CERTS", garbage.display().to_string()),
                ("SSL_CERT_FILE", missing.display().to_string()),
            ]),
        )
        .unwrap();
        builder.build().unwrap();
        assert_eq!(reports.len(), 3);
        assert_eq!(reports[0].loaded_certs, 2);
        assert!(reports[0].warnings.is_empty());
        assert!(reports[1..]
            .iter()
            .all(|r| r.loaded_certs == 0 && !r.warnings.is_empty()));

        // Inline PEM is supported for OUTLOOK_EXTRA_CA_PEM.
        let (builder, reports) =
            tls::client_builder_with(&cfg, lookup(&[(EXTRA_CA_ENV, bundle)])).unwrap();
        builder.build().unwrap();
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].source, "inline PEM");
        assert_eq!(reports[0].loaded_certs, 2);
    }

    #[test]
    fn tls_hint_matches_untrusted_certificates_only() {
        let untrusted = anyhow::anyhow!("invalid peer certificate: UnknownIssuer")
            .context("client error (Connect)")
            .context("Graph HTTP request failed (GET https://graph.microsoft.com/v1.0/me)");
        let wrapped = format!("{:#}", with_tls_hint(untrusted));
        assert!(wrapped.starts_with(tls::TLS_UNTRUSTED_MARKER), "{wrapped}");
        assert!(wrapped.contains(EXTRA_CA_ENV), "{wrapped}");
        assert!(wrapped.contains("Graph HTTP request failed"), "{wrapped}");

        for other in [
            anyhow::anyhow!("operation timed out").context("Graph HTTP request failed"),
            anyhow::anyhow!("Connection refused (os error 10061)")
                .context("client error (Connect)"),
        ] {
            let text = format!("{:#}", with_tls_hint(other));
            assert!(!text.contains(EXTRA_CA_ENV), "{text}");
        }
        let ok: anyhow::Result<u8> = Ok(1);
        assert_eq!(ok.tls_hint().unwrap(), 1);
    }

    #[tokio::test]
    async fn private_ca_fails_with_the_hint_and_works_once_supplied() {
        let pki = test_pki();
        let port = spawn_tls_server(pki.server_config.clone());
        let url = format!("https://localhost:{port}/");

        let cfg = extra_ca_config();
        let (default_builder, _) = tls::client_builder_with(&cfg, lookup(&[])).unwrap();
        let err = default_builder
            .build()
            .unwrap()
            .get(&url)
            .send()
            .await
            .expect_err("a private CA must not be trusted by default");
        let text = format!("{:#}", with_tls_hint(anyhow::Error::new(err)));
        assert!(text.contains(tls::TLS_UNTRUSTED_MARKER), "{text}");
        assert!(text.contains(EXTRA_CA_ENV), "{text}");

        let (_dir, ca_file) = temp_file("corp-root.pem", pki.ca_pem.as_bytes());
        let (trusted_builder, reports) = tls::client_builder_with(
            &cfg,
            lookup(&[(EXTRA_CA_ENV, ca_file.display().to_string())]),
        )
        .unwrap();
        assert_eq!(reports[0].loaded_certs, 1);
        let body = trusted_builder
            .build()
            .unwrap()
            .get(&url)
            .send()
            .await
            .expect("the extra CA must be trusted")
            .text()
            .await
            .unwrap();
        assert_eq!(body, "ok");
    }
}
