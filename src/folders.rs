//! Extra folders supply only built-in entry points. Never use a skin manifest
//! or a path from a CDP message to construct a local filename.
use crate::skin::default_patches;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::{self, Metadata, OpenOptions};
use std::io::Read;
use std::path::{Component, Path, PathBuf};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FolderList {
    pub paths: Vec<PathBuf>,
    pub active: Option<usize>,
}

impl FolderList {
    pub fn valid(&self) -> bool {
        self.active.is_none_or(|i| i < self.paths.len()) && self.paths.iter().all(|p| local_path(p))
    }

    pub fn selected(&self) -> Option<&Path> {
        self.paths.get(self.active?).map(PathBuf::as_path)
    }

    pub fn select_or_add(&mut self, path: PathBuf) {
        let index = self
            .paths
            .iter()
            .position(|p| p == &path)
            .unwrap_or_else(|| {
                self.paths.push(path);
                self.paths.len() - 1
            });
        self.active = Some(index);
    }

    pub fn remove_active(&mut self) {
        if let Some(i) = self.active.take() {
            self.paths.remove(i);
        }
    }
}

fn local_path(path: &Path) -> bool {
    #[cfg(windows)]
    if !matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), std::path::Prefix::Disk(_)))
    {
        return false;
    }
    path.is_absolute()
        && path.components().all(|part| match part {
            Component::Normal(name) => name.to_str().is_some_and(crate::config::valid_component),
            Component::ParentDir => false,
            _ => true,
        })
}

fn linked(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    meta.is_symlink()
}

pub fn usable_folder(dir: &Path) -> bool {
    local_path(dir)
        && dir
            .ancestors()
            .all(|p| fs::symlink_metadata(p).is_ok_and(|m| m.is_dir() && !linked(&m)))
}

pub type Files = HashMap<String, String>;

/// Read once per connection. An empty or unavailable override stays empty
/// instead of unexpectedly falling back to a different script.
pub fn load(dir: &Path, css: bool) -> Files {
    let mut files = Files::new();
    if !usable_folder(dir) {
        return files;
    }
    let names: std::collections::HashSet<_> = default_patches()
        .iter()
        .map(|p| if css { &p.css } else { &p.js })
        .collect();
    for name in names {
        if let Some(contents) = read_entry(&dir.join(name)) {
            files.insert(name.clone(), contents);
        }
    }
    files
}

fn read_entry(path: &Path) -> Option<String> {
    const LIMIT: u64 = 2 * 1024 * 1024;
    if !fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && !linked(&m)) {
        return None;
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || linked(&meta) || meta.len() > LIMIT {
        return None;
    }
    let mut contents = String::new();
    file.take(LIMIT + 1).read_to_string(&mut contents).ok()?;
    (contents.len() as u64 <= LIMIT).then_some(contents)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_standard_top_level_files_of_requested_kind_are_read() {
        let dir =
            std::env::temp_dir().join(format!("steamy-injector-extra-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        fs::create_dir(dir.join("nested")).unwrap();
        for name in [
            "skin.json",
            "other.css",
            "other.js",
            "nested/webkit.js",
            "libraryroot.custom.css.bak",
        ] {
            fs::write(dir.join(name), "unwanted").unwrap();
        }
        for stem in [
            "libraryroot.custom",
            "bigpicture.custom",
            "friends.custom",
            "notifications.custom",
            "webkit",
        ] {
            for ext in ["css", "js"] {
                fs::write(dir.join(format!("{stem}.{ext}")), ext).unwrap();
            }
        }
        for (css, ext) in [(true, "css"), (false, "js")] {
            let files = load(&dir, css);
            assert_eq!(files.len(), 5);
            assert!(files.values().all(|v| v == ext));
        }
        let web = dir.join("webkit.js");
        fs::write(&web, [0xff]).unwrap();
        assert!(!load(&dir, false).contains_key("webkit.js"));
        fs::File::create(&web)
            .unwrap()
            .set_len(2 * 1024 * 1024 + 1)
            .unwrap();
        assert!(!load(&dir, false).contains_key("webkit.js"));
        fs::remove_file(&web).unwrap();
        assert!(!load(&dir, false).contains_key("webkit.js"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn folder_selection_deduplicates_and_forgetting_restores_default() {
        let a = std::env::temp_dir().join("Steamy Injector A");
        let b = std::env::temp_dir().join("Steamy Injector B");
        let mut list = FolderList::default();
        for path in [&a, &b, &a] {
            list.select_or_add(path.clone());
            assert_eq!(list.selected(), Some(path.as_path()));
        }
        assert_eq!(list.paths.len(), 2);
        list.remove_active();
        assert_eq!(list.paths, [b]);
        assert_eq!(list.selected(), None);
        assert!(list.valid());
        list.active = Some(1);
        assert!(!list.valid());
        list.select_or_add(a.join("../outside"));
        assert!(!list.valid());
    }
}
