// SPDX-License-Identifier: AGPL-3.0-or-later

use anyhow::{Context, Result, bail, ensure};
use slopbot_core::image::patches;
use slopbot_core::{V, string};
use std::{net::IpAddr, time::Duration};
use url::Url;

fn public(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(a) => {
            let [x, y, _, _] = a.octets();
            !(a.is_private()
                || a.is_loopback()
                || a.is_link_local()
                || a.is_documentation()
                || x == 0
                || x >= 224
                || (x == 100 && (64..=127).contains(&y))
                || (x == 198 && (18..=19).contains(&y))
                || (x == 192 && y == 0))
        }
        IpAddr::V6(a) => {
            a.segments()[0] & 0xe000 == 0x2000
                && !matches!(
                    a.segments(),
                    [0x2001, 0..=0x1ff | 0xdb8, ..] | [0x2002, ..] | [0x3fff, 0..=0xfff, ..]
                )
        }
    }
}
fn allowed(api: &Url, target: &Url, private: bool) -> bool {
    if !target.username().is_empty() || target.password().is_some() {
        return false;
    }
    if private && target.origin() == api.origin() {
        return true;
    }
    let Some(domain) = target.domain() else {
        return false;
    };
    let h = domain.trim_end_matches('.');
    let matches = |h: &str, d: &str| h == d || h.ends_with(&format!(".{d}"));
    target.scheme() == "https"
        && h.contains('.')
        && !["localhost", "local", "internal", "ts.net"]
            .iter()
            .any(|d| matches(h, d))
        && (!matches(
            api.host_str().unwrap_or("").trim_end_matches('.'),
            "fluxer.app",
        ) || ["fluxerusercontent.com", "fluxerstatic.com", "fluxer.app"]
            .iter()
            .any(|d| matches(h, d)))
}
async fn bytes(api: &Url, mut url: Url, limit: usize, private: bool) -> Result<Vec<u8>> {
    for _ in 0..=5 {
        ensure!(allowed(api, &url, private), "untrusted media host");
        let host = url.host_str().context("missing host")?;
        let mut builder = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none());
        if !private || api.origin() != url.origin() {
            let addrs: Vec<_> =
                tokio::net::lookup_host((host, url.port_or_known_default().unwrap()))
                    .await?
                    .collect();
            ensure!(
                !addrs.is_empty() && addrs.iter().all(|a| public(a.ip())),
                "non-public host"
            );
            builder = builder.resolve_to_addrs(host, &addrs);
        }
        let r = builder.build()?.get(url.clone()).send().await?;
        if matches!(r.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
            url = url.join(
                r.headers()
                    .get("location")
                    .context("missing redirect")?
                    .to_str()?,
            )?;
            continue;
        }
        ensure!(
            r.status().is_success() && r.content_length().unwrap_or(0) <= limit as u64,
            "invalid image"
        );
        return slopbot_core::bounded_body(r, limit).await;
    }
    bail!("too many redirects")
}
fn candidate(a: &V, count: usize) -> Result<(Url, usize)> {
    let limit = slopbot_core::image::limit(count);
    ensure!(
        slopbot_core::image::supported(
            string(&a["content_type"]),
            &a["size"],
            &a["width"],
            &a["height"],
            count
        ),
        "unsupported attachment"
    );
    let url = Url::parse(a["url"].as_str().unwrap_or(string(&a["proxy_url"])))?;
    Ok((url, limit))
}
pub fn estimated(a: &V, count: usize) -> Option<usize> {
    candidate(a, count).ok()?;
    Some(patches(
        a["width"].as_u64().unwrap_or(0) as usize,
        a["height"].as_u64().unwrap_or(0) as usize,
    ))
}
pub async fn image(api: &str, a: &V, count: usize, private: bool) -> Result<(V, usize)> {
    let (url, limit) = candidate(a, count)?;
    let data = tokio::time::timeout(
        Duration::from_secs(20),
        bytes(&Url::parse(api)?, url, limit, private),
    )
    .await??;
    slopbot_core::image::block(data)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn filters_hosts_and_addresses() {
        let api = Url::parse("https://api.fluxer.app").unwrap();
        for s in [
            "http://fluxer.app",
            "https://localhost",
            "https://fluxer.app.example.com",
            "https://u@fluxer.app",
            "https://127.0.0.1",
        ] {
            assert!(!allowed(&api, &Url::parse(s).unwrap(), false))
        }
        assert!(allowed(
            &api,
            &Url::parse("https://media.fluxerusercontent.com").unwrap(),
            false
        ));
        let local = Url::parse("http://127.0.0.1:7777/").unwrap();
        assert!(!allowed(&local, &local, false));
        assert!(allowed(&local, &local, true));
        assert!(public("2606:4700::1111".parse().unwrap()));
        for ip in [
            "127.0.0.1",
            "169.254.169.254",
            "100.64.0.1",
            "::ffff:10.0.0.1",
            "fd00::1",
            "2001:2::1",
            "2001:db8::1",
            "3fff::1",
            "ff00::1",
            "fe80::1",
            "2002::1",
            "::1",
        ] {
            assert!(!public(ip.parse().unwrap()))
        }
    }
}
