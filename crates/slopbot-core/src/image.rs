// SPDX-License-Identifier: AGPL-3.0-or-later
use crate::{V, json};
use anyhow::{Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
pub fn limit(count: usize) -> usize {
    (5 * 1024 * 1024).min(64 * 1024 * 1024 / count.max(1))
}
pub fn patches(w: usize, h: usize) -> usize {
    if w == 0 || h == 0 {
        return 4800;
    }
    let edge = w.max(h).max(2576);
    let side = |x: usize| (x * 2576).div_ceil(edge).div_ceil(28);
    (side(w) * side(h)).min(4784)
}
pub fn block(data: Vec<u8>) -> Result<(V, usize)> {
    let size = imagesize::blob_size(&data)?;
    let (w, h) = (size.width, size.height);
    ensure!(
        (1..=8000).contains(&w)
            && (1..=8000).contains(&h)
            && w.checked_mul(h).is_some_and(|n| n <= 32_000_000),
        "invalid dimensions"
    );
    let mime = match data.as_slice() {
        [137, 80, 78, 71, 13, 10, 26, 10, ..] => "image/png",
        [255, 216, 255, ..] => "image/jpeg",
        [71, 73, 70, 56, 55 | 57, 97, ..] => "image/gif",
        [82, 73, 70, 70, _, _, _, _, 87, 69, 66, 80, ..] => "image/webp",
        _ => bail!("invalid type"),
    };

    Ok((
        json!({"type":"image","source":{"type":"base64","media_type":mime,"data":STANDARD.encode(data)}}),
        patches(w, h),
    ))
}

pub fn supported(mime: &str, size: &V, width: &V, height: &V, count: usize) -> bool {
    count > 0
        && matches!(
            mime.split(';').next(),
            Some("image/png" | "image/jpeg" | "image/gif" | "image/webp")
        )
        && size
            .as_u64()
            .is_some_and(|n| n > 0 && n <= limit(count) as u64)
        && width
            .as_u64()
            .unwrap_or_default()
            .checked_mul(height.as_u64().unwrap_or_default())
            .is_some_and(|n| n <= 32_000_000)
        && [width, height]
            .iter()
            .all(|v| v.as_u64().unwrap_or(0) <= 8000)
}

#[test]
fn dimensions_and_signatures() {
    assert!(!supported(
        "image/png",
        &json!(100),
        &json!(8000),
        &json!(8000),
        1
    ));
    let mut gif = b"GIF89a".to_vec();
    gif.extend([1, 0, 1, 0, 0, 0, 0]);
    assert!(block(gif.clone()).is_ok());
    gif[4] = b'6';
    assert!(block(gif).is_err());
}
