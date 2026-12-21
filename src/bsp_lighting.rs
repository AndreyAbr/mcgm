use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

const LUMP_COUNT: usize = 64;
#[allow(dead_code)]
const LUMP_ENTITIES: usize = 0;
#[allow(dead_code)]
const LUMP_PLANES: usize = 1;
const LUMP_VISIBILITY: usize = 4;
#[allow(dead_code)]
const LUMP_NODES: usize = 5;
const LUMP_FACES: usize = 7;
const LUMP_LIGHTING: usize = 8;
#[allow(dead_code)]
const LUMP_LEAFS: usize = 10;
#[allow(dead_code)]
const LUMP_MODELS: usize = 14;
const LUMP_WORLDLIGHTS: usize = 15;
#[allow(dead_code)]
const LUMP_LEAFBRUSHES: usize = 17;
#[allow(dead_code)]
const LUMP_BRUSHES: usize = 18;
#[allow(dead_code)]
const LUMP_BRUSHSIDES: usize = 19;
const LUMP_GAME_LUMP: usize = 35;
const LUMP_PAKFILE: usize = 40;
const LUMP_LIGHTING_HDR: usize = 53;
const LUMP_WORLDLIGHTS_HDR: usize = 54;
const LUMP_FACES_HDR: usize = 58;
const BSP_HEADER_LEN: usize = 8 + LUMP_COUNT * 16 + 4; // 1036 bytes

const SPRP_ID: u32 = u32::from_be_bytes(*b"sprp");

const POS_TOL: f32 = 0.02;
const CELL_SIZE: f32 = 0.05;
const NORMAL_DOT_MIN: f32 = 0.985;
const EDGE_DIR_DOT_MIN: f32 = 0.99;

const STRIP_IS_TRILIST: u8 = 0x01;
const STRIP_IS_TRISTRIP: u8 = 0x02;

const GAMMA: f64 = 2.2;
const INV_GAMMA: f64 = 1.0 / 2.2;

/// Breakdown of why spatial vertex clusters were left unmerged (or partially merged).
/// Note: a single cluster can trigger more than one reason (e.g. different materials AND
/// different normals), so the sum of individual counters can exceed `skipped_incompatible_groups`.
/// `multi_reason_clusters` tracks how many clusters hit 2+ reasons.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct IncompatibleSkipReasons {
    pub diff_layer_or_material: usize,
    pub diff_normal: usize,
    pub no_shared_edge: usize,
    pub separating_wall: usize,
    pub multi_reason_clusters: usize,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct ModelCacheStats {
    pub disk_loads: usize,
    pub cache_hits: usize,
    pub total_bytes_read: u64,
    pub load_elapsed_ms: f64,
}

/// Process-local cache of immutable decoded MDL/VVD/DX90.VTX geometry keyed by
/// `(canonical_path, file_len, mtime_nanos)` so stale entries are never returned.
/// Never caches BSP or VHV lighting bytes.
#[derive(Default)]
pub struct ModelGeometryCache {
    entries: HashMap<String, (PathBuf, u64, u128, Arc<LoadedModel>)>,
    stats: ModelCacheStats,
}

impl ModelGeometryCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn stats(&self) -> ModelCacheStats {
        self.stats.clone()
    }

    fn get_or_load(
        &mut self,
        model_rel: &str,
        search_roots: &[&Path],
    ) -> Result<Arc<LoadedModel>, String> {
        let norm = model_rel.replace('\\', "/");
        let rel_path = Path::new(&norm);
        let mdl_path = search_roots
            .iter()
            .map(|root| root.join(rel_path))
            .find(|p| p.is_file())
            .ok_or_else(|| format!("Model file not found: {model_rel}"))?;
        let canon = std::fs::canonicalize(&mdl_path).unwrap_or_else(|_| mdl_path.clone());
        let meta = std::fs::metadata(&mdl_path)
            .map_err(|e| format!("Failed stat {}: {e}", mdl_path.display()))?;
        let file_len = meta.len();
        let mtime_ns = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);

        if let Some((c, len, mt, model)) = self.entries.get(&norm) {
            if *c == canon && *len == file_len && *mt == mtime_ns {
                self.stats.cache_hits += 1;
                return Ok(Arc::clone(model));
            }
        }

        let t0 = Instant::now();
        let (loaded, bytes_read) = load_model_geometry_with_bytes(&mdl_path)?;
        self.stats.disk_loads += 1;
        self.stats.total_bytes_read = self.stats.total_bytes_read.saturating_add(bytes_read);
        self.stats.load_elapsed_ms += t0.elapsed().as_secs_f64() * 1000.0;
        let arc = Arc::new(loaded);
        self.entries
            .insert(norm, (canon, file_len, mtime_ns, Arc::clone(&arc)));
        Ok(arc)
    }
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct StitchMemoryStats {
    pub ram_before_mib: f64,
    pub ram_after_mib: f64,
    pub ram_delta_mib: f64,
    pub observed_stage_peak_mib: f64,
    pub observed_extra_peak_mib: f64,
    pub process_lifetime_peak_mib: f64,
    pub sampler_samples: usize,
    pub measurement_method: String,
    pub bsp_file_bytes: usize,
    pub pakfile_zip_bytes: usize,
    pub vhv_total_bytes: usize,
    pub boundary_verts_bytes: usize,
}

struct WorkingSetSampler {
    stop: Arc<AtomicBool>,
    peak_bits: Arc<AtomicU64>,
    samples: Arc<AtomicU64>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl WorkingSetSampler {
    fn start(initial_mib: f64) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let peak_bits = Arc::new(AtomicU64::new(initial_mib.max(0.0).to_bits()));
        let samples = Arc::new(AtomicU64::new(1));
        let stop_t = Arc::clone(&stop);
        let peak_t = Arc::clone(&peak_bits);
        let samples_t = Arc::clone(&samples);
        let handle = std::thread::Builder::new()
            .name("mcgm-ram-sample".to_string())
            .spawn(move || {
                while !stop_t.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(5));
                    let (cur, _) = crate::query_process_memory_mb();
                    samples_t.fetch_add(1, Ordering::Relaxed);
                    let mut prev = peak_t.load(Ordering::Relaxed);
                    while cur > f64::from_bits(prev) {
                        match peak_t.compare_exchange_weak(
                            prev,
                            cur.to_bits(),
                            Ordering::Relaxed,
                            Ordering::Relaxed,
                        ) {
                            Ok(_) => break,
                            Err(actual) => prev = actual,
                        }
                    }
                }
            })
            .ok();
        Self {
            stop,
            peak_bits,
            samples,
            handle,
        }
    }

    fn record_now(&self) -> f64 {
        let (cur, _) = crate::query_process_memory_mb();
        self.samples.fetch_add(1, Ordering::Relaxed);
        let mut prev = self.peak_bits.load(Ordering::Relaxed);
        while cur > f64::from_bits(prev) {
            match self.peak_bits.compare_exchange_weak(
                prev,
                cur.to_bits(),
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(actual) => prev = actual,
            }
        }
        cur
    }

    fn finish(mut self) -> (f64, usize) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        (
            f64::from_bits(self.peak_bits.load(Ordering::Relaxed)),
            self.samples.load(Ordering::Relaxed) as usize,
        )
    }
}

impl Drop for WorkingSetSampler {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct LightingStitchPassStats {
    pub pass_name: &'static str,
    pub models_checked: usize,
    pub boundary_vertices: usize,
    pub matched_groups: usize,
    pub mismatched_groups_before: usize,
    pub fixed_groups: usize,
    pub t_junctions_fixed: usize,
    pub skipped_incompatible_groups: usize,
    pub skip_reasons: IncompatibleSkipReasons,
    pub max_rgb_before: u8,
    pub avg_rgb_before: f64,
    pub max_rgb_after: u8,
    pub avg_rgb_after: f64,
    pub vhv_files_modified: usize,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct BspLightingValidation {
    pub bsp_version: i32,
    pub visibility_bytes: usize,
    pub visibility_clusters: Option<usize>,
    pub mean_visible_fraction: Option<f64>,
    pub vvis_mode: Option<&'static str>,
    pub prt_portals: Option<usize>,
    pub ldr_lighting_bytes: usize,
    pub hdr_lighting_bytes: usize,
    pub ldr_worldlights_bytes: usize,
    pub hdr_worldlights_bytes: usize,
    pub ldr_faces_bytes: usize,
    pub hdr_faces_bytes: usize,
    pub game_lump_bytes: usize,
    pub pakfile_bytes: usize,
    pub static_props_count: usize,
    pub excluded_props: usize,
    pub unsupported_props: usize,
    pub expected_ldr_vhv: usize,
    pub expected_hdr_vhv: usize,
    pub actual_ldr_vhv: usize,
    pub actual_hdr_vhv: usize,
    pub missing_ldr_vhv: usize,
    pub missing_hdr_vhv: usize,
    pub invalid_vhv: usize,
    pub duplicate_vhv: usize,
    pub orphan_vhv: usize,
    pub multi_lod_vhv_count: usize,
    pub max_vhv_lods: usize,
    pub ldr_vhv_count: usize,
    pub hdr_vhv_count: usize,
    pub pakfile_entries_checked: usize,
    pub bsp_read_ms: f64,
    pub zip_check_ms: f64,
    pub verified_with_models: bool,
    pub expect_hdr: bool,
    pub ok: bool,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

impl BspLightingValidation {
    pub fn format_debug_line(&self) -> String {
        let count = |n: Option<usize>| n.map_or_else(|| "-".into(), |v| v.to_string());
        let pvs = self.mean_visible_fraction.map_or_else(
            || "-".into(),
            |fraction| format!("{:.2}%", 100.0 * fraction),
        );
        format!(
            "[BspVerify] ok={} ver={} vis={}B clusters={} mean_pvs={pvs} vvis={} portals={} ldr_light={}B hdr_light={}B ldr_wl={}B hdr_wl={}B ldr_faces={}B hdr_faces={}B props={} (excl={}, unsup={}) vhv_ldr={}/{} (miss={}) vhv_hdr={}/{} (miss={}) invalid_vhv={} dup_vhv={} orphan_vhv={} multi_lod_vhv={} (max_lods={}) pak_entries={} model_check={} errors={} warnings={} bsp_read={:.1}ms zip_check={:.1}ms",
            self.ok,
            self.bsp_version,
            self.visibility_bytes,
            count(self.visibility_clusters),
            self.vvis_mode.unwrap_or("-"),
            count(self.prt_portals),
            self.ldr_lighting_bytes,
            self.hdr_lighting_bytes,
            self.ldr_worldlights_bytes,
            self.hdr_worldlights_bytes,
            self.ldr_faces_bytes,
            self.hdr_faces_bytes,
            self.static_props_count,
            self.excluded_props,
            self.unsupported_props,
            self.actual_ldr_vhv,
            self.expected_ldr_vhv,
            self.missing_ldr_vhv,
            self.actual_hdr_vhv,
            self.expected_hdr_vhv,
            self.missing_hdr_vhv,
            self.invalid_vhv,
            self.duplicate_vhv,
            self.orphan_vhv,
            self.multi_lod_vhv_count,
            self.max_vhv_lods,
            self.pakfile_entries_checked,
            self.verified_with_models,
            self.errors.len(),
            self.warnings.len(),
            self.bsp_read_ms,
            self.zip_check_ms,
        )
    }
}

#[cfg(test)]
pub fn verify_bsp_lighting(bsp_path: &Path, expect_hdr: bool) -> Result<BspLightingValidation, String> {
    verify_bsp_lighting_with_models(bsp_path, expect_hdr, &[])
}

#[allow(dead_code)]
pub fn verify_bsp_lighting_with_models(
    bsp_path: &Path,
    expect_hdr: bool,
    model_search_roots: &[&Path],
) -> Result<BspLightingValidation, String> {
    let mut cache = ModelGeometryCache::new();
    verify_bsp_lighting_with_cache(bsp_path, expect_hdr, model_search_roots, &mut cache)
}

pub fn verify_bsp_lighting_with_cache(
    bsp_path: &Path,
    expect_hdr: bool,
    model_search_roots: &[&Path],
    model_cache: &mut ModelGeometryCache,
) -> Result<BspLightingValidation, String> {
    let mut val = BspLightingValidation {
        expect_hdr,
        verified_with_models: !model_search_roots.is_empty(),
        ..Default::default()
    };
    let t_read = Instant::now();
    let bsp_bytes = std::fs::read(bsp_path)
        .map_err(|e| format!("Failed reading BSP {}: {e}", bsp_path.display()))?;
    val.bsp_read_ms = t_read.elapsed().as_secs_f64() * 1000.0;
    if bsp_bytes.len() < BSP_HEADER_LEN {
        val.errors.push(format!(
            "BSP file too small ({} bytes < {} header bytes)",
            bsp_bytes.len(),
            BSP_HEADER_LEN
        ));
        return Ok(val);
    }
    if &bsp_bytes[0..4] != b"VBSP" {
        val.errors.push("Invalid BSP magic (expected VBSP)".to_string());
        return Ok(val);
    }
    val.bsp_version = read_i32_le(&bsp_bytes, 4).unwrap_or(-1);
    if !(19..=21).contains(&val.bsp_version) {
        val.warnings.push(format!(
            "Unusual Source BSP version {} (expected 19..=21)",
            val.bsp_version
        ));
    }

    let lumps = match parse_bsp_lumps(&bsp_bytes) {
        Ok(l) => l,
        Err(e) => {
            val.errors.push(e);
            return Ok(val);
        }
    };

    for (idx, lump) in lumps.iter().enumerate() {
        if lump.filelen < 0 {
            val.errors.push(format!("Lump {idx} has negative length {}", lump.filelen));
            continue;
        }
        if lump.filelen > 0 && lump_range(*lump, bsp_bytes.len()).is_none() {
            val.errors.push(format!(
                "Lump {idx} out of bounds (ofs={}, len={}, file={})",
                lump.fileofs,
                lump.filelen,
                bsp_bytes.len()
            ));
        }
    }

    let vis = lumps[LUMP_VISIBILITY];
    val.visibility_bytes = vis.filelen.max(0) as usize;
    if let Some((clusters, fraction)) = visibility_stats(&bsp_bytes, vis) {
        val.visibility_clusters = Some(clusters);
        val.mean_visible_fraction = Some(fraction);
    }
    val.ldr_lighting_bytes = lumps[LUMP_LIGHTING].filelen.max(0) as usize;
    val.hdr_lighting_bytes = lumps[LUMP_LIGHTING_HDR].filelen.max(0) as usize;
    val.ldr_worldlights_bytes = lumps[LUMP_WORLDLIGHTS].filelen.max(0) as usize;
    val.hdr_worldlights_bytes = lumps[LUMP_WORLDLIGHTS_HDR].filelen.max(0) as usize;
    val.ldr_faces_bytes = lumps[LUMP_FACES].filelen.max(0) as usize;
    val.hdr_faces_bytes = lumps[LUMP_FACES_HDR].filelen.max(0) as usize;
    val.game_lump_bytes = lumps[LUMP_GAME_LUMP].filelen.max(0) as usize;
    val.pakfile_bytes = lumps[LUMP_PAKFILE].filelen.max(0) as usize;

    if val.ldr_lighting_bytes == 0 {
        val.errors.push(
            "LUMP_LIGHTING (LDR) is empty (0 bytes) — GMod would force mat_fullbright 1".to_string(),
        );
    }
    if expect_hdr && val.hdr_lighting_bytes == 0 {
        val.errors.push(
            "LUMP_LIGHTING_HDR is empty (0 bytes) despite HDR lighting being requested".to_string(),
        );
    }
    if expect_hdr && val.hdr_faces_bytes == 0 {
        val.warnings.push("LUMP_FACES_HDR is empty despite HDR lighting being requested".to_string());
    }
    if val.ldr_worldlights_bytes == 0 && val.hdr_worldlights_bytes == 0 {
        val.warnings.push("Both LUMP_WORLDLIGHTS and LUMP_WORLDLIGHTS_HDR are empty".to_string());
    }

    let props = if val.game_lump_bytes > 0 {
        match parse_static_props(&bsp_bytes, lumps[LUMP_GAME_LUMP]) {
            Ok(p) => {
                val.static_props_count = p.len();
                p
            }
            Err(e) => {
                val.errors.push(format!("Failed parsing sprp static props: {e}"));
                Vec::new()
            }
        }
    } else {
        Vec::new()
    };

    let mut vhv_bytes_by_name: HashMap<String, Vec<u8>> = HashMap::new();
    let mut seen_vhv_lower: HashSet<String> = HashSet::new();
    if val.pakfile_bytes > 0 {
        if let Some((pk_s, pk_e)) = lump_range(lumps[LUMP_PAKFILE], bsp_bytes.len()) {
            let t_zip = Instant::now();
            match ZipArchive::new(Cursor::new(&bsp_bytes[pk_s..pk_e])) {
                Ok(mut zip) => {
                    val.pakfile_entries_checked = zip.len();
                    let mut scratch = Vec::new();
                    for idx in 0..zip.len() {
                        match zip.by_index(idx) {
                            Ok(mut entry) => {
                                let entry_name = entry.name().to_string();
                                let name = entry_name.to_ascii_lowercase();
                                if entry.size() > MAX_PAK_VHV_BYTES as u64 && name.ends_with(".vhv") {
                                    val.invalid_vhv += 1;
                                    val.errors.push(format!(
                                        "VHV entry {entry_name} exceeds maximum safe size ({} bytes)",
                                        entry.size()
                                    ));
                                    continue;
                                }
                                if name.ends_with(".vhv") {
                                    if !seen_vhv_lower.insert(name.clone()) {
                                        val.duplicate_vhv += 1;
                                        val.errors.push(format!(
                                            "Duplicate VHV entry in pakfile: {entry_name}"
                                        ));
                                        continue;
                                    }
                                    let cap = (entry.size() as usize).min(64 * 1024 * 1024);
                                    let mut vhv_buf = Vec::with_capacity(cap);
                                    if let Err(e) = entry
                                        .by_ref()
                                        .take(MAX_PAK_VHV_BYTES as u64 + 1)
                                        .read_to_end(&mut vhv_buf)
                                    {
                                        val.errors.push(format!(
                                            "Pakfile ZIP CRC/read failed for {entry_name}: {e}"
                                        ));
                                        continue;
                                    }
                                    if vhv_buf.len() > MAX_PAK_VHV_BYTES {
                                        val.invalid_vhv += 1;
                                        val.errors.push(format!(
                                            "VHV entry {entry_name} decompressed beyond safe limit"
                                        ));
                                        continue;
                                    }
                                    match parse_vhv_all_lods(&vhv_buf, None) {
                                        Ok(lods) => {
                                            let lod_cnt = lods.len();
                                            val.max_vhv_lods = val.max_vhv_lods.max(lod_cnt);
                                            if lod_cnt > 1 {
                                                val.multi_lod_vhv_count += 1;
                                            }
                                        }
                                        Err(e) => {
                                            val.invalid_vhv += 1;
                                            val.errors.push(format!("Invalid VHV {entry_name}: {e}"));
                                            continue;
                                        }
                                    }
                                    if let Some(rest) = name
                                        .strip_prefix("sp_hdr_")
                                        .and_then(|s| s.strip_suffix(".vhv"))
                                    {
                                        val.hdr_vhv_count += 1;
                                        if rest.parse::<usize>().is_ok_and(|n| n >= props.len()) {
                                            val.orphan_vhv += 1;
                                            val.warnings.push(format!(
                                                "Orphan HDR VHV {entry_name} (prop count = {})",
                                                props.len()
                                            ));
                                        }
                                    } else if let Some(rest) = name
                                        .strip_prefix("sp_")
                                        .and_then(|s| s.strip_suffix(".vhv"))
                                    {
                                        val.ldr_vhv_count += 1;
                                        if rest.parse::<usize>().is_ok_and(|n| n >= props.len()) {
                                            val.orphan_vhv += 1;
                                            val.warnings.push(format!(
                                                "Orphan LDR VHV {entry_name} (prop count = {})",
                                                props.len()
                                            ));
                                        }
                                    }
                                    vhv_bytes_by_name.insert(name, vhv_buf);
                                } else {
                                    scratch.clear();
                                    if let Err(e) = entry.read_to_end(&mut scratch) {
                                        val.errors.push(format!(
                                            "Pakfile ZIP CRC/read failed for {entry_name}: {e}"
                                        ));
                                    }
                                }
                            }
                            Err(e) => {
                                val.errors.push(format!("Pakfile ZIP entry {idx} unreadable: {e}"));
                            }
                        }
                    }
                }
                Err(e) => {
                    val.errors.push(format!("Pakfile ZIP failed to open: {e}"));
                }
            }
            val.zip_check_ms = t_zip.elapsed().as_secs_f64() * 1000.0;
        }
    }

    // Per-prop expected vs actual VHV validation (excluding collision-only models and
    // models whose meshes are all excluded, e.g. mcgm_col_dummy).
    for prop in &props {
        if prop.layer == PropLayer::CollisionOnly {
            val.excluded_props += 1;
            continue;
        }
        let model_opt = if !model_search_roots.is_empty() {
            match model_cache.get_or_load(&prop.model_rel, model_search_roots) {
                Ok(loaded) => Some(loaded),
                Err(e) => {
                    val.unsupported_props += 1;
                    val.warnings.push(format!(
                        "Model {} (prop {}) could not be verified: {e}",
                        prop.model_rel, prop.prop_idx
                    ));
                    None
                }
            }
        } else {
            None
        };
        if let Some(m) = model_opt.as_deref() {
            if !m.has_non_excluded {
                val.excluded_props += 1;
                continue;
            }
        }

        val.expected_ldr_vhv += 1;
        let ldr_key = format!("sp_{}.vhv", prop.prop_idx);
        if let Some(raw) = vhv_bytes_by_name.get(&ldr_key) {
            val.actual_ldr_vhv += 1;
            if let Some(m) = model_opt.as_deref() {
                if let Err(e) = validate_vhv_against_model(raw, m) {
                    val.invalid_vhv += 1;
                    val.errors.push(format!(
                        "LDR VHV {ldr_key} mismatch for {} (prop {}): {e}",
                        prop.model_rel, prop.prop_idx
                    ));
                }
            }
        } else {
            val.missing_ldr_vhv += 1;
        }

        if expect_hdr {
            val.expected_hdr_vhv += 1;
            let hdr_key = format!("sp_hdr_{}.vhv", prop.prop_idx);
            if let Some(raw) = vhv_bytes_by_name.get(&hdr_key) {
                val.actual_hdr_vhv += 1;
                if let Some(m) = model_opt.as_deref() {
                    if let Err(e) = validate_vhv_against_model(raw, m) {
                        val.invalid_vhv += 1;
                        val.errors.push(format!(
                            "HDR VHV {hdr_key} mismatch for {} (prop {}): {e}",
                            prop.model_rel, prop.prop_idx
                        ));
                    }
                }
            } else {
                val.missing_hdr_vhv += 1;
            }
        }
    }

    if val.missing_ldr_vhv > 0 {
        val.errors.push(format!(
            "Missing {} expected LDR static prop VHV files ({}/{})",
            val.missing_ldr_vhv, val.actual_ldr_vhv, val.expected_ldr_vhv
        ));
    }
    if expect_hdr && val.missing_hdr_vhv > 0 {
        val.errors.push(format!(
            "Missing {} expected HDR static prop VHV files ({}/{})",
            val.missing_hdr_vhv, val.actual_hdr_vhv, val.expected_hdr_vhv
        ));
    }

    val.ok = val.errors.is_empty();
    Ok(val)
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct SeamMismatchRecord {
    pub world_pos: [f32; 3],
    pub prop_a: usize,
    pub model_a: String,
    pub prop_b: usize,
    pub model_b: String,
    pub rgb_a: [u8; 3],
    pub rgb_b: [u8; 3],
    pub rgb_delta: u8,
    pub luminance_delta: f64,
    pub is_t_junction: bool,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct IndependentSeamAuditPass {
    pub pass_name: &'static str,
    pub models_checked: usize,
    pub checked_vertices: usize,
    pub checked_pairs: usize,
    pub checked_t_junctions: usize,
    pub mismatched_pairs: usize,
    pub severe_mismatches: usize,
    pub max_rgb_delta: u8,
    pub mean_rgb_delta: f64,
    pub p95_rgb_delta: f64,
    pub p99_rgb_delta: f64,
    pub max_luminance_delta: f64,
    pub unresolved_seams: usize,
    pub missing_vhv: usize,
    pub invalid_vhv: usize,
    pub elapsed_ms: f64,
    pub top_mismatches: Vec<SeamMismatchRecord>,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct IndependentSeamAuditReport {
    pub ldr: Option<IndependentSeamAuditPass>,
    pub hdr: Option<IndependentSeamAuditPass>,
    pub elapsed_secs: f64,
    pub warnings: Vec<String>,
}

impl IndependentSeamAuditReport {
    pub fn format_debug_lines(&self) -> Vec<String> {
        let mut out = Vec::new();
        for p in [self.ldr.as_ref(), self.hdr.as_ref()].into_iter().flatten() {
            out.push(format!(
                "[SeamAudit][{}] models={} verts={} pairs={} tjunc={} mismatched={} severe(>5)={} unresolved(>1)={} max_rgb={} mean_rgb={:.3} p95={:.1} p99={:.1} max_luma={:.3} miss_vhv={} invalid_vhv={} elapsed={:.1}ms",
                p.pass_name,
                p.models_checked,
                p.checked_vertices,
                p.checked_pairs,
                p.checked_t_junctions,
                p.mismatched_pairs,
                p.severe_mismatches,
                p.unresolved_seams,
                p.max_rgb_delta,
                p.mean_rgb_delta,
                p.p95_rgb_delta,
                p.p99_rgb_delta,
                p.max_luminance_delta,
                p.missing_vhv,
                p.invalid_vhv,
                p.elapsed_ms,
            ));
        }
        out
    }
}

#[inline]
fn bgra_to_rgb(bgra: [u8; 4]) -> [u8; 3] {
    [bgra[2], bgra[1], bgra[0]]
}

#[inline]
fn rgb_channel_max_delta(a: [u8; 3], b: [u8; 3]) -> u8 {
    a[0].abs_diff(b[0])
        .max(a[1].abs_diff(b[1]))
        .max(a[2].abs_diff(b[2]))
}

#[inline]
fn rgb_luminance_srgb(rgb: [u8; 3]) -> f64 {
    0.2126 * srgb_to_linear(rgb[0]) + 0.7152 * srgb_to_linear(rgb[1]) + 0.0722 * srgb_to_linear(rgb[2])
}

#[inline]
fn lerp_bgra_linear(c0: [u8; 4], c1: [u8; 4], t: f64) -> [u8; 4] {
    let inv = 1.0 - t;
    let b = linear_to_srgb(srgb_to_linear(c0[0]) * inv + srgb_to_linear(c1[0]) * t);
    let g = linear_to_srgb(srgb_to_linear(c0[1]) * inv + srgb_to_linear(c1[1]) * t);
    let r = linear_to_srgb(srgb_to_linear(c0[2]) * inv + srgb_to_linear(c1[2]) * t);
    let a = ((c0[3] as f64) * inv + (c1[3] as f64) * t)
        .round()
        .clamp(0.0, 255.0) as u8;
    [b, g, r, a]
}

fn percentile_sorted(sorted: &[u8], pct: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * pct).round() as usize;
    sorted[idx.min(sorted.len() - 1)] as f64
}

fn point_to_segment_t(p: [f32; 3], a: [f32; 3], b: [f32; 3]) -> Option<(f64, f64)> {
    let abx = (b[0] - a[0]) as f64;
    let aby = (b[1] - a[1]) as f64;
    let abz = (b[2] - a[2]) as f64;
    let len_sq = abx * abx + aby * aby + abz * abz;
    if !len_sq.is_finite() || len_sq < 1e-6 {
        return None;
    }
    let apx = (p[0] - a[0]) as f64;
    let apy = (p[1] - a[1]) as f64;
    let apz = (p[2] - a[2]) as f64;
    let t = (apx * abx + apy * aby + apz * abz) / len_sq;
    if !(t > 0.001 && t < 0.999) {
        return None;
    }
    let cx = a[0] as f64 + t * abx;
    let cy = a[1] as f64 + t * aby;
    let cz = a[2] as f64 + t * abz;
    let dx = p[0] as f64 - cx;
    let dy = p[1] as f64 - cy;
    let dz = p[2] as f64 - cz;
    Some((t, (dx * dx + dy * dy + dz * dz).sqrt()))
}

struct AuditEdge {
    prop_idx: usize,
    layer: PropLayer,
    mat_class: MaterialClass,
    a: [f32; 3],
    b: [f32; 3],
    norm: [f32; 3],
    dir: [f32; 3],
    col_a: [u8; 4],
    col_b: [u8; 4],
}

struct AuditVertex {
    prop_idx: usize,
    model_rel: String,
    layer: PropLayer,
    mat_class: MaterialClass,
    pos: [f32; 3],
    norm: [f32; 3],
    rgba_bgra: [u8; 4],
    edge_dirs: Vec<[f32; 3]>,
}

/// Checks if a double-sided perpendicular wall barrier (both `+wn` and `-wn` present in
/// `wall_normals`, orthogonal to `surf_norm`) exists in the same neighborhood and separates
/// `dirs_a` from `dirs_b`. Single-sided perpendicular walls (such as a room wall resting on
/// top of a continuous floor slab) do not block floor/ceiling seam stitching.
fn is_separated_by_wall_barrier(
    surf_norm: [f32; 3],
    wall_normals: &[[f32; 3]],
    dirs_a: &[[f32; 3]],
    dirs_b: &[[f32; 3]],
) -> bool {
    for &wn in wall_normals {
        if dot3(wn, surf_norm).abs() >= 0.15 {
            continue;
        }
        let has_opposite_face = wall_normals.iter().any(|&opp| dot3(wn, opp) <= -0.985);
        if !has_opposite_face {
            continue;
        }
        let mut a_pos = false;
        let mut a_neg = false;
        let mut b_pos = false;
        let mut b_neg = false;
        for &d in dirs_a {
            let s = dot3(d, wn);
            if s > 0.25 {
                a_pos = true;
            } else if s < -0.25 {
                a_neg = true;
            }
        }
        for &d in dirs_b {
            let s = dot3(d, wn);
            if s > 0.25 {
                b_pos = true;
            } else if s < -0.25 {
                b_neg = true;
            }
        }
        if (a_pos && !a_neg && b_neg && !b_pos) || (a_neg && !a_pos && b_pos && !b_neg) {
            return true;
        }
    }
    false
}

const AUDIT_CELL_SIZE: f64 = 0.125;
const EDGE_CELL_SIZE: f64 = 64.0;

#[inline]
fn audit_cell_coord(p: [f32; 3]) -> (i32, i32, i32) {
    (
        (p[0] as f64 / AUDIT_CELL_SIZE).floor() as i32,
        (p[1] as f64 / AUDIT_CELL_SIZE).floor() as i32,
        (p[2] as f64 / AUDIT_CELL_SIZE).floor() as i32,
    )
}

#[inline]
fn edge_cell_coord(p: [f32; 3]) -> (i32, i32, i32) {
    (
        (p[0] as f64 / EDGE_CELL_SIZE).floor() as i32,
        (p[1] as f64 / EDGE_CELL_SIZE).floor() as i32,
        (p[2] as f64 / EDGE_CELL_SIZE).floor() as i32,
    )
}

#[allow(clippy::too_many_arguments)]
fn collect_boundary_edges_for_overlap(
    prop_idx: usize,
    layer: PropLayer,
    mat_class: &MaterialClass,
    vtx_m: &VtxMeshData,
    model: &LoadedModel,
    mat: &Mat3,
    origin: [f32; 3],
    vhv_bytes: &[u8],
    vhv_m: &VhvMeshHeader,
    boxes: &[Aabb],
    out_edges: &mut Vec<AuditEdge>,
) {
    // Count undirected edges by quantized endpoint pair to isolate true boundary edges.
    let qpos = |p: [f32; 3]| -> (i64, i64, i64) {
        (
            (p[0] as f64 * 100.0).round() as i64,
            (p[1] as f64 * 100.0).round() as i64,
            (p[2] as f64 * 100.0).round() as i64,
        )
    };
    type QuantEdgeKey = ((i64, i64, i64), (i64, i64, i64));
    let mut edge_counts: HashMap<QuantEdgeKey, (usize, usize, usize)> = HashMap::new();
    for &(a, b, c) in &vtx_m.tris {
        let cs = [a as usize, b as usize, c as usize];
        for ci in 0..3 {
            let u = cs[ci];
            let v = cs[(ci + 1) % 3];
            let pu = mat.transform_point(model.verts[vtx_m.vhv_to_vvd[u] as usize].pos, origin);
            let pv = mat.transform_point(model.verts[vtx_m.vhv_to_vvd[v] as usize].pos, origin);
            let qu = qpos(pu);
            let qv = qpos(pv);
            let key = if qu <= qv { (qu, qv) } else { (qv, qu) };
            let entry = edge_counts.entry(key).or_insert((0, u, v));
            entry.0 += 1;
        }
    }
    for (cnt, u, v) in edge_counts.into_values() {
        if cnt != 1 {
            continue;
        }
        let vu = &model.verts[vtx_m.vhv_to_vvd[u] as usize];
        let vv = &model.verts[vtx_m.vhv_to_vvd[v] as usize];
        let pu = mat.transform_point(vu.pos, origin);
        let pv = mat.transform_point(vv.pos, origin);
        let emin = [pu[0].min(pv[0]), pu[1].min(pv[1]), pu[2].min(pv[2])];
        let emax = [pu[0].max(pv[0]), pu[1].max(pv[1]), pu[2].max(pv[2])];
        let ebox = Aabb { min: emin, max: emax };
        if !boxes.iter().any(|b| b.intersect(ebox).is_some()) {
            continue;
        }
        let Some(norm) = normalize3(mat.rotate(vu.norm)) else {
            continue;
        };
        let Some(dir) = normalize3([pv[0] - pu[0], pv[1] - pu[1], pv[2] - pu[2]]) else {
            continue;
        };
        let ou = vhv_m.offset + u * 4;
        let ov = vhv_m.offset + v * 4;
        out_edges.push(AuditEdge {
            prop_idx,
            layer,
            mat_class: mat_class.clone(),
            a: pu,
            b: pv,
            norm,
            dir,
            col_a: [vhv_bytes[ou], vhv_bytes[ou + 1], vhv_bytes[ou + 2], vhv_bytes[ou + 3]],
            col_b: [vhv_bytes[ov], vhv_bytes[ov + 1], vhv_bytes[ov + 2], vhv_bytes[ov + 3]],
        });
    }
}

/// Truly independent, read-only seam audit that NEVER calls `stitch_pass`.
/// Uses direct pairwise AABB checks, a distinct uniform grid cell size (0.125 HU),
/// direct vertex-pair comparison (no Union-Find), and T-junction edge projection.
fn independent_audit_pass(
    pass_name: &'static str,
    vhv_prefix: &str,
    props: &[StaticPropEntry],
    model_cache: &HashMap<String, Arc<LoadedModel>>,
    vhv_map: &HashMap<String, Vec<u8>>,
    warnings: &mut Vec<String>,
    cancel_flag: Option<&AtomicBool>,
) -> Result<Option<IndependentSeamAuditPass>, String> {
    let t0 = Instant::now();
    let mut pass = IndependentSeamAuditPass {
        pass_name,
        ..Default::default()
    };

    let mut active: Vec<(&StaticPropEntry, String, Mat3, Aabb, Arc<LoadedModel>)> = Vec::new();
    for prop in props {
        check_cancel(cancel_flag)?;
        if prop.layer == PropLayer::CollisionOnly {
            continue;
        }
        let Some(model) = model_cache.get(&prop.model_rel) else {
            continue;
        };
        if !model.has_non_excluded {
            continue;
        }
        let vhv_name = format!("{vhv_prefix}{}.vhv", prop.prop_idx);
        let Some(raw) = vhv_map.get(&vhv_name) else {
            pass.missing_vhv += 1;
            continue;
        };
        if let Err(e) = validate_vhv_against_model(raw, model) {
            pass.invalid_vhv += 1;
            warnings.push(format!("[SeamAudit][{pass_name}] Invalid {vhv_name}: {e}"));
            continue;
        }
        let mat = Mat3::from_source_angles(prop.angles);
        let aabb = compute_world_aabb(model.local_min, model.local_max, &mat, prop.origin);
        active.push((prop, vhv_name, mat, aabb, Arc::clone(model)));
    }
    if active.is_empty() {
        return Ok(None);
    }
    pass.models_checked = active.len();

    // Independent O(P^2) pairwise AABB overlap detection (distinct from stitcher's SAP).
    let mut overlap_boxes: Vec<Vec<Aabb>> = vec![Vec::new(); active.len()];
    let mut overlap_neighbors: Vec<Vec<usize>> = vec![Vec::new(); active.len()];
    for i in 0..active.len() {
        check_cancel(cancel_flag)?;
        let bi = active[i].3.expand(POS_TOL);
        for j in (i + 1)..active.len() {
            if active[i].0.layer != active[j].0.layer {
                continue;
            }
            let bj = active[j].3.expand(POS_TOL);
            if let Some(inter) = bi.intersect(bj) {
                overlap_boxes[i].push(inter);
                overlap_boxes[j].push(inter);
                overlap_neighbors[i].push(j);
                overlap_neighbors[j].push(i);
            }
        }
    }

    let mut verts: Vec<AuditVertex> = Vec::new();
    let mut edges: Vec<AuditEdge> = Vec::new();
    let mut barrier_normals: HashMap<(i32, i32, i32), Vec<[f32; 3]>> = HashMap::new();

    for (ai, (prop, vhv_name, mat, _, model)) in active.iter().enumerate() {
        check_cancel(cancel_flag)?;
        if overlap_boxes[ai].is_empty() {
            continue;
        }
        let raw = &vhv_map[vhv_name];
        let lod0 = parse_vhv_ref(raw, Some(model.checksum))?;
        let boxes = &overlap_boxes[ai];

        for ((mdl_m, vtx_m), vhv_m) in model
            .meshes
            .iter()
            .zip(model.vtx_meshes.iter())
            .zip(lod0.iter())
        {
            if mdl_m.mat_class == MaterialClass::Excluded || vhv_m.num_vertexes == 0 {
                continue;
            }
            let n = vhv_m.num_vertexes;
            let mut local_to_av = vec![usize::MAX; n];
            let mut any_in_box = false;

            for (k, &vvd_idx) in vtx_m.vhv_to_vvd.iter().enumerate() {
                let v = &model.verts[vvd_idx as usize];
                let wpos = mat.transform_point(v.pos, prop.origin);
                if !wpos.iter().all(|c| c.is_finite()) {
                    warnings.push(format!(
                        "[SeamAudit][{pass_name}] Non-finite world coordinate in {} (prop {})",
                        prop.model_rel, prop.prop_idx
                    ));
                    continue;
                }
                if boxes.iter().any(|b| b.contains(wpos)) {
                    let Some(wnorm) = normalize3(mat.rotate(v.norm)) else {
                        continue;
                    };
                    let bofs = vhv_m.offset + k * 4;
                    let av_idx = verts.len();
                    verts.push(AuditVertex {
                        prop_idx: prop.prop_idx,
                        model_rel: prop.model_rel.clone(),
                        layer: prop.layer,
                        mat_class: mdl_m.mat_class.clone(),
                        pos: wpos,
                        norm: wnorm,
                        rgba_bgra: [raw[bofs], raw[bofs + 1], raw[bofs + 2], raw[bofs + 3]],
                        edge_dirs: Vec::new(),
                    });
                    local_to_av[k] = av_idx;
                    any_in_box = true;
                    if mdl_m.mat_class == MaterialClass::OpaqueTerrain {
                        let c = audit_cell_coord(wpos);
                        let list = barrier_normals.entry(c).or_default();
                        push_unique_dir(list, wnorm);
                    }
                }
            }

            if any_in_box {
                for &(a, b, c) in &vtx_m.tris {
                    let cs = [a as usize, b as usize, c as usize];
                    for ci in 0..3 {
                        let u = cs[ci];
                        let av_idx = local_to_av[u];
                        if av_idx == usize::MAX {
                            continue;
                        }
                        let pu = model.verts[vtx_m.vhv_to_vvd[u] as usize].pos;
                        for off in [1usize, 2usize] {
                            let v = cs[(ci + off) % 3];
                            let pv = model.verts[vtx_m.vhv_to_vvd[v] as usize].pos;
                            if let Some(dir) = normalize3(mat.rotate([
                                pv[0] - pu[0],
                                pv[1] - pu[1],
                                pv[2] - pu[2],
                            ])) {
                                push_unique_dir(&mut verts[av_idx].edge_dirs, dir);
                            }
                        }
                    }
                }
                collect_boundary_edges_for_overlap(
                    prop.prop_idx,
                    prop.layer,
                    &mdl_m.mat_class,
                    vtx_m,
                    model,
                    mat,
                    prop.origin,
                    raw,
                    vhv_m,
                    boxes,
                    &mut edges,
                );
            }
        }
    }

    pass.checked_vertices = verts.len();
    if verts.is_empty() {
        pass.elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        return Ok(Some(pass));
    }

    let mut grid: HashMap<(i32, i32, i32), Vec<usize>> = HashMap::new();
    for (idx, v) in verts.iter().enumerate() {
        grid.entry(audit_cell_coord(v.pos)).or_default().push(idx);
    }

    let mut all_deltas: Vec<u8> = Vec::new();
    let mut sum_deltas: u64 = 0;
    let mut mismatches: Vec<SeamMismatchRecord> = Vec::new();
    let mut matched_vertex_flags = vec![false; verts.len()];
    let tol_sq = POS_TOL * POS_TOL;

    let collect_local_barriers = |p: [f32; 3]| -> Vec<[f32; 3]> {
        let (cx, cy, cz) = audit_cell_coord(p);
        let mut out = Vec::new();
        for dx in -1..=1 {
            for dy in -1..=1 {
                for dz in -1..=1 {
                    if let Some(ns) = barrier_normals.get(&(cx + dx, cy + dy, cz + dz)) {
                        for &n in ns {
                            push_unique_dir(&mut out, n);
                        }
                    }
                }
            }
        }
        out
    };

    // Direct pairwise vertex-vertex check across distinct props (no Union-Find).
    for (a_idx, va) in verts.iter().enumerate() {
        let (cx, cy, cz) = audit_cell_coord(va.pos);
        for dx in -1..=1 {
            for dy in -1..=1 {
                for dz in -1..=1 {
                    let Some(neigh) = grid.get(&(cx + dx, cy + dy, cz + dz)) else {
                        continue;
                    };
                    for &b_idx in neigh {
                        if b_idx <= a_idx {
                            continue;
                        }
                        let vb = &verts[b_idx];
                        if va.prop_idx == vb.prop_idx
                            || va.layer != vb.layer
                            || va.mat_class != vb.mat_class
                        {
                            continue;
                        }
                        if dist_sq3(va.pos, vb.pos) > tol_sq {
                            continue;
                        }
                        if dot3(va.norm, vb.norm) < NORMAL_DOT_MIN {
                            continue;
                        }
                        let shares_edge = va
                            .edge_dirs
                            .iter()
                            .any(|&da| vb.edge_dirs.iter().any(|&db| dot3(da, db) >= EDGE_DIR_DOT_MIN));
                        if !shares_edge {
                            continue;
                        }
                        let local_walls = collect_local_barriers(va.pos);
                        if is_separated_by_wall_barrier(
                            va.norm,
                            &local_walls,
                            &va.edge_dirs,
                            &vb.edge_dirs,
                        ) {
                            continue;
                        }

                        matched_vertex_flags[a_idx] = true;
                        matched_vertex_flags[b_idx] = true;
                        let rgb_a = bgra_to_rgb(va.rgba_bgra);
                        let rgb_b = bgra_to_rgb(vb.rgba_bgra);
                        let delta = rgb_channel_max_delta(rgb_a, rgb_b);
                        let luma_delta = (rgb_luminance_srgb(rgb_a) - rgb_luminance_srgb(rgb_b)).abs();
                        pass.checked_pairs += 1;
                        all_deltas.push(delta);
                        sum_deltas += delta as u64;
                        pass.max_rgb_delta = pass.max_rgb_delta.max(delta);
                        pass.max_luminance_delta = pass.max_luminance_delta.max(luma_delta);
                        if delta > 0 {
                            pass.mismatched_pairs += 1;
                            if delta > 1 {
                                pass.unresolved_seams += 1;
                            }
                            if delta > 5 {
                                pass.severe_mismatches += 1;
                            }
                            mismatches.push(SeamMismatchRecord {
                                world_pos: va.pos,
                                prop_a: va.prop_idx,
                                model_a: va.model_rel.clone(),
                                prop_b: vb.prop_idx,
                                model_b: vb.model_rel.clone(),
                                rgb_a,
                                rgb_b,
                                rgb_delta: delta,
                                luminance_delta: luma_delta,
                                is_t_junction: false,
                            });
                        }
                    }
                }
            }
        }
    }

    // Independent T-junction check for unmatched vertices lying on neighbor boundary edges.
    if !edges.is_empty() {
        let mut edge_grid: HashMap<(i32, i32, i32), Vec<usize>> = HashMap::new();
        for (ei, e) in edges.iter().enumerate() {
            let emin = [e.a[0].min(e.b[0]) - POS_TOL, e.a[1].min(e.b[1]) - POS_TOL, e.a[2].min(e.b[2]) - POS_TOL];
            let emax = [e.a[0].max(e.b[0]) + POS_TOL, e.a[1].max(e.b[1]) + POS_TOL, e.a[2].max(e.b[2]) + POS_TOL];
            let c0 = edge_cell_coord(emin);
            let c1 = edge_cell_coord(emax);
            let span = (c1.0 - c0.0).max(c1.1 - c0.1).max(c1.2 - c0.2);
            if span <= 512 {
                for gx in c0.0..=c1.0 {
                    for gy in c0.1..=c1.1 {
                        for gz in c0.2..=c1.2 {
                            edge_grid.entry((gx, gy, gz)).or_default().push(ei);
                        }
                    }
                }
            }
        }
        // Only check edges whose cell overlaps the vertex.
        for (vi, v) in verts.iter().enumerate() {
            if matched_vertex_flags[vi] {
                continue;
            }
            let c = edge_cell_coord(v.pos);
            let Some(cand_edges) = edge_grid.get(&c) else {
                continue;
            };
            let mut best: Option<(f64, usize, [u8; 4])> = None;
            for &ei in cand_edges {
                let e = &edges[ei];
                if e.prop_idx == v.prop_idx || e.layer != v.layer || e.mat_class != v.mat_class {
                    continue;
                }
                if dot3(v.norm, e.norm) < NORMAL_DOT_MIN {
                    continue;
                }
                let collinear = v.edge_dirs.iter().any(|&d| dot3(d, e.dir).abs() >= EDGE_DIR_DOT_MIN);
                if !collinear {
                    continue;
                }
                let Some((t, perp_dist)) = point_to_segment_t(v.pos, e.a, e.b) else {
                    continue;
                };
                if perp_dist <= POS_TOL as f64 && best.is_none_or(|(bd, _, _)| perp_dist < bd) {
                    let interp = lerp_bgra_linear(e.col_a, e.col_b, t);
                    best = Some((perp_dist, ei, interp));
                }
            }
            if let Some((_, ei, interp)) = best {
                let e = &edges[ei];
                let rgb_v = bgra_to_rgb(v.rgba_bgra);
                let rgb_e = bgra_to_rgb(interp);
                let delta = rgb_channel_max_delta(rgb_v, rgb_e);
                let luma_delta = (rgb_luminance_srgb(rgb_v) - rgb_luminance_srgb(rgb_e)).abs();
                pass.checked_t_junctions += 1;
                all_deltas.push(delta);
                sum_deltas += delta as u64;
                pass.max_rgb_delta = pass.max_rgb_delta.max(delta);
                pass.max_luminance_delta = pass.max_luminance_delta.max(luma_delta);
                if delta > 0 {
                    pass.mismatched_pairs += 1;
                    if delta > 1 {
                        pass.unresolved_seams += 1;
                    }
                    if delta > 5 {
                        pass.severe_mismatches += 1;
                    }
                    mismatches.push(SeamMismatchRecord {
                        world_pos: v.pos,
                        prop_a: v.prop_idx,
                        model_a: v.model_rel.clone(),
                        prop_b: e.prop_idx,
                        model_b: format!("prop#{} edge", e.prop_idx),
                        rgb_a: rgb_v,
                        rgb_b: rgb_e,
                        rgb_delta: delta,
                        luminance_delta: luma_delta,
                        is_t_junction: true,
                    });
                }
            }
        }
    }

    let total_checked = all_deltas.len();
    if total_checked > 0 {
        pass.mean_rgb_delta = sum_deltas as f64 / total_checked as f64;
        all_deltas.sort_unstable();
        pass.p95_rgb_delta = percentile_sorted(&all_deltas, 0.95);
        pass.p99_rgb_delta = percentile_sorted(&all_deltas, 0.99);
    }
    mismatches.sort_by(|a, b| {
        b.rgb_delta
            .cmp(&a.rgb_delta)
            .then_with(|| b.luminance_delta.total_cmp(&a.luminance_delta))
            .then_with(|| a.world_pos[0].total_cmp(&b.world_pos[0]))
            .then_with(|| a.world_pos[1].total_cmp(&b.world_pos[1]))
            .then_with(|| a.world_pos[2].total_cmp(&b.world_pos[2]))
    });
    mismatches.truncate(25);
    pass.top_mismatches = mismatches;
    pass.elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
    Ok(Some(pass))
}

#[allow(dead_code)]
pub fn audit_bsp_seams_independent(
    bsp_path: &Path,
    model_search_roots: &[&Path],
    cancel_flag: Option<&AtomicBool>,
) -> Result<IndependentSeamAuditReport, String> {
    let mut cache = ModelGeometryCache::new();
    audit_bsp_seams_independent_with_cache(bsp_path, model_search_roots, &mut cache, cancel_flag)
}

pub fn audit_bsp_seams_independent_with_cache(
    bsp_path: &Path,
    model_search_roots: &[&Path],
    shared_cache: &mut ModelGeometryCache,
    cancel_flag: Option<&AtomicBool>,
) -> Result<IndependentSeamAuditReport, String> {
    let t0 = Instant::now();
    let mut report = IndependentSeamAuditReport::default();
    check_cancel(cancel_flag)?;
    let bsp_bytes = std::fs::read(bsp_path)
        .map_err(|e| format!("Failed reading BSP for seam audit {}: {e}", bsp_path.display()))?;
    let lumps = parse_bsp_lumps(&bsp_bytes)?;
    if lumps[LUMP_GAME_LUMP].filelen <= 0 || lumps[LUMP_PAKFILE].filelen <= 0 {
        return Ok(report);
    }
    let props = parse_static_props(&bsp_bytes, lumps[LUMP_GAME_LUMP])?;
    if props.is_empty() {
        return Ok(report);
    }
    let (pk_s, pk_e) = lump_range(lumps[LUMP_PAKFILE], bsp_bytes.len())
        .ok_or("BSP pakfile lump out of bounds during seam audit")?;
    let (_, vhv_map) = extract_pak_vhv_entries(&bsp_bytes[pk_s..pk_e])?;
    if vhv_map.is_empty() {
        return Ok(report);
    }
    let mut model_map: HashMap<String, Arc<LoadedModel>> = HashMap::new();
    for prop in &props {
        check_cancel(cancel_flag)?;
        if prop.layer == PropLayer::CollisionOnly || model_map.contains_key(&prop.model_rel) {
            continue;
        }
        let has_ldr = vhv_map.contains_key(&format!("sp_{}.vhv", prop.prop_idx));
        let has_hdr = vhv_map.contains_key(&format!("sp_hdr_{}.vhv", prop.prop_idx));
        if !has_ldr && !has_hdr {
            continue;
        }
        match shared_cache.get_or_load(&prop.model_rel, model_search_roots) {
            Ok(loaded) => {
                model_map.insert(prop.model_rel.clone(), loaded);
            }
            Err(e) => {
                report.warnings.push(format!(
                    "Seam audit skipped model {} (prop {}): {e}",
                    prop.model_rel, prop.prop_idx
                ));
            }
        }
    }

    report.ldr = independent_audit_pass(
        "LDR",
        "sp_",
        &props,
        &model_map,
        &vhv_map,
        &mut report.warnings,
        cancel_flag,
    )?;
    report.hdr = independent_audit_pass(
        "HDR",
        "sp_hdr_",
        &props,
        &model_map,
        &vhv_map,
        &mut report.warnings,
        cancel_flag,
    )?;
    report.elapsed_secs = t0.elapsed().as_secs_f64();
    Ok(report)
}

#[allow(dead_code)]
#[derive(Debug, Clone, serde::Serialize)]
pub struct BspHazardBrush {
    pub brush_idx: usize,
    pub damage: i32,
    pub damage_type: i32,
    pub min: [f64; 3],
    pub max: [f64; 3],
}

#[allow(dead_code)]
#[derive(Debug, Clone, serde::Serialize)]
pub struct BspHazardEntityReport {
    pub model_idx: usize,
    pub damage: i32,
    pub damage_type: i32,
    pub origin: [f64; 3],
    pub brush_count: usize,
}

#[allow(dead_code)]
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct BspHazardAuditReport {
    pub bsp_version: i32,
    pub entity_count: usize,
    pub unique_brush_count: usize,
    pub duplicate_brush_refs: usize,
    pub min_brushes_per_ent: usize,
    pub max_brushes_per_ent: usize,
    pub entities: Vec<BspHazardEntityReport>,
    pub brushes: Vec<BspHazardBrush>,
}

#[allow(dead_code)]
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct BspVmfHazardDiff {
    pub vmf_entities: usize,
    pub vmf_brushes: usize,
    pub bsp_entities: usize,
    pub bsp_unique_brushes: usize,
    pub duplicate_brush_refs: usize,
    pub missing: usize,
    pub extra: usize,
    pub max_coord_error_hu: f64,
    pub ok: bool,
    pub warnings: Vec<String>,
    pub errors: Vec<String>,
}

#[allow(dead_code)]
fn reconstruct_brush_aabb(
    planes: &[u8],
    brushsides: &[u8],
    brushes: &[u8],
    brush_idx: usize,
    origin: [f64; 3],
) -> Option<([f64; 3], [f64; 3])> {
    let bo = brush_idx.checked_mul(12)?;
    let first_side = read_i32_le(brushes, bo)?;
    let num_sides = read_i32_le(brushes, bo + 4)?;
    if first_side < 0 || num_sides < 0 {
        return None;
    }
    let first_side = first_side as usize;
    let num_sides = num_sides as usize;
    let mut bmin = [f64::NEG_INFINITY; 3];
    let mut bmax = [f64::INFINITY; 3];
    for k in 0..num_sides {
        let so = first_side.checked_add(k)?.checked_mul(8)?;
        let pnum = read_u16_le(brushsides, so)? as usize;
        let po = pnum.checked_mul(20)?;
        let nx = f64::from(read_f32_le(planes, po)?);
        let ny = f64::from(read_f32_le(planes, po + 4)?);
        let nz = f64::from(read_f32_le(planes, po + 8)?);
        let dist = f64::from(read_f32_le(planes, po + 12)?);
        for (a, n) in [nx, ny, nz].into_iter().enumerate() {
            if n > 0.999 {
                bmax[a] = bmax[a].min(dist + origin[a]);
            } else if n < -0.999 {
                bmin[a] = bmin[a].max(-dist + origin[a]);
            }
        }
    }
    if bmin.iter().chain(bmax.iter()).all(|v| v.is_finite()) {
        Some((bmin, bmax))
    } else {
        None
    }
}

/// Brace-balanced KeyValues parser for BSP `LUMP_ENTITIES` (handles LF, CRLF, whitespace, entity 0).
#[allow(dead_code)]
fn parse_bsp_entity_blocks(ent_str: &str) -> Result<Vec<Vec<(String, String)>>, String> {
    let mut entities = Vec::new();
    let mut in_ent = false;
    let mut cur: Vec<(String, String)> = Vec::new();
    for raw_line in ent_str.lines() {
        let t = raw_line.trim();
        if t.is_empty() {
            continue;
        }
        if t == "{" {
            if in_ent {
                return Err("Nested '{' inside BSP entity block".to_string());
            }
            in_ent = true;
            cur.clear();
            continue;
        }
        if t == "}" {
            if !in_ent {
                return Err("Unexpected '}' in BSP entities lump".to_string());
            }
            entities.push(std::mem::take(&mut cur));
            in_ent = false;
            continue;
        }
        if in_ent && t.starts_with('"') {
            if let Some((k, v)) = parse_kv_pair(t) {
                cur.push((k, v));
            }
        }
    }
    if in_ent {
        return Err("Unclosed '{' in BSP entities lump".to_string());
    }
    Ok(entities)
}

#[allow(dead_code)]
fn parse_kv_pair(line: &str) -> Option<(String, String)> {
    let rest = line.strip_prefix('"')?;
    let k_end = rest.find('"')?;
    let key = &rest[..k_end];
    let after_k = rest[k_end + 1..].trim_start();
    let v_rest = after_k.strip_prefix('"')?;
    let v_end = v_rest.find('"')?;
    Some((key.to_string(), v_rest[..v_end].to_string()))
}

#[allow(dead_code)]
pub fn audit_bsp_trigger_hurts(bsp_path: &Path) -> Result<BspHazardAuditReport, String> {
    let bsp = std::fs::read(bsp_path)
        .map_err(|e| format!("Failed reading BSP {}: {e}", bsp_path.display()))?;
    if bsp.len() < BSP_HEADER_LEN || &bsp[0..4] != b"VBSP" {
        return Err("Invalid or truncated VBSP header".to_string());
    }
    let bsp_version = read_i32_le(&bsp, 4).ok_or("Truncated BSP version")?;
    let lumps = parse_bsp_lumps(&bsp)?;
    let slice_lump = |idx: usize| -> Result<&[u8], String> {
        let (s, e) = lump_range(lumps[idx], bsp.len())
            .ok_or_else(|| format!("BSP lump {idx} out of bounds"))?;
        Ok(&bsp[s..e])
    };
    let ent_bytes = slice_lump(LUMP_ENTITIES)?;
    let ent_str = String::from_utf8_lossy(
        ent_bytes.split(|&b| b == 0).next().unwrap_or(ent_bytes),
    );
    let planes = slice_lump(LUMP_PLANES)?;
    let nodes = slice_lump(LUMP_NODES)?;
    let leafs = slice_lump(LUMP_LEAFS)?;
    let models = slice_lump(LUMP_MODELS)?;
    let leafbrushes = slice_lump(LUMP_LEAFBRUSHES)?;
    let brushes = slice_lump(LUMP_BRUSHES)?;
    let brushsides = slice_lump(LUMP_BRUSHSIDES)?;

    let (leaf_stride, leaf_flb_ofs, leaf_nlb_ofs) = if bsp_version == 19 {
        (56usize, 48usize, 50usize)
    } else {
        (32usize, 24usize, 26usize)
    };
    let max_nodes = nodes.len() / 32;
    let max_leafs = leafs.len() / leaf_stride;
    let max_models = models.len() / 48;

    let ent_blocks = parse_bsp_entity_blocks(&ent_str)?;
    let mut report = BspHazardAuditReport {
        bsp_version,
        min_brushes_per_ent: usize::MAX,
        ..Default::default()
    };
    let mut seen_brushes = HashSet::new();

    for kvs in ent_blocks {
        let is_trigger_hurt = kvs
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("classname") && v.eq_ignore_ascii_case("trigger_hurt"));
        if !is_trigger_hurt {
            continue;
        }
        let mut model_idx: Option<usize> = None;
        let mut damage = 0i32;
        let mut damage_type = 0i32;
        let mut origin = [0.0f64; 3];
        for (k, v) in &kvs {
            match k.to_ascii_lowercase().as_str() {
                "model" => {
                    if let Some(rest) = v.strip_prefix('*') {
                        model_idx = rest.parse().ok();
                    }
                }
                "damage" => {
                    damage = v.parse().unwrap_or(0);
                }
                "damagetype" => {
                    damage_type = v.parse().unwrap_or(0);
                }
                "origin" => {
                    let nums: Vec<f64> = v
                        .split_whitespace()
                        .filter_map(|s| s.parse().ok())
                        .collect();
                    if nums.len() == 3 {
                        origin = [nums[0], nums[1], nums[2]];
                    }
                }
                _ => {}
            }
        }
        let Some(mi) = model_idx else {
            return Err("trigger_hurt entity is missing brush *model index".to_string());
        };
        if mi >= max_models {
            return Err(format!(
                "trigger_hurt model index *{mi} out of range (max {max_models})"
            ));
        }
        let headnode = read_i32_le(models, mi * 48 + 36)
            .ok_or_else(|| format!("Truncated BSP model *{mi} headnode"))?;
        let mut ent_brushes = HashSet::new();
        let mut visited_nodes = HashSet::new();
        let mut stack = vec![headnode];
        while let Some(node) = stack.pop() {
            if node < 0 {
                let li = (!node) as usize;
                if li >= max_leafs {
                    return Err(format!("BSP leaf index {li} out of range (max {max_leafs})"));
                }
                let base = li * leaf_stride;
                let flb = read_u16_le(leafs, base + leaf_flb_ofs)
                    .ok_or("Truncated BSP leaf firstleafbrush")? as usize;
                let nlb = read_u16_le(leafs, base + leaf_nlb_ofs)
                    .ok_or("Truncated BSP leaf numleafbrushes")? as usize;
                for k in 0..nlb {
                    let lbo = flb
                        .checked_add(k)
                        .and_then(|idx| idx.checked_mul(2))
                        .ok_or("BSP leafbrush offset overflow")?;
                    let bi = read_u16_le(leafbrushes, lbo)
                        .ok_or("BSP leafbrush index out of bounds")? as usize;
                    ent_brushes.insert(bi);
                }
            } else {
                let ni = node as usize;
                if ni >= max_nodes {
                    return Err(format!("BSP node index {ni} out of range (max {max_nodes})"));
                }
                if !visited_nodes.insert(ni) {
                    return Err(format!("Cycle detected in BSP node tree at node {ni}"));
                }
                let c0 = read_i32_le(nodes, ni * 32 + 4).ok_or("Truncated BSP node child 0")?;
                let c1 = read_i32_le(nodes, ni * 32 + 8).ok_or("Truncated BSP node child 1")?;
                stack.push(c0);
                stack.push(c1);
            }
        }

        report.entity_count += 1;
        report.min_brushes_per_ent = report.min_brushes_per_ent.min(ent_brushes.len());
        report.max_brushes_per_ent = report.max_brushes_per_ent.max(ent_brushes.len());
        report.entities.push(BspHazardEntityReport {
            model_idx: mi,
            damage,
            damage_type,
            origin,
            brush_count: ent_brushes.len(),
        });

        let mut sorted_bi: Vec<usize> = ent_brushes.into_iter().collect();
        sorted_bi.sort_unstable();
        for bi in sorted_bi {
            if !seen_brushes.insert(bi) {
                report.duplicate_brush_refs += 1;
                continue;
            }
            if let Some((bmin, bmax)) =
                reconstruct_brush_aabb(planes, brushsides, brushes, bi, origin)
            {
                report.brushes.push(BspHazardBrush {
                    brush_idx: bi,
                    damage,
                    damage_type,
                    min: bmin,
                    max: bmax,
                });
            }
        }
    }
    report.unique_brush_count = seen_brushes.len();
    if report.entity_count == 0 {
        report.min_brushes_per_ent = 0;
    }
    Ok(report)
}

/// Hierarchical brace-stack VMF parser for `trigger_hurt` entities and solids.
/// Accepts LF or CRLF, arbitrary tabs/spaces/indentation, and arbitrary entity/solid order.
/// Returns `Err` on malformed/unbalanced braces.
type VmfHazardBox = (i32, i32, [f64; 3], [f64; 3]);

#[allow(dead_code)]
fn parse_vmf_trigger_hurts(vmf: &str) -> Result<(usize, Vec<VmfHazardBox>), String> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum BlockKind {
        Entity,
        Solid,
        Side,
        Other,
    }
    let mut stack: Vec<BlockKind> = Vec::new();
    let mut pending_kind: Option<BlockKind> = None;

    let mut cur_ent_is_hurt = false;
    let mut cur_damage = 0i32;
    let mut cur_damage_type = 0i32;
    let mut cur_ent_boxes: Vec<([f64; 3], [f64; 3])> = Vec::new();

    let mut cur_mins = [f64::INFINITY; 3];
    let mut cur_maxs = [f64::NEG_INFINITY; 3];
    let mut cur_seen_pts = 0usize;

    let mut vmf_entities = 0usize;
    let mut vmf_boxes: Vec<(i32, i32, [f64; 3], [f64; 3])> = Vec::new();

    for raw_line in vmf.lines() {
        let t = raw_line.trim();
        if t.is_empty() || t.starts_with("//") {
            continue;
        }
        if t == "{" {
            let kind = pending_kind.take().unwrap_or(BlockKind::Other);
            stack.push(kind);
            match kind {
                BlockKind::Entity if stack.len() == 1 => {
                    cur_ent_is_hurt = false;
                    cur_damage = 0;
                    cur_damage_type = 0;
                    cur_ent_boxes.clear();
                }
                BlockKind::Solid if stack.len() == 2 && stack[0] == BlockKind::Entity => {
                    cur_mins = [f64::INFINITY; 3];
                    cur_maxs = [f64::NEG_INFINITY; 3];
                    cur_seen_pts = 0;
                }
                _ => {}
            }
            continue;
        }
        if t == "}" {
            let Some(kind) = stack.pop() else {
                return Err("Malformed VMF: unexpected '}'".to_string());
            };
            pending_kind = None;
            match kind {
                BlockKind::Solid if stack.len() == 1 && stack[0] == BlockKind::Entity => {
                    if cur_seen_pts >= 6 {
                        cur_ent_boxes.push((cur_mins, cur_maxs));
                    }
                }
                BlockKind::Entity if stack.is_empty() => {
                    if cur_ent_is_hurt {
                        vmf_entities += 1;
                        for (mn, mx) in cur_ent_boxes.drain(..) {
                            vmf_boxes.push((cur_damage, cur_damage_type, mn, mx));
                        }
                    } else {
                        cur_ent_boxes.clear();
                    }
                }
                _ => {}
            }
            continue;
        }
        if t.starts_with('"') {
            pending_kind = None;
            if let Some((k, v)) = parse_kv_pair(t) {
                if stack.len() == 1 && stack[0] == BlockKind::Entity {
                    match k.to_ascii_lowercase().as_str() {
                        "classname" => {
                            if v.eq_ignore_ascii_case("trigger_hurt") {
                                cur_ent_is_hurt = true;
                            }
                        }
                        "damage" => {
                            cur_damage = v.parse().unwrap_or(0);
                        }
                        "damagetype" => {
                            cur_damage_type = v.parse().unwrap_or(0);
                        }
                        _ => {}
                    }
                } else if stack.len() == 3
                    && stack[0] == BlockKind::Entity
                    && stack[1] == BlockKind::Solid
                    && stack[2] == BlockKind::Side
                    && k.eq_ignore_ascii_case("plane")
                {
                    let mut rest = v.as_str();
                    while let Some(open) = rest.find('(') {
                        let after = &rest[open + 1..];
                        let Some(close) = after.find(')') else {
                            return Err("Malformed VMF: unclosed '(' in plane definition".to_string());
                        };
                        let nums: Vec<f64> = after[..close]
                            .split_whitespace()
                            .filter_map(|s| s.parse().ok())
                            .collect();
                        if nums.len() == 3 {
                            for a in 0..3 {
                                cur_mins[a] = cur_mins[a].min(nums[a]);
                                cur_maxs[a] = cur_maxs[a].max(nums[a]);
                            }
                            cur_seen_pts += 1;
                        }
                        rest = &after[close + 1..];
                    }
                }
            }
        } else {
            // Section header token (e.g. "entity", "solid", "side", "world", "versioninfo")
            let low = t.to_ascii_lowercase();
            pending_kind = Some(match low.as_str() {
                "entity" => BlockKind::Entity,
                "solid" => BlockKind::Solid,
                "side" => BlockKind::Side,
                _ => BlockKind::Other,
            });
        }
    }
    if !stack.is_empty() || pending_kind.is_some() {
        return Err("Malformed VMF: unbalanced braces or dangling block header".to_string());
    }
    Ok((vmf_entities, vmf_boxes))
}

#[allow(dead_code)]
pub fn compare_bsp_hazards_with_vmf(
    bsp_path: &Path,
    vmf_path: &Path,
) -> Result<BspVmfHazardDiff, String> {
    let bsp_rep = audit_bsp_trigger_hurts(bsp_path)?;
    let vmf = std::fs::read_to_string(vmf_path)
        .map_err(|e| format!("Failed reading VMF {}: {e}", vmf_path.display()))?;
    let (vmf_entities, vmf_boxes) = parse_vmf_trigger_hurts(&vmf)?;

    let mut used = vec![false; bsp_rep.brushes.len()];
    let mut missing = 0usize;
    let mut max_err = 0.0f64;
    for &(dmg, dt, vmin, vmax) in &vmf_boxes {
        let mut best: Option<(usize, f64)> = None;
        for (i, bb) in bsp_rep.brushes.iter().enumerate() {
            if used[i] || bb.damage != dmg || bb.damage_type != dt {
                continue;
            }
            let err = (0..3)
                .map(|a| (bb.min[a] - vmin[a]).abs().max((bb.max[a] - vmax[a]).abs()))
                .fold(0.0f64, f64::max);
            if err <= 0.25 && best.is_none_or(|(_, be)| err < be) {
                best = Some((i, err));
            }
        }
        if let Some((i, err)) = best {
            used[i] = true;
            max_err = max_err.max(err);
        } else {
            missing += 1;
        }
    }
    let extra = used.iter().filter(|&&u| !u).count();
    let mut errors = Vec::new();
    let warnings = Vec::new();
    if missing > 0 {
        errors.push(format!("{missing} VMF trigger_hurt brush(es) missing in BSP"));
    }
    if extra > 0 {
        errors.push(format!("{extra} extra trigger_hurt brush(es) in BSP not matched in VMF"));
    }
    if bsp_rep.duplicate_brush_refs > 0 {
        errors.push(format!(
            "{} duplicate brush reference(s) across trigger_hurt entities",
            bsp_rep.duplicate_brush_refs
        ));
    }
    let ok = errors.is_empty();
    Ok(BspVmfHazardDiff {
        vmf_entities,
        vmf_brushes: vmf_boxes.len(),
        bsp_entities: bsp_rep.entity_count,
        bsp_unique_brushes: bsp_rep.unique_brush_count,
        duplicate_brush_refs: bsp_rep.duplicate_brush_refs,
        missing,
        extra,
        max_coord_error_hu: max_err,
        ok,
        warnings,
        errors,
    })
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct LightingStitchReport {
    pub ldr: Option<LightingStitchPassStats>,
    pub hdr: Option<LightingStitchPassStats>,
    pub elapsed_secs: f64,
    pub extra_ram_mib: f64,
    pub peak_ram_mib: f64,
    pub memory: StitchMemoryStats,
    pub warnings: Vec<String>,
    pub bsp_rewritten: bool,
}

impl LightingStitchReport {
    pub fn format_debug_lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        for pass in [self.ldr.as_ref(), self.hdr.as_ref()].into_iter().flatten() {
            lines.push(format!(
                "[LightingStitch][{}] models={} boundary_verts={} matched_groups={} mismatched_before={} fixed_groups={} skipped_incompatible={} (layer_mat={}, normal={}, no_edge={}, multi_reason={}) rgb_diff_before=(max={}, avg={:.3}) rgb_diff_after=(max={}, avg={:.3}) vhv_modified={}",
                pass.pass_name,
                pass.models_checked,
                pass.boundary_vertices,
                pass.matched_groups,
                pass.mismatched_groups_before,
                pass.fixed_groups,
                pass.skipped_incompatible_groups,
                pass.skip_reasons.diff_layer_or_material,
                pass.skip_reasons.diff_normal,
                pass.skip_reasons.no_shared_edge,
                pass.skip_reasons.multi_reason_clusters,
                pass.max_rgb_before,
                pass.avg_rgb_before,
                pass.max_rgb_after,
                pass.avg_rgb_after,
                pass.vhv_files_modified,
            ));
        }
        lines.push(format!(
            "[LightingStitch] done rewritten={} elapsed={:.3}s ram_delta={:.2}MiB observed_stage_peak={:.2}MiB observed_extra_peak={:.2}MiB samples={} method={} warnings={}",
            self.bsp_rewritten,
            self.elapsed_secs,
            self.memory.ram_delta_mib,
            self.memory.observed_stage_peak_mib,
            self.memory.observed_extra_peak_mib,
            self.memory.sampler_samples,
            self.memory.measurement_method,
            self.warnings.len(),
        ));
        for w in &self.warnings {
            lines.push(format!("[LightingStitch] Warning: {}", w));
        }
        lines
    }
}

#[derive(Debug, Clone, Copy)]
struct LumpHeader {
    fileofs: i32,
    filelen: i32,
    version: i32,
    fourcc: [u8; 4],
}

#[derive(Debug, Clone)]
struct StaticPropEntry {
    prop_idx: usize,
    model_rel: String,
    origin: [f32; 3],
    angles: [f32; 3],
    #[allow(dead_code)]
    solid: u8,
    #[allow(dead_code)]
    flags: u8,
    layer: PropLayer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum PropLayer {
    Solid,
    Translucent,
    Foliage,
    CollisionOnly,
}

impl PropLayer {
    fn classify(model_rel: &str) -> Self {
        let lower = model_rel.replace('\\', "/").to_ascii_lowercase();
        let file_name = lower.rsplit('/').next().unwrap_or(&lower);
        if file_name.contains("_col_") || file_name.contains("_rcol_") {
            Self::CollisionOnly
        } else if file_name.ends_with("_translucent.mdl") {
            Self::Translucent
        } else if file_name.ends_with("_foliage.mdl") {
            Self::Foliage
        } else {
            Self::Solid
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum MaterialClass {
    OpaqueTerrain,
    Leaves,
    Cutout,
    CutoutCull,
    Translucent,
    LiquidWater,
    LiquidLava,
    Exact(String),
    Excluded,
}

impl MaterialClass {
    fn classify(mat_name: &str) -> Self {
        let lower = mat_name.replace('\\', "/").to_ascii_lowercase();
        let base = lower.rsplit('/').next().unwrap_or(&lower);
        if base == "mcgm_col_dummy" {
            Self::Excluded
        } else if base == "terrain_opaque"
            || base.starts_with("terrain_ao_")
            || base.starts_with("tile_")
        {
            Self::OpaqueTerrain
        } else if base == "terrain_leaves" {
            Self::Leaves
        } else if base == "terrain_cutout" {
            Self::Cutout
        } else if base == "terrain_cutout_cull" {
            Self::CutoutCull
        } else if base == "terrain_translucent" {
            Self::Translucent
        } else if base.starts_with("mc_water_") {
            Self::LiquidWater
        } else if base.starts_with("mc_lava_") {
            Self::LiquidLava
        } else {
            Self::Exact(base.to_string())
        }
    }
}

#[derive(Debug, Clone)]
struct MdlMeshInfo {
    mat_class: MaterialClass,
    #[allow(dead_code)]
    num_vertices: u32,
    vert_base: u32,
}

#[derive(Debug, Clone)]
struct VtxMeshData {
    /// Maps mesh-local VHV vertex index -> global VVD LOD0 vertex index
    vhv_to_vvd: Vec<u32>,
    /// Triangles in mesh-local VHV vertex index space
    tris: Vec<(u32, u32, u32)>,
}

#[derive(Debug, Clone)]
struct VvdVertex {
    pos: [f32; 3],
    norm: [f32; 3],
}

#[derive(Debug, Clone)]
struct LoadedModel {
    checksum: i32,
    meshes: Vec<MdlMeshInfo>,
    vtx_meshes: Vec<VtxMeshData>,
    vtx_lod_meshes: Vec<Vec<VtxMeshData>>,
    verts: Vec<VvdVertex>,
    local_min: [f32; 3],
    local_max: [f32; 3],
    has_non_excluded: bool,
}

const MAX_PAK_VHV_BYTES: usize = 256 * 1024 * 1024;
const MAX_VHV_LODS: usize = 8;

#[derive(Debug, Clone)]
struct VhvMeshHeader {
    num_vertexes: usize,
    offset: usize,
}

#[derive(Debug, Clone)]
struct ParsedVhv {
    lod0_meshes: Vec<VhvMeshHeader>,
    data: Vec<u8>,
}

#[derive(Debug, Clone, Copy)]
struct Aabb {
    min: [f32; 3],
    max: [f32; 3],
}

impl Aabb {
    fn expand(self, tol: f32) -> Self {
        Self {
            min: [self.min[0] - tol, self.min[1] - tol, self.min[2] - tol],
            max: [self.max[0] + tol, self.max[1] + tol, self.max[2] + tol],
        }
    }

    fn intersect(self, other: Self) -> Option<Self> {
        let min = [
            self.min[0].max(other.min[0]),
            self.min[1].max(other.min[1]),
            self.min[2].max(other.min[2]),
        ];
        let max = [
            self.max[0].min(other.max[0]),
            self.max[1].min(other.max[1]),
            self.max[2].min(other.max[2]),
        ];
        if min[0] <= max[0] && min[1] <= max[1] && min[2] <= max[2] {
            Some(Self { min, max })
        } else {
            None
        }
    }

    #[inline]
    fn contains(&self, p: [f32; 3]) -> bool {
        p[0] >= self.min[0]
            && p[0] <= self.max[0]
            && p[1] >= self.min[1]
            && p[1] <= self.max[1]
            && p[2] >= self.min[2]
            && p[2] <= self.max[2]
    }
}

type PakVhvEntries = (Vec<String>, HashMap<String, Vec<u8>>);

#[derive(Debug, Clone)]
struct BoundaryVertex {
    prop_idx: usize,
    layer: PropLayer,
    mat_class: MaterialClass,
    pos: [f32; 3],
    norm: [f32; 3],
    vhv_slot: usize,
    vhv_byte_ofs: usize,
    rgba_bgra: [u8; 4],
    applied_floor: [u8; 3],
    edge_dirs: Vec<[f32; 3]>,
}

struct UnionFind {
    parent: Vec<usize>,
    rank: Vec<u8>,
}

impl UnionFind {
    fn new(n: usize) -> Self {
        Self {
            parent: (0..n).collect(),
            rank: vec![0; n],
        }
    }

    fn find(&mut self, mut x: usize) -> usize {
        while self.parent[x] != x {
            self.parent[x] = self.parent[self.parent[x]];
            x = self.parent[x];
        }
        x
    }

    fn union(&mut self, a: usize, b: usize) {
        let ra = self.find(a);
        let rb = self.find(b);
        if ra == rb {
            return;
        }
        if self.rank[ra] < self.rank[rb] {
            self.parent[ra] = rb;
        } else if self.rank[ra] > self.rank[rb] {
            self.parent[rb] = ra;
        } else {
            self.parent[rb] = ra;
            self.rank[ra] = self.rank[ra].saturating_add(1);
        }
    }
}

struct TempFileGuard(Option<PathBuf>);

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self(Some(path))
    }

    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(ref p) = self.0 {
            let _ = std::fs::remove_file(p);
        }
    }
}

#[inline]
fn read_i32_le(data: &[u8], ofs: usize) -> Option<i32> {
    let end = ofs.checked_add(4)?;
    let bytes: [u8; 4] = data.get(ofs..end)?.try_into().ok()?;
    Some(i32::from_le_bytes(bytes))
}

#[inline]
fn read_u16_le(data: &[u8], ofs: usize) -> Option<u16> {
    let end = ofs.checked_add(2)?;
    let bytes: [u8; 2] = data.get(ofs..end)?.try_into().ok()?;
    Some(u16::from_le_bytes(bytes))
}

#[inline]
fn read_f32_le(data: &[u8], ofs: usize) -> Option<f32> {
    let end = ofs.checked_add(4)?;
    let bytes: [u8; 4] = data.get(ofs..end)?.try_into().ok()?;
    Some(f32::from_le_bytes(bytes))
}

#[inline]
fn read_cstr(data: &[u8], ofs: usize) -> Option<String> {
    let slice = data.get(ofs..)?;
    let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
    Some(String::from_utf8_lossy(&slice[..end]).into_owned())
}

#[inline]
fn check_cancel(cancel_flag: Option<&AtomicBool>) -> Result<(), String> {
    if cancel_flag.is_some_and(|f| f.load(Ordering::Relaxed)) {
        Err("Export cancelled by user.".to_string())
    } else {
        Ok(())
    }
}

#[inline]
fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn normalize3(v: [f32; 3]) -> Option<[f32; 3]> {
    let len_sq = dot3(v, v);
    if !len_sq.is_finite() || len_sq < 1e-8 {
        return None;
    }
    let inv = 1.0 / len_sq.sqrt();
    Some([v[0] * inv, v[1] * inv, v[2] * inv])
}

#[inline]
fn dist_sq3(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    dx * dx + dy * dy + dz * dz
}

/// Exact Source Engine AngleMatrix(pitch, yaw, roll) 3x3 rotation rows.
struct Mat3 {
    rows: [[f32; 3]; 3],
    is_identity: bool,
}

impl Mat3 {
    fn from_source_angles(angles: [f32; 3]) -> Self {
        let pitch = angles[0];
        let yaw = angles[1];
        let roll = angles[2];
        if pitch == 0.0 && yaw == 0.0 && roll == 0.0 {
            return Self {
                rows: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
                is_identity: true,
            };
        }
        let (sp, cp) = pitch.to_radians().sin_cos();
        let (sy, cy) = yaw.to_radians().sin_cos();
        let (sr, cr) = roll.to_radians().sin_cos();
        Self {
            rows: [
                [cp * cy, sr * sp * cy - cr * sy, cr * sp * cy + sr * sy],
                [cp * sy, sr * sp * sy + cr * cy, cr * sp * sy - sr * cy],
                [-sp, sr * cp, cr * cp],
            ],
            is_identity: false,
        }
    }

    #[inline]
    fn rotate(&self, v: [f32; 3]) -> [f32; 3] {
        if self.is_identity {
            return v;
        }
        [
            dot3(self.rows[0], v),
            dot3(self.rows[1], v),
            dot3(self.rows[2], v),
        ]
    }

    #[inline]
    fn transform_point(&self, p: [f32; 3], origin: [f32; 3]) -> [f32; 3] {
        let r = self.rotate(p);
        [r[0] + origin[0], r[1] + origin[1], r[2] + origin[2]]
    }
}

fn parse_bsp_lumps(data: &[u8]) -> Result<[LumpHeader; LUMP_COUNT], String> {
    if data.len() < BSP_HEADER_LEN || &data[0..4] != b"VBSP" {
        return Err("Invalid or truncated VBSP header".to_string());
    }
    let mut lumps = [LumpHeader {
        fileofs: 0,
        filelen: 0,
        version: 0,
        fourcc: [0; 4],
    }; LUMP_COUNT];
    for (i, lump) in lumps.iter_mut().enumerate() {
        let base = 8 + i * 16;
        let fileofs = read_i32_le(data, base).ok_or("Truncated lump header")?;
        let filelen = read_i32_le(data, base + 4).ok_or("Truncated lump header")?;
        let version = read_i32_le(data, base + 8).ok_or("Truncated lump header")?;
        let fourcc: [u8; 4] = data[base + 12..base + 16]
            .try_into()
            .map_err(|_| "Truncated lump fourcc")?;
        *lump = LumpHeader {
            fileofs,
            filelen,
            version,
            fourcc,
        };
    }
    Ok(lumps)
}

fn lump_range(lump: LumpHeader, total_len: usize) -> Option<(usize, usize)> {
    if lump.fileofs < 0 || lump.filelen < 0 {
        return None;
    }
    let start = lump.fileofs as usize;
    let len = lump.filelen as usize;
    let end = start.checked_add(len)?;
    if end > total_len {
        return None;
    }
    Some((start, end))
}

/// Sample the fraction of potentially visible clusters from up to 256 viewpoints.
/// Diagnostics must not reject maps that omit or compress VIS.
fn visibility_stats(bsp: &[u8], lump: LumpHeader) -> Option<(usize, f64)> {
    if lump.version != 0 || lump.fourcc != [0; 4] {
        return None;
    }
    let (start, end) = lump_range(lump, bsp.len())?;
    let vis = &bsp[start..end];
    let clusters = usize::try_from(read_i32_le(vis, 0)?).ok()?;
    // Bound the offset table and sampled work even on unreasonable headers.
    if !(1..=65_536).contains(&clusters) {
        return None;
    }
    // dvis_t contains two offsets per cluster, PVS then PAS. Shared rows
    // are legal. Bound each read by the next distinct offset of either type.
    let header = 4 + 8 * clusters;
    let table = vis.get(4..header)?;
    let mut bounds = Vec::with_capacity(2 * clusters + 1);
    for pair in table.as_chunks::<8>().0 {
        for field in [0, 4] {
            let raw = read_i32_le(pair, field)?;
            if field == 4 && raw == -1 {
                continue;
            }
            let offset = usize::try_from(raw).ok()?;
            if !(header..vis.len()).contains(&offset) {
                return None;
            }
            bounds.push(offset);
        }
    }
    bounds.push(vis.len());
    bounds.sort_unstable();
    bounds.dedup();

    let samples = clusters.min(256);
    let row_len = clusters.div_ceil(8);
    let last_mask = u8::MAX >> (row_len * 8 - clusters);
    let mut visible = 0usize;
    for i in 0..samples {
        let cluster = i * (clusters - 1) / (samples - 1).max(1);
        let begin = read_i32_le(table, cluster * 8)? as usize;
        let end = *bounds.get(bounds.binary_search(&begin).ok()? + 1)?;
        let mut row = vis.get(begin..end)?.iter();
        let mut remaining = row_len;
        while remaining != 0 {
            let byte = *row.next()?;
            if byte == 0 {
                let run = usize::from(*row.next()?);
                if run == 0 {
                    return None;
                }
                remaining = remaining.checked_sub(run)?;
            } else {
                remaining -= 1;
                let bits = if remaining == 0 { byte & last_mask } else { byte };
                visible += bits.count_ones() as usize;
            }
        }
    }
    Some((clusters, visible as f64 / (samples * clusters) as f64))
}

fn parse_static_props(data: &[u8], gl_lump: LumpHeader) -> Result<Vec<StaticPropEntry>, String> {
    let (gl_start, gl_end) =
        lump_range(gl_lump, data.len()).ok_or("Game lump out of BSP bounds")?;
    if gl_end - gl_start < 4 {
        return Err("Game lump too short".to_string());
    }
    let gl_count = read_i32_le(data, gl_start).ok_or("Truncated game lump count")?;
    if gl_count < 0 {
        return Err("Negative game lump count".to_string());
    }
    let gl_count = gl_count as usize;
    let dir_end = gl_start
        .checked_add(4)
        .and_then(|v| v.checked_add(gl_count.checked_mul(16)?))
        .ok_or("Game lump directory overflow")?;
    if dir_end > gl_end {
        return Err("Game lump directory exceeds lump bounds".to_string());
    }

    let mut sprp_entry: Option<(u16, u16, usize, usize)> = None;
    for i in 0..gl_count {
        let base = gl_start + 4 + i * 16;
        let id = read_i32_le(data, base).ok_or("Truncated game lump entry")? as u32;
        let flags = read_u16_le(data, base + 4).ok_or("Truncated game lump flags")?;
        let ver = read_u16_le(data, base + 6).ok_or("Truncated game lump version")?;
        let gofs = read_i32_le(data, base + 8).ok_or("Truncated game lump offset")?;
        let glen = read_i32_le(data, base + 12).ok_or("Truncated game lump length")?;
        if id == SPRP_ID {
            if gofs < 0 || glen < 0 {
                return Err("Negative sprp game lump offset/length".to_string());
            }
            let s = gofs as usize;
            let e = s
                .checked_add(glen as usize)
                .ok_or("sprp game lump bounds overflow")?;
            if e > data.len() {
                return Err("sprp game lump exceeds BSP file size".to_string());
            }
            sprp_entry = Some((flags, ver, s, e));
            break;
        }
    }

    let Some((flags, _ver, sprp_start, sprp_end)) = sprp_entry else {
        return Ok(Vec::new());
    };
    if (flags & 1) != 0 {
        return Err("Compressed sprp game lump is not supported".to_string());
    }

    let mut p = sprp_start;
    let dict_cnt = read_i32_le(data, p).ok_or("Truncated sprp dict count")?;
    if dict_cnt < 0 {
        return Err("Negative sprp dict count".to_string());
    }
    let dict_cnt = dict_cnt as usize;
    p = p.checked_add(4).ok_or("sprp overflow")?;
    let dict_bytes = dict_cnt.checked_mul(128).ok_or("sprp dict overflow")?;
    if dict_bytes > sprp_end.saturating_sub(p) {
        return Err("sprp dict exceeds bounds".to_string());
    }
    let mut dict_names = Vec::with_capacity(dict_cnt);
    for _ in 0..dict_cnt {
        let name_end = p.checked_add(128).ok_or("sprp dict overflow")?;
        if name_end > sprp_end {
            return Err("sprp dict exceeds bounds".to_string());
        }
        let raw = &data[p..name_end];
        let nul = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
        dict_names.push(String::from_utf8_lossy(&raw[..nul]).into_owned());
        p = name_end;
    }

    let leaf_cnt = read_i32_le(data, p).ok_or("Truncated sprp leaf count")?;
    if leaf_cnt < 0 {
        return Err("Negative sprp leaf count".to_string());
    }
    let leaf_bytes = (leaf_cnt as usize)
        .checked_mul(2)
        .ok_or("sprp leaf overflow")?;
    p = p
        .checked_add(4)
        .and_then(|v| v.checked_add(leaf_bytes))
        .ok_or("sprp leaf overflow")?;
    if p > sprp_end {
        return Err("sprp leaf array exceeds bounds".to_string());
    }

    let prop_cnt = read_i32_le(data, p).ok_or("Truncated sprp prop count")?;
    if prop_cnt < 0 {
        return Err("Negative sprp prop count".to_string());
    }
    let prop_cnt = prop_cnt as usize;
    p = p.checked_add(4).ok_or("sprp overflow")?;
    if prop_cnt == 0 {
        return Ok(Vec::new());
    }

    let rem = sprp_end
        .checked_sub(p)
        .ok_or("sprp prop array underflow")?;
    if rem % prop_cnt != 0 {
        return Err(format!(
            "sprp prop array size ({rem}) is not divisible by prop count ({prop_cnt})"
        ));
    }
    let stride = rem / prop_cnt;
    if stride < 56 {
        return Err(format!("Unsupported sprp static prop stride: {stride}"));
    }

    let mut props = Vec::with_capacity(prop_cnt);
    for prop_idx in 0..prop_cnt {
        let o = p + prop_idx * stride;
        let ox = read_f32_le(data, o).ok_or("Truncated prop origin x")?;
        let oy = read_f32_le(data, o + 4).ok_or("Truncated prop origin y")?;
        let oz = read_f32_le(data, o + 8).ok_or("Truncated prop origin z")?;
        let ap = read_f32_le(data, o + 12).ok_or("Truncated prop angle pitch")?;
        let ay = read_f32_le(data, o + 16).ok_or("Truncated prop angle yaw")?;
        let ar = read_f32_le(data, o + 20).ok_or("Truncated prop angle roll")?;
        let prop_type = read_u16_le(data, o + 24).ok_or("Truncated prop type")? as usize;
        let solid = *data.get(o + 30).ok_or("Truncated prop solid")?;
        let pflags = *data.get(o + 31).ok_or("Truncated prop flags")?;
        let model_rel = dict_names
            .get(prop_type)
            .ok_or_else(|| format!("prop {prop_idx} references out-of-range model dict index {prop_type}"))?
            .clone();
        let layer = PropLayer::classify(&model_rel);
        props.push(StaticPropEntry {
            prop_idx,
            model_rel,
            origin: [ox, oy, oz],
            angles: [ap, ay, ar],
            solid,
            flags: pflags,
            layer,
        });
    }
    Ok(props)
}

fn parse_mdl(mdl: &[u8]) -> Result<(i32, i32, Vec<MdlMeshInfo>), String> {
    if mdl.len() < 240 || &mdl[0..4] != b"IDST" {
        return Err("Invalid or truncated MDL header".to_string());
    }
    let version = read_i32_le(mdl, 4).ok_or("Truncated MDL version")?;
    if !(44..=49).contains(&version) {
        return Err(format!("Unsupported MDL version: {version}"));
    }
    let checksum = read_i32_le(mdl, 8).ok_or("Truncated MDL checksum")?;
    let num_tex = read_i32_le(mdl, 204).ok_or("Truncated MDL numtextures")?;
    let tex_idx = read_i32_le(mdl, 208).ok_or("Truncated MDL textureindex")?;
    let num_bp = read_i32_le(mdl, 232).ok_or("Truncated MDL numbodyparts")?;
    let bp_idx = read_i32_le(mdl, 236).ok_or("Truncated MDL bodypartindex")?;
    if num_tex < 0 || tex_idx < 0 || num_bp < 0 || bp_idx < 0 {
        return Err("Negative MDL table count/offset".to_string());
    }

    let num_tex_usize = num_tex as usize;
    let tex_table_bytes = num_tex_usize.checked_mul(64).ok_or("MDL texture overflow")?;
    let tex_table_end = (tex_idx as usize)
        .checked_add(tex_table_bytes)
        .ok_or("MDL texture overflow")?;
    if tex_table_end > mdl.len() {
        return Err("MDL texture table out of bounds".to_string());
    }
    let bp_table_bytes = (num_bp as usize)
        .checked_mul(16)
        .ok_or("MDL bodypart overflow")?;
    let bp_table_end = (bp_idx as usize)
        .checked_add(bp_table_bytes)
        .ok_or("MDL bodypart overflow")?;
    if bp_table_end > mdl.len() {
        return Err("MDL bodypart table out of bounds".to_string());
    }

    let mut tex_classes = Vec::with_capacity(num_tex_usize);
    for i in 0..num_tex_usize {
        let tofs = (tex_idx as usize)
            .checked_add(i.checked_mul(64).ok_or("MDL texture overflow")?)
            .ok_or("MDL texture overflow")?;
        let name_ofs = read_i32_le(mdl, tofs).ok_or("Truncated MDL texture name offset")?;
        let npos = (tofs as i64)
            .checked_add(name_ofs as i64)
            .ok_or("MDL texture name offset overflow")?;
        if npos < 0 || npos as usize >= mdl.len() {
            return Err("MDL texture name offset out of range".to_string());
        }
        let name = read_cstr(mdl, npos as usize).ok_or("Truncated MDL texture name")?;
        tex_classes.push(MaterialClass::classify(&name));
    }

    let mut meshes = Vec::new();
    for bpi in 0..(num_bp as usize) {
        let bp_ofs = (bp_idx as usize)
            .checked_add(bpi.checked_mul(16).ok_or("MDL bodypart overflow")?)
            .ok_or("MDL bodypart overflow")?;
        let num_models = read_i32_le(mdl, bp_ofs + 4).ok_or("Truncated MDL nummodels")?;
        let model_idx = read_i32_le(mdl, bp_ofs + 12).ok_or("Truncated MDL modelindex")?;
        if num_models < 0 {
            return Err("Negative MDL nummodels".to_string());
        }
        for mi in 0..(num_models as usize) {
            let m_ofs_i64 = (bp_ofs as i64)
                .checked_add(model_idx as i64)
                .and_then(|v| v.checked_add((mi as i64) * 148))
                .ok_or("MDL model offset overflow")?;
            if m_ofs_i64 < 0 {
                return Err("Negative MDL model offset".to_string());
            }
            let m_ofs = m_ofs_i64 as usize;
            if m_ofs + 88 > mdl.len() {
                return Err("MDL model header out of bounds".to_string());
            }
            let num_meshes = read_i32_le(mdl, m_ofs + 72).ok_or("Truncated MDL nummeshes")?;
            let mesh_idx = read_i32_le(mdl, m_ofs + 76).ok_or("Truncated MDL meshindex")?;
            let m_vert_idx = read_i32_le(mdl, m_ofs + 84).ok_or("Truncated MDL vertexindex")?;
            if num_meshes < 0 || m_vert_idx < 0 {
                return Err("Negative MDL mesh count or vertexindex".to_string());
            }
            let m_vert_base = (m_vert_idx as u32) / 48;
            for msi in 0..(num_meshes as usize) {
                let ms_ofs_i64 = (m_ofs as i64)
                    .checked_add(mesh_idx as i64)
                    .and_then(|v| v.checked_add((msi as i64) * 116))
                    .ok_or("MDL mesh offset overflow")?;
                if ms_ofs_i64 < 0 {
                    return Err("Negative MDL mesh offset".to_string());
                }
                let ms_ofs = ms_ofs_i64 as usize;
                let mat_idx = read_i32_le(mdl, ms_ofs).ok_or("Truncated MDL mesh material")?;
                let ms_num_verts =
                    read_i32_le(mdl, ms_ofs + 8).ok_or("Truncated MDL mesh numvertices")?;
                let ms_vert_ofs =
                    read_i32_le(mdl, ms_ofs + 12).ok_or("Truncated MDL mesh vertexoffset")?;
                if mat_idx < 0 || ms_num_verts < 0 || ms_vert_ofs < 0 {
                    return Err("Invalid MDL mesh field".to_string());
                }
                let mat_class = tex_classes
                    .get(mat_idx as usize)
                    .cloned()
                    .ok_or("MDL mesh material index out of range")?;
                meshes.push(MdlMeshInfo {
                    mat_class,
                    num_vertices: ms_num_verts as u32,
                    vert_base: m_vert_base
                        .checked_add(ms_vert_ofs as u32)
                        .ok_or("MDL mesh vertex base overflow")?,
                });
            }
        }
    }
    Ok((version, checksum, meshes))
}

fn parse_vvd(vvd: &[u8], expected_checksum: i32) -> Result<Vec<VvdVertex>, String> {
    if vvd.len() < 64 || &vvd[0..4] != b"IDSV" {
        return Err("Invalid or truncated VVD header".to_string());
    }
    let version = read_i32_le(vvd, 4).ok_or("Truncated VVD version")?;
    if version != 4 {
        return Err(format!("Unsupported VVD version: {version}"));
    }
    let checksum = read_i32_le(vvd, 8).ok_or("Truncated VVD checksum")?;
    if checksum != expected_checksum {
        return Err("VVD checksum mismatch against MDL".to_string());
    }
    let num_lods = read_i32_le(vvd, 12).ok_or("Truncated VVD numLODs")?;
    if !(1..=(MAX_VHV_LODS as i32)).contains(&num_lods) {
        return Err(format!("Unsupported VVD numLODs: {num_lods}"));
    }
    let lod0_verts = read_i32_le(vvd, 16).ok_or("Truncated VVD numLODVertexes[0]")?;
    let num_fixups = read_i32_le(vvd, 48).ok_or("Truncated VVD numFixups")?;
    let fixup_start = read_i32_le(vvd, 52).ok_or("Truncated VVD fixupTableStart")?;
    let vert_start = read_i32_le(vvd, 56).ok_or("Truncated VVD vertexDataStart")?;
    if lod0_verts < 0 || num_fixups < 0 || fixup_start < 0 || vert_start < 0 {
        return Err("Negative VVD header field".to_string());
    }
    let vert_start = vert_start as usize;
    if vert_start > vvd.len() {
        return Err("VVD vertexDataStart out of bounds".to_string());
    }
    let max_verts_in_file = (vvd.len() - vert_start) / 48;

    let read_vert = |idx: usize| -> Result<VvdVertex, String> {
        let ofs = vert_start
            .checked_add(idx.checked_mul(48).ok_or("VVD vertex offset overflow")?)
            .ok_or("VVD vertex offset overflow")?;
        if ofs.checked_add(48).is_none_or(|e| e > vvd.len()) {
            return Err("VVD vertex out of bounds".to_string());
        }
        Ok(VvdVertex {
            pos: [
                read_f32_le(vvd, ofs + 16).ok_or("Truncated VVD pos.x")?,
                read_f32_le(vvd, ofs + 20).ok_or("Truncated VVD pos.y")?,
                read_f32_le(vvd, ofs + 24).ok_or("Truncated VVD pos.z")?,
            ],
            norm: [
                read_f32_le(vvd, ofs + 28).ok_or("Truncated VVD norm.x")?,
                read_f32_le(vvd, ofs + 32).ok_or("Truncated VVD norm.y")?,
                read_f32_le(vvd, ofs + 36).ok_or("Truncated VVD norm.z")?,
            ],
        })
    };

    if num_fixups == 0 {
        let count = lod0_verts as usize;
        if count > max_verts_in_file {
            return Err("VVD vertex count exceeds file size".to_string());
        }
        let mut verts = Vec::with_capacity(count);
        for i in 0..count {
            verts.push(read_vert(i)?);
        }
        Ok(verts)
    } else {
        let fixup_start = fixup_start as usize;
        let fixup_bytes = (num_fixups as usize)
            .checked_mul(12)
            .ok_or("VVD fixup table overflow")?;
        if fixup_start
            .checked_add(fixup_bytes)
            .is_none_or(|e| e > vvd.len())
        {
            return Err("VVD fixup table out of bounds".to_string());
        }
        let mut total_fixup_verts = 0usize;
        for f in 0..(num_fixups as usize) {
            let fofs = fixup_start + f * 12;
            let lod = read_i32_le(vvd, fofs).ok_or("Truncated VVD fixup lod")?;
            let src_vid = read_i32_le(vvd, fofs + 4).ok_or("Truncated VVD fixup srcVertexID")?;
            let num_v = read_i32_le(vvd, fofs + 8).ok_or("Truncated VVD fixup numVertexes")?;
            if src_vid < 0 || num_v < 0 {
                return Err("Negative VVD fixup field".to_string());
            }
            if (src_vid as usize)
                .checked_add(num_v as usize)
                .is_none_or(|e| e > max_verts_in_file)
            {
                return Err("VVD fixup source vertex range out of bounds".to_string());
            }
            if lod >= 0 {
                total_fixup_verts = total_fixup_verts
                    .checked_add(num_v as usize)
                    .ok_or("VVD fixup total vertex overflow")?;
            }
        }
        if total_fixup_verts > max_verts_in_file.saturating_mul(2).max(lod0_verts as usize) {
            return Err("VVD fixup expanded vertex count exceeds sane limit".to_string());
        }
        let mut verts = Vec::with_capacity(total_fixup_verts.min(max_verts_in_file));
        for f in 0..(num_fixups as usize) {
            let fofs = fixup_start + f * 12;
            let lod = read_i32_le(vvd, fofs).ok_or("Truncated VVD fixup lod")?;
            let src_vid = read_i32_le(vvd, fofs + 4).ok_or("Truncated VVD fixup srcVertexID")?;
            let num_v = read_i32_le(vvd, fofs + 8).ok_or("Truncated VVD fixup numVertexes")?;
            if lod >= 0 {
                for i in 0..(num_v as usize) {
                    let vid = (src_vid as usize)
                        .checked_add(i)
                        .ok_or("VVD fixup vertex index overflow")?;
                    verts.push(read_vert(vid)?);
                }
            }
        }
        Ok(verts)
    }
}

fn parse_vtx_all_lods(
    vtx: &[u8],
    mdl_version: i32,
    expected_checksum: i32,
    mdl_meshes: &[MdlMeshInfo],
) -> Result<(Vec<VtxMeshData>, Vec<Vec<VtxMeshData>>), String> {
    if vtx.len() < 36 {
        return Err("Invalid or truncated VTX header".to_string());
    }
    let version = read_i32_le(vtx, 0).ok_or("Truncated VTX version")?;
    if version != 7 {
        return Err(format!("Unsupported VTX version: {version}"));
    }
    let checksum = read_i32_le(vtx, 16).ok_or("Truncated VTX checksum")?;
    if checksum != expected_checksum {
        return Err("VTX checksum mismatch against MDL".to_string());
    }
    let num_bp = read_i32_le(vtx, 28).ok_or("Truncated VTX numBodyParts")?;
    let bp_ofs = read_i32_le(vtx, 32).ok_or("Truncated VTX bodyPartOffset")?;
    if num_bp < 0 || bp_ofs < 0 {
        return Err("Negative VTX bodypart header".to_string());
    }
    let bp_table_end = (bp_ofs as usize)
        .checked_add((num_bp as usize).checked_mul(8).ok_or("VTX bodypart overflow")?)
        .ok_or("VTX bodypart overflow")?;
    if bp_table_end > vtx.len() {
        return Err("VTX bodypart table out of bounds".to_string());
    }

    let sg_stride = if mdl_version >= 49 { 33usize } else { 25usize };
    let strip_stride = if mdl_version >= 49 { 35usize } else { 27usize };

    let mut lod_meshes: Vec<Vec<VtxMeshData>> = Vec::new();
    let mut mdl_mesh_cursor = 0usize;

    for bpi in 0..(num_bp as usize) {
        let bo = (bp_ofs as usize) + bpi * 8;
        let num_models = read_i32_le(vtx, bo).ok_or("Truncated VTX numModels")?;
        let m_ofs = read_i32_le(vtx, bo + 4).ok_or("Truncated VTX modelOffset")?;
        if num_models < 0 || m_ofs < 0 {
            return Err("Invalid VTX model table".to_string());
        }
        for mi in 0..(num_models as usize) {
            let mo = bo
                .checked_add(m_ofs as usize)
                .and_then(|v| v.checked_add(mi.checked_mul(8)?))
                .ok_or("VTX model overflow")?;
            let num_lods = read_i32_le(vtx, mo).ok_or("Truncated VTX numLODs")?;
            let l_ofs = read_i32_le(vtx, mo + 4).ok_or("Truncated VTX lodOffset")?;
            if num_lods <= 0 || num_lods > MAX_VHV_LODS as i32 || l_ofs < 0 {
                return Err(format!("VTX model has invalid numLODs ({num_lods})"));
            }
            let model_mdl_start = mdl_mesh_cursor;
            let mut model_lod0_count = 0usize;
            for lod_idx in 0..(num_lods as usize) {
                let lo = mo
                    .checked_add(l_ofs as usize)
                    .and_then(|v| v.checked_add(lod_idx.checked_mul(12)?))
                    .ok_or("VTX LOD overflow")?;
                let num_meshes = read_i32_le(vtx, lo).ok_or("Truncated VTX numMeshes")?;
                let ms_ofs = read_i32_le(vtx, lo + 4).ok_or("Truncated VTX meshOffset")?;
                if num_meshes < 0 || ms_ofs < 0 {
                    return Err("Invalid VTX mesh table".to_string());
                }
                if lod_meshes.len() <= lod_idx {
                    lod_meshes.resize_with(lod_idx + 1, Vec::new);
                }
                if lod_idx == 0 {
                    model_lod0_count = num_meshes as usize;
                }
                for msi in 0..(num_meshes as usize) {
                    let vert_base = if lod_idx == 0 {
                        let mdl_mesh = mdl_meshes
                            .get(mdl_mesh_cursor)
                            .ok_or("VTX mesh count exceeds MDL mesh count")?;
                        mdl_mesh_cursor += 1;
                        mdl_mesh.vert_base
                    } else {
                        mdl_meshes
                            .get(model_mdl_start + msi.min(model_lod0_count.saturating_sub(1)))
                            .map(|m| m.vert_base)
                            .unwrap_or(0)
                    };

                    let mso = lo
                        .checked_add(ms_ofs as usize)
                        .and_then(|v| v.checked_add(msi.checked_mul(9)?))
                        .ok_or("VTX mesh overflow")?;
                    let num_sg = read_i32_le(vtx, mso).ok_or("Truncated VTX numStripGroups")?;
                    let sg_ofs =
                        read_i32_le(vtx, mso + 4).ok_or("Truncated VTX stripGroupOffset")?;
                    if num_sg < 0 || sg_ofs < 0 {
                        return Err("Invalid VTX strip group table".to_string());
                    }

                    let mut vhv_to_vvd = Vec::new();
                    let mut tris = Vec::new();

                    for sgi in 0..(num_sg as usize) {
                        let sgo = mso
                            .checked_add(sg_ofs as usize)
                            .and_then(|v| v.checked_add(sgi.checked_mul(sg_stride)?))
                            .ok_or("VTX strip group overflow")?;
                        let sg_num_verts =
                            read_i32_le(vtx, sgo).ok_or("Truncated VTX stripGroup numVerts")?;
                        let sg_vert_ofs =
                            read_i32_le(vtx, sgo + 4).ok_or("Truncated VTX stripGroup vertOffset")?;
                        let sg_num_indices =
                            read_i32_le(vtx, sgo + 8).ok_or("Truncated VTX stripGroup numIndices")?;
                        let sg_idx_ofs = read_i32_le(vtx, sgo + 12)
                            .ok_or("Truncated VTX stripGroup indexOffset")?;
                        let sg_num_strips =
                            read_i32_le(vtx, sgo + 16).ok_or("Truncated VTX stripGroup numStrips")?;
                        let sg_strip_ofs = read_i32_le(vtx, sgo + 20)
                            .ok_or("Truncated VTX stripGroup stripOffset")?;
                        if sg_num_verts < 0
                            || sg_vert_ofs < 0
                            || sg_num_indices < 0
                            || sg_idx_ofs < 0
                            || sg_num_strips < 0
                            || sg_strip_ofs < 0
                        {
                            return Err("Negative VTX strip group field".to_string());
                        }

                        let sg_vert_base = vhv_to_vvd.len() as u32;
                        let v_base = sgo
                            .checked_add(sg_vert_ofs as usize)
                            .ok_or("VTX vertex array overflow")?;
                        let v_end = v_base
                            .checked_add(
                                (sg_num_verts as usize)
                                    .checked_mul(9)
                                    .ok_or("VTX vertex overflow")?,
                            )
                            .ok_or("VTX vertex overflow")?;
                        if v_end > vtx.len() {
                            return Err("VTX vertex array out of bounds".to_string());
                        }
                        if lod_idx == 0 {
                            vhv_to_vvd.reserve(sg_num_verts as usize);
                        }
                        for vi in 0..(sg_num_verts as usize) {
                            let vo = v_base + vi * 9;
                            let orig_id =
                                read_u16_le(vtx, vo + 4).ok_or("Truncated VTX origMeshVertID")?;
                            vhv_to_vvd.push(vert_base.saturating_add(orig_id as u32));
                        }

                        if lod_idx == 0 {
                            let idx_base = sgo
                                .checked_add(sg_idx_ofs as usize)
                                .ok_or("VTX index array overflow")?;
                            let strip_base = sgo
                                .checked_add(sg_strip_ofs as usize)
                                .ok_or("VTX strip array overflow")?;
                            for si in 0..(sg_num_strips as usize) {
                                let so = strip_base
                                    .checked_add(
                                        si.checked_mul(strip_stride).ok_or("VTX strip overflow")?,
                                    )
                                    .ok_or("VTX strip overflow")?;
                                let s_num_idx =
                                    read_i32_le(vtx, so).ok_or("Truncated VTX strip numIndices")?;
                                let s_idx_ofs = read_i32_le(vtx, so + 4)
                                    .ok_or("Truncated VTX strip indexOffset")?;
                                let s_flags =
                                    *vtx.get(so + 18).ok_or("Truncated VTX strip flags")?;
                                if s_num_idx < 0 || s_idx_ofs < 0 {
                                    return Err("Negative VTX strip field".to_string());
                                }
                                let s_num_idx = s_num_idx as usize;
                                let s_idx_ofs = s_idx_ofs as usize;
                                if s_idx_ofs
                                    .checked_add(s_num_idx)
                                    .is_none_or(|e| e > sg_num_indices as usize)
                                {
                                    return Err("VTX strip index range out of bounds".to_string());
                                }
                                let read_sg_idx = |k: usize| -> Result<u32, String> {
                                    let pos = idx_base
                                        .checked_add(
                                            (s_idx_ofs + k)
                                                .checked_mul(2)
                                                .ok_or("VTX idx ovf")?,
                                        )
                                        .ok_or("VTX idx ovf")?;
                                    let local =
                                        read_u16_le(vtx, pos).ok_or("Truncated VTX index")?;
                                    if local as usize >= sg_num_verts as usize {
                                        return Err(
                                            "VTX strip vertex index out of bounds".to_string()
                                        );
                                    }
                                    Ok(sg_vert_base + local as u32)
                                };
                                if (s_flags & STRIP_IS_TRILIST) != 0 {
                                    let mut k = 0usize;
                                    while k + 2 < s_num_idx {
                                        let a = read_sg_idx(k)?;
                                        let b = read_sg_idx(k + 1)?;
                                        let c = read_sg_idx(k + 2)?;
                                        if a != b && b != c && a != c {
                                            tris.push((a, b, c));
                                        }
                                        k += 3;
                                    }
                                } else if (s_flags & STRIP_IS_TRISTRIP) != 0 && s_num_idx >= 3 {
                                    for k in 0..(s_num_idx - 2) {
                                        let (a, b, c) = if (k & 1) == 0 {
                                            (
                                                read_sg_idx(k)?,
                                                read_sg_idx(k + 1)?,
                                                read_sg_idx(k + 2)?,
                                            )
                                        } else {
                                            (
                                                read_sg_idx(k + 1)?,
                                                read_sg_idx(k)?,
                                                read_sg_idx(k + 2)?,
                                            )
                                        };
                                        if a != b && b != c && a != c {
                                            tris.push((a, b, c));
                                        }
                                    }
                                }
                            }
                        }
                    }

                    lod_meshes[lod_idx].push(VtxMeshData { vhv_to_vvd, tris });
                }
            }
        }
    }

    if mdl_mesh_cursor != mdl_meshes.len() {
        return Err(format!(
            "VTX/MDL mesh count mismatch ({mdl_mesh_cursor} vs {})",
            mdl_meshes.len()
        ));
    }
    let lod0 = lod_meshes.first().cloned().unwrap_or_default();
    Ok((lod0, lod_meshes))
}

fn load_model_geometry_with_bytes(mdl_path: &Path) -> Result<(LoadedModel, u64), String> {
    let vvd_path = mdl_path.with_extension("vvd");
    let vtx_path = mdl_path.with_extension("dx90.vtx");
    let mdl_bytes = std::fs::read(mdl_path)
        .map_err(|e| format!("Failed reading {}: {e}", mdl_path.display()))?;
    let vvd_bytes = std::fs::read(&vvd_path)
        .map_err(|e| format!("Failed reading {}: {e}", vvd_path.display()))?;
    let vtx_bytes = std::fs::read(&vtx_path)
        .map_err(|e| format!("Failed reading {}: {e}", vtx_path.display()))?;
    let total_bytes = (mdl_bytes.len() + vvd_bytes.len() + vtx_bytes.len()) as u64;

    let (mdl_ver, checksum, meshes) = parse_mdl(&mdl_bytes)?;
    let verts = parse_vvd(&vvd_bytes, checksum)?;
    let (vtx_meshes, vtx_lod_meshes) = parse_vtx_all_lods(&vtx_bytes, mdl_ver, checksum, &meshes)?;

    let mut local_min = [f32::INFINITY; 3];
    let mut local_max = [f32::NEG_INFINITY; 3];
    let mut has_non_excluded = false;

    for (mesh, vtx_m) in meshes.iter().zip(vtx_meshes.iter()) {
        if mesh.mat_class == MaterialClass::Excluded {
            continue;
        }
        for &vid in &vtx_m.vhv_to_vvd {
            let v = verts
                .get(vid as usize)
                .ok_or("VTX vertex references out-of-range VVD vertex")?;
            for a in 0..3 {
                local_min[a] = local_min[a].min(v.pos[a]);
                local_max[a] = local_max[a].max(v.pos[a]);
            }
            has_non_excluded = true;
        }
    }

    Ok((
        LoadedModel {
            checksum,
            meshes,
            vtx_meshes,
            vtx_lod_meshes,
            verts,
            local_min,
            local_max,
            has_non_excluded,
        },
        total_bytes,
    ))
}

fn parse_vhv_all_lods(
    data: &[u8],
    expected_checksum: Option<i32>,
) -> Result<BTreeMap<usize, Vec<VhvMeshHeader>>, String> {
    if data.len() < 40 {
        return Err("Truncated VHV header".to_string());
    }
    let version = read_i32_le(data, 0).ok_or("Truncated VHV version")?;
    if version != 2 {
        return Err(format!("Unsupported VHV version: {version}"));
    }
    let checksum = read_i32_le(data, 4).ok_or("Truncated VHV checksum")?;
    if let Some(exp) = expected_checksum {
        if checksum != exp {
            return Err(format!("VHV checksum mismatch ({checksum:#x} vs {exp:#x})"));
        }
    }
    let vflags = read_i32_le(data, 8).ok_or("Truncated VHV vertexFlags")?;
    let vsize = read_i32_le(data, 12).ok_or("Truncated VHV vertexSize")?;
    let vcount = read_i32_le(data, 16).ok_or("Truncated VHV vertexCount")?;
    let num_meshes = read_i32_le(data, 20).ok_or("Truncated VHV numMeshes")?;
    if vflags != 4 || vsize != 4 {
        return Err(format!(
            "Unsupported VHV vertex format (flags={vflags}, size={vsize})"
        ));
    }
    if vcount < 0 || num_meshes < 0 {
        return Err("Negative VHV counts".to_string());
    }
    let num_meshes = num_meshes as usize;
    let headers_end = 40usize
        .checked_add(num_meshes.checked_mul(28).ok_or("VHV header overflow")?)
        .ok_or("VHV header overflow")?;
    if headers_end > data.len() {
        return Err("VHV mesh headers exceed file length".to_string());
    }

    let mut by_lod: BTreeMap<usize, Vec<VhvMeshHeader>> = BTreeMap::new();
    let mut all_ranges: Vec<(usize, usize)> = Vec::with_capacity(num_meshes);
    let mut total_mesh_verts = 0usize;
    for i in 0..num_meshes {
        let hofs = 40 + i * 28;
        let lod = read_i32_le(data, hofs).ok_or("Truncated VHV mesh lod")?;
        let mvc = read_i32_le(data, hofs + 4).ok_or("Truncated VHV mesh vertexCount")?;
        let mofs = read_i32_le(data, hofs + 8).ok_or("Truncated VHV mesh offset")?;
        if lod < 0 || lod >= MAX_VHV_LODS as i32 {
            return Err(format!("Invalid VHV mesh LOD index: {lod}"));
        }
        if mvc < 0 || mofs < 0 {
            return Err("Negative VHV mesh header field".to_string());
        }
        let mvc = mvc as usize;
        let mofs = mofs as usize;
        total_mesh_verts = total_mesh_verts
            .checked_add(mvc)
            .ok_or("VHV total mesh vertex count overflow")?;
        if mvc > 0 {
            let end = mofs
                .checked_add(mvc.checked_mul(4).ok_or("VHV data overflow")?)
                .ok_or("VHV data overflow")?;
            if mofs < headers_end || end > data.len() {
                return Err("VHV mesh data range out of bounds".to_string());
            }
            all_ranges.push((mofs, end));
        }
        by_lod.entry(lod as usize).or_default().push(VhvMeshHeader {
            num_vertexes: mvc,
            offset: mofs,
        });
    }
    all_ranges.sort_unstable();
    for pair in all_ranges.windows(2) {
        if pair[0].1 > pair[1].0 {
            return Err(format!(
                "VHV mesh data ranges overlap ({}..{} and {}..{})",
                pair[0].0, pair[0].1, pair[1].0, pair[1].1
            ));
        }
    }
    if total_mesh_verts != vcount as usize {
        return Err(format!(
            "VHV header vertexCount ({vcount}) != sum of mesh vertex counts ({total_mesh_verts})"
        ));
    }

    Ok(by_lod)
}

fn parse_vhv_ref(data: &[u8], expected_checksum: Option<i32>) -> Result<Vec<VhvMeshHeader>, String> {
    let mut by_lod = parse_vhv_all_lods(data, expected_checksum)?;
    Ok(by_lod.remove(&0).unwrap_or_default())
}

fn validate_vhv_against_model(data: &[u8], model: &LoadedModel) -> Result<(), String> {
    let by_lod = parse_vhv_all_lods(data, Some(model.checksum))?;
    let lod0_meshes = by_lod
        .get(&0)
        .ok_or("VHV is missing LOD0 mesh entries")?;
    if lod0_meshes.len() != model.meshes.len() {
        return Err(format!(
            "LOD0 mesh count mismatch ({} vs {})",
            lod0_meshes.len(),
            model.meshes.len()
        ));
    }
    for (i, (vhv_m, vtx_m)) in lod0_meshes.iter().zip(model.vtx_meshes.iter()).enumerate() {
        if vhv_m.num_vertexes != vtx_m.vhv_to_vvd.len() {
            return Err(format!(
                "LOD0 mesh {i} vertex count mismatch ({} vs {})",
                vhv_m.num_vertexes,
                vtx_m.vhv_to_vvd.len()
            ));
        }
    }
    for (&lod_idx, vhv_lod) in &by_lod {
        if lod_idx == 0 {
            continue;
        }
        let Some(vtx_lod) = model.vtx_lod_meshes.get(lod_idx) else {
            return Err(format!(
                "VHV contains LOD{lod_idx} meshes but model VTX has only {} LOD(s)",
                model.vtx_lod_meshes.len()
            ));
        };
        if vhv_lod.len() != vtx_lod.len() {
            return Err(format!(
                "LOD{lod_idx} mesh count mismatch ({} vs {})",
                vhv_lod.len(),
                vtx_lod.len()
            ));
        }
        for (i, (vhv_m, vtx_m)) in vhv_lod.iter().zip(vtx_lod.iter()).enumerate() {
            if vhv_m.num_vertexes != vtx_m.vhv_to_vvd.len() {
                return Err(format!(
                    "LOD{lod_idx} mesh {i} vertex count mismatch ({} vs {})",
                    vhv_m.num_vertexes,
                    vtx_m.vhv_to_vvd.len()
                ));
            }
        }
    }
    Ok(())
}

fn parse_vhv(data: Vec<u8>, expected_checksum: Option<i32>) -> Result<ParsedVhv, String> {
    let lod0_meshes = parse_vhv_ref(&data, expected_checksum)?;
    Ok(ParsedVhv { lod0_meshes, data })
}

fn compute_world_aabb(local_min: [f32; 3], local_max: [f32; 3], mat: &Mat3, origin: [f32; 3]) -> Aabb {
    let mut wmin = [f32::INFINITY; 3];
    let mut wmax = [f32::NEG_INFINITY; 3];
    for ix in 0..2 {
        let x = if ix == 0 { local_min[0] } else { local_max[0] };
        for iy in 0..2 {
            let y = if iy == 0 { local_min[1] } else { local_max[1] };
            for iz in 0..2 {
                let z = if iz == 0 { local_min[2] } else { local_max[2] };
                let p = mat.transform_point([x, y, z], origin);
                for a in 0..3 {
                    wmin[a] = wmin[a].min(p[a]);
                    wmax[a] = wmax[a].max(p[a]);
                }
            }
        }
    }
    Aabb {
        min: wmin,
        max: wmax,
    }
}

#[inline]
fn srgb_to_linear(v: u8) -> f64 {
    (v as f64 / 255.0).powf(GAMMA)
}

#[inline]
fn linear_to_srgb(v: f64) -> u8 {
    (v.clamp(0.0, 1.0).powf(INV_GAMMA) * 255.0)
        .round()
        .clamp(0.0, 255.0) as u8
}

#[inline]
fn cell_coord(p: [f32; 3]) -> (i32, i32, i32) {
    (
        (p[0] as f64 / CELL_SIZE as f64).floor() as i32,
        (p[1] as f64 / CELL_SIZE as f64).floor() as i32,
        (p[2] as f64 / CELL_SIZE as f64).floor() as i32,
    )
}

#[inline]
fn max_channel_diff_rgb(items: &[&BoundaryVertex]) -> u8 {
    let mut min_r = 255u8;
    let mut max_r = 0u8;
    let mut min_g = 255u8;
    let mut max_g = 0u8;
    let mut min_b = 255u8;
    let mut max_b = 0u8;
    for v in items {
        let [b, g, r, _] = v.rgba_bgra;
        min_r = min_r.min(r);
        max_r = max_r.max(r);
        min_g = min_g.min(g);
        max_g = max_g.max(g);
        min_b = min_b.min(b);
        max_b = max_b.max(b);
    }
    (max_r - min_r).max(max_g - min_g).max(max_b - min_b)
}

fn push_unique_dir(dirs: &mut Vec<[f32; 3]>, d: [f32; 3]) {
    if dirs.iter().any(|&e| dot3(e, d) >= 0.9999) {
        return;
    }
    dirs.push(d);
}

fn extract_pak_vhv_entries(pak_bytes: &[u8]) -> Result<PakVhvEntries, String> {
    let mut archive = ZipArchive::new(Cursor::new(pak_bytes))
        .map_err(|e| format!("Failed opening BSP pakfile ZIP: {e}"))?;
    let mut names = Vec::with_capacity(archive.len().min(65536));
    let mut vhvs = HashMap::new();
    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| format!("Failed reading pakfile entry {i}: {e}"))?;
        let name = entry.name().to_string();
        names.push(name.clone());
        if name.to_ascii_lowercase().ends_with(".vhv") {
            if entry.size() > MAX_PAK_VHV_BYTES as u64 {
                return Err(format!(
                    "VHV entry {name} exceeds safe size limit ({} bytes)",
                    entry.size()
                ));
            }
            let cap = (entry.size() as usize).min(64 * 1024 * 1024);
            let mut buf = Vec::with_capacity(cap);
            entry
                .by_ref()
                .take(MAX_PAK_VHV_BYTES as u64 + 1)
                .read_to_end(&mut buf)
                .map_err(|e| format!("Failed reading {name} from pakfile: {e}"))?;
            if buf.len() > MAX_PAK_VHV_BYTES {
                return Err(format!("VHV entry {name} decompressed beyond safe limit"));
            }
            vhvs.insert(name, buf);
        }
    }
    Ok((names, vhvs))
}

/// Optional per-vertex lighting context enabling an adaptive shadow floor
/// driven by the hybrid Minecraft `(SkyLight, BlockLight)` grid and `ao_strength`.
#[derive(Clone, Copy)]
pub struct VertexLightContext<'a> {
    pub light_grid: &'a crate::mesher::lighting::HybridLightGrid,
    pub ao_strength: f32,
}

/// Computes an adaptive BGRA lower bound for opaque terrain vertices.
/// - Deep cave (`sky == 0 && block == 0`): scales smoothly with `ao_strength`
///   (`0.0 -> [16, 15, 14]`, `1.0 -> [12, 11, 10]`, `2.0 -> [8, 7, 6]`).
/// - Block-lit (`block > 0`): warms smoothly toward `[16, 20, 24]`.
/// - Sky-lit (`sky > 0`): cool floor interpolating toward `[24, 21, 18]`.
///
/// Always returns per-channel max of sky and block floors so bright lights stay untouched.
#[inline]
pub fn adaptive_bgra_shadow_floor(sky: u8, block: u8, ao_strength: f32) -> [u8; 3] {
    let ao = ao_strength.clamp(0.0, 2.0);
    let deep = [
        (16.0 - 4.0 * ao).round().clamp(4.0, 20.0),
        (15.0 - 4.0 * ao).round().clamp(4.0, 19.0),
        (14.0 - 4.0 * ao).round().clamp(4.0, 18.0),
    ];
    let lerp = |a: f32, b: f32, t: f32| a + (b - a) * t;
    let t_blk = (f32::from(block.min(15)) / 15.0).clamp(0.0, 1.0);
    let t_sky = (f32::from(sky.min(15)) / 15.0).clamp(0.0, 1.0);
    let blk_floor = [
        lerp(deep[0], 16.0, t_blk),
        lerp(deep[1], 20.0, t_blk),
        lerp(deep[2], 24.0, t_blk),
    ];
    let sky_floor = [
        lerp(deep[0], 24.0, t_sky),
        lerp(deep[1], 21.0, t_sky),
        lerp(deep[2], 18.0, t_sky),
    ];
    [
        blk_floor[0].max(sky_floor[0]).round().clamp(0.0, 255.0) as u8,
        blk_floor[1].max(sky_floor[1]).round().clamp(0.0, 255.0) as u8,
        blk_floor[2].max(sky_floor[2]).round().clamp(0.0, 255.0) as u8,
    ]
}

/// Picks the axis (X, Y, or Z) with maximum center variance and runs Sweep-and-Prune.
/// Returns overlapping `(min_idx, max_idx, intersection)` pairs sorted deterministically.
fn find_overlapping_aabb_pairs_sap(
    items: &[(usize, Aabb)],
    cancel_flag: Option<&AtomicBool>,
) -> Result<Vec<(usize, usize, Aabb)>, String> {
    if items.len() < 2 {
        return Ok(Vec::new());
    }
    let inv_n = 1.0 / items.len() as f64;
    let mut means = [0.0f64; 3];
    for &(_, b) in items {
        for a in 0..3 {
            means[a] += 0.5 * (f64::from(b.min[a]) + f64::from(b.max[a])) * inv_n;
        }
    }
    let mut vars = [0.0f64; 3];
    for &(_, b) in items {
        for a in 0..3 {
            let d = 0.5 * (f64::from(b.min[a]) + f64::from(b.max[a])) - means[a];
            vars[a] += d * d;
        }
    }
    let axis = if vars[1] > vars[0] && vars[1] >= vars[2] {
        1
    } else if vars[2] > vars[0] && vars[2] > vars[1] {
        2
    } else {
        0
    };

    let mut sorted = items.to_vec();
    sorted.sort_unstable_by(|a, b| {
        a.1.min[axis]
            .total_cmp(&b.1.min[axis])
            .then_with(|| a.0.cmp(&b.0))
    });

    let mut out = Vec::new();
    for a in 0..sorted.len() {
        check_cancel(cancel_flag)?;
        let (ia, ba) = sorted[a];
        for &(ib, bb) in &sorted[(a + 1)..] {
            if bb.min[axis] > ba.max[axis] {
                break;
            }
            if let Some(inter) = ba.intersect(bb) {
                let (lo, hi) = if ia < ib { (ia, ib) } else { (ib, ia) };
                out.push((lo, hi, inter));
            }
        }
    }
    out.sort_unstable_by_key(|&(lo, hi, _)| (lo, hi));
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn stitch_pass(
    pass_name: &'static str,
    minecraft_shadows: bool,
    light_ctx: Option<VertexLightContext<'_>>,
    vhv_prefix: &str,
    props: &[StaticPropEntry],
    model_cache: &HashMap<String, Arc<LoadedModel>>,
    vhv_map: &mut HashMap<String, Vec<u8>>,
    modified_vhvs: &mut HashSet<String>,
    warnings: &mut Vec<String>,
    cancel_flag: Option<&AtomicBool>,
) -> Result<Option<LightingStitchPassStats>, String> {
    let mut active_props: Vec<(&StaticPropEntry, String, Mat3, Aabb)> = Vec::new();
    for prop in props {
        if prop.layer == PropLayer::CollisionOnly {
            continue;
        }
        let vhv_name = format!("{}{}.vhv", vhv_prefix, prop.prop_idx);
        if !vhv_map.contains_key(&vhv_name) {
            continue;
        }
        let Some(model) = model_cache.get(&prop.model_rel) else {
            continue;
        };
        if !model.has_non_excluded {
            continue;
        }
        let mat = Mat3::from_source_angles(prop.angles);
        let aabb = compute_world_aabb(model.local_min, model.local_max, &mat, prop.origin);
        active_props.push((prop, vhv_name, mat, aabb));
    }

    if active_props.is_empty() {
        return Ok(None);
    }

    let mut stats = LightingStitchPassStats {
        pass_name,
        models_checked: active_props.len(),
        ..Default::default()
    };

    // 1. Find pairwise overlapping AABBs within the same PropLayer using multi-axis Sweep-and-Prune.
    let mut overlap_boxes: Vec<Vec<Aabb>> = vec![Vec::new(); active_props.len()];
    let mut by_layer: BTreeMap<PropLayer, Vec<(usize, Aabb)>> = BTreeMap::new();
    for (i, ap) in active_props.iter().enumerate() {
        by_layer
            .entry(ap.0.layer)
            .or_default()
            .push((i, ap.3.expand(POS_TOL)));
    }
    for items in by_layer.into_values() {
        for (ia, ib, inter) in find_overlapping_aabb_pairs_sap(&items, cancel_flag)? {
            overlap_boxes[ia].push(inter);
            overlap_boxes[ib].push(inter);
        }
    }

    // 2. Parse only VHVs that overlap another prop, and extract boundary vertices + outgoing edge dirs.
    let mut parsed_vhvs: Vec<(String, ParsedVhv)> = Vec::new();
    let mut skipped_vhvs: Vec<(String, Vec<u8>)> = Vec::new();
    let mut boundary_verts: Vec<BoundaryVertex> = Vec::new();

    for (ai, (prop, vhv_name, mat, _)) in active_props.iter().enumerate() {
        check_cancel(cancel_flag)?;
        if overlap_boxes[ai].is_empty() && !minecraft_shadows {
            continue;
        }
        let model = &model_cache[&prop.model_rel];
        let Some(raw) = vhv_map.remove(vhv_name) else {
            continue;
        };
        let mut parsed = match parse_vhv(raw, Some(model.checksum)) {
            Ok(p) => p,
            Err(e) => {
                warnings.push(format!(
                    "[{pass_name}] Skipping {vhv_name} ({}): {e}",
                    prop.model_rel
                ));
                continue;
            }
        };
        if parsed.lod0_meshes.len() != model.meshes.len() {
            warnings.push(format!(
                "[{pass_name}] Skipping {vhv_name} ({}): LOD0 mesh count mismatch ({} vs {})",
                prop.model_rel,
                parsed.lod0_meshes.len(),
                model.meshes.len()
            ));
            skipped_vhvs.push((vhv_name.clone(), parsed.data));
            continue;
        }
        let mut mesh_mismatch = false;
        for (vhv_m, vtx_m) in parsed.lod0_meshes.iter().zip(model.vtx_meshes.iter()) {
            if vhv_m.num_vertexes != vtx_m.vhv_to_vvd.len() {
                warnings.push(format!(
                    "[{pass_name}] Skipping {vhv_name} ({}): vertex count mismatch ({} vs {})",
                    prop.model_rel,
                    vhv_m.num_vertexes,
                    vtx_m.vhv_to_vvd.len()
                ));
                mesh_mismatch = true;
                break;
            }
        }
        if mesh_mismatch {
            skipped_vhvs.push((vhv_name.clone(), parsed.data));
            continue;
        }

        let vhv_slot = parsed_vhvs.len();
        let boxes = &overlap_boxes[ai];
        for ((mdl_m, vtx_m), vhv_m) in model
            .meshes
            .iter()
            .zip(model.vtx_meshes.iter())
            .zip(parsed.lod0_meshes.iter())
        {
            if mdl_m.mat_class == MaterialClass::Excluded || vhv_m.num_vertexes == 0 {
                continue;
            }
            // VRAD can leave prop vertices black even with world -ambient.
            // Keep dark stone readable without changing bright channels or alpha.
            // Apply the same lower bound before seam matching on every chunk, and record
            // per-vertex applied floors so stitched averages stay strictly idempotent.
            let mut local_floors: Vec<[u8; 3]> = vec![[0, 0, 0]; vhv_m.num_vertexes];
            if minecraft_shadows && mdl_m.mat_class == MaterialClass::OpaqueTerrain {
                let end = vhv_m.offset + vhv_m.num_vertexes * 4;
                let mut changed = false;
                if let Some(ctx) = light_ctx {
                    for (vi, bgra) in parsed.data[vhv_m.offset..end]
                        .as_chunks_mut::<4>()
                        .0
                        .iter_mut()
                        .enumerate()
                    {
                        let vvd_idx = vtx_m.vhv_to_vvd[vi] as usize;
                        let wpos = mat.transform_point(model.verts[vvd_idx].pos, prop.origin);
                        let wnorm = mat.rotate(model.verts[vvd_idx].norm);
                        let (sky, blk) = ctx.light_grid.sample_source_pos(wpos, wnorm);
                        let floor = adaptive_bgra_shadow_floor(sky, blk, ctx.ao_strength);
                        local_floors[vi] = floor;
                        for (channel, f) in bgra[..3].iter_mut().zip(floor) {
                            if *channel < f {
                                *channel = f;
                                changed = true;
                            }
                        }
                    }
                } else {
                    for (vi, bgra) in parsed.data[vhv_m.offset..end]
                        .as_chunks_mut::<4>()
                        .0
                        .iter_mut()
                        .enumerate()
                    {
                        let floor = [20, 18, 16];
                        local_floors[vi] = floor;
                        for (channel, f) in bgra[..3].iter_mut().zip(floor) {
                            if *channel < f {
                                *channel = f;
                                changed = true;
                            }
                        }
                    }
                }
                if changed {
                    modified_vhvs.insert(vhv_name.clone());
                }
            }
            if boxes.is_empty() {
                continue;
            }
            let n = vhv_m.num_vertexes;
            let mut local_to_bv: Vec<usize> = vec![usize::MAX; n];
            let mut any_boundary = false;

            for (k, &vvd_idx) in vtx_m.vhv_to_vvd.iter().enumerate() {
                let v = &model.verts[vvd_idx as usize];
                let wpos = mat.transform_point(v.pos, prop.origin);
                if boxes.iter().any(|b| b.contains(wpos)) {
                    let Some(wnorm) = normalize3(mat.rotate(v.norm)) else {
                        continue;
                    };
                    let bofs = vhv_m.offset + k * 4;
                    let rgba = [
                        parsed.data[bofs],
                        parsed.data[bofs + 1],
                        parsed.data[bofs + 2],
                        parsed.data[bofs + 3],
                    ];
                    let bv_idx = boundary_verts.len();
                    boundary_verts.push(BoundaryVertex {
                        prop_idx: prop.prop_idx,
                        layer: prop.layer,
                        mat_class: mdl_m.mat_class.clone(),
                        pos: wpos,
                        norm: wnorm,
                        vhv_slot,
                        vhv_byte_ofs: bofs,
                        rgba_bgra: rgba,
                        applied_floor: local_floors[k],
                        edge_dirs: Vec::new(),
                    });
                    local_to_bv[k] = bv_idx;
                    any_boundary = true;
                }
            }

            if any_boundary {
                for &(a, b, c) in &vtx_m.tris {
                    let corners = [a as usize, b as usize, c as usize];
                    for ci in 0..3 {
                        let u = corners[ci];
                        let bv_idx = local_to_bv[u];
                        if bv_idx == usize::MAX {
                            continue;
                        }
                        let pu = model.verts[vtx_m.vhv_to_vvd[u] as usize].pos;
                        for off in [1usize, 2usize] {
                            let v = corners[(ci + off) % 3];
                            let pv = model.verts[vtx_m.vhv_to_vvd[v] as usize].pos;
                            let d_local = [pv[0] - pu[0], pv[1] - pu[1], pv[2] - pu[2]];
                            let d_world = mat.rotate(d_local);
                            if let Some(dir) = normalize3(d_world) {
                                push_unique_dir(&mut boundary_verts[bv_idx].edge_dirs, dir);
                            }
                        }
                    }
                }
            }
        }
        parsed_vhvs.push((vhv_name.clone(), parsed));
    }

    for (name, raw) in skipped_vhvs {
        vhv_map.insert(name, raw);
    }

    stats.boundary_vertices = boundary_verts.len();
    if boundary_verts.is_empty() {
        for (vhv_name, pvhv) in parsed_vhvs {
            stats.vhv_files_modified += usize::from(modified_vhvs.contains(&vhv_name));
            vhv_map.insert(vhv_name, pvhv.data);
        }
        return Ok(Some(stats));
    }

    // 3. Spatial hash clustering with Union-Find.
    let mut grid: HashMap<(i32, i32, i32), Vec<usize>> = HashMap::new();
    for (idx, bv) in boundary_verts.iter().enumerate() {
        grid.entry(cell_coord(bv.pos)).or_default().push(idx);
    }

    let mut uf = UnionFind::new(boundary_verts.len());
    let tol_sq = POS_TOL * POS_TOL;
    for (&(cx, cy, cz), cell_items) in &grid {
        for dx in -1..=1 {
            for dy in -1..=1 {
                for dz in -1..=1 {
                    let nkey = (cx + dx, cy + dy, cz + dz);
                    let Some(neigh) = grid.get(&nkey) else {
                        continue;
                    };
                    for &a in cell_items {
                        let pa = boundary_verts[a].pos;
                        for &b in neigh {
                            if b <= a {
                                continue;
                            }
                            if dist_sq3(pa, boundary_verts[b].pos) <= tol_sq {
                                uf.union(a, b);
                            }
                        }
                    }
                }
            }
        }
    }

    let mut clusters_map: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for idx in 0..boundary_verts.len() {
        clusters_map.entry(uf.find(idx)).or_default().push(idx);
    }

    // 4. Filter compatible groups (PropLayer + MaterialClass + normal + shared edge continuity)
    // and average colors deterministically in linear RGB space.
    let mut sum_diff_before: u64 = 0;
    let mut sum_diff_after: u64 = 0;

    for cluster_indices in clusters_map.into_values() {
        check_cancel(cancel_flag)?;
        let mut unique_props_in_cluster: HashSet<usize> = HashSet::new();
        for &idx in &cluster_indices {
            unique_props_in_cluster.insert(boundary_verts[idx].prop_idx);
        }
        if unique_props_in_cluster.len() < 2 {
            continue;
        }

        // Partition by (PropLayer, MaterialClass)
        let mut by_lm: BTreeMap<(PropLayer, MaterialClass), Vec<usize>> = BTreeMap::new();
        for &idx in &cluster_indices {
            let bv = &boundary_verts[idx];
            by_lm
                .entry((bv.layer, bv.mat_class.clone()))
                .or_default()
                .push(idx);
        }

        let mut merged_any_cross_prop = false;
        let has_layer_mat_split = by_lm.len() > 1;
        let mut has_normal_split = false;
        let mut has_no_shared_edge = false;
        let mut has_separating_wall = false;
        let mut cluster_has_unmerged_incompatible = has_layer_mat_split;

        // Collect opaque perpendicular wall normals present in this spatial cluster.
        let mut cluster_wall_normals: Vec<[f32; 3]> = Vec::new();
        for &idx in &cluster_indices {
            let bv = &boundary_verts[idx];
            if bv.mat_class == MaterialClass::OpaqueTerrain {
                push_unique_dir(&mut cluster_wall_normals, bv.norm);
            }
        }

        for (_lm, lm_indices) in by_lm {
            // Order-independent normal grouping via Union-Find (dot >= NORMAL_DOT_MIN).
            let mut n_uf = UnionFind::new(lm_indices.len());
            for i in 0..lm_indices.len() {
                let ni = boundary_verts[lm_indices[i]].norm;
                for j in (i + 1)..lm_indices.len() {
                    let nj = boundary_verts[lm_indices[j]].norm;
                    if dot3(ni, nj) >= NORMAL_DOT_MIN {
                        n_uf.union(i, j);
                    }
                }
            }
            let mut ng_map: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
            for (i, &vi) in lm_indices.iter().enumerate() {
                ng_map.entry(n_uf.find(i)).or_default().push(vi);
            }
            let normal_groups: Vec<Vec<usize>> = ng_map.into_values().collect();
            if normal_groups.len() > 1 {
                has_normal_split = true;
                cluster_has_unmerged_incompatible = true;
            }

            for ng_indices in normal_groups {
                // Collect outgoing edge directions per participating prop_idx.
                let mut prop_to_verts: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
                let mut prop_to_dirs: BTreeMap<usize, Vec<[f32; 3]>> = BTreeMap::new();
                for &idx in &ng_indices {
                    let bv = &boundary_verts[idx];
                    prop_to_verts.entry(bv.prop_idx).or_default().push(idx);
                    let dirs = prop_to_dirs.entry(bv.prop_idx).or_default();
                    for &d in &bv.edge_dirs {
                        push_unique_dir(dirs, d);
                    }
                }
                if prop_to_verts.len() < 2 {
                    continue;
                }

                // Connected components of props sharing at least one collinear outgoing edge direction
                // and NOT separated by a perpendicular opaque wall barrier.
                let prop_ids: Vec<usize> = prop_to_verts.keys().copied().collect();
                let group_norm = boundary_verts[ng_indices[0]].norm;
                let mut p_uf = UnionFind::new(prop_ids.len());
                for i in 0..prop_ids.len() {
                    let di = &prop_to_dirs[&prop_ids[i]];
                    for j in (i + 1)..prop_ids.len() {
                        let dj = &prop_to_dirs[&prop_ids[j]];
                        let shares_edge = di
                            .iter()
                            .any(|&a| dj.iter().any(|&b| dot3(a, b) >= EDGE_DIR_DOT_MIN));
                        if !shares_edge {
                            continue;
                        }
                        if is_separated_by_wall_barrier(
                            group_norm,
                            &cluster_wall_normals,
                            di,
                            dj,
                        ) {
                            has_separating_wall = true;
                            cluster_has_unmerged_incompatible = true;
                            continue;
                        }
                        p_uf.union(i, j);
                    }
                }

                let mut comp_map: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
                for (i, &pid) in prop_ids.iter().enumerate() {
                    comp_map.entry(p_uf.find(i)).or_default().push(pid);
                }
                if comp_map.len() > 1 {
                    has_no_shared_edge = true;
                    cluster_has_unmerged_incompatible = true;
                }

                for mut comp_props in comp_map.into_values() {
                    if comp_props.len() < 2 {
                        continue;
                    }
                    comp_props.sort_unstable();
                    merged_any_cross_prop = true;

                    let mut group_verts: Vec<&BoundaryVertex> = Vec::new();
                    let mut group_indices: Vec<usize> = Vec::new();
                    let mut group_max_floor = [0u8; 3];
                    for &pid in &comp_props {
                        for &vi in &prop_to_verts[&pid] {
                            let bv = &boundary_verts[vi];
                            for c in 0..3 {
                                group_max_floor[c] = group_max_floor[c].max(bv.applied_floor[c]);
                            }
                            group_verts.push(bv);
                            group_indices.push(vi);
                        }
                    }

                    let diff_before = max_channel_diff_rgb(&group_verts);
                    stats.matched_groups += 1;
                    sum_diff_before += diff_before as u64;
                    stats.max_rgb_before = stats.max_rgb_before.max(diff_before);
                    if diff_before > 0 {
                        stats.mismatched_groups_before += 1;
                    }

                    // Short-circuit if every vertex already matches (strictly idempotent, zero drift).
                    let first_bgra = group_verts[0].rgba_bgra;
                    if group_verts.iter().all(|v| v.rgba_bgra == first_bgra) {
                        continue;
                    }

                    // Order-independent per-prop mean in linear RGB space (sorted by value before sum).
                    let mut prop_samples: Vec<[f64; 4]> = Vec::with_capacity(comp_props.len());
                    let mut any_non_opaque_a = false;

                    for &pid in &comp_props {
                        let vis = &prop_to_verts[&pid];
                        let mut vert_vals: Vec<[f64; 4]> = Vec::with_capacity(vis.len());
                        for &vi in vis {
                            let [b, g, r, a] = boundary_verts[vi].rgba_bgra;
                            if a != 255 {
                                any_non_opaque_a = true;
                            }
                            vert_vals.push([
                                srgb_to_linear(b),
                                srgb_to_linear(g),
                                srgb_to_linear(r),
                                a as f64,
                            ]);
                        }
                        vert_vals.sort_by(|x, y| {
                            x[0].total_cmp(&y[0])
                                .then_with(|| x[1].total_cmp(&y[1]))
                                .then_with(|| x[2].total_cmp(&y[2]))
                                .then_with(|| x[3].total_cmp(&y[3]))
                        });
                        let n = vert_vals.len() as f64;
                        let mut sum = [0.0f64; 4];
                        for v in vert_vals {
                            for c in 0..4 {
                                sum[c] += v[c];
                            }
                        }
                        prop_samples.push([sum[0] / n, sum[1] / n, sum[2] / n, sum[3] / n]);
                    }
                    prop_samples.sort_by(|x, y| {
                        x[0].total_cmp(&y[0])
                            .then_with(|| x[1].total_cmp(&y[1]))
                            .then_with(|| x[2].total_cmp(&y[2]))
                            .then_with(|| x[3].total_cmp(&y[3]))
                    });
                    let pcnt = prop_samples.len() as f64;
                    let mut acc = [0.0f64; 4];
                    for s in prop_samples {
                        for c in 0..4 {
                            acc[c] += s[c];
                        }
                    }

                    let mut out_bgra = [
                        linear_to_srgb(acc[0] / pcnt),
                        linear_to_srgb(acc[1] / pcnt),
                        linear_to_srgb(acc[2] / pcnt),
                        if any_non_opaque_a {
                            (acc[3] / pcnt).round().clamp(0.0, 255.0) as u8
                        } else {
                            255
                        },
                    ];
                    // Enforce group-max applied shadow floor so repeat runs never re-clamp or drift.
                    for c in 0..3 {
                        out_bgra[c] = out_bgra[c].max(group_max_floor[c]);
                    }

                    let mut changed = false;
                    for &vi in &group_indices {
                        let bv = &mut boundary_verts[vi];
                        if bv.rgba_bgra != out_bgra {
                            bv.rgba_bgra = out_bgra;
                            changed = true;
                            let (vhv_name, pvhv) = &mut parsed_vhvs[bv.vhv_slot];
                            pvhv.data[bv.vhv_byte_ofs..bv.vhv_byte_ofs + 4]
                                .copy_from_slice(&out_bgra);
                            modified_vhvs.insert(vhv_name.clone());
                        }
                    }

                    let group_verts_after: Vec<&BoundaryVertex> =
                        group_indices.iter().map(|&vi| &boundary_verts[vi]).collect();
                    let diff_after = max_channel_diff_rgb(&group_verts_after);
                    sum_diff_after += diff_after as u64;
                    stats.max_rgb_after = stats.max_rgb_after.max(diff_after);
                    if changed {
                        stats.fixed_groups += 1;
                    }
                }
            }
        }

        if cluster_has_unmerged_incompatible || !merged_any_cross_prop {
            stats.skipped_incompatible_groups += 1;
            let mut reasons_hit = 0usize;
            if has_layer_mat_split {
                stats.skip_reasons.diff_layer_or_material += 1;
                reasons_hit += 1;
            }
            if has_normal_split {
                stats.skip_reasons.diff_normal += 1;
                reasons_hit += 1;
            }
            if has_no_shared_edge {
                stats.skip_reasons.no_shared_edge += 1;
                reasons_hit += 1;
            }
            if has_separating_wall {
                stats.skip_reasons.separating_wall += 1;
                reasons_hit += 1;
            }
            if reasons_hit > 1 {
                stats.skip_reasons.multi_reason_clusters += 1;
            }
        }
    }

    // 4b. Guarded, idempotent T-junction stitching: snap unmatched boundary vertices lying strictly
    // inside a compatible neighbor prop's boundary edge to the edge's linear-RGB interpolation.
    // Edge endpoints are never modified here, so repeat runs are guaranteed 100% idempotent.
    let mut stitch_edges: Vec<AuditEdge> = Vec::new();
    for (ai, (prop, vhv_name, mat, _)) in active_props.iter().enumerate() {
        if overlap_boxes[ai].is_empty() {
            continue;
        }
        let Some((_, pvhv)) = parsed_vhvs.iter().find(|(n, _)| n == vhv_name) else {
            continue;
        };
        let model = &model_cache[&prop.model_rel];
        for ((mdl_m, vtx_m), vhv_m) in model
            .meshes
            .iter()
            .zip(model.vtx_meshes.iter())
            .zip(pvhv.lod0_meshes.iter())
        {
            if mdl_m.mat_class == MaterialClass::Excluded || vhv_m.num_vertexes == 0 {
                continue;
            }
            collect_boundary_edges_for_overlap(
                prop.prop_idx,
                prop.layer,
                &mdl_m.mat_class,
                vtx_m,
                model,
                mat,
                prop.origin,
                &pvhv.data,
                vhv_m,
                &overlap_boxes[ai],
                &mut stitch_edges,
            );
        }
    }
    if !stitch_edges.is_empty() {
        let mut egrid: HashMap<(i32, i32, i32), Vec<usize>> = HashMap::new();
        for (ei, e) in stitch_edges.iter().enumerate() {
            let emin = [
                e.a[0].min(e.b[0]) - POS_TOL,
                e.a[1].min(e.b[1]) - POS_TOL,
                e.a[2].min(e.b[2]) - POS_TOL,
            ];
            let emax = [
                e.a[0].max(e.b[0]) + POS_TOL,
                e.a[1].max(e.b[1]) + POS_TOL,
                e.a[2].max(e.b[2]) + POS_TOL,
            ];
            let c0 = edge_cell_coord(emin);
            let c1 = edge_cell_coord(emax);
            let span = (c1.0 - c0.0).max(c1.1 - c0.1).max(c1.2 - c0.2);
            if span <= 512 {
                for gx in c0.0..=c1.0 {
                    for gy in c0.1..=c1.1 {
                        for gz in c0.2..=c1.2 {
                            egrid.entry((gx, gy, gz)).or_default().push(ei);
                        }
                    }
                }
            }
        }
        // Build quick set of boundary_verts that already share a vertex across props.
        let mut has_vertex_partner = vec![false; boundary_verts.len()];
        for (&(cx, cy, cz), cell_items) in &grid {
            for dx in -1..=1 {
                for dy in -1..=1 {
                    for dz in -1..=1 {
                        let Some(neigh) = grid.get(&(cx + dx, cy + dy, cz + dz)) else {
                            continue;
                        };
                        for &a in cell_items {
                            let va = &boundary_verts[a];
                            for &b in neigh {
                                if b == a {
                                    continue;
                                }
                                let vb = &boundary_verts[b];
                                if va.prop_idx != vb.prop_idx
                                    && va.layer == vb.layer
                                    && va.mat_class == vb.mat_class
                                    && dist_sq3(va.pos, vb.pos) <= tol_sq
                                    && dot3(va.norm, vb.norm) >= NORMAL_DOT_MIN
                                {
                                    has_vertex_partner[a] = true;
                                    break;
                                }
                            }
                            if has_vertex_partner[a] {
                                break;
                            }
                        }
                    }
                }
            }
        }
        for vi in 0..boundary_verts.len() {
            if has_vertex_partner[vi] {
                continue;
            }
            let c = edge_cell_coord(boundary_verts[vi].pos);
            let Some(cands) = egrid.get(&c) else {
                continue;
            };
            let v = &boundary_verts[vi];
            let mut best: Option<(f64, usize, [u8; 4])> = None;
            for &ei in cands {
                let e = &stitch_edges[ei];
                if e.prop_idx == v.prop_idx || e.layer != v.layer || e.mat_class != v.mat_class {
                    continue;
                }
                if dot3(v.norm, e.norm) < NORMAL_DOT_MIN {
                    continue;
                }
                if !v.edge_dirs.iter().any(|&d| dot3(d, e.dir).abs() >= EDGE_DIR_DOT_MIN) {
                    continue;
                }
                let Some((t, perp_dist)) = point_to_segment_t(v.pos, e.a, e.b) else {
                    continue;
                };
                if perp_dist <= POS_TOL as f64 && best.is_none_or(|(bd, _, _)| perp_dist < bd) {
                    let interp = lerp_bgra_linear(e.col_a, e.col_b, t);
                    best = Some((perp_dist, ei, interp));
                }
            }
            if let Some((_, ei, mut target_bgra)) = best {
                let e = &stitch_edges[ei];
                let edge_span = rgb_channel_max_delta(bgra_to_rgb(e.col_a), bgra_to_rgb(e.col_b));
                let cur_rgb = bgra_to_rgb(boundary_verts[vi].rgba_bgra);
                let d_a = rgb_channel_max_delta(cur_rgb, bgra_to_rgb(e.col_a));
                let d_b = rgb_channel_max_delta(cur_rgb, bgra_to_rgb(e.col_b));
                // Preserve sharp shadow cliffs when vertex intentionally sits on the dark/bright side.
                if edge_span > 64 && d_a.min(d_b) <= 4 {
                    continue;
                }
                for c in 0..3 {
                    target_bgra[c] = target_bgra[c].max(boundary_verts[vi].applied_floor[c]);
                }
                if boundary_verts[vi].rgba_bgra != target_bgra {
                    let bv = &mut boundary_verts[vi];
                    bv.rgba_bgra = target_bgra;
                    let (vhv_name, pvhv) = &mut parsed_vhvs[bv.vhv_slot];
                    pvhv.data[bv.vhv_byte_ofs..bv.vhv_byte_ofs + 4]
                        .copy_from_slice(&target_bgra);
                    modified_vhvs.insert(vhv_name.clone());
                    stats.t_junctions_fixed += 1;
                }
            }
        }
    }

    if stats.matched_groups > 0 {
        stats.avg_rgb_before = sum_diff_before as f64 / stats.matched_groups as f64;
        stats.avg_rgb_after = sum_diff_after as f64 / stats.matched_groups as f64;
    }

    let mut pass_vhv_mod = 0usize;
    for (vhv_name, pvhv) in parsed_vhvs {
        if modified_vhvs.contains(&vhv_name) {
            pass_vhv_mod += 1;
        }
        vhv_map.insert(vhv_name, pvhv.data);
    }
    stats.vhv_files_modified = pass_vhv_mod;

    Ok(Some(stats))
}

fn rebuild_pakfile_zip(
    old_pak: &[u8],
    entry_order: &[String],
    modified_vhvs: &HashSet<String>,
    vhv_map: &HashMap<String, Vec<u8>>,
) -> Result<Vec<u8>, String> {
    let mut old_zip = ZipArchive::new(Cursor::new(old_pak))
        .map_err(|e| format!("Failed reopening pakfile ZIP: {e}"))?;
    let mut out_buf = Vec::with_capacity(old_pak.len());
    {
        let mut writer = ZipWriter::new(Cursor::new(&mut out_buf));
        for name in entry_order {
            if modified_vhvs.contains(name) {
                let bytes = vhv_map
                    .get(name)
                    .ok_or_else(|| format!("Missing patched VHV bytes for {name}"))?;
                let opts =
                    SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
                writer
                    .start_file(name, opts)
                    .map_err(|e| format!("Failed starting ZIP entry {name}: {e}"))?;
                writer
                    .write_all(bytes)
                    .map_err(|e| format!("Failed writing ZIP entry {name}: {e}"))?;
            } else {
                let entry = old_zip
                    .by_name(name)
                    .map_err(|e| format!("Failed reading unmodified entry {name}: {e}"))?;
                writer
                    .raw_copy_file(entry)
                    .map_err(|e| format!("Failed copying ZIP entry {name}: {e}"))?;
            }
        }
        writer
            .finish()
            .map_err(|e| format!("Failed finalizing pakfile ZIP: {e}"))?;
    }
    Ok(out_buf)
}

fn splice_pakfile_lump(
    bsp: &mut Vec<u8>,
    lumps: &[LumpHeader; LUMP_COUNT],
    new_pak: &[u8],
) -> Result<(), String> {
    let pk = lumps[LUMP_PAKFILE];
    let (old_ofs, old_end) =
        lump_range(pk, bsp.len()).ok_or("Pakfile lump out of bounds during splice")?;
    let old_len = old_end - old_ofs;

    let pak_is_last = lumps
        .iter()
        .enumerate()
        .filter(|(idx, l)| *idx != LUMP_PAKFILE && l.filelen > 0)
        .all(|(_, l)| (l.fileofs as usize).saturating_add(l.filelen as usize) <= old_ofs);

    let (new_ofs, new_len) = if pak_is_last {
        bsp.truncate(old_ofs);
        bsp.extend_from_slice(new_pak);
        (old_ofs, new_pak.len())
    } else if new_pak.len() <= old_len {
        bsp[old_ofs..old_ofs + new_pak.len()].copy_from_slice(new_pak);
        (old_ofs, new_pak.len())
    } else {
        let pad = (4 - (bsp.len() % 4)) % 4;
        bsp.resize(bsp.len() + pad, 0);
        let ofs = bsp.len();
        bsp.extend_from_slice(new_pak);
        (ofs, new_pak.len())
    };

    let new_ofs_i32 = i32::try_from(new_ofs).map_err(|_| "BSP pakfile offset exceeds i32")?;
    let new_len_i32 = i32::try_from(new_len).map_err(|_| "BSP pakfile length exceeds i32")?;
    let hdr_base = 8 + LUMP_PAKFILE * 16;
    bsp[hdr_base..hdr_base + 4].copy_from_slice(&new_ofs_i32.to_le_bytes());
    bsp[hdr_base + 4..hdr_base + 8].copy_from_slice(&new_len_i32.to_le_bytes());
    Ok(())
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn verify_written_bsp(
    tmp_path: &Path,
    orig_lump_hashes: &[u64; LUMP_COUNT],
    orig_lumps: &[LumpHeader; LUMP_COUNT],
    expected_entries: &[String],
    modified_vhvs: &HashSet<String>,
) -> Result<(), String> {
    let written = std::fs::read(tmp_path)
        .map_err(|e| format!("Failed reading temp BSP for verification: {e}"))?;
    let new_lumps = parse_bsp_lumps(&written)?;

    for i in 0..LUMP_COUNT {
        let nl = new_lumps[i];
        if nl.filelen > 0 {
            let (ns, ne) = lump_range(nl, written.len())
                .ok_or_else(|| format!("Written BSP lump {i} is out of bounds"))?;
            if i != LUMP_PAKFILE {
                let ol = orig_lumps[i];
                if nl.fileofs != ol.fileofs || nl.filelen != ol.filelen {
                    return Err(format!("Written BSP lump {i} header changed unexpectedly"));
                }
                if fnv1a_64(&written[ns..ne]) != orig_lump_hashes[i] {
                    return Err(format!("Written BSP lump {i} contents altered unexpectedly"));
                }
            }
        }
    }

    let (pk_s, pk_e) = lump_range(new_lumps[LUMP_PAKFILE], written.len())
        .ok_or("Written BSP pakfile out of bounds")?;
    let mut zip = ZipArchive::new(Cursor::new(&written[pk_s..pk_e]))
        .map_err(|e| format!("Written BSP pakfile ZIP failed to open: {e}"))?;
    if zip.len() != expected_entries.len() {
        return Err(format!(
            "Written BSP pakfile entry count mismatch ({} vs {})",
            zip.len(),
            expected_entries.len()
        ));
    }
    let mut buf = Vec::new();
    for (idx, expected_name) in expected_entries.iter().enumerate() {
        let mut entry = zip
            .by_index(idx)
            .map_err(|e| format!("Failed reading verified ZIP entry {idx}: {e}"))?;
        if entry.name() != expected_name {
            return Err(format!(
                "Written BSP pakfile entry order mismatch at {idx}: {} vs {}",
                entry.name(),
                expected_name
            ));
        }
        buf.clear();
        entry
            .read_to_end(&mut buf)
            .map_err(|e| format!("ZIP CRC/read check failed for {expected_name}: {e}"))?;
        if modified_vhvs.contains(expected_name) {
            parse_vhv_ref(&buf, None)
                .map_err(|e| format!("Modified VHV {expected_name} failed post-write check: {e}"))?;
        }
    }
    Ok(())
}

#[cfg(test)]
pub fn stitch_bsp_static_prop_lighting<F: FnMut(&str)>(
    bsp_path: &Path,
    model_search_roots: &[&Path],
    minecraft_shadows: bool,
    cancel_flag: Option<&AtomicBool>,
    log_cb: F,
) -> Result<LightingStitchReport, String> {
    stitch_bsp_static_prop_lighting_with_ctx(
        bsp_path,
        model_search_roots,
        minecraft_shadows,
        None,
        cancel_flag,
        log_cb,
    )
}

#[allow(dead_code)]
pub fn stitch_bsp_static_prop_lighting_with_ctx<F: FnMut(&str)>(
    bsp_path: &Path,
    model_search_roots: &[&Path],
    minecraft_shadows: bool,
    light_ctx: Option<VertexLightContext<'_>>,
    cancel_flag: Option<&AtomicBool>,
    log_cb: F,
) -> Result<LightingStitchReport, String> {
    let mut cache = ModelGeometryCache::new();
    stitch_bsp_static_prop_lighting_with_cache(
        bsp_path,
        model_search_roots,
        minecraft_shadows,
        light_ctx,
        &mut cache,
        cancel_flag,
        log_cb,
    )
}

pub fn stitch_bsp_static_prop_lighting_with_cache<F: FnMut(&str)>(
    bsp_path: &Path,
    model_search_roots: &[&Path],
    minecraft_shadows: bool,
    light_ctx: Option<VertexLightContext<'_>>,
    shared_cache: &mut ModelGeometryCache,
    cancel_flag: Option<&AtomicBool>,
    mut log_cb: F,
) -> Result<LightingStitchReport, String> {
    let t0 = Instant::now();
    let (ram_before, _) = crate::query_process_memory_mb();
    let sampler = WorkingSetSampler::start(ram_before);
    let mut report = LightingStitchReport::default();

    let res = stitch_bsp_static_prop_lighting_inner(
        bsp_path,
        model_search_roots,
        minecraft_shadows,
        light_ctx,
        shared_cache,
        cancel_flag,
        &sampler,
        &mut report,
    );

    let (ram_after, lifetime_peak) = crate::query_process_memory_mb();
    let (observed_peak, sample_count) = sampler.finish();
    let observed_peak = observed_peak.max(ram_before).max(ram_after);
    let extra_peak = (observed_peak - ram_before).max(0.0);
    report.extra_ram_mib = extra_peak;
    report.peak_ram_mib = observed_peak;
    report.memory.ram_before_mib = ram_before;
    report.memory.ram_after_mib = ram_after;
    report.memory.ram_delta_mib = ram_after - ram_before;
    report.memory.observed_stage_peak_mib = observed_peak;
    report.memory.observed_extra_peak_mib = extra_peak;
    report.memory.process_lifetime_peak_mib = lifetime_peak;
    report.memory.sampler_samples = sample_count;
    report.memory.measurement_method = "5ms_working_set_poll_plus_checkpoints".to_string();
    report.elapsed_secs = t0.elapsed().as_secs_f64();

    for line in report.format_debug_lines() {
        log_cb(&line);
    }

    res?;
    Ok(report)
}

#[allow(clippy::too_many_arguments)]
fn stitch_bsp_static_prop_lighting_inner(
    bsp_path: &Path,
    model_search_roots: &[&Path],
    minecraft_shadows: bool,
    light_ctx: Option<VertexLightContext<'_>>,
    shared_cache: &mut ModelGeometryCache,
    cancel_flag: Option<&AtomicBool>,
    sampler: &WorkingSetSampler,
    report: &mut LightingStitchReport,
) -> Result<(), String> {
    check_cancel(cancel_flag)?;
    let mut bsp_bytes = std::fs::read(bsp_path)
        .map_err(|e| format!("Failed reading BSP {}: {e}", bsp_path.display()))?;
    report.memory.bsp_file_bytes = bsp_bytes.len();
    sampler.record_now();

    let lumps = match parse_bsp_lumps(&bsp_bytes) {
        Ok(l) => l,
        Err(e) => {
            report.warnings.push(format!("{e}; preserving original BSP"));
            return Ok(());
        }
    };

    if lumps[LUMP_GAME_LUMP].filelen <= 0 || lumps[LUMP_PAKFILE].filelen <= 0 {
        report.warnings.push(
            "BSP is missing game lump or pakfile lump; skipping lighting seam stitch".to_string(),
        );
        return Ok(());
    }

    let props = match parse_static_props(&bsp_bytes, lumps[LUMP_GAME_LUMP]) {
        Ok(p) => p,
        Err(e) => {
            report
                .warnings
                .push(format!("Failed parsing sprp static props ({e}); preserving original BSP"));
            return Ok(());
        }
    };
    if props.is_empty() {
        return Ok(());
    }

    let (pk_s, pk_e) = match lump_range(lumps[LUMP_PAKFILE], bsp_bytes.len()) {
        Some(r) => r,
        None => {
            report
                .warnings
                .push("BSP pakfile lump out of bounds; preserving original BSP".to_string());
            return Ok(());
        }
    };

    let (entry_order, mut vhv_map) = match extract_pak_vhv_entries(&bsp_bytes[pk_s..pk_e]) {
        Ok(res) => res,
        Err(e) => {
            report
                .warnings
                .push(format!("{e}; preserving original BSP"));
            return Ok(());
        }
    };
    if vhv_map.is_empty() {
        return Ok(());
    }

    // Load MDL/VVD/DX90.VTX once per unique non-collision model via shared freshness-checked cache.
    let mut model_cache: HashMap<String, Arc<LoadedModel>> = HashMap::new();
    for prop in &props {
        check_cancel(cancel_flag)?;
        if prop.layer == PropLayer::CollisionOnly {
            continue;
        }
        let has_ldr = vhv_map.contains_key(&format!("sp_{}.vhv", prop.prop_idx));
        let has_hdr = vhv_map.contains_key(&format!("sp_hdr_{}.vhv", prop.prop_idx));
        if (!has_ldr && !has_hdr) || model_cache.contains_key(&prop.model_rel) {
            continue;
        }
        match shared_cache.get_or_load(&prop.model_rel, model_search_roots) {
            Ok(loaded) => {
                model_cache.insert(prop.model_rel.clone(), loaded);
            }
            Err(e) => {
                report.warnings.push(format!(
                    "Skipping model {} (prop {}): {e}",
                    prop.model_rel, prop.prop_idx
                ));
            }
        }
    }

    let mut modified_vhvs: HashSet<String> = HashSet::new();

    report.ldr = stitch_pass(
        "LDR",
        minecraft_shadows,
        light_ctx,
        "sp_",
        &props,
        &model_cache,
        &mut vhv_map,
        &mut modified_vhvs,
        &mut report.warnings,
        cancel_flag,
    )?;

    report.hdr = stitch_pass(
        "HDR",
        minecraft_shadows,
        light_ctx,
        "sp_hdr_",
        &props,
        &model_cache,
        &mut vhv_map,
        &mut modified_vhvs,
        &mut report.warnings,
        cancel_flag,
    )?;

    report.memory.pakfile_zip_bytes = pk_e - pk_s;
    report.memory.vhv_total_bytes = vhv_map.values().map(|v| v.len()).sum();
    sampler.record_now();

    // Free decoded MDL/VVD/VTX geometry before rebuilding pakfile ZIP to lower peak RAM.
    drop(model_cache);
    sampler.record_now();

    check_cancel(cancel_flag)?;

    if !modified_vhvs.is_empty() {
        let mut orig_lump_hashes = [0u64; LUMP_COUNT];
        for i in 0..LUMP_COUNT {
            if i != LUMP_PAKFILE && lumps[i].filelen > 0 {
                if let Some((os, oe)) = lump_range(lumps[i], bsp_bytes.len()) {
                    orig_lump_hashes[i] = fnv1a_64(&bsp_bytes[os..oe]);
                }
            }
        }
        let new_pak =
            rebuild_pakfile_zip(&bsp_bytes[pk_s..pk_e], &entry_order, &modified_vhvs, &vhv_map)?;
        drop(vhv_map);
        sampler.record_now();
        splice_pakfile_lump(&mut bsp_bytes, &lumps, &new_pak)?;
        drop(new_pak);
        sampler.record_now();

        let parent = bsp_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let tmp_path = parent.join(format!(
            ".{}.mcgm_stitch.{}.tmp",
            bsp_path.file_name().and_then(|s| s.to_str()).unwrap_or("map.bsp"),
            std::process::id()
        ));
        let mut guard = TempFileGuard::new(tmp_path.clone());
        {
            let mut f = std::fs::File::create(&tmp_path)
                .map_err(|e| format!("Failed creating temp BSP {}: {e}", tmp_path.display()))?;
            f.write_all(&bsp_bytes)
                .map_err(|e| format!("Failed writing temp BSP {}: {e}", tmp_path.display()))?;
            f.sync_all()
                .map_err(|e| format!("Failed flushing temp BSP {}: {e}", tmp_path.display()))?;
        }
        verify_written_bsp(&tmp_path, &orig_lump_hashes, &lumps, &entry_order, &modified_vhvs)?;
        check_cancel(cancel_flag)?;
        crate::atlas::atomic_rename_replace(&tmp_path, bsp_path)?;
        guard.disarm();
        report.bsp_rewritten = true;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct SynthMeshSpec<'a> {
        material: &'a str,
        /// (pos, norm) pairs
        verts: Vec<([f32; 3], [f32; 3])>,
        /// Triangles indexing `verts`
        tris: Vec<(u16, u16, u16)>,
        /// BGRA8 vertex colors matching `verts`
        colors_bgra: Vec<[u8; 4]>,
    }

    fn write_synth_model(
        root: &Path,
        rel_mdl: &str,
        checksum: i32,
        mdl_version: i32,
        meshes: &[SynthMeshSpec<'_>],
        use_tristrip: bool,
    ) -> (Vec<u8>, Vec<u8>) {
        let mdl_path = root.join(rel_mdl);
        if let Some(parent) = mdl_path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }

        // --- MDL ---
        let mut mdl = vec![0u8; 256];
        mdl[0..4].copy_from_slice(b"IDST");
        mdl[4..8].copy_from_slice(&mdl_version.to_le_bytes());
        mdl[8..12].copy_from_slice(&checksum.to_le_bytes());

        let num_tex = meshes.len();
        let tex_idx = 256usize;
        mdl.resize(tex_idx + num_tex * 64, 0);
        let mut name_offsets = Vec::new();
        for m in meshes {
            let npos = mdl.len();
            mdl.extend_from_slice(m.material.as_bytes());
            mdl.push(0);
            name_offsets.push(npos);
        }
        for (i, &npos) in name_offsets.iter().enumerate().take(num_tex) {
            let tofs = tex_idx + i * 64;
            let rel = (npos as i32) - (tofs as i32);
            mdl[tofs..tofs + 4].copy_from_slice(&rel.to_le_bytes());
        }
        let bp_idx = mdl.len();
        mdl.resize(bp_idx + 16, 0);
        let model_ofs = mdl.len();
        mdl.resize(model_ofs + 148, 0);
        let mesh_ofs = mdl.len();
        mdl.resize(mesh_ofs + num_tex * 116, 0);

        mdl[204..208].copy_from_slice(&(num_tex as i32).to_le_bytes());
        mdl[208..212].copy_from_slice(&(tex_idx as i32).to_le_bytes());
        mdl[232..236].copy_from_slice(&1i32.to_le_bytes());
        mdl[236..240].copy_from_slice(&(bp_idx as i32).to_le_bytes());

        mdl[bp_idx + 4..bp_idx + 8].copy_from_slice(&1i32.to_le_bytes());
        mdl[bp_idx + 12..bp_idx + 16].copy_from_slice(&((model_ofs - bp_idx) as i32).to_le_bytes());

        mdl[model_ofs + 72..model_ofs + 76].copy_from_slice(&(num_tex as i32).to_le_bytes());
        mdl[model_ofs + 76..model_ofs + 80]
            .copy_from_slice(&((mesh_ofs - model_ofs) as i32).to_le_bytes());
        let total_verts: u32 = meshes.iter().map(|m| m.verts.len() as u32).sum();
        mdl[model_ofs + 80..model_ofs + 84].copy_from_slice(&(total_verts as i32).to_le_bytes());
        mdl[model_ofs + 84..model_ofs + 88].copy_from_slice(&0i32.to_le_bytes());

        let mut v_cursor = 0u32;
        for (i, m) in meshes.iter().enumerate() {
            let mo = mesh_ofs + i * 116;
            mdl[mo..mo + 4].copy_from_slice(&(i as i32).to_le_bytes());
            mdl[mo + 8..mo + 12].copy_from_slice(&(m.verts.len() as i32).to_le_bytes());
            mdl[mo + 12..mo + 16].copy_from_slice(&(v_cursor as i32).to_le_bytes());
            v_cursor += m.verts.len() as u32;
        }
        std::fs::write(&mdl_path, &mdl).unwrap();

        // --- VVD ---
        let mut vvd = vec![0u8; 64];
        vvd[0..4].copy_from_slice(b"IDSV");
        vvd[4..8].copy_from_slice(&4i32.to_le_bytes());
        vvd[8..12].copy_from_slice(&checksum.to_le_bytes());
        vvd[12..16].copy_from_slice(&1i32.to_le_bytes());
        vvd[16..20].copy_from_slice(&(total_verts as i32).to_le_bytes());
        vvd[56..60].copy_from_slice(&64i32.to_le_bytes());
        for m in meshes {
            for (pos, norm) in &m.verts {
                let mut v = [0u8; 48];
                v[16..20].copy_from_slice(&pos[0].to_le_bytes());
                v[20..24].copy_from_slice(&pos[1].to_le_bytes());
                v[24..28].copy_from_slice(&pos[2].to_le_bytes());
                v[28..32].copy_from_slice(&norm[0].to_le_bytes());
                v[32..36].copy_from_slice(&norm[1].to_le_bytes());
                v[36..40].copy_from_slice(&norm[2].to_le_bytes());
                vvd.extend_from_slice(&v);
            }
        }
        std::fs::write(mdl_path.with_extension("vvd"), &vvd).unwrap();

        // --- DX90.VTX ---
        let sg_stride = if mdl_version >= 49 { 33usize } else { 25usize };
        let strip_stride = if mdl_version >= 49 { 35usize } else { 27usize };
        let mut vtx = vec![0u8; 36];
        vtx[0..4].copy_from_slice(&7i32.to_le_bytes());
        vtx[16..20].copy_from_slice(&checksum.to_le_bytes());
        vtx[20..24].copy_from_slice(&1i32.to_le_bytes());
        vtx[28..32].copy_from_slice(&1i32.to_le_bytes());
        vtx[32..36].copy_from_slice(&36i32.to_le_bytes());

        let bp_o = vtx.len();
        vtx.resize(bp_o + 8, 0);
        let mdl_o = vtx.len();
        vtx.resize(mdl_o + 8, 0);
        let lod_o = vtx.len();
        vtx.resize(lod_o + 12, 0);
        let ms_o = vtx.len();
        vtx.resize(ms_o + num_tex * 9, 0);

        vtx[bp_o..bp_o + 4].copy_from_slice(&1i32.to_le_bytes());
        vtx[bp_o + 4..bp_o + 8].copy_from_slice(&((mdl_o - bp_o) as i32).to_le_bytes());
        vtx[mdl_o..mdl_o + 4].copy_from_slice(&1i32.to_le_bytes());
        vtx[mdl_o + 4..mdl_o + 8].copy_from_slice(&((lod_o - mdl_o) as i32).to_le_bytes());
        vtx[lod_o..lod_o + 4].copy_from_slice(&(num_tex as i32).to_le_bytes());
        vtx[lod_o + 4..lod_o + 8].copy_from_slice(&((ms_o - lod_o) as i32).to_le_bytes());

        for (i, m) in meshes.iter().enumerate() {
            let mo = ms_o + i * 9;
            let sg_o = vtx.len();
            vtx.resize(sg_o + sg_stride, 0);
            let verts_o = vtx.len();
            for vi in 0..m.verts.len() {
                let mut vb = [0u8; 9];
                vb[4..6].copy_from_slice(&(vi as u16).to_le_bytes());
                vtx.extend_from_slice(&vb);
            }
            let idxs_o = vtx.len();
            let mut idx_list: Vec<u16> = Vec::new();
            let strip_flag = if use_tristrip && m.tris.len() == 2 {
                // Assume quad (0,1,2) + (0,2,3) -> strip (0,1,3,2)
                idx_list.extend_from_slice(&[0, 1, 3, 2]);
                STRIP_IS_TRISTRIP
            } else {
                for &(a, b, c) in &m.tris {
                    idx_list.push(a);
                    idx_list.push(b);
                    idx_list.push(c);
                }
                STRIP_IS_TRILIST
            };
            for idx in &idx_list {
                vtx.extend_from_slice(&idx.to_le_bytes());
            }
            let st_o = vtx.len();
            vtx.resize(st_o + strip_stride, 0);
            vtx[st_o..st_o + 4].copy_from_slice(&(idx_list.len() as i32).to_le_bytes());
            vtx[st_o + 4..st_o + 8].copy_from_slice(&0i32.to_le_bytes());
            vtx[st_o + 8..st_o + 12].copy_from_slice(&(m.verts.len() as i32).to_le_bytes());
            vtx[st_o + 12..st_o + 16].copy_from_slice(&0i32.to_le_bytes());
            vtx[st_o + 18] = strip_flag;

            vtx[mo..mo + 4].copy_from_slice(&1i32.to_le_bytes());
            vtx[mo + 4..mo + 8].copy_from_slice(&((sg_o - mo) as i32).to_le_bytes());

            vtx[sg_o..sg_o + 4].copy_from_slice(&(m.verts.len() as i32).to_le_bytes());
            vtx[sg_o + 4..sg_o + 8].copy_from_slice(&((verts_o - sg_o) as i32).to_le_bytes());
            vtx[sg_o + 8..sg_o + 12].copy_from_slice(&(idx_list.len() as i32).to_le_bytes());
            vtx[sg_o + 12..sg_o + 16].copy_from_slice(&((idxs_o - sg_o) as i32).to_le_bytes());
            vtx[sg_o + 16..sg_o + 20].copy_from_slice(&1i32.to_le_bytes());
            vtx[sg_o + 20..sg_o + 24].copy_from_slice(&((st_o - sg_o) as i32).to_le_bytes());
        }
        std::fs::write(mdl_path.with_extension("dx90.vtx"), &vtx).unwrap();

        // --- VHV (LOD 0) ---
        let mut vhv = vec![0u8; 40 + num_tex * 28];
        vhv[0..4].copy_from_slice(&2i32.to_le_bytes());
        vhv[4..8].copy_from_slice(&checksum.to_le_bytes());
        vhv[8..12].copy_from_slice(&4i32.to_le_bytes());
        vhv[12..16].copy_from_slice(&4i32.to_le_bytes());
        vhv[16..20].copy_from_slice(&(total_verts as i32).to_le_bytes());
        vhv[20..24].copy_from_slice(&(num_tex as i32).to_le_bytes());
        for (i, m) in meshes.iter().enumerate() {
            let hofs = 40 + i * 28;
            let data_ofs = vhv.len();
            vhv[hofs..hofs + 4].copy_from_slice(&0i32.to_le_bytes());
            vhv[hofs + 4..hofs + 8].copy_from_slice(&(m.colors_bgra.len() as i32).to_le_bytes());
            vhv[hofs + 8..hofs + 12].copy_from_slice(&(data_ofs as i32).to_le_bytes());
            for c in &m.colors_bgra {
                vhv.extend_from_slice(c);
            }
        }
        (vhv.clone(), vhv)
    }

    fn build_synth_bsp(
        bsp_path: &Path,
        props: &[(&str, [f32; 3], [f32; 3])],
        pak_files: &[(&str, &[u8])],
    ) {
        let mut bsp = vec![0u8; BSP_HEADER_LEN];
        bsp[0..4].copy_from_slice(b"VBSP");
        bsp[4..8].copy_from_slice(&20i32.to_le_bytes());

        // Dummy world geometry lump (lump 0 = entities) to verify preservation
        let ent_bytes = b"{\"classname\" \"worldspawn\"}\n";
        let ent_ofs = bsp.len();
        bsp.extend_from_slice(ent_bytes);
        while !bsp.len().is_multiple_of(4) {
            bsp.push(0);
        }
        let h0 = 8;
        bsp[h0..h0 + 4].copy_from_slice(&(ent_ofs as i32).to_le_bytes());
        bsp[h0 + 4..h0 + 8].copy_from_slice(&(ent_bytes.len() as i32).to_le_bytes());

        // Game lump (lump 35) with single 'sprp' entry
        let gl_ofs = bsp.len();
        let sprp_ofs = gl_ofs + 4 + 16;
        let mut sprp = Vec::new();
        sprp.extend_from_slice(&(props.len() as i32).to_le_bytes());
        for (name, _, _) in props {
            let mut slot = [0u8; 128];
            let nb = name.as_bytes();
            slot[..nb.len()].copy_from_slice(nb);
            sprp.extend_from_slice(&slot);
        }
        sprp.extend_from_slice(&0i32.to_le_bytes()); // leaves
        sprp.extend_from_slice(&(props.len() as i32).to_le_bytes());
        for (i, &(_, origin, angles)) in props.iter().enumerate() {
            let mut entry = [0u8; 72];
            entry[0..4].copy_from_slice(&origin[0].to_le_bytes());
            entry[4..8].copy_from_slice(&origin[1].to_le_bytes());
            entry[8..12].copy_from_slice(&origin[2].to_le_bytes());
            entry[12..16].copy_from_slice(&angles[0].to_le_bytes());
            entry[16..20].copy_from_slice(&angles[1].to_le_bytes());
            entry[20..24].copy_from_slice(&angles[2].to_le_bytes());
            entry[24..26].copy_from_slice(&(i as u16).to_le_bytes());
            entry[30] = 6; // solid
            sprp.extend_from_slice(&entry);
        }
        bsp.extend_from_slice(&1i32.to_le_bytes()); // game lump count
        bsp.extend_from_slice(&(SPRP_ID as i32).to_le_bytes());
        bsp.extend_from_slice(&0u16.to_le_bytes()); // flags
        bsp.extend_from_slice(&10u16.to_le_bytes()); // version
        bsp.extend_from_slice(&(sprp_ofs as i32).to_le_bytes());
        bsp.extend_from_slice(&(sprp.len() as i32).to_le_bytes());
        bsp.extend_from_slice(&sprp);
        let gl_len = bsp.len() - gl_ofs;
        while !bsp.len().is_multiple_of(4) {
            bsp.push(0);
        }
        let h35 = 8 + LUMP_GAME_LUMP * 16;
        bsp[h35..h35 + 4].copy_from_slice(&(gl_ofs as i32).to_le_bytes());
        bsp[h35 + 4..h35 + 8].copy_from_slice(&(gl_len as i32).to_le_bytes());

        // Pakfile ZIP (lump 40)
        let mut pak_buf = Vec::new();
        {
            let mut zw = ZipWriter::new(Cursor::new(&mut pak_buf));
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            for (name, bytes) in pak_files {
                zw.start_file(*name, opts).unwrap();
                zw.write_all(bytes).unwrap();
            }
            zw.finish().unwrap();
        }
        let pk_ofs = bsp.len();
        bsp.extend_from_slice(&pak_buf);
        let h40 = 8 + LUMP_PAKFILE * 16;
        bsp[h40..h40 + 4].copy_from_slice(&(pk_ofs as i32).to_le_bytes());
        bsp[h40 + 4..h40 + 8].copy_from_slice(&(pak_buf.len() as i32).to_le_bytes());

        std::fs::write(bsp_path, &bsp).unwrap();
    }

    fn read_vhv_colors_from_bsp(bsp_path: &Path, vhv_name: &str) -> Vec<[u8; 4]> {
        let data = std::fs::read(bsp_path).unwrap();
        let lumps = parse_bsp_lumps(&data).unwrap();
        let (s, e) = lump_range(lumps[LUMP_PAKFILE], data.len()).unwrap();
        let mut zip = ZipArchive::new(Cursor::new(&data[s..e])).unwrap();
        let mut entry = zip.by_name(vhv_name).unwrap();
        let mut buf = Vec::new();
        entry.read_to_end(&mut buf).unwrap();
        let p = parse_vhv(buf, None).unwrap();
        let mut out = Vec::new();
        for m in p.lod0_meshes {
            for k in 0..m.num_vertexes {
                let o = m.offset + k * 4;
                out.push([p.data[o], p.data[o + 1], p.data[o + 2], p.data[o + 3]]);
            }
        }
        out
    }

    fn floor_quad(x0: f32, x1: f32, y0: f32, y1: f32, z: f32) -> Vec<([f32; 3], [f32; 3])> {
        let n = [0.0, 0.0, 1.0];
        vec![
            ([x0, y0, z], n),
            ([x1, y0, z], n),
            ([x1, y1, z], n),
            ([x0, y1, z], n),
        ]
    }

    #[test]
    fn minecraft_shadow_floor_is_idempotent_on_a_single_chunk() {
        let tmp = tempfile::tempdir().unwrap();
        let name = "models/t/chunk_0_0.mdl";
        let (vhv, _) = write_synth_model(
            tmp.path(), name, 101, 48,
            &[SynthMeshSpec {
                material: "tile_01",
                verts: floor_quad(0.0, 40.0, 0.0, 40.0, 0.0),
                tris: vec![(0, 1, 2), (0, 2, 3)],
                colors_bgra: vec![[0, 0, 0, 255], [3, 42, 110, 255], [80; 4], [50; 4]],
            }],
            false,
        );
        let bsp = tmp.path().join("t.bsp");
        build_synth_bsp(&bsp, &[(name, [0.0; 3], [0.0; 3])], &[("sp_0.vhv", &vhv)]);
        let run = |enabled| {
            stitch_bsp_static_prop_lighting(&bsp, &[tmp.path()], enabled, None, |_| {}).unwrap()
        };
        assert!(!run(false).bsp_rewritten);
        assert!(run(true).bsp_rewritten);
        let colors = read_vhv_colors_from_bsp(&bsp, "sp_0.vhv");
        assert_eq!(colors[0], [20, 18, 16, 255]);
        assert_eq!(colors[1], [20, 42, 110, 255]);
        assert_eq!(colors[2], [80; 4]);
        assert!(!run(true).bsp_rewritten);
    }

    #[test]
    fn test_flat_surface_two_chunks_stitched() {
        let tmp = tempfile::tempdir().unwrap();
        let (v0, _) = write_synth_model(
            tmp.path(),
            "models/t/chunk_0_0.mdl",
            101,
            48,
            &[SynthMeshSpec {
                material: "tile_01",
                verts: floor_quad(-40.0, 0.0, 0.0, 40.0, 0.0),
                tris: vec![(0, 1, 2), (0, 2, 3)],
                colors_bgra: vec![
                    [100, 100, 100, 255],
                    [80, 80, 80, 255],
                    [90, 90, 90, 255],
                    [100, 100, 100, 255],
                ],
            }],
            false,
        );
        let (v1, _) = write_synth_model(
            tmp.path(),
            "models/t/chunk_1_0.mdl",
            102,
            48,
            &[SynthMeshSpec {
                material: "terrain_ao_light",
                verts: floor_quad(0.0, 40.0, 0.0, 40.0, 0.0),
                tris: vec![(0, 1, 2), (0, 2, 3)],
                colors_bgra: vec![
                    [120, 120, 120, 255],
                    [100, 100, 100, 255],
                    [100, 100, 100, 255],
                    [110, 110, 110, 255],
                ],
            }],
            false,
        );
        let bsp = tmp.path().join("t.bsp");
        build_synth_bsp(
            &bsp,
            &[
                ("models/t/chunk_0_0.mdl", [0.0; 3], [0.0; 3]),
                ("models/t/chunk_1_0.mdl", [0.0; 3], [0.0; 3]),
            ],
            &[("sp_0.vhv", &v0), ("sp_1.vhv", &v1)],
        );
        let rep = stitch_bsp_static_prop_lighting(&bsp, &[tmp.path()], false, None, |_| {}).unwrap();
        let s = rep.ldr.unwrap();
        assert_eq!(s.matched_groups, 2);
        assert_eq!(s.fixed_groups, 2);
        assert_eq!(s.max_rgb_before, 40);
        assert_eq!(s.max_rgb_after, 0);
        let c0 = read_vhv_colors_from_bsp(&bsp, "sp_0.vhv");
        let c1 = read_vhv_colors_from_bsp(&bsp, "sp_1.vhv");
        assert_eq!(c0[1], c1[0]);
        assert_eq!(c0[2], c1[3]);
        // Interior vertices untouched
        assert_eq!(c0[0], [100, 100, 100, 255]);
        assert_eq!(c1[1], [100, 100, 100, 255]);
    }

    #[test]
    fn test_vertical_wall_and_vertical_chunk_split() {
        let tmp = tempfile::tempdir().unwrap();
        let n = [-1.0, 0.0, 0.0];
        let (v0, _) = write_synth_model(
            tmp.path(),
            "models/t/c_0.mdl",
            201,
            48,
            &[SynthMeshSpec {
                material: "tile_02",
                verts: vec![
                    ([0.0, 0.0, 0.0], n),
                    ([0.0, 40.0, 0.0], n),
                    ([0.0, 40.0, 40.0], n),
                    ([0.0, 0.0, 40.0], n),
                ],
                tris: vec![(0, 1, 2), (0, 2, 3)],
                colors_bgra: vec![
                    [50, 50, 50, 255],
                    [50, 50, 50, 255],
                    [40, 40, 40, 255],
                    [40, 40, 40, 255],
                ],
            }],
            false,
        );
        let (v1, _) = write_synth_model(
            tmp.path(),
            "models/t/c_1.mdl",
            202,
            48,
            &[SynthMeshSpec {
                material: "tile_02",
                verts: vec![
                    ([0.0, 0.0, 40.0], n),
                    ([0.0, 40.0, 40.0], n),
                    ([0.0, 40.0, 80.0], n),
                    ([0.0, 0.0, 80.0], n),
                ],
                tris: vec![(0, 1, 2), (0, 2, 3)],
                colors_bgra: vec![
                    [60, 60, 60, 255],
                    [60, 60, 60, 255],
                    [70, 70, 70, 255],
                    [70, 70, 70, 255],
                ],
            }],
            false,
        );
        let bsp = tmp.path().join("t.bsp");
        build_synth_bsp(
            &bsp,
            &[
                ("models/t/c_0.mdl", [0.0; 3], [0.0; 3]),
                ("models/t/c_1.mdl", [0.0; 3], [0.0; 3]),
            ],
            &[("sp_0.vhv", &v0), ("sp_1.vhv", &v1)],
        );
        let rep = stitch_bsp_static_prop_lighting(&bsp, &[tmp.path()], false, None, |_| {}).unwrap();
        let s = rep.ldr.unwrap();
        assert_eq!(s.matched_groups, 2);
        assert_eq!(s.max_rgb_after, 0);
        let c0 = read_vhv_colors_from_bsp(&bsp, "sp_0.vhv");
        let c1 = read_vhv_colors_from_bsp(&bsp, "sp_1.vhv");
        assert_eq!(c0[3], c1[0]);
        assert_eq!(c0[2], c1[1]);
    }

    #[test]
    fn test_four_chunk_corner_intersection() {
        let tmp = tempfile::tempdir().unwrap();
        let specs = [
            ("models/t/q0.mdl", floor_quad(-40.0, 0.0, -40.0, 0.0, 0.0), [40, 40, 40, 255], 2usize),
            ("models/t/q1.mdl", floor_quad(0.0, 40.0, -40.0, 0.0, 0.0), [80, 80, 80, 255], 3usize),
            ("models/t/q2.mdl", floor_quad(-40.0, 0.0, 0.0, 40.0, 0.0), [120, 120, 120, 255], 1usize),
            ("models/t/q3.mdl", floor_quad(0.0, 40.0, 0.0, 40.0, 0.0), [160, 160, 160, 255], 0usize),
        ];
        let mut pak = Vec::new();
        let mut props = Vec::new();
        for (i, (name, verts, corner_col, _ci)) in specs.iter().enumerate() {
            let mut cols = vec![[100, 100, 100, 255]; 4];
            cols[specs[i].3] = *corner_col;
            let (vhv, _) = write_synth_model(
                tmp.path(),
                name,
                300 + i as i32,
                48,
                &[SynthMeshSpec {
                    material: "tile_01",
                    verts: verts.clone(),
                    tris: vec![(0, 1, 2), (0, 2, 3)],
                    colors_bgra: cols,
                }],
                false,
            );
            pak.push((format!("sp_{i}.vhv"), vhv));
            props.push((*name, [0.0; 3], [0.0; 3]));
        }
        let pak_refs: Vec<(&str, &[u8])> = pak.iter().map(|(k, v)| (k.as_str(), v.as_slice())).collect();
        let bsp = tmp.path().join("t.bsp");
        build_synth_bsp(&bsp, &props, &pak_refs);
        let rep = stitch_bsp_static_prop_lighting(&bsp, &[tmp.path()], false, None, |_| {}).unwrap();
        let s = rep.ldr.unwrap();
        assert_eq!(s.max_rgb_before, 120);
        assert_eq!(s.max_rgb_after, 0);
        let c0 = read_vhv_colors_from_bsp(&bsp, "sp_0.vhv")[2];
        let c1 = read_vhv_colors_from_bsp(&bsp, "sp_1.vhv")[3];
        let c2 = read_vhv_colors_from_bsp(&bsp, "sp_2.vhv")[1];
        let c3 = read_vhv_colors_from_bsp(&bsp, "sp_3.vhv")[0];
        assert_eq!(c0, c1);
        assert_eq!(c1, c2);
        assert_eq!(c2, c3);
        // Linear average of 40, 80, 120, 160 in gamma 2.2 is ~110 (higher than sRGB mean 100)
        assert!(c0[0] >= 108 && c0[0] <= 112, "got {:?}", c0);
    }

    #[test]
    fn test_incompatible_normals_and_opposite_wall_sides_not_mixed() {
        let tmp = tempfile::tempdir().unwrap();
        // Same position (0,0,0), different normals: floor (0,0,1) vs wall (-1,0,0) vs opposite wall (+1,0,0)
        let (v0, _) = write_synth_model(
            tmp.path(),
            "models/t/floor.mdl",
            401,
            48,
            &[SynthMeshSpec {
                material: "tile_01",
                verts: floor_quad(-40.0, 0.0, 0.0, 40.0, 0.0),
                tris: vec![(0, 1, 2), (0, 2, 3)],
                colors_bgra: vec![[200, 200, 200, 255]; 4],
            }],
            false,
        );
        let (v1, _) = write_synth_model(
            tmp.path(),
            "models/t/wall_neg.mdl",
            402,
            48,
            &[SynthMeshSpec {
                material: "tile_01",
                verts: vec![
                    ([0.0, 0.0, 0.0], [-1.0, 0.0, 0.0]),
                    ([0.0, 40.0, 0.0], [-1.0, 0.0, 0.0]),
                    ([0.0, 40.0, 40.0], [-1.0, 0.0, 0.0]),
                    ([0.0, 0.0, 40.0], [-1.0, 0.0, 0.0]),
                ],
                tris: vec![(0, 1, 2), (0, 2, 3)],
                colors_bgra: vec![[40, 40, 40, 255]; 4],
            }],
            false,
        );
        let (v2, _) = write_synth_model(
            tmp.path(),
            "models/t/wall_pos.mdl",
            403,
            48,
            &[SynthMeshSpec {
                material: "tile_01",
                verts: vec![
                    ([0.0, 0.0, 0.0], [1.0, 0.0, 0.0]),
                    ([0.0, 40.0, 0.0], [1.0, 0.0, 0.0]),
                    ([0.0, 40.0, 40.0], [1.0, 0.0, 0.0]),
                    ([0.0, 0.0, 40.0], [1.0, 0.0, 0.0]),
                ],
                tris: vec![(0, 1, 2), (0, 2, 3)],
                colors_bgra: vec![[180, 180, 180, 255]; 4],
            }],
            false,
        );
        let bsp = tmp.path().join("t.bsp");
        build_synth_bsp(
            &bsp,
            &[
                ("models/t/floor.mdl", [0.0; 3], [0.0; 3]),
                ("models/t/wall_neg.mdl", [0.0; 3], [0.0; 3]),
                ("models/t/wall_pos.mdl", [0.0; 3], [0.0; 3]),
            ],
            &[("sp_0.vhv", &v0), ("sp_1.vhv", &v1), ("sp_2.vhv", &v2)],
        );
        let rep = stitch_bsp_static_prop_lighting(&bsp, &[tmp.path()], false, None, |_| {}).unwrap();
        let s = rep.ldr.unwrap();
        assert_eq!(s.matched_groups, 0);
        assert_eq!(s.fixed_groups, 0);
        assert!(s.skipped_incompatible_groups > 0);
        assert!(!rep.bsp_rewritten);
    }

    #[test]
    fn test_diagonal_corner_without_shared_edge_not_mixed() {
        let tmp = tempfile::tempdir().unwrap();
        // Diagonal quadrants touch only at (0,0,0) with no shared edge directions!
        let (v0, _) = write_synth_model(
            tmp.path(),
            "models/t/d0.mdl",
            501,
            48,
            &[SynthMeshSpec {
                material: "tile_01",
                verts: floor_quad(-40.0, 0.0, -40.0, 0.0, 0.0),
                tris: vec![(0, 1, 2), (0, 2, 3)],
                colors_bgra: vec![[20, 20, 20, 255]; 4],
            }],
            false,
        );
        let (v1, _) = write_synth_model(
            tmp.path(),
            "models/t/d1.mdl",
            502,
            48,
            &[SynthMeshSpec {
                material: "tile_01",
                verts: floor_quad(0.0, 40.0, 0.0, 40.0, 0.0),
                tris: vec![(0, 1, 2), (0, 2, 3)],
                colors_bgra: vec![[220, 220, 220, 255]; 4],
            }],
            false,
        );
        let bsp = tmp.path().join("t.bsp");
        build_synth_bsp(
            &bsp,
            &[
                ("models/t/d0.mdl", [0.0; 3], [0.0; 3]),
                ("models/t/d1.mdl", [0.0; 3], [0.0; 3]),
            ],
            &[("sp_0.vhv", &v0), ("sp_1.vhv", &v1)],
        );
        let rep = stitch_bsp_static_prop_lighting(&bsp, &[tmp.path()], false, None, |_| {}).unwrap();
        let s = rep.ldr.unwrap();
        assert_eq!(s.matched_groups, 0);
        assert_eq!(s.fixed_groups, 0);
        assert_eq!(s.skipped_incompatible_groups, 1);
    }

    #[test]
    fn test_lava_glass_leaves_and_collision_isolation() {
        let tmp = tempfile::tempdir().unwrap();
        // Stone vs Lava at same boundary: must NOT cross-mix!
        let (v_stone, _) = write_synth_model(
            tmp.path(),
            "models/t/stone.mdl",
            601,
            48,
            &[SynthMeshSpec {
                material: "tile_01",
                verts: floor_quad(-40.0, 0.0, 0.0, 40.0, 0.0),
                tris: vec![(0, 1, 2), (0, 2, 3)],
                colors_bgra: vec![[40, 40, 40, 255]; 4],
            }],
            false,
        );
        let (v_lava, _) = write_synth_model(
            tmp.path(),
            "models/t/lava.mdl",
            602,
            48,
            &[SynthMeshSpec {
                material: "mc_lava_still",
                verts: floor_quad(0.0, 40.0, 0.0, 40.0, 0.0),
                tris: vec![(0, 1, 2), (0, 2, 3)],
                colors_bgra: vec![[20, 120, 255, 255]; 4],
            }],
            false,
        );
        let (v_glass0, _) = write_synth_model(
            tmp.path(),
            "models/t/g0_translucent.mdl",
            603,
            48,
            &[SynthMeshSpec {
                material: "terrain_translucent",
                verts: floor_quad(-40.0, 0.0, 0.0, 40.0, 0.0),
                tris: vec![(0, 1, 2), (0, 2, 3)],
                colors_bgra: vec![[100, 120, 140, 180]; 4],
            }],
            false,
        );
        let (v_glass1, _) = write_synth_model(
            tmp.path(),
            "models/t/g1_translucent.mdl",
            604,
            48,
            &[SynthMeshSpec {
                material: "terrain_translucent",
                verts: floor_quad(0.0, 40.0, 0.0, 40.0, 0.0),
                tris: vec![(0, 1, 2), (0, 2, 3)],
                colors_bgra: vec![[140, 160, 180, 180]; 4],
            }],
            false,
        );
        let (v_leaves, _) = write_synth_model(
            tmp.path(),
            "models/t/l0_foliage.mdl",
            605,
            48,
            &[SynthMeshSpec {
                material: "terrain_leaves",
                verts: floor_quad(0.0, 40.0, 0.0, 40.0, 0.0),
                tris: vec![(0, 1, 2), (0, 2, 3)],
                colors_bgra: vec![[30, 80, 30, 255]; 4],
            }],
            false,
        );
        let (v_col, _) = write_synth_model(
            tmp.path(),
            "models/t/t_rcol_0_0_rock_1.mdl",
            606,
            48,
            &[SynthMeshSpec {
                material: "mcgm_col_dummy",
                verts: floor_quad(-40.0, 0.0, 0.0, 40.0, 0.0),
                tris: vec![(0, 1, 2), (0, 2, 3)],
                colors_bgra: vec![[255, 0, 255, 255]; 4],
            }],
            false,
        );
        let bsp = tmp.path().join("t.bsp");
        build_synth_bsp(
            &bsp,
            &[
                ("models/t/stone.mdl", [0.0; 3], [0.0; 3]),
                ("models/t/lava.mdl", [0.0; 3], [0.0; 3]),
                ("models/t/g0_translucent.mdl", [0.0; 3], [0.0; 3]),
                ("models/t/g1_translucent.mdl", [0.0; 3], [0.0; 3]),
                ("models/t/l0_foliage.mdl", [0.0; 3], [0.0; 3]),
                ("models/t/t_rcol_0_0_rock_1.mdl", [0.0; 3], [0.0; 3]),
            ],
            &[
                ("sp_0.vhv", &v_stone),
                ("sp_1.vhv", &v_lava),
                ("sp_2.vhv", &v_glass0),
                ("sp_3.vhv", &v_glass1),
                ("sp_4.vhv", &v_leaves),
                ("sp_5.vhv", &v_col),
            ],
        );
        let rep = stitch_bsp_static_prop_lighting(&bsp, &[tmp.path()], false, None, |_| {}).unwrap();
        let s = rep.ldr.unwrap();
        // Only the two glass models should match across their shared edge!
        assert_eq!(s.matched_groups, 2);
        assert_eq!(s.models_checked, 5); // collision model excluded
        assert_eq!(read_vhv_colors_from_bsp(&bsp, "sp_0.vhv")[1], [40, 40, 40, 255]);
        assert_eq!(read_vhv_colors_from_bsp(&bsp, "sp_1.vhv")[0], [20, 120, 255, 255]);
        assert_eq!(read_vhv_colors_from_bsp(&bsp, "sp_4.vhv")[0], [30, 80, 30, 255]);
        assert_eq!(
            read_vhv_colors_from_bsp(&bsp, "sp_2.vhv")[1],
            read_vhv_colors_from_bsp(&bsp, "sp_3.vhv")[0]
        );
    }

    #[test]
    fn test_ldr_hdr_independent_and_preserves_other_bsp_data() {
        let tmp = tempfile::tempdir().unwrap();
        let (v0_ldr, _) = write_synth_model(
            tmp.path(),
            "models/t/a.mdl",
            701,
            48,
            &[SynthMeshSpec {
                material: "tile_01",
                verts: floor_quad(-40.0, 0.0, 0.0, 40.0, 0.0),
                tris: vec![(0, 1, 2), (0, 2, 3)],
                colors_bgra: vec![[50, 50, 50, 255]; 4],
            }],
            false,
        );
        let (v1_ldr, _) = write_synth_model(
            tmp.path(),
            "models/t/b.mdl",
            702,
            48,
            &[SynthMeshSpec {
                material: "tile_01",
                verts: floor_quad(0.0, 40.0, 0.0, 40.0, 0.0),
                tris: vec![(0, 1, 2), (0, 2, 3)],
                colors_bgra: vec![[110, 110, 110, 255]; 4],
            }],
            false,
        );
        let mut v0_hdr = v0_ldr.clone();
        let mut v1_hdr = v1_ldr.clone();
        let h_ofs = 40 + 28;
        for k in 0..4 {
            v0_hdr[h_ofs + k * 4..h_ofs + k * 4 + 4].copy_from_slice(&[20, 40, 80, 255]);
            v1_hdr[h_ofs + k * 4..h_ofs + k * 4 + 4].copy_from_slice(&[100, 120, 160, 255]);
        }
        let extra_vtf = b"FAKE_CUBEMAP_VTF_BYTES_1234567890";
        let extra_rad = b"lights.rad sample line\n";
        let bsp = tmp.path().join("t.bsp");
        build_synth_bsp(
            &bsp,
            &[
                ("models/t/a.mdl", [0.0; 3], [0.0; 3]),
                ("models/t/b.mdl", [0.0; 3], [0.0; 3]),
            ],
            &[
                ("materials/maps/t/c0_0_0.vtf", extra_vtf),
                ("sp_0.vhv", &v0_ldr),
                ("sp_1.vhv", &v1_ldr),
                ("sp_hdr_0.vhv", &v0_hdr),
                ("sp_hdr_1.vhv", &v1_hdr),
                ("lights.rad", extra_rad),
            ],
        );

        let rep = stitch_bsp_static_prop_lighting(&bsp, &[tmp.path()], false, None, |_| {}).unwrap();
        assert!(rep.bsp_rewritten);
        assert_eq!(rep.ldr.unwrap().max_rgb_after, 0);
        assert_eq!(rep.hdr.unwrap().max_rgb_after, 0);

        // LDR and HDR must remain distinct from each other
        let ldr0 = read_vhv_colors_from_bsp(&bsp, "sp_0.vhv")[1];
        let hdr0 = read_vhv_colors_from_bsp(&bsp, "sp_hdr_0.vhv")[1];
        assert_ne!(ldr0, hdr0);

        // Non-VHV pakfile entries preserved bit-for-bit
        let data = std::fs::read(&bsp).unwrap();
        let lumps = parse_bsp_lumps(&data).unwrap();
        let (ps, pe) = lump_range(lumps[LUMP_PAKFILE], data.len()).unwrap();
        let mut zip = ZipArchive::new(Cursor::new(&data[ps..pe])).unwrap();
        let mut vtf_out = Vec::new();
        zip.by_name("materials/maps/t/c0_0_0.vtf")
            .unwrap()
            .read_to_end(&mut vtf_out)
            .unwrap();
        assert_eq!(vtf_out, extra_vtf);
        let mut rad_out = Vec::new();
        zip.by_name("lights.rad")
            .unwrap()
            .read_to_end(&mut rad_out)
            .unwrap();
        assert_eq!(rad_out, extra_rad);

        // Idempotence: second run does not rewrite BSP
        let rep2 = stitch_bsp_static_prop_lighting(&bsp, &[tmp.path()], false, None, |_| {}).unwrap();
        assert!(!rep2.bsp_rewritten);
        assert_eq!(rep2.ldr.unwrap().fixed_groups, 0);
        assert_eq!(rep2.hdr.unwrap().fixed_groups, 0);
    }

    #[test]
    fn test_corrupt_vhv_and_missing_vhv_preserve_bsp() {
        let tmp = tempfile::tempdir().unwrap();
        let _ = write_synth_model(
            tmp.path(),
            "models/t/a.mdl",
            801,
            48,
            &[SynthMeshSpec {
                material: "tile_01",
                verts: floor_quad(-40.0, 0.0, 0.0, 40.0, 0.0),
                tris: vec![(0, 1, 2), (0, 2, 3)],
                colors_bgra: vec![[50, 50, 50, 255]; 4],
            }],
            false,
        );
        let (v1_valid, _) = write_synth_model(
            tmp.path(),
            "models/t/b.mdl",
            802,
            48,
            &[SynthMeshSpec {
                material: "tile_01",
                verts: floor_quad(0.0, 40.0, 0.0, 40.0, 0.0),
                tris: vec![(0, 1, 2), (0, 2, 3)],
                colors_bgra: vec![[100, 100, 100, 255]; 4],
            }],
            false,
        );
        let bsp = tmp.path().join("t.bsp");
        build_synth_bsp(
            &bsp,
            &[
                ("models/t/a.mdl", [0.0; 3], [0.0; 3]),
                ("models/t/b.mdl", [0.0; 3], [0.0; 3]),
            ],
            &[("sp_0.vhv", b"corrupt"), ("sp_1.vhv", &v1_valid)],
        );
        let before = std::fs::read(&bsp).unwrap();
        let rep = stitch_bsp_static_prop_lighting(&bsp, &[tmp.path()], false, None, |_| {}).unwrap();
        let after = std::fs::read(&bsp).unwrap();
        assert_eq!(before, after);
        assert!(!rep.bsp_rewritten);
        assert!(!rep.warnings.is_empty());
    }

    #[test]
    fn test_cancel_and_determinism_reversed_order() {
        let tmp = tempfile::tempdir().unwrap();
        let (v0, _) = write_synth_model(
            tmp.path(),
            "models/t/a.mdl",
            901,
            48,
            &[SynthMeshSpec {
                material: "tile_01",
                verts: floor_quad(-40.0, 0.0, 0.0, 40.0, 0.0),
                tris: vec![(0, 1, 2), (0, 2, 3)],
                colors_bgra: vec![[30, 60, 90, 255]; 4],
            }],
            true,
        );
        let (v1, _) = write_synth_model(
            tmp.path(),
            "models/t/b.mdl",
            902,
            48,
            &[SynthMeshSpec {
                material: "tile_01",
                verts: floor_quad(0.0, 40.0, 0.0, 40.0, 0.0),
                tris: vec![(0, 1, 2), (0, 2, 3)],
                colors_bgra: vec![[150, 120, 90, 255]; 4],
            }],
            true,
        );
        let bsp_fwd = tmp.path().join("fwd.bsp");
        build_synth_bsp(
            &bsp_fwd,
            &[
                ("models/t/a.mdl", [0.0; 3], [0.0; 3]),
                ("models/t/b.mdl", [0.0; 3], [0.0; 3]),
            ],
            &[("sp_0.vhv", &v0), ("sp_1.vhv", &v1)],
        );

        let cancel = AtomicBool::new(true);
        let orig = std::fs::read(&bsp_fwd).unwrap();
        let err = stitch_bsp_static_prop_lighting(&bsp_fwd, &[tmp.path()], false, Some(&cancel), |_| {});
        assert!(err.is_err());
        assert_eq!(std::fs::read(&bsp_fwd).unwrap(), orig);

        let bsp_rev = tmp.path().join("rev.bsp");
        build_synth_bsp(
            &bsp_rev,
            &[
                ("models/t/b.mdl", [0.0; 3], [0.0; 3]),
                ("models/t/a.mdl", [0.0; 3], [0.0; 3]),
            ],
            &[("sp_0.vhv", &v1), ("sp_1.vhv", &v0)],
        );
        stitch_bsp_static_prop_lighting(&bsp_fwd, &[tmp.path()], false, None, |_| {}).unwrap();
        stitch_bsp_static_prop_lighting(&bsp_rev, &[tmp.path()], false, None, |_| {}).unwrap();
        let fwd_col = read_vhv_colors_from_bsp(&bsp_fwd, "sp_0.vhv")[1];
        let rev_col = read_vhv_colors_from_bsp(&bsp_rev, "sp_0.vhv")[0];
        assert_eq!(fwd_col, rev_col);
    }

    #[test]
    fn test_gamma_linear_torch_warm_blend() {
        // Torch warm light (255, 160, 60) next to dim stone (30, 35, 40)
        let lin_r = (srgb_to_linear(255) + srgb_to_linear(30)) * 0.5;
        let out_r = linear_to_srgb(lin_r);
        // Linear blend should be noticeably brighter than naive sRGB mean 143 (~187)
        assert!(out_r > 180 && out_r < 195, "out_r={out_r}");
    }

    #[test]
    fn test_multi_bodypart_mdl_and_cave_ceiling_floor_walls() {
        // Build a synthetic 2-bodypart model (like dense cave chunks exceeding MAX_TRIS_PER_SMD)
        // with floor (bodypart 0, tile_01) and ceiling (bodypart 1, tile_02), plus a neighboring
        // single-bodypart chunk sharing floor/ceiling/wall seams and an adjacent lava quad.
        let tmp = tempfile::tempdir().unwrap();
        let checksum = 1234i32;
        let rel_mdl_a = "models/t/cave_a.mdl";
        let mdl_path = tmp.path().join(rel_mdl_a);
        std::fs::create_dir_all(mdl_path.parent().unwrap()).unwrap();

        let floor_a = floor_quad(-40.0, 0.0, 0.0, 40.0, 0.0);
        let ceil_a: Vec<([f32; 3], [f32; 3])> = [
            ([-40.0, 0.0, 80.0], [0.0, 0.0, -1.0]),
            ([0.0, 0.0, 80.0], [0.0, 0.0, -1.0]),
            ([0.0, 40.0, 80.0], [0.0, 0.0, -1.0]),
            ([-40.0, 40.0, 80.0], [0.0, 0.0, -1.0]),
        ]
        .to_vec();
        let mat_names = ["tile_01", "tile_02"];

        // MDL with 2 bodyparts, 1 model each, 1 mesh each
        let mut mdl = vec![0u8; 256];
        mdl[0..4].copy_from_slice(b"IDST");
        mdl[4..8].copy_from_slice(&48i32.to_le_bytes());
        mdl[8..12].copy_from_slice(&checksum.to_le_bytes());
        let tex_idx = 256usize;
        mdl.resize(tex_idx + 2 * 64, 0);
        for (i, name) in mat_names.iter().enumerate() {
            let npos = mdl.len();
            mdl.extend_from_slice(name.as_bytes());
            mdl.push(0);
            let tofs = tex_idx + i * 64;
            mdl[tofs..tofs + 4].copy_from_slice(&((npos as i32) - (tofs as i32)).to_le_bytes());
        }
        let bp_idx = mdl.len();
        mdl.resize(bp_idx + 2 * 16, 0);
        let mut model_offsets = [0usize; 2];
        let mut mesh_offsets = [0usize; 2];
        for i in 0..2 {
            model_offsets[i] = mdl.len();
            mdl.resize(model_offsets[i] + 148, 0);
            mesh_offsets[i] = mdl.len();
            mdl.resize(mesh_offsets[i] + 116, 0);
        }
        mdl[204..208].copy_from_slice(&2i32.to_le_bytes());
        mdl[208..212].copy_from_slice(&(tex_idx as i32).to_le_bytes());
        mdl[232..236].copy_from_slice(&2i32.to_le_bytes());
        mdl[236..240].copy_from_slice(&(bp_idx as i32).to_le_bytes());
        for i in 0..2 {
            let bo = bp_idx + i * 16;
            mdl[bo + 4..bo + 8].copy_from_slice(&1i32.to_le_bytes());
            mdl[bo + 12..bo + 16]
                .copy_from_slice(&((model_offsets[i] - bo) as i32).to_le_bytes());
            let mo = model_offsets[i];
            mdl[mo + 72..mo + 76].copy_from_slice(&1i32.to_le_bytes());
            mdl[mo + 76..mo + 80]
                .copy_from_slice(&((mesh_offsets[i] - mo) as i32).to_le_bytes());
            mdl[mo + 80..mo + 84].copy_from_slice(&4i32.to_le_bytes());
            mdl[mo + 84..mo + 88].copy_from_slice(&((i as i32) * 4 * 48).to_le_bytes());
            let mso = mesh_offsets[i];
            mdl[mso..mso + 4].copy_from_slice(&(i as i32).to_le_bytes());
            mdl[mso + 8..mso + 12].copy_from_slice(&4i32.to_le_bytes());
            mdl[mso + 12..mso + 16].copy_from_slice(&0i32.to_le_bytes());
        }
        std::fs::write(&mdl_path, &mdl).unwrap();

        // VVD with 8 vertices
        let mut vvd = vec![0u8; 64];
        vvd[0..4].copy_from_slice(b"IDSV");
        vvd[4..8].copy_from_slice(&4i32.to_le_bytes());
        vvd[8..12].copy_from_slice(&checksum.to_le_bytes());
        vvd[12..16].copy_from_slice(&1i32.to_le_bytes());
        vvd[16..20].copy_from_slice(&8i32.to_le_bytes());
        vvd[56..60].copy_from_slice(&64i32.to_le_bytes());
        for (pos, norm) in floor_a.iter().chain(ceil_a.iter()) {
            let mut v = [0u8; 48];
            v[16..20].copy_from_slice(&pos[0].to_le_bytes());
            v[20..24].copy_from_slice(&pos[1].to_le_bytes());
            v[24..28].copy_from_slice(&pos[2].to_le_bytes());
            v[28..32].copy_from_slice(&norm[0].to_le_bytes());
            v[32..36].copy_from_slice(&norm[1].to_le_bytes());
            v[36..40].copy_from_slice(&norm[2].to_le_bytes());
            vvd.extend_from_slice(&v);
        }
        std::fs::write(mdl_path.with_extension("vvd"), &vvd).unwrap();

        // VTX with 2 bodyparts
        let mut vtx = vec![0u8; 36];
        vtx[0..4].copy_from_slice(&7i32.to_le_bytes());
        vtx[16..20].copy_from_slice(&checksum.to_le_bytes());
        vtx[20..24].copy_from_slice(&1i32.to_le_bytes());
        vtx[28..32].copy_from_slice(&2i32.to_le_bytes());
        vtx[32..36].copy_from_slice(&36i32.to_le_bytes());
        let bp_o = vtx.len();
        vtx.resize(bp_o + 2 * 8, 0);
        for i in 0..2 {
            let bo = bp_o + i * 8;
            let mdl_o = vtx.len();
            vtx.resize(mdl_o + 8, 0);
            let lod_o = vtx.len();
            vtx.resize(lod_o + 12, 0);
            let ms_o = vtx.len();
            vtx.resize(ms_o + 9, 0);
            let sg_o = vtx.len();
            vtx.resize(sg_o + 25, 0);
            let verts_o = vtx.len();
            for vi in 0..4u16 {
                let mut vb = [0u8; 9];
                vb[4..6].copy_from_slice(&vi.to_le_bytes());
                vtx.extend_from_slice(&vb);
            }
            let idxs_o = vtx.len();
            for idx in [0u16, 1, 2, 0, 2, 3] {
                vtx.extend_from_slice(&idx.to_le_bytes());
            }
            let st_o = vtx.len();
            vtx.resize(st_o + 27, 0);
            vtx[st_o..st_o + 4].copy_from_slice(&6i32.to_le_bytes());
            vtx[st_o + 8..st_o + 12].copy_from_slice(&4i32.to_le_bytes());
            vtx[st_o + 18] = STRIP_IS_TRILIST;

            vtx[bo..bo + 4].copy_from_slice(&1i32.to_le_bytes());
            vtx[bo + 4..bo + 8].copy_from_slice(&((mdl_o - bo) as i32).to_le_bytes());
            vtx[mdl_o..mdl_o + 4].copy_from_slice(&1i32.to_le_bytes());
            vtx[mdl_o + 4..mdl_o + 8].copy_from_slice(&((lod_o - mdl_o) as i32).to_le_bytes());
            vtx[lod_o..lod_o + 4].copy_from_slice(&1i32.to_le_bytes());
            vtx[lod_o + 4..lod_o + 8].copy_from_slice(&((ms_o - lod_o) as i32).to_le_bytes());
            vtx[ms_o..ms_o + 4].copy_from_slice(&1i32.to_le_bytes());
            vtx[ms_o + 4..ms_o + 8].copy_from_slice(&((sg_o - ms_o) as i32).to_le_bytes());
            vtx[sg_o..sg_o + 4].copy_from_slice(&4i32.to_le_bytes());
            vtx[sg_o + 4..sg_o + 8].copy_from_slice(&((verts_o - sg_o) as i32).to_le_bytes());
            vtx[sg_o + 8..sg_o + 12].copy_from_slice(&6i32.to_le_bytes());
            vtx[sg_o + 12..sg_o + 16].copy_from_slice(&((idxs_o - sg_o) as i32).to_le_bytes());
            vtx[sg_o + 16..sg_o + 20].copy_from_slice(&1i32.to_le_bytes());
            vtx[sg_o + 20..sg_o + 24].copy_from_slice(&((st_o - sg_o) as i32).to_le_bytes());
        }
        std::fs::write(mdl_path.with_extension("dx90.vtx"), &vtx).unwrap();

        // VHV for cave_a
        let mut vhv_a = vec![0u8; 40 + 2 * 28];
        vhv_a[0..4].copy_from_slice(&2i32.to_le_bytes());
        vhv_a[4..8].copy_from_slice(&checksum.to_le_bytes());
        vhv_a[8..12].copy_from_slice(&4i32.to_le_bytes());
        vhv_a[12..16].copy_from_slice(&4i32.to_le_bytes());
        vhv_a[16..20].copy_from_slice(&8i32.to_le_bytes());
        vhv_a[20..24].copy_from_slice(&2i32.to_le_bytes());
        let cols_a = [
            [[40u8, 60, 100, 255]; 4], // warm-lit cave floor
            [[18u8, 22, 28, 255]; 4],  // dark cave ceiling
        ];
        for (i, cols) in cols_a.iter().enumerate() {
            let hofs = 40 + i * 28;
            let data_ofs = vhv_a.len();
            vhv_a[hofs..hofs + 4].copy_from_slice(&0i32.to_le_bytes());
            vhv_a[hofs + 4..hofs + 8].copy_from_slice(&4i32.to_le_bytes());
            vhv_a[hofs + 8..hofs + 12].copy_from_slice(&(data_ofs as i32).to_le_bytes());
            for c in cols {
                vhv_a.extend_from_slice(c);
            }
        }

        // Neighbor cave_b with matching floor, ceiling, perpendicular wall, and adjacent lava
        let ceil_b: Vec<([f32; 3], [f32; 3])> = [
            ([0.0, 0.0, 80.0], [0.0, 0.0, -1.0]),
            ([40.0, 0.0, 80.0], [0.0, 0.0, -1.0]),
            ([40.0, 40.0, 80.0], [0.0, 0.0, -1.0]),
            ([0.0, 40.0, 80.0], [0.0, 0.0, -1.0]),
        ]
        .to_vec();
        let wall_b: Vec<([f32; 3], [f32; 3])> = [
            ([0.0, 0.0, 0.0], [-1.0, 0.0, 0.0]),
            ([0.0, 40.0, 0.0], [-1.0, 0.0, 0.0]),
            ([0.0, 40.0, 80.0], [-1.0, 0.0, 0.0]),
            ([0.0, 0.0, 80.0], [-1.0, 0.0, 0.0]),
        ]
        .to_vec();
        let (vhv_b, _) = write_synth_model(
            tmp.path(),
            "models/t/cave_b.mdl",
            1235,
            48,
            &[
                SynthMeshSpec {
                    material: "tile_01",
                    verts: floor_quad(0.0, 40.0, 0.0, 40.0, 0.0),
                    tris: vec![(0, 1, 2), (0, 2, 3)],
                    colors_bgra: vec![[50, 72, 120, 255]; 4],
                },
                SynthMeshSpec {
                    material: "tile_02",
                    verts: ceil_b,
                    tris: vec![(0, 1, 2), (0, 2, 3)],
                    colors_bgra: vec![[26, 30, 38, 255]; 4],
                },
                SynthMeshSpec {
                    material: "tile_01",
                    verts: wall_b,
                    tris: vec![(0, 1, 2), (0, 2, 3)],
                    colors_bgra: vec![[220, 180, 140, 255]; 4],
                },
                SynthMeshSpec {
                    material: "mc_lava_still",
                    verts: floor_quad(0.0, 40.0, 0.0, 40.0, 0.0),
                    tris: vec![(0, 1, 2), (0, 2, 3)],
                    colors_bgra: vec![[10, 140, 255, 255]; 4],
                },
            ],
            false,
        );

        let bsp = tmp.path().join("cave.bsp");
        build_synth_bsp(
            &bsp,
            &[
                (rel_mdl_a, [0.0; 3], [0.0; 3]),
                ("models/t/cave_b.mdl", [0.0; 3], [0.0; 3]),
            ],
            &[("sp_0.vhv", &vhv_a), ("sp_1.vhv", &vhv_b)],
        );

        let rep = stitch_bsp_static_prop_lighting(&bsp, &[tmp.path()], false, None, |_| {}).unwrap();
        let s = rep.ldr.unwrap();
        assert_eq!(s.matched_groups, 4); // 2 floor + 2 ceiling seam vertices
        assert_eq!(s.fixed_groups, 4);
        assert_eq!(s.max_rgb_after, 0);
        assert!(rep.warnings.is_empty());

        let ca = read_vhv_colors_from_bsp(&bsp, "sp_0.vhv");
        let cb = read_vhv_colors_from_bsp(&bsp, "sp_1.vhv");
        // Floor stitched
        assert_eq!(ca[1], cb[0]);
        assert_eq!(ca[2], cb[3]);
        // Ceiling stitched
        assert_eq!(ca[5], cb[4]);
        assert_eq!(ca[6], cb[7]);
        // Perpendicular wall and lava remained completely isolated
        assert_eq!(cb[8], [220, 180, 140, 255]);
        assert_eq!(cb[12], [10, 140, 255, 255]);
    }

    #[test]
    fn verification_reports_pvs_without_counting_pas_or_padding() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("visibility.bsp");
        let mut bsp = vec![0u8; BSP_HEADER_LEN];
        bsp[..4].copy_from_slice(b"VBSP");
        bsp[4..8].copy_from_slice(&20i32.to_le_bytes());
        let mut push = |index: usize, data: &[u8]| {
            let h = 8 + index * 16;
            let start = bsp.len() as i32;
            bsp[h..h + 4].copy_from_slice(&start.to_le_bytes());
            bsp[h + 4..h + 8].copy_from_slice(&(data.len() as i32).to_le_bytes());
            bsp.extend_from_slice(data);
        };
        // Eight clusters see one another. The other two see only each other.
        // PAS contains every cluster and the final byte has six padding bits.
        let mut vis = 10i32.to_le_bytes().to_vec();
        for i in 0..10 {
            let pvs: i32 = if i < 8 { 84 } else { 87 };
            vis.extend_from_slice(&pvs.to_le_bytes());
            vis.extend_from_slice(&90i32.to_le_bytes());
        }
        vis.extend_from_slice(&[255, 0, 1, 0, 1, 255, 255, 255]);
        push(LUMP_LIGHTING, &[1; 16]);
        push(LUMP_VISIBILITY, &vis);
        std::fs::write(&path, &bsp).unwrap();
        let stats = verify_bsp_lighting(&path, false).unwrap();
        assert!(stats.ok);
        assert_eq!(stats.visibility_bytes, vis.len());
        assert_eq!(stats.visibility_clusters, Some(10));
        assert_eq!(stats.mean_visible_fraction, Some(0.68));
        assert!(stats.format_debug_line().contains("mean_pvs=68.00%"));

        bsp[8 + 16 * LUMP_VISIBILITY + 12] = 1; // compressed lump
        std::fs::write(&path, &bsp).unwrap();
        let compressed = verify_bsp_lighting(&path, false).unwrap();
        assert!(compressed.ok);
        assert_eq!(compressed.visibility_bytes, vis.len());
        assert_eq!(compressed.visibility_clusters, None);
        assert_eq!(compressed.mean_visible_fraction, None);
    }

    #[test]
    fn pvs_samples_both_ends_of_large_cluster_tables() {
        let clusters = 512i32;
        let header = 4 + 8 * clusters;
        let mut vis = clusters.to_le_bytes().to_vec();
        for i in 0..clusters {
            let offset = if i == 0 || i == clusters - 1 { header } else { header + 64 };
            vis.extend_from_slice(&offset.to_le_bytes());
            vis.extend_from_slice(&(-1i32).to_le_bytes());
        }
        vis.extend_from_slice(&[255; 64]);
        vis.extend_from_slice(&[0, 64]);
        let lump = LumpHeader { fileofs: 0, filelen: vis.len() as i32, version: 0, fourcc: [0; 4] };
        assert_eq!(visibility_stats(&vis, lump), Some((512, 2.0 / 256.0)));
    }

    #[test]
    fn pvs_rejects_bad_offsets_and_invalid_or_truncated_runs() {
        let read = |offset: i32, row: &[u8]| {
            let mut vis = 1i32.to_le_bytes().to_vec();
            vis.extend_from_slice(&offset.to_le_bytes());
            vis.extend_from_slice(&(12 + row.len() as i32).to_le_bytes());
            vis.extend_from_slice(row);
            vis.push(1); // PAS must never be consumed to complete a PVS row
            let lump = LumpHeader { fileofs: 0, filelen: vis.len() as i32, version: 0, fourcc: [0; 4] };
            visibility_stats(&vis, lump)
        };
        assert_eq!(read(12, &[1]), Some((1, 1.0)));
        for offset in [-1, 0, 11, 14, i32::MAX] {
            assert_eq!(read(offset, &[1]), None);
        }
        assert_eq!(read(12, &[0]), None);
        assert_eq!(read(12, &[0, 0]), None);
        assert_eq!(read(12, &[0, 2]), None);
    }

    #[test]
    fn test_verify_bsp_lighting_ldr_hdr_and_failure_cases() {
        let tmp = tempfile::tempdir().unwrap();
        let make_bsp = |name: &str, ldr_len: i32, hdr_len: i32, pak: &[u8]| -> PathBuf {
            let p = tmp.path().join(name);
            let mut b = vec![0u8; BSP_HEADER_LEN];
            b[0..4].copy_from_slice(b"VBSP");
            b[4..8].copy_from_slice(&20i32.to_le_bytes());
            let mut push_lump = |idx: usize, bytes: &[u8]| {
                if bytes.is_empty() {
                    return;
                }
                let ofs = b.len() as i32;
                let len = bytes.len() as i32;
                b.extend_from_slice(bytes);
                let h = 8 + idx * 16;
                b[h..h + 4].copy_from_slice(&ofs.to_le_bytes());
                b[h + 4..h + 8].copy_from_slice(&len.to_le_bytes());
            };
            push_lump(LUMP_LIGHTING, &vec![7u8; ldr_len as usize]);
            push_lump(LUMP_LIGHTING_HDR, &vec![9u8; hdr_len as usize]);
            push_lump(LUMP_PAKFILE, pak);
            std::fs::write(&p, b).unwrap();
            p
        };

        let valid_ldr = make_bsp("ldr_ok.bsp", 16, 0, &[]);
        let v = verify_bsp_lighting(&valid_ldr, false).unwrap();
        assert!(v.ok && v.ldr_lighting_bytes == 16 && v.hdr_lighting_bytes == 0);
        assert_eq!(v.visibility_bytes, 0);
        assert_eq!(v.visibility_clusters, None);
        assert_eq!(v.mean_visible_fraction, None);
        assert!(!verify_bsp_lighting(&valid_ldr, true).unwrap().ok);

        let valid_hdr = make_bsp("hdr_ok.bsp", 16, 24, &[]);
        let vh = verify_bsp_lighting(&valid_hdr, true).unwrap();
        assert!(vh.ok && vh.ldr_lighting_bytes == 16 && vh.hdr_lighting_bytes == 24);

        let empty_ldr = make_bsp("ldr_empty.bsp", 0, 0, &[]);
        assert!(!verify_bsp_lighting(&empty_ldr, false).unwrap().ok);

        let corrupt_pak = make_bsp("bad_pak.bsp", 16, 0, b"NOT_A_ZIP_ARCHIVE");
        let vc = verify_bsp_lighting(&corrupt_pak, false).unwrap();
        assert!(!vc.ok && vc.errors.iter().any(|e| e.contains("ZIP")));
    }

    #[test]
    fn test_adaptive_shadow_floor_and_idempotency() {
        let deep0 = adaptive_bgra_shadow_floor(0, 0, 0.0);
        let deep1 = adaptive_bgra_shadow_floor(0, 0, 1.0);
        let deep2 = adaptive_bgra_shadow_floor(0, 0, 2.0);
        assert!(deep0[0] > deep1[0] && deep1[0] > deep2[0]);

        let sky_lit = adaptive_bgra_shadow_floor(15, 0, 1.0);
        let blk_lit = adaptive_bgra_shadow_floor(0, 15, 1.0);
        assert!(sky_lit[0] > deep1[0]); // cooler sky floor raises B
        assert!(blk_lit[2] > deep1[2]); // warmer block floor raises R
        assert!(sky_lit[0] > blk_lit[0]);
        assert!(blk_lit[2] > sky_lit[2]);

        // Verify idempotency on a synthetic seam BSP with HybridLightGrid context.
        let tmp = tempfile::tempdir().unwrap();
        let norm_up = [0.0, 0.0, 1.0];
        let mesh_a = SynthMeshSpec {
            material: "maps/test/terrain",
            verts: vec![
                ([0.0, 0.0, 0.0], norm_up),
                ([32.0, 0.0, 0.0], norm_up),
                ([32.0, 32.0, 0.0], norm_up),
                ([0.0, 32.0, 0.0], norm_up),
            ],
            tris: vec![(0, 1, 2), (0, 2, 3)],
            colors_bgra: vec![[0, 0, 0, 255], [40, 40, 40, 255], [40, 40, 40, 255], [0, 0, 0, 255]],
        };
        let mesh_b = SynthMeshSpec {
            material: "maps/test/terrain",
            verts: vec![
                ([32.0, 0.0, 0.0], norm_up),
                ([64.0, 0.0, 0.0], norm_up),
                ([64.0, 32.0, 0.0], norm_up),
                ([32.0, 32.0, 0.0], norm_up),
            ],
            tris: vec![(0, 1, 2), (0, 2, 3)],
            colors_bgra: vec![[50, 50, 50, 255], [60, 60, 60, 255], [60, 60, 60, 255], [50, 50, 50, 255]],
        };
        let (_, vhv_a) = write_synth_model(tmp.path(), "models/t/a.mdl", 111, 48, &[mesh_a], false);
        let (_, vhv_b) = write_synth_model(tmp.path(), "models/t/b.mdl", 222, 48, &[mesh_b], false);
        let bsp = tmp.path().join("idemp.bsp");
        build_synth_bsp(
            &bsp,
            &[
                ("models/t/a.mdl", [0.0; 3], [0.0; 3]),
                ("models/t/b.mdl", [0.0; 3], [0.0; 3]),
            ],
            &[("sp_0.vhv", &vhv_a), ("sp_1.vhv", &vhv_b)],
        );

        let coords = crate::anvil::WorldCoords {
            min_x: 0,
            max_x: 4,
            min_y: 0,
            max_y: 4,
            min_z: -4,
            max_z: 4,
        };
        let light_grid = crate::mesher::lighting::HybridLightGrid {
            coords,
            origin_mc: [0.0, 0.0, 0.0],
            scale: 39.37,
            data: vec![0u8; coords.size_x() * coords.size_y() * coords.size_z()],
        };
        let ctx = VertexLightContext {
            light_grid: &light_grid,
            ao_strength: 1.0,
        };
        let r1 = stitch_bsp_static_prop_lighting_with_ctx(
            &bsp,
            &[tmp.path()],
            true,
            Some(ctx),
            None,
            |_| {},
        )
        .unwrap();
        assert!(r1.bsp_rewritten);
        assert_eq!(r1.ldr.as_ref().unwrap().max_rgb_after, 0);

        let r2 = stitch_bsp_static_prop_lighting_with_ctx(
            &bsp,
            &[tmp.path()],
            true,
            Some(ctx),
            None,
            |_| {},
        )
        .unwrap();
        assert!(!r2.bsp_rewritten, "second stitch pass must be idempotent");
        assert_eq!(r2.ldr.as_ref().unwrap().max_rgb_before, 0);
    }

    #[test]
    fn test_parse_vhv_ref_rejects_overlapping_mesh_ranges() {
        // 2 LOD0 meshes whose byte ranges overlap
        let mut data = vec![0u8; 40 + 2 * 28 + 32];
        data[0..4].copy_from_slice(&2i32.to_le_bytes()); // version 2
        data[8..12].copy_from_slice(&4i32.to_le_bytes()); // vertexFlags 4
        data[12..16].copy_from_slice(&4i32.to_le_bytes()); // vertexSize 4
        data[16..20].copy_from_slice(&8i32.to_le_bytes()); // vertexCount
        data[20..24].copy_from_slice(&2i32.to_le_bytes()); // numMeshes
        let hdr_end = 40i32 + 2 * 28;
        // mesh 0: 4 verts at hdr_end..hdr_end+16
        data[40 + 4..40 + 8].copy_from_slice(&4i32.to_le_bytes());
        data[40 + 8..40 + 12].copy_from_slice(&hdr_end.to_le_bytes());
        // mesh 1: 4 verts starting at hdr_end+8 (overlaps mesh 0!)
        data[68 + 4..68 + 8].copy_from_slice(&4i32.to_le_bytes());
        data[68 + 8..68 + 12].copy_from_slice(&(hdr_end + 8).to_le_bytes());
        let err = parse_vhv_ref(&data, None).unwrap_err();
        assert!(err.contains("overlap"), "got: {err}");
    }

    #[test]
    fn test_verify_bsp_lighting_with_models_missing_and_duplicate_vhv() {
        let tmp = tempfile::tempdir().unwrap();
        let norm_up = [0.0, 0.0, 1.0];
        let mesh = SynthMeshSpec {
            material: "maps/test/terrain",
            verts: vec![
                ([0.0, 0.0, 0.0], norm_up),
                ([16.0, 0.0, 0.0], norm_up),
                ([16.0, 16.0, 0.0], norm_up),
            ],
            tris: vec![(0, 1, 2)],
            colors_bgra: vec![[30, 30, 30, 255]; 3],
        };
        let (_, vhv) = write_synth_model(tmp.path(), "models/t/p.mdl", 77, 48, &[mesh], false);

        // Missing VHV must fail strict verification (ok == false)
        let bsp_missing = tmp.path().join("missing_vhv.bsp");
        build_synth_bsp(
            &bsp_missing,
            &[("models/t/p.mdl", [0.0; 3], [0.0; 3])],
            &[],
        );
        // Append non-empty LUMP_LIGHTING so only missing VHV triggers failure.
        let mut raw = std::fs::read(&bsp_missing).unwrap();
        let ofs = raw.len() as i32;
        raw.extend_from_slice(&[5u8; 16]);
        let h = 8 + LUMP_LIGHTING * 16;
        raw[h..h + 4].copy_from_slice(&ofs.to_le_bytes());
        raw[h + 4..h + 8].copy_from_slice(&16i32.to_le_bytes());
        std::fs::write(&bsp_missing, raw).unwrap();

        let v = verify_bsp_lighting_with_models(&bsp_missing, false, &[tmp.path()]).unwrap();
        assert!(!v.ok, "missing required VHV must fail verification");
        assert_eq!(v.expected_ldr_vhv, 1);
        assert_eq!(v.actual_ldr_vhv, 0);
        assert_eq!(v.missing_ldr_vhv, 1);

        // Present valid VHV must pass strict verification
        let bsp_ok = tmp.path().join("ok_vhv.bsp");
        build_synth_bsp(
            &bsp_ok,
            &[("models/t/p.mdl", [0.0; 3], [0.0; 3])],
            &[("sp_0.vhv", &vhv)],
        );
        let mut raw = std::fs::read(&bsp_ok).unwrap();
        let ofs = raw.len() as i32;
        raw.extend_from_slice(&[5u8; 16]);
        raw[h..h + 4].copy_from_slice(&ofs.to_le_bytes());
        raw[h + 4..h + 8].copy_from_slice(&16i32.to_le_bytes());
        std::fs::write(&bsp_ok, raw).unwrap();

        let v_ok = verify_bsp_lighting_with_models(&bsp_ok, false, &[tmp.path()]).unwrap();
        assert!(v_ok.ok, "errors: {:?}", v_ok.errors);
        assert_eq!(v_ok.actual_ldr_vhv, 1);
        assert_eq!(v_ok.missing_ldr_vhv, 0);
    }

    #[test]
    fn test_find_overlapping_aabb_pairs_sap_matches_bruteforce() {
        let mut state: u64 = 0x1234_5678_9abc_def0;
        let mut next_f32 = || -> f32 {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((state >> 40) as f32) / ((1u32 << 24) as f32)
        };
        let mut make_case = |n: usize, same_x: bool, vertical: bool| -> Vec<(usize, Aabb)> {
            let mut v = Vec::with_capacity(n);
            for i in 0..n {
                let x = if same_x { 10.0 } else { next_f32() * 100.0 };
                let y = if vertical { 10.0 } else { next_f32() * 100.0 };
                let z = if vertical { i as f32 * 0.8 } else { next_f32() * 100.0 };
                let sx = if same_x { 2.0 } else { 1.0 + next_f32() * 8.0 };
                let sy = if vertical { 2.0 } else { 1.0 + next_f32() * 8.0 };
                let sz = 1.0 + next_f32() * 4.0;
                v.push((
                    i,
                    Aabb {
                        min: [x, y, z],
                        max: [x + sx, y + sy, z + sz],
                    },
                ));
            }
            v
        };
        for &(n, same_x, vertical) in &[
            (10, false, false),
            (100, false, false),
            (500, true, false),
            (500, false, true),
            (1000, false, false),
        ] {
            let items = make_case(n, same_x, vertical);
            let sap: Vec<(usize, usize)> = find_overlapping_aabb_pairs_sap(&items, None)
                .unwrap()
                .into_iter()
                .map(|(a, b, _)| (a, b))
                .collect();
            let mut brute = Vec::new();
            for i in 0..items.len() {
                for j in (i + 1)..items.len() {
                    if items[i].1.intersect(items[j].1).is_some() {
                        brute.push((items[i].0, items[j].0));
                    }
                }
            }
            brute.sort_unstable();
            assert_eq!(sap, brute, "SAP mismatch for n={n} same_x={same_x} vertical={vertical}");
        }
    }

    #[test]
    #[ignore = "requires exported cave BSP"]
    fn test_audit_bsp_trigger_hurts_on_real_cave_v2() {
        let p = Path::new("target/fixtures/cave_192/maps/gm_test_cave_192.bsp");
        let rep = audit_bsp_trigger_hurts(p).unwrap();
        assert_eq!(rep.entity_count, 52);
        assert_eq!(rep.unique_brush_count, 787);
        assert_eq!(rep.duplicate_brush_refs, 0);
        assert!(rep.min_brushes_per_ent >= 1 && rep.max_brushes_per_ent <= 64);
    }

    #[test]
    #[ignore = "CLI audit harness invoked by v4 QA scripts"]
    fn run_cli_audit_harness() {
        let bsp_s = std::env::var("MCGM_AUDIT_BSP").expect("MCGM_AUDIT_BSP not set");
        let bsp = Path::new(&bsp_s);
        let expect_hdr = std::env::var("MCGM_AUDIT_HDR").is_ok_and(|v| v == "1" || v == "true");
        let roots_s = std::env::var("MCGM_AUDIT_ROOTS").unwrap_or_default();
        let root_paths: Vec<PathBuf> = roots_s
            .split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .collect();
        let root_refs: Vec<&Path> = root_paths.iter().map(PathBuf::as_path).collect();
        let out_dir = PathBuf::from(
            std::env::var("MCGM_AUDIT_OUT_DIR").expect("MCGM_AUDIT_OUT_DIR not set"),
        );
        std::fs::create_dir_all(&out_dir).unwrap();

        let mut cache = ModelGeometryCache::new();
        let bsp_val = verify_bsp_lighting_with_cache(bsp, expect_hdr, &root_refs, &mut cache)
            .expect("verify_bsp_lighting_with_cache failed");
        std::fs::write(
            out_dir.join("bsp_validation.json"),
            serde_json::to_string_pretty(&bsp_val).unwrap(),
        )
        .unwrap();

        let seam = audit_bsp_seams_independent_with_cache(bsp, &root_refs, &mut cache, None)
            .expect("audit_bsp_seams_independent_with_cache failed");
        std::fs::write(
            out_dir.join("seam_audit.json"),
            serde_json::to_string_pretty(&seam).unwrap(),
        )
        .unwrap();

        if let Ok(haz) = audit_bsp_trigger_hurts(bsp) {
            std::fs::write(
                out_dir.join("hazard_audit.json"),
                serde_json::to_string_pretty(&haz).unwrap(),
            )
            .unwrap();
        }
        if let Ok(vmf_s) = std::env::var("MCGM_AUDIT_VMF") {
            let vmf = Path::new(&vmf_s);
            if vmf.is_file() {
                let diff = compare_bsp_hazards_with_vmf(bsp, vmf)
                    .expect("compare_bsp_hazards_with_vmf failed");
                std::fs::write(
                    out_dir.join("hazard_diff.json"),
                    serde_json::to_string_pretty(&diff).unwrap(),
                )
                .unwrap();
            }
        }
        let cache_stats = cache.stats();
        std::fs::write(
            out_dir.join("model_cache_stats.json"),
            serde_json::to_string_pretty(&cache_stats).unwrap(),
        )
        .unwrap();
        println!(
            "AUDIT DONE: bsp_ok={} cache_loads={} cache_hits={} seam_lines={:?}",
            bsp_val.ok,
            cache_stats.disk_loads,
            cache_stats.cache_hits,
            seam.format_debug_lines()
        );
    }

    type SynthBox = ([f64; 3], [f64; 3]);
    type SynthBspEnt = (i32, i32, [f64; 3], Vec<SynthBox>);
    type SynthVmfEnt = (i32, i32, Vec<SynthBox>);

    /// Helper to build a minimal valid VBSP containing axis-aligned `trigger_hurt` brush entities.
    fn build_synth_hazard_bsp(
        bsp_path: &Path,
        bsp_version: i32,
        ents: &[SynthBspEnt],
        duplicate_last_brush: bool,
    ) {
        let mut bsp = vec![0u8; BSP_HEADER_LEN];
        bsp[0..4].copy_from_slice(b"VBSP");
        bsp[4..8].copy_from_slice(&bsp_version.to_le_bytes());

        let mut planes: Vec<u8> = Vec::new();
        let mut brushsides: Vec<u8> = Vec::new();
        let mut brushes: Vec<u8> = Vec::new();
        let mut leafbrushes: Vec<u8> = Vec::new();
        let mut leafs: Vec<u8> = Vec::new();
        let mut models: Vec<u8> = Vec::new();
        let mut ent_text = String::from("{\n\"classname\" \"worldspawn\"\n}\n");

        // Model 0 (worldspawn dummy)
        models.resize(48, 0);
        let leaf_stride = if bsp_version == 19 { 56usize } else { 32usize };
        let flb_ofs = if bsp_version == 19 { 48usize } else { 24usize };
        let nlb_ofs = if bsp_version == 19 { 50usize } else { 26usize };

        let mut brush_idx = 0usize;
        for (ei, (dmg, dtype, origin, boxes)) in ents.iter().enumerate() {
            let model_idx = ei + 1;
            let first_lb = leafbrushes.len() / 2;
            let mut count_lb = 0u16;
            for (bmin, bmax) in boxes {
                let first_side = brushsides.len() / 8;
                let normals: [([f32; 3], f32); 6] = [
                    ([1.0, 0.0, 0.0], (bmax[0] - origin[0]) as f32),
                    ([-1.0, 0.0, 0.0], (origin[0] - bmin[0]) as f32),
                    ([0.0, 1.0, 0.0], (bmax[1] - origin[1]) as f32),
                    ([0.0, -1.0, 0.0], (origin[1] - bmin[1]) as f32),
                    ([0.0, 0.0, 1.0], (bmax[2] - origin[2]) as f32),
                    ([0.0, 0.0, -1.0], (origin[2] - bmin[2]) as f32),
                ];
                for (n, d) in normals {
                    let pnum = (planes.len() / 20) as u16;
                    planes.extend_from_slice(&n[0].to_le_bytes());
                    planes.extend_from_slice(&n[1].to_le_bytes());
                    planes.extend_from_slice(&n[2].to_le_bytes());
                    planes.extend_from_slice(&d.to_le_bytes());
                    planes.extend_from_slice(&0i32.to_le_bytes());
                    brushsides.extend_from_slice(&pnum.to_le_bytes());
                    brushsides.extend_from_slice(&0i16.to_le_bytes());
                    brushsides.extend_from_slice(&0i16.to_le_bytes());
                    brushsides.extend_from_slice(&0u8.to_le_bytes());
                    brushsides.push(0u8);
                }
                brushes.extend_from_slice(&(first_side as i32).to_le_bytes());
                brushes.extend_from_slice(&6i32.to_le_bytes());
                brushes.extend_from_slice(&0i32.to_le_bytes());
                leafbrushes.extend_from_slice(&(brush_idx as u16).to_le_bytes());
                brush_idx += 1;
                count_lb += 1;
            }
            if duplicate_last_brush && ei == ents.len() - 1 && brush_idx >= 2 {
                leafbrushes.extend_from_slice(&0u16.to_le_bytes());
                count_lb += 1;
            }
            let l_base = leafs.len();
            leafs.resize(l_base + leaf_stride, 0);
            leafs[l_base + flb_ofs..l_base + flb_ofs + 2]
                .copy_from_slice(&(first_lb as u16).to_le_bytes());
            leafs[l_base + nlb_ofs..l_base + nlb_ofs + 2]
                .copy_from_slice(&count_lb.to_le_bytes());

            let headnode: i32 = !(ei as i32);
            let m_base = models.len();
            models.resize(m_base + 48, 0);
            models[m_base + 36..m_base + 40].copy_from_slice(&headnode.to_le_bytes());

            ent_text.push_str(&format!(
                "{{\n\"classname\" \"trigger_hurt\"\n\"model\" \"*{model_idx}\"\n\"damage\" \"{dmg}\"\n\"damagetype\" \"{dtype}\"\n\"origin\" \"{:.2} {:.2} {:.2}\"\n}}\n",
                origin[0], origin[1], origin[2]
            ));
        }
        ent_text.push('\0');

        let mut push_lump = |idx: usize, bytes: &[u8]| {
            let ofs = bsp.len() as i32;
            let len = bytes.len() as i32;
            bsp.extend_from_slice(bytes);
            while !bsp.len().is_multiple_of(4) {
                bsp.push(0);
            }
            let h = 8 + idx * 16;
            bsp[h..h + 4].copy_from_slice(&ofs.to_le_bytes());
            bsp[h + 4..h + 8].copy_from_slice(&len.to_le_bytes());
        };
        push_lump(LUMP_ENTITIES, ent_text.as_bytes());
        push_lump(LUMP_PLANES, &planes);
        push_lump(LUMP_NODES, &[]);
        push_lump(LUMP_LEAFS, &leafs);
        push_lump(LUMP_MODELS, &models);
        push_lump(LUMP_LEAFBRUSHES, &leafbrushes);
        push_lump(LUMP_BRUSHES, &brushes);
        push_lump(LUMP_BRUSHSIDES, &brushsides);
        std::fs::write(bsp_path, &bsp).unwrap();
    }

    fn format_vmf_hazard_box(bmin: [f64; 3], bmax: [f64; 3], indent: &str, nl: &str) -> String {
        let (x0, y0, z0) = (bmin[0], bmin[1], bmin[2]);
        let (x1, y1, z1) = (bmax[0], bmax[1], bmax[2]);
        let mut s = String::new();
        s.push_str(&format!("{indent}solid{nl}{indent}{{{nl}"));
        let faces = [
            format!("({x0} {y1} {z1}) ({x1} {y1} {z1}) ({x1} {y0} {z1})"),
            format!("({x0} {y0} {z0}) ({x1} {y0} {z0}) ({x1} {y1} {z0})"),
            format!("({x0} {y1} {z1}) ({x0} {y0} {z1}) ({x0} {y0} {z0})"),
            format!("({x1} {y1} {z0}) ({x1} {y0} {z0}) ({x1} {y0} {z1})"),
            format!("({x1} {y1} {z1}) ({x0} {y1} {z1}) ({x0} {y1} {z0})"),
            format!("({x1} {y0} {z0}) ({x0} {y0} {z0}) ({x0} {y0} {z1})"),
        ];
        for (i, pl) in faces.iter().enumerate() {
            s.push_str(&format!(
                "{indent}{indent}side{nl}{indent}{indent}{{{nl}{indent}{indent}{indent}\"id\" \"{i}\"{nl}{indent}{indent}{indent}\"plane\" \"{pl}\"{nl}{indent}{indent}}}{nl}"
            ));
        }
        s.push_str(&format!("{indent}}}{nl}"));
        s
    }

    fn build_synth_vmf(
        ents: &[SynthVmfEnt],
        indent: &str,
        nl: &str,
    ) -> String {
        let mut s = format!("world{nl}{{{nl}{indent}\"classname\" \"worldspawn\"{nl}}}{nl}");
        for (dmg, dt, boxes) in ents {
            s.push_str(&format!(
                "entity{nl}{{{nl}{indent}\"classname\" \"trigger_hurt\"{nl}{indent}\"damage\" \"{dmg}\"{nl}{indent}\"damagetype\" \"{dt}\"{nl}"
            ));
            for &(mn, mx) in boxes {
                s.push_str(&format_vmf_hazard_box(mn, mx, indent, nl));
            }
            s.push_str(&format!("}}{nl}"));
        }
        s
    }

    #[test]
    fn test_hazard_compare_comprehensive_matrix() {
        let tmp = tempfile::tempdir().unwrap();
        let b1 = ([0.0, 0.0, 0.0], [32.0, 32.0, 16.0]);
        let b2 = ([64.0, 0.0, 0.0], [96.0, 32.0, 16.0]);
        let b3 = ([-12000.0, -12000.0, 200.0], [-11960.0, -11960.0, 240.0]);
        let bsp = tmp.path().join("h.bsp");
        let vmf = tmp.path().join("h.vmf");

        // 1. Exact match (LF + tabs)
        build_synth_hazard_bsp(&bsp, 20, &[(20, 8, [0.0; 3], vec![b1, b2]), (5, 1, [0.0; 3], vec![b3])], false);
        std::fs::write(&vmf, build_synth_vmf(&[(20, 8, vec![b1, b2]), (5, 1, vec![b3])], "\t", "\n")).unwrap();
        let d = compare_bsp_hazards_with_vmf(&bsp, &vmf).unwrap();
        assert!(d.ok && d.missing == 0 && d.extra == 0 && d.vmf_brushes == 3 && d.bsp_unique_brushes == 3);

        // 2. CRLF + 4-space indentation + reordered entities & solids
        std::fs::write(&vmf, build_synth_vmf(&[(5, 1, vec![b3]), (20, 8, vec![b2, b1])], "    ", "\r\n")).unwrap();
        let d = compare_bsp_hazards_with_vmf(&bsp, &vmf).unwrap();
        assert!(d.ok && d.missing == 0 && d.extra == 0);

        // 3. BSP v19 leaf stride compatibility
        let bsp19 = tmp.path().join("h19.bsp");
        build_synth_hazard_bsp(&bsp19, 19, &[(20, 8, [0.0; 3], vec![b1, b2])], false);
        std::fs::write(&vmf, build_synth_vmf(&[(20, 8, vec![b1, b2])], "\t", "\n")).unwrap();
        assert!(compare_bsp_hazards_with_vmf(&bsp19, &vmf).unwrap().ok);

        // 4. Missing solid
        std::fs::write(&vmf, build_synth_vmf(&[(20, 8, vec![b1, b2]), (5, 1, vec![b3]), (5, 1, vec![([100.0, 0.0, 0.0], [110.0, 10.0, 10.0])])], "\t", "\n")).unwrap();
        let d = compare_bsp_hazards_with_vmf(&bsp, &vmf).unwrap();
        assert!(!d.ok && d.missing == 1 && d.extra == 0);

        // 5. Extra solid
        std::fs::write(&vmf, build_synth_vmf(&[(20, 8, vec![b1, b2])], "\t", "\n")).unwrap();
        let d = compare_bsp_hazards_with_vmf(&bsp, &vmf).unwrap();
        assert!(!d.ok && d.missing == 0 && d.extra == 1);

        // 6. Altered geometry
        let b1_moved = ([1.0, 0.0, 0.0], [33.0, 32.0, 16.0]);
        std::fs::write(&vmf, build_synth_vmf(&[(20, 8, vec![b1_moved, b2]), (5, 1, vec![b3])], "\t", "\n")).unwrap();
        let d = compare_bsp_hazards_with_vmf(&bsp, &vmf).unwrap();
        assert!(!d.ok && d.missing == 1 && d.extra == 1);

        // 7. Altered damage & damage_type
        std::fs::write(&vmf, build_synth_vmf(&[(25, 8, vec![b1, b2]), (5, 1, vec![b3])], "\t", "\n")).unwrap();
        assert!(!compare_bsp_hazards_with_vmf(&bsp, &vmf).unwrap().ok);
        std::fs::write(&vmf, build_synth_vmf(&[(20, 4, vec![b1, b2]), (5, 1, vec![b3])], "\t", "\n")).unwrap();
        assert!(!compare_bsp_hazards_with_vmf(&bsp, &vmf).unwrap().ok);

        // 8. Reused/duplicate brush reference in BSP
        let bsp_dup = tmp.path().join("h_dup.bsp");
        build_synth_hazard_bsp(&bsp_dup, 20, &[(20, 8, [0.0; 3], vec![b1]), (20, 8, [0.0; 3], vec![b2])], true);
        std::fs::write(&vmf, build_synth_vmf(&[(20, 8, vec![b1, b2])], "\t", "\n")).unwrap();
        let d_dup = compare_bsp_hazards_with_vmf(&bsp_dup, &vmf).unwrap();
        assert!(!d_dup.ok && d_dup.duplicate_brush_refs == 1);

        // 9. Empty sets
        let bsp_empty = tmp.path().join("h_empty.bsp");
        build_synth_hazard_bsp(&bsp_empty, 20, &[], false);
        std::fs::write(&vmf, build_synth_vmf(&[], "\t", "\n")).unwrap();
        assert!(compare_bsp_hazards_with_vmf(&bsp_empty, &vmf).unwrap().ok);

        // 10. Malformed VMF
        std::fs::write(&vmf, "entity\n{\n\"classname\" \"trigger_hurt\"\n").unwrap();
        assert!(compare_bsp_hazards_with_vmf(&bsp, &vmf).is_err());

        // 11. Corrupt BSP
        let bsp_bad = tmp.path().join("h_bad.bsp");
        std::fs::write(&bsp_bad, b"NOT_VBSP_DATA").unwrap();
        assert!(audit_bsp_trigger_hurts(&bsp_bad).is_err());
    }

    #[test]
    fn test_independent_seam_audit_t_junction_and_large_neg_coords() {
        let tmp = tempfile::tempdir().unwrap();
        // Large negative world coords (-14000, -14000, 0) with a T-junction:
        // Prop A has one long edge from (0,0,0) -> (0,80,0) (colors 40 -> 120).
        // Prop B has two quads meeting at midpoint (0,40,0) (color 200 — obvious seam!).
        let n = [0.0, 0.0, 1.0];
        let (v_a, _) = write_synth_model(
            tmp.path(),
            "models/t/tj_a.mdl",
            1201,
            48,
            &[SynthMeshSpec {
                material: "tile_01",
                verts: vec![
                    ([-80.0, 0.0, 0.0], n),
                    ([0.0, 0.0, 0.0], n),
                    ([0.0, 80.0, 0.0], n),
                    ([-80.0, 80.0, 0.0], n),
                ],
                tris: vec![(0, 1, 2), (0, 2, 3)],
                colors_bgra: vec![
                    [40, 40, 40, 255],
                    [40, 40, 40, 255],
                    [120, 120, 120, 255],
                    [120, 120, 120, 255],
                ],
            }],
            false,
        );
        let (v_b, _) = write_synth_model(
            tmp.path(),
            "models/t/tj_b.mdl",
            1202,
            48,
            &[SynthMeshSpec {
                material: "tile_01",
                verts: vec![
                    ([0.0, 0.0, 0.0], n),
                    ([80.0, 0.0, 0.0], n),
                    ([80.0, 40.0, 0.0], n),
                    ([0.0, 40.0, 0.0], n),
                    ([80.0, 80.0, 0.0], n),
                    ([0.0, 80.0, 0.0], n),
                ],
                tris: vec![(0, 1, 2), (0, 2, 3), (3, 2, 4), (3, 4, 5)],
                colors_bgra: vec![
                    [40, 40, 40, 255],
                    [40, 40, 40, 255],
                    [80, 80, 80, 255],
                    [200, 200, 200, 255], // T-junction midpoint seam!
                    [120, 120, 120, 255],
                    [120, 120, 120, 255],
                ],
            }],
            false,
        );
        let origin = [-14000.0, -14000.0, 0.0];
        let bsp = tmp.path().join("tj.bsp");
        build_synth_bsp(
            &bsp,
            &[("models/t/tj_a.mdl", origin, [0.0; 3]), ("models/t/tj_b.mdl", origin, [0.0; 3])],
            &[("sp_0.vhv", &v_a), ("sp_1.vhv", &v_b)],
        );

        let before = audit_bsp_seams_independent(&bsp, &[tmp.path()], None).unwrap();
        let bp = before.ldr.unwrap();
        assert_eq!(bp.checked_t_junctions, 1, "expected 1 T-junction detected");
        assert!(bp.severe_mismatches >= 1 && bp.max_rgb_delta > 50);

        let rep = stitch_bsp_static_prop_lighting(&bsp, &[tmp.path()], false, None, |_| {}).unwrap();
        assert_eq!(rep.ldr.unwrap().t_junctions_fixed, 1);

        let after = audit_bsp_seams_independent(&bsp, &[tmp.path()], None).unwrap();
        let ap = after.ldr.unwrap();
        assert_eq!(ap.checked_t_junctions, 1);
        assert_eq!(ap.max_rgb_delta, 0);

        // Repeat stitch must be 100% idempotent
        let rep2 = stitch_bsp_static_prop_lighting(&bsp, &[tmp.path()], false, None, |_| {}).unwrap();
        assert!(!rep2.bsp_rewritten);
    }

    #[test]
    fn test_order_independence_and_permuted_model_determinism() {
        let tmp = tempfile::tempdir().unwrap();
        let (v0, _) = write_synth_model(
            tmp.path(),
            "models/t/o0.mdl",
            1301,
            48,
            &[SynthMeshSpec {
                material: "tile_01",
                verts: floor_quad(-40.0, 0.0, 0.0, 40.0, 0.0),
                tris: vec![(0, 1, 2), (0, 2, 3)],
                colors_bgra: vec![[31, 61, 91, 255]; 4],
            }],
            false,
        );
        let (v1, _) = write_synth_model(
            tmp.path(),
            "models/t/o1.mdl",
            1302,
            48,
            &[SynthMeshSpec {
                material: "tile_01",
                verts: floor_quad(0.0, 40.0, 0.0, 40.0, 0.0),
                tris: vec![(0, 1, 2), (0, 2, 3)],
                colors_bgra: vec![[123, 87, 45, 255]; 4],
            }],
            false,
        );
        let bsp_fwd = tmp.path().join("fwd.bsp");
        let bsp_rev = tmp.path().join("rev.bsp");
        build_synth_bsp(
            &bsp_fwd,
            &[("models/t/o0.mdl", [0.0; 3], [0.0; 3]), ("models/t/o1.mdl", [0.0; 3], [0.0; 3])],
            &[("sp_0.vhv", &v0), ("sp_1.vhv", &v1)],
        );
        build_synth_bsp(
            &bsp_rev,
            &[("models/t/o1.mdl", [0.0; 3], [0.0; 3]), ("models/t/o0.mdl", [0.0; 3], [0.0; 3])],
            &[("sp_0.vhv", &v1), ("sp_1.vhv", &v0)],
        );
        stitch_bsp_static_prop_lighting(&bsp_fwd, &[tmp.path()], false, None, |_| {}).unwrap();
        stitch_bsp_static_prop_lighting(&bsp_rev, &[tmp.path()], false, None, |_| {}).unwrap();
        assert_eq!(
            read_vhv_colors_from_bsp(&bsp_fwd, "sp_0.vhv")[1],
            read_vhv_colors_from_bsp(&bsp_rev, "sp_1.vhv")[1]
        );
    }

    #[test]
    fn test_malformed_mdl_vvd_vtx_vhv_no_panic() {
        assert!(parse_mdl(b"BAD").is_err());
        assert!(parse_vvd(b"IDSV\x04\x00\x00\x00", 0).is_err());
        assert!(parse_vtx_all_lods(b"BAD", 48, 0, &[]).is_err());
        assert!(parse_vhv_all_lods(b"BAD", None).is_err());
        // Huge fake num_meshes in VHV must error without allocating
        let mut fake = vec![0u8; 40];
        fake[0..4].copy_from_slice(&2i32.to_le_bytes());
        fake[8..12].copy_from_slice(&4i32.to_le_bytes());
        fake[12..16].copy_from_slice(&4i32.to_le_bytes());
        fake[16..20].copy_from_slice(&10i32.to_le_bytes());
        fake[20..24].copy_from_slice(&i32::MAX.to_le_bytes());
        assert!(parse_vhv_all_lods(&fake, None).is_err());
    }

    #[test]
    fn test_multi_lod_vhv_parsing() {
        // Synthetic VHV with LOD0 (4 verts) and LOD1 (2 verts)
        let mut vhv = vec![0u8; 40 + 2 * 28];
        vhv[0..4].copy_from_slice(&2i32.to_le_bytes());
        vhv[4..8].copy_from_slice(&42i32.to_le_bytes());
        vhv[8..12].copy_from_slice(&4i32.to_le_bytes());
        vhv[12..16].copy_from_slice(&4i32.to_le_bytes());
        vhv[16..20].copy_from_slice(&6i32.to_le_bytes());
        vhv[20..24].copy_from_slice(&2i32.to_le_bytes());
        let o0 = vhv.len();
        vhv.extend_from_slice(&[100u8; 16]);
        let o1 = vhv.len();
        vhv.extend_from_slice(&[200u8; 8]);
        vhv[40..44].copy_from_slice(&0i32.to_le_bytes());
        vhv[44..48].copy_from_slice(&4i32.to_le_bytes());
        vhv[48..52].copy_from_slice(&(o0 as i32).to_le_bytes());
        vhv[68..72].copy_from_slice(&1i32.to_le_bytes());
        vhv[72..76].copy_from_slice(&2i32.to_le_bytes());
        vhv[76..80].copy_from_slice(&(o1 as i32).to_le_bytes());

        let by_lod = parse_vhv_all_lods(&vhv, Some(42)).unwrap();
        assert_eq!(by_lod.len(), 2);
        assert_eq!(by_lod[&0][0].num_vertexes, 4);
        assert_eq!(by_lod[&1][0].num_vertexes, 2);
    }

    #[test]
    fn test_thin_double_sided_wall_and_shadow_cliff_preserved() {
        let tmp = tempfile::tempdir().unwrap();
        let n_up = [0.0, 0.0, 1.0];
        let n_negx = [-1.0, 0.0, 0.0];
        let n_posx = [1.0, 0.0, 0.0];

        // (a) Dark interior floor (x <= 0, rgb=30) with its -X wall face at x=0
        let (v_int, _) = write_synth_model(
            tmp.path(),
            "models/t/room_int.mdl",
            1401,
            48,
            &[
                SynthMeshSpec {
                    material: "tile_01",
                    verts: floor_quad(-40.0, 0.0, 0.0, 40.0, 0.0),
                    tris: vec![(0, 1, 2), (0, 2, 3)],
                    colors_bgra: vec![[30, 30, 30, 255]; 4],
                },
                SynthMeshSpec {
                    material: "tile_01",
                    verts: vec![
                        ([0.0, 0.0, 0.0], n_negx),
                        ([0.0, 40.0, 0.0], n_negx),
                        ([0.0, 40.0, 40.0], n_negx),
                        ([0.0, 0.0, 40.0], n_negx),
                    ],
                    tris: vec![(0, 1, 2), (0, 2, 3)],
                    colors_bgra: vec![[25, 25, 25, 255]; 4],
                },
            ],
            false,
        );
        // (b) Bright exterior floor (x >= 0, rgb=200) with its +X wall face at x=0
        let (v_ext, _) = write_synth_model(
            tmp.path(),
            "models/t/room_ext.mdl",
            1402,
            48,
            &[
                SynthMeshSpec {
                    material: "tile_01",
                    verts: floor_quad(0.0, 40.0, 0.0, 40.0, 0.0),
                    tris: vec![(0, 1, 2), (0, 2, 3)],
                    colors_bgra: vec![[200, 200, 200, 255]; 4],
                },
                SynthMeshSpec {
                    material: "tile_01",
                    verts: vec![
                        ([0.0, 0.0, 0.0], n_posx),
                        ([0.0, 40.0, 0.0], n_posx),
                        ([0.0, 40.0, 40.0], n_posx),
                        ([0.0, 0.0, 40.0], n_posx),
                    ],
                    tris: vec![(0, 1, 2), (0, 2, 3)],
                    colors_bgra: vec![[210, 210, 210, 255]; 4],
                },
            ],
            false,
        );
        let bsp_wall = tmp.path().join("thin_wall.bsp");
        build_synth_bsp(
            &bsp_wall,
            &[
                ("models/t/room_int.mdl", [0.0; 3], [0.0; 3]),
                ("models/t/room_ext.mdl", [0.0; 3], [0.0; 3]),
            ],
            &[("sp_0.vhv", &v_int), ("sp_1.vhv", &v_ext)],
        );
        let rep = stitch_bsp_static_prop_lighting(&bsp_wall, &[tmp.path()], false, None, |_| {})
            .unwrap();
        let s = rep.ldr.unwrap();
        assert_eq!(s.matched_groups, 0, "double-sided thin wall must block floor blending");
        assert!(s.skip_reasons.separating_wall > 0);
        assert_eq!(read_vhv_colors_from_bsp(&bsp_wall, "sp_0.vhv")[1], [30, 30, 30, 255]);
        assert_eq!(read_vhv_colors_from_bsp(&bsp_wall, "sp_1.vhv")[0], [200, 200, 200, 255]);

        // (c) Sharp T-junction shadow cliff (edge spans 20 -> 200, midpoint vertex sits on shadow=20)
        let (v_cliff_a, _) = write_synth_model(
            tmp.path(),
            "models/t/cliff_a.mdl",
            1403,
            48,
            &[SynthMeshSpec {
                material: "tile_01",
                verts: vec![
                    ([-80.0, 0.0, 0.0], n_up),
                    ([0.0, 0.0, 0.0], n_up),
                    ([0.0, 80.0, 0.0], n_up),
                    ([-80.0, 80.0, 0.0], n_up),
                ],
                tris: vec![(0, 1, 2), (0, 2, 3)],
                colors_bgra: vec![
                    [20, 20, 20, 255],
                    [20, 20, 20, 255],
                    [200, 200, 200, 255],
                    [200, 200, 200, 255],
                ],
            }],
            false,
        );
        let (v_cliff_b, _) = write_synth_model(
            tmp.path(),
            "models/t/cliff_b.mdl",
            1404,
            48,
            &[SynthMeshSpec {
                material: "tile_01",
                verts: vec![
                    ([0.0, 0.0, 0.0], n_up),
                    ([80.0, 0.0, 0.0], n_up),
                    ([80.0, 40.0, 0.0], n_up),
                    ([0.0, 40.0, 0.0], n_up),
                    ([80.0, 80.0, 0.0], n_up),
                    ([0.0, 80.0, 0.0], n_up),
                ],
                tris: vec![(0, 1, 2), (0, 2, 3), (3, 2, 4), (3, 4, 5)],
                colors_bgra: vec![
                    [20, 20, 20, 255],
                    [20, 20, 20, 255],
                    [20, 20, 20, 255],
                    [20, 20, 20, 255], // intentional shadow side matching edge endpoint 20
                    [200, 200, 200, 255],
                    [200, 200, 200, 255],
                ],
            }],
            false,
        );
        let bsp_cliff = tmp.path().join("shadow_cliff.bsp");
        build_synth_bsp(
            &bsp_cliff,
            &[
                ("models/t/cliff_a.mdl", [0.0; 3], [0.0; 3]),
                ("models/t/cliff_b.mdl", [0.0; 3], [0.0; 3]),
            ],
            &[("sp_0.vhv", &v_cliff_a), ("sp_1.vhv", &v_cliff_b)],
        );
        let rc = stitch_bsp_static_prop_lighting(&bsp_cliff, &[tmp.path()], false, None, |_| {})
            .unwrap();
        assert_eq!(rc.ldr.unwrap().t_junctions_fixed, 0, "sharp T-junction shadow cliff must be preserved");
        assert_eq!(read_vhv_colors_from_bsp(&bsp_cliff, "sp_1.vhv")[3], [20, 20, 20, 255]);
    }

    #[test]
    fn test_cancellation_mid_stitch_and_audit_and_corrupt_zip() {
        let tmp = tempfile::tempdir().unwrap();
        let bsp = tmp.path().join("bad_zip.bsp");
        let mut raw = vec![0u8; BSP_HEADER_LEN];
        raw[0..4].copy_from_slice(b"VBSP");
        raw[4..8].copy_from_slice(&20i32.to_le_bytes());
        let l_ofs = raw.len() as i32;
        raw.extend_from_slice(&[1u8; 16]);
        raw[8 + LUMP_LIGHTING * 16..8 + LUMP_LIGHTING * 16 + 4]
            .copy_from_slice(&l_ofs.to_le_bytes());
        raw[8 + LUMP_LIGHTING * 16 + 4..8 + LUMP_LIGHTING * 16 + 8]
            .copy_from_slice(&16i32.to_le_bytes());
        let p_ofs = raw.len() as i32;
        raw.extend_from_slice(b"CORRUPT_ZIP_DATA");
        raw[8 + LUMP_PAKFILE * 16..8 + LUMP_PAKFILE * 16 + 4]
            .copy_from_slice(&p_ofs.to_le_bytes());
        raw[8 + LUMP_PAKFILE * 16 + 4..8 + LUMP_PAKFILE * 16 + 8]
            .copy_from_slice(&16i32.to_le_bytes());
        std::fs::write(&bsp, &raw).unwrap();

        let v = verify_bsp_lighting_with_models(&bsp, false, &[tmp.path()]).unwrap();
        assert!(!v.ok && v.errors.iter().any(|e| e.contains("ZIP")));

        let cancelled = AtomicBool::new(true);
        let err_s = stitch_bsp_static_prop_lighting_with_ctx(
            &bsp,
            &[tmp.path()],
            false,
            None,
            Some(&cancelled),
            |_| {},
        )
        .unwrap_err();
        assert!(err_s.contains("cancelled"), "got: {err_s}");

        let err_a = audit_bsp_seams_independent(&bsp, &[tmp.path()], Some(&cancelled)).unwrap_err();
        assert!(err_a.contains("cancelled"), "got: {err_a}");
    }
}
