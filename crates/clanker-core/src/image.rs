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

pub fn supported(mime: &str, size: &V, width: &V, height: &V, count: usize) -> bool {
    count > 0
        && matches!(
            mime.split(';').next(),
            Some("image/png" | "image/jpeg" | "image/gif" | "image/webp")
        )
        && size
            .as_u64()
            .is_some_and(|n| n > 0 && n <= limit(count) as u64)
        && [width, height]
            .iter()
            .all(|v| v.as_u64().unwrap_or(0) <= 8000)
}
