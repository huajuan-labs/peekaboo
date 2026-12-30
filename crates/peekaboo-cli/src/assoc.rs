//! Inspectable, reversible per-user file associations.
//!
//! The install path only writes a per-user ProgID under `HKCU\Software\Classes` and
//! `OpenWithProgids` values for formats this build can actually decode. It never writes a
//! default handler, never touches install-time state, and every write is previewable and
//! removable. `associate.ps1` is a thin wrapper around `peekaboo assoc install`.

#![cfg_attr(not(windows), allow(dead_code))]

use std::collections::BTreeSet;
use std::error::Error;
use std::path::Path;

use clap::Subcommand;
use peekaboo_core::formats::{format_capabilities, pack_for_format, pack_unavailable_reason};
use peekaboo_packs::store::PackStore;
use serde::Serialize;

use crate::CliError;

pub const PROG_ID: &str = "Peekaboo.Image";
pub const PROG_DESCRIPTION: &str = "Peekaboo Image";
const DEFAULT_CLASSES_ROOT: &str = r"HKCU\Software\Classes";
const PACK_ENV: &str = "PEEKABOO_ASSOC_REG_ROOT";

#[derive(Subcommand, Debug)]
pub enum AssocCommand {
    /// Inspect per-user association registration as JSON (read-only)
    Status {
        /// Pretty-print JSON output
        #[arg(long)]
        pretty: bool,
    },
    /// Preview or apply opt-in per-user registration (dry-run by default)
    Install {
        /// Explicit opt-in: write the registration instead of previewing it
        #[arg(long)]
        allow_writes: bool,
        /// Force a dry-run preview (cannot be combined with --allow-writes)
        #[arg(long)]
        dry_run: bool,
        /// Pretty-print JSON output
        #[arg(long)]
        pretty: bool,
    },
    /// Preview or remove exactly the registration written by `install`
    Remove {
        /// Explicit opt-in: delete the registration instead of previewing it
        #[arg(long)]
        allow_writes: bool,
        /// Force a dry-run preview (cannot be combined with --allow-writes)
        #[arg(long)]
        dry_run: bool,
        /// Pretty-print JSON output
        #[arg(long)]
        pretty: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct AssocFormat {
    format: &'static str,
    extensions: Vec<String>,
    decoder: &'static str,
    available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pack: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    associated: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct SkippedFormat {
    format: &'static str,
    extensions: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pack: Option<&'static str>,
    reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct AssocEntry {
    extension: String,
    registered: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct Change {
    action: &'static str,
    key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<String>,
}

#[derive(Serialize)]
struct StatusOutput {
    platform: &'static str,
    supported: bool,
    prog_id: &'static str,
    registered: bool,
    command: Option<String>,
    expected_command: Option<String>,
    launch_command_ok: bool,
    formats: Vec<AssocFormat>,
    associations: Vec<AssocEntry>,
}

#[derive(Serialize)]
struct ChangeOutput {
    platform: &'static str,
    action: &'static str,
    dry_run: bool,
    prog_id: &'static str,
    command: String,
    formats: Vec<AssocFormat>,
    skipped: Vec<SkippedFormat>,
    extensions: Vec<String>,
    changes: Vec<Change>,
    applied: bool,
    note: &'static str,
}

fn installed_packs() -> Vec<String> {
    let Ok(store) = PackStore::from_env() else {
        return Vec::new();
    };
    let Ok(list) = store.list() else {
        return Vec::new();
    };
    list.into_iter()
        .filter(|pack| pack.available)
        .map(|pack| pack.name)
        .collect()
}

fn dotted_extensions(extensions: &[&str]) -> Vec<String> {
    extensions.iter().map(|ext| format!(".{ext}")).collect()
}

/// Formats this build can decode right now, plus skipped optional families and their reason.
fn select_formats(installed: &[String]) -> (Vec<AssocFormat>, Vec<SkippedFormat>) {
    let mut available = Vec::new();
    let mut skipped = Vec::new();
    for capability in format_capabilities() {
        let extensions = dotted_extensions(capability.extensions);
        if capability.available {
            available.push(AssocFormat {
                format: capability.format,
                extensions,
                decoder: capability.decoder,
                available: true,
                pack: None,
                associated: None,
                reason: None,
            });
            continue;
        }
        let pack = pack_for_format(capability.format);
        let installed_ok = pack.is_some_and(|name| installed.iter().any(|p| p == name));
        if installed_ok {
            available.push(AssocFormat {
                format: capability.format,
                extensions,
                decoder: capability.decoder,
                available: true,
                pack,
                associated: None,
                reason: None,
            });
        } else {
            let reason = pack_unavailable_reason(capability.format);
            skipped.push(SkippedFormat {
                format: capability.format,
                extensions,
                pack,
                reason,
            });
        }
    }
    (available, skipped)
}

fn all_known_extensions() -> Vec<String> {
    let mut set = BTreeSet::new();
    for capability in format_capabilities() {
        for ext in capability.extensions {
            set.insert(format!(".{ext}"));
        }
    }
    set.into_iter().collect()
}

fn launch_command(exe: &Path) -> String {
    format!("\"{}\" view \"%1\"", exe.display())
}

fn classes_root() -> String {
    std::env::var(PACK_ENV)
        .ok()
        .map(|s| s.trim().trim_end_matches('\\').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_CLASSES_ROOT.to_string())
}

fn current_command() -> Result<String, Box<dyn Error>> {
    let exe = std::env::current_exe()?;
    Ok(launch_command(&exe))
}

fn resolve_dry_run(allow_writes: bool, dry_run: bool) -> Result<bool, Box<dyn Error>> {
    if allow_writes && dry_run {
        return Err(CliError::boxed(
            "invalid_argument",
            "--allow-writes and --dry-run cannot be combined",
        ));
    }
    Ok(!allow_writes)
}

pub fn run_assoc(action: AssocCommand, compact: bool) -> Result<(), Box<dyn Error>> {
    #[cfg(windows)]
    {
        run_assoc_windows(action, compact)
    }
    #[cfg(not(windows))]
    {
        run_assoc_other(action, compact)
    }
}

#[cfg(not(windows))]
fn run_assoc_other(action: AssocCommand, compact: bool) -> Result<(), Box<dyn Error>> {
    match action {
        AssocCommand::Status { pretty } => {
            let installed = installed_packs();
            let (available, _) = select_formats(&installed);
            let formats = format_capabilities()
                .into_iter()
                .map(|capability| {
                    let available_here = available.iter().any(|f| f.format == capability.format);
                    let pack = pack_for_format(capability.format);
                    let reason = if available_here {
                        None
                    } else {
                        Some(pack_unavailable_reason(capability.format))
                    };
                    AssocFormat {
                        format: capability.format,
                        extensions: dotted_extensions(capability.extensions),
                        decoder: capability.decoder,
                        available: available_here,
                        pack,
                        associated: Some(false),
                        reason,
                    }
                })
                .collect();
            crate::emit(
                &StatusOutput {
                    platform: std::env::consts::OS,
                    supported: false,
                    prog_id: PROG_ID,
                    registered: false,
                    command: None,
                    expected_command: None,
                    launch_command_ok: false,
                    formats,
                    associations: Vec::new(),
                },
                pretty && !compact,
            );
            Ok(())
        }
        AssocCommand::Install { .. } | AssocCommand::Remove { .. } => Err(CliError::boxed(
            "unsupported_platform",
            format!(
                "per-user association writes are implemented for Windows; use the OS settings/default-apps UI on {}",
                std::env::consts::OS
            ),
        )),
    }
}

#[cfg(windows)]
fn run_assoc_windows(action: AssocCommand, compact: bool) -> Result<(), Box<dyn Error>> {
    match action {
        AssocCommand::Status { pretty } => {
            let status = windows_status()?;
            crate::emit(&status, pretty && !compact);
            Ok(())
        }
        AssocCommand::Install {
            allow_writes,
            dry_run,
            pretty,
        } => {
            let dry_run = resolve_dry_run(allow_writes, dry_run)?;
            let out = windows_change("install", dry_run)?;
            crate::emit(&out, pretty && !compact);
            Ok(())
        }
        AssocCommand::Remove {
            allow_writes,
            dry_run,
            pretty,
        } => {
            let dry_run = resolve_dry_run(allow_writes, dry_run)?;
            let out = windows_change("remove", dry_run)?;
            crate::emit(&out, pretty && !compact);
            Ok(())
        }
    }
}

#[cfg(windows)]
fn windows_status() -> Result<StatusOutput, Box<dyn Error>> {
    let root = classes_root();
    let exe = std::env::current_exe()?;
    let expected = launch_command(&exe);
    let prog_root = format!(r"{root}\{PROG_ID}");
    let command_key = format!(r"{prog_root}\shell\open\command");
    let registered = reg_key_exists(&prog_root).map_err(|e| CliError::boxed("error", e))?;
    let command = reg_query_value(&command_key, None).map_err(|e| CliError::boxed("error", e))?;
    let launch_command_ok = command.as_deref() == Some(expected.as_str());
    let installed = installed_packs();
    let (available, _) = select_formats(&installed);
    let mut all_formats = Vec::new();
    let mut associations = Vec::new();
    for capability in format_capabilities() {
        let extensions = dotted_extensions(capability.extensions);
        let available_here = available.iter().any(|f| f.format == capability.format);
        let pack = pack_for_format(capability.format);
        let mut all_registered = !extensions.is_empty();
        for extension in &extensions {
            let key = format!(r"{root}\{extension}\OpenWithProgids");
            let is_registered =
                reg_value_exists(&key, PROG_ID).map_err(|e| CliError::boxed("error", e))?;
            all_registered &= is_registered;
            if is_registered || available_here {
                associations.push(AssocEntry {
                    extension: extension.clone(),
                    registered: is_registered,
                });
            }
        }
        let reason = if available_here {
            None
        } else {
            Some(pack_unavailable_reason(capability.format))
        };
        all_formats.push(AssocFormat {
            format: capability.format,
            extensions,
            decoder: capability.decoder,
            available: available_here,
            pack,
            associated: Some(all_registered),
            reason,
        });
    }
    Ok(StatusOutput {
        platform: std::env::consts::OS,
        supported: true,
        prog_id: PROG_ID,
        registered,
        command,
        expected_command: Some(expected),
        launch_command_ok,
        formats: all_formats,
        associations,
    })
}

#[cfg(windows)]
fn windows_change(action: &'static str, dry_run: bool) -> Result<ChangeOutput, Box<dyn Error>> {
    let root = classes_root();
    let expected = current_command()?;
    let installed = installed_packs();
    let (available, skipped) = select_formats(&installed);
    let mut extensions = Vec::new();
    for format in &available {
        extensions.extend(format.extensions.iter().cloned());
    }
    extensions.sort();
    extensions.dedup();

    let changes = if action == "install" {
        plan_install(&root, &expected, &available)?
    } else {
        plan_remove(&root)?
    };
    if !dry_run {
        for change in &changes {
            apply_change(change)?;
        }
    }
    Ok(ChangeOutput {
        platform: std::env::consts::OS,
        action,
        dry_run,
        prog_id: PROG_ID,
        command: expected,
        formats: available,
        skipped,
        extensions,
        changes,
        applied: !dry_run,
        note: if dry_run {
            "dry run: nothing written; re-run with --allow-writes to apply"
        } else {
            "applied to the per-user registry; no default handler was written"
        },
    })
}

#[cfg(windows)]
fn plan_install(
    root: &str,
    command: &str,
    formats: &[AssocFormat],
) -> Result<Vec<Change>, Box<dyn Error>> {
    let mut changes = Vec::new();
    let prog_root = format!(r"{root}\{PROG_ID}");
    let current_desc =
        reg_query_value(&prog_root, None).map_err(|e| CliError::boxed("error", e))?;
    if current_desc.as_deref() != Some(PROG_DESCRIPTION) {
        changes.push(Change {
            action: "write",
            key: prog_root.clone(),
            value: None,
            data: Some(PROG_DESCRIPTION.to_string()),
        });
    }
    let command_key = format!(r"{prog_root}\shell\open\command");
    let current_command =
        reg_query_value(&command_key, None).map_err(|e| CliError::boxed("error", e))?;
    if current_command.as_deref() != Some(command) {
        changes.push(Change {
            action: "write",
            key: command_key,
            value: None,
            data: Some(command.to_string()),
        });
    }
    let mut exts: Vec<String> = formats
        .iter()
        .flat_map(|format| format.extensions.iter().cloned())
        .collect();
    exts.sort();
    exts.dedup();
    for extension in exts {
        let key = format!(r"{root}\{extension}\OpenWithProgids");
        if !reg_value_exists(&key, PROG_ID).map_err(|e| CliError::boxed("error", e))? {
            changes.push(Change {
                action: "write",
                key,
                value: Some(PROG_ID.to_string()),
                data: Some(String::new()),
            });
        }
    }
    Ok(changes)
}

#[cfg(windows)]
fn plan_remove(root: &str) -> Result<Vec<Change>, Box<dyn Error>> {
    let mut changes = Vec::new();
    let prog_root = format!(r"{root}\{PROG_ID}");
    if reg_key_exists(&prog_root).map_err(|e| CliError::boxed("error", e))? {
        changes.push(Change {
            action: "delete_key",
            key: prog_root,
            value: None,
            data: None,
        });
    }
    for extension in all_known_extensions() {
        let key = format!(r"{root}\{extension}\OpenWithProgids");
        let Some(tree) = reg_tree(&key).map_err(|e| CliError::boxed("error", e))? else {
            continue;
        };
        let has_ours = tree
            .values
            .iter()
            .any(|value| value.eq_ignore_ascii_case(PROG_ID));
        if !has_ours {
            continue;
        }
        changes.push(Change {
            action: "delete_value",
            key: key.clone(),
            value: Some(PROG_ID.to_string()),
            data: None,
        });
        let remaining_values = tree
            .values
            .iter()
            .filter(|value| !value.eq_ignore_ascii_case(PROG_ID))
            .count();
        if remaining_values == 0 && tree.subkeys.is_empty() {
            changes.push(Change {
                action: "delete_key",
                key: key.clone(),
                value: None,
                data: None,
            });
            let ext_key = format!(r"{root}\{extension}");
            if let Some(ext_tree) = reg_tree(&ext_key).map_err(|e| CliError::boxed("error", e))?
                && ext_tree.values.is_empty()
                && ext_tree.subkeys.len() == 1
                && ext_tree.subkeys[0]
                    .rsplit('\\')
                    .next()
                    .is_some_and(|name| name.eq_ignore_ascii_case("OpenWithProgids"))
            {
                changes.push(Change {
                    action: "delete_key",
                    key: ext_key,
                    value: None,
                    data: None,
                });
            }
        }
    }
    Ok(changes)
}

#[cfg(windows)]
fn apply_change(change: &Change) -> Result<(), Box<dyn Error>> {
    match change.action {
        "write" => {
            let mut args = vec!["add".to_string(), change.key.clone()];
            match &change.value {
                Some(value) => args.extend(["/v".to_string(), value.clone()]),
                None => args.push("/ve".to_string()),
            }
            args.extend(["/t".to_string(), "REG_SZ".to_string(), "/d".to_string()]);
            args.push(change.data.clone().unwrap_or_default());
            args.push("/f".to_string());
            reg_run(&args)?;
        }
        "delete_value" => {
            let value = change.value.clone().unwrap_or_default();
            reg_run(&[
                "delete".to_string(),
                change.key.clone(),
                "/v".to_string(),
                value,
                "/f".to_string(),
            ])?;
        }
        "delete_key" => {
            reg_run(&["delete".to_string(), change.key.clone(), "/f".to_string()])?;
        }
        other => return Err(format!("unknown association change action '{other}'").into()),
    }
    Ok(())
}

#[cfg(windows)]
fn reg_run(args: &[String]) -> Result<String, String> {
    let output = std::process::Command::new("reg.exe")
        .args(args)
        .output()
        .map_err(|e| format!("failed to run reg.exe: {e}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    if output.status.success() {
        Ok(stdout)
    } else {
        Err(format!(
            "reg.exe {} failed: {}",
            args.first().map(String::as_str).unwrap_or("?"),
            stderr.trim()
        ))
    }
}

#[cfg(windows)]
fn reg_key_exists(key: &str) -> Result<bool, String> {
    let output = std::process::Command::new("reg.exe")
        .args(["query", key])
        .output()
        .map_err(|e| format!("failed to run reg.exe: {e}"))?;
    Ok(output.status.success())
}

#[cfg(windows)]
fn reg_value_exists(key: &str, value: &str) -> Result<bool, String> {
    Ok(reg_query_value(key, Some(value))?.is_some())
}

#[cfg(windows)]
fn reg_query_value(key: &str, value: Option<&str>) -> Result<Option<String>, String> {
    let mut cmd = std::process::Command::new("reg.exe");
    cmd.args(["query", key]);
    match value {
        Some(value) => {
            cmd.args(["/v", value]);
        }
        None => {
            cmd.arg("/ve");
        }
    }
    let output = cmd
        .output()
        .map_err(|e| format!("failed to run reg.exe: {e}"))?;
    if !output.status.success() {
        return Ok(None);
    }
    let text = String::from_utf8_lossy(&output.stdout);
    for line in text.lines() {
        let Some(idx) = line.find("REG_") else {
            continue;
        };
        let rest = &line[idx..];
        let after_type = rest
            .split_once(char::is_whitespace)
            .map(|(_, tail)| tail.trim_start())
            .unwrap_or("");
        return Ok(Some(after_type.to_string()));
    }
    Ok(None)
}

#[cfg(windows)]
#[derive(Debug)]
struct TreeInfo {
    values: Vec<String>,
    subkeys: Vec<String>,
}

#[cfg(windows)]
fn reg_tree(key: &str) -> Result<Option<TreeInfo>, String> {
    let output = std::process::Command::new("reg.exe")
        .args(["query", key, "/s"])
        .output()
        .map_err(|e| format!("failed to run reg.exe: {e}"))?;
    if !output.status.success() {
        return Ok(None);
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let (values, subkeys) = parse_reg_tree_output(&text, key);
    Ok(Some(TreeInfo { values, subkeys }))
}

#[cfg(any(windows, test))]
fn normalize_reg_path(path: &str) -> String {
    let path = path.trim().trim_end_matches('\\');
    let upper = path.to_ascii_uppercase();
    for (short, long) in [
        ("HKCU", "HKEY_CURRENT_USER"),
        ("HKLM", "HKEY_LOCAL_MACHINE"),
        ("HKCR", "HKEY_CLASSES_ROOT"),
        ("HKU", "HKEY_USERS"),
        ("HKCC", "HKEY_CURRENT_CONFIG"),
    ] {
        if upper == short {
            return long.to_string();
        }
        if let Some(rest) = path.strip_prefix(short)
            && let Some(rest) = rest.strip_prefix('\\')
        {
            return format!("{long}\\{rest}");
        }
    }
    path.to_string()
}

#[cfg(any(windows, test))]
fn parse_reg_tree_output(text: &str, query_key: &str) -> (Vec<String>, Vec<String>) {
    let expected = normalize_reg_path(query_key);
    let child_prefix = format!("{expected}\\");
    let mut values = Vec::new();
    let mut subkeys = Vec::new();
    let mut in_root_section = false;
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        if line.to_ascii_uppercase().starts_with("HKEY_") {
            let normalized = normalize_reg_path(line);
            in_root_section = normalized.eq_ignore_ascii_case(&expected);
            if normalized
                .get(..child_prefix.len())
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(&child_prefix))
                && !normalized[child_prefix.len()..].contains('\\')
            {
                subkeys.push(line.to_string());
            }
        } else if in_root_section && let Some(idx) = line.find("REG_") {
            let name = line[..idx].trim();
            values.push(name.to_string());
        }
    }
    (values, subkeys)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_command_uses_view_subcommand_with_quoted_percent_one() {
        let cmd = launch_command(Path::new(r"C:\Apps\Peekaboo\peekaboo.exe"));
        assert_eq!(cmd, r#""C:\Apps\Peekaboo\peekaboo.exe" view "%1""#);
    }

    #[test]
    fn select_formats_gates_optional_families_on_installed_packs() {
        let (available, skipped) = select_formats(&[]);
        let names: Vec<&str> = available.iter().map(|f| f.format).collect();
        assert_eq!(names, ["JPEG", "PNG"]);
        assert!(skipped.iter().any(|f| f.format == "HEIC"));
        assert!(skipped.iter().all(|f| f.reason.contains("not installed")));

        let installed = vec!["codec".to_string()];
        let (available, skipped) = select_formats(&installed);
        let names: Vec<&str> = available.iter().map(|f| f.format).collect();
        assert_eq!(
            names,
            ["JPEG", "PNG", "HEIC", "AVIF", "JPEG XL", "PSD/PSB", "SVG"]
        );
        assert!(skipped.iter().any(|f| f.format == "RAW"));
    }

    #[test]
    fn reg_tree_parser_reads_direct_values_and_subkeys_only() {
        let sample = "\
HKEY_CURRENT_USER\\Software\\Scratch\\.heic

HKEY_CURRENT_USER\\Software\\Scratch\\.heic\\OpenWithProgids
    Peekaboo.Image    REG_SZ
";
        let (values, subkeys) = parse_reg_tree_output(sample, r"HKCU\Software\Scratch\.heic");
        assert!(
            values.is_empty(),
            "child values must not count as root values: {values:?}"
        );
        assert_eq!(subkeys.len(), 1);
        assert!(subkeys[0].ends_with(r"\.heic\OpenWithProgids"));

        // reg.exe omits an empty parent header when only a child key has values.
        let omitted_parent = "\
HKEY_CURRENT_USER\\Software\\Scratch\\.heic\\OpenWithProgids
    Peekaboo.Image    REG_SZ
";
        let (values, subkeys) =
            parse_reg_tree_output(omitted_parent, r"HKCU\Software\Scratch\.heic");
        assert!(values.is_empty());
        assert_eq!(subkeys.len(), 1);
        assert!(subkeys[0].ends_with(r"\.heic\OpenWithProgids"));

        let flat = "\
HKEY_CURRENT_USER\\Software\\Scratch\\.png\\OpenWithProgids
    Peekaboo.Image    REG_SZ
    Other.Viewer    REG_SZ
";
        let (values, subkeys) =
            parse_reg_tree_output(flat, r"HKCU\Software\Scratch\.png\OpenWithProgids");
        assert_eq!(values, ["Peekaboo.Image", "Other.Viewer"]);
        assert!(subkeys.is_empty());
    }

    #[test]
    fn known_extensions_include_optional_formats_for_cleanup() {
        let exts = all_known_extensions();
        assert!(exts.contains(&".jpg".to_string()));
        assert!(exts.contains(&".jpeg".to_string()));
        assert!(exts.contains(&".png".to_string()));
        assert!(exts.contains(&".heic".to_string()));
        assert!(exts.contains(&".jxl".to_string()));
    }

    #[test]
    fn skipped_optional_formats_name_pack_size_and_install_command() {
        let (available, skipped) = select_formats(&[]);
        assert!(available.iter().all(|f| f.available));
        let heic = skipped.iter().find(|f| f.format == "HEIC").unwrap();
        assert_eq!(heic.pack, Some("codec"));
        assert!(heic.reason.contains("6.08 MiB"), "{}", heic.reason);
        assert_eq!(
            heic.reason
                .matches(peekaboo_core::formats::CODEC_PACK_INSTALL)
                .count(),
            1,
            "{}",
            heic.reason
        );
        let raw = skipped.iter().find(|f| f.format == "RAW").unwrap();
        assert_eq!(raw.pack, Some("raw"));
        assert!(raw.reason.contains("planned"), "{}", raw.reason);
        assert!(
            !raw.reason.contains("build.sh") && !raw.reason.contains("MiB"),
            "{}",
            raw.reason
        );
    }
}
