//! Staging area for streamed files being written: `<key>.data` holds the
//! content, `<key>.json` where it goes in Drive.

use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use astradrive_application::ports::{PortError, StagedFile, StagedTarget, StagingArea};
use astradrive_domain::DriveItemId;
use serde::{Deserialize, Serialize};

pub struct DiskStaging {
    dir: PathBuf,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum TargetFile {
    Existing {
        id: String,
        base_version: String,
    },
    New {
        parent: String,
        #[serde(default)]
        id: Option<String>,
    },
}

#[derive(Serialize, Deserialize)]
struct MetaFile {
    key: String,
    name: String,
    target: TargetFile,
    modified_nanos: u64,
    #[serde(default)]
    dated_nanos: Option<u64>,
    #[serde(default)]
    sent: Option<String>,
    #[serde(default)]
    complete: bool,
    #[serde(default)]
    trashed: bool,
}

/// Content without details is only removed once this old: a mount in another
/// process may be using a newer one.
const LEFTOVER_AGE: Duration = Duration::from_secs(24 * 60 * 60);

fn remove_if_there(path: &Path) -> Result<(), PortError> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(error(path, e)),
        _ => Ok(()),
    }
}

fn error(path: &Path, e: impl std::fmt::Display) -> PortError {
    PortError::new(format!("{}: {e}", path.display()))
}

impl DiskStaging {
    pub fn open(dir: impl Into<PathBuf>) -> Result<Self, PortError> {
        let dir = dir.into();
        fs::create_dir_all(&dir).map_err(|e| error(&dir, e))?;
        Ok(Self { dir })
    }

    /// Keys become file names: keep only safe characters.
    fn path(&self, key: &str, extension: &str) -> PathBuf {
        let safe: String = key
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        self.dir.join(format!("{safe}.{extension}"))
    }

    fn data(&self, key: &str, write: bool) -> Result<File, PortError> {
        let path = self.path(key, "data");
        OpenOptions::new()
            .read(true)
            .write(write)
            .open(&path)
            .map_err(|e| error(&path, e))
    }

    fn save_meta(&self, file: &StagedFile) -> Result<(), PortError> {
        let meta = MetaFile {
            key: file.key.clone(),
            name: file.name.clone(),
            target: match &file.target {
                StagedTarget::Existing { id, base_version } => TargetFile::Existing {
                    id: id.to_string(),
                    base_version: base_version.clone(),
                },
                StagedTarget::New { parent, id } => TargetFile::New {
                    parent: parent.to_string(),
                    id: id.as_ref().map(ToString::to_string),
                },
            },
            modified_nanos: nanos(file.modified),
            dated_nanos: file.dated.map(nanos),
            sent: file.sent.clone(),
            complete: file.complete,
            trashed: file.trashed,
        };
        let path = self.path(&file.key, "json");
        let tmp = path.with_extension("json.tmp");
        let text = serde_json::to_vec(&meta).map_err(|e| error(&path, e))?;
        // Written aside and synced, then renamed: never half a description.
        let mut out = File::create(&tmp).map_err(|e| error(&tmp, e))?;
        out.write_all(&text)
            .and_then(|()| out.sync_all())
            .map_err(|e| error(&tmp, e))?;
        fs::rename(&tmp, &path).map_err(|e| error(&path, e))?;
        // The rename too survives a power cut.
        File::open(&self.dir)
            .and_then(|dir| dir.sync_all())
            .map_err(|e| error(&self.dir, e))
    }
}

fn nanos(time: SystemTime) -> u64 {
    let since = time.duration_since(SystemTime::UNIX_EPOCH);
    u64::try_from(since.unwrap_or_default().as_nanos()).unwrap_or(u64::MAX)
}

fn from_nanos(nanos: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_nanos(nanos)
}

fn load_meta(path: &Path) -> io::Result<StagedFile> {
    let mut text = String::new();
    File::open(path)?.read_to_string(&mut text)?;
    let meta: MetaFile = serde_json::from_str(&text).map_err(io::Error::other)?;
    Ok(StagedFile {
        key: meta.key,
        name: meta.name,
        target: match meta.target {
            TargetFile::Existing { id, base_version } => StagedTarget::Existing {
                id: DriveItemId::new(id),
                base_version,
            },
            TargetFile::New { parent, id } => StagedTarget::New {
                parent: DriveItemId::new(parent),
                id: id.map(DriveItemId::new),
            },
        },
        modified: from_nanos(meta.modified_nanos),
        dated: meta.dated_nanos.map(from_nanos),
        sent: meta.sent,
        complete: meta.complete,
        trashed: meta.trashed,
    })
}

impl StagingArea for DiskStaging {
    fn create(&self, file: &StagedFile) -> Result<(), PortError> {
        let path = self.path(&file.key, "data");
        File::create(&path).map_err(|e| error(&path, e))?;
        self.save_meta(file)
    }

    fn prepare(&self, key: &str) -> Result<(), PortError> {
        let path = self.path(key, "data");
        File::create(&path).map_err(|e| error(&path, e))?;
        Ok(())
    }

    fn update(&self, file: &StagedFile) -> Result<(), PortError> {
        // Content first: what a power cut cut short must not pass for
        // complete.
        if file.complete {
            self.sync(&file.key)?;
        }
        self.save_meta(file)
    }

    fn sync(&self, key: &str) -> Result<(), PortError> {
        self.data(key, true)?.sync_all().map_err(PortError::new)
    }

    fn settle(&self, key: &str) -> Result<(), PortError> {
        remove_if_there(&self.path(key, "json"))
    }

    fn remove_leftovers(&self) -> Result<(), PortError> {
        for entry in fs::read_dir(&self.dir).map_err(|e| error(&self.dir, e))? {
            let path = entry.map_err(|e| error(&self.dir, e))?.path();
            let old = || {
                fs::metadata(&path)
                    .and_then(|m| m.modified())
                    .is_ok_and(|at| at.elapsed().is_ok_and(|age| age >= LEFTOVER_AGE))
            };
            if path.extension().is_some_and(|e| e == "data")
                && !path.with_extension("json").exists()
                && old()
            {
                remove_if_there(&path)?;
            }
        }
        Ok(())
    }

    fn list(&self) -> Result<Vec<StagedFile>, PortError> {
        let mut files = Vec::new();
        for entry in fs::read_dir(&self.dir).map_err(|e| error(&self.dir, e))? {
            let path = entry.map_err(|e| error(&self.dir, e))?.path();
            if path.extension().is_some_and(|e| e == "json") {
                // A description without content is useless; skip it.
                match load_meta(&path) {
                    Ok(file) if self.path(&file.key, "data").is_file() => files.push(file),
                    Ok(_) => {}
                    Err(e) => return Err(error(&path, e)),
                }
            }
        }
        Ok(files)
    }

    fn len(&self, key: &str) -> Result<u64, PortError> {
        let path = self.path(key, "data");
        fs::metadata(&path)
            .map(|m| m.len())
            .map_err(|e| error(&path, e))
    }

    fn read_at(&self, key: &str, offset: u64, size: usize) -> Result<Vec<u8>, PortError> {
        let mut file = self.data(key, false)?;
        file.seek(SeekFrom::Start(offset)).map_err(PortError::new)?;
        let mut data = Vec::with_capacity(size);
        file.take(size as u64)
            .read_to_end(&mut data)
            .map_err(PortError::new)?;
        Ok(data)
    }

    fn write_at(&self, key: &str, offset: u64, data: &[u8]) -> Result<(), PortError> {
        self.data(key, true)?
            .write_all_at(data, offset)
            .map_err(PortError::new)
    }

    fn set_len(&self, key: &str, len: u64) -> Result<(), PortError> {
        self.data(key, true)?.set_len(len).map_err(PortError::new)
    }

    fn remove(&self, key: &str) -> Result<(), PortError> {
        // Description first: content without one is never picked up again.
        remove_if_there(&self.path(key, "json"))?;
        remove_if_there(&self.path(key, "data"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(key: &str) -> StagedFile {
        StagedFile {
            key: key.into(),
            name: "relatório.txt".into(),
            target: StagedTarget::Existing {
                id: DriveItemId::new("abc"),
                base_version: "md5".into(),
            },
            modified: SystemTime::UNIX_EPOCH + Duration::from_nanos(1_700_000_000_123_456_789),
            dated: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1)),
            sent: Some("sent".into()),
            complete: true,
            trashed: true,
        }
    }

    #[test]
    fn keeps_content_and_details_across_reopening() {
        let dir = tempfile::tempdir().unwrap();
        let staging = DiskStaging::open(dir.path()).unwrap();
        staging.create(&file("k1")).unwrap();
        staging.write_at("k1", 0, b"hello world").unwrap();
        staging.write_at("k1", 6, b"there").unwrap();
        staging.set_len("k1", 8).unwrap();

        let reopened = DiskStaging::open(dir.path()).unwrap();
        assert_eq!(reopened.list().unwrap(), [file("k1")]);
        assert_eq!(reopened.len("k1").unwrap(), 8);
        assert_eq!(reopened.read_at("k1", 4, 100).unwrap(), b"o th");

        reopened.remove("k1").unwrap();
        assert!(reopened.list().unwrap().is_empty());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn content_is_a_change_only_while_its_details_are_saved() {
        let dir = tempfile::tempdir().unwrap();
        let staging = DiskStaging::open(dir.path()).unwrap();
        staging.prepare("k1").unwrap();
        staging.write_at("k1", 0, b"half a copy").unwrap();
        assert!(staging.list().unwrap().is_empty(), "nothing changed yet");

        staging.update(&file("k1")).unwrap();
        assert_eq!(staging.list().unwrap(), [file("k1")]);

        staging.settle("k1").unwrap();
        assert!(staging.list().unwrap().is_empty());
        assert_eq!(staging.read_at("k1", 0, 4).unwrap(), b"half");
    }

    #[test]
    fn only_old_leftovers_are_removed() {
        let dir = tempfile::tempdir().unwrap();
        let staging = DiskStaging::open(dir.path()).unwrap();
        let old = SystemTime::now() - 2 * LEFTOVER_AGE;
        staging.create(&file("change")).unwrap();
        staging.prepare("crashed").unwrap();
        staging.prepare("in-use").unwrap();
        for key in ["change", "crashed"] {
            staging.data(key, true).unwrap().set_modified(old).unwrap();
        }

        staging.remove_leftovers().unwrap();

        assert!(staging.path("change", "data").exists());
        assert!(staging.path("in-use", "data").exists());
        assert!(!staging.path("crashed", "data").exists());
    }

    #[test]
    fn keys_cannot_escape_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let staging = DiskStaging::open(dir.path().join("staging")).unwrap();
        staging.create(&file("../../evil")).unwrap();
        assert!(
            staging
                .path("../../evil", "data")
                .starts_with(dir.path().join("staging"))
        );
    }
}
