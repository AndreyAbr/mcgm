pub use crate::anvil::parse_region_filename;
use crate::anvil::{
    read_level_player_and_world_spawn, resolve_dimension_region_dir, vanilla_dimension_id,
    visit_region_payloads, WorldCoords,
};
use serde::Deserialize;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};

/// Each Minecraft Anvil region file `r.<rx>.<rz>.mca` spans 32x32 chunks = 512x512 blocks.
pub const REGION_BLOCKS: i32 = 512;
pub const DEFAULT_MAX_CACHED_TILES: usize = 24;

#[derive(Debug, Clone)]
pub struct RegionMapTile {
    /// 512x512 top-down BGRA pixels (ready for Win32 GDI `StretchDIBits`, top-down row order).
    pub pixels_bgra: Vec<u8>,
    pub chunk_count: usize,
}

#[derive(Debug, Clone, Default)]
pub struct WorldMapMeta {
    pub dimension: String,
    pub region_dir: PathBuf,
    pub existing_regions: HashSet<(i32, i32)>,
    pub player_pos: Option<[f64; 3]>,
    pub world_spawn: Option<[f64; 3]>,
    pub is_nether: bool,
}

/// Interactive camera & rectangular selection state for the 2D top-down world map.
#[derive(Debug, Clone)]
pub struct MapViewport {
    pub center_x: f64,
    pub center_z: f64,
    /// Blocks per screen pixel (smaller = zoomed in, larger = zoomed out).
    pub blocks_per_px: f64,
    pub sel_min_x: i32,
    pub sel_max_x: i32,
    pub sel_min_z: i32,
    pub sel_max_z: i32,
    pub sel_min_y: i32,
    pub sel_max_y: i32,
    pub show_chunk_grid: bool,
    pub show_region_grid: bool,
}

impl Default for MapViewport {
    fn default() -> Self {
        Self {
            center_x: 0.0,
            center_z: 0.0,
            blocks_per_px: 1.0,
            sel_min_x: -64,
            sel_max_x: 63,
            sel_min_z: -64,
            sel_max_z: 63,
            sel_min_y: -64,
            sel_max_y: 192,
            show_chunk_grid: false,
            show_region_grid: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionHandle {
    None,
    Inside,
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl MapViewport {
    pub fn fit_selection(&mut self, w: i32, h: i32) {
        let c = self.to_coords();
        self.center_x = (c.min_x as f64 + c.max_x as f64 + 1.0) / 2.0;
        self.center_z = (c.min_z as f64 + c.max_z as f64 + 1.0) / 2.0;
        let dx = c.size_x() as f64 / w.max(1) as f64;
        let dz = c.size_z() as f64 / h.max(1) as f64;
        self.blocks_per_px = (dx.max(dz) * 1.3).clamp(0.125, 16.0);
    }

    pub fn world_to_screen(&self, wx: f64, wz: f64, view_w: i32, view_h: i32) -> (f64, f64) {
        let sx = (view_w as f64) * 0.5 + (wx - self.center_x) / self.blocks_per_px;
        let sy = (view_h as f64) * 0.5 + (wz - self.center_z) / self.blocks_per_px;
        (sx, sy)
    }

    pub fn screen_to_world(&self, sx: f64, sy: f64, view_w: i32, view_h: i32) -> (f64, f64) {
        let wx = self.center_x + (sx - (view_w as f64) * 0.5) * self.blocks_per_px;
        let wz = self.center_z + (sy - (view_h as f64) * 0.5) * self.blocks_per_px;
        (wx, wz)
    }

    pub fn zoom_at(&mut self, sx: f64, sy: f64, wheel_steps: f64, view_w: i32, view_h: i32) {
        let (wx_before, wz_before) = self.screen_to_world(sx, sy, view_w, view_h);
        let factor = 0.82_f64.powf(wheel_steps);
        self.blocks_per_px = (self.blocks_per_px * factor).clamp(0.125, 16.0);
        let (wx_after, wz_after) = self.screen_to_world(sx, sy, view_w, view_h);
        self.center_x += wx_before - wx_after;
        self.center_z += wz_before - wz_after;
    }

    pub fn pan_by_pixels(&mut self, dx_px: f64, dy_px: f64) {
        self.center_x -= dx_px * self.blocks_per_px;
        self.center_z -= dy_px * self.blocks_per_px;
    }

    pub fn visible_region_bounds(&self, view_w: i32, view_h: i32) -> (i32, i32, i32, i32) {
        let (w0x, w0z) = self.screen_to_world(0.0, 0.0, view_w, view_h);
        let (w1x, w1z) = self.screen_to_world(view_w as f64, view_h as f64, view_w, view_h);
        let min_rx = (w0x.floor() as i32).div_euclid(REGION_BLOCKS);
        // The right and bottom edges are exclusive, even at negative region boundaries.
        let max_rx = (w1x.ceil() as i32).saturating_sub(1).div_euclid(REGION_BLOCKS);
        let min_rz = (w0z.floor() as i32).div_euclid(REGION_BLOCKS);
        let max_rz = (w1z.ceil() as i32).saturating_sub(1).div_euclid(REGION_BLOCKS);
        (min_rx, min_rz, max_rx, max_rz)
    }

    pub fn set_from_coords(&mut self, c: WorldCoords) {
        let n = c.normalized();
        self.sel_min_x = n.min_x;
        self.sel_max_x = n.max_x;
        self.sel_min_y = n.min_y;
        self.sel_max_y = n.max_y;
        self.sel_min_z = n.min_z;
        self.sel_max_z = n.max_z;
    }

    pub fn to_coords(&self) -> WorldCoords {
        WorldCoords {
            min_x: self.sel_min_x.min(self.sel_max_x),
            min_y: self.sel_min_y.min(self.sel_max_y),
            min_z: self.sel_min_z.min(self.sel_max_z),
            max_x: self.sel_min_x.max(self.sel_max_x),
            max_y: self.sel_min_y.max(self.sel_max_y),
            max_z: self.sel_min_z.max(self.sel_max_z),
        }
    }

    /// Quick-selects a square region of `size_blocks x size_blocks` around `(cx, cz)`.
    pub fn apply_quick_square(&mut self, cx: i32, cz: i32, size_blocks: i32) {
        let half = (size_blocks / 2).max(1);
        self.sel_min_x = cx - half;
        self.sel_max_x = self.sel_min_x + size_blocks - 1;
        self.sel_min_z = cz - half;
        self.sel_max_z = self.sel_min_z + size_blocks - 1;
    }

    pub fn hit_test_handle(&self, sx: f64, sy: f64, view_w: i32, view_h: i32) -> SelectionHandle {
        let c = self.to_coords();
        let (x0, y0) = self.world_to_screen(c.min_x as f64, c.min_z as f64, view_w, view_h);
        let (x1, y1) = self.world_to_screen((c.max_x + 1) as f64, (c.max_z + 1) as f64, view_w, view_h);
        let tol = 7.0;
        let near_l = (sx - x0).abs() <= tol && sy >= y0 - tol && sy <= y1 + tol;
        let near_r = (sx - x1).abs() <= tol && sy >= y0 - tol && sy <= y1 + tol;
        let near_t = (sy - y0).abs() <= tol && sx >= x0 - tol && sx <= x1 + tol;
        let near_b = (sy - y1).abs() <= tol && sx >= x0 - tol && sx <= x1 + tol;
        match (near_l, near_r, near_t, near_b) {
            (true, _, true, _) => SelectionHandle::TopLeft,
            (_, true, true, _) => SelectionHandle::TopRight,
            (true, _, _, true) => SelectionHandle::BottomLeft,
            (_, true, _, true) => SelectionHandle::BottomRight,
            (true, _, _, _) => SelectionHandle::Left,
            (_, true, _, _) => SelectionHandle::Right,
            (_, _, true, _) => SelectionHandle::Top,
            (_, _, _, true) => SelectionHandle::Bottom,
            _ => {
                if sx >= x0 && sx <= x1 && sy >= y0 && sy <= y1 {
                    SelectionHandle::Inside
                } else {
                    SelectionHandle::None
                }
            }
        }
    }
}

/// Scans an Anvil dimension folder (read-only) for existing `r.<rx>.<rz>.mca` files and player/world markers.
pub fn scan_world_map_meta(world_dir: &Path, dimension: &str) -> Result<WorldMapMeta, String> {
    let region_dir = resolve_dimension_region_dir(world_dir, dimension)?;
    let mut existing_regions = HashSet::new();
    if let Ok(rd) = std::fs::read_dir(&region_dir) {
        for entry in rd.flatten() {
            let fname = entry.file_name();
            let s = fname.to_string_lossy();
            if let Some((rx, rz)) = parse_region_filename(&s) {
                if entry.metadata().map(|m| m.len() >= 8192).unwrap_or(false) {
                    existing_regions.insert((rx, rz));
                }
            }
        }
    }
    let (player_pos, world_spawn) = read_level_player_and_world_spawn(world_dir);

    Ok(WorldMapMeta {
        dimension: dimension.to_string(),
        region_dir,
        existing_regions,
        player_pos,
        world_spawn,
        is_nether: vanilla_dimension_id(dimension) == Some("minecraft:the_nether"),
    })
}

#[derive(Deserialize)]
struct MapChunkNbt {
    #[serde(default, rename = "sections")]
    sections_new: Option<Vec<MapSectionNbt>>,
    #[serde(default, rename = "Level")]
    level: Option<MapLegacyLevel>,
}

#[derive(Deserialize)]
struct MapLegacyLevel {
    #[serde(default, rename = "Sections")]
    sections: Vec<MapSectionNbt>,
}

#[derive(Deserialize)]
struct MapSectionNbt {
    #[serde(rename = "Y")]
    y: i8,
    #[serde(default)]
    block_states: Option<MapBlockStates>,
    #[serde(default, rename = "Palette")]
    legacy_palette: Option<Vec<MapPaletteEntry>>,
    #[serde(default, rename = "BlockStates")]
    legacy_data: Option<fastnbt::LongArray>,
}

#[derive(Deserialize)]
struct MapBlockStates {
    #[serde(default)]
    palette: Vec<MapPaletteEntry>,
    #[serde(default)]
    data: Option<fastnbt::LongArray>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum MapPaletteEntry {
    Compound {
        #[serde(rename = "Name", alias = "id", alias = "")]
        name: String,
    },
    Plain(String),
}

impl MapPaletteEntry {
    fn name(&self) -> &str {
        match self {
            Self::Compound { name } | Self::Plain(name) => name,
        }
    }
}

fn is_map_transparent_air(name: &str) -> bool {
    let s = name.rsplit(':').next().unwrap_or(name);
    matches!(
        s,
        "air" | "cave_air" | "void_air" | "barrier" | "light" | "structure_void"
    )
}

/// Fast top-down Minecraft surface color palette `[R, G, B]` for interactive world map rendering.
pub fn block_surface_rgb(name: &str) -> [u8; 3] {
    let s = name.rsplit(':').next().unwrap_or(name);
    if s == "water" || s == "flowing_water" || s.contains("kelp") || s.contains("seagrass") {
        return [48, 108, 214];
    }
    if s == "lava" || s == "flowing_lava" || s == "magma_block" {
        return [232, 92, 24];
    }
    if s == "ice" || s == "packed_ice" || s == "blue_ice" || s == "frosted_ice" {
        return [154, 198, 246];
    }
    if s.contains("snow") || s == "powder_snow" {
        return [240, 246, 252];
    }
    if s.contains("grass_block") || s == "moss_block" || s == "moss_carpet" {
        return [102, 166, 72];
    }
    if s.contains("leaves") {
        if s.contains("cherry") {
            return [230, 152, 184];
        }
        if s.contains("spruce") || s.contains("pine") {
            return [62, 106, 68];
        }
        if s.contains("birch") {
            return [112, 162, 76];
        }
        return [68, 134, 54];
    }
    if s.contains("sand") && !s.contains("soul") {
        if s.contains("red_sand") {
            return [196, 114, 62];
        }
        return [222, 206, 154];
    }
    if s.contains("dirt") || s.contains("podzol") || s.contains("mud") || s == "farmland" {
        return [142, 102, 70];
    }
    if s.contains("terracotta") || s.contains("clay") {
        return [176, 112, 86];
    }
    if s.contains("planks") || s.contains("log") || s.contains("wood") || s.contains("fence") {
        return [154, 118, 74];
    }
    if s.contains("brick") {
        return [168, 88, 76];
    }
    if s.contains("concrete") || s.contains("wool") || s.contains("carpet") {
        if s.contains("white") {
            return [232, 232, 232];
        }
        if s.contains("red") {
            return [184, 56, 52];
        }
        if s.contains("blue") || s.contains("cyan") {
            return [68, 112, 188];
        }
        if s.contains("yellow") || s.contains("orange") {
            return [222, 182, 68];
        }
        if s.contains("green") || s.contains("lime") {
            return [92, 156, 68];
        }
        return [162, 162, 168];
    }
    if s.contains("netherrack") || s.contains("crimson") || s.contains("nether_brick") {
        return [122, 48, 48];
    }
    if s.contains("warped") {
        return [48, 134, 128];
    }
    if s.contains("end_stone") {
        return [218, 214, 158];
    }
    if s.contains("deepslate") || s.contains("obsidian") || s.contains("basalt") || s.contains("blackstone") {
        return [68, 70, 78];
    }
    if s.contains("glass") {
        return [182, 214, 228];
    }
    if s.contains("iron") || s.contains("brass") || s.contains("copper") || s.contains("gold") {
        return [196, 174, 122];
    }
    if s.contains("stone") || s.contains("gravel") || s.contains("cobble") || s.contains("andesite") || s.contains("diorite") || s.contains("granite") {
        return [126, 128, 132];
    }
    // Distinct warm-slate tint for modded/building blocks so structures stand out clearly
    if !name.starts_with("minecraft:") {
        return [186, 152, 116];
    }
    [134, 138, 142]
}

fn decode_chunk_top_surface(
    raw_nbt: &[u8],
    is_nether: bool,
) -> Option<[([u8; 3], i16); 256]> {
    let chunk: MapChunkNbt = fastnbt::from_bytes(raw_nbt).ok()?;
    let mut sections: Vec<&MapSectionNbt> = if let Some(ref s) = chunk.sections_new {
        s.iter().collect()
    } else {
        let lvl = chunk.level.as_ref()?;
        lvl.sections.iter().collect()
    };
    // Highest section first so we stop as soon as all 256 columns are filled
    sections.sort_by_key(|a| std::cmp::Reverse(a.y));

    let mut cols = [([28u8, 30u8, 36u8], i16::MIN); 256];
    let mut filled = [false; 256];
    let mut remaining = 256usize;
    let max_allowed_y = if is_nether { 120i32 } else { i32::MAX };

    for sec in sections {
        if remaining == 0 {
            break;
        }
        let sec_base_y = (sec.y as i32) * 16;
        if sec_base_y > max_allowed_y {
            continue;
        }

        let (palette, data_opt): (&[MapPaletteEntry], Option<&[i64]>) =
            if let Some(ref bs) = sec.block_states {
                (&bs.palette, bs.data.as_deref())
            } else if let Some(ref pal) = sec.legacy_palette {
                (pal, sec.legacy_data.as_deref())
            } else {
                continue;
            };

        if palette.is_empty() {
            continue;
        }
        if palette.len() == 1 {
            if !is_map_transparent_air(palette[0].name()) {
                let top_y = (sec_base_y + 15).min(max_allowed_y) as i16;
                let rgb = block_surface_rgb(palette[0].name());
                for i in 0..256 {
                    if !filled[i] {
                        cols[i] = (rgb, top_y);
                        filled[i] = true;
                        remaining -= 1;
                    }
                }
            }
            continue;
        }

        let Some(data) = data_opt else {
            continue;
        };
        let bits = (palette.len() - 1).ilog2().max(3) as usize + 1; // min 4 bits
        let bits = bits.max(4);
        let mask = (1u64 << bits) - 1;
        let per_long = 64 / bits;
        if per_long == 0 {
            continue;
        }
        let is_padded = data.len() == 4096usize.div_ceil(per_long);
        let pal_lut: Vec<(bool, [u8; 3])> = palette
            .iter()
            .map(|e| (is_map_transparent_air(e.name()), block_surface_rgb(e.name())))
            .collect();

        let top_ly = max_allowed_y.saturating_sub(sec_base_y).clamp(0, 15) as usize;
        for ly in (0..=top_ly).rev() {
            if remaining == 0 {
                break;
            }
            let y_world = (sec_base_y + ly as i32) as i16;
            for lz in 0..16usize {
                for lx in 0..16usize {
                    let col_idx = lz * 16 + lx;
                    if filled[col_idx] {
                        continue;
                    }
                    let idx = (ly << 8) | (lz << 4) | lx;
                    let pal_idx = if is_padded {
                        let li = idx / per_long;
                        let bit_off = (idx % per_long) * bits;
                        if li >= data.len() {
                            continue;
                        }
                        (((data[li] as u64) >> bit_off) & mask) as usize
                    } else {
                        let bit_pos = idx * bits;
                        let li = bit_pos / 64;
                        let bit_off = bit_pos % 64;
                        if li >= data.len() {
                            continue;
                        }
                        let mut val = ((data[li] as u64) >> bit_off) & mask;
                        if bit_off + bits > 64 && li + 1 < data.len() {
                            let spill = 64 - bit_off;
                            val |= ((data[li + 1] as u64) << spill) & mask;
                        }
                        val as usize
                    };
                    if let Some(&(is_air, rgb)) = pal_lut.get(pal_idx) {
                        if !is_air {
                            cols[col_idx] = (rgb, y_world);
                            filled[col_idx] = true;
                            remaining -= 1;
                        }
                    }
                }
            }
        }
    }

    Some(cols)
}

/// Renders one `r.<rx>.<rz>.mca` region file read-only into a `512x512` BGRA surface tile.
pub fn render_region_tile(region_path: &Path, is_nether: bool) -> Option<RegionMapTile> {
    let mut rgb_grid = vec![[22u8, 25u8, 31u8]; 512 * 512];
    let mut height_grid = vec![i16::MIN; 512 * 512];
    let mut chunk_count = 0;
    visit_region_payloads(
        region_path,
        None,
        &mut Vec::new(),
        |nbt| decode_chunk_top_surface(nbt, is_nether),
        |cx, cz, cols| {
            chunk_count += 1;
            let x0 = cx.rem_euclid(32) as usize * 16;
            let z0 = cz.rem_euclid(32) as usize * 16;
            for (lz, row) in cols.chunks(16).enumerate() {
                let start = (z0 + lz) * 512 + x0;
                for (lx, &(rgb, h)) in row.iter().enumerate() {
                    rgb_grid[start + lx] = rgb;
                    height_grid[start + lx] = h;
                }
            }
            true
        },
    )?;

    // Apply subtle north-west topographic height shading and write BGRA pixels
    let mut pixels_bgra = vec![0u8; 512 * 512 * 4];
    for z in 0..512usize {
        for x in 0..512usize {
            let idx = z * 512 + x;
            let h = height_grid[idx];
            let [r, g, b] = rgb_grid[idx];
            let shade = if h == i16::MIN {
                1.0f32
            } else {
                let h_n = if z > 0 && height_grid[(z - 1) * 512 + x] != i16::MIN {
                    height_grid[(z - 1) * 512 + x]
                } else {
                    h
                };
                let h_w = if x > 0 && height_grid[z * 512 + (x - 1)] != i16::MIN {
                    height_grid[z * 512 + (x - 1)]
                } else {
                    h
                };
                let slope = ((h - h_n) + (h - h_w)) as f32;
                (1.0 + (slope * 0.045).clamp(-0.24, 0.22)).clamp(0.72, 1.22)
            };
            let o = idx * 4;
            pixels_bgra[o] = ((b as f32 * shade).clamp(0.0, 255.0)) as u8;
            pixels_bgra[o + 1] = ((g as f32 * shade).clamp(0.0, 255.0)) as u8;
            pixels_bgra[o + 2] = ((r as f32 * shade).clamp(0.0, 255.0)) as u8;
            pixels_bgra[o + 3] = 255;
        }
    }

    Some(RegionMapTile {
        pixels_bgra,
        chunk_count,
    })
}

/// Bounded LRU tile cache + background async loader with generation-based cancellation.
pub struct WorldMapEngine {
    generation: Arc<AtomicU64>,
    cache: Arc<Mutex<TileLruCache>>,
    in_flight: Arc<Mutex<HashSet<(i32, i32)>>>,
    req_tx: mpsc::Sender<TileRequest>,
    pub meta: Option<WorldMapMeta>,
}

struct TileRequest {
    generation: u64,
    region_path: PathBuf,
    rx: i32,
    rz: i32,
    is_nether: bool,
    on_ready: Option<Arc<dyn Fn() + Send + Sync>>,
}

struct TileLruCache {
    max_entries: usize,
    map: HashMap<(i32, i32), Arc<RegionMapTile>>,
    order: VecDeque<(i32, i32)>,
}

impl TileLruCache {
    fn new(max_entries: usize) -> Self {
        Self {
            max_entries: max_entries.max(4),
            map: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
    }

    fn get(&mut self, key: (i32, i32)) -> Option<Arc<RegionMapTile>> {
        let hit = self.map.get(&key)?.clone();
        if let Some(pos) = self.order.iter().position(|k| *k == key) {
            self.order.remove(pos);
            self.order.push_back(key);
        }
        Some(hit)
    }

    fn insert(&mut self, key: (i32, i32), tile: Arc<RegionMapTile>) {
        if self.map.contains_key(&key) {
            if let Some(pos) = self.order.iter().position(|k| *k == key) {
                self.order.remove(pos);
            }
        } else if self.map.len() >= self.max_entries {
            if let Some(old) = self.order.pop_front() {
                self.map.remove(&old);
            }
        }
        self.map.insert(key, tile);
        self.order.push_back(key);
    }
}

impl WorldMapEngine {
    pub fn new(max_cached_tiles: usize) -> Self {
        let generation = Arc::new(AtomicU64::new(1));
        let cache = Arc::new(Mutex::new(TileLruCache::new(max_cached_tiles)));
        let in_flight = Arc::new(Mutex::new(HashSet::new()));
        let (req_tx, req_rx) = mpsc::channel::<TileRequest>();

        let gen_bg = Arc::clone(&generation);
        let cache_bg = Arc::clone(&cache);
        let flight_bg = Arc::clone(&in_flight);
        std::thread::spawn(move || {
            while let Ok(req) = req_rx.recv() {
                if gen_bg.load(Ordering::Acquire) != req.generation {
                    continue;
                }
                let tile_opt = render_region_tile(&req.region_path, req.is_nether);
                if gen_bg.load(Ordering::Acquire) == req.generation {
                    if let Some(tile) = tile_opt {
                        if let Ok(mut c) = cache_bg.lock() {
                            c.insert((req.rx, req.rz), Arc::new(tile));
                        }
                    }
                    if let Ok(mut fl) = flight_bg.lock() {
                        fl.remove(&(req.rx, req.rz));
                    }
                    if let Some(cb) = req.on_ready {
                        cb();
                    }
                }
            }
        });

        Self {
            generation,
            cache,
            in_flight,
            req_tx,
            meta: None,
        }
    }

    /// Cancels all pending background tile decodes and switches to a new world/dimension.
    pub fn set_world(&mut self, world_dir: &Path, dimension: &str) -> Result<&WorldMapMeta, String> {
        self.generation.fetch_add(1, Ordering::AcqRel);
        if let Ok(mut c) = self.cache.lock() {
            c.clear();
        }
        if let Ok(mut fl) = self.in_flight.lock() {
            fl.clear();
        }
        let meta = scan_world_map_meta(world_dir, dimension)?;
        self.meta = Some(meta);
        Ok(self.meta.as_ref().unwrap())
    }

    pub fn get_cached_tile(&self, rx: i32, rz: i32) -> Option<Arc<RegionMapTile>> {
        self.cache.lock().ok()?.get((rx, rz))
    }

    /// Requests asynchronous loading of visible existing regions only (skips cached/in-flight/non-existent).
    pub fn request_visible_regions(
        &self,
        min_rx: i32,
        min_rz: i32,
        max_rx: i32,
        max_rz: i32,
        on_ready: Option<Arc<dyn Fn() + Send + Sync>>,
    ) {
        let Some(ref meta) = self.meta else {
            return;
        };
        let cur_gen = self.generation.load(Ordering::Acquire);
        for rz in min_rz..=max_rz {
            for rx in min_rx..=max_rx {
                if !meta.existing_regions.contains(&(rx, rz)) {
                    continue;
                }
                if self.cache.lock().ok().is_some_and(|c| c.map.contains_key(&(rx, rz))) {
                    continue;
                }
                let inserted = self
                    .in_flight
                    .lock()
                    .ok()
                    .is_some_and(|mut fl| fl.insert((rx, rz)));
                if !inserted {
                    continue;
                }
                let path = meta.region_dir.join(format!("r.{}.{}.mca", rx, rz));
                let _ = self.req_tx.send(TileRequest {
                    generation: cur_gen,
                    region_path: path,
                    rx,
                    rz,
                    is_nether: meta.is_nether,
                    on_ready: on_ready.clone(),
                });
            }
        }
    }

    pub fn cached_tile_count(&self) -> usize {
        self.cache.lock().map(|c| c.map.len()).unwrap_or(0)
    }

    pub fn cached_chunk_count(&self) -> usize {
        self.cache
            .lock()
            .map(|c| c.map.values().map(|t| t.chunk_count).sum())
            .unwrap_or(0)
    }
}

#[test]
fn visible_bounds_exclude_regions_past_the_last_pixel() {
    let mut view = MapViewport {
        center_x: 256.0,
        center_z: -256.0,
        ..Default::default()
    };
    assert_eq!(view.visible_region_bounds(512, 512), (0, -1, 0, -1));
    view.center_x -= 0.25;
    view.center_z += 0.25;
    assert_eq!(view.visible_region_bounds(512, 512), (-1, -1, 0, 0));
}

#[test]
fn nether_aliases_apply_the_preview_height_limit() {
    let world = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(world.path().join("DIM-1/region")).unwrap();
    for alias in ["-1", "DIM_NETHER", "minecraft:the_nether"] {
        assert!(scan_world_map_meta(world.path(), alias).unwrap().is_nether);
    }
}

#[test]
fn preview_reads_string_and_compound_palettes_in_one_chunk() {
    let mut words = vec![0_i64; 256];
    words[240] = 0x21; // First two blocks at local Y = 15.
    let chunk = fastnbt::nbt!({
        "sections": [
            {"Y": 3_i8, "block_states": {"palette": ["minecraft:stone"]}},
            {"Y": 4_i8, "block_states": {
                "palette": [
                    {"": "minecraft:air"},
                    {"id": "minecraft:oak_leaves", "properties": {"distance": "1"}},
                    {"Name": "minecraft:grass_block"}
                ],
                "data": fastnbt::LongArray::new(words)
            }}
        ]
    });
    let cols = decode_chunk_top_surface(&fastnbt::to_bytes(&chunk).unwrap(), false).unwrap();
    assert_eq!(cols[0], (block_surface_rgb("minecraft:oak_leaves"), 79));
    assert_eq!(cols[1], (block_surface_rgb("minecraft:grass_block"), 79));
    assert_eq!(cols[2], (block_surface_rgb("minecraft:stone"), 63));
}

#[test]
fn preview_reads_external_chunks_across_batches_in_negative_regions() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("r.-1.2.mca");
    let nbt = fastnbt::to_bytes(&fastnbt::nbt!({
        "sections": [{"Y": 4_i8, "block_states": {"palette": ["minecraft:grass_block"]}}]
    })).unwrap();
    let mut mca = vec![0; 35 * 4096];
    for slot in 0..33 {
        let sector = slot + 2;
        mca[slot * 4..slot * 4 + 4].copy_from_slice(&[0, 0, sector as u8, 1]);
        let offset = sector * 4096;
        if slot < 31 {
            let len = (nbt.len() + 1) as u32;
            mca[offset..offset + 4].copy_from_slice(&len.to_be_bytes());
            mca[offset + 4] = 3;
            mca[offset + 5..offset + 5 + nbt.len()].copy_from_slice(&nbt);
        } else {
            mca[offset..offset + 5].copy_from_slice(&[0, 0, 0, 1, 0x83]);
        }
    }
    std::fs::write(&path, mca).unwrap();
    // Slot 31 is missing. Slot 32 starts the next row and the next batch.
    std::fs::write(dir.path().join("c.-32.65.mcc"), nbt).unwrap();
    let tile = render_region_tile(&path, false).unwrap();
    let pixel = |x: usize, z: usize| {
        let offset = (z * 512 + x) * 4;
        &tile.pixels_bgra[offset..offset + 4]
    };
    assert_eq!(tile.chunk_count, 32);
    assert_eq!(pixel(0, 0), [72, 166, 102, 255]);
    assert_eq!(pixel(496, 0), [31, 25, 22, 255]);
    assert_eq!(pixel(0, 16), pixel(0, 0));
}

#[test]
fn fit_keeps_selection_centered_with_margin() {
    let mut view = MapViewport::default();
    for size in [64, 128, 256, 512] {
        view.apply_quick_square(-175, 14, size);
        view.fit_selection(960, 590);
        let c = view.to_coords();
        assert_eq!((view.center_x, view.center_z), (-175.0, 14.0));
        assert_eq!((c.size_x(), c.size_z()), (size as usize, size as usize));
        let (x, y) = view.world_to_screen(c.min_x as f64, c.min_z as f64, 960, 590);
        assert!(x > 0.0 && y > 0.0);
    }
}
