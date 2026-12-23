use clap::{Parser, Subcommand};
use serde::Serialize;
use std::path::PathBuf;

/// Peekaboo: a tiny, memory-conscious image inspector.
#[derive(Parser, Debug)]
#[command(name = "peekaboo", version, about, long_about = None)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Read only the image header and emit machine-readable JSON.
    /// No pixel data is decoded.
    Info {
        path: PathBuf,
        /// Pretty-print JSON output
        #[arg(long)]
        pretty: bool,
    },
    /// Decode an image and write a downscaled thumbnail (temporary implementation).
    Thumb {
        path: PathBuf,
        /// Longest edge of the thumbnail, in pixels
        #[arg(long, default_value_t = 128)]
        size: u32,
        /// Output path (defaults to <input>_thumb.png)
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Print the memory budget policy as JSON.
    Budget {
        /// Memory profile: lean (96 MB), default (140 MB) or roomy (256 MB)
        #[arg(long, default_value = "default")]
        profile: String,
    },
}

fn emit<T: Serialize>(value: &T, pretty: bool) {
    let text = if pretty {
        serde_json::to_string_pretty(value)
    } else {
        serde_json::to_string(value)
    }
    .expect("serialize json");
    println!("{text}");
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();
    match cli.command {
        Command::Info { path, pretty } => {
            let info = peekaboo_core::inspect(&path)?;
            emit(&info, pretty);
        }
        Command::Thumb { path, size, out } => {
            let out = peekaboo_core::write_thumbnail(&path, size, out.as_deref())?;
            println!("{}", out.display());
        }
        Command::Budget { profile } => {
            let profile = peekaboo_core::Profile::parse(&profile).ok_or_else(|| {
                format!("unknown profile '{profile}' (expected lean, default or roomy)")
            })?;
            emit(&peekaboo_core::Budget::for_profile(profile), true);
        }
    }
    Ok(())
}
