//! Text files for the in-browser editor: load with the modification time, save atomically,
//! refusing to overwrite a file that changed on disk since it was loaded.

use crate::paths;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// Unsaved new files live here until they are saved under a real name.
pub fn scratch_dir() -> PathBuf {
    paths::home().join(".cache/claude-hub/scratch")
}

#[derive(Serialize)]
pub struct Loaded {
    pub path: String,
    pub text: String,
    pub mtime: u64,
}

#[derive(Deserialize)]
pub struct Save {
    pub text: String,
    /// Modification time the editor loaded; `None` = a new file (must not exist yet).
    pub mtime: Option<u64>,
    /// Write even if the file changed on disk or already exists.
    #[serde(default)]
    pub force: bool,
}

pub enum Error {
    /// The file on disk is not what the editor loaded ("changed"), or already exists ("exists").
    Conflict(&'static str),
    Other(anyhow::Error),
}

impl<E: Into<anyhow::Error>> From<E> for Error {
    fn from(e: E) -> Self {
        Error::Other(e.into())
    }
}

fn mtime(path: &Path) -> std::io::Result<u64> {
    let t = std::fs::metadata(path)?.modified()?;
    Ok(t.duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0))
}

pub fn load(path: &Path, max: usize) -> anyhow::Result<Loaded> {
    let meta = std::fs::metadata(path)?;
    anyhow::ensure!(meta.is_file(), "not a file: {}", path.display());
    anyhow::ensure!(meta.len() as usize <= max, "file too large to edit");
    let text = String::from_utf8(std::fs::read(path)?).map_err(|_| anyhow::anyhow!("not a UTF-8 text file"))?;
    Ok(Loaded { path: paths::display(path), text, mtime: mtime(path)? })
}

/// Write `req.text` to `path` via a temp file + rename (a failed save never leaves half a file).
/// Symlinks are followed, and an existing file keeps its permissions.
pub fn save(path: &Path, req: &Save) -> Result<Loaded, Error> {
    let target = match std::fs::canonicalize(path) {
        Ok(real) => {
            if !req.force {
                match req.mtime {
                    None => return Err(Error::Conflict("exists")),
                    Some(t) if mtime(&real)? != t => return Err(Error::Conflict("changed")),
                    Some(_) => {}
                }
            }
            real
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => path.to_path_buf(),
        Err(e) => return Err(e.into()),
    };
    let dir = target.parent().ok_or_else(|| anyhow::anyhow!("no parent folder"))?;
    std::fs::create_dir_all(dir)?;
    let name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = dir.join(format!(".{name}.{}.claude-hub-tmp", paths::random_hex(4)));
    let write = || -> std::io::Result<()> {
        std::fs::write(&tmp, &req.text)?;
        if let Ok(meta) = std::fs::metadata(&target) {
            std::fs::set_permissions(&tmp, meta.permissions())?;
        }
        std::fs::rename(&tmp, &target)
    };
    if let Err(e) = write() {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(Loaded { path: paths::display(&target), text: String::new(), mtime: mtime(&target)? })
}

/// Delete an unsaved new file (only ever inside the scratch folder).
pub fn discard(path: &Path) -> anyhow::Result<()> {
    let real = std::fs::canonicalize(path)?;
    let dir = std::fs::canonicalize(scratch_dir())?;
    anyhow::ensure!(real.parent() == Some(dir.as_path()), "only scratch files can be discarded");
    Ok(std::fs::remove_file(real)?)
}
