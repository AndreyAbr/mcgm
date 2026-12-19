use crate::anvil::BlockState;
use image::{ImageBuffer, Rgba, RgbaImage};
use rayon::prelude::*;
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use zip::ZipArchive;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum FaceDir {
    Up,
    Down,
    North,
    South,
    East,
    West,
}

impl FaceDir {
    pub fn from_str(s: &str) -> Option<Self> {
        match s.to_lowercase().as_str() {
            "up" | "top" => Some(Self::Up),
            "down" | "bottom" => Some(Self::Down),
            "north" => Some(Self::North),
            "south" => Some(Self::South),
            "east" => Some(Self::East),
            "west" => Some(Self::West),
            _ => None,
        }
    }


    pub fn rotate_xyz(self, rot_x: i32, rot_y: i32, rot_z: i32) -> Self {
        let mut dir = self;
        let steps_x = rot_x.rem_euclid(360) / 90;
        for _ in 0..steps_x {
            dir = match dir {
                Self::Up => Self::North,
                Self::North => Self::Down,
                Self::Down => Self::South,
                Self::South => Self::Up,
                other => other,
            };
        }
        let steps_y = rot_y.rem_euclid(360) / 90;
        for _ in 0..steps_y {
            dir = match dir {
                Self::North => Self::East,
                Self::East => Self::South,
                Self::South => Self::West,
                Self::West => Self::North,
                other => other,
            };
        }
        let steps_z = rot_z.rem_euclid(360) / 90;
        for _ in 0..steps_z {
            dir = match dir {
                Self::Up => Self::East,
                Self::East => Self::Down,
                Self::Down => Self::West,
                Self::West => Self::Up,
                other => other,
            };
        }
        dir
    }

    pub fn offset(self) -> [i32; 3] {
        match self {
            Self::Up => [0, 1, 0],
            Self::Down => [0, -1, 0],
            Self::North => [0, 0, -1],
            Self::South => [0, 0, 1],
            Self::East => [1, 0, 0],
            Self::West => [-1, 0, 0],
        }
    }
}

#[derive(Debug, Clone)]
pub struct ModelFace {
    pub uv: Option<[f32; 4]>, // [u1, v1, u2, v2] in 0..16
    pub texture: String,      // canonical "ns:path"
    pub rotation: i32,
    pub tint_index: Option<i32>,
    pub cullface: Option<FaceDir>,
}

#[derive(Debug, Clone)]
pub struct ModelRotation {
    pub origin: [f32; 3], // 0..16
    pub axis: char,       // 'x', 'y', 'z'
    pub angle: f32,
    pub rescale: bool,
    pub euler_xyz: Option<[f32; 3]>, // MC 1.21.11+ multi-axis rotation { x, y, z }
}

#[derive(Debug, Clone)]
pub struct ModelElement {
    pub from: [f32; 3], // 0..16
    pub to: [f32; 3],   // 0..16
    pub rotation: Option<ModelRotation>,
    pub faces: std::collections::BTreeMap<FaceDir, ModelFace>,
    pub rot_x: i32,
    pub rot_y: i32,
    pub rot_z: i32,
    pub uvlock: bool,
}

#[derive(Debug, Clone)]
pub struct ObjTri {
    pub positions: [[f32; 3]; 3], // MC 0..1 block local space
    pub uvs: [[f32; 2]; 3],
    pub normals: [[f32; 3]; 3],
    pub texture: String, // canonical "ns:path"
}

#[derive(Debug, Clone)]
pub struct AnimatedStrip {
    pub frames: Vec<RgbaImage>,
    pub fps: f32,
}

#[derive(Debug, Clone)]
pub enum ResolvedBlockModel {
    Elements(Vec<ModelElement>),
    Obj(Vec<ObjTri>),
    Empty,
}

#[derive(Debug, Deserialize)]
struct BlockstateJson {
    #[serde(default)]
    variants: Option<HashMap<String, serde_json::Value>>,
    #[serde(default)]
    multipart: Option<Vec<MultipartCase>>,
}

#[derive(Debug, Deserialize)]
struct MultipartCase {
    #[serde(default)]
    when: Option<serde_json::Value>,
    apply: serde_json::Value,
}

#[derive(Debug, Deserialize, Default)]
struct ModelJson {
    #[serde(default)]
    parent: Option<String>,
    #[serde(default)]
    textures: HashMap<String, String>,
    #[serde(default)]
    elements: Option<Vec<RawElement>>,
    #[serde(default)]
    model: Option<String>, // forge:obj / fabric obj
    #[serde(default, alias = "flip-v", alias = "flip_v")]
    flip_v: bool,
    #[serde(default)]
    children: Option<HashMap<String, ModelJson>>, // forge:composite / fabric multipart-like children
}

#[derive(Debug, Deserialize)]
struct RawElement {
    from: [f32; 3],
    to: [f32; 3],
    #[serde(default)]
    rotation: Option<RawRotation>,
    #[serde(default)]
    faces: HashMap<String, RawFace>,
}

#[derive(Debug, Deserialize)]
struct RawRotation {
    origin: [f32; 3],
    #[serde(default)]
    axis: Option<String>,
    #[serde(default)]
    angle: f32,
    #[serde(default)]
    x: f32,
    #[serde(default)]
    y: f32,
    #[serde(default)]
    z: f32,
    #[serde(default)]
    rescale: bool,
}

#[derive(Debug, Deserialize)]
struct RawFace {
    #[serde(default)]
    uv: Option<[f32; 4]>,
    texture: String,
    #[serde(default)]
    rotation: i32,
    #[serde(default)]
    tintindex: Option<i32>,
    #[serde(default)]
    cullface: Option<String>,
}

enum AssetLoc {
    Inline(Arc<[u8]>),
    Zip { source_idx: usize, entry_idx: usize },
    File(PathBuf),
}

pub struct TextureHashInputs {
    pub path: String,
    pub png_bytes: Arc<[u8]>,
    pub mcmeta_bytes: Option<Arc<[u8]>>,
}

pub struct AssetIndex {
    zip_sources: Vec<Mutex<ZipArchive<BufReader<File>>>>,
    entries: HashMap<String, AssetLoc>, // normalized lowercase paths "assets/<ns>/..."
    bytes_cache: RwLock<HashMap<String, Arc<[u8]>>>,
    blockstate_cache: RwLock<HashMap<String, Option<Arc<BlockstateJson>>>>,
    model_cache: RwLock<HashMap<String, Option<Arc<ModelJson>>>>,
    font_ascii: OnceLock<Option<RgbaImage>>,
    font_nonlatin: OnceLock<Option<RgbaImage>>,
    font_accented: OnceLock<Option<RgbaImage>>,
}

impl AssetIndex {
    #[cfg(test)]
    pub fn discover_and_load(
        vanilla_jar: Option<&Path>,
        world_dir: Option<&Path>,
        extra_mod_dirs: &[PathBuf],
        packs: &[PathBuf],
        explicit: bool,
    ) -> Result<Self, String> {
        Self::discover_with_hint(vanilla_jar, world_dir, extra_mod_dirs, packs, explicit, None)
    }

    pub fn discover_with_hint(
        vanilla_jar: Option<&Path>,
        world_dir: Option<&Path>,
        extra_mod_dirs: &[PathBuf],
        packs: &[PathBuf],
        explicit: bool,
        hint: Option<&Path>,
    ) -> Result<Self, String> {
        let mut archive_paths: Vec<PathBuf> = Vec::new();
        let world_ver = world_dir.and_then(crate::anvil::read_level_version);
        let world_ver_name = world_ver.as_ref().and_then(|v| v.name.as_deref());
        let target_dv = world_ver.as_ref().and_then(|v| v.data_version);
        let target_tuple = world_ver_name.and_then(parse_mc_version_tuple);

        // Keep the configured client when it matches, otherwise prefer an exact local client.
        let configured = vanilla_jar.and_then(|p| probe_vanilla_jar(p).map(|dv| (p, dv)));
        let matches_world = |path: &Path, jar_dv: Option<i32>| {
            match (target_dv, jar_dv) {
                (Some(world), Some(client)) => world == client,
                _ => target_tuple.is_some_and(|v| parse_mc_version_tuple(&path.to_string_lossy()) == Some(v)),
            }
        };
        let mut selected_status: Option<&'static str> = None;
        let selected = match configured {
            Some((path, dv)) => {
                let is_unknown = target_dv.is_none() && target_tuple.is_none();
                if is_unknown || matches_world(path, dv) {
                    selected_status = Some(if is_unknown { "unknown world version" } else { "exact match" });
                    Some(path.to_path_buf())
                } else {
                    let mut candidates = vec![(path.to_string_lossy().into_owned(), path.to_path_buf())];
                    if let Some((local, _)) = find_vanilla_jar_for_world_with_dir_detailed(world_ver.as_ref(), world_dir, hint) {
                        candidates.push((local.to_string_lossy().into_owned(), local));
                    }
                    select_best_vanilla_jar_detailed(candidates, world_ver.as_ref()).map(|(p, exact)| {
                        selected_status = Some(if exact {
                            "exact match"
                        } else {
                            "WARNING: fallback, textures may differ"
                        });
                        p
                    })
                }
            }
            None => find_vanilla_jar_for_world_with_dir_detailed(world_ver.as_ref(), world_dir, hint)
                .map(|(p, exact)| {
                    selected_status = Some(if target_dv.is_none() && target_tuple.is_none() {
                        "unknown world version"
                    } else if exact {
                        "exact match"
                    } else {
                        "WARNING: fallback, textures may differ"
                    });
                    p
                })
                .or_else(|| vanilla_jar.filter(|p| p.is_file()).map(Path::to_path_buf)),
        };
        if let Some(path) = selected {
            let status = selected_status.unwrap_or_else(|| {
                if target_dv.is_none() && target_tuple.is_none() {
                    "unknown world version"
                } else if matches_world(&path, probe_vanilla_jar(&path).flatten()) {
                    "exact match"
                } else {
                    "WARNING: fallback, textures may differ"
                }
            });
            println!(
                "[Assets] World {} (DataVersion={:?}); vanilla JAR ({status}): {}",
                world_ver_name.unwrap_or("unknown"), target_dv, path.display()
            );
            archive_paths.push(path);
        }

        // 2. Discover mod directories and resource packs (Fabric / PrismLauncher / .minecraft)
        let mut mod_dirs: Vec<PathBuf> = Vec::new();
        // A save belongs to one instance, even when its mods folder is empty.
        let instance_mods = world_dir.and_then(|world| {
            let saves = world.parent()?;
            if saves.file_name()?.eq_ignore_ascii_case("saves") {
                return Some(saves.parent()?.join("mods"));
            }
            world.ancestors().skip(1).take(3)
                .map(|dir| dir.join("mods"))
                .find(|dir| dir.is_dir())
        });
        if let Some(dir) = instance_mods {
            mod_dirs.push(dir);
        } else if let Some(appdata) = std::env::var_os("APPDATA") {
            mod_dirs.push(PathBuf::from(appdata).join(".minecraft/mods"));
        }
        for d in extra_mod_dirs {
            if d.is_dir() && !mod_dirs.contains(d) {
                mod_dirs.push(d.clone());
            }
        }

        let mut mod_jars: Vec<PathBuf> = Vec::new();
        for dir in &mod_dirs {
            if let Ok(rd) = std::fs::read_dir(dir) {
                for ent in rd.flatten() {
                    let p = ent.path();
                    if p.is_file() {
                        if let Some(ext) = p.extension().and_then(|s| s.to_str()) {
                            if ext.eq_ignore_ascii_case("jar") || ext.eq_ignore_ascii_case("zip") {
                                mod_jars.push(p);
                            }
                        }
                    }
                }
            }
        }

        // Rayon preserves source order, so later packs override earlier files.
        mod_jars.sort();
        println!("[Assets] Mod archives: {} from {:?}", mod_jars.len(), mod_dirs);
        archive_paths.extend(mod_jars);
        let pack_start = archive_paths.len();
        archive_paths.extend_from_slice(packs);

        // Index all JARs/ZIPs/unpacked resourcepacks in parallel (read the central directory without decompressing entries)
        enum IndexedSource {
            Zip(Option<Mutex<ZipArchive<BufReader<File>>>>, Vec<(String, usize)>),
            Dir(Vec<(String, PathBuf)>),
        }

        let index_threads = archive_paths.len().clamp(1, 4);
        let index_one = |path: &PathBuf| {
            if path.is_dir() {
                IndexedSource::Dir(index_relevant_dir_entries(path))
            } else {
                let (arc_opt, list) = index_relevant_zip_entries(path);
                IndexedSource::Zip(arc_opt.map(Mutex::new), list)
            }
        };
        let indexed: Vec<IndexedSource> = if index_threads <= 1 {
            archive_paths.iter().map(index_one).collect()
        } else if let Ok(pool) = rayon::ThreadPoolBuilder::new()
            .num_threads(index_threads)
            .build()
        {
            pool.install(|| archive_paths.par_iter().map(index_one).collect())
        } else {
            archive_paths.iter().map(index_one).collect()
        };

        let mut zip_sources = Vec::new();
        let mut entries = HashMap::new();
        for (i, src) in indexed.into_iter().enumerate() {
            if i >= pack_start {
                let empty = match &src {
                    IndexedSource::Zip(arc, entries) => arc.is_none() || entries.is_empty(),
                    IndexedSource::Dir(entries) => entries.is_empty(),
                };
                if empty {
                    let error = format!("Cannot read resource pack or no supported assets/ entries: {}", archive_paths[i].display());
                    if explicit {
                        return Err(error);
                    }
                    eprintln!("[Assets] {error}");
                    continue;
                }
                // Replacing a PNG hides animation metadata from lower-priority packs.
                // Remove old metadata before inserting any files from this source.
                let mut hide_meta = |key: &str| {
                    if key.ends_with(".png") {
                        entries.remove(&format!("{key}.mcmeta"));
                    }
                };
                match &src {
                    IndexedSource::Zip(_, list) => list.iter().for_each(|(k, _)| hide_meta(k)),
                    IndexedSource::Dir(list) => list.iter().for_each(|(k, _)| hide_meta(k)),
                }
            }
            match src {
                IndexedSource::Zip(Some(arc_mtx), list) => {
                    let s_idx = zip_sources.len();
                    zip_sources.push(arc_mtx);
                    for (k, entry_idx) in list {
                        entries.insert(k, AssetLoc::Zip { source_idx: s_idx, entry_idx });
                    }
                }
                IndexedSource::Zip(None, _) => {}
                IndexedSource::Dir(list) => {
                    for (k, p) in list {
                        entries.insert(k, AssetLoc::File(p));
                    }
                }
            }
        }

        let index = Self {
            zip_sources,
            entries,
            bytes_cache: RwLock::new(HashMap::new()),
            blockstate_cache: RwLock::new(HashMap::new()),
            model_cache: RwLock::new(HashMap::new()),
            font_ascii: OnceLock::new(),
            font_nonlatin: OnceLock::new(),
            font_accented: OnceLock::new(),
        };
        Ok(index)
    }

    #[cfg(test)]
    pub fn empty() -> Self {
        Self {
            zip_sources: Vec::new(),
            entries: HashMap::new(),
            bytes_cache: RwLock::new(HashMap::new()),
            blockstate_cache: RwLock::new(HashMap::new()),
            model_cache: RwLock::new(HashMap::new()),
            font_ascii: OnceLock::new(),
            font_nonlatin: OnceLock::new(),
            font_accented: OnceLock::new(),
        }
    }

    pub fn register_snapshot_texture(&mut self, key: &str, data: Vec<u8>) {
        self.entries.insert(
            key.replace('\\', "/").to_lowercase(),
            AssetLoc::Inline(Arc::from(data)),
        );
    }

    #[cfg(test)]
    pub fn insert_entry(&mut self, path: &str, data: Vec<u8>) {
        self.register_snapshot_texture(path, data);
    }

    fn decode_png(&self, path: &str) -> Option<RgbaImage> {
        let bytes = self.get_bytes(path)?;
        image::load_from_memory(&bytes).ok().map(|im| im.to_rgba8())
    }

    #[inline]
    pub fn has_asset(&self, key: &str) -> bool {
        let lower = if key.bytes().any(|b| b.is_ascii_uppercase()) {
            std::borrow::Cow::Owned(key.to_lowercase())
        } else {
            std::borrow::Cow::Borrowed(key)
        };
        self.entries.contains_key(lower.as_ref())
    }

    pub fn get_bytes(&self, key: &str) -> Option<Arc<[u8]>> {
        let lower = if key.bytes().any(|b| b.is_ascii_uppercase()) {
            std::borrow::Cow::Owned(key.to_lowercase())
        } else {
            std::borrow::Cow::Borrowed(key)
        };
        let loc = self.entries.get(lower.as_ref())?;
        if let AssetLoc::Inline(arc) = loc {
            return Some(Arc::clone(arc));
        }
        if let Ok(cache) = self.bytes_cache.read() {
            if let Some(hit) = cache.get(lower.as_ref()) {
                return Some(Arc::clone(hit));
            }
        }
        let loaded: Arc<[u8]> = match loc {
            AssetLoc::Inline(arc) => Arc::clone(arc),
            AssetLoc::File(p) => {
                const MAX_ASSET_BYTES: usize = 64 * 1024 * 1024;
                if std::fs::metadata(p).ok()?.len() > MAX_ASSET_BYTES as u64 {
                    return None;
                }
                let data = std::fs::read(p).ok()?;
                Arc::from(data)
            }
            AssetLoc::Zip { source_idx, entry_idx } => {
                const MAX_ASSET_BYTES: usize = 64 * 1024 * 1024;
                let mut guard = self.zip_sources.get(*source_idx)?.lock().ok()?;
                let entry = guard.by_index(*entry_idx).ok()?;
                let cap = (entry.size().min(4 * 1024 * 1024)) as usize;
                let mut buf = Vec::with_capacity(cap);
                let mut limited = entry.take((MAX_ASSET_BYTES as u64) + 1);
                limited.read_to_end(&mut buf).ok()?;
                if buf.len() > MAX_ASSET_BYTES {
                    return None;
                }
                Arc::from(buf)
            }
        };
        if let Ok(mut cache) = self.bytes_cache.write() {
            cache.insert(lower.into_owned(), Arc::clone(&loaded));
        }
        Some(loaded)
    }

    pub fn has_texture(&self, tex_ref: &str) -> bool {
        if tex_ref.starts_with(crate::snapshot::SNAPSHOT_TEX_PREFIX) {
            return self.has_asset(tex_ref);
        }
        let (ns, rel) = split_namespaced(tex_ref);
        let rel_trimmed = rel.trim_start_matches('/');
        let rel_no_tex = rel_trimmed.strip_prefix("textures/").unwrap_or(rel_trimmed);
        let rel_clean = rel_no_tex.strip_suffix(".png").unwrap_or(rel_no_tex);
        let direct = format!("assets/{}/textures/{}.png", ns, rel_clean);
        if self.has_asset(&direct) {
            return true;
        }
        if ns != "minecraft" && self.has_asset(&format!("assets/minecraft/textures/{}.png", rel_clean)) {
            return true;
        }
        let base_name = rel_clean.rsplit('/').next().unwrap_or(rel_clean);
        let sub_after_first = rel_clean.split_once('/').map(|(_, r)| r);
        for folder in ["block", "blocks", "item", "items", "entity"] {
            let p1 = format!("assets/{}/textures/{}/{}.png", ns, folder, base_name);
            if self.has_asset(&p1) {
                return true;
            }
            if ns != "minecraft" && self.has_asset(&format!("assets/minecraft/textures/{}/{}.png", folder, base_name)) {
                return true;
            }
            if let Some(after) = sub_after_first {
                let p2 = format!("assets/{}/textures/{}/{}.png", ns, folder, after);
                if self.has_asset(&p2) {
                    return true;
                }
                if ns != "minecraft" && self.has_asset(&format!("assets/minecraft/textures/{}/{}.png", folder, after)) {
                    return true;
                }
            }
        }
        false
    }

    pub(crate) fn resolve_texture_bytes(&self, tex_ref: &str) -> Option<(String, Arc<[u8]>)> {
        if tex_ref.starts_with(crate::snapshot::SNAPSHOT_TEX_PREFIX) {
            return self.get_bytes(tex_ref).map(|b| (tex_ref.to_string(), b));
        }
        let (ns, rel) = split_namespaced(tex_ref);
        let rel_trimmed = rel.trim_start_matches('/');
        let rel_no_tex = rel_trimmed.strip_prefix("textures/").unwrap_or(rel_trimmed);
        let rel_clean = rel_no_tex.strip_suffix(".png").unwrap_or(rel_no_tex);

        // Fast path: >95% of texture lookups hit directly without scanning fallback folders.
        let direct = format!("assets/{}/textures/{}.png", ns, rel_clean);
        if let Some(bytes) = self.get_bytes(&direct) {
            return Some((direct, bytes));
        }
        if ns != "minecraft" {
            let mc_direct = format!("assets/minecraft/textures/{}.png", rel_clean);
            if let Some(bytes) = self.get_bytes(&mc_direct) {
                return Some((mc_direct, bytes));
            }
        }

        let base_name = rel_clean.rsplit('/').next().unwrap_or(rel_clean);
        let sub_after_first = rel_clean.split_once('/').map(|(_, r)| r);
        let mut candidate_subs = Vec::with_capacity(10);
        for folder in ["block", "blocks", "item", "items", "entity"] {
            let cand = format!("{}/{}", folder, base_name);
            if cand != rel_clean && !candidate_subs.contains(&cand) {
                candidate_subs.push(cand);
            }
            if let Some(after) = sub_after_first {
                let cand2 = format!("{}/{}", folder, after);
                if cand2 != rel_clean && !candidate_subs.contains(&cand2) {
                    candidate_subs.push(cand2);
                }
            }
        }

        for c_sub in &candidate_subs {
            let path = format!("assets/{}/textures/{}.png", ns, c_sub);
            if let Some(bytes) = self.get_bytes(&path) {
                return Some((path, bytes));
            }
            if ns != "minecraft" {
                let mc_path = format!("assets/minecraft/textures/{}.png", c_sub);
                if let Some(bytes) = self.get_bytes(&mc_path) {
                    return Some((mc_path, bytes));
                }
            }
        }
        None
    }

    pub fn resolve_texture_hash_inputs(&self, tex_ref: &str) -> Option<TextureHashInputs> {
        let (path, png_bytes) = self.resolve_texture_bytes(tex_ref)?;
        let mcmeta_path = format!("{}.mcmeta", path);
        let mcmeta_bytes = self.get_bytes(&mcmeta_path);
        Some(TextureHashInputs {
            path,
            png_bytes,
            mcmeta_bytes,
        })
    }

    pub fn load_animated_texture_frames(&self, tex_ref: &str) -> Option<AnimatedStrip> {
        let (png_path, bytes) = self.resolve_texture_bytes(tex_ref)?;
        if let Some((pw, ph)) = peek_png_dimensions(&bytes) {
            if pw == 0 || ph <= pw || ph % pw != 0 {
                return None;
            }
        }
        let img = image::load_from_memory(&bytes).ok()?;
        let rgba = img.to_rgba8();
        let (w, h) = rgba.dimensions();
        if w == 0 || h <= w || h % w != 0 {
            return None;
        }
        let strip_frames = (h / w) as usize;
        if strip_frames < 2 {
            return None;
        }

        let mcmeta_path = format!("{}.mcmeta", png_path);
        let mcmeta_val: Option<serde_json::Value> = self
            .get_bytes(&mcmeta_path)
            .and_then(|b| serde_json::from_slice(&b).ok());
        let anim_obj = mcmeta_val.as_ref().and_then(|v| v.get("animation"));

        let is_block_or_item = png_path.contains("/textures/block/")
            || png_path.contains("/textures/blocks/")
            || png_path.contains("/textures/item/")
            || png_path.contains("/textures/items/");
        if anim_obj.is_none() && !is_block_or_item {
            return None;
        }

        let default_ft = anim_obj
            .and_then(|a| a.get("frametime"))
            .and_then(|v| v.as_f64())
            .unwrap_or(1.0)
            .max(1.0);
        let fps = (20.0 / default_ft as f32).clamp(1.0, 20.0);

        let mut frames = Vec::new();
        if let Some(arr) = anim_obj.and_then(|a| a.get("frames")).and_then(|v| v.as_array()) {
            for item in arr {
                let (idx, time_mul) = if let Some(n) = item.as_u64() {
                    (n as usize, 1usize)
                } else if let Some(obj) = item.as_object() {
                    let idx = obj.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                    let t = obj.get("time").and_then(|v| v.as_u64()).unwrap_or(default_ft.round() as u64);
                    let mul = ((t as f64 / default_ft).round() as usize).clamp(1, 4);
                    (idx, mul)
                } else {
                    continue;
                };
                if idx < strip_frames {
                    let frame_img = image::imageops::crop_imm(&rgba, 0, (idx as u32) * w, w, w).to_image();
                    for _ in 0..time_mul {
                        if frames.len() >= 32 {
                            break;
                        }
                        frames.push(frame_img.clone());
                    }
                }
                if frames.len() >= 32 {
                    break;
                }
            }
        }
        if frames.is_empty() {
            for idx in 0..strip_frames.min(32) {
                frames.push(image::imageops::crop_imm(&rgba, 0, (idx as u32) * w, w, w).to_image());
            }
        }
        if frames.len() < 2 {
            return None;
        }
        Some(AnimatedStrip { frames, fps })
    }

    pub fn load_texture_image(&self, tex_ref: &str) -> Option<RgbaImage> {
        let (png_path, bytes) = self.resolve_texture_bytes(tex_ref)?;
        let img = image::load_from_memory(&bytes).ok()?;
        let mut rgba = img.to_rgba8();

        // Crop animated block/item sprite strips down to first square frame (W x W),
        // restricting non-mcmeta vertical strip cropping to textures/block/ and textures/item/.
        let mcmeta_path = format!("{}.mcmeta", png_path);
        let has_anim_meta = self
            .get_bytes(&mcmeta_path)
            .and_then(|b| std::str::from_utf8(&b).ok().map(|s| s.contains("animation")))
            .unwrap_or(false);
        let is_block_or_item = png_path.contains("/textures/block/")
            || png_path.contains("/textures/blocks/")
            || png_path.contains("/textures/item/")
            || png_path.contains("/textures/items/");
        let (w, h) = rgba.dimensions();
        if w > 0 && h > w && (has_anim_meta || (is_block_or_item && h % w == 0 && (h / w) >= 2)) {
            rgba = image::imageops::crop_imm(&rgba, 0, 0, w, w).to_image();
        }
        Some(rgba)
    }

    pub fn load_sign_entity_texture(&self, block_name: &str) -> Option<RgbaImage> {
        let (ns, short) = split_namespaced(block_name);
        let is_hanging = short.contains("hanging_sign");
        let wood = ["_wall_hanging_sign", "_hanging_sign", "_wall_sign", "_sign"]
            .iter()
            .find_map(|sfx| short.strip_suffix(sfx))
            .unwrap_or("oak");

        let mut paths = Vec::new();
        if is_hanging {
            paths.push(format!("assets/{}/textures/entity/signs/hanging/{}.png", ns, wood));
            if ns != "minecraft" {
                paths.push(format!("assets/minecraft/textures/entity/signs/hanging/{}.png", wood));
            }
        }
        paths.push(format!("assets/{}/textures/entity/signs/{}.png", ns, wood));
        if ns != "minecraft" {
            paths.push(format!("assets/minecraft/textures/entity/signs/{}.png", wood));
        }

        for p in &paths {
            if let Some(bytes) = self.get_bytes(p) {
                if let Ok(img) = image::load_from_memory(&bytes) {
                    return Some(img.to_rgba8());
                }
            }
        }
        None
    }

    pub fn find_door_textures(&self, block_name: &str) -> (Option<RgbaImage>, Option<RgbaImage>) {
        let (ns, short) = split_namespaced(block_name);
        let mut candidates_top = vec![
            format!("{}:block/{}_top", ns, short),
            format!("{}:blocks/{}_top", ns, short),
            format!("{}:block/{}_upper", ns, short),
            format!("{}:block/{}", ns, short),
        ];
        let mut candidates_bot = vec![
            format!("{}:block/{}_bottom", ns, short),
            format!("{}:blocks/{}_bottom", ns, short),
            format!("{}:block/{}_lower", ns, short),
            format!("{}:block/{}", ns, short),
        ];
        if ns != "minecraft" {
            candidates_top.push(format!("minecraft:block/{}_top", short));
            candidates_top.push(format!("minecraft:block/{}_upper", short));
            candidates_bot.push(format!("minecraft:block/{}_bottom", short));
            candidates_bot.push(format!("minecraft:block/{}_lower", short));
        }

        let mut top = None;
        for c in &candidates_top {
            if let Some(im) = self.load_texture_image(c) {
                top = Some(im);
                break;
            }
        }
        let mut bot = None;
        for c in &candidates_bot {
            if let Some(im) = self.load_texture_image(c) {
                bot = Some(im);
                break;
            }
        }
        (top, bot)
    }

    pub fn font_images(
        &self,
    ) -> (
        Option<&RgbaImage>,
        Option<&RgbaImage>,
        Option<&RgbaImage>,
    ) {
        (
            self.font_ascii
                .get_or_init(|| self.decode_png("assets/minecraft/textures/font/ascii.png"))
                .as_ref(),
            self.font_nonlatin
                .get_or_init(|| self.decode_png("assets/minecraft/textures/font/nonlatin_european.png"))
                .as_ref(),
            self.font_accented
                .get_or_init(|| self.decode_png("assets/minecraft/textures/font/accented.png"))
                .as_ref(),
        )
    }

    pub fn load_biome_colormaps(&self) -> BiomeColormaps {
        BiomeColormaps {
            grass: self.decode_png("assets/minecraft/textures/colormap/grass.png"),
            foliage: self.decode_png("assets/minecraft/textures/colormap/foliage.png"),
            dry_foliage: self.decode_png("assets/minecraft/textures/colormap/dry_foliage.png"),
        }
    }

    pub fn resolve_block_model(&self, state: &BlockState) -> ResolvedBlockModel {
        let sname = state.short_name();
        if state.is_air {
            return ResolvedBlockModel::Empty;
        }
        if state.is_water_tag || sname == "lava" || sname == "flowing_water" || sname == "flowing_lava" {
            return build_fluid_model(state);
        }
        if sname == "snow" {
            let layers: f32 = state
                .prop("layers")
                .and_then(|v| v.parse::<f32>().ok())
                .unwrap_or(1.0_f32)
                .clamp(1.0, 8.0);
            let mut faces = std::collections::BTreeMap::new();
            let full_uv = Some([0.0, 0.0, 16.0, 16.0]);
            let side_uv = Some([0.0, 16.0 - layers * 2.0, 16.0, 16.0]);
            faces.insert(
                FaceDir::Up,
                ModelFace {
                    uv: full_uv,
                    texture: "minecraft:block/snow".to_string(),
                    rotation: 0,
                    tint_index: None,
                    cullface: if layers >= 8.0 { Some(FaceDir::Up) } else { None },
                },
            );
            faces.insert(
                FaceDir::Down,
                ModelFace {
                    uv: full_uv,
                    texture: "minecraft:block/snow".to_string(),
                    rotation: 0,
                    tint_index: None,
                    cullface: Some(FaceDir::Down),
                },
            );
            for dir in [FaceDir::North, FaceDir::South, FaceDir::East, FaceDir::West] {
                faces.insert(
                    dir,
                    ModelFace {
                        uv: side_uv,
                        texture: "minecraft:block/snow".to_string(),
                        rotation: 0,
                        tint_index: None,
                        cullface: Some(dir),
                    },
                );
            }
            return ResolvedBlockModel::Elements(vec![ModelElement {
                from: [0.0, 0.0, 0.0],
                to: [16.0, layers * 2.0, 16.0],
                rotation: None,
                faces,
                rot_x: 0,
                rot_y: 0,
                rot_z: 0,
                uvlock: false,
            }]);
        }

        let (ns, short) = split_namespaced(&state.name);
        let bs_key = if short == "grass_path"
            && !self.has_asset("assets/minecraft/blockstates/grass_path.json")
        {
            "assets/minecraft/blockstates/dirt_path.json".to_string()
        } else {
            format!("assets/{}/blockstates/{}.json", ns, short)
        };

        let bs_opt: Option<Arc<BlockstateJson>> = {
            if let Ok(cache) = self.blockstate_cache.read() {
                if let Some(hit) = cache.get(&bs_key) {
                    hit.clone()
                } else {
                    drop(cache);
                    let parsed = self
                        .get_bytes(&bs_key)
                        .and_then(|bytes| serde_json::from_slice::<BlockstateJson>(&bytes).ok())
                        .map(Arc::new);
                    if let Ok(mut cache) = self.blockstate_cache.write() {
                        cache.insert(bs_key.clone(), parsed.clone());
                    }
                    parsed
                }
            } else {
                None
            }
        };

        let mut applies: Vec<(String, i32, i32, i32, bool)> = Vec::new();
        if let Some(bs) = bs_opt {
            if let Some(variants) = &bs.variants {
                if let Some(val) = match_best_variant(variants, &state.props) {
                    collect_variant_apply(val, &mut applies);
                }
            } else if let Some(cases) = &bs.multipart {
                for case in cases {
                    let ok = match &case.when {
                        Some(w) => eval_multipart_when(w, &state.props),
                        None => true,
                    };
                    if ok {
                        collect_variant_apply(&case.apply, &mut applies);
                    }
                }
            }
        } else {
            // Fallback try direct block model
            applies.push((format!("{}:block/{}", ns, short), 0, 0, 0, false));
        }

        if applies.is_empty() {
            return fallback_model_for_special(state, self);
        }

        let mut all_elements: Vec<ModelElement> = Vec::new();
        let mut all_obj_tris: Vec<ObjTri> = Vec::new();

        for (model_ref, rx, ry, rz, uvlock) in applies {
            if model_ref.ends_with(".obj") {
                self.load_obj_model(&model_ref, rx, ry, rz, &mut all_obj_tris);
                continue;
            }
            let resolved = self.resolve_model_json_chain(&model_ref, rx, ry, rz, uvlock);
            match resolved {
                ResolvedBlockModel::Elements(els) => all_elements.extend(els),
                ResolvedBlockModel::Obj(tris) => all_obj_tris.extend(tris),
                ResolvedBlockModel::Empty => {}
            }
        }

        if sname == "bell" {
            all_elements.extend(build_bell_body_elements(state, self));
        }

        if sname == "dirt_path" || sname == "grass_path" || sname == "snowy_dirt_path" {
            for el in &mut all_elements {
                if el.to[1] >= 14.5 && el.to[1] < 16.0 {
                    el.to[1] = 16.0;
                }
                if let Some(up_face) = el.faces.get_mut(&FaceDir::Up) {
                    up_face.cullface = Some(FaceDir::Up);
                }
            }
        }

        if !all_obj_tris.is_empty() {
            ResolvedBlockModel::Obj(all_obj_tris)
        } else if !all_elements.is_empty() {
            ResolvedBlockModel::Elements(all_elements)
        } else {
            fallback_model_for_special(state, self)
        }
    }

    fn get_cached_model(&self, path: &str) -> Option<Arc<ModelJson>> {
        if let Ok(cache) = self.model_cache.read() {
            if let Some(hit) = cache.get(path) {
                return hit.clone();
            }
        }
        let parsed = self
            .get_bytes(path)
            .and_then(|bytes| serde_json::from_slice::<ModelJson>(&bytes).ok())
            .map(Arc::new);
        if let Ok(mut cache) = self.model_cache.write() {
            cache.insert(path.to_string(), parsed.clone());
        }
        parsed
    }

    fn resolve_model_json_chain(
        &self,
        model_ref: &str,
        rot_x: i32,
        rot_y: i32,
        rot_z: i32,
        uvlock: bool,
    ) -> ResolvedBlockModel {
        let mut chain: Vec<Arc<ModelJson>> = Vec::new();
        let mut cur_ref = Some(model_ref.to_string());
        let mut depth = 0;

        while let Some(r) = cur_ref {
            if depth >= 16 {
                break;
            }
            depth += 1;
            let (ns, rel) = split_namespaced(&r);
            let rel_clean = rel.trim_start_matches('/').trim_end_matches(".json");
            let path = if rel_clean.starts_with("models/") {
                format!("assets/{}/{}.json", ns, rel_clean)
            } else {
                format!("assets/{}/models/{}.json", ns, rel_clean)
            };
            let Some(mj) = self.get_cached_model(&path) else {
                break;
            };
            cur_ref = mj.parent.clone();
            chain.push(mj);
        }

        if chain.is_empty() {
            return ResolvedBlockModel::Empty;
        }

        // Check if leaf/parent references a Forge/NeoForge OBJ loader
        for mj in &chain {
            if let Some(obj_path) = &mj.model {
                if obj_path.to_lowercase().ends_with(".obj") {
                    let mut tris = Vec::new();
                    self.load_obj_model_with_options(obj_path, rot_x, rot_y, rot_z, mj.flip_v, &mut tris);
                    if !tris.is_empty() {
                        return ResolvedBlockModel::Obj(tris);
                    }
                }
            }
        }

        // Check Forge/Fabric composite model children (e.g., Create, Macaw's, multiblock parts)
        let mut child_elements: Vec<ModelElement> = Vec::new();
        let mut child_obj_tris: Vec<ObjTri> = Vec::new();
        for mj in &chain {
            if let Some(children) = &mj.children {
                let mut keys: Vec<&String> = children.keys().collect();
                keys.sort();
                for k in keys {
                    if let Some(child) = children.get(k) {
                        if let Some(obj_path) = &child.model {
                            if obj_path.to_lowercase().ends_with(".obj") {
                                self.load_obj_model_with_options(
                                    obj_path,
                                    rot_x,
                                    rot_y,
                                    rot_z,
                                    child.flip_v || mj.flip_v,
                                    &mut child_obj_tris,
                                );
                                continue;
                            }
                        }
                        if let Some(parent_ref) = &child.parent {
                            match self.resolve_model_json_chain(parent_ref, rot_x, rot_y, rot_z, uvlock) {
                                ResolvedBlockModel::Elements(mut els) => {
                                    // Apply child texture overrides if any
                                    if !child.textures.is_empty() {
                                        for el in &mut els {
                                            for face in el.faces.values_mut() {
                                                if face.texture.starts_with('#') {
                                                    face.texture = resolve_texture_var(&face.texture, &child.textures);
                                                }
                                            }
                                        }
                                    }
                                    child_elements.extend(els);
                                }
                                ResolvedBlockModel::Obj(tris) => child_obj_tris.extend(tris),
                                ResolvedBlockModel::Empty => {}
                            }
                        } else if let Some(raw_els) = &child.elements {
                            let mut merged_tex = HashMap::new();
                            for ancestor in chain.iter().rev() {
                                for (tk, tv) in &ancestor.textures {
                                    merged_tex.insert(tk.clone(), tv.clone());
                                }
                            }
                            for (tk, tv) in &child.textures {
                                merged_tex.insert(tk.clone(), tv.clone());
                            }
                            child_elements.extend(Self::convert_raw_elements(
                                raw_els,
                                &merged_tex,
                                rot_x,
                                rot_y,
                                rot_z,
                                uvlock,
                            ));
                        }
                    }
                }
            }
        }
        if !child_obj_tris.is_empty() {
            return ResolvedBlockModel::Obj(child_obj_tris);
        }

        // Merge textures from root (last) down to leaf (first)
        let mut textures: HashMap<String, String> = HashMap::new();
        let mut raw_elements: Option<&Vec<RawElement>> = None;
        for mj in chain.iter().rev() {
            for (k, v) in &mj.textures {
                textures.insert(k.clone(), v.clone());
            }
            if let Some(els) = &mj.elements {
                raw_elements = Some(els);
            }
        }

        let mut elements = if let Some(raw_els) = raw_elements {
            Self::convert_raw_elements(raw_els, &textures, rot_x, rot_y, rot_z, uvlock)
        } else {
            Vec::new()
        };
        elements.extend(child_elements);
        if elements.is_empty() {
            ResolvedBlockModel::Empty
        } else {
            ResolvedBlockModel::Elements(elements)
        }
    }

    fn convert_raw_elements(
        raw_els: &[RawElement],
        textures: &HashMap<String, String>,
        rot_x: i32,
        rot_y: i32,
        rot_z: i32,
        uvlock: bool,
    ) -> Vec<ModelElement> {
        let mut elements = Vec::with_capacity(raw_els.len());
        for re in raw_els {
            let mut faces = std::collections::BTreeMap::new();
            for (dir_str, rf) in &re.faces {
                let Some(fdir) = FaceDir::from_str(dir_str) else {
                    continue;
                };
                let resolved_tex = resolve_texture_var(&rf.texture, textures);
                let cull = rf.cullface.as_deref().and_then(FaceDir::from_str);
                faces.insert(
                    fdir,
                    ModelFace {
                        uv: rf.uv,
                        texture: resolved_tex,
                        rotation: rf.rotation,
                        tint_index: rf.tintindex,
                        cullface: cull,
                    },
                );
            }
            let rotation = re.rotation.as_ref().map(|rr| {
                let euler_xyz = if rr.axis.is_none() && (rr.x != 0.0 || rr.y != 0.0 || rr.z != 0.0) {
                    Some([rr.x, rr.y, rr.z])
                } else {
                    None
                };
                ModelRotation {
                    origin: rr.origin,
                    axis: rr
                        .axis
                        .as_deref()
                        .and_then(|s| s.chars().next())
                        .unwrap_or('y'),
                    angle: rr.angle,
                    rescale: rr.rescale,
                    euler_xyz,
                }
            });
            elements.push(ModelElement {
                from: re.from,
                to: re.to,
                rotation,
                faces,
                rot_x,
                rot_y,
                rot_z,
                uvlock,
            });
        }
        elements
    }

    fn load_obj_model(
        &self,
        obj_ref: &str,
        rot_x: i32,
        rot_y: i32,
        rot_z: i32,
        out: &mut Vec<ObjTri>,
    ) {
        self.load_obj_model_with_options(obj_ref, rot_x, rot_y, rot_z, false, out);
    }

    fn load_obj_model_with_options(
        &self,
        obj_ref: &str,
        rot_x: i32,
        rot_y: i32,
        rot_z: i32,
        flip_v: bool,
        out: &mut Vec<ObjTri>,
    ) {
        let (ns, rel) = split_namespaced(obj_ref);
        let rel_clean = rel.trim_start_matches('/');
        let candidates = [
            format!("assets/{}/{}", ns, rel_clean),
            format!("assets/{}/models/{}", ns, rel_clean),
            format!("assets/{}/models/block/{}", ns, rel_clean),
        ];
        let mut obj_bytes = None;
        let mut obj_dir = format!("assets/{}/models/block", ns);
        for c in &candidates {
            if let Some(b) = self.get_bytes(c) {
                obj_bytes = Some(b);
                if let Some((dir, _)) = c.rsplit_once('/') {
                    obj_dir = dir.to_string();
                }
                break;
            }
        }
        let Some(bytes) = obj_bytes else {
            return;
        };
        let Ok(text) = std::str::from_utf8(&bytes) else {
            return;
        };

        let mut mtl_map: HashMap<String, String> = HashMap::new();
        let mut positions: Vec<[f32; 3]> = Vec::new();
        let mut uvs: Vec<[f32; 2]> = Vec::new();
        let mut normals: Vec<[f32; 3]> = Vec::new();
        let mut cur_tex = "minecraft:block/iron_block".to_string();

        for raw_line in text.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut parts = line.split_whitespace();
            match parts.next() {
                Some("mtllib") => {
                    if let Some(mtl_file) = parts.next() {
                        let mtl_candidates = if mtl_file.contains(':') {
                            let (mns, mrel) = split_namespaced(mtl_file);
                            let mrel_c = mrel.trim_start_matches('/');
                            vec![
                                format!("assets/{}/{}", mns, mrel_c),
                                format!("assets/{}/models/{}", mns, mrel_c),
                                format!("assets/{}/models/block/{}", mns, mrel_c),
                            ]
                        } else {
                            vec![format!("{}/{}", obj_dir, mtl_file)]
                        };
                        for mtl_key in mtl_candidates {
                            if let Some(mb) = self.get_bytes(&mtl_key) {
                                if let Ok(mtext) = std::str::from_utf8(&mb) {
                                    parse_mtl(mtext, &ns, &mut mtl_map);
                                }
                                break;
                            }
                        }
                    }
                }
                Some("usemtl") => {
                    if let Some(mat) = parts.next() {
                        if let Some(t) = mtl_map.get(mat) {
                            cur_tex = t.clone();
                        } else if mat.contains(':') {
                            cur_tex = mat.to_string();
                        }
                    }
                }
                Some("v") => {
                    let x = parts.next().and_then(|s| s.parse::<f32>().ok()).unwrap_or(0.0);
                    let y = parts.next().and_then(|s| s.parse::<f32>().ok()).unwrap_or(0.0);
                    let z = parts.next().and_then(|s| s.parse::<f32>().ok()).unwrap_or(0.0);
                    positions.push([x, y, z]);
                }
                Some("vt") => {
                    let u_raw = parts.next().and_then(|s| s.parse::<f32>().ok()).unwrap_or(0.0);
                    let v_raw = parts.next().and_then(|s| s.parse::<f32>().ok()).unwrap_or(0.0);
                    let u = if (0.0..=1.0).contains(&u_raw) { u_raw } else { u_raw.rem_euclid(1.0) };
                    let v0 = if (0.0..=1.0).contains(&v_raw) { v_raw } else { v_raw.rem_euclid(1.0) };
                    let v = if flip_v { 1.0 - v0 } else { v0 };
                    uvs.push([u, v]);
                }
                Some("vn") => {
                    let x = parts.next().and_then(|s| s.parse::<f32>().ok()).unwrap_or(0.0);
                    let y = parts.next().and_then(|s| s.parse::<f32>().ok()).unwrap_or(1.0);
                    let z = parts.next().and_then(|s| s.parse::<f32>().ok()).unwrap_or(0.0);
                    normals.push([x, y, z]);
                }
                Some("f") => {
                    let verts: Vec<(usize, usize, usize)> = parts
                        .filter_map(|tok| parse_obj_face_vertex(tok, positions.len(), uvs.len(), normals.len()))
                        .collect();
                    if verts.len() >= 3 {
                        for k in 1..(verts.len() - 1) {
                            let tri = [verts[0], verts[k], verts[k + 1]];
                            let p0 = rotate_block_point(positions[tri[0].0], rot_x, rot_y, rot_z);
                            let p1 = rotate_block_point(positions[tri[1].0], rot_x, rot_y, rot_z);
                            let p2 = rotate_block_point(positions[tri[2].0], rot_x, rot_y, rot_z);
                            let uv0 = uvs.get(tri[0].1).copied().unwrap_or([0.0, 0.0]);
                            let uv1 = uvs.get(tri[1].1).copied().unwrap_or([0.0, 0.0]);
                            let uv2 = uvs.get(tri[2].1).copied().unwrap_or([0.0, 0.0]);
                            let n_fallback = compute_tri_normal(p0, p1, p2);
                            let n0 = normals
                                .get(tri[0].2)
                                .map(|&n| rotate_block_normal(n, rot_x, rot_y, rot_z))
                                .unwrap_or(n_fallback);
                            let n1 = normals
                                .get(tri[1].2)
                                .map(|&n| rotate_block_normal(n, rot_x, rot_y, rot_z))
                                .unwrap_or(n_fallback);
                            let n2 = normals
                                .get(tri[2].2)
                                .map(|&n| rotate_block_normal(n, rot_x, rot_y, rot_z))
                                .unwrap_or(n_fallback);
                            out.push(ObjTri {
                                positions: [p0, p1, p2],
                                uvs: [uv0, uv1, uv2],
                                normals: [n0, n1, n2],
                                texture: cur_tex.clone(),
                            });
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

fn parse_mtl(text: &str, default_ns: &str, out: &mut HashMap<String, String>) {
    let mut cur_mat = String::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        let mut parts = line.split_whitespace();
        match parts.next() {
            Some("newmtl") => {
                cur_mat = parts.next().unwrap_or("").to_string();
            }
            Some("map_Kd") if !cur_mat.is_empty() => {
                if let Some(tex) = parts.next() {
                    let clean = tex.strip_prefix('#').unwrap_or(tex);
                    let canon = if clean.contains(':') {
                        clean.to_string()
                    } else {
                        format!("{}:{}", default_ns, clean)
                    };
                    out.insert(cur_mat.clone(), canon);
                }
            }
            _ => {}
        }
    }
}

fn parse_obj_face_vertex(
    tok: &str,
    v_len: usize,
    vt_len: usize,
    vn_len: usize,
) -> Option<(usize, usize, usize)> {
    let mut parts = tok.split('/');
    let vi = parse_obj_idx(parts.next()?, v_len)?;
    let vti = parts.next().and_then(|s| parse_obj_idx(s, vt_len)).unwrap_or(usize::MAX);
    let vni = parts.next().and_then(|s| parse_obj_idx(s, vn_len)).unwrap_or(usize::MAX);
    Some((vi, vti, vni))
}

fn parse_obj_idx(s: &str, len: usize) -> Option<usize> {
    if s.is_empty() {
        return None;
    }
    let idx: isize = s.parse().ok()?;
    if idx > 0 {
        let u = (idx - 1) as usize;
        (u < len).then_some(u)
    } else if idx < 0 {
        let u = (len as isize + idx) as usize;
        (u < len).then_some(u)
    } else {
        None
    }
}

fn rotate_block_point(p: [f32; 3], rot_x: i32, rot_y: i32, rot_z: i32) -> [f32; 3] {
    let mut x = p[0] - 0.5;
    let mut y = p[1] - 0.5;
    let mut z = p[2] - 0.5;
    let rx_steps = rot_x.rem_euclid(360) / 90;
    for _ in 0..rx_steps {
        let (ny, nz) = (z, -y);
        y = ny;
        z = nz;
    }
    let ry_steps = rot_y.rem_euclid(360) / 90;
    for _ in 0..ry_steps {
        let (nx, nz) = (-z, x);
        x = nx;
        z = nz;
    }
    let rz_steps = rot_z.rem_euclid(360) / 90;
    for _ in 0..rz_steps {
        let (nx, ny) = (y, -x);
        x = nx;
        y = ny;
    }
    [x + 0.5, y + 0.5, z + 0.5]
}

fn rotate_block_normal(n: [f32; 3], rot_x: i32, rot_y: i32, rot_z: i32) -> [f32; 3] {
    let mut x = n[0];
    let mut y = n[1];
    let mut z = n[2];
    let rx_steps = rot_x.rem_euclid(360) / 90;
    for _ in 0..rx_steps {
        let (ny, nz) = (z, -y);
        y = ny;
        z = nz;
    }
    let ry_steps = rot_y.rem_euclid(360) / 90;
    for _ in 0..ry_steps {
        let (nx, nz) = (-z, x);
        x = nx;
        z = nz;
    }
    let rz_steps = rot_z.rem_euclid(360) / 90;
    for _ in 0..rz_steps {
        let (nx, ny) = (y, -x);
        x = nx;
        y = ny;
    }
    [x, y, z]
}

fn compute_tri_normal(a: [f32; 3], b: [f32; 3], c: [f32; 3]) -> [f32; 3] {
    let u = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
    let v = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
    let nx = u[1] * v[2] - u[2] * v[1];
    let ny = u[2] * v[0] - u[0] * v[2];
    let nz = u[0] * v[1] - u[1] * v[0];
    let len = (nx * nx + ny * ny + nz * nz).sqrt().max(1e-6);
    [nx / len, ny / len, nz / len]
}

pub fn split_namespaced(r: &str) -> (String, String) {
    if let Some((ns, p)) = r.split_once(':') {
        (ns.to_lowercase(), p.to_string())
    } else {
        ("minecraft".to_string(), r.to_string())
    }
}

fn resolve_texture_var(raw: &str, textures: &HashMap<String, String>) -> String {
    let mut cur = raw.trim().to_string();
    for _ in 0..8 {
        if let Some(key) = cur.strip_prefix('#') {
            if let Some(next_val) = textures.get(key) {
                cur = next_val.clone();
            } else if key != "all" && textures.contains_key("all") {
                cur = textures["all"].clone();
            } else if key != "particle" && textures.contains_key("particle") {
                cur = textures["particle"].clone();
            } else {
                cur = key.to_string();
                break;
            }
        } else {
            break;
        }
    }
    let clean = cur.trim_start_matches('#');
    let (ns, p) = split_namespaced(clean);
    format!("{}:{}", ns, p)
}

fn canonical_prop_default_score(pk: &str, pv: &str) -> isize {
    match (pk, pv) {
        ("facing", "north")
        | ("half", "bottom" | "lower")
        | ("shape", "straight" | "north_south")
        | ("axis", "y")
        | ("face", "wall")
        | ("type", "bottom" | "single")
        | ("hinge", "left")
        | ("attachment", "floor")
        | ("vertical_direction", "up")
        | ("thickness", "tip")
        | ("mode", "compare")
        | ("up", "true")
        | ("bottom", "true")
        | ("side_chain", "unconnected")
        | ("lit", "false")
        | ("open", "false")
        | ("powered", "false")
        | ("waterlogged", "false")
        | ("hanging", "false")
        | ("in_wall", "false")
        | ("extended", "false")
        | ("triggered", "false")
        | ("locked", "false")
        | ("has_book", "false")
        | ("occupied", "false")
        | ("part", "foot")
        | ("attached", "false")
        | ("cracked", "false")
        | ("delay", "1")
        | ("flower_amount", "1")
        | ("segment_amount", "1")
        | ("age", "0") => 2,
        (_, "none" | "false" | "0" | "1") => 1,
        _ => 0,
    }
}

fn match_best_variant<'a>(
    variants: &'a HashMap<String, serde_json::Value>,
    props: &BTreeMap<String, String>,
) -> Option<&'a serde_json::Value> {
    use std::cmp::Reverse;

    if variants.len() == 1 {
        if let Some(v) = variants.values().next() {
            return Some(v);
        }
    }

    variants
        .iter()
        .map(|(k, val)| {
            let mut mismatches = 0usize;
            let mut matched = 0usize;
            let mut default_score = 0isize;
            if !k.is_empty() {
                for pair in k.split(',') {
                    let Some((pk, pv)) = pair.split_once('=') else {
                        continue;
                    };
                    let pk = pk.trim();
                    let pv = pv.trim();
                    default_score += canonical_prop_default_score(pk, pv);
                    if let Some(actual) = props.get(pk) {
                        if actual == pv {
                            matched += 1;
                        } else {
                            mismatches += 1;
                        }
                    }
                }
            }
            ((mismatches, Reverse(matched), Reverse(default_score), k.as_str()), val)
        })
        .min_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, v)| v)
}

fn eval_multipart_when(when: &serde_json::Value, props: &BTreeMap<String, String>) -> bool {
    let Some(obj) = when.as_object() else {
        return true;
    };
    if let Some(or_arr) = obj.get("OR").and_then(|v| v.as_array()) {
        return or_arr.iter().any(|sub| eval_multipart_when(sub, props));
    }
    if let Some(and_arr) = obj.get("AND").and_then(|v| v.as_array()) {
        return and_arr.iter().all(|sub| eval_multipart_when(sub, props));
    }
    for (k, v) in obj {
        let expected_str = match v {
            serde_json::Value::String(s) => s.clone(),
            serde_json::Value::Bool(b) => b.to_string(),
            serde_json::Value::Number(n) => n.to_string(),
            _ => continue,
        };
        let actual = props.get(k).map(|s| s.as_str()).unwrap_or("");
        if !expected_str.split('|').any(|opt| opt == actual) {
            return false;
        }
    }
    true
}

fn collect_variant_apply(val: &serde_json::Value, out: &mut Vec<(String, i32, i32, i32, bool)>) {
    let item = match val {
        serde_json::Value::Array(arr) => arr.first(),
        other => Some(other),
    };
    let Some(obj) = item.and_then(|v| v.as_object()) else {
        return;
    };
    let Some(model) = obj.get("model").and_then(|v| v.as_str()) else {
        return;
    };
    let rx = obj.get("x").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
    let ry = obj.get("y").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
    let rz = obj.get("z").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
    let uvlock = obj.get("uvlock").and_then(|v| v.as_bool()).unwrap_or(false);
    out.push((model.to_string(), rx, ry, rz, uvlock));
}

fn build_fluid_model(state: &BlockState) -> ResolvedBlockModel {
    let sname = state.short_name();
    let is_water = state.is_water_tag || sname.contains("water");
    let still_tex = if is_water {
        "minecraft:block/water_still"
    } else {
        "minecraft:block/lava_still"
    };
    let flow_tex = if is_water {
        "minecraft:block/water_flow"
    } else {
        "minecraft:block/lava_flow"
    };
    let level: i32 = state
        .prop("level")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let top_px = if level >= 8 {
        16.0
    } else {
        (14.2 - (level as f32 * 1.7)).clamp(2.0, 14.5)
    };
    let tint = if is_water { Some(0) } else { None };
    let mut faces = std::collections::BTreeMap::new();
    for dir in [
        FaceDir::Up,
        FaceDir::Down,
        FaceDir::North,
        FaceDir::South,
        FaceDir::East,
        FaceDir::West,
    ] {
        let (tex, uv) = match dir {
            FaceDir::Up | FaceDir::Down => (still_tex, [0.0, 0.0, 16.0, 16.0]),
            _ => (flow_tex, [0.0, 16.0 - top_px, 16.0, 16.0]),
        };
        faces.insert(
            dir,
            ModelFace {
                uv: Some(uv),
                texture: tex.to_string(),
                rotation: 0,
                tint_index: tint,
                cullface: Some(dir),
            },
        );
    }
    ResolvedBlockModel::Elements(vec![ModelElement {
        from: [0.0, 0.0, 0.0],
        to: [16.0, top_px, 16.0],
        rotation: None,
        faces,
        rot_x: 0,
        rot_y: 0,
        rot_z: 0,
        uvlock: false,
    }])
}

const DYE_COLORS: &[&str] = &[
    "white",
    "orange",
    "magenta",
    "light_blue",
    "yellow",
    "lime",
    "pink",
    "gray",
    "light_gray",
    "cyan",
    "purple",
    "blue",
    "brown",
    "green",
    "red",
    "black",
];

fn extract_dye_color_prefix<'a>(short_name: &'a str, suffix: &str) -> Option<&'a str> {
    let prefix = short_name.strip_suffix(suffix)?;
    DYE_COLORS.iter().copied().find(|&c| c == prefix)
}

#[inline]
fn facing_rot_y_from_north(facing: &str) -> i32 {
    match facing {
        "east" => 90,
        "south" => 180,
        "west" => 270,
        _ => 0,
    }
}

#[inline]
fn facing_rot_y_from_south(facing: &str) -> i32 {
    match facing {
        "west" => 90,
        "north" => 180,
        "east" => 270,
        _ => 0,
    }
}

#[inline]
fn uv_rect(px0: f32, py0: f32, px1: f32, py1: f32, sheet_w: f32, sheet_h: f32) -> [f32; 4] {
    [
        px0 * 16.0 / sheet_w,
        py0 * 16.0 / sheet_h,
        px1 * 16.0 / sheet_w,
        py1 * 16.0 / sheet_h,
    ]
}

#[inline]
fn has_entity_tex(assets: &AssetIndex, rel_under_entity: &str) -> bool {
    assets.has_asset(&format!(
        "assets/minecraft/textures/entity/{}.png",
        rel_under_entity
    ))
}

fn peek_png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    const PNG_SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if bytes.len() < 24 || &bytes[..8] != PNG_SIG || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    Some((w, h))
}

fn entity_tex_dimensions(assets: &AssetIndex, rel_under_entity: &str) -> Option<(u32, u32)> {
    let path = format!(
        "assets/minecraft/textures/entity/{}.png",
        rel_under_entity
    );
    let bytes = assets.get_bytes(&path)?;
    if let Some(dims) = peek_png_dimensions(&bytes) {
        return Some(dims);
    }
    let img = image::load_from_memory(&bytes).ok()?;
    Some((img.width(), img.height()))
}

/// Returns logical UV sheet dimensions independent of HD resource-pack resolution scaling,
/// while preserving aspect ratio (e.g. 64x32 legacy skin vs 64x64 modern skin).
fn logical_entity_uv_dims(
    assets: &AssetIndex,
    rel_under_entity: &str,
    default_w: f32,
    default_h: f32,
) -> (f32, f32) {
    let Some((tw, th)) = entity_tex_dimensions(assets, rel_under_entity) else {
        return (default_w, default_h);
    };
    if tw == 0 || th == 0 {
        return (default_w, default_h);
    }
    let ratio = tw as f32 / th as f32;
    let def_ratio = default_w / default_h.max(1.0);
    if (ratio - def_ratio).abs() < 0.01 {
        (default_w, default_h)
    } else if (ratio - 2.0).abs() < 0.01 {
        (default_w, default_w * 0.5)
    } else if (ratio - 1.0).abs() < 0.01 {
        (default_w, default_w)
    } else {
        (default_w, (default_w / ratio).max(1.0))
    }
}

fn make_box_with_faces(
    from: [f32; 3],
    to: [f32; 3],
    face_specs: [(FaceDir, String, Option<[f32; 4]>, i32); 6],
    rot_x: i32,
    rot_y: i32,
    rot_z: i32,
    rotation: Option<ModelRotation>,
) -> ModelElement {
    let mut faces = std::collections::BTreeMap::new();
    for (dir, texture, uv, face_rot) in face_specs {
        faces.insert(
            dir,
            ModelFace {
                uv,
                texture,
                rotation: face_rot,
                tint_index: None,
                cullface: None,
            },
        );
    }
    ModelElement {
        from,
        to,
        rotation,
        faces,
        rot_x,
        rot_y,
        rot_z,
        uvlock: false,
    }
}

fn make_uniform_box(
    from: [f32; 3],
    to: [f32; 3],
    tex: &str,
    rot_x: i32,
    rot_y: i32,
    rot_z: i32,
    rotation: Option<ModelRotation>,
) -> ModelElement {
    let t = tex.to_string();
    make_box_with_faces(
        from,
        to,
        [
            (FaceDir::Up, t.clone(), None, 0),
            (FaceDir::Down, t.clone(), None, 0),
            (FaceDir::North, t.clone(), None, 0),
            (FaceDir::South, t.clone(), None, 0),
            (FaceDir::East, t.clone(), None, 0),
            (FaceDir::West, t, None, 0),
        ],
        rot_x,
        rot_y,
        rot_z,
        rotation,
    )
}

fn build_chest_model(state: &BlockState, assets: &AssetIndex) -> ResolvedBlockModel {
    let s = state.short_name();
    let facing = state.prop("facing").unwrap_or("north");
    let rot_y = facing_rot_y_from_north(facing);
    let chest_type = if s == "ender_chest" {
        "single"
    } else {
        state.prop("type").unwrap_or("single")
    };

    let (base_kind, fallback_body) = if s == "ender_chest" {
        ("ender", "minecraft:block/obsidian")
    } else if s == "trapped_chest" {
        ("trapped", "minecraft:block/oak_planks")
    } else {
        ("normal", "minecraft:block/oak_planks")
    };
    let fallback_latch = "minecraft:block/iron_block";

    // In MC, `type=left` connects toward `facing.getClockWise()` (East +X when facing North),
    // and `type=right` connects toward `facing.getCounterClockWise()` (West -X when facing North).
    let (x0, x1, lx0, lx1, tex_rel, is_double) = match chest_type {
        "left" => (1.0, 16.0, 15.0, 16.0, format!("chest/{}_left", base_kind), true),
        "right" => (0.0, 15.0, 0.0, 1.0, format!("chest/{}_right", base_kind), true),
        _ => (1.0, 15.0, 7.0, 9.0, format!("chest/{}", base_kind), false),
    };

    let base_from = [x0, 0.0, 1.0];
    let base_to = [x1, 10.0, 15.0];
    let lid_from = [x0, 9.0, 1.0];
    let lid_to = [x1, 14.0, 15.0];
    let latch_from = [lx0, 7.0, 0.0];
    let latch_to = [lx1, 11.0, 1.0];

    let resolved_rel = if has_entity_tex(assets, &tex_rel) {
        Some(tex_rel)
    } else {
        let single_rel = format!("chest/{}", base_kind);
        has_entity_tex(assets, &single_rel).then_some(single_rel)
    };

    if let Some(rel) = resolved_rel {
        let tex = format!("minecraft:entity/{}", rel);
        let w = 64.0f32;
        let h = 64.0f32;
        let use_double_uv = is_double && (rel.ends_with("_left") || rel.ends_with("_right"));
        let (base_el, lid_el, latch_el) = if use_double_uv {
            let mut base_el = make_box_with_faces(
                base_from,
                base_to,
                [
                    (FaceDir::Up, tex.clone(), Some(uv_rect(29.0, 19.0, 44.0, 33.0, w, h)), 0),
                    (FaceDir::Down, tex.clone(), Some(uv_rect(14.0, 19.0, 29.0, 33.0, w, h)), 0),
                    (FaceDir::North, tex.clone(), Some(uv_rect(58.0, 43.0, 43.0, 33.0, w, h)), 0),
                    (FaceDir::South, tex.clone(), Some(uv_rect(14.0, 43.0, 29.0, 33.0, w, h)), 0),
                    (FaceDir::East, tex.clone(), Some(uv_rect(0.0, 43.0, 14.0, 33.0, w, h)), 0),
                    (FaceDir::West, tex.clone(), Some(uv_rect(29.0, 43.0, 43.0, 33.0, w, h)), 0),
                ],
                0,
                rot_y,
                0,
                None,
            );
            let mut lid_el = make_box_with_faces(
                lid_from,
                lid_to,
                [
                    (FaceDir::Up, tex.clone(), Some(uv_rect(29.0, 0.0, 44.0, 14.0, w, h)), 0),
                    (FaceDir::Down, tex.clone(), Some(uv_rect(14.0, 0.0, 29.0, 14.0, w, h)), 0),
                    (FaceDir::North, tex.clone(), Some(uv_rect(58.0, 19.0, 43.0, 14.0, w, h)), 0),
                    (FaceDir::South, tex.clone(), Some(uv_rect(14.0, 19.0, 29.0, 14.0, w, h)), 0),
                    (FaceDir::East, tex.clone(), Some(uv_rect(0.0, 19.0, 14.0, 14.0, w, h)), 0),
                    (FaceDir::West, tex.clone(), Some(uv_rect(29.0, 19.0, 43.0, 14.0, w, h)), 0),
                ],
                0,
                rot_y,
                0,
                None,
            );
            let inner_seam = if chest_type == "left" {
                FaceDir::East
            } else {
                FaceDir::West
            };
            base_el.faces.remove(&inner_seam);
            lid_el.faces.remove(&inner_seam);
            let latch_el = make_box_with_faces(
                latch_from,
                latch_to,
                [
                    (FaceDir::Up, tex.clone(), Some(uv_rect(1.0, 0.0, 2.0, 1.0, w, h)), 0),
                    (FaceDir::Down, tex.clone(), Some(uv_rect(2.0, 0.0, 3.0, 1.0, w, h)), 0),
                    (FaceDir::North, tex.clone(), Some(uv_rect(1.0, 1.0, 2.0, 5.0, w, h)), 0),
                    (FaceDir::South, tex.clone(), Some(uv_rect(3.0, 1.0, 4.0, 5.0, w, h)), 0),
                    (FaceDir::East, tex.clone(), Some(uv_rect(0.0, 1.0, 1.0, 5.0, w, h)), 0),
                    (FaceDir::West, tex, Some(uv_rect(2.0, 1.0, 3.0, 5.0, w, h)), 0),
                ],
                0,
                rot_y,
                0,
                None,
            );
            (base_el, lid_el, latch_el)
        } else {
            let base_el = make_box_with_faces(
                base_from,
                base_to,
                [
                    (FaceDir::Up, tex.clone(), Some(uv_rect(28.0, 19.0, 42.0, 33.0, w, h)), 0),
                    (FaceDir::Down, tex.clone(), Some(uv_rect(14.0, 19.0, 28.0, 33.0, w, h)), 0),
                    (FaceDir::North, tex.clone(), Some(uv_rect(42.0, 43.0, 56.0, 33.0, w, h)), 0),
                    (FaceDir::South, tex.clone(), Some(uv_rect(14.0, 43.0, 28.0, 33.0, w, h)), 0),
                    (FaceDir::East, tex.clone(), Some(uv_rect(0.0, 43.0, 14.0, 33.0, w, h)), 0),
                    (FaceDir::West, tex.clone(), Some(uv_rect(28.0, 43.0, 42.0, 33.0, w, h)), 0),
                ],
                0,
                rot_y,
                0,
                None,
            );
            let lid_el = make_box_with_faces(
                lid_from,
                lid_to,
                [
                    (FaceDir::Up, tex.clone(), Some(uv_rect(28.0, 0.0, 42.0, 14.0, w, h)), 0),
                    (FaceDir::Down, tex.clone(), Some(uv_rect(14.0, 0.0, 28.0, 14.0, w, h)), 0),
                    (FaceDir::North, tex.clone(), Some(uv_rect(42.0, 19.0, 56.0, 14.0, w, h)), 0),
                    (FaceDir::South, tex.clone(), Some(uv_rect(14.0, 19.0, 28.0, 14.0, w, h)), 0),
                    (FaceDir::East, tex.clone(), Some(uv_rect(0.0, 19.0, 14.0, 14.0, w, h)), 0),
                    (FaceDir::West, tex.clone(), Some(uv_rect(28.0, 19.0, 42.0, 14.0, w, h)), 0),
                ],
                0,
                rot_y,
                0,
                None,
            );
            let latch_el = make_box_with_faces(
                latch_from,
                latch_to,
                [
                    (FaceDir::Up, tex.clone(), Some(uv_rect(1.0, 0.0, 3.0, 1.0, w, h)), 0),
                    (FaceDir::Down, tex.clone(), Some(uv_rect(3.0, 0.0, 5.0, 1.0, w, h)), 0),
                    (FaceDir::North, tex.clone(), Some(uv_rect(1.0, 1.0, 3.0, 5.0, w, h)), 0),
                    (FaceDir::South, tex.clone(), Some(uv_rect(4.0, 1.0, 6.0, 5.0, w, h)), 0),
                    (FaceDir::East, tex.clone(), Some(uv_rect(0.0, 1.0, 1.0, 5.0, w, h)), 0),
                    (FaceDir::West, tex, Some(uv_rect(3.0, 1.0, 4.0, 5.0, w, h)), 0),
                ],
                0,
                rot_y,
                0,
                None,
            );
            (base_el, lid_el, latch_el)
        };
        return ResolvedBlockModel::Elements(vec![base_el, lid_el, latch_el]);
    }

    ResolvedBlockModel::Elements(vec![
        make_uniform_box(base_from, base_to, fallback_body, 0, rot_y, 0, None),
        make_uniform_box(lid_from, lid_to, fallback_body, 0, rot_y, 0, None),
        make_uniform_box(latch_from, latch_to, fallback_latch, 0, rot_y, 0, None),
    ])
}

fn build_shulker_box_model(state: &BlockState, assets: &AssetIndex) -> ResolvedBlockModel {
    let s = state.short_name();
    let color = extract_dye_color_prefix(s, "_shulker_box");
    let facing = state.prop("facing").unwrap_or("up");
    let (rot_x, rot_y) = match facing {
        "down" => (180, 0),
        "north" => (90, 0),
        "east" => (90, 90),
        "south" => (90, 180),
        "west" => (90, 270),
        _ => (0, 0), // up
    };

    let tex_rel = match color {
        Some(c) => format!("shulker/shulker_{}", c),
        None => "shulker/shulker".to_string(),
    };

    if has_entity_tex(assets, &tex_rel) {
        let tex = format!("minecraft:entity/{}", tex_rel);
        let w = 64.0f32;
        let h = 64.0f32;
        // Closed shulker box: visible lower base (y=0..4) + 12px lid (y=4..16)
        let base_el = make_box_with_faces(
            [0.0, 0.0, 0.0],
            [16.0, 4.0, 16.0],
            [
                (FaceDir::Up, tex.clone(), Some(uv_rect(16.0, 28.0, 32.0, 44.0, w, h)), 0),
                (FaceDir::Down, tex.clone(), Some(uv_rect(32.0, 28.0, 48.0, 44.0, w, h)), 0),
                (FaceDir::North, tex.clone(), Some(uv_rect(16.0, 48.0, 32.0, 52.0, w, h)), 0),
                (FaceDir::South, tex.clone(), Some(uv_rect(48.0, 48.0, 64.0, 52.0, w, h)), 0),
                (FaceDir::East, tex.clone(), Some(uv_rect(0.0, 48.0, 16.0, 52.0, w, h)), 0),
                (FaceDir::West, tex.clone(), Some(uv_rect(32.0, 48.0, 48.0, 52.0, w, h)), 0),
            ],
            rot_x,
            rot_y,
            0,
            None,
        );
        let lid_el = make_box_with_faces(
            [0.0, 4.0, 0.0],
            [16.0, 16.0, 16.0],
            [
                (FaceDir::Up, tex.clone(), Some(uv_rect(16.0, 0.0, 32.0, 16.0, w, h)), 0),
                (FaceDir::Down, tex.clone(), Some(uv_rect(32.0, 0.0, 48.0, 16.0, w, h)), 0),
                (FaceDir::North, tex.clone(), Some(uv_rect(16.0, 16.0, 32.0, 28.0, w, h)), 0),
                (FaceDir::South, tex.clone(), Some(uv_rect(48.0, 16.0, 64.0, 28.0, w, h)), 0),
                (FaceDir::East, tex.clone(), Some(uv_rect(0.0, 16.0, 16.0, 28.0, w, h)), 0),
                (FaceDir::West, tex, Some(uv_rect(32.0, 16.0, 48.0, 28.0, w, h)), 0),
            ],
            rot_x,
            rot_y,
            0,
            None,
        );
        return ResolvedBlockModel::Elements(vec![base_el, lid_el]);
    }

    let fallback = format!("minecraft:block/{}_concrete", color.unwrap_or("purple"));
    ResolvedBlockModel::Elements(vec![make_uniform_box(
        [0.0, 0.0, 0.0],
        [16.0, 16.0, 16.0],
        &fallback,
        rot_x,
        rot_y,
        0,
        None,
    )])
}

fn build_bed_model(state: &BlockState, assets: &AssetIndex) -> ResolvedBlockModel {
    let s = state.short_name();
    let color = extract_dye_color_prefix(s, "_bed").unwrap_or("red");
    let facing = state.prop("facing").unwrap_or("north");
    let is_head = state.prop("part") == Some("head");
    let rot_y = facing_rot_y_from_north(facing);

    // Base orientation: facing=north -> head is at North (-Z), foot is at South (+Z).
    let (leg_z0, leg_z1) = if is_head { (0.0, 3.0) } else { (13.0, 16.0) };
    let leg_l_from = [0.0, 0.0, leg_z0];
    let leg_l_to = [3.0, 3.0, leg_z1];
    let leg_r_from = [13.0, 0.0, leg_z0];
    let leg_r_to = [16.0, 3.0, leg_z1];

    let tex_rel = format!("bed/{}", color);
    if has_entity_tex(assets, &tex_rel) {
        let tex = format!("minecraft:entity/{}", tex_rel);
        let w = 64.0f32;
        let h = 64.0f32;
        let mattress = if is_head {
            make_box_with_faces(
                [0.0, 3.0, 0.0],
                [16.0, 9.0, 16.0],
                [
                    (FaceDir::Up, tex.clone(), Some(uv_rect(6.0, 6.0, 22.0, 22.0, w, h)), 0),
                    (FaceDir::Down, tex.clone(), Some(uv_rect(28.0, 6.0, 44.0, 22.0, w, h)), 0),
                    (FaceDir::North, tex.clone(), Some(uv_rect(6.0, 6.0, 22.0, 0.0, w, h)), 0),
                    (FaceDir::South, tex.clone(), Some(uv_rect(6.0, 6.0, 22.0, 0.0, w, h)), 0),
                    (FaceDir::East, tex.clone(), Some(uv_rect(22.0, 6.0, 28.0, 22.0, w, h)), 90),
                    (FaceDir::West, tex.clone(), Some(uv_rect(0.0, 6.0, 6.0, 22.0, w, h)), 270),
                ],
                0,
                rot_y,
                0,
                None,
            )
        } else {
            make_box_with_faces(
                [0.0, 3.0, 0.0],
                [16.0, 9.0, 16.0],
                [
                    (FaceDir::Up, tex.clone(), Some(uv_rect(6.0, 28.0, 22.0, 44.0, w, h)), 0),
                    (FaceDir::Down, tex.clone(), Some(uv_rect(28.0, 28.0, 44.0, 44.0, w, h)), 0),
                    (FaceDir::North, tex.clone(), Some(uv_rect(22.0, 28.0, 38.0, 22.0, w, h)), 0),
                    (FaceDir::South, tex.clone(), Some(uv_rect(22.0, 28.0, 38.0, 22.0, w, h)), 0),
                    (FaceDir::East, tex.clone(), Some(uv_rect(22.0, 28.0, 28.0, 44.0, w, h)), 90),
                    (FaceDir::West, tex.clone(), Some(uv_rect(0.0, 28.0, 6.0, 44.0, w, h)), 270),
                ],
                0,
                rot_y,
                0,
                None,
            )
        };
        let make_leg = |from: [f32; 3], to: [f32; 3], y_off: f32| -> ModelElement {
            make_box_with_faces(
                from,
                to,
                [
                    (FaceDir::Up, tex.clone(), Some(uv_rect(53.0, y_off, 56.0, y_off + 3.0, w, h)), 0),
                    (FaceDir::Down, tex.clone(), Some(uv_rect(56.0, y_off, 59.0, y_off + 3.0, w, h)), 0),
                    (FaceDir::North, tex.clone(), Some(uv_rect(50.0, y_off + 3.0, 53.0, y_off + 6.0, w, h)), 0),
                    (FaceDir::South, tex.clone(), Some(uv_rect(56.0, y_off + 3.0, 59.0, y_off + 6.0, w, h)), 0),
                    (FaceDir::East, tex.clone(), Some(uv_rect(53.0, y_off + 3.0, 56.0, y_off + 6.0, w, h)), 0),
                    (FaceDir::West, tex.clone(), Some(uv_rect(59.0, y_off + 3.0, 62.0, y_off + 6.0, w, h)), 0),
                ],
                0,
                rot_y,
                0,
                None,
            )
        };
        let (y_off_l, y_off_r) = if is_head { (0.0, 6.0) } else { (12.0, 18.0) };
        return ResolvedBlockModel::Elements(vec![
            mattress,
            make_leg(leg_l_from, leg_l_to, y_off_l),
            make_leg(leg_r_from, leg_r_to, y_off_r),
        ]);
    }

    let wool = format!("minecraft:block/{}_wool", color);
    let planks = "minecraft:block/oak_planks";
    ResolvedBlockModel::Elements(vec![
        make_uniform_box([0.0, 3.0, 0.0], [16.0, 9.0, 16.0], &wool, 0, rot_y, 0, None),
        make_uniform_box(leg_l_from, leg_l_to, planks, 0, rot_y, 0, None),
        make_uniform_box(leg_r_from, leg_r_to, planks, 0, rot_y, 0, None),
    ])
}

fn build_banner_model(state: &BlockState) -> ResolvedBlockModel {
    let s = state.short_name();
    let is_wall = s.ends_with("_wall_banner");
    let color = if is_wall {
        extract_dye_color_prefix(s, "_wall_banner").unwrap_or("white")
    } else {
        extract_dye_color_prefix(s, "_banner").unwrap_or("white")
    };
    let wool = format!("minecraft:block/{}_wool", color);
    let planks = "minecraft:block/oak_planks";

    if is_wall {
        let facing = state.prop("facing").unwrap_or("north");
        let rot_y = facing_rot_y_from_south(facing);
        return ResolvedBlockModel::Elements(vec![
            make_uniform_box([1.0, 12.0, 0.0], [15.0, 14.0, 2.0], planks, 0, rot_y, 0, None),
            make_uniform_box([1.0, -14.0, 1.0], [15.0, 13.0, 2.0], &wool, 0, rot_y, 0, None),
        ]);
    }

    let rot_step: i32 = state
        .prop("rotation")
        .and_then(|v| v.parse::<i32>().ok())
        .unwrap_or(0);
    let angle = -((rot_step.rem_euclid(16)) as f32) * 22.5;
    let rot = Some(ModelRotation {
        origin: [8.0, 8.0, 8.0],
        axis: 'y',
        angle,
        rescale: false,
        euler_xyz: None,
    });
    ResolvedBlockModel::Elements(vec![
        make_uniform_box([7.0, 0.0, 7.0], [9.0, 28.0, 9.0], planks, 0, 0, 0, rot.clone()),
        make_uniform_box([1.0, 28.0, 7.0], [15.0, 30.0, 9.0], planks, 0, 0, 0, rot.clone()),
        make_uniform_box([1.0, 2.0, 9.0], [15.0, 29.0, 10.0], &wool, 0, 0, 0, rot),
    ])
}

fn build_head_or_skull_model(state: &BlockState, assets: &AssetIndex) -> ResolvedBlockModel {
    let s = state.short_name();
    let is_wall = s.contains("_wall_");
    let is_dragon = s.starts_with("dragon_");
    let is_piglin = s.starts_with("piglin_");

    let (rot_y, elem_rot) = if is_wall {
        let facing = state.prop("facing").unwrap_or("north");
        (facing_rot_y_from_north(facing), None)
    } else {
        let rot_step: i32 = state
            .prop("rotation")
            .and_then(|v| v.parse::<i32>().ok())
            .unwrap_or(0);
        // Base head faces North (-Z); MC rotation=0 faces South (+Z), 4=West, 8=North, 12=East.
        let angle = 180.0 - ((rot_step.rem_euclid(16)) as f32) * 22.5;
        (
            0,
            Some(ModelRotation {
                origin: [8.0, 8.0, 8.0],
                axis: 'y',
                angle,
                rescale: false,
                euler_xyz: None,
            }),
        )
    };

    if is_dragon {
        let (head_from, head_to, snout_from, snout_to) = if is_wall {
            (
                [2.0, 3.0, 4.0],
                [14.0, 13.0, 16.0],
                [4.0, 3.0, -2.0],
                [12.0, 9.0, 4.0],
            )
        } else {
            (
                [2.0, 0.0, 2.0],
                [14.0, 10.0, 14.0],
                [4.0, 0.0, -4.0],
                [12.0, 6.0, 2.0],
            )
        };
        let rel = "enderdragon/dragon";
        if has_entity_tex(assets, rel) {
            let (tw, th) = entity_tex_dimensions(assets, rel).unwrap_or((256, 256));
            let w = tw as f32;
            let h = th as f32;
            let tex = format!("minecraft:entity/{}", rel);
            let head = make_box_with_faces(
                head_from,
                head_to,
                [
                    (FaceDir::Up, tex.clone(), Some(uv_rect(128.0, 30.0, 144.0, 46.0, w, h)), 0),
                    (FaceDir::Down, tex.clone(), Some(uv_rect(144.0, 30.0, 160.0, 46.0, w, h)), 0),
                    (FaceDir::North, tex.clone(), Some(uv_rect(128.0, 46.0, 144.0, 62.0, w, h)), 0),
                    (FaceDir::South, tex.clone(), Some(uv_rect(160.0, 46.0, 176.0, 62.0, w, h)), 0),
                    (FaceDir::East, tex.clone(), Some(uv_rect(112.0, 46.0, 128.0, 62.0, w, h)), 0),
                    (FaceDir::West, tex.clone(), Some(uv_rect(144.0, 46.0, 160.0, 62.0, w, h)), 0),
                ],
                0,
                rot_y,
                0,
                elem_rot.clone(),
            );
            let snout = make_box_with_faces(
                snout_from,
                snout_to,
                [
                    (FaceDir::Up, tex.clone(), Some(uv_rect(192.0, 44.0, 204.0, 60.0, w, h)), 0),
                    (FaceDir::Down, tex.clone(), Some(uv_rect(204.0, 44.0, 216.0, 60.0, w, h)), 0),
                    (FaceDir::North, tex.clone(), Some(uv_rect(192.0, 60.0, 204.0, 65.0, w, h)), 0),
                    (FaceDir::South, tex.clone(), Some(uv_rect(220.0, 60.0, 232.0, 65.0, w, h)), 0),
                    (FaceDir::East, tex.clone(), Some(uv_rect(176.0, 60.0, 192.0, 65.0, w, h)), 0),
                    (FaceDir::West, tex, Some(uv_rect(204.0, 60.0, 220.0, 65.0, w, h)), 0),
                ],
                0,
                rot_y,
                0,
                elem_rot,
            );
            return ResolvedBlockModel::Elements(vec![head, snout]);
        }
        return ResolvedBlockModel::Elements(vec![
            make_uniform_box(head_from, head_to, "minecraft:block/blackstone", 0, rot_y, 0, elem_rot.clone()),
            make_uniform_box(snout_from, snout_to, "minecraft:block/blackstone", 0, rot_y, 0, elem_rot),
        ]);
    }

    let (box_from, box_to) = if is_wall {
        ([4.0, 4.0, 8.0], [12.0, 12.0, 16.0])
    } else {
        ([4.0, 0.0, 4.0], [12.0, 8.0, 12.0])
    };

    let (entity_candidates, fallback_tex): (&[&str], &str) = if s.starts_with("wither_skeleton_") {
        (&["skeleton/wither_skeleton"], "minecraft:block/coal_block")
    } else if s.starts_with("skeleton_") {
        (&["skeleton/skeleton"], "minecraft:block/bone_block_side")
    } else if s.starts_with("zombie_") {
        (&["zombie/zombie"], "minecraft:block/moss_block")
    } else if s.starts_with("creeper_") {
        (&["creeper/creeper"], "minecraft:block/lime_concrete")
    } else if s.starts_with("piglin_") {
        (&["piglin/piglin"], "minecraft:block/pink_terracotta")
    } else if s.starts_with("player_") {
        (&["player/wide/steve", "steve"], "minecraft:block/oak_planks")
    } else {
        (&[], "minecraft:block/bone_block_side")
    };

    if let Some(&rel) = entity_candidates.iter().find(|&&r| has_entity_tex(assets, r)) {
        let (w, h) = logical_entity_uv_dims(assets, rel, 64.0, 64.0);
        let tex = format!("minecraft:entity/{}", rel);
        let face_specs = if is_piglin {
            [
                (FaceDir::Up, tex.clone(), Some(uv_rect(8.0, 0.0, 18.0, 8.0, w, h)), 0),
                (FaceDir::Down, tex.clone(), Some(uv_rect(18.0, 0.0, 28.0, 8.0, w, h)), 0),
                (FaceDir::North, tex.clone(), Some(uv_rect(8.0, 8.0, 18.0, 16.0, w, h)), 0),
                (FaceDir::South, tex.clone(), Some(uv_rect(26.0, 8.0, 36.0, 16.0, w, h)), 0),
                (FaceDir::East, tex.clone(), Some(uv_rect(0.0, 8.0, 8.0, 16.0, w, h)), 0),
                (FaceDir::West, tex, Some(uv_rect(18.0, 8.0, 26.0, 16.0, w, h)), 0),
            ]
        } else {
            [
                (FaceDir::Up, tex.clone(), Some(uv_rect(8.0, 0.0, 16.0, 8.0, w, h)), 0),
                (FaceDir::Down, tex.clone(), Some(uv_rect(16.0, 0.0, 24.0, 8.0, w, h)), 0),
                (FaceDir::North, tex.clone(), Some(uv_rect(8.0, 8.0, 16.0, 16.0, w, h)), 0),
                (FaceDir::South, tex.clone(), Some(uv_rect(24.0, 8.0, 32.0, 16.0, w, h)), 0),
                (FaceDir::East, tex.clone(), Some(uv_rect(0.0, 8.0, 8.0, 16.0, w, h)), 0),
                (FaceDir::West, tex, Some(uv_rect(16.0, 8.0, 24.0, 16.0, w, h)), 0),
            ]
        };
        return ResolvedBlockModel::Elements(vec![make_box_with_faces(
            box_from,
            box_to,
            face_specs,
            0,
            rot_y,
            0,
            elem_rot,
        )]);
    }

    ResolvedBlockModel::Elements(vec![make_uniform_box(
        box_from,
        box_to,
        fallback_tex,
        0,
        rot_y,
        0,
        elem_rot,
    )])
}

fn build_decorated_pot_model(state: &BlockState, assets: &AssetIndex) -> ResolvedBlockModel {
    let facing = state.prop("facing").unwrap_or("north");
    let rot_y = facing_rot_y_from_north(facing);

    let has_side = has_entity_tex(assets, "decorated_pot/decorated_pot_side");
    let has_base = has_entity_tex(assets, "decorated_pot/decorated_pot_base");

    if has_side || has_base {
        let side_tex = if has_side {
            "minecraft:entity/decorated_pot/decorated_pot_side".to_string()
        } else {
            "minecraft:block/terracotta".to_string()
        };
        let base_tex = if has_base {
            "minecraft:entity/decorated_pot/decorated_pot_base".to_string()
        } else {
            "minecraft:block/terracotta".to_string()
        };
        let body_side_uv = if has_side {
            Some([1.0, 0.0, 15.0, 16.0])
        } else {
            None
        };
        let body_cap_uv = if has_base {
            Some(uv_rect(0.0, 13.0, 14.0, 27.0, 32.0, 32.0))
        } else {
            None
        };
        let neck_side_uv = if has_base {
            Some(uv_rect(0.0, 11.0, 6.0, 12.0, 32.0, 32.0))
        } else {
            None
        };
        let collar_top_uv = if has_base {
            Some(uv_rect(8.0, 0.0, 16.0, 8.0, 32.0, 32.0))
        } else {
            None
        };
        let collar_side_uv = if has_base {
            Some(uv_rect(0.0, 8.0, 8.0, 11.0, 32.0, 32.0))
        } else {
            None
        };

        let body = make_box_with_faces(
            [1.0, 0.0, 1.0],
            [15.0, 16.0, 15.0],
            [
                (FaceDir::Up, base_tex.clone(), body_cap_uv, 0),
                (FaceDir::Down, base_tex.clone(), body_cap_uv, 0),
                (FaceDir::North, side_tex.clone(), body_side_uv, 0),
                (FaceDir::South, side_tex.clone(), body_side_uv, 0),
                (FaceDir::East, side_tex.clone(), body_side_uv, 0),
                (FaceDir::West, side_tex, body_side_uv, 0),
            ],
            0,
            rot_y,
            0,
            None,
        );
        let neck = make_box_with_faces(
            [5.0, 16.0, 5.0],
            [11.0, 17.0, 11.0],
            [
                (FaceDir::Up, base_tex.clone(), collar_top_uv, 0),
                (FaceDir::Down, base_tex.clone(), collar_top_uv, 0),
                (FaceDir::North, base_tex.clone(), neck_side_uv, 0),
                (FaceDir::South, base_tex.clone(), neck_side_uv, 0),
                (FaceDir::East, base_tex.clone(), neck_side_uv, 0),
                (FaceDir::West, base_tex.clone(), neck_side_uv, 0),
            ],
            0,
            rot_y,
            0,
            None,
        );
        let collar = make_box_with_faces(
            [4.0, 17.0, 4.0],
            [12.0, 20.0, 12.0],
            [
                (FaceDir::Up, base_tex.clone(), collar_top_uv, 0),
                (FaceDir::Down, base_tex.clone(), collar_top_uv, 0),
                (FaceDir::North, base_tex.clone(), collar_side_uv, 0),
                (FaceDir::South, base_tex.clone(), collar_side_uv, 0),
                (FaceDir::East, base_tex.clone(), collar_side_uv, 0),
                (FaceDir::West, base_tex, collar_side_uv, 0),
            ],
            0,
            rot_y,
            0,
            None,
        );
        return ResolvedBlockModel::Elements(vec![body, neck, collar]);
    }

    let fallback = "minecraft:block/terracotta";
    ResolvedBlockModel::Elements(vec![
        make_uniform_box([1.0, 0.0, 1.0], [15.0, 16.0, 15.0], fallback, 0, rot_y, 0, None),
        make_uniform_box([5.0, 16.0, 5.0], [11.0, 17.0, 11.0], fallback, 0, rot_y, 0, None),
        make_uniform_box([4.0, 17.0, 4.0], [12.0, 20.0, 12.0], fallback, 0, rot_y, 0, None),
    ])
}

fn build_conduit_model(assets: &AssetIndex) -> ResolvedBlockModel {
    let rel = "conduit/base";
    if has_entity_tex(assets, rel) {
        let (w, h) = logical_entity_uv_dims(assets, rel, 32.0, 16.0);
        let tex = format!("minecraft:entity/{}", rel);
        return ResolvedBlockModel::Elements(vec![make_box_with_faces(
            [5.0, 5.0, 5.0],
            [11.0, 11.0, 11.0],
            [
                (FaceDir::Up, tex.clone(), Some(uv_rect(6.0, 0.0, 12.0, 6.0, w, h)), 0),
                (FaceDir::Down, tex.clone(), Some(uv_rect(12.0, 0.0, 18.0, 6.0, w, h)), 0),
                (FaceDir::North, tex.clone(), Some(uv_rect(6.0, 6.0, 12.0, 12.0, w, h)), 0),
                (FaceDir::South, tex.clone(), Some(uv_rect(18.0, 6.0, 24.0, 12.0, w, h)), 0),
                (FaceDir::East, tex.clone(), Some(uv_rect(0.0, 6.0, 6.0, 12.0, w, h)), 0),
                (FaceDir::West, tex, Some(uv_rect(12.0, 6.0, 18.0, 12.0, w, h)), 0),
            ],
            0,
            0,
            0,
            None,
        )]);
    }

    ResolvedBlockModel::Elements(vec![make_uniform_box(
        [5.0, 5.0, 5.0],
        [11.0, 11.0, 11.0],
        "minecraft:block/prismarine_bricks",
        0,
        0,
        0,
        None,
    )])
}

fn fallback_model_for_special(state: &BlockState, assets: &AssetIndex) -> ResolvedBlockModel {
    let s = state.short_name();
    if s == "chest" || s == "trapped_chest" || s == "ender_chest" || s.contains("chest") {
        return build_chest_model(state, assets);
    }
    if s == "shulker_box" || s.ends_with("_shulker_box") || s.contains("shulker") {
        return build_shulker_box_model(state, assets);
    }
    if s == "bed" || s.ends_with("_bed") {
        return build_bed_model(state, assets);
    }
    if s.ends_with("_banner") || s.contains("banner") {
        return build_banner_model(state);
    }
    if s.ends_with("_skull") || s.ends_with("_head") {
        return build_head_or_skull_model(state, assets);
    }
    if s == "decorated_pot" {
        return build_decorated_pot_model(state, assets);
    }
    if s == "conduit" {
        return build_conduit_model(assets);
    }
    // Check if there's an eponymous texture in block/ or blocks/
    let (ns, short) = split_namespaced(&state.name);
    let cand_tex = format!("{}:block/{}", ns, short);
    if assets.has_asset(&format!("assets/{}/textures/block/{}.png", ns, short))
        || assets.has_asset(&format!("assets/{}/textures/blocks/{}.png", ns, short))
    {
        return single_box_model([0.0, 0.0, 0.0], [16.0, 16.0, 16.0], &cand_tex);
    }
    ResolvedBlockModel::Empty
}

fn single_box_model(from: [f32; 3], to: [f32; 3], tex: &str) -> ResolvedBlockModel {
    let mut faces = std::collections::BTreeMap::new();
    for dir in [
        FaceDir::Up,
        FaceDir::Down,
        FaceDir::North,
        FaceDir::South,
        FaceDir::East,
        FaceDir::West,
    ] {
        faces.insert(
            dir,
            ModelFace {
                uv: Some([0.0, 0.0, 16.0, 16.0]),
                texture: tex.to_string(),
                rotation: 0,
                tint_index: None,
                cullface: None,
            },
        );
    }
    ResolvedBlockModel::Elements(vec![ModelElement {
        from,
        to,
        rotation: None,
        faces,
        rot_x: 0,
        rot_y: 0,
        rot_z: 0,
        uvlock: false,
    }])
}

/// Builds the hanging golden bell body, flared rim, and top mounting collar
/// rendered by Minecraft's `BellRenderer` (absent from the blockstate JSON which
/// only defines the stone posts and wooden bar).
fn build_bell_body_elements(state: &BlockState, assets: &AssetIndex) -> Vec<ModelElement> {
    let facing = state.prop("facing").unwrap_or("north");
    let rot_y = facing_rot_y_from_north(facing);

    // All 4 vanilla bell support models (floor, ceiling, single_wall, double_wall)
    // place the bottom of the wooden support bar/hanger at y = 13.0 centered at (8, y, 8).
    let y_shift = 0.0f32;

    if has_entity_tex(assets, "bell/bell_body") {
        let tex = "minecraft:entity/bell/bell_body".to_string();
        let (w, h) = (32.0f32, 32.0f32);

        // Upper bell body (6x7x6 px)
        let upper = make_box_with_faces(
            [5.0, 6.0 + y_shift, 5.0],
            [11.0, 13.0 + y_shift, 11.0],
            [
                (FaceDir::Up, tex.clone(), Some(uv_rect(6.0, 0.0, 12.0, 6.0, w, h)), 0),
                (FaceDir::Down, tex.clone(), Some(uv_rect(12.0, 0.0, 18.0, 6.0, w, h)), 0),
                (FaceDir::East, tex.clone(), Some(uv_rect(0.0, 6.0, 6.0, 13.0, w, h)), 0),
                (FaceDir::North, tex.clone(), Some(uv_rect(6.0, 6.0, 12.0, 13.0, w, h)), 0),
                (FaceDir::West, tex.clone(), Some(uv_rect(12.0, 6.0, 18.0, 13.0, w, h)), 0),
                (FaceDir::South, tex.clone(), Some(uv_rect(18.0, 6.0, 24.0, 13.0, w, h)), 0),
            ],
            0,
            rot_y,
            0,
            None,
        );

        // Flared lower rim (8x2x8 px) with dark hollow underside
        let rim = make_box_with_faces(
            [4.0, 4.0 + y_shift, 4.0],
            [12.0, 6.0 + y_shift, 12.0],
            [
                (FaceDir::Up, tex.clone(), Some(uv_rect(8.0, 13.0, 16.0, 21.0, w, h)), 0),
                (FaceDir::Down, tex.clone(), Some(uv_rect(16.0, 13.0, 24.0, 21.0, w, h)), 0),
                (FaceDir::East, tex.clone(), Some(uv_rect(0.0, 21.0, 8.0, 23.0, w, h)), 0),
                (FaceDir::North, tex.clone(), Some(uv_rect(8.0, 21.0, 16.0, 23.0, w, h)), 0),
                (FaceDir::West, tex.clone(), Some(uv_rect(16.0, 21.0, 24.0, 23.0, w, h)), 0),
                (FaceDir::South, tex.clone(), Some(uv_rect(24.0, 21.0, 32.0, 23.0, w, h)), 0),
            ],
            0,
            rot_y,
            0,
            None,
        );

        // Top mounting lug / collar connecting into the wooden bar/hanger at y = 13
        let lug_uv = Some(uv_rect(8.0, 2.0, 10.0, 4.0, w, h));
        let lug = make_box_with_faces(
            [7.0, 12.5 + y_shift, 7.0],
            [9.0, 13.5 + y_shift, 9.0],
            [
                (FaceDir::Up, tex.clone(), lug_uv, 0),
                (FaceDir::Down, tex.clone(), lug_uv, 0),
                (FaceDir::North, tex.clone(), lug_uv, 0),
                (FaceDir::South, tex.clone(), lug_uv, 0),
                (FaceDir::East, tex.clone(), lug_uv, 0),
                (FaceDir::West, tex, lug_uv, 0),
            ],
            0,
            rot_y,
            0,
            None,
        );

        return vec![upper, rim, lug];
    }

    // Fallback when entity/bell/bell_body.png is unavailable: use solid gold_block
    // (never block/bell_* which are 75%-transparent corner-packed sprites).
    let gold = "minecraft:block/gold_block";
    vec![
        make_uniform_box([5.0, 6.0 + y_shift, 5.0], [11.0, 13.0 + y_shift, 11.0], gold, 0, rot_y, 0, None),
        make_uniform_box([4.0, 4.0 + y_shift, 4.0], [12.0, 6.0 + y_shift, 12.0], gold, 0, rot_y, 0, None),
        make_uniform_box([7.0, 12.5 + y_shift, 7.0], [9.0, 13.5 + y_shift, 9.0], gold, 0, rot_y, 0, None),
    ]
}

fn is_relevant_asset_path(name: &str) -> bool {
    if !name.starts_with("assets/") {
        return false;
    }
    let valid_ext = name.ends_with(".json")
        || name.ends_with(".png")
        || name.ends_with(".mcmeta")
        || name.ends_with(".obj")
        || name.ends_with(".mtl");
    if !valid_ext {
        return false;
    }
    if name.contains("/blockstates/") {
        return true;
    }
    if name.contains("/models/") {
        return !name.contains("/models/item/");
    }
    if name.contains("/font/") {
        return true;
    }
    if name.contains("/textures/") {
        if name.contains("/textures/colormap/") {
            return name.ends_with("/grass.png")
                || name.ends_with("/foliage.png")
                || name.ends_with("/dry_foliage.png");
        }
        if name.contains("/textures/gui/")
            || name.contains("/textures/particle/")
            || name.contains("/textures/mob_effect/")
            || name.contains("/textures/painting/")
            || name.contains("/textures/models/armor/")
            || name.contains("/textures/misc/")
            || name.contains("/textures/effect/")
        {
            return false;
        }
        if name.contains("/textures/entity/") {
            return name.contains("/textures/entity/signs/")
                || name.contains("/textures/entity/chest/")
                || name.contains("/textures/entity/bed/")
                || name.contains("/textures/entity/shulker/")
                || name.ends_with("/textures/entity/banner_base.png")
                || name.contains("/textures/entity/banner/")
                || name.contains("/textures/entity/bell/")
                || name.contains("/textures/entity/conduit/")
                || name.contains("/textures/entity/decorated_pot/")
                || name.contains("/textures/entity/player/")
                || name.ends_with("/textures/entity/steve.png")
                || name.contains("/textures/entity/zombie/")
                || name.contains("/textures/entity/skeleton/")
                || name.contains("/textures/entity/creeper/")
                || name.contains("/textures/entity/enderdragon/")
                || name.contains("/textures/entity/piglin/");
        }
        return true;
    }
    false
}

type IndexedZipEntries = (Option<ZipArchive<BufReader<File>>>, Vec<(String, usize)>);

fn index_relevant_zip_entries(path: &Path) -> IndexedZipEntries {
    let Ok(file) = File::open(path) else {
        return (None, Vec::new());
    };
    let Ok(archive) = ZipArchive::new(BufReader::new(file)) else {
        return (None, Vec::new());
    };
    let mut out = Vec::new();
    for i in 0..archive.len() {
        let Some(raw_name) = archive.name_for_index(i) else {
            continue;
        };
        if raw_name.ends_with('/') || raw_name.ends_with('\\') {
            continue;
        }
        let rb = raw_name.as_bytes();
        if rb.len() < 7
            || (!rb[..7].eq_ignore_ascii_case(b"assets/")
                && !rb[..7].eq_ignore_ascii_case(b"assets\\"))
        {
            continue;
        }
        let name = raw_name.replace('\\', "/").to_lowercase();
        if is_relevant_asset_path(&name) {
            out.push((name, i));
        }
    }
    if out.is_empty() {
        (None, out)
    } else {
        (Some(archive), out)
    }
}

fn index_relevant_dir_entries(root: &Path) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    let assets_root = root.join("assets");
    if !assets_root.is_dir() {
        return out;
    }
    let mut stack = vec![assets_root];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut children: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        children.sort();
        for p in children {
            if p.is_symlink() {
                continue;
            }
            if p.is_dir() {
                stack.push(p);
            } else if p.is_file() {
                let Ok(rel) = p.strip_prefix(root) else {
                    continue;
                };
                let name = rel.to_string_lossy().replace('\\', "/").to_lowercase();
                if is_relevant_asset_path(&name) {
                    out.push((name, p));
                }
            }
        }
    }
    out
}

fn probe_vanilla_jar(path: &Path) -> Option<Option<i32>> {
    const MAX_VERSION_JSON_BYTES: usize = 1024 * 1024;
    if !path.is_file() {
        return None;
    }
    let file = File::open(path).ok()?;
    let mut archive = ZipArchive::new(BufReader::new(file)).ok()?;
    let has_stone = archive
        .index_for_name("assets/minecraft/textures/block/stone.png")
        .is_some()
        || archive
            .index_for_name("assets/minecraft/textures/blocks/stone.png")
            .is_some();
    if !has_stone {
        return None;
    }
    let world_version = (|| -> Option<i32> {
        let entry = archive.by_name("version.json").ok()?;
        let mut buf = Vec::with_capacity((entry.size().min(64 * 1024)) as usize);
        let mut limited = std::io::Read::take(entry, (MAX_VERSION_JSON_BYTES as u64) + 1);
        std::io::Read::read_to_end(&mut limited, &mut buf).ok()?;
        if buf.len() > MAX_VERSION_JSON_BYTES {
            return None;
        }
        let val: serde_json::Value = serde_json::from_slice(&buf).ok()?;
        val.get("world_version")
            .and_then(|v| v.as_i64())
            .map(|v| v as i32)
    })();
    Some(world_version)
}

pub fn is_valid_vanilla_jar(path: &Path) -> bool {
    probe_vanilla_jar(path).is_some()
}

pub fn parse_mc_version_tuple(s: &str) -> Option<(u32, u32, u32)> {
    let mut best: Option<(u32, u32, u32)> = None;
    for raw_tok in s.split(['/', '\\', '-', '_', ' ']) {
        let tok = raw_tok
            .trim()
            .trim_end_matches(".jar")
            .trim_end_matches(".JAR");
        if tok.is_empty() {
            continue;
        }
        let parts: Vec<&str> = tok.split('.').collect();
        if !(parts.len() == 2 || parts.len() == 3) {
            continue;
        }
        if !parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        {
            continue;
        }
        let Ok(maj) = parts[0].parse::<u32>() else {
            continue;
        };
        let Ok(min) = parts[1].parse::<u32>() else {
            continue;
        };
        let pat = if parts.len() == 3 {
            let Ok(v) = parts[2].parse::<u32>() else {
                continue;
            };
            v
        } else {
            0
        };
        let is_mc = (maj == 1 && (13..=99).contains(&min) && pat <= 99)
            || ((26..=99).contains(&maj) && min <= 99 && pat <= 99);
        if is_mc {
            best = Some((maj, min, pat));
        }
    }
    best
}

#[cfg(test)]
pub fn read_jar_world_version(path: &Path) -> Option<i32> {
    const MAX_VERSION_JSON_BYTES: usize = 1024 * 1024;
    let file = File::open(path).ok()?;
    let mut archive = ZipArchive::new(BufReader::new(file)).ok()?;
    let entry = archive.by_name("version.json").ok()?;
    let mut buf = Vec::with_capacity((entry.size().min(64 * 1024)) as usize);
    let mut limited = std::io::Read::take(entry, (MAX_VERSION_JSON_BYTES as u64) + 1);
    std::io::Read::read_to_end(&mut limited, &mut buf).ok()?;
    if buf.len() > MAX_VERSION_JSON_BYTES {
        return None;
    }
    let val: serde_json::Value = serde_json::from_slice(&buf).ok()?;
    val.get("world_version")
        .and_then(|v| v.as_i64())
        .map(|v| v as i32)
}

fn jar_probe_thread_limit() -> usize {
    std::env::var("MCGM_JAR_PROBE_THREADS")
        .ok()
        .and_then(|s| s.trim().parse::<usize>().ok())
        .map(|n| n.clamp(1, 8))
        .unwrap_or(2)
}

#[cfg(test)]
pub fn select_best_vanilla_jar(
    candidates: Vec<(String, PathBuf)>,
    world_ver: Option<&crate::anvil::WorldVersionInfo>,
) -> Option<PathBuf> {
    select_best_vanilla_jar_detailed(candidates, world_ver).map(|(p, _)| p)
}

pub fn select_best_vanilla_jar_detailed(
    candidates: Vec<(String, PathBuf)>,
    world_ver: Option<&crate::anvil::WorldVersionInfo>,
) -> Option<(PathBuf, bool)> {
    use std::sync::atomic::{AtomicBool, Ordering};

    if candidates.is_empty() {
        return None;
    }

    let target_dv = world_ver.and_then(|v| v.data_version);
    let target_ver = world_ver
        .and_then(|v| v.name.as_deref())
        .and_then(parse_mc_version_tuple);
    let allow_early_exit = target_dv.is_some() || target_ver.is_some();

    type JarScoreKey = (u8, u8, i64, (u32, u32, u32));
    struct PreRankedCandidate {
        name: String,
        path: PathBuf,
        non_loader_tier: u8,
        ver: (u32, u32, u32),
        pre_rank: (u8, u8, i64, (u32, u32, u32)),
    }

    let mut seen: HashSet<String> = HashSet::with_capacity(candidates.len());
    let mut ranked: Vec<PreRankedCandidate> = Vec::with_capacity(candidates.len());
    for (name, path) in candidates {
        let dedup_key = path.to_string_lossy().to_lowercase();
        if !seen.insert(dedup_key) {
            continue;
        }
        let is_loader = is_loader_jar(&name, &path);
        let non_loader_tier = if is_loader { 0u8 } else { 1u8 };
        let ver = parse_mc_version_tuple(&name)
            .or_else(|| parse_mc_version_tuple(&path.to_string_lossy()))
            .unwrap_or((0, 0, 0));
        let pre_rank = if let Some(target) = target_ver {
            let (match_tier, tie_bias) = if ver == target {
                (4u8, 0i64)
            } else if ver.0 == target.0 && ver.1 == target.1 && ver.2 >= target.2 {
                (3u8, -((ver.2 - target.2) as i64))
            } else if ver > target {
                (2u8, -((ver.0 as i64 * 10000) + (ver.1 as i64 * 100) + ver.2 as i64))
            } else if ver.0 == target.0 && ver.1 == target.1 {
                (1u8, ver.2 as i64)
            } else {
                (0u8, (ver.0 as i64 * 10000) + (ver.1 as i64 * 100) + ver.2 as i64)
            };
            (match_tier, non_loader_tier, tie_bias, ver)
        } else {
            let ver_score = (ver.0 as i64 * 10000) + (ver.1 as i64 * 100) + ver.2 as i64;
            (non_loader_tier, 0u8, ver_score, ver)
        };
        ranked.push(PreRankedCandidate {
            name,
            path,
            non_loader_tier,
            ver,
            pre_rank,
        });
    }

    // Sort highest likelihood first so exact matches terminate early without opening unrelated JARs.
    ranked.sort_by(|a, b| b.pre_rank.cmp(&a.pre_rank).then_with(|| b.name.cmp(&a.name)));

    let score_candidate = |cand: &PreRankedCandidate| -> Option<(JarScoreKey, String, PathBuf, bool)> {
        let jar_dv = probe_vanilla_jar(&cand.path)?;
        let (key, exact) = if let Some(tdv) = target_dv {
            if let Some(jdv) = jar_dv {
                let (match_tier, tie_bias, is_exact) = if jdv == tdv {
                    (4u8, 0i64, true)
                } else if jdv > tdv {
                    (3u8, -((jdv - tdv) as i64), false)
                } else {
                    (1u8, jdv as i64, false)
                };
                ((match_tier, cand.non_loader_tier, tie_bias, cand.ver), is_exact)
            } else {
                let ver_score =
                    (cand.ver.0 as i64 * 10000) + (cand.ver.1 as i64 * 100) + cand.ver.2 as i64;
                let is_exact = target_ver.is_some_and(|t| t == cand.ver);
                ((2u8, cand.non_loader_tier, ver_score, cand.ver), is_exact)
            }
        } else if let Some(target) = target_ver {
            let (match_tier, tie_bias, is_exact) = if cand.ver == target {
                (4u8, 0i64, true)
            } else if cand.ver.0 == target.0 && cand.ver.1 == target.1 && cand.ver.2 >= target.2 {
                (3u8, -((cand.ver.2 - target.2) as i64), false)
            } else if cand.ver > target {
                (
                    2u8,
                    -((cand.ver.0 as i64 * 10000) + (cand.ver.1 as i64 * 100) + cand.ver.2 as i64),
                    false,
                )
            } else if cand.ver.0 == target.0 && cand.ver.1 == target.1 {
                (1u8, cand.ver.2 as i64, false)
            } else {
                (
                    0u8,
                    (cand.ver.0 as i64 * 10000) + (cand.ver.1 as i64 * 100) + cand.ver.2 as i64,
                    false,
                )
            };
            ((match_tier, cand.non_loader_tier, tie_bias, cand.ver), is_exact)
        } else {
            let ver_score =
                (cand.ver.0 as i64 * 10000) + (cand.ver.1 as i64 * 100) + cand.ver.2 as i64;
            ((cand.non_loader_tier, 0u8, ver_score, cand.ver), false)
        };
        Some((key, cand.name.clone(), cand.path.clone(), exact))
    };

    let is_unbeatable = |key: JarScoreKey| allow_early_exit && key.0 == 4 && key.1 == 1;

    let mut scored: Vec<(JarScoreKey, String, PathBuf, bool)> = Vec::new();
    let mut split_idx = 0usize;

    // Fast sequential path for exact version-name non-loader candidates (opens only 1 JAR on hit).
    if target_ver.is_some() {
        while split_idx < ranked.len()
            && ranked[split_idx].pre_rank.0 == 4
            && ranked[split_idx].non_loader_tier == 1
        {
            if let Some(item) = score_candidate(&ranked[split_idx]) {
                if is_unbeatable(item.0) {
                    return Some((item.2, item.3));
                }
                scored.push(item);
            }
            split_idx += 1;
        }
    }

    let remaining = &ranked[split_idx..];
    if !remaining.is_empty() {
        let probe_threads = jar_probe_thread_limit().min(remaining.len()).max(1);
        if probe_threads == 1 {
            for cand in remaining {
                if let Some(item) = score_candidate(cand) {
                    if is_unbeatable(item.0) {
                        return Some((item.2, item.3));
                    }
                    scored.push(item);
                }
            }
        } else if let Ok(pool) = rayon::ThreadPoolBuilder::new()
            .num_threads(probe_threads)
            .build()
        {
            let found_exact = AtomicBool::new(false);
            let batch_size = probe_threads * 2;
            for batch in remaining.chunks(batch_size) {
                let mut batch_scored: Vec<(JarScoreKey, String, PathBuf, bool)> = pool.install(|| {
                    batch
                        .par_iter()
                        .filter_map(|cand| {
                            if found_exact.load(Ordering::Relaxed) {
                                return None;
                            }
                            let item = score_candidate(cand)?;
                            if is_unbeatable(item.0) {
                                found_exact.store(true, Ordering::Relaxed);
                            }
                            Some(item)
                        })
                        .collect()
                });
                scored.append(&mut batch_scored);
                if found_exact.load(Ordering::Relaxed) {
                    break;
                }
            }
        } else {
            for cand in remaining {
                if let Some(item) = score_candidate(cand) {
                    if is_unbeatable(item.0) {
                        return Some((item.2, item.3));
                    }
                    scored.push(item);
                }
            }
        }
    }

    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    scored.into_iter().map(|(_, _, p, exact)| (p, exact)).next()
}

pub fn find_vanilla_jar_for_world_with_dir(
    world_ver: Option<&crate::anvil::WorldVersionInfo>,
    world_dir: Option<&Path>,
) -> Option<PathBuf> {
    find_vanilla_jar_for_world_with_dir_detailed(world_ver, world_dir, None).map(|(p, _)| p)
}

fn find_vanilla_jar_for_world_with_dir_detailed(
    world_ver: Option<&crate::anvil::WorldVersionInfo>,
    world_dir: Option<&Path>,
    hint: Option<&Path>,
) -> Option<(PathBuf, bool)> {
    let mut candidates: Vec<(String, PathBuf)> = Vec::new();

    let mut version_roots: Vec<PathBuf> = Vec::new();
    let mut lib_roots: Vec<PathBuf> = crate::instances::discover_launcher_library_roots(world_dir);

    if let Some(appdata) = std::env::var_os("APPDATA") {
        let appdata_dir = PathBuf::from(&appdata);
        version_roots.push(appdata_dir.join(".minecraft").join("versions"));
        version_roots.push(appdata_dir.join("ModrinthApp").join("meta").join("versions"));
        lib_roots.push(
            appdata_dir
                .join(".minecraft")
                .join("libraries")
                .join("com")
                .join("mojang")
                .join("minecraft"),
        );
        lib_roots.push(
            appdata_dir
                .join("PrismLauncher")
                .join("libraries")
                .join("com")
                .join("mojang")
                .join("minecraft"),
        );
        lib_roots.push(
            appdata_dir
                .join("MultiMC")
                .join("libraries")
                .join("com")
                .join("mojang")
                .join("minecraft"),
        );
    }
    if let Some(userprofile) = std::env::var_os("USERPROFILE") {
        let up_dir = PathBuf::from(&userprofile);
        version_roots.push(
            up_dir
                .join("curseforge")
                .join("minecraft")
                .join("Install")
                .join("versions"),
        );
    }

    let mut seen_paths: HashSet<String> = HashSet::new();
    let mut push_candidate = |name: String, path: PathBuf| {
        let key = std::fs::canonicalize(&path)
            .unwrap_or_else(|_| path.clone())
            .to_string_lossy()
            .to_lowercase();
        if seen_paths.insert(key) {
            candidates.push((name, path));
        }
    };

    for vroot in version_roots {
        if !vroot.is_dir() {
            continue;
        }
        if let Ok(rd) = std::fs::read_dir(&vroot) {
            for ent in rd.flatten() {
                let dir = ent.path();
                if dir.is_dir() {
                    if let Some(name) = dir.file_name().and_then(|s| s.to_str()) {
                        let jar = dir.join(format!("{}.jar", name));
                        if jar.is_file() {
                            push_candidate(name.to_string(), jar);
                        } else {
                            let client_jar = dir.join("client.jar");
                            if client_jar.is_file() {
                                push_candidate(name.to_string(), client_jar);
                            }
                        }
                    }
                }
            }
        }
    }

    for lroot in lib_roots {
        if !lroot.is_dir() {
            continue;
        }
        if let Ok(rd) = std::fs::read_dir(&lroot) {
            for ent in rd.flatten() {
                let dir = ent.path();
                if dir.is_dir() {
                    let ver_name = dir
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("")
                        .to_string();
                    if let Ok(sub_rd) = std::fs::read_dir(&dir) {
                        for sub_ent in sub_rd.flatten() {
                            let p = sub_ent.path();
                            if p.is_file()
                                && p.extension()
                                    .and_then(|s| s.to_str())
                                    .map(|s| s.eq_ignore_ascii_case("jar"))
                                    .unwrap_or(false)
                            {
                                push_candidate(ver_name.clone(), p);
                            }
                        }
                    }
                }
            }
        }
    }

    select_with_version_hint(candidates, world_ver, hint)
}

pub(crate) fn select_with_version_hint(
    candidates: Vec<(String, PathBuf)>,
    world: Option<&crate::anvil::WorldVersionInfo>,
    hint: Option<&Path>,
) -> Option<(PathBuf, bool)> {
    let Some((file, dv)) = hint.zip(world.filter(|w| w.name.is_none()).and_then(|w| w.data_version)) else {
        return select_best_vanilla_jar_detailed(candidates, world);
    };
    // Only re-order known candidates. A stale hint must never inject a path or
    // bypass checking version.json and the vanilla texture in the current JAR.
    let prefix = format!("{dv}\n");
    if let Ok(saved) = std::fs::read_to_string(file) {
        if let Some((_, path)) = candidates.iter().find(|(name, p)| {
            saved.strip_prefix(&prefix).is_some_and(|s| p == Path::new(s)) && !is_loader_jar(name, p)
        }) {
            if probe_vanilla_jar(path) == Some(Some(dv)) {
                return Some((path.clone(), true));
            }
        }
    }
    let result = select_best_vanilla_jar_detailed(candidates, world)?;
    if result.1 {
        let _ = crate::atlas::atomic_write_bytes(file, format!("{prefix}{}", result.0.display()).as_bytes());
    }
    Some(result)
}

fn is_loader_jar(name: &str, path: &Path) -> bool {
    let lower = name.to_lowercase();
    let full_lower = path.to_string_lossy().to_lowercase();
    ["fabric", "forge", "neoforge", "quilt", "optifine"]
        .iter()
        .any(|k| lower.contains(k) || full_lower.contains(k))
}

pub fn build_missing_texture_image() -> RgbaImage {
    let mut img = ImageBuffer::new(16, 16);
    for y in 0..16 {
        for x in 0..16 {
            let magenta = ((x / 8) + (y / 8)) % 2 == 0;
            let px = if magenta {
                Rgba([248, 0, 248, 255])
            } else {
                Rgba([16, 16, 16, 255])
            };
            img.put_pixel(x, y, px);
        }
    }
    img
}


pub fn is_grayscale_image(img: &RgbaImage) -> bool {
    let mut checked = 0usize;
    let mut colorful = 0usize;
    for p in img.pixels() {
        if p[3] < 32 {
            continue;
        }
        checked += 1;
        let max_c = p[0].max(p[1]).max(p[2]) as i32;
        let min_c = p[0].min(p[1]).min(p[2]) as i32;
        if max_c - min_c > 14 {
            colorful += 1;
        }
    }
    if checked == 0 {
        return true;
    }
    (colorful * 100 / checked) <= 8
}

pub fn apply_biome_tint(img: &RgbaImage, tint_rgb: [u8; 3]) -> RgbaImage {
    let mut out = img.clone();
    for p in out.pixels_mut() {
        if p[3] == 0 {
            continue;
        }
        p[0] = ((p[0] as u16 * tint_rgb[0] as u16) / 255) as u8;
        p[1] = ((p[1] as u16 * tint_rgb[1] as u16) / 255) as u8;
        p[2] = ((p[2] as u16 * tint_rgb[2] as u16) / 255) as u8;
    }
    out
}

#[derive(Debug, Clone, Default)]
pub struct BiomeColormaps {
    pub grass: Option<RgbaImage>,
    pub foliage: Option<RgbaImage>,
    pub dry_foliage: Option<RgbaImage>,
}

fn biome_climate(short_biome: &str) -> Option<(f32, f32, [u8; 3])> {
    const WATER_DEFAULT: [u8; 3] = [63, 118, 228];
    const WATER_SWAMP: [u8; 3] = [97, 123, 100];
    const WATER_MANGROVE: [u8; 3] = [58, 122, 106];
    const WATER_MEADOW: [u8; 3] = [14, 78, 207];
    const WATER_CHERRY: [u8; 3] = [93, 183, 239];
    const WATER_PALE_GARDEN: [u8; 3] = [118, 136, 157];
    const WATER_WARM_OCEAN: [u8; 3] = [67, 213, 238];
    const WATER_LUKEWARM_OCEAN: [u8; 3] = [69, 173, 242];
    const WATER_COLD_OCEAN: [u8; 3] = [61, 87, 214];
    const WATER_FROZEN: [u8; 3] = [57, 56, 201];

    let val = match short_biome {
        "plains" | "sunflower_plains" | "beach" | "dripstone_caves" | "deep_dark" => {
            (0.8, 0.4, WATER_DEFAULT)
        }
        "forest" | "flower_forest" | "dark_forest" => (0.7, 0.8, WATER_DEFAULT),
        "pale_garden" => (0.7, 0.8, WATER_PALE_GARDEN),
        "birch_forest" | "old_growth_birch_forest" => (0.6, 0.6, WATER_DEFAULT),
        "taiga" | "old_growth_spruce_taiga" => (0.25, 0.8, WATER_DEFAULT),
        "old_growth_pine_taiga" => (0.3, 0.8, WATER_DEFAULT),
        "snowy_taiga" => (-0.5, 0.4, WATER_COLD_OCEAN),
        "snowy_plains" | "ice_spikes" => (0.0, 0.5, WATER_DEFAULT),
        "grove" => (-0.2, 0.8, WATER_DEFAULT),
        "snowy_slopes" => (-0.3, 0.9, WATER_DEFAULT),
        "jagged_peaks" | "frozen_peaks" => (-0.7, 0.9, WATER_DEFAULT),
        "stony_peaks" => (1.0, 0.3, WATER_DEFAULT),
        "meadow" => (0.5, 0.8, WATER_MEADOW),
        "cherry_grove" => (0.5, 0.8, WATER_CHERRY),
        "jungle" | "bamboo_jungle" => (0.95, 0.9, WATER_DEFAULT),
        "sparse_jungle" => (0.95, 0.8, WATER_DEFAULT),
        "savanna" | "savanna_plateau" | "windswept_savanna" | "desert" | "badlands"
        | "eroded_badlands" | "wooded_badlands" => (2.0, 0.0, WATER_DEFAULT),
        "swamp" => (0.8, 0.9, WATER_SWAMP),
        "mangrove_swamp" => (0.8, 0.9, WATER_MANGROVE),
        "river" | "ocean" | "deep_ocean" | "lush_caves" => (0.5, 0.5, WATER_DEFAULT),
        "frozen_river" | "frozen_ocean" => (0.0, 0.5, WATER_FROZEN),
        "deep_frozen_ocean" => (0.5, 0.5, WATER_FROZEN),
        "snowy_beach" => (0.05, 0.3, WATER_COLD_OCEAN),
        "stony_shore" | "windswept_hills" | "windswept_forest" | "windswept_gravelly_hills" => {
            (0.2, 0.3, WATER_DEFAULT)
        }
        "warm_ocean" => (0.5, 0.5, WATER_WARM_OCEAN),
        "lukewarm_ocean" | "deep_lukewarm_ocean" => (0.5, 0.5, WATER_LUKEWARM_OCEAN),
        "cold_ocean" | "deep_cold_ocean" => (0.5, 0.5, WATER_COLD_OCEAN),
        "mushroom_fields" => (0.9, 1.0, WATER_DEFAULT),
        _ => return None,
    };
    Some(val)
}

fn sample_colormap_pixel(img: &RgbaImage, temp: f32, downfall: f32) -> [u8; 3] {
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return [121, 192, 90];
    }
    let t = temp.clamp(0.0, 1.0);
    let d = downfall.clamp(0.0, 1.0) * t;
    let x = (((1.0 - t) * (w - 1) as f32).round() as u32).min(w - 1);
    let y = (((1.0 - d) * (h - 1) as f32).round() as u32).min(h - 1);
    let px = img.get_pixel(x, y);
    [px[0], px[1], px[2]]
}

impl BiomeColormaps {
    pub fn sample_biome_tints(&self, biome_id: &str) -> ([u8; 3], [u8; 3], [u8; 3]) {
        let short = biome_id
            .rsplit(':')
            .next()
            .unwrap_or(biome_id)
            .to_lowercase();
        let (fb_grass, fb_foliage, fb_water) = collect_known_biome_tints(biome_id);
        let climate = biome_climate(&short);
        let water_rgb = climate.map(|(_, _, w)| w).unwrap_or(fb_water);

        let mut grass = match (&self.grass, climate) {
            (Some(img), Some((temp, downfall, _))) => sample_colormap_pixel(img, temp, downfall),
            _ => fb_grass,
        };
        let mut foliage = match (&self.foliage, climate) {
            (Some(img), Some((temp, downfall, _))) => sample_colormap_pixel(img, temp, downfall),
            _ => fb_foliage,
        };

        // Faithful Minecraft special biome overrides
        match short.as_str() {
            "dark_forest" => {
                if self.grass.is_some() {
                    grass = [
                        ((grass[0] as u16 + 0x28) / 2) as u8,
                        ((grass[1] as u16 + 0x34) / 2) as u8,
                        ((grass[2] as u16 + 0x0A) / 2) as u8,
                    ];
                }
            }
            "badlands" | "eroded_badlands" | "wooded_badlands" => {
                grass = [144, 129, 77];
                foliage = [158, 129, 77];
            }
            "swamp" => {
                grass = [106, 112, 57];
                foliage = [106, 112, 57];
            }
            "mangrove_swamp" => {
                grass = [106, 112, 57];
                foliage = [141, 177, 39];
            }
            "cherry_grove" => {
                grass = [182, 219, 97];
                foliage = [182, 219, 97];
            }
            "pale_garden" => {
                grass = [119, 130, 114];
                foliage = [135, 141, 118];
            }
            _ => {}
        }

        (grass, foliage, water_rgb)
    }

    pub fn sample_dry_foliage(&self, biome_id: &str) -> [u8; 3] {
        let short = biome_id
            .rsplit(':')
            .next()
            .unwrap_or(biome_id)
            .to_lowercase();
        if short == "pale_garden" {
            return [160, 166, 156];
        }
        if let (Some(img), Some((temp, downfall, _))) = (&self.dry_foliage, biome_climate(&short)) {
            return sample_colormap_pixel(img, temp, downfall);
        }
        match short.as_str() {
            "badlands" | "eroded_badlands" | "wooded_badlands" => [158, 129, 77],
            "desert" | "savanna" | "savanna_plateau" | "windswept_savanna" => [163, 125, 70],
            "swamp" | "mangrove_swamp" => [123, 83, 52],
            _ => [163, 117, 70],
        }
    }
}

pub fn collect_known_biome_tints(biome_id: &str) -> ([u8; 3], [u8; 3], [u8; 3]) {
    // Returns (grass_rgb, foliage_rgb, water_rgb)
    let b = biome_id.to_lowercase();
    if b.contains("pale_garden") {
        ([119, 130, 114], [135, 141, 118], [118, 136, 157])
    } else if b.ends_with("plains") && !b.contains("snowy") {
        ([145, 189, 89], [119, 171, 47], [63, 118, 228])
    } else if b.contains("mangrove_swamp") {
        ([106, 112, 57], [141, 177, 39], [58, 122, 106])
    } else if b.contains("swamp") || b.contains("mangrove") {
        ([106, 112, 57], [106, 112, 57], [97, 123, 100])
    } else if b.contains("cherry") {
        ([182, 219, 97], [182, 219, 97], [93, 183, 239])
    } else if b.contains("badlands") {
        ([144, 129, 77], [158, 129, 77], [63, 118, 228])
    } else if b.contains("desert") || b.contains("savanna") {
        ([191, 183, 85], [174, 164, 42], [63, 118, 228])
    } else if b.contains("dark_forest") {
        ([80, 122, 50], [89, 174, 48], [63, 118, 228])
    } else if b.contains("birch") {
        ([136, 187, 103], [128, 167, 85], [63, 118, 228])
    } else if b.contains("meadow") {
        ([131, 187, 109], [99, 169, 72], [14, 78, 207])
    } else if b.contains("warm_ocean") {
        ([142, 185, 113], [113, 167, 77], [67, 213, 238])
    } else if b.contains("lukewarm_ocean") {
        ([142, 185, 113], [113, 167, 77], [69, 173, 242])
    } else if b.contains("cold_ocean") {
        ([142, 185, 113], [113, 167, 77], [61, 87, 214])
    } else if b.contains("frozen_ocean") || b.contains("frozen_river") {
        ([128, 180, 151], [96, 161, 123], [57, 56, 201])
    } else if b.contains("snowy_taiga") || b.contains("snowy_beach") {
        ([134, 183, 131], [104, 164, 112], [61, 87, 214])
    } else if b.contains("taiga")
        || b.contains("snow")
        || b.contains("frozen")
        || b.contains("grove")
        || b.contains("peaks")
    {
        ([134, 183, 131], [104, 164, 112], [57, 56, 201])
    } else if b.contains("jungle") {
        ([89, 201, 60], [48, 187, 11], [63, 118, 228])
    } else if b.contains("mushroom") {
        ([85, 201, 63], [43, 191, 15], [63, 118, 228])
    } else {
        ([121, 192, 90], [89, 174, 48], [63, 118, 228])
    }
}
