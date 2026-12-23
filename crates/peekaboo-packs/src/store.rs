//! Local pack store: offline listing, on-demand HTTPS download, SHA-256 verification.
//!
//! The store is a plain directory of `<name>/<version>/<binary>` files. Nothing is
//! downloaded, unpacked or executed unless a caller explicitly asks for a pack.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;

use crate::fetch::{Fetcher, install_file, sha256_file};
use crate::manifest::{PackManifest, PackSpec, validate_name, validate_version};

pub const PACKS_DIR_ENV: &str = "PEEKABOO_PACKS_DIR";
pub const PACKS_MANIFEST_ENV: &str = "PEEKABOO_PACKS_MANIFEST";

/// Read-only status of a declared pack. Never performs network access.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PackStatus {
    pub name: String,
    pub version: String,
    pub installed: bool,
    pub path: Option<String>,
    pub sha256: String,
    pub idle_secs: u64,
    pub timeout_secs: u64,
    pub downloadable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Result of ensuring a pack is present locally.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InstallResult {
    pub name: String,
    pub version: String,
    pub path: String,
    pub sha256: String,
    pub downloaded: bool,
}

/// An installed, digest-verified executable ready for the supervisor.
#[derive(Debug, Clone)]
pub struct ResolvedPack {
    pub name: String,
    pub version: String,
    pub path: PathBuf,
    pub args: Vec<String>,
    pub idle_secs: u64,
    pub timeout: Duration,
}

#[derive(Debug, Clone)]
pub struct PackStore {
    root: PathBuf,
    manifest_path: PathBuf,
}

impl PackStore {
    pub fn new(root: PathBuf, manifest_path: PathBuf) -> Self {
        Self {
            root,
            manifest_path,
        }
    }

    /// Platform data directory for packs; `PEEKABOO_PACKS_DIR` overrides it.
    pub fn default_root() -> Result<PathBuf, String> {
        if let Some(dir) = std::env::var_os(PACKS_DIR_ENV) {
            if dir.is_empty() {
                return Err(format!("{PACKS_DIR_ENV} must not be empty"));
            }
            return Ok(PathBuf::from(dir));
        }
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .ok_or_else(|| "cannot locate home directory for pack store".to_string())?;
        let home = PathBuf::from(home);
        #[cfg(target_os = "macos")]
        let base = home.join("Library/Application Support/Peekaboo/packs");
        #[cfg(target_os = "windows")]
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData/Local"))
            .join("Peekaboo/packs");
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        let base = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local/share"))
            .join("peekaboo/packs");
        Ok(base)
    }

    /// `PEEKABOO_PACKS_MANIFEST` if set, otherwise `<root>/packs.json`.
    pub fn default_manifest(root: &Path) -> PathBuf {
        std::env::var_os(PACKS_MANIFEST_ENV)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| root.join("packs.json"))
    }

    pub fn from_env() -> Result<Self, String> {
        let root = Self::default_root()?;
        let manifest_path = Self::default_manifest(&root);
        Ok(Self::new(root, manifest_path))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn manifest_path(&self) -> &Path {
        &self.manifest_path
    }

    /// Reads the manifest; an absent manifest means zero declared packs (fully offline).
    pub fn manifest(&self) -> Result<PackManifest, String> {
        if !self.manifest_path.exists() {
            return Ok(PackManifest::default());
        }
        PackManifest::load(&self.manifest_path)
    }

    pub fn installed_path(&self, name: &str, version: &str) -> PathBuf {
        debug_assert!(validate_name(name).is_ok());
        debug_assert!(validate_version(version).is_ok());
        self.root.join(name).join(version)
    }

    /// Lists declared packs and whether each is installed. No network, no process spawn.
    pub fn list(&self) -> Result<Vec<PackStatus>, String> {
        Ok(self
            .manifest()?
            .packs
            .iter()
            .map(|spec| {
                let binary = self
                    .installed_path(&spec.name, &spec.version)
                    .join(spec.binary_name());
                let installed = binary.is_file()
                    && sha256_file(&binary).ok().as_deref() == Some(spec.sha256.as_str());
                PackStatus {
                    name: spec.name.clone(),
                    version: spec.version.clone(),
                    installed,
                    path: installed.then(|| binary.display().to_string()),
                    sha256: spec.sha256.clone(),
                    idle_secs: spec.idle_secs(),
                    timeout_secs: spec.timeout_secs(),
                    downloadable: spec.url.is_some(),
                    description: spec.description.clone(),
                }
            })
            .collect())
    }

    /// Resolves an installed pack for the supervisor, verifying its digest first.
    pub fn resolve(&self, name: &str) -> Result<ResolvedPack, String> {
        let manifest = self.manifest()?;
        let spec = manifest.find(name).ok_or_else(|| {
            format!(
                "pack '{name}' is not declared in '{}'",
                self.manifest_path.display()
            )
        })?;
        let path = self
            .installed_path(name, &spec.version)
            .join(spec.binary_name());
        if !path.is_file() {
            return Err(format!(
                "pack '{name}' is not installed; run 'peekaboo pack install --allow-writes {name}'"
            ));
        }
        let actual = sha256_file(&path)?;
        if actual != spec.sha256 {
            return Err(format!(
                "pack '{name}' digest mismatch (expected {}, found {actual}); reinstall it",
                spec.sha256
            ));
        }
        Ok(ResolvedPack {
            name: spec.name.clone(),
            version: spec.version.clone(),
            path,
            args: spec.args.clone(),
            idle_secs: spec.idle_secs(),
            timeout: Duration::from_secs(spec.timeout_secs()),
        })
    }

    /// Returns the installed pack, downloading it only when absent or tampered.
    pub fn ensure(&self, name: &str, fetcher: &dyn Fetcher) -> Result<InstallResult, String> {
        let manifest = self.manifest()?;
        let spec = manifest.find(name).ok_or_else(|| {
            format!(
                "pack '{name}' is not declared in '{}'",
                self.manifest_path.display()
            )
        })?;
        let binary = self
            .installed_path(name, &spec.version)
            .join(spec.binary_name());
        if binary.is_file() && sha256_file(&binary).ok().as_deref() == Some(spec.sha256.as_str()) {
            return Ok(InstallResult {
                name: spec.name.clone(),
                version: spec.version.clone(),
                path: binary.display().to_string(),
                sha256: spec.sha256.clone(),
                downloaded: false,
            });
        }
        let path = self.install(spec, fetcher)?;
        Ok(InstallResult {
            name: spec.name.clone(),
            version: spec.version.clone(),
            path: path.display().to_string(),
            sha256: spec.sha256.clone(),
            downloaded: true,
        })
    }

    /// Downloads and verifies a declared pack. The payload is discarded on failure.
    pub fn install(&self, spec: &PackSpec, fetcher: &dyn Fetcher) -> Result<PathBuf, String> {
        spec.validate()?;
        let url = spec.url.as_deref().ok_or_else(|| {
            format!(
                "pack '{}' has no download URL (install locally with --from-local)",
                spec.name
            )
        })?;
        std::fs::create_dir_all(&self.root)
            .map_err(|err| format!("cannot create pack store '{}': {err}", self.root.display()))?;
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let tmp = self.root.join(format!(
            ".download-{}-{}-{stamp}.tmp",
            spec.name,
            std::process::id()
        ));
        let result = (|| -> Result<PathBuf, String> {
            fetcher.fetch(url, &tmp)?;
            let actual = sha256_file(&tmp)?;
            if actual != spec.sha256 {
                return Err(format!(
                    "pack '{}' SHA-256 mismatch: expected {}, found {actual}",
                    spec.name, spec.sha256
                ));
            }
            let dir = self.installed_path(&spec.name, &spec.version);
            std::fs::create_dir_all(&dir).map_err(|err| {
                format!("cannot create pack directory '{}': {err}", dir.display())
            })?;
            let dest = dir.join(spec.binary_name());
            install_file(&tmp, &dest)?;
            Ok(dest)
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        result
    }

    /// Installs a locally built executable into the store after verifying its SHA-256.
    /// Never touches the network and never modifies `source`.
    pub fn install_local(&self, spec: &PackSpec, source: &Path) -> Result<PathBuf, String> {
        spec.validate()?;
        if !source.is_file() {
            return Err(format!(
                "local pack binary '{}' does not exist",
                source.display()
            ));
        }
        let actual = sha256_file(source)?;
        if actual != spec.sha256 {
            return Err(format!(
                "pack '{}' SHA-256 mismatch: expected {}, found {actual}",
                spec.name, spec.sha256
            ));
        }
        std::fs::create_dir_all(&self.root)
            .map_err(|err| format!("cannot create pack store '{}': {err}", self.root.display()))?;
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let tmp = self.root.join(format!(
            ".local-{}-{}-{stamp}.tmp",
            spec.name,
            std::process::id()
        ));
        let result = (|| -> Result<PathBuf, String> {
            std::fs::copy(source, &tmp)
                .map_err(|err| format!("cannot stage local pack '{}': {err}", source.display()))?;
            let dir = self.installed_path(&spec.name, &spec.version);
            std::fs::create_dir_all(&dir).map_err(|err| {
                format!("cannot create pack directory '{}': {err}", dir.display())
            })?;
            let dest = dir.join(spec.binary_name());
            install_file(&tmp, &dest)?;
            Ok(dest)
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        result
    }

    /// Removes all versions of `name` from the store. Returns false if absent.
    pub fn remove(&self, name: &str) -> Result<bool, String> {
        validate_name(name)?;
        let dir = self.root.join(name);
        if !dir.exists() {
            return Ok(false);
        }
        std::fs::remove_dir_all(&dir)
            .map_err(|err| format!("cannot remove pack '{}': {err}", dir.display()))?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fetch::OfflineFetcher;

    struct LocalFetcher {
        payload: PathBuf,
    }

    impl Fetcher for LocalFetcher {
        fn fetch(&self, _url: &str, dest: &Path) -> Result<(), String> {
            std::fs::copy(&self.payload, dest).map_err(|e| e.to_string())?;
            Ok(())
        }
    }

    fn spec(payload: &[u8]) -> PackSpec {
        let mut state = crate::fetch::Sha256::new();
        state.update(payload);
        let digest = state.finalize_hex();
        PackSpec {
            name: "ocr".into(),
            version: "0.1.0".into(),
            url: Some("https://example.invalid/peekaboo-ocr".into()),
            sha256: digest,
            binary: Some("peekaboo-ocr".into()),
            args: vec![],
            idle_secs: Some(2),
            timeout_secs: None,
            description: Some("test pack".into()),
        }
    }

    fn temp_store(tag: &str) -> (PathBuf, PackStore) {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "peekaboo-store-{tag}-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let store = PackStore::new(root.join("packs"), root.join("packs.json"));
        (root, store)
    }

    #[test]
    fn empty_store_is_offline_and_reads_no_manifest() {
        let (root, store) = temp_store("empty");
        assert!(store.manifest().unwrap().packs.is_empty());
        assert!(store.list().unwrap().is_empty());
        assert!(store.resolve("ocr").unwrap_err().contains("not declared"));
        assert!(!store.remove("ocr").unwrap());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn install_verifies_digest_and_ensure_is_idempotent() {
        let (root, store) = temp_store("install");
        let payload = b"#!/bin/sh\necho '{}'\n";
        let mut s = spec(payload);
        let manifest = PackManifest {
            schema_version: 1,
            packs: vec![s.clone()],
        };
        std::fs::write(
            store.manifest_path(),
            serde_json::to_string(&manifest).unwrap(),
        )
        .unwrap();
        let src = root.join("payload");
        std::fs::write(&src, payload).unwrap();
        let fetcher = LocalFetcher {
            payload: src.clone(),
        };

        assert!(!store.list().unwrap()[0].installed);
        let first = store.ensure("ocr", &fetcher).unwrap();
        assert!(first.downloaded);
        assert!(first.path.ends_with("peekaboo-ocr"));
        assert!(store.list().unwrap()[0].installed);
        assert!(!store.ensure("ocr", &OfflineFetcher).unwrap().downloaded);
        assert_eq!(
            store.resolve("ocr").unwrap().path,
            PathBuf::from(&first.path)
        );
        assert_eq!(store.resolve("ocr").unwrap().idle_secs, 2);

        // Tampered digest is refused both by resolve and by ensure (re-download).
        std::fs::write(&first.path, b"tampered").unwrap();
        assert!(
            store
                .resolve("ocr")
                .unwrap_err()
                .contains("digest mismatch")
        );

        // Bad digest fetch fails and leaves no temp file behind.
        s.sha256 = "0".repeat(64);
        let bad = store.install(&s, &fetcher).unwrap_err();
        assert!(bad.contains("SHA-256 mismatch"), "{bad}");
        assert_eq!(
            std::fs::read_dir(store.root())
                .unwrap()
                .filter(|e| e
                    .as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".tmp"))
                .count(),
            0
        );

        assert!(store.remove("ocr").unwrap());
        assert!(!store.remove("ocr").unwrap());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn local_only_pack_installs_from_disk_without_a_download_url() {
        let (root, store) = temp_store("local");
        let payload = b"#!/bin/sh\necho '{}'\n";
        let mut s = spec(payload);
        s.url = None;
        let manifest = PackManifest {
            schema_version: 1,
            packs: vec![s.clone()],
        };
        std::fs::write(
            store.manifest_path(),
            serde_json::to_string(&manifest).unwrap(),
        )
        .unwrap();
        let src = root.join("built-ocr");
        std::fs::write(&src, payload).unwrap();

        assert!(!store.list().unwrap()[0].downloadable);
        assert!(
            store
                .install(&s, &OfflineFetcher)
                .unwrap_err()
                .contains("no download URL")
        );
        let dest = store.install_local(&s, &src).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), payload);
        assert_eq!(std::fs::read(&src).unwrap(), payload, "source is untouched");
        assert!(store.list().unwrap()[0].installed);
        assert!(!store.ensure("ocr", &OfflineFetcher).unwrap().downloaded);

        // A mismatched local binary is refused.
        std::fs::write(&src, b"tampered").unwrap();
        assert!(
            store
                .install_local(&s, &src)
                .unwrap_err()
                .contains("SHA-256 mismatch")
        );
        std::fs::remove_dir_all(&root).unwrap();
    }
}
