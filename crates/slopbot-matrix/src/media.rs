// SPDX-License-Identifier: AGPL-3.0-or-later
use anyhow::{Context, Result, ensure};
use matrix_sdk::{
    Client,
    ruma::{OwnedMxcUri, events::room::EncryptedFile},
};
use matrix_sdk_crypto::AttachmentDecryptor;
use slopbot_core::{V, image, string};
use std::{io::Read, time::Duration};

pub fn candidate(c: &V, count: usize) -> bool {
    let i = &c["info"];
    c["msgtype"] == "m.image"
        && image::supported(string(&i["mimetype"]), &i["size"], &i["w"], &i["h"], count)
}
pub fn append(data: &mut Vec<u8>, chunk: &[u8], max: usize) -> Result<()> {
    ensure!(
        data.len()
            .checked_add(chunk.len())
            .is_some_and(|n| n <= max),
        "oversize media"
    );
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
        .await?;
    ensure!(r.status().is_success(), "media download failed");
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
