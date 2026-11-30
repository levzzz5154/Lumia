use std::cmp::Ordering;
use std::io;
use std::path::{Path, PathBuf};

use crate::is_supported_image_extension;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FolderNavigation {
    paths: Vec<PathBuf>,
}

impl FolderNavigation {
    pub fn scan(current_path: &Path) -> io::Result<Self> {
        let Some(parent) = current_path.parent() else {
            return Ok(Self::default());
        };
        let mut paths = std::fs::read_dir(parent)?
            .filter_map(|entry| entry.ok())
            .filter(|entry| {
                entry.file_type().is_ok_and(|file_type| {
                    file_type.is_file() || (file_type.is_symlink() && entry.path().is_file())
                })
            })
            .map(|entry| entry.path())
            .filter(|path| {
                path.extension()
                    .and_then(|extension| extension.to_str())
                    .is_some_and(is_supported_image_extension)
            })
            .collect::<Vec<_>>();
        paths.sort_by(|left, right| compare_file_names(left, right));
        Ok(Self { paths })
    }

    pub fn len(&self) -> usize {
        self.paths.len()
    }

    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }

    pub fn contains(&self, path: &Path) -> bool {
        self.paths.iter().any(|candidate| candidate == path)
    }

    pub fn remove(&mut self, path: &Path) {
        self.paths.retain(|candidate| candidate != path);
    }

    pub fn current_index(&self, current_path: &Path) -> Option<usize> {
        self.paths.iter().position(|path| path == current_path)
    }

    pub fn step_path(&self, current_path: &Path, step: i32) -> Option<&Path> {
        let current_index = self.current_index(current_path)?;
        let next_index = (current_index as i32 + step).rem_euclid(self.paths.len() as i32) as usize;
        self.paths.get(next_index).map(PathBuf::as_path)
    }

    pub fn adjacent_paths(&self, current_path: &Path) -> Vec<PathBuf> {
        let Some(current_index) = self.current_index(current_path) else {
            return Vec::new();
        };
        [-1, 1]
            .into_iter()
            .filter_map(|offset| {
                let index = current_index as i32 + offset;
                (index >= 0)
                    .then_some(index as usize)
                    .and_then(|index| self.paths.get(index))
                    .cloned()
            })
            .collect()
    }

    pub fn paths(&self) -> &[PathBuf] {
        &self.paths
    }
}

fn compare_file_names(left: &Path, right: &Path) -> Ordering {
    let left_name = left.file_name().map(|name| name.to_string_lossy());
    let right_name = right.file_name().map(|name| name.to_string_lossy());
    match (left_name.as_deref(), right_name.as_deref()) {
        (Some(a), Some(b)) => natural_cmp_case_insensitive(a, b)
            .then_with(|| left.file_name().cmp(&right.file_name())),
        (left_opt, right_opt) => left_opt.cmp(&right_opt),
    }
}

fn natural_cmp_case_insensitive(left: &str, right: &str) -> Ordering {
    let left_bytes = left.as_bytes();
    let right_bytes = right.as_bytes();
    let mut li = 0;
    let mut ri = 0;

    while li < left_bytes.len() && ri < right_bytes.len() {
        if left_bytes[li].is_ascii_digit() && right_bytes[ri].is_ascii_digit() {
            let l_start = li;
            while li < left_bytes.len() && left_bytes[li].is_ascii_digit() {
                li += 1;
            }
            let r_start = ri;
            while ri < right_bytes.len() && right_bytes[ri].is_ascii_digit() {
                ri += 1;
            }
            let l_sig = left[l_start..li].trim_start_matches('0');
            let r_sig = right[r_start..ri].trim_start_matches('0');
            let ord = l_sig.len().cmp(&r_sig.len()).then_with(|| l_sig.cmp(r_sig));
            if ord != Ordering::Equal {
                return ord;
            }
        } else {
            let lc = left[li..].chars().next().unwrap();
            let rc = right[ri..].chars().next().unwrap();
            let ord = lc.to_lowercase().cmp(rc.to_lowercase());
            if ord != Ordering::Equal {
                return ord;
            }
            li += lc.len_utf8();
            ri += rc.len_utf8();
        }
    }

    (li < left_bytes.len())
        .cmp(&(ri < right_bytes.len()))
        .then_with(|| left.cmp(right))
}

#[cfg(test)]
mod tests {
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    fn temp_dir() -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("lumia-navigation-{nonce}"))
    }

    #[test]
    fn scan_filters_sorts_and_navigates_with_wraparound() {
        let dir = temp_dir();
        std::fs::create_dir(&dir).unwrap();
        for name in ["c.PNG", "a.jpg", "b.txt", "b.heic", "d.psd", "e.PSB"] {
            std::fs::write(dir.join(name), []).unwrap();
        }

        let current = dir.join("a.jpg");
        let navigation = FolderNavigation::scan(&current).unwrap();
        let names = navigation
            .paths()
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert_eq!(names, ["a.jpg", "b.heic", "c.PNG", "d.psd", "e.PSB"]);
        assert_eq!(
            navigation.step_path(&current, -1),
            Some(dir.join("e.PSB").as_path())
        );
        assert_eq!(
            navigation.step_path(&current, 1),
            Some(dir.join("b.heic").as_path())
        );
        assert_eq!(
            navigation.adjacent_paths(&current),
            vec![dir.join("b.heic")]
        );

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn remove_drops_only_the_deleted_path() {
        let dir = temp_dir();
        std::fs::create_dir(&dir).unwrap();
        for name in ["a.jpg", "b.jpg", "c.jpg"] {
            std::fs::write(dir.join(name), []).unwrap();
        }

        let mut navigation = FolderNavigation::scan(&dir.join("a.jpg")).unwrap();
        navigation.remove(&dir.join("b.jpg"));
        let names = navigation
            .paths()
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert_eq!(names, ["a.jpg", "c.jpg"]);
        assert_eq!(navigation.len(), 2);
        navigation.remove(&dir.join("missing.jpg"));
        assert_eq!(navigation.len(), 2);

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn scan_skips_directories_and_uses_case_insensitive_natural_sort() {
        let dir = temp_dir();
        std::fs::create_dir(&dir).unwrap();
        std::fs::create_dir(dir.join("dir.png")).unwrap();
        std::fs::create_dir(dir.join("nested.jpg")).unwrap();
        for name in [
            "img10.png",
            "img2.png",
            "IMG1.png",
            "img20.png",
            "img02.png",
        ] {
            std::fs::write(dir.join(name), []).unwrap();
        }

        let navigation = FolderNavigation::scan(&dir.join("img2.png")).unwrap();
        let names = navigation
            .paths()
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            [
                "IMG1.png",
                "img02.png",
                "img2.png",
                "img10.png",
                "img20.png"
            ]
        );
        assert!(!navigation.contains(&dir.join("dir.png")));
        assert!(!navigation.contains(&dir.join("nested.jpg")));

        std::fs::remove_dir_all(dir).unwrap();
    }
}
