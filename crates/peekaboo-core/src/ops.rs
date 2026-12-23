//! Explicit opt-in write operations for agent-facing surfaces (MCP).
//!
//! These are the only mutating operations in `core`. They are never called automatically; the
//! host must grant write permission before calling them. All of them refuse to overwrite the
//! input file and honour [`DecodeLimits`].

use std::error::Error;
use std::path::Path;

use image::ImageFormat;

use crate::decode::{DecodeLimits, decode_limited};
use crate::thumb::same_file;

/// Convert an image to `format` (inferred from `output`'s extension) and write it to `output`.
/// Refuses to overwrite the input file and honours the default decode limits.
pub fn convert_image(
    input: &Path,
    output: &Path,
    limits: DecodeLimits,
) -> Result<ImageFormat, Box<dyn Error>> {
    if same_file(input, output)? {
        return Err(format!("refusing to overwrite the input file '{}'", input.display()).into());
    }
    let format = ImageFormat::from_path(output)?;
    if !matches!(format, ImageFormat::Png | ImageFormat::Jpeg) {
        return Err(format!("unsupported output format {format:?} (expected png or jpeg)").into());
    }
    let image = decode_limited(input, limits)?;
    image.save_with_format(output, format)?;
    Ok(format)
}

/// Rename `from` to `to`. Refuses to overwrite an existing destination or the source itself.
pub fn rename_image(from: &Path, to: &Path) -> Result<(), Box<dyn Error>> {
    if same_file(from, to)? {
        return Err(format!("refusing to overwrite the input file '{}'", from.display()).into());
    }
    if to.exists() {
        return Err(format!("destination already exists: '{}'", to.display()).into());
    }
    std::fs::rename(from, to)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("peekaboo-ops-{tag}-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn convert_writes_requested_format_and_refuses_input_overwrite() {
        let dir = temp_dir("convert");
        let png = dir.join("a.png");
        image::RgbImage::from_fn(24, 16, |x, y| image::Rgb([x as u8, y as u8, 128]))
            .save(&png)
            .unwrap();
        let jpg = dir.join("a.jpg");

        let fmt = convert_image(&png, &jpg, DecodeLimits::default()).unwrap();
        assert_eq!(fmt, ImageFormat::Jpeg);
        assert!(jpg.exists());
        let decoded = decode_limited(&jpg, DecodeLimits::default()).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (24, 16));

        let before = std::fs::read(&png).unwrap();
        let err = convert_image(&png, &png, DecodeLimits::default()).unwrap_err();
        assert!(err.to_string().contains("refusing to overwrite"));
        assert_eq!(std::fs::read(&png).unwrap(), before);

        let gif = dir.join("a.gif");
        assert!(convert_image(&png, &gif, DecodeLimits::default()).is_err());

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rename_moves_file_and_refuses_existing_destination() {
        let dir = temp_dir("rename");
        let a = dir.join("a.png");
        let b = dir.join("b.png");
        image::RgbImage::from_fn(8, 8, |_, _| image::Rgb([1, 2, 3]))
            .save(&a)
            .unwrap();
        rename_image(&a, &b).unwrap();
        assert!(!a.exists());
        assert!(b.exists());

        let c = dir.join("c.png");
        image::RgbImage::from_fn(8, 8, |_, _| image::Rgb([4, 5, 6]))
            .save(&c)
            .unwrap();
        assert!(rename_image(&c, &b).is_err());
        assert!(c.exists());
        assert!(rename_image(&b, &b).is_err());

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
