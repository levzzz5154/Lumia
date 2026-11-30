use std::{
    fs::{self, File, OpenOptions},
    ops::Range,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

use memmap2::{Mmap, MmapMut};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::LargeImageError;

const CACHE_KEY_VERSION: &[u8] = b"lumia-raster-cache-v1";
const DISK_SPACE_HEADROOM_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RasterLayout {
    width: u32,
    height: u32,
    row_bytes: usize,
    len: usize,
}

impl RasterLayout {
    pub(crate) fn new(width: u32, height: u32) -> Result<Self, LargeImageError> {
        if width == 0 || height == 0 {
            return Err(LargeImageError::InvalidDimensions);
        }
        let row_bytes = usize::try_from(
            u64::from(width)
                .checked_mul(4)
                .ok_or(LargeImageError::SizeOverflow)?,
        )
        .map_err(|_| LargeImageError::SizeOverflow)?;
        let len = row_bytes
            .checked_mul(usize::try_from(height).map_err(|_| LargeImageError::SizeOverflow)?)
            .ok_or(LargeImageError::SizeOverflow)?;
        Ok(Self {
            width,
            height,
            row_bytes,
            len,
        })
    }

    pub(crate) const fn width(self) -> u32 {
        self.width
    }

    pub(crate) const fn height(self) -> u32 {
        self.height
    }

    pub(crate) const fn row_bytes(self) -> usize {
        self.row_bytes
    }

    pub(crate) const fn len(self) -> usize {
        self.len
    }

    pub(crate) fn row_range(self, row: u32) -> Option<Range<usize>> {
        if row >= self.height {
            return None;
        }
        let start = usize::try_from(row).ok()?.checked_mul(self.row_bytes())?;
        Some(start..start.checked_add(self.row_bytes())?)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RasterCacheKey(String);

impl RasterCacheKey {
    #[allow(dead_code)]
    pub(crate) fn from_source(path: &Path) -> Result<Self, LargeImageError> {
        Self::from_source_with_dimensions(path, 0, 0)
    }

    pub(crate) fn from_source_with_dimensions(
        path: &Path,
        width: u32,
        height: u32,
    ) -> Result<Self, LargeImageError> {
        let metadata = fs::metadata(path)?;
        let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let modified = metadata
            .modified()
            .ok()
            .and_then(|value| value.duration_since(UNIX_EPOCH).ok())
            .map(|value| value.as_nanos())
            .unwrap_or_default();
        let mut hasher = Sha256::new();
        hasher.update(CACHE_KEY_VERSION);
        hasher.update(b"\0");
        let path_bytes = canonical.as_os_str().as_encoded_bytes();
        hasher.update((path_bytes.len() as u64).to_le_bytes());
        hasher.update(path_bytes);
        hasher.update(metadata.len().to_le_bytes());
        hasher.update(modified.to_le_bytes());
        hasher.update(width.to_le_bytes());
        hasher.update(height.to_le_bytes());
        let digest = hasher.finalize();
        Ok(Self(hex::encode(&digest[..16])))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

pub(crate) fn ensure_disk_space(required: u64, available: u64) -> Result<(), LargeImageError> {
    if required > available {
        Err(LargeImageError::InsufficientDiskSpace {
            required,
            available,
        })
    } else {
        Ok(())
    }
}

pub(crate) fn ensure_disk_space_for_dir(dir: &Path, required: u64) -> Result<(), LargeImageError> {
    if let Some(available) = available_disk_space(dir) {
        let required_with_headroom = required.saturating_add(DISK_SPACE_HEADROOM_BYTES);
        ensure_disk_space(required_with_headroom, available)?;
    }
    Ok(())
}

#[cfg(unix)]
pub(crate) fn available_disk_space(dir: &Path) -> Option<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let c_path = CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::zeroed();
    // SAFETY: `c_path` is a valid NUL-terminated path and `stat` is valid
    // writable memory for `libc::statvfs`.
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), stat.as_mut_ptr()) };
    if rc != 0 {
        return None;
    }
    // SAFETY: `libc::statvfs` succeeded and initialized `stat`.
    let stat = unsafe { stat.assume_init() };
    #[allow(clippy::unnecessary_cast)]
    let block_size = if stat.f_frsize > 0 {
        stat.f_frsize as u64
    } else {
        stat.f_bsize as u64
    };
    #[allow(clippy::unnecessary_cast)]
    let blocks = stat.f_bavail as u64;
    blocks.checked_mul(block_size)
}

#[cfg(windows)]
pub(crate) fn available_disk_space(dir: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut free_bytes_available = 0_u64;
    // SAFETY: `wide` is NUL-terminated UTF-16 and `free_bytes_available` is
    // valid writable storage for `GetDiskFreeSpaceExW`.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free_bytes_available,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(free_bytes_available)
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn available_disk_space(_dir: &Path) -> Option<u64> {
    None
}

pub(crate) struct RasterCacheWriter {
    map: Option<MmapMut>,
    file: Option<File>,
    layout: RasterLayout,
    partial_path: PathBuf,
    finished_path: PathBuf,
    finished: bool,
}

impl RasterCacheWriter {
    pub(crate) fn create(
        cache_dir: &Path,
        key: &str,
        layout: RasterLayout,
    ) -> Result<Self, LargeImageError> {
        validate_cache_key(key)?;
        fs::create_dir_all(cache_dir)?;
        let required = u64::try_from(layout.len()).map_err(|_| LargeImageError::SizeOverflow)?;
        ensure_disk_space_for_dir(cache_dir, required)?;
        let partial_path = cache_dir.join(format!("{key}.{}.bgra.part", Uuid::now_v7()));
        let finished_path = cache_dir.join(format!("{key}.bgra"));
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&partial_path)?;
        if let Err(error) = file.set_len(required) {
            drop(file);
            let _ = fs::remove_file(&partial_path);
            return Err(error.into());
        }
        // SAFETY: the file is exclusively created via `create_new(true)`, held
        // open for the mapping lifetime, and fixed to exactly `layout.len`
        // before the mapping is created.
        let map = match unsafe { MmapMut::map_mut(&file) } {
            Ok(map) => map,
            Err(error) => {
                drop(file);
                let _ = fs::remove_file(&partial_path);
                return Err(error.into());
            }
        };
        Ok(Self {
            map: Some(map),
            file: Some(file),
            layout,
            partial_path,
            finished_path,
            finished: false,
        })
    }

    pub(crate) fn row_mut(&mut self, row: u32) -> Option<&mut [u8]> {
        let range = self.layout.row_range(row)?;
        self.map.as_mut()?.get_mut(range)
    }

    #[cfg(test)]
    pub(crate) fn partial_path(&self) -> &Path {
        &self.partial_path
    }

    #[cfg(test)]
    pub(crate) fn finished_path(&self) -> &Path {
        &self.finished_path
    }

    pub(crate) fn finish(mut self) -> Result<PathBuf, LargeImageError> {
        if let Some(map) = self.map.as_mut() {
            map.flush()?;
        }
        drop(self.map.take());
        drop(self.file.take());
        replace_file(&self.partial_path, &self.finished_path)?;
        self.finished = true;
        Ok(self.finished_path.clone())
    }
}

#[cfg(unix)]
fn replace_file(from: &Path, to: &Path) -> std::io::Result<()> {
    fs::rename(from, to)
}

#[cfg(windows)]
fn replace_file(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_REPLACE_EXISTING};

    let from_wide: Vec<u16> = from.as_os_str().encode_wide().chain(Some(0)).collect();
    let to_wide: Vec<u16> = to.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: both paths are valid NUL-terminated UTF-16 buffers.
    let ok = unsafe {
        MoveFileExW(
            from_wide.as_ptr(),
            to_wide.as_ptr(),
            MOVEFILE_REPLACE_EXISTING,
        )
    };
    if ok != 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(not(any(unix, windows)))]
fn replace_file(from: &Path, to: &Path) -> std::io::Result<()> {
    fs::rename(from, to)
}

impl Drop for RasterCacheWriter {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        drop(self.map.take());
        drop(self.file.take());
        let _ = fs::remove_file(&self.partial_path);
    }
}

pub(crate) struct RasterCacheReader {
    map: Mmap,
    layout: RasterLayout,
}

impl RasterCacheReader {
    pub(crate) fn open(path: &Path, layout: RasterLayout) -> Result<Self, LargeImageError> {
        let file = File::open(path)?;
        let actual = file.metadata()?.len();
        let expected = u64::try_from(layout.len()).map_err(|_| LargeImageError::SizeOverflow)?;
        if actual != expected {
            return Err(LargeImageError::InvalidCacheLength { expected, actual });
        }
        // SAFETY: the immutable mapping cannot resize the file, and callers only
        // receive shared slices bounded by the validated layout.
        let map = unsafe { Mmap::map(&file)? };
        Ok(Self { map, layout })
    }

    pub(crate) fn pixels(&self) -> &[u8] {
        &self.map
    }

    pub(crate) fn row(&self, row: u32) -> Option<&[u8]> {
        self.map.get(self.layout.row_range(row)?)
    }
}

fn validate_cache_key(key: &str) -> Result<(), LargeImageError> {
    let valid = !key.is_empty()
        && key != "."
        && key != ".."
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'));
    if valid {
        Ok(())
    } else {
        Err(LargeImageError::InvalidCacheKey)
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, path::PathBuf, time::SystemTime};

    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("lumia-large-cache-{nonce}-{name}"))
    }

    #[test]
    fn raster_layout_checks_lengths_and_rows() {
        let layout = RasterLayout::new(34752, 11584).unwrap();
        assert_eq!(layout.width(), 34752);
        assert_eq!(layout.height(), 11584);
        assert_eq!(layout.row_bytes(), 139_008);
        assert_eq!(layout.len(), 1_610_268_672);
        assert_eq!(layout.row_range(1), Some(139_008..278_016));
        assert_eq!(layout.row_range(11584), None);
        assert!(RasterLayout::new(0, 10).is_err());
        assert!(RasterLayout::new(u32::MAX, u32::MAX).is_err());
    }

    #[test]
    fn cache_key_is_sha256_and_changes_with_source_or_dimensions() {
        let dir = temp_dir("key");
        fs::create_dir_all(&dir).unwrap();
        let source = dir.join("image.png");
        fs::write(&source, b"one").unwrap();
        let first = RasterCacheKey::from_source(&source).unwrap();
        assert_eq!(first.as_str().len(), 32);
        assert!(first.as_str().bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(first, RasterCacheKey::from_source(&source).unwrap());
        let sized_a = RasterCacheKey::from_source_with_dimensions(&source, 100, 200).unwrap();
        let sized_b = RasterCacheKey::from_source_with_dimensions(&source, 200, 100).unwrap();
        assert_ne!(first, sized_a);
        assert_ne!(sized_a, sized_b);
        fs::write(&source, b"different length").unwrap();
        let second = RasterCacheKey::from_source(&source).unwrap();
        assert_ne!(first, second);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn disk_space_check_reports_required_and_available_bytes() {
        assert!(ensure_disk_space(100, 100).is_ok());
        assert!(matches!(
            ensure_disk_space(101, 100),
            Err(LargeImageError::InsufficientDiskSpace {
                required: 101,
                available: 100
            })
        ));
        let available = available_disk_space(&std::env::temp_dir());
        assert!(available.is_some_and(|bytes| bytes > 0));
    }

    #[test]
    fn concurrent_writers_use_unique_partial_paths() {
        let dir = temp_dir("unique-partial");
        fs::create_dir_all(&dir).unwrap();
        let layout = RasterLayout::new(2, 2).unwrap();
        let first = RasterCacheWriter::create(&dir, "same_key", layout).unwrap();
        let second = RasterCacheWriter::create(&dir, "same_key", layout).unwrap();
        assert_ne!(first.partial_path(), second.partial_path());
        assert!(first.partial_path().exists());
        assert!(second.partial_path().exists());
        let p1 = first.partial_path().to_path_buf();
        let p2 = second.partial_path().to_path_buf();
        drop(first);
        assert!(!p1.exists());
        assert!(p2.exists());
        second.finish().unwrap();
        assert!(!p2.exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn mapped_cache_writes_rows_and_atomically_finishes() {
        let dir = temp_dir("mapped");
        fs::create_dir_all(&dir).unwrap();
        let layout = RasterLayout::new(2, 2).unwrap();
        let mut writer = RasterCacheWriter::create(&dir, "sample", layout).unwrap();
        let partial = writer.partial_path().to_path_buf();
        let finished = writer.finished_path().to_path_buf();
        assert!(partial.starts_with(&dir));
        assert!(partial.exists());
        assert!(!finished.exists());

        writer.row_mut(0).unwrap().copy_from_slice(&[1; 8]);
        writer.row_mut(1).unwrap().copy_from_slice(&[2; 8]);
        let path = writer.finish().unwrap();
        assert_eq!(path, finished);
        assert!(!partial.exists());

        let reader = RasterCacheReader::open(&path, layout).unwrap();
        assert_eq!(reader.row(0).unwrap(), &[1; 8]);
        assert_eq!(reader.row(1).unwrap(), &[2; 8]);
        drop(reader);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unfinished_cache_removes_partial_file() {
        let dir = temp_dir("partial");
        fs::create_dir_all(&dir).unwrap();
        let layout = RasterLayout::new(1, 1).unwrap();
        let partial = {
            let writer = RasterCacheWriter::create(&dir, "drop", layout).unwrap();
            writer.partial_path().to_path_buf()
        };
        assert!(!partial.exists());
        fs::remove_dir_all(dir).unwrap();
    }
}
