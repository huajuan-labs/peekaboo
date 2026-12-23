//! `peekaboo pack` — opt-in lifecycle for optional AI sidecar packs.
//!
//! List is read-only and offline. Install / remove require `--allow-writes`;
//! `run` only downloads a missing pack when `--allow-download` is passed.

use std::error::Error;
use std::path::PathBuf;

use clap::Subcommand;
use peekaboo_packs::{HttpFetcher, PackStore, PackSupervisor};
use serde_json::{Value, json};

use crate::{CliError, emit};

#[derive(Debug, Subcommand)]
pub enum PackCommand {
    /// List declared packs and their local install status (offline, no downloads).
    List {
        /// Override the pack manifest path
        #[arg(long)]
        manifest: Option<PathBuf>,
    },
    /// Download and verify a declared pack into the local pack store.
    Install {
        name: String,
        /// Override the pack manifest path
        #[arg(long)]
        manifest: Option<PathBuf>,
        /// Explicit opt-in: write to the pack store and download the payload
        #[arg(long)]
        allow_writes: bool,
        /// Install a locally built executable instead of downloading (verified against sha256)
        #[arg(long)]
        from_local: Option<PathBuf>,
    },
    /// Send one line-delimited JSON request to an installed pack sidecar.
    Run {
        name: String,
        /// Request payload as a JSON object
        #[arg(long)]
        request: String,
        /// Override the pack manifest path
        #[arg(long)]
        manifest: Option<PathBuf>,
        /// Explicit opt-in: download the pack on demand when it is not installed
        #[arg(long)]
        allow_download: bool,
    },
    /// Remove an installed pack from the local store.
    Remove {
        name: String,
        /// Override the pack manifest path
        #[arg(long)]
        manifest: Option<PathBuf>,
        /// Explicit opt-in: delete pack files
        #[arg(long)]
        allow_writes: bool,
    },
}

fn open_store(manifest: Option<PathBuf>) -> Result<PackStore, Box<dyn Error>> {
    let root = PackStore::default_root().map_err(|err| CliError::boxed("io_error", err))?;
    let manifest = manifest.unwrap_or_else(|| PackStore::default_manifest(&root));
    Ok(PackStore::new(root, manifest))
}

fn declared(store: &PackStore, name: &str) -> Result<(), Box<dyn Error>> {
    let manifest = store
        .manifest()
        .map_err(|err| CliError::boxed("invalid_argument", err))?;
    if manifest.find(name).is_none() {
        return Err(CliError::boxed(
            "pack_not_found",
            format!(
                "pack '{name}' is not declared in '{}'",
                store.manifest_path().display()
            ),
        ));
    }
    Ok(())
}

pub fn run_pack(command: PackCommand, compact: bool) -> Result<(), Box<dyn Error>> {
    match command {
        PackCommand::List { manifest } => {
            let store = open_store(manifest)?;
            let packs = store
                .list()
                .map_err(|err| CliError::boxed("invalid_argument", err))?;
            emit(
                &json!({
                    "root": store.root().display().to_string(),
                    "manifest": store.manifest_path().display().to_string(),
                    "packs": packs
                }),
                !compact,
            );
        }
        PackCommand::Install {
            name,
            manifest,
            allow_writes,
            from_local,
        } => {
            if !allow_writes {
                return Err(CliError::boxed(
                    "write_denied",
                    "installing a pack requires --allow-writes",
                ));
            }
            let store = open_store(manifest)?;
            let manifest = store
                .manifest()
                .map_err(|err| CliError::boxed("invalid_argument", err))?;
            let spec = manifest.find(&name).ok_or_else(|| {
                CliError::boxed(
                    "pack_not_found",
                    format!(
                        "pack '{name}' is not declared in '{}'",
                        store.manifest_path().display()
                    ),
                )
            })?;
            let result = if let Some(local) = from_local {
                let path = store
                    .install_local(spec, &local)
                    .map_err(|err| CliError::boxed("invalid_argument", err))?;
                json!({
                    "name": spec.name,
                    "version": spec.version,
                    "path": path.display().to_string(),
                    "sha256": spec.sha256,
                    "downloaded": false,
                    "source": local.display().to_string()
                })
            } else {
                let installed = store
                    .ensure(&name, &HttpFetcher)
                    .map_err(|err| CliError::boxed("pack_download_error", err))?;
                serde_json::to_value(installed)?
            };
            emit(&result, !compact);
        }
        PackCommand::Run {
            name,
            request,
            manifest,
            allow_download,
        } => {
            let request: Value = serde_json::from_str(&request).map_err(|err| {
                CliError::boxed(
                    "invalid_argument",
                    format!("--request must be a JSON object: {err}"),
                )
            })?;
            if !request.is_object() {
                return Err(CliError::boxed(
                    "invalid_argument",
                    "--request must be a JSON object",
                ));
            }
            let store = open_store(manifest)?;
            declared(&store, &name)?;
            let downloaded = if allow_download {
                store
                    .ensure(&name, &HttpFetcher)
                    .map_err(|err| CliError::boxed("pack_download_error", err))?
                    .downloaded
            } else {
                false
            };
            let resolved = store.resolve(&name).map_err(|err| {
                let code = if err.contains("not installed") || err.contains("digest mismatch") {
                    "pack_missing"
                } else {
                    "pack_download_error"
                };
                CliError::boxed(code, err)
            })?;
            let supervisor = PackSupervisor::new();
            let response = supervisor
                .call(&resolved, &request)
                .map_err(|err| CliError::boxed("pack_error", err))?;
            emit(
                &json!({
                    "pack": name,
                    "version": resolved.version,
                    "downloaded": downloaded,
                    "response": response
                }),
                !compact,
            );
        }
        PackCommand::Remove {
            name,
            manifest,
            allow_writes,
        } => {
            if !allow_writes {
                return Err(CliError::boxed(
                    "write_denied",
                    "removing a pack requires --allow-writes",
                ));
            }
            let store = open_store(manifest)?;
            peekaboo_packs::validate_name(&name)
                .map_err(|err| CliError::boxed("invalid_argument", err))?;
            let removed = store
                .remove(&name)
                .map_err(|err| CliError::boxed("io_error", err))?;
            emit(&json!({ "name": name, "removed": removed }), !compact);
        }
    }
    Ok(())
}
