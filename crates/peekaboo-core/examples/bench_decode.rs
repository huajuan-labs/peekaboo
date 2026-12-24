//! Full-resolution decode benchmark: `image` crate path vs direct streaming `zune-jpeg` (M2-12).
//!
//! Usage: bench_decode <image|core|zune> <JPEG> [--repeat N]
//! Prints one JSON line with median/min decode wall time and output byte checksum.
//! Measure peak RSS per single decode with: `bash benches/mem.sh --runs 5 target/release/examples/bench_decode <mode> <JPEG>`.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use image::ImageDecoder;
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::bytestream::{ZByteIoError, ZByteReaderTrait, ZSeekFrom};
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

const STREAM_BUFFER_BYTES: usize = 1024 * 1024;
const MAX_DIMENSION: u32 = 32_768;
const MAX_ALLOC_BYTES: u64 = 1024 * 1024 * 1024;

/// 1 MiB slice-window reader, same approach as `thumb.rs` (keeps the hot path off `BufRead::read`).
struct StreamReader {
    file: File,
    buf: Vec<u8>,
    pos: usize,
    filled: usize,
    base: u64,
    len: u64,
}

impl StreamReader {
    fn open(path: &Path) -> std::io::Result<Self> {
        let file = File::open(path)?;
        let len = file.metadata()?.len();
        let cap = STREAM_BUFFER_BYTES.min(len.max(1) as usize);
        Ok(Self {
            file,
            buf: vec![0; cap],
            pos: 0,
            filled: 0,
            base: 0,
            len,
        })
    }

    fn refill(&mut self) -> std::io::Result<usize> {
        self.base += self.pos as u64;
        self.pos = 0;
        self.filled = 0;
        let n = self.file.read(&mut self.buf)?;
        self.filled = n;
        Ok(n)
    }

    fn ensure(&mut self, want: usize) -> Result<(), ZByteIoError> {
        if self.filled - self.pos >= want {
            return Ok(());
        }
        let remaining = self.filled - self.pos;
        if want > self.buf.len() {
            self.buf.resize(want, 0);
        }
        if remaining > 0 && self.pos > 0 {
            self.buf.copy_within(self.pos..self.filled, 0);
        }
        self.base += self.pos as u64;
        self.pos = 0;
        self.filled = remaining;
        while self.filled < want {
            let n = self.file.read(&mut self.buf[self.filled..])?;
            if n == 0 {
                break;
            }
            self.filled += n;
        }
        Ok(())
    }
}

impl ZByteReaderTrait for StreamReader {
    #[inline(always)]
    fn read_byte_no_error(&mut self) -> u8 {
        if self.pos == self.filled && self.refill().unwrap_or(0) == 0 {
            return 0;
        }
        let byte = self.buf[self.pos];
        self.pos += 1;
        byte
    }

    fn read_exact_bytes(&mut self, out: &mut [u8]) -> Result<(), ZByteIoError> {
        let mut done = 0;
        while done < out.len() {
            let available = self.filled - self.pos;
            if available == 0 {
                if self.refill()? == 0 {
                    return Err(ZByteIoError::NotEnoughBytes(done, out.len()));
                }
                continue;
            }
            let take = available.min(out.len() - done);
            out[done..done + take].copy_from_slice(&self.buf[self.pos..self.pos + take]);
            self.pos += take;
            done += take;
        }
        Ok(())
    }

    fn read_bytes(&mut self, out: &mut [u8]) -> Result<usize, ZByteIoError> {
        if out.is_empty() {
            return Ok(0);
        }
        if self.pos == self.filled && self.refill()? == 0 {
            return Ok(0);
        }
        let take = (self.filled - self.pos).min(out.len());
        out[..take].copy_from_slice(&self.buf[self.pos..self.pos + take]);
        self.pos += take;
        Ok(take)
    }

    fn peek_bytes(&mut self, out: &mut [u8]) -> Result<usize, ZByteIoError> {
        if out.is_empty() {
            return Ok(0);
        }
        self.ensure(out.len())?;
        let take = (self.filled - self.pos).min(out.len());
        out[..take].copy_from_slice(&self.buf[self.pos..self.pos + take]);
        Ok(take)
    }

    fn peek_exact_bytes(&mut self, out: &mut [u8]) -> Result<(), ZByteIoError> {
        self.ensure(out.len())?;
        let available = self.filled - self.pos;
        if available < out.len() {
            return Err(ZByteIoError::NotEnoughBytes(available, out.len()));
        }
        out.copy_from_slice(&self.buf[self.pos..self.pos + out.len()]);
        Ok(())
    }

    fn z_seek(&mut self, from: ZSeekFrom) -> Result<u64, ZByteIoError> {
        let current = self.base + self.pos as u64;
        let target = match from {
            ZSeekFrom::Start(pos) => pos as i64,
            ZSeekFrom::Current(delta) => current as i64 + delta,
            ZSeekFrom::End(delta) => self.len as i64 + delta,
        };
        if target < 0 {
            return Err(ZByteIoError::SeekError("seek before start of file"));
        }
        let target = target as u64;
        let buf_end = self.base + self.filled as u64;
        if target >= self.base && target <= buf_end {
            self.pos = (target - self.base) as usize;
        } else {
            self.file.seek(SeekFrom::Start(target))?;
            self.base = target;
            self.pos = 0;
            self.filled = 0;
        }
        Ok(target)
    }

    fn is_eof(&mut self) -> Result<bool, ZByteIoError> {
        Ok(self.base + self.pos as u64 >= self.len)
    }

    fn z_position(&mut self) -> Result<u64, ZByteIoError> {
        Ok(self.base + self.pos as u64)
    }

    fn read_remaining(&mut self, sink: &mut Vec<u8>) -> Result<usize, ZByteIoError> {
        let mut added = 0;
        let available = self.filled - self.pos;
        if available > 0 {
            sink.extend_from_slice(&self.buf[self.pos..self.filled]);
            added += available;
        }
        self.base += self.filled as u64;
        self.pos = 0;
        self.filled = 0;
        let mut chunk = [0_u8; 16 * 1024];
        loop {
            let n = self.file.read(&mut chunk)?;
            if n == 0 {
                break;
            }
            sink.extend_from_slice(&chunk[..n]);
            self.base += n as u64;
            added += n;
        }
        Ok(added)
    }
}

struct Decoded {
    width: u32,
    height: u32,
    rgb: Vec<u8>,
}

fn decode_image(path: &Path) -> Result<Decoded, Box<dyn std::error::Error>> {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_DIMENSION);
    limits.max_image_height = Some(MAX_DIMENSION);
    limits.max_alloc = Some(MAX_ALLOC_BYTES);
    let mut reader = image::ImageReader::open(path)?.with_guessed_format()?;
    reader.limits(limits);
    let decoder = reader.into_decoder()?;
    let (width, height) = decoder.dimensions();
    let img = image::DynamicImage::from_decoder(decoder)?;
    Ok(Decoded {
        width,
        height,
        rgb: img.into_rgb8().into_raw(),
    })
}

fn decode_zune(path: &Path) -> Result<Decoded, Box<dyn std::error::Error>> {
    let options = DecoderOptions::default()
        .set_strict_mode(false)
        .set_max_width(MAX_DIMENSION as usize)
        .set_max_height(MAX_DIMENSION as usize);
    let mut decoder = JpegDecoder::new_with_options(StreamReader::open(path)?, options);
    decoder.decode_headers()?;
    let (width, height) = decoder.dimensions().ok_or("missing JPEG dimensions")?;
    let out_opts = (*decoder.options()).jpeg_set_out_colorspace(ColorSpace::RGB);
    decoder.set_options(out_opts);
    let len = decoder
        .output_buffer_size()
        .ok_or("missing output buffer size")?;
    let mut rgb = vec![0_u8; len];
    decoder.decode_into(&mut rgb)?;
    Ok(Decoded {
        width: width as u32,
        height: height as u32,
        rgb,
    })
}

fn median(mut vals: Vec<f64>) -> f64 {
    vals.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let mid = vals.len() / 2;
    if vals.len() % 2 == 1 {
        vals[mid]
    } else {
        (vals[mid - 1] + vals[mid]) / 2.0
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let mode = args
        .next()
        .ok_or("expected <image|zune> <PATH> [--repeat N]")?;
    let path = PathBuf::from(args.next().ok_or("expected a JPEG path")?);
    let mut repeat = 1_usize;
    while let Some(arg) = args.next() {
        if arg == "--repeat" {
            repeat = args.next().ok_or("--repeat needs a value")?.parse()?;
        } else {
            return Err(format!("unknown argument: {arg}").into());
        }
    }

    let mut times: Vec<Duration> = Vec::new();
    let mut last = None;
    for _ in 0..repeat {
        let t0 = Instant::now();
        let out = if mode == "image" {
            decode_image(&path)?
        } else if mode == "core" {
            let limits = peekaboo_core::DecodeLimits {
                max_width: 32_768,
                max_height: 32_768,
                max_alloc_bytes: 1024 * 1024 * 1024,
            };
            let img = peekaboo_core::decode_limited(&path, limits)?;
            Decoded {
                width: img.width(),
                height: img.height(),
                rgb: img.into_rgb8().into_raw(),
            }
        } else if mode == "zune" {
            decode_zune(&path)?
        } else {
            return Err(format!("unknown mode (expected image|core|zune): {mode}").into());
        };
        times.push(t0.elapsed());
        last = Some(out);
    }
    let out = last.unwrap();
    // Sample checksum over 4096 evenly spaced positions (avoids full extra pass).
    let mut checksum = 0_u64;
    for i in 0..4096 {
        let idx = i * (out.rgb.len() / 4096);
        checksum = checksum.wrapping_mul(131).wrapping_add(out.rgb[idx] as u64);
    }
    let ms: Vec<f64> = times.iter().map(|d| d.as_secs_f64() * 1000.0).collect();
    println!(
        "{{\"mode\":\"{mode}\",\"width\":{},\"height\":{},\"bytes_out\":{},\"runs\":{repeat},\"decode_ms_median\":{:.3},\"decode_ms_min\":{:.3},\"checksum\":{checksum}}}",
        out.width,
        out.height,
        out.rgb.len(),
        median(ms.clone()),
        ms.iter().cloned().fold(f64::INFINITY, f64::min),
    );
    Ok(())
}
