use clap::{Parser, Subcommand};
use image::ImageDecoder;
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
    Budget,
}

#[derive(Serialize)]
struct ImageInfo {
    path: String,
    format: String,
    width: u32,
    height: u32,
    color_type: String,
    bytes: u64,
}

#[derive(Serialize)]
struct Budget {
    profile: &'static str,
    ui_shell_mb: u32,
    framebuffer_mb: u32,
    tile_cache_mb: u32,
    decode_buffers_mb: u32,
    thumbnail_cache_mb: u32,
    misc_mb: u32,
    total_mb: u32,
    note: &'static str,
}

fn color_name(c: image::ColorType) -> &'static str {
    match c {
        image::ColorType::L8 => "L8",
        image::ColorType::La8 => "La8",
        image::ColorType::Rgb8 => "Rgb8",
        image::ColorType::Rgba8 => "Rgba8",
        image::ColorType::L16 => "L16",
        image::ColorType::La16 => "La16",
        image::ColorType::Rgb16 => "Rgb16",
        image::ColorType::Rgba16 => "Rgba16",
        image::ColorType::Rgb32F => "Rgb32F",
        image::ColorType::Rgba32F => "Rgba32F",
        _ => "unknown",
    }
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
            let bytes = std::fs::metadata(&path)?.len();
            let reader = image::ImageReader::open(&path)?.with_guessed_format()?;
            let format = reader
                .format()
                .map(|f| format!("{f:?}"))
                .unwrap_or_else(|| "Unknown".to_string());
            let decoder = reader.into_decoder()?;
            let (width, height) = decoder.dimensions();
            let color_type = decoder.color_type();
            let info = ImageInfo {
                path: path.display().to_string(),
                format,
                width,
                height,
                color_type: color_name(color_type).to_string(),
                bytes,
            };
            emit(&info, pretty);
        }
        Command::Thumb { path, size, out } => {
            let img = image::open(&path)?;
            let thumb = img.thumbnail(size, size);
            let out = out.unwrap_or_else(|| {
                let mut p = path.clone();
                let stem = p.file_stem().unwrap_or_default().to_string_lossy();
                p.set_file_name(format!("{stem}_thumb.png"));
                p
            });
            thumb.save(&out)?;
            println!("{}", out.display());
        }
        Command::Budget => {
            let budget = Budget {
                profile: "default",
                ui_shell_mb: 32,
                framebuffer_mb: 12,
                tile_cache_mb: 48,
                decode_buffers_mb: 24,
                thumbnail_cache_mb: 12,
                misc_mb: 12,
                total_mb: 140,
                note: "Design target, not yet enforced in this scaffold. Profiles: lean 96 MB, default 140 MB, roomy 256 MB. Exceeding a quota triggers LRU eviction.",
            };
            emit(&budget, true);
        }
    }
    Ok(())
}
