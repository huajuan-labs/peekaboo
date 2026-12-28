//! Tile decoding and a bounded LRU tile cache.
//!
//! The cache owns decoded RGBA tiles under a hard byte quota: a tile is loaded, handed
//! to the caller through [`TileCache::with_tile`] (which pins it while the caller draws
//! it into the framebuffer) and evicted least-recently-used before the quota would be
//! exceeded. Eviction uses a `BTreeMap` access-order index (`O(log n)` per hit or
//! eviction, no full-map scan) and never swaps or leaves the quota.
//!
//! Nothing here touches the filesystem except [`RawTileDecoder`] (which maps the raw
//! tile files produced by the offline preparation step read-only, reusing up to
//! [`MAX_REUSED_MMAPS`] recent mappings across cache evictions), threads or any UI
//! crate. Mapped tiles are clean file-backed pages: the OS may reclaim them at any
//! time, so eviction only drops a mapping instead of freeing dirty heap buffers.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fmt;
use std::io;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use memmap2::Mmap;

use crate::render::TileRef;

/// Default hard quota for the tile cache (32 MiB).
pub const DEFAULT_CACHE_QUOTA_BYTES: usize = 32 * 1024 * 1024;

/// Geometry of a tiled image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TileGrid {
    pub image_w: u32,
    pub image_h: u32,
    pub tile_size: u32,
}

impl TileGrid {
    /// Maximum image side length accepted by [`TileGrid::try_new`] (matches decode cap).
    pub const MAX_DIMENSION: u32 = 32_768;
    /// Maximum tile edge accepted by [`TileGrid::try_new`] (bounds per-tile buffers).
    pub const MAX_TILE_SIZE: u32 = 8192;
    /// Maximum tile count accepted by [`TileGrid::try_new`], blocking tiny-tile DoS grids.
    pub const MAX_TILE_COUNT: u64 = 1_048_576;

    /// # Panics
    /// Panics if `tile_size` is zero. For untrusted manifests use [`TileGrid::try_new`].
    pub fn new(image_w: u32, image_h: u32, tile_size: u32) -> Self {
        assert!(tile_size > 0, "tile_size must be non-zero");
        Self {
            image_w,
            image_h,
            tile_size,
        }
    }

    /// Validating, non-panicking constructor for untrusted tile grids (M1-26).
    pub fn try_new(image_w: u32, image_h: u32, tile_size: u32) -> io::Result<Self> {
        if image_w == 0 || image_h == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("image dimensions must be non-zero, got {image_w}x{image_h}"),
            ));
        }
        if image_w > Self::MAX_DIMENSION || image_h > Self::MAX_DIMENSION {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "image dimensions {image_w}x{image_h} exceed the {} px limit",
                    Self::MAX_DIMENSION
                ),
            ));
        }
        if tile_size == 0 || tile_size > Self::MAX_TILE_SIZE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "tile_size must be in 1..={}, got {tile_size}",
                    Self::MAX_TILE_SIZE
                ),
            ));
        }
        let grid = Self {
            image_w,
            image_h,
            tile_size,
        };
        let count = u64::from(grid.tile_count_x()) * u64::from(grid.tile_count_y());
        if count == 0 || count > Self::MAX_TILE_COUNT {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "tile count {count} exceeds the {} tile limit",
                    Self::MAX_TILE_COUNT
                ),
            ));
        }
        Ok(grid)
    }

    pub fn tile_count_x(&self) -> u32 {
        self.image_w.div_ceil(self.tile_size)
    }

    pub fn tile_count_y(&self) -> u32 {
        self.image_h.div_ceil(self.tile_size)
    }

    pub fn tile_count(&self) -> usize {
        (u64::from(self.tile_count_x()) * u64::from(self.tile_count_y())) as usize
    }

    /// Image-space origin of tile `(tx, ty)`. Saturates on out-of-grid indices so an
    /// arbitrary `tx`/`ty` never overflows `u32` in debug builds; for any in-grid tile
    /// `tx * tile_size < image_w` so saturation never triggers.
    pub fn tile_origin(&self, tx: u32, ty: u32) -> (u32, u32) {
        (
            tx.saturating_mul(self.tile_size),
            ty.saturating_mul(self.tile_size),
        )
    }

    /// Pixel size of tile `(tx, ty)`; edge tiles are smaller than `tile_size`.
    pub fn tile_dims(&self, tx: u32, ty: u32) -> (u32, u32) {
        let (x, y) = self.tile_origin(tx, ty);
        (
            self.image_w.saturating_sub(x).min(self.tile_size),
            self.image_h.saturating_sub(y).min(self.tile_size),
        )
    }

    /// True when `(tx, ty)` addresses an existing tile.
    pub fn contains(&self, tx: u32, ty: u32) -> bool {
        tx < self.tile_count_x() && ty < self.tile_count_y()
    }
}

/// Backing storage for decoded tile pixels.
///
/// Owned pixels live on the heap (decoders that synthesize tiles in memory);
/// mapped pixels are a read-only `mmap` of a prepared tile file. Mapped pages are
/// clean file-backed pages, so the OS can reclaim them at any time and they are not
/// counted as private dirty memory in `phys_footprint`.
#[derive(Clone)]
pub enum TilePixels {
    Owned(Vec<u8>),
    Mapped(Arc<Mmap>),
}

impl TilePixels {
    pub fn as_slice(&self) -> &[u8] {
        match self {
            Self::Owned(bytes) => bytes,
            Self::Mapped(map) => map,
        }
    }

    pub fn len(&self) -> usize {
        self.as_slice().len()
    }

    pub fn is_empty(&self) -> bool {
        self.as_slice().is_empty()
    }

    /// True when the pixels are backed by a read-only file mapping.
    pub fn is_mapped(&self) -> bool {
        matches!(self, Self::Mapped(_))
    }
}

impl Deref for TilePixels {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        self.as_slice()
    }
}

impl fmt::Debug for TilePixels {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = if self.is_mapped() { "Mapped" } else { "Owned" };
        write!(f, "TilePixels::{kind}({} bytes)", self.len())
    }
}

impl PartialEq for TilePixels {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl Eq for TilePixels {}

impl From<Vec<u8>> for TilePixels {
    fn from(bytes: Vec<u8>) -> Self {
        Self::Owned(bytes)
    }
}

/// Decoded tile pixels positioned in image space.
#[derive(Debug, Clone)]
pub struct TileData {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub rgba: TilePixels,
}

impl PartialEq for TileData {
    fn eq(&self, other: &Self) -> bool {
        self.x == other.x
            && self.y == other.y
            && self.width == other.width
            && self.height == other.height
            && self.rgba == other.rgba
    }
}

impl Eq for TileData {}

impl TileData {
    pub fn byte_len(&self) -> usize {
        self.rgba.len()
    }

    /// Borrow as a renderer tile.
    pub fn as_ref(&self) -> TileRef<'_> {
        TileRef::new(
            self.x,
            self.y,
            self.width,
            self.height,
            self.rgba.as_slice(),
        )
    }
}

/// Source of decoded tiles.
pub trait TileDecoder {
    /// Decodes tile `(tx, ty)` into an owned RGBA tile.
    fn decode_tile(&mut self, grid: &TileGrid, tx: u32, ty: u32) -> io::Result<TileData>;
}

/// Maps raw RGBA tile files written by the offline preparation step:
/// `<dir>/tile_{tx}_{ty}.rgba`, 4 bytes per pixel, row-major.
/// Maximum number of read-only tile mappings kept for reuse across cache evictions.
///
/// This is bounded by count, not bytes: mappings are clean file-backed pages the OS
/// can reclaim, and reusing them avoids `File::open` + `mmap` when panning back to a
/// tile that [`TileCache`] evicted. Prepared tile files are immutable for the cache
/// key's fingerprint, so a reused mapping cannot go stale within a session.
pub const MAX_REUSED_MMAPS: usize = 64;

#[derive(Debug, Default)]
struct MappedTiles {
    map: HashMap<(u32, u32), Arc<Mmap>>,
    lru: VecDeque<(u32, u32)>,
}

impl MappedTiles {
    fn get(&mut self, key: (u32, u32)) -> Option<Arc<Mmap>> {
        let mapped = self.map.get(&key).cloned();
        if mapped.is_some() {
            self.lru.retain(|k| *k != key);
            self.lru.push_back(key);
        }
        mapped
    }

    fn insert(&mut self, key: (u32, u32), mmap: Arc<Mmap>) {
        if self.map.contains_key(&key) {
            self.get(key);
            return;
        }
        while self.map.len() >= MAX_REUSED_MMAPS {
            let Some(oldest) = self.lru.pop_front() else {
                break;
            };
            self.map.remove(&oldest);
        }
        self.map.insert(key, mmap);
        self.lru.push_back(key);
    }
}

///
/// Tiles are mapped read-only rather than read into heap buffers, so resident tile
/// pages stay clean file-backed pages that the OS can reclaim under memory pressure.
/// Recent mappings are reused across [`TileCache`] evictions (shared by clones of the
/// decoder) through a bounded `MAX_REUSED_MMAPS` LRU; cold mappings are validated by
/// `mmap.len()` instead of an extra `metadata()` syscall.
#[derive(Debug, Clone)]
pub struct RawTileDecoder {
    dir: PathBuf,
    mapped: Arc<Mutex<MappedTiles>>,
}

impl RawTileDecoder {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            mapped: Arc::new(Mutex::new(MappedTiles::default())),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    #[cfg(test)]
    fn mapped_len(&self) -> usize {
        self.mapped
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .map
            .len()
    }
}

impl TileDecoder for RawTileDecoder {
    fn decode_tile(&mut self, grid: &TileGrid, tx: u32, ty: u32) -> io::Result<TileData> {
        if !grid.contains(tx, ty) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "tile ({tx}, {ty}) is outside the {}x{} tile grid",
                    grid.tile_count_x(),
                    grid.tile_count_y()
                ),
            ));
        }
        let (x, y) = grid.tile_origin(tx, ty);
        let (width, height) = grid.tile_dims(tx, ty);
        let expected = width as usize * height as usize * 4;
        let key = (tx, ty);
        let mut mapped = self.mapped.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mmap) = mapped.get(key) {
            return Ok(TileData {
                x,
                y,
                width,
                height,
                rgba: TilePixels::Mapped(mmap),
            });
        }
        let path = self.dir.join(format!("tile_{tx}_{ty}.rgba"));
        let file = std::fs::File::open(&path)?;
        // SAFETY: read-only mapping of a file this process owns; `mmap.len()` below
        // validates the length before the mapping is exposed and it is never mutable.
        let mmap = Arc::new(unsafe { memmap2::MmapOptions::new().map(&file)? });
        if mmap.len() != expected {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "{}: expected {expected} bytes for a {width}x{height} tile, got {}",
                    path.display(),
                    mmap.len()
                ),
            ));
        }
        mapped.insert(key, Arc::clone(&mmap));
        Ok(TileData {
            x,
            y,
            width,
            height,
            rgba: TilePixels::Mapped(mmap),
        })
    }
}

/// Decodes tiles by copying regions out of a full RGBA buffer.
///
/// Useful for headless tests and for worker-side tile production where the source
/// pixels already live in memory; the viewer process itself uses pre-tiled sources.
#[derive(Debug, Clone)]
pub struct RegionDecoder {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

impl RegionDecoder {
    /// # Errors
    /// Fails when `rgba.len()` is not `width * height * 4`.
    pub fn new(width: u32, height: u32, rgba: Vec<u8>) -> io::Result<Self> {
        let expected = width as usize * height as usize * 4;
        if rgba.len() != expected {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("expected {expected} RGBA bytes, got {}", rgba.len()),
            ));
        }
        Ok(Self {
            width,
            height,
            rgba,
        })
    }
}

impl TileDecoder for RegionDecoder {
    fn decode_tile(&mut self, grid: &TileGrid, tx: u32, ty: u32) -> io::Result<TileData> {
        if grid.image_w != self.width || grid.image_h != self.height {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "tile grid does not match the decoder image dimensions",
            ));
        }
        if !grid.contains(tx, ty) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("tile ({tx}, {ty}) is outside the tile grid"),
            ));
        }
        let (x, y) = grid.tile_origin(tx, ty);
        let (w, h) = grid.tile_dims(tx, ty);
        let mut rgba = Vec::with_capacity(w as usize * h as usize * 4);
        for row in 0..h {
            let start = (((y + row) * self.width + x) * 4) as usize;
            rgba.extend_from_slice(&self.rgba[start..start + w as usize * 4]);
        }
        Ok(TileData {
            x,
            y,
            width: w,
            height: h,
            rgba: TilePixels::Owned(rgba),
        })
    }
}

struct CachedTile {
    data: TileData,
    last_used: u64,
}

/// Bounded byte-quota LRU tile cache.
///
/// Invariant: `used_bytes <= quota_bytes` at all times (enforced after every insert).
pub struct TileCache<D: TileDecoder> {
    grid: TileGrid,
    decoder: D,
    quota_bytes: usize,
    used_bytes: usize,
    tick: u64,
    pub peak_bytes: usize,
    pub evictions: u64,
    pub hits: u64,
    pub misses: u64,
    map: HashMap<(u32, u32), CachedTile>,
    /// Access-order index: `last_used` tick → tile key. Keeps LRU eviction at
    /// `O(log n)` instead of scanning the whole `HashMap` on every eviction.
    lru: BTreeMap<u64, (u32, u32)>,
    reservation: Option<crate::quota::Reservation>,
}

impl<D: TileDecoder> TileCache<D> {
    pub fn new(grid: TileGrid, decoder: D, quota_bytes: usize) -> Self {
        Self {
            grid,
            decoder,
            quota_bytes,
            used_bytes: 0,
            tick: 0,
            peak_bytes: 0,
            evictions: 0,
            hits: 0,
            misses: 0,
            map: HashMap::new(),
            lru: BTreeMap::new(),
            reservation: None,
        }
    }

    /// Builds a tile cache whose byte quota is also held as a `Category::TileCache` reservation
    /// in `qm` for the lifetime of the cache. The cache's own LRU eviction keeps resident tiles
    /// within `min(quota_bytes, qm tile-cache cap)`; dropping the cache releases the reservation.
    ///
    /// # Errors
    /// [`crate::quota::QuotaError`] when the reservation would exceed the category cap or
    /// the profile total.
    pub fn new_with_quota(
        grid: TileGrid,
        decoder: D,
        quota_bytes: usize,
        qm: &crate::quota::QuotaManager,
    ) -> Result<Self, crate::quota::QuotaError> {
        let effective = quota_bytes.min(qm.cap_bytes(crate::quota::Category::TileCache));
        let reservation = qm.reserve(crate::quota::Category::TileCache, effective)?;
        let mut cache = Self::new(grid, decoder, effective);
        cache.reservation = Some(reservation);
        Ok(cache)
    }

    pub fn grid(&self) -> TileGrid {
        self.grid
    }

    pub fn quota_bytes(&self) -> usize {
        self.quota_bytes
    }

    /// Changes the effective byte quota, evicting least-recently-used tiles until the
    /// cache fits again (without counting them as quota evictions). Used by the M3-09
    /// display colour pass to reserve a derived share of the existing tile-cache cap.
    pub fn set_quota(&mut self, quota_bytes: usize) {
        self.quota_bytes = quota_bytes;
        while self.used_bytes > self.quota_bytes {
            let oldest = self
                .map
                .iter()
                .min_by_key(|(_, cached)| cached.last_used)
                .map(|(key, _)| *key);
            let Some(key) = oldest else {
                break;
            };
            if let Some(evicted) = self.map.remove(&key) {
                self.used_bytes = self.used_bytes.saturating_sub(evicted.data.byte_len());
            }
        }
        debug_assert!(self.used_bytes <= self.quota_bytes);
    }

    pub fn used_bytes(&self) -> usize {
        self.used_bytes
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn contains(&self, tx: u32, ty: u32) -> bool {
        self.map.contains_key(&(tx, ty))
    }

    pub fn peak_mb(&self) -> f64 {
        self.peak_bytes as f64 / (1024.0 * 1024.0)
    }

    /// Runs `f` with tile `(tx, ty)` pinned in the cache.
    ///
    /// If the tile is not resident it is decoded, LRU tiles are evicted until it fits
    /// under the quota, and it is inserted before `f` runs. The tile cannot be evicted
    /// while `f` draws it, so evicting a later tile can never leave a hole in the
    /// framebuffer (the load → draw → release ordering is enforced by this signature).
    ///
    /// # Errors
    /// - `InvalidInput` when `(tx, ty)` is outside the grid.
    /// - `InvalidData` when the tile alone is larger than the cache quota.
    /// - whatever the decoder returns.
    pub fn with_tile<R>(
        &mut self,
        tx: u32,
        ty: u32,
        f: impl FnOnce(&TileData) -> R,
    ) -> io::Result<R> {
        if !self.grid.contains(tx, ty) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("tile ({tx}, {ty}) is outside the tile grid"),
            ));
        }
        self.tick += 1;
        let tick = self.tick;
        if let Some(cached) = self.map.get_mut(&(tx, ty)) {
            self.lru.remove(&cached.last_used);
            cached.last_used = tick;
            self.lru.insert(tick, (tx, ty));
            self.hits += 1;
            return Ok(f(&cached.data));
        }
        self.misses += 1;
        let data = self.decoder.decode_tile(&self.grid, tx, ty)?;
        self.insert_decoded(tx, ty, data)?;
        let cached = self.map.get(&(tx, ty)).expect("tile was just inserted");
        Ok(f(&cached.data))
    }

    /// Inserts an already-decoded tile under the same validation and LRU quota rules as
    /// [`TileCache::with_tile`], without calling the decoder. Used to backfill the cache
    /// from a background prefetch on the UI thread (M1-30).
    pub fn insert_decoded(&mut self, tx: u32, ty: u32, data: TileData) -> io::Result<()> {
        if !self.grid.contains(tx, ty) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("tile ({tx}, {ty}) is outside the tile grid"),
            ));
        }
        let (ew, eh) = self.grid.tile_dims(tx, ty);
        let expected = ew as usize * eh as usize * 4;
        if data.rgba.len() != expected {
            // Reject short/overlong payloads before inserting into the cache so a corrupt
            // tile is never pinned in memory and a later render can retry cleanly (M1-24).
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "tile ({tx}, {ty}) decoded to {} bytes, expected {expected}",
                    data.rgba.len()
                ),
            ));
        }
        let bytes = data.byte_len();
        if bytes > self.quota_bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "tile ({tx}, {ty}) needs {bytes} bytes, more than the {} byte cache quota",
                    self.quota_bytes
                ),
            ));
        }
        self.tick += 1;
        let tick = self.tick;
        if let Some(existing) = self.map.remove(&(tx, ty)) {
            self.lru.remove(&existing.last_used);
            self.used_bytes = self.used_bytes.saturating_sub(existing.data.byte_len());
        }
        while self.used_bytes + bytes > self.quota_bytes {
            let Some((&old_tick, &oldest)) = self.lru.iter().next() else {
                break;
            };
            self.lru.remove(&old_tick);
            if let Some(evicted) = self.map.remove(&oldest) {
                self.used_bytes = self.used_bytes.saturating_sub(evicted.data.byte_len());
                self.evictions += 1;
            }
        }
        self.used_bytes += bytes;
        self.peak_bytes = self.peak_bytes.max(self.used_bytes);
        self.lru.insert(tick, (tx, ty));
        self.map.insert(
            (tx, ty),
            CachedTile {
                data,
                last_used: tick,
            },
        );
        debug_assert!(self.used_bytes <= self.quota_bytes);
        debug_assert_eq!(self.lru.len(), self.map.len());
        Ok(())
    }

    /// Drops every cached tile for which `keep` returns `false` (releasing quota without
    /// counting them as quota evictions). Returns the number of tiles removed.
    pub fn retain_tiles(&mut self, mut keep: impl FnMut(u32, u32) -> bool) -> usize {
        let before = self.map.len();
        let drop_keys: Vec<(u32, u32)> = self
            .map
            .keys()
            .copied()
            .filter(|&(tx, ty)| !keep(tx, ty))
            .collect();
        for key in drop_keys {
            if let Some(removed) = self.map.remove(&key) {
                self.lru.remove(&removed.last_used);
                self.used_bytes = self.used_bytes.saturating_sub(removed.data.byte_len());
            }
        }
        debug_assert_eq!(self.lru.len(), self.map.len());
        before - self.map.len()
    }

    /// Sorted list of resident tile keys `(tx, ty)`.
    pub fn resident_keys(&self) -> Vec<(u32, u32)> {
        let mut keys: Vec<(u32, u32)> = self.map.keys().copied().collect();
        keys.sort_unstable();
        keys
    }

    /// Drops every cached tile (used when the source image changes).
    pub fn clear(&mut self) {
        self.map.clear();
        self.lru.clear();
        self.used_bytes = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::{BACKGROUND_RGB, Framebuffer, blit_tile};
    use crate::viewport::{Rotation, Viewport};
    use std::time::{SystemTime, UNIX_EPOCH};

    /// 1024x1024 RGBA image made of 2x2 solid-colour tiles: R = tx*100+20, G = ty*100+30.
    fn solid_2x2_image() -> (TileGrid, RegionDecoder) {
        let (w, h) = (1024_u32, 1024_u32);
        let mut rgba = vec![0_u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let tx = x / 512;
                let ty = y / 512;
                let i = ((y * w + x) * 4) as usize;
                rgba[i] = (tx * 100 + 20) as u8;
                rgba[i + 1] = (ty * 100 + 30) as u8;
                rgba[i + 2] = 200;
                rgba[i + 3] = 255;
            }
        }
        let grid = TileGrid::new(w, h, 512);
        (grid, RegionDecoder::new(w, h, rgba).unwrap())
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("peekaboo-cache-{tag}-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn tile_grid_geometry_handles_edge_tiles() {
        let grid = TileGrid::new(600, 300, 512);
        assert_eq!((grid.tile_count_x(), grid.tile_count_y()), (2, 1));
        assert_eq!(grid.tile_dims(0, 0), (512, 300));
        assert_eq!(grid.tile_dims(1, 0), (88, 300));
        assert_eq!(grid.tile_origin(1, 0), (512, 0));
        assert!(grid.contains(1, 0));
        assert!(!grid.contains(2, 0));
    }

    #[test]
    fn lru_eviction_keeps_cache_under_quota_and_evicts_least_recently_used() {
        let (grid, decoder) = solid_2x2_image();
        let tile_bytes = 512 * 512 * 4; // 1 MiB
        let mut cache = TileCache::new(grid, decoder, 2 * tile_bytes);

        cache.with_tile(0, 0, |_| {}).unwrap(); // tick 1
        cache.with_tile(1, 0, |_| {}).unwrap(); // tick 2
        assert_eq!(cache.used_bytes(), 2 * tile_bytes);
        cache.with_tile(0, 0, |_| {}).unwrap(); // hit, tick 3 -> (1,0) is now LRU
        assert_eq!(cache.hits, 1);
        assert_eq!(cache.evictions, 0);

        cache.with_tile(0, 1, |_| {}).unwrap(); // tick 4 -> evicts (1, 0)
        assert_eq!(cache.evictions, 1);
        assert_eq!(cache.used_bytes(), 2 * tile_bytes);
        assert!(cache.contains(0, 0));
        assert!(cache.contains(0, 1));
        assert!(!cache.contains(1, 0));

        // Loading the evicted tile again evicts the now-oldest (0, 0).
        cache.with_tile(1, 0, |_| {}).unwrap();
        assert!(cache.contains(1, 0));
        assert!(cache.contains(0, 1));
        assert!(!cache.contains(0, 0));
        assert_eq!(cache.misses, 4);
        assert!(cache.peak_bytes <= 2 * tile_bytes);
    }

    #[test]
    fn cache_never_exceeds_quota_over_many_accesses() {
        let (grid, decoder) = solid_2x2_image();
        let tile_bytes = 512 * 512 * 4;
        let quota = 3 * tile_bytes;
        let mut cache = TileCache::new(grid, decoder, quota);
        let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut accesses = 0u64;
        for _ in 0..2000 {
            // xorshift64
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let tx = (state & 1) as u32;
            let ty = ((state >> 1) & 1) as u32;
            cache.with_tile(tx, ty, |_| {}).unwrap();
            accesses += 1;
            assert!(
                cache.used_bytes() <= quota,
                "quota exceeded: {} > {quota}",
                cache.used_bytes()
            );
            assert!(cache.peak_bytes <= quota);
            assert_eq!(cache.hits + cache.misses, accesses);
        }
        assert!(cache.evictions > 0);
        assert!(cache.hits > 0);
    }

    #[test]
    fn lru_eviction_matches_reference_order_and_survives_retain_and_clear() {
        // 16x16 grid of 4x4 tiles (64 bytes each); quota holds 8 tiles.
        let grid = TileGrid::new(64, 64, 4);
        let decoder = RegionDecoder::new(64, 64, vec![0_u8; 64 * 64 * 4]).unwrap();
        let tile_bytes = 4 * 4 * 4;
        let capacity = 8;
        let mut cache = TileCache::new(grid, decoder, capacity * tile_bytes);
        let mut model: VecDeque<(u32, u32)> = VecDeque::new();

        let mut state: u64 = 0xD1B5_4A32_D192_ED03;
        for step in 0..400 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let key = ((state & 15) as u32, ((state >> 4) & 15) as u32);
            cache.with_tile(key.0, key.1, |_| {}).unwrap();
            if let Some(pos) = model.iter().position(|k| *k == key) {
                model.remove(pos);
            }
            model.push_back(key);
            while model.len() > capacity {
                model.pop_front();
            }
            assert_eq!(cache.lru.len(), cache.map.len(), "step {step}");
            assert!(cache.used_bytes() <= capacity * tile_bytes);
            if step % 25 == 0 {
                let mut expected: Vec<(u32, u32)> = model.iter().copied().collect();
                expected.sort_unstable();
                assert_eq!(cache.resident_keys(), expected, "step {step}");
            }
        }

        // retain_tiles must prune the LRU index alongside the map, otherwise a later
        // eviction would try to remove a stale tick and break the sorted order.
        let removed = cache.retain_tiles(|tx, _| tx % 2 == 0);
        assert!(removed > 0);
        assert_eq!(cache.lru.len(), cache.map.len());
        assert!(cache.resident_keys().iter().all(|(tx, _)| tx % 2 == 0));
        for (tick, _) in cache.lru.iter() {
            assert_eq!(
                cache.map.values().filter(|t| t.last_used == *tick).count(),
                1
            );
        }
        for step in 0..40 {
            let key = ((step * 3) % 16, (step * 5) % 16);
            cache.with_tile(key.0, key.1, |_| {}).unwrap();
            assert_eq!(cache.lru.len(), cache.map.len());
            assert!(cache.used_bytes() <= capacity * tile_bytes);
        }

        cache.clear();
        assert!(cache.lru.is_empty());
        assert_eq!(cache.used_bytes(), 0);
        cache.with_tile(0, 0, |_| {}).unwrap();
        assert_eq!(cache.resident_keys(), vec![(0, 0)]);
    }

    #[test]
    fn tile_larger_than_quota_is_rejected_without_corrupting_the_cache() {
        let (grid, decoder) = solid_2x2_image();
        let tile_bytes = 512 * 512 * 4;
        let mut cache = TileCache::new(grid, decoder, tile_bytes / 2);
        let err = cache.with_tile(0, 0, |_| {}).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert_eq!(cache.used_bytes(), 0);
        assert!(cache.is_empty());
        assert_eq!(cache.misses, 1);
    }

    #[test]
    fn out_of_range_tile_is_rejected() {
        let (grid, decoder) = solid_2x2_image();
        let mut cache = TileCache::new(grid, decoder, 4 * 1024 * 1024);
        let err = cache.with_tile(5, 0, |_| {}).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    /// Spike regression for eviction-before-draw holes: four visible tiles in a quota of
    /// two tiles. Each tile is drawn inside `with_tile` (load → draw → release), so
    /// evicting it for the next tile cannot leave a hole: every pixel in the image area
    /// gets tile data and all four quadrant colours are present.
    #[test]
    fn load_draw_release_prevents_eviction_holes() {
        let (grid, decoder) = solid_2x2_image();
        let tile_bytes = 512 * 512 * 4;
        let mut cache = TileCache::new(grid, decoder, 2 * tile_bytes);

        let (fb_w, fb_h) = (900_u32, 900_u32);
        let mut vp = Viewport::new(1024, 1024);
        vp.zoom = 3.0;
        vp.center_x = 512.13;
        vp.center_y = 512.07;
        let mut fb = Framebuffer::new(fb_w, fb_h);
        fb.clear(BACKGROUND_RGB);

        let range = vp
            .visible_tile_range(512, 1024, 1024, fb_w, fb_h, 1.0)
            .expect("image is visible");
        assert_eq!(range, (0, 0, 1, 1), "all four tiles are visible");
        for ty in range.1..=range.3 {
            for tx in range.0..=range.2 {
                cache
                    .with_tile(tx, ty, |tile| blit_tile(&mut fb, &vp, tile.as_ref(), 1.0))
                    .unwrap()
                    .expect("visible tile has a destination rect");
            }
        }

        assert!(cache.peak_bytes <= 2 * tile_bytes, "quota exceeded");
        assert!(cache.evictions > 0, "quota must force evictions");
        // No background pixel remains inside the image area.
        let bg = [BACKGROUND_RGB[0], BACKGROUND_RGB[1], BACKGROUND_RGB[2], 255];
        assert!(
            fb.rgba().as_chunks::<4>().0.iter().all(|px| *px != bg),
            "eviction left a hole in the framebuffer"
        );
        // One probe per tile quadrant: TL, TR, BL, BR.
        assert_eq!(fb.pixel(225, 225), Some([20, 30, 200, 255]));
        assert_eq!(fb.pixel(675, 225), Some([120, 30, 200, 255]));
        assert_eq!(fb.pixel(225, 675), Some([20, 130, 200, 255]));
        assert_eq!(fb.pixel(675, 675), Some([120, 130, 200, 255]));
    }

    #[test]
    fn streaming_draw_under_rotation_with_tiny_quota_has_no_holes() {
        let (grid, decoder) = solid_2x2_image();
        let tile_bytes = 512 * 512 * 4;
        let mut cache = TileCache::new(grid, decoder, tile_bytes); // one tile at a time

        let (fb_w, fb_h) = (640_u32, 480_u32);
        let mut vp = Viewport::new(1024, 1024);
        vp.rotation = Rotation::Cw90;
        vp.fit(1024, 1024, fb_w, fb_h, 2.0);
        let mut fb = Framebuffer::new(fb_w, fb_h);
        fb.clear(BACKGROUND_RGB);

        let range = vp
            .visible_tile_range(512, 1024, 1024, fb_w, fb_h, 2.0)
            .expect("image is visible");
        for ty in range.1..=range.3 {
            for tx in range.0..=range.2 {
                cache
                    .with_tile(tx, ty, |tile| blit_tile(&mut fb, &vp, tile.as_ref(), 2.0))
                    .unwrap();
            }
        }
        assert_eq!(cache.evictions, 3);
        assert_eq!(cache.used_bytes(), tile_bytes);
        let bg = [BACKGROUND_RGB[0], BACKGROUND_RGB[1], BACKGROUND_RGB[2], 255];
        for y in 0..fb_h {
            for x in 0..fb_w {
                let (ix, iy) = vp.fb_to_image(x as f32 + 0.5, y as f32 + 0.5, fb_w, fb_h, 2.0);
                let inside = (0.0..1024.0).contains(&ix) && (0.0..1024.0).contains(&iy);
                let got = fb.pixel(x, y).unwrap();
                if inside {
                    assert_ne!(got, bg, "hole at ({x}, {y})");
                } else {
                    assert_eq!(got, bg, "letterbox painted at ({x}, {y})");
                }
            }
        }
    }

    #[test]
    fn raw_tile_decoder_reads_spike_format_and_rejects_bad_files() {
        let dir = temp_dir("raw");
        // 600x300 image, 512 tiles: tile (0,0) is 512x300, tile (1,0) is 88x300.
        let grid = TileGrid::new(600, 300, 512);
        let (w0, h0) = grid.tile_dims(0, 0);
        let (w1, h1) = grid.tile_dims(1, 0);
        std::fs::write(
            dir.join("tile_0_0.rgba"),
            vec![7_u8; (w0 * h0 * 4) as usize],
        )
        .unwrap();
        std::fs::write(
            dir.join("tile_1_0.rgba"),
            vec![9_u8; (w1 * h1 * 4) as usize],
        )
        .unwrap();

        let mut decoder = RawTileDecoder::new(&dir);
        let t0 = decoder.decode_tile(&grid, 0, 0).unwrap();
        assert_eq!((t0.x, t0.y, t0.width, t0.height), (0, 0, 512, 300));
        assert_eq!(t0.byte_len(), (w0 * h0 * 4) as usize);
        let t1 = decoder.decode_tile(&grid, 1, 0).unwrap();
        assert_eq!((t1.x, t1.y, t1.width, t1.height), (512, 0, 88, 300));

        // Wrong byte count is a clear error, not a silently short tile.
        std::fs::write(dir.join("tile_0_1.rgba"), vec![0_u8; 16]).unwrap();
        let grid2 = TileGrid::new(600, 600, 512);
        let err = decoder.decode_tile(&grid2, 0, 1).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);

        // Out-of-range tile is rejected before touching the filesystem.
        let err = decoder.decode_tile(&grid, 2, 0).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn raw_tile_decoder_maps_tiles_and_evicts_without_corruption() {
        let dir = temp_dir("mapped");
        let grid = TileGrid::new(8, 4, 4);
        for tx in 0..2 {
            let mut pixels = vec![0_u8; 4 * 4 * 4];
            for (i, px) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                px[0] = (tx * 100 + i as u32) as u8;
                px[3] = 255;
            }
            std::fs::write(dir.join(format!("tile_{tx}_0.rgba")), pixels).unwrap();
        }

        let mut decoder = RawTileDecoder::new(&dir);
        let tile = decoder.decode_tile(&grid, 0, 0).unwrap();
        assert!(tile.rgba.is_mapped());
        assert_eq!(tile.rgba[0], 0);

        // Room for one tile: the second load evicts the first mapping, and reloading
        // the evicted tile returns the same pixels (no correctness regression).
        let mut cache = TileCache::new(grid, RawTileDecoder::new(&dir), 4 * 4 * 4);
        cache
            .with_tile(0, 0, |t| {
                assert!(t.rgba.is_mapped());
                assert_eq!(t.rgba[0], 0);
            })
            .unwrap();
        cache
            .with_tile(1, 0, |t| assert_eq!(t.rgba[0], 100))
            .unwrap();
        assert_eq!(cache.evictions, 1);
        cache.with_tile(0, 0, |t| assert_eq!(t.rgba[0], 0)).unwrap();
        assert_eq!(cache.evictions, 2);
        assert_eq!(cache.misses, 3);
        assert_eq!(cache.hits, 0);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn raw_tile_decoder_reuses_bounded_mmaps_across_clones() {
        let dir = temp_dir("reuse");
        let count = MAX_REUSED_MMAPS + 16;
        let grid = TileGrid::new((count as u32) * 4, 4, 4);
        for tx in 0..count {
            std::fs::write(
                dir.join(format!("tile_{tx}_0.rgba")),
                vec![tx as u8; 4 * 4 * 4],
            )
            .unwrap();
        }

        let mut decoder = RawTileDecoder::new(&dir);
        let mut clone = decoder.clone();
        let first = decoder.decode_tile(&grid, 0, 0).unwrap();
        assert!(first.rgba.is_mapped());
        assert_eq!(first.rgba[0], 0);

        // The mapping is shared by clones, so removing the file does not break a
        // repeated decode: no File::open + metadata + mmap for a reused tile.
        std::fs::remove_file(dir.join("tile_0_0.rgba")).unwrap();
        let reused = clone.decode_tile(&grid, 0, 0).unwrap();
        assert!(reused.rgba.is_mapped());
        assert_eq!(reused.rgba[0], 0);
        assert_eq!(decoder.mapped_len(), 1);

        // Decode more tiles than the reuse cap; the oldest mappings are dropped.
        for tx in 1..count {
            let tile = decoder.decode_tile(&grid, tx as u32, 0).unwrap();
            assert_eq!(tile.rgba[0], tx as u8);
        }
        assert_eq!(decoder.mapped_len(), MAX_REUSED_MMAPS);

        // (0,0) aged out of the bounded reuse cache, so now the missing file is
        // reported rather than silently served from an unbounded mapping leak.
        let err = decoder.decode_tile(&grid, 0, 0).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn region_decoder_rejects_mismatched_dimensions() {
        assert!(RegionDecoder::new(4, 4, vec![0; 4 * 4 * 4]).is_ok());
        assert!(RegionDecoder::new(4, 4, vec![0; 10]).is_err());
        let mut decoder = RegionDecoder::new(4, 4, vec![0; 4 * 4 * 4]).unwrap();
        let grid = TileGrid::new(8, 8, 4);
        let err = decoder.decode_tile(&grid, 0, 0).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn tile_grid_try_new_rejects_zero_huge_and_overflow_grids_without_panicking() {
        assert!(TileGrid::try_new(1024, 1024, 512).is_ok());
        assert!(TileGrid::try_new(1, 1, 512).is_ok());
        assert!(TileGrid::try_new(0, 100, 512).is_err());
        assert!(TileGrid::try_new(100, 0, 512).is_err());
        assert!(TileGrid::try_new(u32::MAX, u32::MAX, u32::MAX).is_err());
        assert!(TileGrid::try_new(65_536, 64, 512).is_err());
        assert!(TileGrid::try_new(1024, 1024, 0).is_err());
        assert!(TileGrid::try_new(1024, 1024, 8192 + 1).is_err());
        // 32768^2 / 1^2 = 1 billion 1x1 tiles: rejected by the tile-count cap.
        assert!(TileGrid::try_new(32_768, 32_768, 1).is_err());

        // Even directly constructed grids never overflow u32 tile_count / tile_origin.
        let extreme = TileGrid::new(u32::MAX - 7, u32::MAX - 7, 17);
        let _ = extreme.tile_count();
        let (ox, oy) = extreme.tile_origin(u32::MAX, u32::MAX);
        assert_eq!((ox, oy), (u32::MAX, u32::MAX));
    }
}
