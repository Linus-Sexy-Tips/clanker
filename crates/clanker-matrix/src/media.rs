// SPDX-License-Identifier: AGPL-3.0-or-later
use anyhow::{Context, Result, ensure};
use clanker_core::{V, image, string};
use matrix_sdk::{
    Client,
    ruma::{OwnedMxcUri, events::room::EncryptedFile},
};
use matrix_sdk_crypto::AttachmentDecryptor;
use std::{io::Read, time::Duration};

pub fn candidate(c: &V, count: usize) -> bool {
    let i = &c["info"];
    count > 0
        && c["msgtype"] == "m.image"
        && matches!(
            string(&i["mimetype"]),
            "image/jpeg" | "image/png" | "image/gif" | "image/webp"
        )
        && i["size"]
            .as_u64()
            .is_some_and(|n| n > 0 && n <= image::limit(count) as u64)
        && ["w", "h"]
            .iter()
            .all(|k| i[k].as_u64().unwrap_or(0) <= 8000)
}
pub fn append(data: &mut Vec<u8>, chunk: &[u8], max: usize) -> Result<()> {
    ensure!(data.len() + chunk.len() <= max, "oversize media");
    data.extend_from_slice(chunk);
    Ok(())
}
pub fn decrypt(bytes: Vec<u8>, file: EncryptedFile) -> Result<Vec<u8>> {
    let mut input = bytes.as_slice();
    let mut reader = AttachmentDecryptor::new(&mut input, file.into())?;
    let mut data = Vec::with_capacity(bytes.len());
    // The SDK checks the ciphertext hash on the final read.
    reader.read_to_end(&mut data)?;
    Ok(data)
}
pub async fn download(client: &Client, c: &V, count: usize) -> Result<(V, usize)> {
    ensure!(candidate(c, count), "invalid attachment");
    let encrypted = c
        .get("file")
        .map(|v| serde_json::from_value::<EncryptedFile>(v.clone()))
        .transpose()?;
    let uri: OwnedMxcUri = encrypted
        .as_ref()
        .map(|f| f.url.clone())
        .unwrap_or_else(|| string(&c["url"]).into());
    let (server, id) = uri.parts()?;
    let mut url = client
        .homeserver()
        .join("/_matrix/client/v1/media/download/")?;
    url.path_segments_mut()
        .unwrap()
        .pop_if_empty()
        .extend([server.as_str(), id]);
    let max = image::limit(count);
    let mut r = client
        .http_client()
        .raw()
        .get(url)
        .bearer_auth(client.access_token().context("missing token")?)
        .timeout(Duration::from_secs(20))
        .send()
        .await?
        .error_for_status()?;
    ensure!(
        r.content_length().unwrap_or(0) <= max as u64,
        "oversize media"
    );
    let mut data = vec![];
    while let Some(chunk) = r.chunk().await? {
        append(&mut data, &chunk, max)?;
    }
    if let Some(file) = encrypted {
        data = decrypt(data, file)?;
    }
    image::block(data)
}
