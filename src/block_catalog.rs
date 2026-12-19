//! Asynchronous, cached block and mod catalog built from Minecraft JARs,
//! instance `mods/*.jar` archives, and active resource packs.
//! Used by the native Win32 visual block filter, replacement, and picker dialogs.

use crate::filter::{BlockFilterConfig, BlockReplacement, FilterPreset};
use crate::gui::UiLang;
use rayon::prelude::*;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use zip::ZipArchive;

pub const BLOCK_ICON_SIZE: usize = 16;

#[derive(Debug, Clone)]
pub struct CatalogModEntry {
    pub namespace: String,
    pub display_name: String,
    pub block_count: usize,
}

#[derive(Debug, Clone)]
pub struct CatalogBlockEntry {
    pub id: String,
    pub namespace: String,
    pub name_ru: String,
    pub name_en: String,
    /// Optional crisp 16x16 BGRA top-down icon (nearest-neighbor scaled, zero blur).
    pub icon_bgra: Option<Vec<u8>>,
}

impl CatalogBlockEntry {
    pub fn display_name(&self, lang: UiLang) -> &str {
        match lang {
            UiLang::Ru => {
                if !self.name_ru.is_empty() {
                    &self.name_ru
                } else if !self.name_en.is_empty() {
                    &self.name_en
                } else {
                    &self.id
                }
            }
            UiLang::En => {
                if !self.name_en.is_empty() {
                    &self.name_en
                } else if !self.name_ru.is_empty() {
                    &self.name_ru
                } else {
                    &self.id
                }
            }
        }
    }

    pub fn matches_query(&self, query_lower: &str) -> bool {
        if query_lower.is_empty() {
            return true;
        }
        if query_lower.is_ascii() {
            let q = query_lower.as_bytes();
            let contains_ascii_ci = |haystack: &str| -> bool {
                let h = haystack.as_bytes();
                h.len() >= q.len() && h.windows(q.len()).any(|w| w.eq_ignore_ascii_case(q))
            };
            if contains_ascii_ci(&self.id) || contains_ascii_ci(&self.name_en) {
                return true;
            }
        } else if self.id.to_lowercase().contains(query_lower)
            || self.name_en.to_lowercase().contains(query_lower)
        {
            return true;
        }
        self.name_ru.to_lowercase().contains(query_lower)
    }
}

#[derive(Debug, Clone, Default)]
pub struct BlockCatalog {
    pub blocks: Vec<CatalogBlockEntry>,
    pub mods: Vec<CatalogModEntry>,
    pub by_id: HashMap<String, usize>,
}

impl BlockCatalog {
    pub fn find(&self, id: &str) -> Option<&CatalogBlockEntry> {
        let norm = normalize_block_id(id);
        self.by_id.get(&norm).and_then(|&i| self.blocks.get(i))
    }

    pub fn display_name_for(&self, id: &str, lang: UiLang) -> String {
        let norm = normalize_block_id(id);
        if norm == "minecraft:air" {
            return if lang == UiLang::Ru {
                "Воздух".to_string()
            } else {
                "Air".to_string()
            };
        }
        if let Some(entry) = self.find(&norm) {
            entry.display_name(lang).to_string()
        } else {
            humanize_block_id(&norm)
        }
    }

    pub fn search_indices(
        &self,
        query: &str,
        mod_namespace: Option<&str>,
        include_air: bool,
    ) -> Vec<usize> {
        let q = query.trim().to_lowercase();
        let mut out = Vec::new();
        for (idx, b) in self.blocks.iter().enumerate() {
            if !include_air && b.id == "minecraft:air" {
                continue;
            }
            if let Some(ns) = mod_namespace {
                if !ns.is_empty() && b.namespace != ns {
                    continue;
                }
            }
            if b.matches_query(&q) {
                out.push(idx);
            }
        }
        out
    }
}

pub fn normalize_block_id(raw: &str) -> String {
    let t = raw.trim().to_ascii_lowercase();
    if t.is_empty() {
        String::new()
    } else if t.contains(':') {
        t
    } else {
        format!("minecraft:{}", t)
    }
}

pub fn humanize_block_id(id: &str) -> String {
    let short = id.split_once(':').map(|(_, s)| s).unwrap_or(id);
    let words = short.replace('_', " ");
    let mut chars = words.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => id.to_string(),
    }
}

/// Validates a replacement rule against self-replacement, duplicates, and simple A<->B cycles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplacementValidation {
    Ok,
    Empty,
    SameBlock,
    DuplicateSource(usize),
    ConflictingCycle(String),
}

pub fn validate_replacement_rule(
    from: &str,
    to: &str,
    existing: &[BlockReplacement],
    editing_idx: Option<usize>,
) -> ReplacementValidation {
    let f = normalize_block_id(from);
    let t = normalize_block_id(to);
    if f.is_empty() || t.is_empty() {
        return ReplacementValidation::Empty;
    }
    if f == t {
        return ReplacementValidation::SameBlock;
    }
    for (i, r) in existing.iter().enumerate() {
        if editing_idx == Some(i) {
            continue;
        }
        let rf = normalize_block_id(&r.from);
        let rt = normalize_block_id(&r.to);
        if rf == f {
            return ReplacementValidation::DuplicateSource(i);
        }
        if rf == t && rt == f {
            return ReplacementValidation::ConflictingCycle(format!("{} -> {}", rf, rt));
        }
    }
    ReplacementValidation::Ok
}

/// Resolves mutual exclusion between `VanillaOnly` ("Без модов") and `SelectedModsOnly` ("Только выбранные моды").
pub fn toggle_preset_with_dependencies(
    presets: &mut Vec<FilterPreset>,
    preset: FilterPreset,
    enabled: bool,
) {
    presets.retain(|&p| p != preset);
    if enabled {
        if preset == FilterPreset::VanillaOnly {
            presets.retain(|&p| p != FilterPreset::SelectedModsOnly);
        } else if preset == FilterPreset::SelectedModsOnly {
            presets.retain(|&p| p != FilterPreset::VanillaOnly);
        }
        presets.push(preset);
    }
}

/// Concise human-readable summary of active filters for the Map Settings window.
pub fn format_filter_summary(cfg: &BlockFilterConfig, lang: UiLang) -> String {
    let mut parts: Vec<String> = Vec::new();
    let ru = lang == UiLang::Ru;
    if !cfg.presets.is_empty() {
        parts.push(if ru {
            format!("Быстрых фильтров: {}", cfg.presets.len())
        } else {
            format!("Quick filters: {}", cfg.presets.len())
        });
    }
    if !cfg.exclude_ids.is_empty() {
        parts.push(if ru {
            format!("Исключено блоков: {}", cfg.exclude_ids.len())
        } else {
            format!("Excluded blocks: {}", cfg.exclude_ids.len())
        });
    }
    let mod_cnt = cfg.exclude_namespaces.len() + cfg.include_namespaces.len();
    if mod_cnt > 0 {
        parts.push(if ru {
            format!("Модов: {}", mod_cnt)
        } else {
            format!("Mods: {}", mod_cnt)
        });
    }
    if !cfg.replacements.is_empty() {
        parts.push(if ru {
            format!("Замен: {}", cfg.replacements.len())
        } else {
            format!("Replacements: {}", cfg.replacements.len())
        });
    }
    if !cfg.exclude_masks.is_empty() || !cfg.include_ids.is_empty() {
        let extra = cfg.exclude_masks.len() + cfg.include_ids.len();
        parts.push(if ru {
            format!("Расширенных правил: {}", extra)
        } else {
            format!("Advanced rules: {}", extra)
        });
    }
    if parts.is_empty() {
        if ru {
            "Фильтры и замены не заданы".to_string()
        } else {
            "No filters or replacements configured".to_string()
        }
    } else {
        parts.join(". ")
    }
}

/// Neutral 16x16 BGRA placeholder icon (clean gray checkered tile) when texture is missing.
pub fn fallback_block_icon_bgra() -> Vec<u8> {
    let mut buf = vec![0u8; BLOCK_ICON_SIZE * BLOCK_ICON_SIZE * 4];
    for y in 0..BLOCK_ICON_SIZE {
        for x in 0..BLOCK_ICON_SIZE {
            let border = x == 0 || y == 0 || x == BLOCK_ICON_SIZE - 1 || y == BLOCK_ICON_SIZE - 1;
            let checker = ((x / 4) + (y / 4)) % 2 == 0;
            let v = if border {
                148u8
            } else if checker {
                202u8
            } else {
                182u8
            };
            let o = (y * BLOCK_ICON_SIZE + x) * 4;
            buf[o] = v;
            buf[o + 1] = v;
            buf[o + 2] = v;
            buf[o + 3] = 255;
        }
    }
    buf
}

fn nearest_resize_to_16_bgra(img: &image::DynamicImage) -> Vec<u8> {
    let rgba = img.to_rgba8();
    let (sw, sh) = rgba.dimensions();
    if sw == 0 || sh == 0 {
        return fallback_block_icon_bgra();
    }
    // For animated strip textures (e.g. 16x512), sample only the top square frame!
    let src_h = if sh > sw && sh % sw == 0 { sw } else { sh };
    let mut out = vec![0u8; BLOCK_ICON_SIZE * BLOCK_ICON_SIZE * 4];
    for y in 0..BLOCK_ICON_SIZE {
        let sy = ((y as u32) * src_h / BLOCK_ICON_SIZE as u32).min(src_h - 1);
        for x in 0..BLOCK_ICON_SIZE {
            let sx = ((x as u32) * sw / BLOCK_ICON_SIZE as u32).min(sw - 1);
            let p = rgba.get_pixel(sx, sy).0;
            let o = (y * BLOCK_ICON_SIZE + x) * 4;
            // Composite over light neutral background so transparent textures look crisp
            let a = p[3] as u32;
            let inv = 255 - a;
            let r = ((p[0] as u32 * a + 245 * inv) / 255) as u8;
            let g = ((p[1] as u32 * a + 245 * inv) / 255) as u8;
            let b = ((p[2] as u32 * a + 245 * inv) / 255) as u8;
            out[o] = b;
            out[o + 1] = g;
            out[o + 2] = r;
            out[o + 3] = 255;
        }
    }
    out
}

fn parse_lang_json(
    bytes: &[u8],
    out_names: &mut HashMap<String, String>,
) {
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return;
    };
    let Some(obj) = val.as_object() else {
        return;
    };
    for (k, v) in obj {
        if let Some(rest) = k.strip_prefix("block.") {
            if let Some((ns, name)) = rest.split_once('.') {
                if !name.contains('.') {
                    if let Some(s) = v.as_str() {
                        if !s.trim().is_empty() {
                            out_names.insert(format!("{}:{}", ns, name), s.trim().to_string());
                        }
                    }
                }
            }
        }
    }
}

fn parse_mod_metadata_from_zip(
    zip: &mut ZipArchive<File>,
    mod_names: &mut HashMap<String, String>,
) {
    // 1. fabric.mod.json
    if let Ok(mut f) = zip.by_name("fabric.mod.json") {
        let mut s = String::new();
        if f.read_to_string(&mut s).is_ok() {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&s) {
                let id = v.get("id").and_then(|x| x.as_str()).unwrap_or("").trim();
                let name = v.get("name").and_then(|x| x.as_str()).unwrap_or("").trim();
                if !id.is_empty() && !name.is_empty() {
                    mod_names.insert(id.to_ascii_lowercase(), name.to_string());
                }
            }
        }
    }
    // 2. quilt.mod.json
    if let Ok(mut f) = zip.by_name("quilt.mod.json") {
        let mut s = String::new();
        if f.read_to_string(&mut s).is_ok() {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&s) {
                if let Some(ql) = v.get("quilt_loader") {
                    let id = ql.get("id").and_then(|x| x.as_str()).unwrap_or("").trim();
                    let name = ql
                        .get("metadata")
                        .and_then(|m| m.get("name"))
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .trim();
                    if !id.is_empty() && !name.is_empty() {
                        mod_names.insert(id.to_ascii_lowercase(), name.to_string());
                    }
                }
            }
        }
    }
    // 3. META-INF/mods.toml (simple line parser)
    if let Ok(mut f) = zip.by_name("META-INF/mods.toml") {
        let mut s = String::new();
        if f.read_to_string(&mut s).is_ok() {
            let mut cur_id = String::new();
            let mut cur_name = String::new();
            for line in s.lines() {
                let t = line.trim();
                if let Some(rest) = t.strip_prefix("modId") {
                    if let Some((_, rhs)) = rest.split_once('=') {
                        cur_id = rhs.trim().trim_matches('"').trim_matches('\'').to_string();
                    }
                } else if let Some(rest) = t.strip_prefix("displayName") {
                    if let Some((_, rhs)) = rest.split_once('=') {
                        cur_name = rhs.trim().trim_matches('"').trim_matches('\'').to_string();
                    }
                }
                if !cur_id.is_empty() && !cur_name.is_empty() {
                    mod_names.insert(cur_id.to_ascii_lowercase(), cur_name.clone());
                    cur_id.clear();
                    cur_name.clear();
                }
            }
        }
    }
}

fn scan_jar_into_catalog(
    jar_path: &Path,
    decode_icons: bool,
    block_ids: &mut BTreeSet<String>,
    names_ru: &mut HashMap<String, String>,
    names_en: &mut HashMap<String, String>,
    mod_names: &mut HashMap<String, String>,
    textures: &mut HashMap<String, Vec<u8>>,
) {
    let Ok(file) = File::open(jar_path) else {
        return;
    };
    let Ok(mut zip) = ZipArchive::new(file) else {
        return;
    };
    parse_mod_metadata_from_zip(&mut zip, mod_names);

    let mut lang_ru_paths = Vec::new();
    let mut lang_en_paths = Vec::new();
    let mut tex_candidates: Vec<(String, String)> = Vec::new();

    for i in 0..zip.len() {
        let Some(name_ref) = zip.name_for_index(i) else {
            continue;
        };
        if !name_ref.starts_with("assets/") {
            continue;
        }
        let name = name_ref.to_string();
        let parts: Vec<&str> = name.split('/').collect();
        if parts.len() < 4 {
            continue;
        }
        let ns = parts[1];
        if ns.is_empty() || ns == "realms" {
            continue;
        }
        match parts[2] {
            "blockstates" if parts.len() == 4 && parts[3].ends_with(".json") => {
                if let Some(stem) = parts[3].strip_suffix(".json") {
                    if !stem.is_empty() {
                        block_ids.insert(format!("{}:{}", ns, stem));
                    }
                }
            }
            "lang" if parts.len() == 4 => {
                if parts[3].eq_ignore_ascii_case("ru_ru.json") {
                    lang_ru_paths.push(name);
                } else if parts[3].eq_ignore_ascii_case("en_us.json") {
                    lang_en_paths.push(name);
                }
            }
            "textures" if parts.len() >= 5 && parts[3] == "block" && name.ends_with(".png") => {
                let rel = parts[4..].join("/");
                if let Some(stem) = rel.strip_suffix(".png") {
                    // Prefer direct block/<id>.png or block/<id>_top.png / block/<id>_side.png
                    let key = format!("{}:{}", ns, stem);
                    tex_candidates.push((key, name));
                }
            }
            _ => {}
        }
    }

    for lp in lang_en_paths {
        if let Ok(mut f) = zip.by_name(&lp) {
            let mut bytes = Vec::new();
            if f.read_to_end(&mut bytes).is_ok() {
                parse_lang_json(&bytes, names_en);
            }
        }
    }
    for lp in lang_ru_paths {
        if let Ok(mut f) = zip.by_name(&lp) {
            let mut bytes = Vec::new();
            if f.read_to_end(&mut bytes).is_ok() {
                parse_lang_json(&bytes, names_ru);
            }
        }
    }

    if !decode_icons {
        return;
    }

    // Decode textures only for matching block IDs (exact or _top / _front / _side suffix)
    for (tex_key, zip_path) in tex_candidates {
        let target_id = if block_ids.contains(&tex_key) {
            Some(tex_key.clone())
        } else if let Some(base) = tex_key
            .strip_suffix("_top")
            .or_else(|| tex_key.strip_suffix("_side"))
            .or_else(|| tex_key.strip_suffix("_front"))
            .or_else(|| tex_key.strip_suffix("_still"))
        {
            if block_ids.contains(base) && !textures.contains_key(base) {
                Some(base.to_string())
            } else {
                None
            }
        } else {
            None
        };
        let Some(bid) = target_id else {
            continue;
        };
        if textures.contains_key(&bid) {
            continue;
        }
        if let Ok(mut f) = zip.by_name(&zip_path) {
            if f.size() > 2 * 1024 * 1024 {
                continue;
            }
            let mut bytes = Vec::new();
            if f.read_to_end(&mut bytes).is_ok() {
                if let Ok(img) = image::load_from_memory(&bytes) {
                    textures.insert(bid, nearest_resize_to_16_bgra(&img));
                }
            }
        }
    }
}

fn find_instance_mods_dir(world_dir: &Path) -> Option<PathBuf> {
    // Typical layout: <instance>/saves/<world> -> <instance>/mods
    let saves_dir = world_dir.parent()?;
    let mc_root = saves_dir.parent()?;
    let mods = mc_root.join("mods");
    if mods.is_dir() {
        return Some(mods);
    }
    None
}

/// Builds a `BlockCatalog` synchronously (call from a background thread for UI!).
pub fn build_block_catalog(
    world_dir: Option<&Path>,
    vanilla_jar_hint: Option<&Path>,
) -> BlockCatalog {
    build_block_catalog_inner(world_dir, vanilla_jar_hint, true)
}

fn build_block_catalog_inner(
    world_dir: Option<&Path>,
    vanilla_jar_hint: Option<&Path>,
    decode_icons: bool,
) -> BlockCatalog {
    let mut block_ids: BTreeSet<String> = BTreeSet::new();
    let mut names_ru: HashMap<String, String> = HashMap::new();
    let mut names_en: HashMap<String, String> = HashMap::new();
    let mut mod_names: HashMap<String, String> = HashMap::new();
    let mut textures: HashMap<String, Vec<u8>> = HashMap::new();

    mod_names.insert("minecraft".to_string(), "Minecraft".to_string());
    block_ids.insert("minecraft:air".to_string());
    names_ru.insert("minecraft:air".to_string(), "Воздух".to_string());
    names_en.insert("minecraft:air".to_string(), "Air".to_string());

    // 1. Vanilla JAR (explicit hint or auto-discovered from Minecraft installation)
    let mut jar_paths: Vec<PathBuf> = Vec::new();
    if let Some(vj) = vanilla_jar_hint.filter(|p| p.is_file()) {
        jar_paths.push(vj.to_path_buf());
    } else if let Some(found) = crate::assets::find_vanilla_jar_for_world_with_dir(None, world_dir) {
        jar_paths.push(found);
    }

    // 2. Instance mods/*.jar
    if let Some(wd) = world_dir {
        if let Some(mods_dir) = find_instance_mods_dir(wd) {
            if let Ok(rd) = std::fs::read_dir(&mods_dir) {
                let mut mod_jars: Vec<PathBuf> = rd
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| {
                        p.is_file()
                            && p.extension()
                                .and_then(|e| e.to_str())
                                .is_some_and(|e| e.eq_ignore_ascii_case("jar"))
                    })
                    .collect();
                mod_jars.sort();
                jar_paths.extend(mod_jars);
            }
        }
    }

    type JarScanOutput = (
        BTreeSet<String>,
        HashMap<String, String>,
        HashMap<String, String>,
        HashMap<String, String>,
        HashMap<String, Vec<u8>>,
    );
    // Scan all JARs in parallel across CPU cores for near-instant catalog load
    let per_jar: Vec<JarScanOutput> = jar_paths
        .par_iter()
        .map(|jp| {
            let mut ids = BTreeSet::new();
            let mut ru = HashMap::new();
            let mut en = HashMap::new();
            let mut mnames = HashMap::new();
            let mut tex = HashMap::new();
            scan_jar_into_catalog(
                jp,
                decode_icons,
                &mut ids,
                &mut ru,
                &mut en,
                &mut mnames,
                &mut tex,
            );
            (ids, ru, en, mnames, tex)
        })
        .collect();

    for (ids, ru, en, mnames, tex) in per_jar {
        block_ids.extend(ids);
        names_ru.extend(ru);
        names_en.extend(en);
        mod_names.extend(mnames);
        for (k, v) in tex {
            textures.entry(k).or_insert(v);
        }
    }

    // Ensure common vanilla blocks always exist even if no JAR was found on disk
    for (id, ru, en) in [
        ("minecraft:stone", "Камень", "Stone"),
        ("minecraft:grass_block", "Дёрн", "Grass Block"),
        ("minecraft:dirt", "Земля", "Dirt"),
        ("minecraft:cobblestone", "Булыжник", "Cobblestone"),
        ("minecraft:oak_planks", "Дубовые доски", "Oak Planks"),
        ("minecraft:birch_planks", "Берёзовые доски", "Birch Planks"),
        ("minecraft:glass", "Стекло", "Glass"),
        ("minecraft:water", "Вода", "Water"),
        ("minecraft:lava", "Лава", "Lava"),
        ("minecraft:snow", "Снег", "Snow"),
        ("minecraft:bedrock", "Бедрок", "Bedrock"),
        ("minecraft:sand", "Песок", "Sand"),
        ("minecraft:diamond_block", "Алмазный блок", "Block of Diamond"),
        ("minecraft:gold_block", "Золотой блок", "Block of Gold"),
    ] {
        block_ids.insert(id.to_string());
        names_ru.entry(id.to_string()).or_insert_with(|| ru.to_string());
        names_en.entry(id.to_string()).or_insert_with(|| en.to_string());
    }

    let mut mod_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut blocks = Vec::with_capacity(block_ids.len());
    let mut by_id = HashMap::with_capacity(block_ids.len());

    for id in block_ids {
        let ns = id
            .split_once(':')
            .map(|(n, _)| n.to_string())
            .unwrap_or_else(|| "minecraft".to_string());
        *mod_counts.entry(ns.clone()).or_insert(0) += 1;
        let name_ru = names_ru
            .remove(&id)
            .unwrap_or_else(|| humanize_block_id(&id));
        let name_en = names_en
            .remove(&id)
            .unwrap_or_else(|| humanize_block_id(&id));
        let icon_bgra = textures.remove(&id);
        let idx = blocks.len();
        by_id.insert(id.clone(), idx);
        blocks.push(CatalogBlockEntry {
            id,
            namespace: ns,
            name_ru,
            name_en,
            icon_bgra,
        });
    }

    let mut mods: Vec<CatalogModEntry> = mod_counts
        .into_iter()
        .map(|(ns, count)| {
            let display = mod_names
                .get(&ns)
                .cloned()
                .unwrap_or_else(|| humanize_block_id(&ns));
            CatalogModEntry {
                namespace: ns,
                display_name: display,
                block_count: count,
            }
        })
        .collect();
    mods.sort_by(|a, b| {
        if a.namespace == "minecraft" {
            std::cmp::Ordering::Less
        } else if b.namespace == "minecraft" {
            std::cmp::Ordering::Greater
        } else {
            a.display_name
                .to_lowercase()
                .cmp(&b.display_name.to_lowercase())
        }
    });

    BlockCatalog {
        blocks,
        mods,
        by_id,
    }
}

static CATALOG_CACHE: OnceLock<Mutex<HashMap<PathBuf, Arc<BlockCatalog>>>> = OnceLock::new();

pub fn get_cached_catalog(world_dir: Option<&Path>) -> Option<Arc<BlockCatalog>> {
    let key = world_dir.map(Path::to_path_buf).unwrap_or_default();
    CATALOG_CACHE
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .ok()?
        .get(&key)
        .cloned()
}

pub fn load_catalog_async(
    world_dir: Option<PathBuf>,
    vanilla_jar_hint: Option<PathBuf>,
    on_ready: impl Fn(Arc<BlockCatalog>) + Send + Sync + 'static,
) {
    if let Some(cached) = get_cached_catalog(world_dir.as_deref()) {
        on_ready(cached);
        return;
    }
    std::thread::spawn(move || {
        // Phase 1 (<100ms): load all block IDs, mod names, and RU/EN translations immediately
        let fast_cat = Arc::new(build_block_catalog_inner(
            world_dir.as_deref(),
            vanilla_jar_hint.as_deref(),
            false,
        ));
        on_ready(fast_cat);

        // Phase 2 (background): decode crisp 16x16 block textures in parallel and upgrade cache
        let full_cat = Arc::new(build_block_catalog(
            world_dir.as_deref(),
            vanilla_jar_hint.as_deref(),
        ));
        let key = world_dir.unwrap_or_default();
        if let Ok(mut g) = CATALOG_CACHE
            .get_or_init(|| Mutex::new(HashMap::new()))
            .lock()
        {
            g.insert(key, Arc::clone(&full_cat));
        }
        on_ready(full_cat);
    });
}
