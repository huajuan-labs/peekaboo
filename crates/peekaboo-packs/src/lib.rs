//! Optional AI pack lifecycle for Peekaboo (M4-04).
//!
//! Packs are separate executables, never linked into `peekaboo-core`, the GUI or the
//! main CLI image pipeline. This crate provides:
//!
//! * [`manifest`] — validated JSON pack declarations (HTTPS URL + SHA-256).
//! * [`store`] — offline listing, on-demand download, digest verification and removal.
//! * [`fetch`] — OS `curl` / PowerShell downloader, no network crate, no telemetry.
//! * [`supervisor`] — line-delimited JSON sidecar supervisor with idle shutdown.
//! * [`quarantine`] — persistent crash-loop quarantine (three crashes in five minutes).
//!
//! The core viewer works fully offline with no packs installed, and no pack is
//! downloaded or started unless a caller explicitly requests it.

pub mod fetch;
pub mod manifest;
pub mod quarantine;
pub mod store;
pub mod supervisor;

pub use fetch::{Fetcher, HttpFetcher, OfflineFetcher, sha256_file};
pub use manifest::{
    PLATFORMS, PackManifest, PackSpec, Platform, validate_executable_filename, validate_name,
    validate_sha256, validate_url,
};
pub use quarantine::{
    CRASH_THRESHOLD, CRASH_WINDOW_SECS, CrashOutcome, QUARANTINE_DIR, QuarantineRecord,
    QuarantineStore,
};
pub use store::{InstallResult, PackStatus, PackStore, ResolvedPack};
pub use supervisor::PackSupervisor;
