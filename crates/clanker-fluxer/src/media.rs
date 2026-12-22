// SPDX-License-Identifier: AGPL-3.0-or-later

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use clanker_core::{V, json, string};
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
                && !matches!(a.segments(), [0x2001, 0xdb8, ..] | [0x2002, ..])
        }
    }
}
fn allowed(api: &Url, target: &Url) -> bool {
    if !target.username().is_empty() || target.password().is_some() {
        return false;
    }
    if api.scheme() == "http" && target.origin() == api.origin() {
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
async fn bytes(api: &Url, mut url: Url, limit: usize) -> Result<Vec<u8>> {
    for _ in 0..=5 {
        ensure!(allowed(api, &url), "untrusted media host");
        let host = url.host_str().context("missing host")?;
        let mut builder = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none());
        if url.scheme() == "https" {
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
        let mut r = builder.build()?.get(url.clone()).send().await?;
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
        let mut data = vec![];
        while let Some(chunk) = r.chunk().await? {
            ensure!(data.len() + chunk.len() <= limit, "image too large");
            data.extend_from_slice(&chunk)
        }
        return Ok(data);
    }
    bail!("too many redirects")
}
fn candidate(a: &V, count: usize) -> Result<(Url, usize)> {
    let limit = (5 * 1024 * 1024).min(64 * 1024 * 1024 / count.max(1));
    ensure!(
        matches!(
            string(&a["content_type"]).split(';').next(),
            Some("image/png" | "image/jpeg" | "image/webp" | "image/gif")
        ) && a["size"].as_u64().is_some_and(|n| n <= limit as u64)
            && ["width", "height"]
                .iter()
                .all(|k| a[k].as_u64().unwrap_or(0) <= 8000),
        "unsupported attachment"
    );
    let url = Url::parse(a["url"].as_str().unwrap_or(string(&a["proxy_url"])))?;
    Ok((url, limit))
}
fn patches(w: usize, h: usize) -> usize {
    if w == 0 || h == 0 {
        return 4800;
    }
    let edge = w.max(h).max(2576);
    let side = |x: usize| (x * 2576).div_ceil(edge).div_ceil(28);
    (side(w) * side(h)).min(4784)
}
pub fn estimated(a: &V, count: usize) -> Option<usize> {
    candidate(a, count).ok()?;
    Some(patches(
        a["width"].as_u64().unwrap_or(0) as usize,
        a["height"].as_u64().unwrap_or(0) as usize,
    ))
}
pub async fn image(api: &str, a: &V, count: usize) -> Result<(V, usize)> {
    let (url, limit) = candidate(a, count)?;
    let data = tokio::time::timeout(
        Duration::from_secs(20),
        bytes(&Url::parse(api)?, url, limit),
    )
    .await??;
    let size = imagesize::blob_size(&data)?;
    let (w, h) = (size.width, size.height);
    ensure!(
        (1..=8000).contains(&w) && (1..=8000).contains(&h),
        "invalid dimensions"
    );
    let mime = match data.as_slice() {
        [137, 80, 78, 71, ..] => "image/png",
        [255, 216, 255, ..] => "image/jpeg",
        [71, 73, 70, 56, ..] => "image/gif",
        [82, 73, 70, 70, ..] => "image/webp",
        _ => bail!("invalid type"),
    };

    Ok((
        json!({"type":"image","source":{"type":"base64","media_type":mime,"data":STANDARD.encode(data)}}),
        patches(w, h),
    ))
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
            assert!(!allowed(&api, &Url::parse(s).unwrap()))
        }
        assert!(allowed(
            &api,
            &Url::parse("https://media.fluxerusercontent.com").unwrap()
        ));
        for ip in [
            "127.0.0.1",
            "169.254.169.254",
            "100.64.0.1",
            "::ffff:10.0.0.1",
            "fd00::1",
            "::1",
        ] {
            assert!(!public(ip.parse().unwrap()))
        }
    }
}
