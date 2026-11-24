//! Data-directory resolution and named vaults.
//!
//! Layout (an implementation detail, not public API):
//! `<data_dir>/vaults/<name>/kortex.db`

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};

use crate::store::Store;

const DB_FILE: &str = "kortex.db";

/// Resolve the data directory: explicit value (CLI flag or `KORTEX_DATA_DIR`,
/// handled by the caller) or an OS-appropriate per-user default.
pub fn resolve_data_dir(explicit: Option<PathBuf>) -> Result<PathBuf> {
    match explicit {
        Some(p) => Ok(p),
        None => default_data_dir(),
    }
}

/// Per-user default, never inside the current working directory.
pub fn default_data_dir() -> Result<PathBuf> {
    let env_path = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);

    if cfg!(target_os = "windows") {
        if let Some(p) = env_path("APPDATA") {
            return Ok(p.join("kortex"));
        }
    } else if cfg!(target_os = "macos") {
        if let Some(h) = env_path("HOME") {
            return Ok(h.join("Library/Application Support/kortex"));
        }
    } else {
        if let Some(p) = env_path("XDG_DATA_HOME") {
            return Ok(p.join("kortex"));
        }
        if let Some(h) = env_path("HOME") {
            return Ok(h.join(".local/share/kortex"));
        }
    }
    bail!("cannot determine a default data directory; pass --data-dir or set KORTEX_DATA_DIR")
}

/// Vault names are used as directory names, so keep them portable and safe.
pub fn validate_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 64
        && !name.starts_with(['.', '-'])
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.');
    if !ok {
        bail!(
            "invalid vault name {name:?}: use 1-64 ASCII letters, digits, '-', '_' or '.', \
             not starting with '.' or '-'"
        );
    }
    Ok(())
}

pub fn vault_dir(data_dir: &Path, name: &str) -> PathBuf {
    data_dir.join("vaults").join(name)
}

/// The vault database file (as opened by [`open`] and [`open_or_create`]).
pub fn db_path(data_dir: &Path, name: &str) -> PathBuf {
    vault_dir(data_dir, name).join(DB_FILE)
}

/// Create a new, empty vault. Fails if it already exists.
pub fn create(data_dir: &Path, name: &str) -> Result<PathBuf> {
    validate_name(name)?;
    let dir = vault_dir(data_dir, name);
    let db = dir.join(DB_FILE);
    if db.exists() {
        bail!("vault {name:?} already exists at {}", dir.display());
    }
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("creating vault directory {}", dir.display()))?;
    Store::open(&db)?;
    Ok(dir)
}

/// Names of the existing vaults in `data_dir`, sorted (byte order).
///
/// Only directories whose name passes [`validate_name`] and that contain a
/// vault database count. A missing data directory means no vaults. Nothing
/// is created or opened.
pub fn list(data_dir: &Path) -> Result<Vec<String>> {
    let dir = data_dir.join("vaults");
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("listing {}", dir.display())),
    };
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry.with_context(|| format!("listing {}", dir.display()))?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if validate_name(&name).is_ok() && entry.path().join(DB_FILE).is_file() {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}

/// Open the vault, creating it (and the data directory) if it does not
/// exist yet. Returns whether this call created it.
pub fn open_or_create(data_dir: &Path, name: &str) -> Result<(Store, bool)> {
    validate_name(name)?;
    let dir = vault_dir(data_dir, name);
    let db = dir.join(DB_FILE);
    if db.is_file() {
        return Ok((Store::open(&db)?, false));
    }
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("creating vault directory {}", dir.display()))?;
    Ok((Store::open(&db)?, true))
}

/// Open an existing vault. Fails if it was never created.
pub fn open(data_dir: &Path, name: &str) -> Result<Store> {
    validate_name(name)?;
    let db = vault_dir(data_dir, name).join(DB_FILE);
    if !db.is_file() {
        bail!(
            "vault {name:?} not found in {}; create it with `kortex vault create {name}`",
            data_dir.display()
        );
    }
    Store::open(&db)
}

/// Path of an existing vault's database; nothing is opened or created.
pub fn existing_db(data_dir: &Path, name: &str) -> Result<PathBuf> {
    validate_name(name)?;
    let db = db_path(data_dir, name);
    if !db.is_file() {
        bail!("vault {name:?} not found in {}", data_dir.display());
    }
    Ok(db)
}

/// Open an existing vault read-only ([`Store::open_read_only`]): never
/// created, migrated or written.
pub fn open_read_only(data_dir: &Path, name: &str) -> Result<Store> {
    validate_name(name)?;
    let db = db_path(data_dir, name);
    if !db.is_file() {
        bail!("vault {name:?} not found in {}", data_dir.display());
    }
    Store::open_read_only(&db)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        for ok in ["mat1", "legacy-code", "new_project", "v1.2"] {
            assert!(validate_name(ok).is_ok(), "{ok}");
        }
        for bad in ["", ".", "..", "../x", "a/b", "-x", ".hidden", "a b"] {
            assert!(validate_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn list_is_sorted_and_skips_invalid_entries() {
        let data = tempfile::tempdir().unwrap();
        assert!(list(&data.path().join("missing")).unwrap().is_empty());
        assert!(list(data.path()).unwrap().is_empty());
        for name in ["zeta", "mat1", "Bm2"] {
            create(data.path(), name).unwrap();
        }
        let vaults = data.path().join("vaults");
        std::fs::create_dir_all(vaults.join("sin-db")).unwrap();
        std::fs::create_dir_all(vaults.join("bad name")).unwrap();
        std::fs::write(vaults.join("bad name").join(DB_FILE), b"").unwrap();
        std::fs::write(vaults.join("archivo"), b"").unwrap();
        assert_eq!(list(data.path()).unwrap(), vec!["Bm2", "mat1", "zeta"]);
    }
}
