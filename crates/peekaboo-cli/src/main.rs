use clap::{Parser, Subcommand};
use serde::Serialize;
use std::path::PathBuf;

/// Peekaboo: a tiny, memory-conscious image inspector.
#[derive(Parser, Debug)]
#[command(name = "peekaboo", version, about, long_about = None)]
struct Cli {
    /// Emit machine-readable JSON on stdout (the default for every subcommand)
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

/// JSON result of `peekaboo thumb`.
#[derive(Serialize)]
struct ThumbOutput {
    path: String,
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
    /// Write a downscaled PNG thumbnail (JPEG uses reduced-scale decoding).
    /// Requires --allow-writes; never overwrites the input file.
    Thumb {
        path: PathBuf,
        /// Longest edge of the thumbnail, in pixels
        #[arg(long, default_value_t = 128)]
        size: u32,
        /// Output path (defaults to <input>_thumb.png)
        #[arg(long)]
        out: Option<PathBuf>,
        /// Explicit opt-in: permit writing a thumbnail file
        #[arg(long)]
        allow_writes: bool,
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
            emit(&info, pretty && !cli.json);
        }
        Command::Thumb {
            path,
            size,
            out,
            allow_writes,
        } => {
            if !allow_writes {
                return Err("write operations require --allow-writes".into());
            }
            let out = peekaboo_core::write_thumbnail(&path, size, out.as_deref())?;
            emit(
                &ThumbOutput {
                    path: out.display().to_string(),
                },
                false,
            );
        }
        Command::Budget { profile } => {
            let profile = peekaboo_core::Profile::parse(&profile).ok_or_else(|| {
                format!("unknown profile '{profile}' (expected lean, default or roomy)")
            })?;
            emit(&peekaboo_core::Budget::for_profile(profile), !cli.json);
        }
    }
    Ok(())
}
