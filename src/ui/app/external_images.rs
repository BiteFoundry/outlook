//! Fetch public image URLs from email without Graph credentials or access to local services.

use std::{net::IpAddr, sync::Arc, time::Duration};

use anyhow::{ensure, Result};
use reqwest::{
    dns::{Addrs, Name, Resolve, Resolving},
    redirect::Policy,
    Client,
};
use url::{Host, Url};

pub(super) fn is_external_image(id: &str) -> bool {
    id.split_once("://").is_some_and(|(scheme, _)| {
        scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http")
    })
}

fn public_ip(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => {
            let [a, b, ..] = ip.octets();
            !ip.is_private()
                && !ip.is_link_local()
                && !ip.is_loopback()
                && a != 0
                && a < 224
                && !(a == 100 && (64..128).contains(&b))
        }
        IpAddr::V6(ip) => {
            let [prefix, second, ..] = ip.segments();
            (0x2000..0x4000).contains(&prefix)
                && prefix != 0x2002
                && (prefix, second) != (0x2001, 0)
        }
    }
}

fn public_url(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
        && match url.host() {
            Some(Host::Domain(host)) => {
                let host = host.trim_end_matches('.');
                host.contains('.') && !host.ends_with(".localhost") && !host.ends_with(".local")
            }
            Some(Host::Ipv4(ip)) => public_ip(ip.into()),
            Some(Host::Ipv6(ip)) => public_ip(ip.into()),
            None => false,
        }
}

// Check the exact addresses handed to the connector, including on every redirect.
struct PublicDns;

impl Resolve for PublicDns {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let addresses: Vec<_> = tokio::net::lookup_host((name.as_str(), 0)).await?.collect();
            if addresses.iter().any(|addr| !public_ip(addr.ip())) {
                return Err("External image resolves to a local network address".into());
            }
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

pub(super) async fn fetch_external_image(
    raw: &str,
    enabled: bool,
) -> Result<(Option<String>, Vec<u8>)> {
    ensure!(
        enabled,
        "Enable Load external images in Settings to view this image"
    );
    let url = Url::parse(raw)?;
    ensure!(
        public_url(&url),
        "Blocked local or unsupported external image URL"
    );

    static CLIENT: tokio::sync::OnceCell<Client> = tokio::sync::OnceCell::const_new();
    let client = CLIENT
        .get_or_try_init(|| async {
            crate::http::client_builder()?
                .no_proxy()
                .dns_resolver(Arc::new(PublicDns))
                .timeout(Duration::from_secs(60))
                .redirect(Policy::custom(|attempt| {
                    if public_url(attempt.url()) {
                        Policy::default().redirect(attempt)
                    } else {
                        attempt.error("Blocked external image redirect")
                    }
                }))
                .build()
                .map_err(anyhow::Error::from)
        })
        .await?;
    let mut resp = client.get(url).send().await?.error_for_status()?;
    let mime = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .map(|s| s.trim().to_ascii_lowercase());
    let mut bytes = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        ensure!(
            bytes.len().saturating_add(chunk.len())
                <= crate::graph::media::MAX_IN_MEMORY_ATTACHMENT_BYTES,
            "External image exceeds the attachment size limit"
        );
        bytes.extend_from_slice(&chunk);
    }
    Ok((mime, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_image_targets_must_be_public() {
        for host in [
            "localhost.",
            "host.localhost",
            "printer.local.",
            "127.1",
            "10.0.0.1",
            "172.31.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "0.0.0.0",
            "[::1]",
            "[fe80::1]",
            "[fd00::1]",
            "[::ffff:10.0.0.1]",
        ] {
            assert!(
                !public_url(&Url::parse(&format!("https://{host}/image.png")).unwrap()),
                "{host}"
            );
        }
        for raw in [
            "http://cdn.example.com/a",
            "https://8.8.8.8/a",
            "https://[2606:4700:4700::1111]/a",
        ] {
            assert!(public_url(&Url::parse(raw).unwrap()));
        }
    }

    #[tokio::test]
    async fn external_images_require_opt_in() {
        let config = crate::config::AppConfig::default();
        assert!(config.inline_images);
        assert!(!is_external_image("cid:photo"));
        assert!(!is_external_image("data:image/png;base64,AAAA"));
        assert!(
            fetch_external_image("https://example.com/image.png", config.load_external_images)
                .await
                .unwrap_err()
                .to_string()
                .contains("Enable Load external images")
        );
    }
}
