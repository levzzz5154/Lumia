use chrono::{DateTime, Local};
use gpui_kit::{div, rgb, InteractiveElement, IntoElement, ParentElement, Styled};
use lumia_core::{ImageLoadError, Language, LargeImageError};
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use crate::i18n::{tr, TextKey};

pub(crate) const LARGE_IMAGE_DISK_CACHE_BYTES: u64 = 8 * 1024 * 1024 * 1024;
const LARGE_IMAGE_CACHE_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const LARGE_IMAGE_PART_GRACE_PERIOD: Duration = Duration::from_secs(5 * 60);

pub(crate) fn is_svg_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("svg"))
}

pub(crate) fn private_cache_subdir(name: &str) -> PathBuf {
    let base = dirs::cache_dir().unwrap_or_else(std::env::temp_dir);
    let root = base.join("lumia");
    let dir = root.join(name);
    let _ = ensure_private_dir(&root);
    let _ = ensure_private_dir(&dir);
    dir
}

fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

pub(crate) fn status_message(
    id: &'static str,
    message: impl Into<String>,
    color: u32,
) -> impl IntoElement {
    div()
        .id(id)
        .px_4()
        .py_3()
        .text_center()
        .text_color(rgb(color))
        .child(message.into())
}

pub(crate) fn format_file_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut size = bytes as f64;
    let mut unit = 0;

    while size >= 1024.0 && unit < UNITS.len() - 1 {
        size /= 1024.0;
        unit += 1;
    }

    if unit == 0 {
        format!("{bytes} {}", UNITS[unit])
    } else {
        format!("{size:.1} {}", UNITS[unit])
    }
}

pub(crate) fn format_modified_time(modified: std::time::SystemTime) -> String {
    match modified.duration_since(UNIX_EPOCH) {
        Ok(duration) => {
            let secs = duration.as_secs() as i64;
            let nsecs = duration.subsec_nanos();
            match DateTime::from_timestamp(secs, nsecs) {
                Some(utc) => {
                    let local: DateTime<Local> = DateTime::from(utc);
                    local.format("%Y-%m-%d %H:%M:%S").to_string()
                }
                None => "invalid timestamp".to_string(),
            }
        }
        Err(_) => "before unix epoch".to_string(),
    }
}

pub(crate) fn format_load_error(error: &ImageLoadError) -> String {
    match error {
        ImageLoadError::UnsupportedExtension(extension) => {
            format!("Unsupported image format: .{extension}")
        }
        ImageLoadError::MissingExtension(_) => "The selected file has no extension".to_string(),
        ImageLoadError::NotFound(_) => "The selected file no longer exists".to_string(),
        ImageLoadError::NotAFile(_) => "The selected path is not a file".to_string(),
        ImageLoadError::Metadata { .. }
        | ImageLoadError::HeifMetadata { .. }
        | ImageLoadError::Io { .. } => "Could not read image metadata".to_string(),
        ImageLoadError::Cancelled => "Image loading was cancelled".to_string(),
        ImageLoadError::MemoryLimit { .. } => {
            "This image exceeds the configured memory limit".to_string()
        }
    }
}

pub(crate) fn format_large_image_error(language: Language, error: &LargeImageError) -> String {
    let key = if matches!(error, LargeImageError::InsufficientDiskSpace { .. }) {
        TextKey::LargeImageDiskSpace
    } else {
        TextKey::LargeImagePreviewFailed
    };
    tr(language, key).to_string()
}

pub(crate) fn cleanup_large_image_cache(cache_dir: &Path, max_bytes: u64) -> io::Result<()> {
    cleanup_large_image_cache_protecting(cache_dir, max_bytes, None)
}

pub(crate) fn cleanup_large_image_cache_protecting(
    cache_dir: &Path,
    max_bytes: u64,
    protected: Option<&Path>,
) -> io::Result<()> {
    if !cache_dir.is_dir() {
        return Ok(());
    }
    let now = SystemTime::now();
    let mut cache_files = Vec::new();
    for entry in fs::read_dir(cache_dir)? {
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => continue,
        };
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        let metadata = match entry.metadata() {
            Ok(metadata) => metadata,
            Err(_) => continue,
        };
        let modified = metadata.modified().unwrap_or(UNIX_EPOCH);
        if name.ends_with(".part") {
            if now
                .duration_since(modified)
                .is_ok_and(|age| age > LARGE_IMAGE_PART_GRACE_PERIOD)
            {
                let _ = fs::remove_file(path);
            }
            continue;
        }
        if !name.ends_with(".bgra") {
            continue;
        }
        let is_protected = protected.is_some_and(|p| p == path);
        if !is_protected
            && now
                .duration_since(modified)
                .is_ok_and(|age| age > LARGE_IMAGE_CACHE_MAX_AGE)
        {
            let _ = fs::remove_file(path);
            continue;
        }
        cache_files.push((path, metadata.len(), modified, is_protected));
    }

    cache_files.sort_by_key(|(_, _, modified, _)| *modified);
    let mut total = cache_files
        .iter()
        .map(|(_, bytes, _, _)| *bytes)
        .sum::<u64>();
    for (path, bytes, _, is_protected) in cache_files {
        if total <= max_bytes {
            break;
        }
        if is_protected {
            continue;
        }
        if fs::remove_file(path).is_ok() {
            total = total.saturating_sub(bytes);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{fs, path::PathBuf, time::SystemTime};

    use lumia_core::{Language, LargeImageError};

    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("lumia-cache-cleanup-{nonce}-{name}"))
    }

    #[test]
    fn cleanup_preserves_recent_part_removes_stale_part_and_enforces_budget() {
        let dir = temp_dir("budget");
        fs::create_dir_all(&dir).unwrap();
        let active_part = dir.join("active.bgra.part");
        let stale_part = dir.join("broken.bgra.part");
        let first = dir.join("first.bgra");
        let second = dir.join("second.bgra");
        fs::write(&active_part, [0; 4]).unwrap();
        fs::write(&stale_part, [0; 4]).unwrap();
        let old = SystemTime::now() - Duration::from_secs(10 * 60);
        fs::OpenOptions::new()
            .write(true)
            .open(&stale_part)
            .unwrap()
            .set_modified(old)
            .unwrap();
        fs::write(&first, [1; 4]).unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&first)
            .unwrap()
            .set_modified(old)
            .unwrap();
        fs::write(&second, [2; 4]).unwrap();
        fs::write(dir.join("keep.txt"), b"keep").unwrap();

        cleanup_large_image_cache_protecting(&dir, 4, Some(&first)).unwrap();
        assert!(
            active_part.exists(),
            "recent .part must not race active builds"
        );
        assert!(!stale_part.exists(), "stale .part should be pruned");
        assert!(first.exists(), "protected raster must not be evicted");
        assert!(!second.exists(), "unprotected raster should be evicted");
        assert!(dir.join("keep.txt").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn ensure_private_dir_sets_0700_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let dir = temp_dir("private");
        ensure_private_dir(&dir).unwrap();
        let mode = fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn large_image_errors_are_localized_by_category() {
        let disk = LargeImageError::InsufficientDiskSpace {
            required: 10,
            available: 5,
        };
        assert_eq!(
            format_large_image_error(Language::English, &disk),
            "Not enough disk space to prepare this large image"
        );
        assert_eq!(
            format_large_image_error(Language::Chinese, &disk),
            "磁盘空间不足，无法准备这张超大图片"
        );
        assert_eq!(
            format_large_image_error(Language::Chinese, &LargeImageError::InvalidPixelData),
            "无法解码这张超大图片"
        );
    }
}
