use std::io::Write;
use std::path::PathBuf;
use std::pin::pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::future::{select, Either};
use futures::io::{AsyncRead, AsyncReadExt};
use gpui_kit::BackgroundExecutor;
use http_client::{AsyncBody, HttpClient};
use url::Url;
use uuid::Uuid;

pub(crate) const MAX_URL_IMAGE_BYTES: usize = 128 * 1024 * 1024;
const URL_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(30);
const READ_CHUNK_BYTES: usize = 64 * 1024;

pub(crate) fn validate_image_url(raw: &str) -> anyhow::Result<Url> {
    let parsed = Url::parse(raw.trim()).map_err(|_| anyhow::anyhow!("invalid URL"))?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        anyhow::bail!("URL must use http or https with a valid host");
    }
    Ok(parsed)
}

pub(crate) async fn download_image(
    client: &Arc<dyn HttpClient>,
    executor: &BackgroundExecutor,
    url: &str,
) -> anyhow::Result<PathBuf> {
    let parsed = validate_image_url(url)?;
    let deadline = Instant::now() + URL_DOWNLOAD_TIMEOUT;
    let request_url = parsed.as_str().to_string();

    let response = run_with_deadline(
        executor,
        deadline,
        client.get(&request_url, AsyncBody::from(()), true),
    )
    .await??;

    if !response.status().is_success() {
        anyhow::bail!("http status {}", response.status());
    }
    if let Some(length) = response
        .headers()
        .get("content-length")
        .and_then(|value| value.to_str().ok())
        .and_then(|text| text.trim().parse::<u64>().ok())
    {
        if length > MAX_URL_IMAGE_BYTES as u64 {
            anyhow::bail!(
                "image exceeds the {} MiB download limit",
                MAX_URL_IMAGE_BYTES / (1024 * 1024)
            );
        }
    }

    let (_, mut body) = response.into_parts();
    let bytes = read_bounded_body(&mut body, executor, deadline, MAX_URL_IMAGE_BYTES).await?;
    let extension = resolve_downloaded_extension(&bytes, &request_url);

    executor
        .spawn(async move { write_private_download(&bytes, &extension) })
        .await
}

async fn run_with_deadline<F, T>(
    executor: &BackgroundExecutor,
    deadline: Instant,
    future: F,
) -> anyhow::Result<T>
where
    F: std::future::Future<Output = T>,
{
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        anyhow::bail!("download timed out after 30 seconds");
    }
    let future = pin!(future);
    let timer = pin!(executor.timer(remaining));
    match select(future, timer).await {
        Either::Left((value, _)) => Ok(value),
        Either::Right((_, _)) => anyhow::bail!("download timed out after 30 seconds"),
    }
}

async fn read_bounded_body<R: AsyncRead + Unpin>(
    reader: &mut R,
    executor: &BackgroundExecutor,
    deadline: Instant,
    limit: usize,
) -> anyhow::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut chunk = vec![0u8; READ_CHUNK_BYTES];
    loop {
        let read = run_with_deadline(executor, deadline, reader.read(&mut chunk)).await??;
        if read == 0 {
            break;
        }
        append_bounded_chunk(&mut bytes, &chunk[..read], limit)?;
    }
    Ok(bytes)
}

fn append_bounded_chunk(bytes: &mut Vec<u8>, chunk: &[u8], limit: usize) -> anyhow::Result<()> {
    if bytes.len().saturating_add(chunk.len()) > limit {
        anyhow::bail!(
            "image exceeds the {} MiB download limit",
            (limit / (1024 * 1024)).max(1)
        );
    }
    bytes.extend_from_slice(chunk);
    Ok(())
}

fn resolve_downloaded_extension(bytes: &[u8], url: &str) -> String {
    lumia_core::extension_for_magic_bytes(bytes)
        .map(str::to_string)
        .or_else(|| lumia_core::extension_from_url(url))
        .unwrap_or_else(|| "png".to_string())
}

fn write_private_download(bytes: &[u8], extension: &str) -> anyhow::Result<PathBuf> {
    let dir = crate::util::private_cache_subdir("url-downloads");
    let path = dir.join(format!("url-{}.{extension}", Uuid::now_v7()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)?;
    file.write_all(bytes)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_validation_accepts_only_http_and_https_with_host() {
        assert!(validate_image_url("https://example.com/photo.png").is_ok());
        assert!(validate_image_url("http://example.com/a.jpg").is_ok());
        assert!(validate_image_url("file:///etc/passwd").is_err());
        assert!(validate_image_url("ftp://example.com/a.png").is_err());
        assert!(validate_image_url("https://").is_err());
    }

    #[test]
    fn downloaded_extension_uses_core_magic_bytes_then_url() {
        assert_eq!(
            resolve_downloaded_extension(b"\x89PNG\r\n\x1a\n", "https://example.com/file.jpg"),
            "png"
        );
        assert_eq!(
            resolve_downloaded_extension(b"unknown-header", "https://example.com/pic.webp?w=800"),
            "webp"
        );
        assert_eq!(
            resolve_downloaded_extension(b"unknown-header", "https://example.com/no-ext"),
            "png"
        );
    }

    #[test]
    fn streaming_byte_cap_enforces_exact_limit() {
        let mut buf = Vec::new();
        assert!(append_bounded_chunk(&mut buf, &[1, 2, 3, 4], 4).is_ok());
        assert_eq!(buf.len(), 4);
        assert!(append_bounded_chunk(&mut buf, &[5], 4).is_err());
        assert_eq!(buf.len(), 4);
    }

    #[test]
    fn private_download_writes_unique_files() {
        let first = write_private_download(b"\x89PNG\r\n\x1a\n", "png").unwrap();
        let second = write_private_download(b"\x89PNG\r\n\x1a\n", "png").unwrap();
        assert_ne!(first, second);
        assert!(first.exists() && second.exists());
        let _ = std::fs::remove_file(first);
        let _ = std::fs::remove_file(second);
    }
}
