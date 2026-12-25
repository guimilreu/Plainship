//! Where backups are kept: any storage that speaks the S3 protocol.

use std::{
    io::{self, Read, Write},
    time::Duration,
};

use axum::body::Bytes;
use flate2::{
    Compression, GzBuilder,
    write::{GzEncoder, MultiGzDecoder},
};
use futures_util::{Stream, TryStreamExt, stream};
use reqwest::{
    Client, Method, Response, StatusCode, Url,
    header::{ETAG, RANGE},
    redirect::Policy,
};
use rusty_s3::{
    Bucket, Credentials, S3Action, UrlStyle,
    actions::{CreateMultipartUpload, ListObjectsV2},
};
use serde::{Deserialize, Serialize};
use tar::{EntryType, Header, PaxExtensions};
use tokio::time::{sleep, timeout};
use tokio_util::{
    io::{StreamReader, SyncIoBridge},
    sync::CancellationToken,
};

use crate::{
    address::is_private,
    auth,
    error::{Error, Result},
};

/// S3 takes up to 10 000 parts, of 5 MB or more. Each one is in memory while
/// it is sent, so they start small and only grow for very large backups.
const PART: usize = 8 * 1024 * 1024;
const LARGE_PART: usize = 32 * 1024 * 1024;
const LARGE_AFTER: u16 = 1_000;
const MAX_PARTS: u16 = 10_000;
const SIGNED_FOR: Duration = Duration::from_secs(60 * 60);
const TIMEOUT: Duration = Duration::from_secs(30);
/// For one part, on a slow connection.
const PART_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const RETRIES: [Duration; 3] = [
    Duration::ZERO,
    Duration::from_secs(2),
    Duration::from_secs(15),
];
/// Comes before the size of the content, at the end of a backup.
const SIZE: &str = "plainship-size:";
/// It is in the last bytes, however many digits it has.
const SIZE_WITHIN: usize = 64;
/// A page of a list has up to 1000 files.
const MAX_PAGES: usize = 20;

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Destination {
    /// Like `https://s3.eu-west-1.amazonaws.com`.
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    /// A folder inside the bucket, for a bucket with other things.
    pub folder: String,
    pub access_key: String,
    /// Never sent to the browser. `None` from there means "the saved one".
    pub secret_key: Option<String>,
    /// Whether the name of the bucket goes before the host, and not after it.
    #[serde(default)]
    pub bucket_in_host: bool,
    /// Since when backups go to this place.
    #[serde(default)]
    pub since: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Found {
    pub key: String,
    pub size: i64,
}

#[derive(Clone)]
pub struct Storage {
    http: Client,
    bucket: Bucket,
    credentials: Credentials,
    folder: String,
}

impl Destination {
    /// Without what the browser must not have.
    pub fn redacted(mut self) -> Self {
        self.secret_key = None;
        self
    }

    /// Whether the files of one are also in the other.
    pub fn same_place(&self, other: &Self) -> bool {
        (&self.endpoint, &self.bucket) == (&other.endpoint, &other.bucket)
    }

    /// Whether a saved secret can be used for this one too. If anything else
    /// changed, whoever can open the panel could send the secret elsewhere.
    pub fn same_account(&self, other: &Self) -> bool {
        (&self.endpoint, &self.access_key) == (&other.endpoint, &other.access_key)
    }

    pub fn normalize(&mut self) {
        for text in [
            &mut self.endpoint,
            &mut self.region,
            &mut self.bucket,
            &mut self.access_key,
        ] {
            *text = text.trim().to_owned();
        }
        self.folder = self.folder.trim().trim_matches('/').to_owned();
        if !self.endpoint.is_empty() && !self.endpoint.contains("://") {
            self.endpoint.insert_str(0, "https://");
        }
        if self.region.is_empty() {
            self.region = "us-east-1".into();
        }
    }
}

impl Storage {
    pub fn new(to: &Destination) -> Result<Self> {
        let invalid = |message: &str| Error::Invalid(message.to_owned());
        let endpoint = Url::parse(&to.endpoint)
            .ok()
            .filter(|url| matches!(url.scheme(), "http" | "https") && url.has_host())
            .ok_or_else(|| {
                invalid(
                    "Enter the address of the storage, like https://s3.eu-west-1.amazonaws.com.",
                )
            })?;
        if !is_private(&endpoint) {
            return Err(invalid(
                "Use an address that starts with https://. Without encryption, anyone on the way \
                 could read your backups. Only a storage on your own network can go without it.",
            ));
        }
        let secret = to.secret_key.as_deref().unwrap_or_default();
        if to.bucket.is_empty() || to.bucket.contains('/') {
            return Err(invalid("Enter the name of the bucket."));
        }
        if to.access_key.is_empty() || secret.is_empty() {
            return Err(invalid("Enter the access key and its secret."));
        }
        if to.folder.len() > 200 || to.folder.chars().any(char::is_control) {
            return Err(invalid("That is not a name for a folder."));
        }
        let style = if to.bucket_in_host {
            UrlStyle::VirtualHost
        } else {
            UrlStyle::Path
        };
        let bucket = Bucket::new(endpoint, style, to.bucket.clone(), to.region.clone())
            .map_err(|err| invalid(&err.to_string()))?;
        let http = Client::builder()
            .connect_timeout(TIMEOUT)
            .redirect(Policy::none())
            .build()
            .map_err(|err| Error::Internal(err.to_string()))?;
        Ok(Self {
            http,
            bucket,
            credentials: Credentials::new(&to.access_key, secret),
            folder: to.folder.clone(),
        })
    }

    /// Where a file with this name goes.
    pub fn key(&self, name: &str) -> String {
        if self.folder.is_empty() {
            name.to_owned()
        } else {
            format!("{}/{name}", self.folder)
        }
    }

    /// Does everything that a backup needs, with a tiny file.
    pub async fn check(&self) -> Result<()> {
        let id = &auth::token()?[..8];
        let key = self.key(&format!("plainship-test-{id}"));
        let test = stream::iter([Ok(Bytes::from_static(b"Plainship can write here.\n"))]);
        self.upload(&key, test, &CancellationToken::new()).await?;
        let read: Vec<Bytes> = self.download(&key).await?.try_collect().await?;
        self.delete(&key).await?;
        self.list().await?;
        if read.concat().starts_with(b"Plainship") {
            Ok(())
        } else {
            Err(Error::Internal(
                "The storage did not return what was sent to it.".into(),
            ))
        }
    }

    /// Sends a file of any size, and returns how large it was. Until it ends,
    /// the storage has nothing with that name.
    pub async fn upload(
        &self,
        key: &str,
        content: impl Stream<Item = Result<Bytes>> + Unpin,
        cancel: &CancellationToken,
    ) -> Result<i64> {
        let action = self
            .bucket
            .create_multipart_upload(Some(&self.credentials), key);
        let created = self
            .send(Method::POST, action.sign(SIGNED_FOR), Bytes::new(), TIMEOUT)
            .await?;
        let created = text(created).await?;
        let upload = CreateMultipartUpload::parse_response(&created).map_err(strange)?;
        let id = upload.upload_id();
        let sent = tokio::select! {
            sent = self.upload_parts(key, id, content) => sent,
            () = cancel.cancelled() => Err(Error::Conflict("It was canceled.".into())),
        };
        if sent.is_err() {
            // What was sent would stay there, and be paid for, unseen.
            let action = self
                .bucket
                .abort_multipart_upload(Some(&self.credentials), key, id);
            let aborted = self
                .send(
                    Method::DELETE,
                    action.sign(SIGNED_FOR),
                    Bytes::new(),
                    TIMEOUT,
                )
                .await;
            if let Err(err) = aborted {
                eprintln!("error: could not remove an incomplete backup: {err}");
            }
        }
        sent
    }

    async fn upload_parts(
        &self,
        key: &str,
        id: &str,
        mut content: impl Stream<Item = Result<Bytes>> + Unpin,
    ) -> Result<i64> {
        let mut tags = Vec::new();
        let mut size = 0;
        let mut rest = Vec::with_capacity(PART);
        let mut ended = false;
        for number in 1..=MAX_PARTS {
            let wanted = if number <= LARGE_AFTER {
                PART
            } else {
                LARGE_PART
            };
            while rest.len() < wanted && !ended {
                match content.try_next().await? {
                    Some(chunk) => rest.extend_from_slice(&chunk),
                    None => ended = true,
                }
            }
            let next = rest.split_off(rest.len().min(wanted));
            let part = Bytes::from(std::mem::replace(&mut rest, next));
            size += part.len() as i64;
            let action = self
                .bucket
                .upload_part(Some(&self.credentials), key, number, id);
            let response = self
                .send(Method::PUT, action.sign(SIGNED_FOR), part, PART_TIMEOUT)
                .await?;
            let tag = response.headers().get(ETAG).and_then(|t| t.to_str().ok());
            tags.push(tag.ok_or_else(|| strange("no ETag"))?.to_owned());
            if ended && rest.is_empty() {
                let tags = tags.iter().map(String::as_str);
                let action =
                    self.bucket
                        .complete_multipart_upload(Some(&self.credentials), key, id, tags);
                let url = action.sign(SIGNED_FOR);
                let response = self
                    .send(Method::POST, url, action.body().into(), PART_TIMEOUT)
                    .await?;
                // S3 can answer 200 here and describe an error in the body.
                let answer = text(response).await?;
                return if answer.contains("<Error>") {
                    Err(refused(StatusCode::OK, &answer))
                } else {
                    Ok(size)
                };
            }
        }
        Err(Error::Internal(
            "It is too large for one backup, which can have up to 290 GB.".into(),
        ))
    }

    pub async fn download(
        &self,
        key: &str,
    ) -> Result<impl Stream<Item = Result<Bytes>> + Send + Unpin + use<>> {
        let action = self.bucket.get_object(Some(&self.credentials), key);
        let request = self.http.get(action.sign(SIGNED_FOR)).send();
        let response = timeout(TIMEOUT, request)
            .await
            .map_err(|_| Error::Internal("The storage did not answer in time.".into()))?
            .map_err(unreachable)?;
        let response = accepted(response).await?;
        let chunks = response.bytes_stream().map_err(unreachable);
        Ok(Box::pin(stream::try_unfold(
            Box::pin(chunks),
            |mut chunks| async move {
                let chunk = timeout(TIMEOUT, chunks.try_next()).await.map_err(|_| {
                    Error::Internal("The storage stopped sending the backup.".into())
                })??;
                Ok(chunk.map(|chunk| (chunk, chunks)))
            },
        )))
    }

    /// How large a backup is without its compression. `None` when it does not
    /// say.
    pub async fn content_size(&self, key: &str) -> Result<Option<i64>> {
        let action = self.bucket.get_object(Some(&self.credentials), key);
        let request = self
            .http
            .get(action.sign(SIGNED_FOR))
            .header(RANGE, format!("bytes=-{SIZE_WITHIN}"))
            .timeout(TIMEOUT);
        let response = accepted(request.send().await.map_err(unreachable)?).await?;
        if response.status() != StatusCode::PARTIAL_CONTENT {
            return Ok(None);
        }
        Ok(written_size(&body_bytes(response).await?))
    }

    pub async fn delete(&self, key: &str) -> Result<()> {
        let action = self.bucket.delete_object(Some(&self.credentials), key);
        let url = action.sign(SIGNED_FOR);
        match self.send(Method::DELETE, url, Bytes::new(), TIMEOUT).await {
            // Someone else deleted it, which is as good.
            Ok(_) | Err(Error::NotFound(_)) => Ok(()),
            Err(err) => Err(err),
        }
    }

    /// Every file in the folder.
    pub async fn list(&self) -> Result<Vec<Found>> {
        self.list_in("").await
    }

    /// The files whose names start like this, after the folder.
    pub async fn list_in(&self, start: &str) -> Result<Vec<Found>> {
        let mut found = Vec::new();
        let mut token = None;
        for _ in 0..MAX_PAGES {
            let mut action = self.bucket.list_objects_v2(Some(&self.credentials));
            action.with_prefix(self.key(start));
            if let Some(token) = token.take() {
                action.with_continuation_token(token);
            }
            let response = self
                .send(Method::GET, action.sign(SIGNED_FOR), Bytes::new(), TIMEOUT)
                .await?;
            let page = ListObjectsV2::parse_response(&text(response).await?).map_err(strange)?;
            found.extend(page.contents.into_iter().map(|file| Found {
                key: file.key,
                size: file.size.unwrap_or(0) as i64,
            }));
            match page.next_continuation_token {
                Some(next) => token = Some(next),
                None => break,
            }
        }
        Ok(found)
    }

    async fn send(
        &self,
        method: Method,
        url: Url,
        body: Bytes,
        limit: Duration,
    ) -> Result<Response> {
        let mut result = Err(Error::Internal(String::new()));
        for delay in RETRIES {
            sleep(delay).await;
            let request = self
                .http
                .request(method.clone(), url.clone())
                .timeout(limit)
                .body(body.clone());
            result = match request.send().await {
                Ok(response) => {
                    let temporary = response.status().is_server_error()
                        || response.status() == StatusCode::TOO_MANY_REQUESTS;
                    let response = accepted(response).await;
                    if !temporary {
                        return response;
                    }
                    response
                }
                Err(err) => Err(unreachable(err)),
            };
        }
        result
    }
}

async fn accepted(response: Response) -> Result<Response> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let body = text(response).await.unwrap_or_default();
    Err(refused(status, &body))
}

/// The storage says why in XML.
fn refused(status: StatusCode, body: &str) -> Error {
    let field = |name: &str| {
        let (_, rest) = body.split_once(&format!("<{name}>"))?;
        let (value, _) = rest.split_once(&format!("</{name}>"))?;
        Some(value.trim()).filter(|value| !value.is_empty())
    };
    if field("Code") == Some("NoSuchKey") {
        return Error::NotFound("The storage does not have this backup.".into());
    }
    let reason = field("Message").or_else(|| field("Code"));
    Error::Internal(match reason {
        Some(reason) => format!("The storage refused it: {reason}"),
        None => format!("The storage answered {status}."),
    })
}

/// The longest list has a thousand files, which takes less than this.
const MAX_TEXT: usize = 8 * 1024 * 1024;

async fn text(response: Response) -> Result<String> {
    let text = body_bytes(response).await?;
    // Google answers like Amazon does, under a name of its own.
    Ok(String::from_utf8_lossy(&text).replace(
        "http://doc.s3.amazonaws.com/2006-03-01",
        "http://s3.amazonaws.com/doc/2006-03-01/",
    ))
}

async fn body_bytes(mut response: Response) -> Result<Vec<u8>> {
    let mut text = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(unreachable)? {
        text.extend_from_slice(&chunk);
        if text.len() > MAX_TEXT {
            return Err(strange("it is too long"));
        }
    }
    Ok(text)
}

/// The size of the content, from the last bytes of a backup.
fn written_size(end: &[u8]) -> Option<i64> {
    let at = end
        .windows(SIZE.len())
        .rposition(|w| w == SIZE.as_bytes())?;
    let digits = end[at + SIZE.len()..].split(|&byte| byte == 0).next()?;
    std::str::from_utf8(digits).ok()?.parse().ok()
}

fn unreachable(err: reqwest::Error) -> Error {
    // The address has a signature, which is as good as the secret for a while.
    let err = err.without_url();
    let mut cause: &dyn std::error::Error = &err;
    while let Some(source) = cause.source() {
        cause = source;
    }
    Error::Internal(format!("The storage cannot be reached: {cause}"))
}

fn strange(err: impl std::fmt::Display) -> Error {
    Error::Internal(format!(
        "The storage gave an answer that Plainship does not understand: {err}"
    ))
}

/// The result is an ordinary gzip file with a second part, which is empty and
/// says how much was in the first. What gzip itself writes is only right up to
/// 4 GB.
pub fn compress(
    content: impl Stream<Item = Result<Bytes>> + Send + Unpin,
) -> impl Stream<Item = Result<Bytes>> + Send + Unpin {
    let encoder = GzEncoder::new(Vec::new(), Compression::new(6));
    Box::pin(stream::try_unfold(
        Some((content, encoder, 0)),
        |state| async move {
            let Some((mut content, mut encoder, mut size)) = state else {
                return Ok(None);
            };
            while let Some(chunk) = content.try_next().await? {
                encoder.write_all(&chunk).map_err(damaged)?;
                size += chunk.len();
                if !encoder.get_ref().is_empty() {
                    let ready = std::mem::take(encoder.get_mut());
                    return Ok(Some((Bytes::from(ready), Some((content, encoder, size)))));
                }
            }
            let last = encoder.finish().map_err(damaged)?;
            let last = GzBuilder::new()
                .comment(format!("{SIZE}{size}"))
                .write(last, Compression::none())
                .finish()
                .map_err(damaged)?;
            Ok(Some((Bytes::from(last), None)))
        },
    ))
}

/// Fails at the end if the content is not all there.
pub fn decompress(
    content: impl Stream<Item = Result<Bytes>> + Send + Unpin,
) -> impl Stream<Item = Result<Bytes>> + Send + Unpin {
    /// A few bytes can turn into a thousand times more.
    const STEP: usize = 4 * 1024;
    let decoder = MultiGzDecoder::new(Vec::new());
    let state = Some((content, Bytes::new(), decoder));
    Box::pin(stream::try_unfold(state, |state| async move {
        let Some((mut content, mut waiting, mut decoder)) = state else {
            return Ok(None);
        };
        loop {
            if waiting.is_empty() {
                match content.try_next().await? {
                    Some(chunk) => waiting = chunk,
                    None => {
                        let last = decoder.finish().map_err(damaged)?;
                        return Ok(Some((Bytes::from(last), None)));
                    }
                }
            }
            let step = waiting.split_to(waiting.len().min(STEP));
            decoder.write_all(&step).map_err(damaged)?;
            if !decoder.get_ref().is_empty() {
                let ready = std::mem::take(decoder.get_mut());
                let state = Some((content, waiting, decoder));
                return Ok(Some((Bytes::from(ready), state)));
            }
        }
    }))
}

fn damaged(err: io::Error) -> Error {
    Error::Internal(format!("The backup is damaged: {err}"))
}

/// Reads a whole tar, and gives `each` the kind and the name of what is there.
pub async fn read_tar<T: Send + 'static>(
    content: impl Stream<Item = Result<Bytes>> + Send + Unpin + 'static,
    mut found: T,
    each: impl Fn(&mut T, EntryType, &[u8]) + Send + 'static,
) -> Result<T> {
    let reader = SyncIoBridge::new(StreamReader::new(content.map_err(io::Error::other)));
    let read = tokio::task::spawn_blocking(move || {
        walk_tar(reader, |kind, name| each(&mut found, kind, name))?;
        Ok::<_, io::Error>(found)
    });
    read.await
        .map_err(|err| Error::Internal(err.to_string()))?
        .map_err(|err| Error::Internal(err.to_string()))
}

/// Goes from header to header. `tar::Archive` would keep long names in memory,
/// however long the file says that they are.
fn walk_tar(mut tar: impl Read, mut each: impl FnMut(EntryType, &[u8])) -> io::Result<()> {
    /// Docker does not accept a longer one either.
    const MAX_DESCRIPTION: u64 = 1024 * 1024;
    let broken = || io::Error::other("The tar is damaged.");
    let (mut described_size, mut described_name) = (None, None);
    let mut block = [0; 512];
    loop {
        tar.read_exact(&mut block)?;
        if block == [0; 512] {
            break;
        }
        let header = Header::from_byte_slice(&block);
        // The field of the sum counts as eight spaces.
        let sum = block[..148].iter().chain(b"        ").chain(&block[156..]);
        if header.cksum()? != sum.map(|&byte| u32::from(byte)).sum::<u32>() {
            return Err(broken());
        }
        let kind = header.entry_type();
        let mut size = header.entry_size()?;
        let describes_next = kind.is_pax_local_extensions()
            || kind.is_pax_global_extensions()
            || kind.is_gnu_longname()
            || kind.is_gnu_longlink();
        if !describes_next {
            let name = described_name.take();
            each(kind, name.as_deref().unwrap_or(&header.path_bytes()));
            size = described_size.take().unwrap_or(size);
        } else if size > MAX_DESCRIPTION {
            return Err(broken());
        }
        let blocks = size.checked_next_multiple_of(512).ok_or_else(broken)?;
        let mut content = tar.by_ref().take(blocks);
        if kind.is_pax_local_extensions() || kind.is_gnu_longname() {
            let mut text = Vec::new();
            content.read_to_end(&mut text)?;
            text.truncate(size as usize);
            if kind.is_gnu_longname() {
                text.retain(|&byte| byte != 0);
                described_name = Some(text);
            } else {
                for record in PaxExtensions::new(&text).flatten() {
                    match record.key_bytes() {
                        // The header has no room for sizes from 8 GB on.
                        b"size" => {
                            described_size = record.value().ok().and_then(|v| v.parse().ok());
                        }
                        b"path" => described_name = Some(record.value_bytes().to_vec()),
                        _ => {}
                    }
                }
            }
        } else {
            io::copy(&mut content, &mut io::sink())?;
        }
        if content.limit() > 0 {
            return Err(broken());
        }
    }
    // What comes after the last file can still be damaged.
    io::copy(&mut tar, &mut io::sink())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunks(parts: &[&[u8]]) -> impl Stream<Item = Result<Bytes>> + Send + Unpin + use<> {
        let parts: Vec<_> = parts
            .iter()
            .map(|p| Ok(Bytes::copy_from_slice(p)))
            .collect();
        stream::iter(parts)
    }

    async fn all(content: impl Stream<Item = Result<Bytes>>) -> Result<Vec<u8>> {
        Ok(content.try_collect::<Vec<_>>().await?.concat())
    }

    #[tokio::test]
    async fn the_end_of_a_backup_says_how_large_it_is() {
        for size in [0, 100_000] {
            let packed = all(compress(chunks(&[&vec![7; size]]))).await.unwrap();
            let end = &packed[packed.len().saturating_sub(SIZE_WITHIN)..];
            assert_eq!(written_size(end), Some(size as i64));
            assert_eq!(
                all(decompress(chunks(&[&packed]))).await.unwrap().len(),
                size
            );
        }
        let largest = format!("{SIZE}{}\0", i64::MAX);
        assert!(largest.len() + 15 < SIZE_WITHIN);
        assert_eq!(written_size(largest.as_bytes()), Some(i64::MAX));
        for other in ["", "plainship-size:", "plainship-size:-\0", "size:12\0"] {
            assert_eq!(written_size(other.as_bytes()), None);
        }
    }

    #[tokio::test]
    async fn a_backup_that_is_cut_short_is_noticed() {
        let text = b"INSERT INTO orders VALUES (1);\n".repeat(20_000);
        let parts: Vec<&[u8]> = text.chunks(9_000).collect();
        let packed = all(compress(chunks(&parts))).await.unwrap();
        assert!(packed.len() < text.len() / 10);

        let parts: Vec<&[u8]> = packed.chunks(700).collect();
        assert_eq!(all(decompress(chunks(&parts))).await.unwrap(), text);
        let cut = &parts[..parts.len() - 1];
        assert!(all(decompress(chunks(cut))).await.is_err());
        assert!(all(decompress(chunks(&[b"not a backup"]))).await.is_err());
    }

    #[test]
    fn a_destination_accepts_what_people_paste() {
        let mut to = Destination {
            endpoint: " s3.eu-west-1.amazonaws.com ".into(),
            region: String::new(),
            bucket: "acme".into(),
            folder: "/plainship/".into(),
            access_key: "key".into(),
            secret_key: Some("secret".into()),
            bucket_in_host: false,
            since: 0,
        };
        to.normalize();
        assert_eq!(to.endpoint, "https://s3.eu-west-1.amazonaws.com");
        assert_eq!(to.region, "us-east-1");
        let storage = Storage::new(&to).unwrap();
        assert_eq!(storage.key("shop/a.gz"), "plainship/shop/a.gz");
        to.secret_key = None;
        assert!(Storage::new(&to).is_err());
    }

    #[test]
    fn a_refusal_is_explained() {
        let body = "<Error><Code>AccessDenied</Code><Message>Access Denied.</Message></Error>";
        let err = refused(StatusCode::FORBIDDEN, body).to_string();
        assert_eq!(err, "The storage refused it: Access Denied.");
        let err = refused(StatusCode::BAD_GATEWAY, "").to_string();
        assert_eq!(err, "The storage answered 502 Bad Gateway.");
    }

    fn header(kind: EntryType, name: &str, size: u64) -> Vec<u8> {
        let mut header = Header::new_ustar();
        header.set_path(name).unwrap();
        header.set_entry_type(kind);
        header.set_size(size);
        header.set_cksum();
        header.as_bytes().to_vec()
    }

    #[test]
    fn a_tar_with_any_size_and_name_is_read() {
        // How Go writes a size that the header has no room for.
        let mut start = header(EntryType::XHeader, "x", 31);
        start.extend(b"16 size=5120000\n15 path=a-name\n");
        start.resize(1024, 0);
        start.extend(header(EntryType::Regular, "large", 0));
        let mut names = tar::Builder::new(Vec::new());
        let mut long = Header::new_gnu();
        long.set_size(3);
        let path = "long/".repeat(80) + "file";
        names.append_data(&mut long, &path, &b"abc"[..]).unwrap();
        names.append_dir("folder", ".").unwrap();
        let end = names.into_inner().unwrap();
        let tar = start.chain(io::repeat(0).take(5_120_000)).chain(&end[..]);
        let mut found = Vec::new();
        walk_tar(tar, |kind, name| {
            found.push((kind.is_dir(), String::from_utf8_lossy(name).into_owned()));
        })
        .unwrap();
        let expected = [(false, "a-name"), (false, &path), (true, "folder")];
        assert_eq!(found, expected.map(|(dir, name)| (dir, name.to_owned())));
        for cut in (0..end.len() - 1023).step_by(256) {
            assert!(walk_tar(&end[..cut], |_, _| {}).is_err(), "{cut}");
        }
    }

    #[test]
    fn a_hostile_tar_does_not_fill_the_memory() {
        for kind in [EntryType::GNULongName, EntryType::XHeader] {
            let start = header(kind, "x", 1 << 40);
            let read = walk_tar(start.chain(io::repeat(b'a')), |_, _| {});
            assert!(read.is_err());
        }
    }
}
