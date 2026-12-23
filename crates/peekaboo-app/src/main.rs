//! Peekaboo GUI shell.

// On non-macOS targets the binary is a stub: the state/viewport model stays compiled for
// tests, but the macOS shell that consumes most of it is absent.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

mod state;
mod theme;

#[cfg(target_os = "macos")]
mod shell;

use std::path::PathBuf;

use peekaboo_core::Profile;

const USAGE: &str = "\
peekaboo-gui — 秒看 viewer shell

Usage: peekaboo-gui [--cache-dir DIR] [--folder DIR] [--profile lean|default|roomy]
       peekaboo-gui --version

Options:
  --cache-dir DIR   open a prepared tile directory (manifest.json + raw tiles + overview)
  --folder DIR      show the image thumbnails in DIR in the thumbnail strip
  --profile NAME    memory budget profile: lean, default (default), roomy
  -V, --version     print version
  -h, --help        print this help";

#[derive(Debug)]
struct Args {
    cache_dir: Option<PathBuf>,
    folder: Option<PathBuf>,
    profile: Profile,
}

fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Option<Args>, String> {
    let mut cache_dir = None;
    let mut folder = None;
    let mut profile = Profile::Default;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-V" | "--version" => {
                println!("peekaboo-gui {}", env!("CARGO_PKG_VERSION"));
                return Ok(None);
            }
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(None);
            }
            "--cache-dir" => {
                let dir = args.next().ok_or("--cache-dir requires a directory")?;
                cache_dir = Some(PathBuf::from(dir));
            }
            "--folder" => {
                let dir = args.next().ok_or("--folder requires a directory")?;
                folder = Some(PathBuf::from(dir));
            }
            "--profile" => {
                let name = args.next().ok_or("--profile requires a value")?;
                profile = match name.as_str() {
                    "lean" => Profile::Lean,
                    "default" => Profile::Default,
                    "roomy" => Profile::Roomy,
                    other => {
                        return Err(format!(
                            "unknown profile: {other} (expected lean, default or roomy)"
                        ));
                    }
                };
            }
            other => return Err(format!("unknown argument: {other}\n\n{USAGE}")),
        }
    }
    Ok(Some(Args {
        cache_dir,
        folder,
        profile,
    }))
}

fn main() {
    let parsed = match parse_args(std::env::args().skip(1)) {
        Ok(parsed) => parsed,
        Err(message) => {
            eprintln!("error: {message}");
            std::process::exit(2);
        }
    };
    let Some(args) = parsed else {
        return;
    };

    #[cfg(target_os = "macos")]
    {
        if let Err(err) = shell::run(args.profile, args.cache_dir, args.folder) {
            eprintln!("peekaboo-gui: {err}");
            std::process::exit(1);
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = args;
        eprintln!("peekaboo-gui: the GPUI shell is macOS-only in this build");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Option<Args>, String> {
        parse_args(args.iter().map(|arg| arg.to_string()))
    }

    #[test]
    fn parses_cache_dir_folder_and_profile() {
        let args = parse(&[
            "--cache-dir",
            "tiles",
            "--folder",
            "photos",
            "--profile",
            "lean",
        ])
        .unwrap()
        .unwrap();
        assert_eq!(args.cache_dir, Some(PathBuf::from("tiles")));
        assert_eq!(args.folder, Some(PathBuf::from("photos")));
        assert_eq!(args.profile, Profile::Lean);
    }

    #[test]
    fn defaults_to_the_default_profile_and_no_cache_dir() {
        let args = parse(&[]).unwrap().unwrap();
        assert_eq!(args.cache_dir, None);
        assert_eq!(args.folder, None);
        assert_eq!(args.profile, Profile::Default);
    }

    #[test]
    fn version_and_help_exit_early() {
        assert!(parse(&["--version"]).unwrap().is_none());
        assert!(parse(&["-h"]).unwrap().is_none());
    }

    #[test]
    fn rejects_unknown_profile_and_arguments() {
        assert!(
            parse(&["--profile", "huge"])
                .unwrap_err()
                .contains("unknown profile: huge")
        );
        assert!(
            parse(&["--bogus"])
                .unwrap_err()
                .contains("unknown argument")
        );
        assert!(
            parse(&["--cache-dir"])
                .unwrap_err()
                .contains("--cache-dir requires a directory")
        );
        assert!(
            parse(&["--folder"])
                .unwrap_err()
                .contains("--folder requires a directory")
        );
    }
}
