#![cfg_attr(not(test), windows_subsystem = "windows")]
#[cfg(not(windows))]
compile_error!("MCGM only supports Windows 10+ (Win32 GUI and Windows Source Engine SDK tools).");

mod anvil;
mod assets;
mod atlas;
mod block_catalog;
mod bsp_lighting;
mod cli;
mod collision;
mod compiler;
mod filter;
mod glua;
mod gui;
mod gui_filters;
mod gui_map;
mod instances;
mod mesher;
mod packs;
mod project;
mod skybox;
mod smd_writer;
mod snapshot;
mod spawn;
mod terrain;
mod terrain_materials;
mod vmf_builder;
mod world_map;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod visual_tests;

use crate::anvil::{load_world_region, WorldCoords};
use crate::assets::{AssetIndex, ResolvedBlockModel};
use crate::atlas::{
    build_sign_atlas_with_assets, build_texture_atlas, collect_animated_materials,
    compute_atlas_cache_hash_with_assets, export_door_textures, load_atlas_cache_meta,
    save_atlas_cache_meta, FontRenderer,
};
use crate::cli::CliArgs;
use crate::compiler::{
    compile_bsp_map_cancellable_with_diag, detect_minecraft_saves,
    detect_tools_and_save, load_tool_paths, run_env_check,
    write_addon_metadata, ToolPaths,
};
use crate::glua::{
    install_atmosphere_files_full, install_cloud_files_with_atmosphere, install_mc_physics_files,
    install_parkour_marker_files, MapAtmosphereLuaConfig,
};
use crate::gui::{run_gui_with_config, GuiLaunchConfig, UiLang};
use crate::mesher::{
    compute_world_origin_mc, extract_features_and_requests_with_lights, extract_parkour_markers,
    mc_point_to_source, optimize_grass_overlay_models,
    MeshStats, MesherOptions,
};
use crate::skybox::{
    generate_cloud_fade_mask, generate_minecraft_skybox_named, palette_for_style,
    skybox_name_for_map,
};
use crate::smd_writer::{
    emit_chunk_smds_and_qcs_deferred_secondary, emit_regional_collision_artifacts,
};
use crate::vmf_builder::{
    build_vmf_checked_with_options, compute_fog_and_clip_distances, VmfAtmosphereOptions,
    VmfBuildParams,
};
use clap::{parser::ValueSource, CommandFactory, FromArgMatches};
use rayon::prelude::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

#[derive(Debug, Clone)]
pub struct PipelineOptions {
    pub world_dir: PathBuf,
    pub coords: WorldCoords,
    pub dimension: String,
    pub name: String,
    pub category: String,
    pub map_name: String,
    pub output_dir: PathBuf,
    pub config_path: Option<PathBuf>,
    pub import_to_gmod: bool,
    pub export_vmf: bool,
    pub lighting_style: String,
    pub hq_light: bool,
    pub resource_packs: packs::Selection,
    pub strict: bool,
    pub fast_vrad: bool,
    pub mc_physics: bool,
    pub force_vmf_brushes: bool,
    pub scale: f64,
    pub chunk_size: usize,
    pub max_workers: usize,
    pub max_convex: usize,
    pub reuse_cache: bool,
    pub cancel_flag: Option<Arc<AtomicBool>>,
    pub debug_log: Option<PathBuf>,
    pub mod_snapshot: Option<PathBuf>,
    pub cloud_mode: String,
    pub fog_mode: String,
    pub view_distance_blocks: u32,
    pub cloud_smooth_fade: bool,
    pub cull_hidden_faces: bool,
    pub optimize_grass_snow: bool,
    pub optimize_distant_foliage: bool,
    pub foliage_distance_blocks: u32,
    pub remove_sealed_cavities: bool,
    pub ao_strength: f32,
    pub brightness: f32,
    pub saturation: f32,
    pub block_filter: filter::BlockFilterConfig,
    pub spawn: spawn::SpawnConfig,
    pub optimization_profile: String,
    pub terrain_mode: crate::terrain::TerrainMode,
    pub water_mode: String,
    pub vertical_chunk_size: usize,
    pub seal_cut_boundaries: bool,
    pub foliage_quality: String,
    pub full_height: bool,
    pub multi_map: bool,
    pub tile_size: usize,
}

impl Default for PipelineOptions {
    fn default() -> Self {
        Self {
            world_dir: PathBuf::new(),
            coords: WorldCoords {
                min_x: -64,
                min_y: -64,
                min_z: -64,
                max_x: 64,
                max_y: 128,
                max_z: 64,
            },
            dimension: "overworld".to_string(),
            name: "mc_export".to_string(),
            category: "custom_mc".to_string(),
            map_name: "gm_mc_export".to_string(),
            output_dir: PathBuf::from("output"),
            config_path: None,
            import_to_gmod: true,
            export_vmf: false,
            lighting_style: "minecraft".to_string(),
            hq_light: false,
            resource_packs: None,
            strict: false,
            fast_vrad: false,
            mc_physics: true,
            force_vmf_brushes: false,
            scale: 39.37,
            chunk_size: 32,
            max_workers: 0,
            max_convex: 0,
            reuse_cache: false,
            cancel_flag: None,
            debug_log: None,
            mod_snapshot: None,
            cloud_mode: "animated".to_string(),
            fog_mode: "auto".to_string(),
            view_distance_blocks: 0,
            cloud_smooth_fade: true,
            cull_hidden_faces: true,
            optimize_grass_snow: true,
            optimize_distant_foliage: true,
            foliage_distance_blocks: 0,
            remove_sealed_cavities: false,
            ao_strength: 1.0,
            brightness: 1.0,
            saturation: 1.0,
            block_filter: filter::BlockFilterConfig::default(),
            spawn: spawn::SpawnConfig::default(),
            optimization_profile: "auto".to_string(),
            terrain_mode: Default::default(),
            water_mode: "auto".to_string(),
            vertical_chunk_size: 0,
            seal_cut_boundaries: false,
            foliage_quality: "fancy".to_string(),
            full_height: false,
            multi_map: false,
            tile_size: 0,
        }
    }
}

impl PipelineOptions {
    fn effective_coords(&self) -> WorldCoords {
        let mut coords = self.coords.normalized();
        if self.full_height {
            coords.min_y = -64;
            coords.max_y = 319;
        }
        coords
    }

    fn saved_lighting(
        &self,
        coords: WorldCoords,
        scale: f64,
        filters: &filter::FilterApplyStats,
    ) -> Result<Option<anvil::AnvilLightVolume>, String> {
        // Saved light describes the original emitters and occluders, before filtering.
        if filters.removed_voxels > 0 || filters.replaced_voxels > 0 {
            return Ok(None);
        }
        anvil::read_world_light_volume(&self.world_dir, &self.dimension, coords, scale).map(Some)
    }
}

pub fn resolve_optimization_profile(
    opts: &PipelineOptions,
    coords: WorldCoords,
) -> (
    crate::collision::WaterMode,
    usize,
    crate::atlas::FoliageQuality,
    bool,
) {
    let span_x = coords.size_x();
    let span_y = coords.size_y();
    let span_z = coords.size_z();
    let prof = opts.optimization_profile.trim().to_ascii_lowercase();
    match prof.as_str() {
        "quality" => (
            if opts.water_mode.eq_ignore_ascii_case("auto") {
                crate::collision::WaterMode::Hybrid
            } else {
                crate::collision::WaterMode::from_str_lossy(&opts.water_mode)
            },
            opts.vertical_chunk_size,
            crate::atlas::FoliageQuality::Fancy,
            opts.seal_cut_boundaries,
        ),
        "balanced" => (
            if opts.water_mode.eq_ignore_ascii_case("auto") {
                crate::collision::WaterMode::Hybrid
            } else {
                crate::collision::WaterMode::from_str_lossy(&opts.water_mode)
            },
            if opts.vertical_chunk_size > 0 {
                opts.vertical_chunk_size
            } else if span_y > 192 {
                64
            } else {
                0
            },
            crate::atlas::FoliageQuality::Fancy,
            opts.seal_cut_boundaries,
        ),
        "large-world" | "large_world" | "large" => (
            if opts.water_mode.eq_ignore_ascii_case("auto") {
                crate::collision::WaterMode::Runtime
            } else {
                crate::collision::WaterMode::from_str_lossy(&opts.water_mode)
            },
            if opts.vertical_chunk_size > 0 {
                opts.vertical_chunk_size
            } else if span_y > 128 {
                64
            } else {
                0
            },
            crate::atlas::FoliageQuality::Fast,
            opts.seal_cut_boundaries,
        ),
        _ => (
            crate::collision::WaterMode::from_str_lossy(&opts.water_mode),
            if opts.vertical_chunk_size > 0 {
                opts.vertical_chunk_size
            } else if span_x * span_z >= 256 * 256 && span_y >= 192 {
                64
            } else {
                0
            },
            crate::atlas::FoliageQuality::from_str_lossy(&opts.foliage_quality),
            opts.seal_cut_boundaries,
        ),
    }
}

pub fn choose_auto_tile_size(scale: f64) -> usize {
    let eff = if scale.is_finite() && scale > 0.0 { scale } else { 39.37 };
    // Keep each tile well within Source ±16384 HU coordinate budget (~24000 HU max span)
    ((24000.0 / eff).floor() as usize).clamp(128, 384)
}

pub fn compute_multi_map_tiles(
    coords: WorldCoords,
    scale: f64,
    explicit_tile_size: usize,
) -> Vec<(usize, usize, WorldCoords)> {
    let norm = coords.normalized();
    let tile = if explicit_tile_size > 0 {
        explicit_tile_size.max(32)
    } else {
        choose_auto_tile_size(scale)
    };
    let sx = norm.size_x();
    let sz = norm.size_z();
    let cols = sx.div_ceil(tile).max(1);
    let rows = sz.div_ceil(tile).max(1);
    let mut out = Vec::with_capacity(cols * rows);
    for r in 0..rows {
        let z0 = norm.min_z + (r * tile) as i32;
        let z1 = (z0 + tile as i32 - 1).min(norm.max_z);
        for c in 0..cols {
            let x0 = norm.min_x + (c * tile) as i32;
            let x1 = (x0 + tile as i32 - 1).min(norm.max_x);
            out.push((
                r,
                c,
                WorldCoords {
                    min_x: x0,
                    min_y: norm.min_y,
                    min_z: z0,
                    max_x: x1,
                    max_y: norm.max_y,
                    max_z: z1,
                },
            ));
        }
    }
    out
}

fn compute_sky_roof_grid(
    grid: &crate::anvil::VoxelGrid,
    origin_mc: [f64; 3],
    scale: f64,
) -> crate::glua::SkyRoofGrid {
    let c = grid.coords;
    let sx = c.size_x();
    let sy = c.size_y();
    let sz = c.size_z();
    let step = 4usize;
    let nx = sx.div_ceil(step).max(1);
    let ny = sz.div_ceil(step).max(1);
    let cell_hu = (step as f64) * scale;
    let origin_x = ((c.min_x as f64) - origin_mc[0]) * scale;
    let origin_y = -((c.max_z as f64 + 1.0) - origin_mc[2]) * scale;
    let mut heights_z = vec![-100_000i32; nx * ny];
    let solid_pal: Vec<bool> = grid
        .palette
        .iter()
        .map(|bs| !bs.is_air && !bs.is_water_tag && bs.short_name() != "lava")
        .collect();
    for iz in 0..ny {
        let gz = (iz * step + step / 2).min(sz.saturating_sub(1));
        for ix in 0..nx {
            let gx = (ix * step + step / 2).min(sx.saturating_sub(1));
            let mut top_z = -100_000i32;
            for gy in (0..sy).rev() {
                let pid = grid.blocks[(gy * sz + gz) * sx + gx] as usize;
                if solid_pal[pid] {
                    let wy = (c.min_y + gy as i32) as f64;
                    top_z = (((wy - origin_mc[1]) * scale).round()) as i32;
                    break;
                }
            }
            // Source Y is -MC_Z, so row 0 in Source Y corresponds to max_z..
            let row_y = ny - 1 - iz;
            heights_z[row_y * nx + ix] = top_z;
        }
    }
    crate::glua::SkyRoofGrid {
        origin_x,
        origin_y,
        cell_hu,
        nx,
        ny,
        heights_z,
    }
}

pub fn resolve_debug_log_path(
    explicit: Option<&Path>,
    env_override: Option<&str>,
    work_dir: &Path,
) -> PathBuf {
    if let Some(p) = explicit {
        if !p.as_os_str().is_empty() {
            return p.to_path_buf();
        }
    }
    if let Some(env_s) = env_override {
        let trimmed = env_s.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    work_dir.join("mcgm_debug.log")
}

struct DebugLogFile {
    writer: Option<std::io::BufWriter<std::fs::File>>,
}

impl DebugLogFile {
    fn open(path: &Path) -> Self {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            let _ = std::fs::create_dir_all(parent);
        }
        let writer = std::fs::File::create(path)
            .ok()
            .map(std::io::BufWriter::new);
        Self { writer }
    }

    fn write_line(&mut self, elapsed_secs: f64, msg: &str) {
        use std::io::Write;
        if let Some(ref mut w) = self.writer {
            if writeln!(w, "[+{:7.2}s] {}", elapsed_secs, msg).is_ok() {
                let _ = w.flush();
            }
        }
    }
}

pub const EXIT_CODE_SUCCESS: i32 = 0;
pub const EXIT_CODE_FAILED: i32 = 1;
pub const EXIT_CODE_PARTIAL_SUCCESS: i32 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportOutcomeStatus {
    Success,
    PartialSuccess,
}

impl ExportOutcomeStatus {
    pub fn status_tag(self) -> &'static str {
        match self {
            Self::Success => "SUCCESS",
            Self::PartialSuccess => "PARTIAL_SUCCESS",
        }
    }

    pub fn exit_code(self) -> i32 {
        match self {
            Self::Success => EXIT_CODE_SUCCESS,
            Self::PartialSuccess => EXIT_CODE_PARTIAL_SUCCESS,
        }
    }
}

#[derive(Debug, Clone)]
pub struct PipelineSummary {
    pub warnings: Vec<String>,
    pub bsp_path: PathBuf,
    pub gma_path: Option<PathBuf>,
    pub gma_error: Option<String>,
    pub chunk_count: usize,
    pub door_count: usize,
    pub total_secs: f64,
    pub stage_timings: Vec<(String, f64)>,
    pub mod_snapshot_report: Option<crate::snapshot::SnapshotApplyReport>,
}

impl PipelineSummary {
    pub fn outcome_status(&self) -> ExportOutcomeStatus {
        if self.gma_error.is_some() || !self.warnings.is_empty() {
            ExportOutcomeStatus::PartialSuccess
        } else {
            ExportOutcomeStatus::Success
        }
    }

    pub fn status_log_line(&self) -> String {
        match self.outcome_status() {
            ExportOutcomeStatus::Success => format!("Status: {}", self.outcome_status().status_tag()),
            ExportOutcomeStatus::PartialSuccess if self.gma_error.is_some() => format!(
                "Status: {} (BSP compiled, GMA failed)",
                self.outcome_status().status_tag()
            ),
            ExportOutcomeStatus::PartialSuccess => format!(
                "Status: {} ({})",
                self.outcome_status().status_tag(),
                self.warnings.join("; ")
            ),
        }
    }

    pub fn format_cli_report(&self) -> String {
        let base = match (&self.outcome_status(), &self.gma_error) {
            (ExportOutcomeStatus::PartialSuccess, Some(err)) => format!(
                "Export partially complete (PARTIAL_SUCCESS): BSP ready at {}, but creating new GMA addon failed: {}",
                self.bsp_path.display(),
                err
            ),
            (ExportOutcomeStatus::PartialSuccess, None) => format!(
                "Export partially complete (PARTIAL_SUCCESS): BSP ready at {}",
                self.bsp_path.display()
            ),
            (ExportOutcomeStatus::Success, _) => {
                format!("Export complete: {}", self.bsp_path.display())
            }
        };
        if let Some(ref rep) = self.mod_snapshot_report {
            format!("{}\n{}", base, rep.format_log_line())
        } else {
            base
        }
    }
}

fn resolve_config_path(explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = explicit {
        return Some(p.to_path_buf());
    }
    let cwd_cfg = PathBuf::from("config.json");
    if cwd_cfg.is_file() {
        return Some(cwd_cfg);
    }
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("config.json")))
        .filter(|p| p.is_file())
}

fn is_valid_world_dir(dir: &Path) -> bool {
    dir.is_dir()
        && (dir.join("level.dat").is_file()
            || dir.join("region").is_dir()
            || dir.join("DIM-1").join("region").is_dir()
            || dir.join("DIM1").join("region").is_dir()
            || dir.join("dimensions").is_dir())
}

fn auto_select_world(tools: &ToolPaths) -> Option<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(ref wp) = tools.world_path {
        roots.push(wp.clone());
    }
    roots.extend(detect_minecraft_saves());
    if let Ok(cwd) = std::env::current_dir() {
        roots.push(cwd.join("world"));
        roots.push(cwd.join("saves").join("world"));
        roots.push(cwd.join("input").join("world"));
    }

    for cand in roots {
        if is_valid_world_dir(&cand) {
            return Some(cand);
        }
        // If cand is a saves/ directory containing world subdirectories, pick newest valid save
        if cand.is_dir() {
            let mut sub_worlds: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
            if let Ok(rd) = std::fs::read_dir(&cand) {
                for ent in rd.flatten() {
                    let sub = ent.path();
                    if is_valid_world_dir(&sub) {
                        let mtime = sub
                            .join("level.dat")
                            .metadata()
                            .and_then(|m| m.modified())
                            .unwrap_or(std::time::UNIX_EPOCH);
                        sub_worlds.push((mtime, sub));
                    }
                }
            }
            sub_worlds.sort_by_key(|a| std::cmp::Reverse(a.0));
            if let Some((_, best)) = sub_worlds.into_iter().next() {
                return Some(best);
            }
        }
    }
    None
}

pub fn resolve_addon_and_work_dirs(output_dir: &Path, name: &str) -> (PathBuf, PathBuf) {
    let base_output_dir = if output_dir.is_relative() {
        std::env::current_dir()
            .map(|cwd| cwd.join(output_dir))
            .unwrap_or_else(|_| output_dir.to_path_buf())
    } else {
        output_dir.to_path_buf()
    };
    let matches_name = base_output_dir
        .file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|f| f.eq_ignore_ascii_case(name));
    let addon_dir = if matches_name {
        base_output_dir.clone()
    } else {
        base_output_dir.join(name)
    };
    let work_dir = if matches_name {
        match base_output_dir
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
        {
            Some(p) if !p.join("_work").join(name).starts_with(&addon_dir) => {
                p.join("_work").join(name)
            }
            _ => std::env::temp_dir().join("mcgm_work").join(name),
        }
    } else {
        base_output_dir.join("_work").join(name)
    };
    (addon_dir, work_dir)
}

#[derive(Debug, Clone)]
pub struct SourceLimitEstimate {
    pub macro_chunks: usize,
    pub est_static_props: usize,
    pub span_hu: [f64; 3],
    pub est_peak_ram_mb: f64,
    pub est_gma_mb: f64,
    pub warnings: Vec<String>,
}

/// Estimates Source Engine bounds, prop counts, peak RAM, and GMA size before heavy compilation.
pub fn estimate_source_engine_limits(
    span_x: usize,
    span_y: usize,
    span_z: usize,
    scale: f64,
    chunk_size: usize,
    water_pools: usize,
) -> SourceLimitEstimate {
    let cs = chunk_size.max(1);
    let macro_chunks = span_x.div_ceil(cs) * span_z.div_ceil(cs);
    let region_cells = span_x.div_ceil(cs * 4) * span_z.div_ceil(cs * 4);
    // Main chunk prop + ~0.25 translucent + ~5 regional secondary collision props per 4x4 cell
    let est_static_props = macro_chunks + (macro_chunks / 4) + region_cells * 5;
    let span_hu = [
        span_x as f64 * scale,
        span_z as f64 * scale,
        span_y as f64 * scale,
    ];
    let voxels = (span_x as f64) * (span_y as f64) * (span_z as f64);
    // Voxel grid (~3 bytes/voxel) + collision + meshing + atlas overhead
    let est_peak_ram_mb = (voxels * 5.5) / (1024.0 * 1024.0) + 180.0;
    let est_gma_mb = ((macro_chunks as f64) * 1.15 + 12.0).max(4.0);

    let mut warnings = Vec::new();
    let max_horiz_hu = span_hu[0].max(span_hu[1]);
    if max_horiz_hu > 28_000.0 {
        warnings.push(format!(
            "Horizontal span {:.0} HU approaches Source Engine ±16384 HU world limit (consider smaller region or lower scale)",
            max_horiz_hu
        ));
    }
    if span_hu[2] > 28_000.0 {
        warnings.push(format!(
            "Vertical span {:.0} HU approaches Source Engine ±16384 HU height limit",
            span_hu[2]
        ));
    }
    if est_static_props > 3500 {
        warnings.push(format!(
            "Estimated ~{} static props is close to Source Engine 4096 prop_static limit (increase chunk_size)",
            est_static_props
        ));
    }
    if water_pools > 1024 {
        warnings.push(format!(
            "{} water pools exceed VMF water brush cap (1024); excess pools will use zone-only swimming",
            water_pools
        ));
    }
    SourceLimitEstimate {
        macro_chunks,
        est_static_props,
        span_hu,
        est_peak_ram_mb,
        est_gma_mb,
        warnings,
    }
}

/// Returns `(current_working_set_mib, peak_working_set_mib)` for the current process on Windows.
pub fn query_process_memory_mb() -> (f64, f64) {
    #[repr(C)]
    #[allow(non_snake_case)]
    struct ProcessMemoryCounters {
        cb: u32,
        PageFaultCount: u32,
        PeakWorkingSetSize: usize,
        WorkingSetSize: usize,
        QuotaPeakPagedPoolUsage: usize,
        QuotaPagedPoolUsage: usize,
        QuotaPeakNonPagedPoolUsage: usize,
        QuotaNonPagedPoolUsage: usize,
        PagefileUsage: usize,
        PeakPagefileUsage: usize,
    }
    extern "system" {
        fn GetCurrentProcess() -> *mut std::ffi::c_void;
        fn K32GetProcessMemoryInfo(
            process: *mut std::ffi::c_void,
            ppsmem_counters: *mut ProcessMemoryCounters,
            cb: u32,
        ) -> i32;
    }
    let mut pmc = std::mem::MaybeUninit::<ProcessMemoryCounters>::zeroed();
    let cb = std::mem::size_of::<ProcessMemoryCounters>() as u32;
    unsafe {
        (*pmc.as_mut_ptr()).cb = cb;
        let ok = K32GetProcessMemoryInfo(GetCurrentProcess(), pmc.as_mut_ptr(), cb);
        if ok != 0 {
            let pmc = pmc.assume_init();
            let cur = pmc.WorkingSetSize as f64 / (1024.0 * 1024.0);
            let peak = pmc.PeakWorkingSetSize as f64 / (1024.0 * 1024.0);
            return (cur, peak);
        }
    }
    (0.0, 0.0)
}

pub fn resolve_adaptive_chunk_size(explicit_chunk_size: usize, span_x: usize, span_z: usize) -> usize {
    if explicit_chunk_size > 0 {
        return explicit_chunk_size.clamp(16, 128);
    }
    let max_span = span_x.max(span_z);
    if max_span >= 512 {
        48
    } else {
        32
    }
}

pub fn resolve_effective_workers(explicit_workers: usize) -> usize {
    if explicit_workers > 0 {
        return explicit_workers.clamp(1, 32);
    }
    let cpu_cap = std::thread::available_parallelism()
        .map(|n| n.get().min(16))
        .unwrap_or(4);
    // Cap workers by available physical RAM (~512 MiB headroom per StudioMDL worker)
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut mem: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    mem.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    let ram_cap = if unsafe { GlobalMemoryStatusEx(&mut mem) } != 0 {
        let avail_mb = (mem.ullAvailPhys / (1024 * 1024)) as usize;
        (avail_mb / 512).clamp(2, 16)
    } else {
        cpu_cap
    };
    cpu_cap.min(ram_cap).max(1)
}

pub fn resolve_effective_max_convex(cli_override: usize, config_value: usize) -> usize {
    if cli_override > 0 {
        cli_override
    } else if config_value > 64 {
        config_value
    } else {
        compiler::DEFAULT_MAX_CONVEX_PIECES
    }
}

/// Caps per-model StudioMDL `$concave` hull count to avoid Valve StudioMDL's
/// super-linear (~O(N^2)) IVP physics compile bottleneck on large regional models,
/// while never exceeding `eff_max_convex` and scaling up on huge worlds to keep
/// total static prop count safely below Source's 4096 limit.
pub fn resolve_studiomdl_collision_batch_limit(
    eff_max_convex: usize,
    estimated_chunks: usize,
) -> usize {
    const DEFAULT_COL_BATCH_MAX: usize = 2048;
    let base_cap = std::env::var("MCGM_COL_BATCH_MAX")
        .ok()
        .and_then(|s| s.trim().parse::<usize>().ok())
        .filter(|&v| v >= 64)
        .unwrap_or(DEFAULT_COL_BATCH_MAX);
    if eff_max_convex <= base_cap {
        return eff_max_convex;
    }
    if estimated_chunks.saturating_mul(4) > 2400 {
        return eff_max_convex;
    }
    base_cap
}

pub fn run_export_pipeline(
    mut opts: PipelineOptions,
    mut on_progress: impl FnMut(u32, &str),
) -> Result<PipelineSummary, String> {
    let t_total = Instant::now();
    opts.name = cli::sanitize_safe_name(&opts.name, "mc_export");
    opts.map_name = cli::sanitize_safe_name(&opts.map_name, "gm_mc_export");
    opts.category = cli::sanitize_safe_category(&opts.category);
    let asset_category = compiler::scoped_map_category(&opts.category, &opts.map_name);
    let (addon_dir, work_dir) = resolve_addon_and_work_dirs(&opts.output_dir, &opts.name);
    std::fs::create_dir_all(&addon_dir).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&work_dir).map_err(|e| e.to_string())?;

    let env_dbg = std::env::var("MCGM_DEBUG_LOG").ok();
    let debug_log_path = resolve_debug_log_path(
        opts.debug_log.as_deref(),
        env_dbg.as_deref(),
        &work_dir,
    );
    let dbg_log = std::sync::Arc::new(Mutex::new(DebugLogFile::open(&debug_log_path)));
    if let Ok(mut g) = dbg_log.lock() {
        g.write_line(
            0.0,
            &format!(
                "=== MCGM Export Debug Log ===\n  world={} dim={} coords=({},{},{})..({},{},{})\n  map={} name={} category={} scale={} chunk_size={}\n  hq_light={} fast_vrad={} reuse_cache={} import_to_gmod={} force_vmf_brushes={}",
                opts.world_dir.display(),
                opts.dimension,
                opts.coords.min_x,
                opts.coords.min_y,
                opts.coords.min_z,
                opts.coords.max_x,
                opts.coords.max_y,
                opts.coords.max_z,
                opts.map_name,
                opts.name,
                opts.category,
                opts.scale,
                opts.chunk_size,
                opts.hq_light,
                opts.fast_vrad,
                opts.reuse_cache,
                opts.import_to_gmod,
                opts.force_vmf_brushes
            ),
        );
    }
    println!("[DEBUG] Writing live debug log: {}", debug_log_path.display());
    let _ = std::io::Write::flush(&mut std::io::stdout());

    let mut timings = Vec::new();

    let check_cancel = || -> Result<(), String> {
        if let Some(ref flag) = opts.cancel_flag {
            if flag.load(Ordering::Relaxed) {
                return Err("Export cancelled by user.".to_string());
            }
        }
        Ok(())
    };

    macro_rules! emit {
        ($pct:expr, $msg:expr) => {{
            let m: &str = $msg;
            if let Ok(mut g) = dbg_log.lock() {
                g.write_line(t_total.elapsed().as_secs_f64(), &format!("[{:>3}%] {}", $pct, m));
            }
            println!("[{:>3}%] {}", $pct, m);
            let _ = std::io::Write::flush(&mut std::io::stdout());
            on_progress($pct, m);
        }};
    }

    check_cancel()?;

    let config_cand = resolve_config_path(opts.config_path.as_deref());
    let tools = load_tool_paths(config_cand.as_deref());
    if let Ok(mut g) = dbg_log.lock() {
        g.write_line(
            t_total.elapsed().as_secs_f64(),
            &format!(
                "Tools: vbsp={} vvis={} vrad={} studiomdl={} vtfcmd={} game_dir={}",
                tools.vbsp.display(),
                tools.vvis.display(),
            tools.vrad.display(),
            tools.studiomdl.display(),
            tools.vtfcmd.display(),
            tools.game_dir.display()
        ),
        );
    }

    let eff_scale = if opts.scale.is_finite() && opts.scale > 0.0 {
        opts.scale
    } else {
        tools.scale_factor
    };
    let norm_coords = opts.effective_coords();
    let (eff_water_mode, eff_vert_chunk, eff_foliage_quality, eff_seal_cut) =
        resolve_optimization_profile(&opts, norm_coords);
    let eff_chunk_size = resolve_adaptive_chunk_size(
        opts.chunk_size,
        norm_coords.size_x(),
        norm_coords.size_z(),
    );
    let eff_max_convex = resolve_effective_max_convex(opts.max_convex, tools.max_convex_pieces);
    let col_batch_limit = {
        let cs = eff_chunk_size.max(1);
        let nx = norm_coords.size_x().div_ceil(cs).max(1);
        let nz = norm_coords.size_z().div_ceil(cs).max(1);
        resolve_studiomdl_collision_batch_limit(eff_max_convex, nx.saturating_mul(nz))
    };
    let eff_max_workers = resolve_effective_workers(opts.max_workers);
    let pre_est = estimate_source_engine_limits(
        norm_coords.size_x(),
        norm_coords.size_y(),
        norm_coords.size_z(),
        eff_scale,
        eff_chunk_size,
        0,
    );
    emit!(
        1,
        &format!(
            "[Preflight] Region {}x{}x{} (Y {}..{}), {:.0}x{:.0}x{:.0} HU, chunks={}, profile={}, water={}, vert_chunk={}, foliage={:?}, seal_cut={}, est_RAM={:.0}MB, est_GMA={:.0}MB",
            norm_coords.size_x(),
            norm_coords.size_y(),
            norm_coords.size_z(),
            norm_coords.min_y,
            norm_coords.max_y,
            pre_est.span_hu[0],
            pre_est.span_hu[1],
            pre_est.span_hu[2],
            pre_est.macro_chunks,
            opts.optimization_profile,
            eff_water_mode.as_str(),
            eff_vert_chunk,
            eff_foliage_quality,
            eff_seal_cut,
            pre_est.est_peak_ram_mb,
            pre_est.est_gma_mb
        )
    );
    for w in &pre_est.warnings {
        emit!(1, &format!("[Limits] Warning: {}", w));
    }

    // Stage 1: Parse Anvil .mca + NBT in parallel with Vanilla/Mod JAR discovery
    check_cancel()?;
    emit!(1, "Parsing Minecraft Anvil regions and indexing JAR assets...");
    let t0 = Instant::now();
    let packs = packs::resolve(Some(&opts.world_dir), &opts.resource_packs)?;
    for (i, path) in packs.iter().enumerate() {
        emit!(1, &format!("[Assets] Resource pack #{}: {}", i + 1, path.display()));
    }
    let (grid_res, assets) = rayon::join(
        || load_world_region(&opts.world_dir, &opts.dimension, norm_coords, eff_scale),
        || AssetIndex::discover_with_hint(
            tools.vanilla_jar.as_deref(),
            Some(&opts.world_dir),
            &[],
            &packs,
            opts.resource_packs.is_some(),
            Some(&work_dir.join("vanilla-jar.hint")),
        ),
    );
    let mut assets = assets?;
    let (mut grid, issues) = grid_res?;
    let fstats = filter::apply_block_filters(&mut grid, &opts.block_filter);
    if !opts.block_filter.is_empty() {
        emit!(
            5,
            &format!(
                "[Filter] Removed {} voxels ({} states), replaced {} voxels ({} states)",
                fstats.removed_voxels,
                fstats.removed_states,
                fstats.replaced_voxels,
                fstats.replaced_states
            )
        );
    }
    let mut warnings = Vec::new();
    if !issues.is_empty() {
        for issue in &issues {
            emit!(5, &format!("[Anvil] {issue}"));
        }
        let message = format!("Anvil: {} error(s), first: {}", issues.len(), issues[0]);
        if opts.strict {
            return Err(message);
        }
        warnings.push(message);
    }
    let biome_colormaps = assets.load_biome_colormaps();
    if biome_colormaps.grass.is_some() || biome_colormaps.foliage.is_some() {
        emit!(
            5,
            &format!(
                "Loaded Minecraft biome colormaps (grass={}, foliage={}, dry_foliage={})",
                biome_colormaps.grass.is_some(),
                biome_colormaps.foliage.is_some(),
                biome_colormaps.dry_foliage.is_some()
            )
        );
    }
    let mod_snapshot = if let Some(ref snap_path) = opts.mod_snapshot {
        let mut snap = crate::snapshot::LoadedModSnapshot::load_and_validate(
            snap_path,
            &grid.coords,
            &opts.dimension,
        )?;
        snap.register_textures(&mut assets);
        let snap_line = snap.report.format_log_line();
        emit!(5, &snap_line);
        for sample in &snap.report.partial_or_fallback_samples {
            emit!(5, &format!("Snapshot detail: {}", sample));
        }
        Some(snap)
    } else {
        None
    };
    let dt_anvil = t0.elapsed().as_secs_f64();
    timings.push(("Anvil Parse".to_string(), dt_anvil));
    emit!(
        5,
        &format!(
            "Loaded region {}x{}x{} ({:.2}M voxels, {} unique states, {} signs) in {:.2}s",
            grid.coords.size_x(),
            grid.coords.size_y(),
            grid.coords.size_z(),
            grid.blocks.len() as f64 / 1_000_000.0,
            grid.palette.len(),
            grid.signs.len(),
            dt_anvil
        )
    );

    // Stage 2: Resolve Blockstates/Models in parallel
    check_cancel()?;
    emit!(6, "Resolving block models and extracting map features...");
    let t1 = Instant::now();
    let mut resolved_models: Vec<ResolvedBlockModel> = grid
        .palette
        .par_iter()
        .map(|bs| assets.resolve_block_model(bs))
        .collect();
    let optimized_grass_overlays = if opts.optimize_grass_snow {
        optimize_grass_overlay_models(&grid.palette, &mut resolved_models) as u64
    } else {
        0
    };
    let origin_mc = compute_world_origin_mc(&grid);
    let parkour_markers = extract_parkour_markers(&grid, origin_mc, eff_scale);
    let anvil_lights = match opts.saved_lighting(grid.coords, eff_scale, &fstats) {
        Ok(Some(vol)) => {
            emit!(
                12,
                &format!(
                    "[Lighting] Anvil saved light: sections={} sky={} ({:.0}%) block={} ({:.0}%) invalid={}",
                    vol.meta.sections_total,
                    vol.meta.sections_with_sky,
                    vol.meta.sky_coverage_ratio() * 100.0,
                    vol.meta.sections_with_block,
                    vol.meta.block_coverage_ratio() * 100.0,
                    vol.meta.sections_invalid
                )
            );
            Some(vol)
        }
        Ok(None) => {
            emit!(12, "[Lighting] Filters changed blocks. Recomputing light from voxels.");
            None
        }
        Err(e) => {
            emit!(
                12,
                &format!("[Lighting] Anvil light read skipped ({}); using voxel fallback", e)
            );
            None
        }
    };
    let (_, world_spawn_mc) = crate::anvil::read_level_player_and_world_spawn(&opts.world_dir);
    let configured_spawn_mc = spawn::resolve_configured_spawn_mc(&grid, &opts.spawn, world_spawn_mc);
    let (mut features, mut tex_requests) = extract_features_and_requests_with_lights(
        &grid,
        &resolved_models,
        origin_mc,
        eff_scale,
        Some(&biome_colormaps),
        mod_snapshot.as_ref(),
        !matches!(
            snapshot::normalize_snapshot_dimension(&opts.dimension),
            "minecraft:the_nether" | "minecraft:the_end"
        ),
        anvil_lights.as_ref(),
        configured_spawn_mc,
    );
    drop(anvil_lights);
    emit!(15, &features.light_report.format_summary_line());
    for w in &features.light_report.warnings {
        emit!(15, &format!("[Lighting] Warning: {}", w));
    }
    if let Some(ref snap) = mod_snapshot {
        tex_requests.extend(snap.collect_tex_requests());
    }
    let mod_compat = crate::snapshot::build_mod_compatibility_report(
        &grid,
        &resolved_models,
        &assets,
        mod_snapshot.as_ref(),
    );
    let mod_compat_path = work_dir.join("mod_compatibility_report.json");
    let _ = mod_compat.save_json(&mod_compat_path);
    for line in mod_compat.format_summary_lines() {
        emit!(9, &line);
    }
    // VRAD++ interpolates AO between prop vertices. Applying voxel AO as
    // well would add a second, constant shadow across entire faces.
    features.ambient_occlusion = opts.lighting_style.eq_ignore_ascii_case("minecraft")
        && !compiler::is_pp_exe(&tools.vrad)
        && opts.ao_strength > 0.0;
    let dt_assets = t1.elapsed().as_secs_f64();
    timings.push(("Assets & Models".to_string(), dt_assets));
    emit!(
        9,
        &format!(
            "Resolved {} models ({} textures, {} lights, {} doors, {} buttons, {} parkour markers) in {:.2}s",
            resolved_models.len(),
            tex_requests.len(),
            features.lights.len(),
            features.doors.len(),
            features.buttons.len(),
            parkour_markers.len(),
            dt_assets
        )
    );

    // Stage 3: Build Texture Atlas, Sign Atlas, Door Textures, Water, Preview & Skybox in parallel
    check_cancel()?;
    emit!(10, "Building texture atlas, sign atlas, animated textures & skybox...");
    let t2 = Instant::now();
    let eff_cloud_mode = if matches!(
        opts.lighting_style.trim().to_ascii_lowercase().as_str(),
        "nether" | "end"
    ) {
        "off".to_string()
    } else {
        opts.cloud_mode.clone()
    };
    let eff_ao_strength = opts.ao_strength.clamp(0.0, 2.0);
    let (eff_brightness, eff_saturation, has_color_grade) =
        crate::atlas::normalize_color_grade(opts.brightness, opts.saturation);

    let atlas_hash8 = compute_atlas_cache_hash_with_assets(
        &tex_requests,
        &assets,
        eff_scale,
        &opts.lighting_style,
        8,
        eff_brightness,
        eff_saturation,
    );
    let atlas_png = work_dir.join(format!("atlas_{}.png", atlas_hash8));
    let atlas_meta = work_dir.join(format!("atlas_{}.json", atlas_hash8));
    let leaves_atlas_png = work_dir.join(format!(
        "atlas_leaves_{}_{}.png",
        atlas_hash8,
        if eff_foliage_quality == crate::atlas::FoliageQuality::Fast { "fast" } else { "fancy" }
    ));
    let sign_png = work_dir.join("sign_atlas.png");
    let door_png_dir = work_dir.join("doors");
    let water_png_dir = work_dir.join("water");
    let sky_name = skybox_name_for_map(&opts.map_name, &opts.lighting_style);
    let sky_png_dir = work_dir.join("skybox");

    let mut atlas_opt = None;
    let mut atlas_cache_hit = false;
    let mut sign_atlas_opt = None;
    let mut atlas_save_res: Result<(), String> = Ok(());
    let mut sign_save_res: Result<(), String> = Ok(());
    let mut door_pngs = std::collections::HashMap::new();
    let mut water_res: Result<(PathBuf, PathBuf), String> = Err("uninitialized".to_string());
    let mut map_preview_512 = image::RgbaImage::new(1, 1);
    let mut sky_res: Result<Vec<(String, PathBuf)>, String> = Err("uninitialized".to_string());
    let mut cloud_mask_res: Result<PathBuf, String> = Err("uninitialized".to_string());
    let cloud_mask_png = work_dir.join("mcgm_cloud_fade.png");
    let mut anim_res = (std::collections::HashMap::new(), Vec::new());

    rayon::scope(|s| {
        s.spawn(|_| {
            if opts.reuse_cache
                && crate::atlas::is_valid_png_file(&atlas_png)
                && atlas_meta.is_file()
            {
                if let Ok(mut cached_atlas) = load_atlas_cache_meta(&atlas_meta) {
                    if eff_foliage_quality == crate::atlas::FoliageQuality::Fancy {
                        let _ = std::fs::copy(&atlas_png, &leaves_atlas_png);
                    } else if !crate::atlas::is_valid_png_file(&leaves_atlas_png) {
                        if let Ok(dyn_img) = image::open(&atlas_png) {
                            let mut limg = dyn_img.to_rgba8();
                            crate::atlas::apply_fast_leaves_alpha_in_place(
                                &mut limg,
                                &cached_atlas.rects,
                                cached_atlas.width,
                                cached_atlas.height,
                            );
                            let _ = crate::atlas::save_png_fast(&limg, &leaves_atlas_png);
                        }
                    }
                    cached_atlas.image = image::RgbaImage::new(0, 0);
                    atlas_cache_hit = true;
                    atlas_opt = Some(cached_atlas);
                    return;
                }
            }
            let mut a = build_texture_atlas(&tex_requests, &assets, 8);
            if has_color_grade {
                crate::atlas::apply_visual_grade(&mut a.image, eff_brightness, eff_saturation);
            }
            let png_res = crate::atlas::save_png_fast(&a.image, &atlas_png);
            let leaves_res = if png_res.is_ok() {
                if eff_foliage_quality == crate::atlas::FoliageQuality::Fast {
                    crate::atlas::apply_fast_leaves_alpha_in_place(
                        &mut a.image,
                        &a.rects,
                        a.width,
                        a.height,
                    );
                    crate::atlas::save_png_fast(&a.image, &leaves_atlas_png)
                } else {
                    std::fs::copy(&atlas_png, &leaves_atlas_png)
                        .map(|_| ())
                        .map_err(|e| e.to_string())
                }
            } else {
                Ok(())
            };
            let meta_res = if png_res.is_ok() && leaves_res.is_ok() {
                save_atlas_cache_meta(&a, &atlas_meta, 8)
            } else {
                Ok(())
            };
            a.image = image::RgbaImage::new(0, 0);
            atlas_save_res = png_res.and(leaves_res).and(meta_res);
            atlas_opt = Some(a);
        });
        s.spawn(|_| {
            anim_res = collect_animated_materials(&tex_requests, &assets);
        });
        s.spawn(|_| {
            let mut sa = if grid.signs.is_empty() {
                build_sign_atlas_with_assets(&grid, &assets, &FontRenderer::default())
            } else {
                let font = FontRenderer::from_assets(&assets);
                build_sign_atlas_with_assets(&grid, &assets, &font)
            };
            sign_save_res = crate::atlas::save_png_fast(&sa.image, &sign_png);
            sa.image = image::RgbaImage::new(0, 0);
            sign_atlas_opt = Some(sa);
        });
        s.spawn(|_| {
            door_pngs = export_door_textures(&features.door_block_names, &assets, &door_png_dir);
        });
        s.spawn(|_| {
            water_res = compiler::export_animated_water_textures(&assets, &water_png_dir);
        });
        s.spawn(|_| {
            map_preview_512 = compiler::render_orthographic_map_preview(
                &grid,
                &assets,
                &opts.map_name,
                &opts.lighting_style,
            );
        });
        s.spawn(|_| {
            sky_res = generate_minecraft_skybox_named(
                &opts.lighting_style,
                &sky_png_dir,
                &sky_name,
            );
        });
        s.spawn(|_| {
            cloud_mask_res = generate_cloud_fade_mask(&cloud_mask_png);
        });
    });

    drop(assets);
    drop(tex_requests);
    atlas_save_res?;
    sign_save_res?;
    let atlas = atlas_opt.unwrap();
    let sign_atlas = sign_atlas_opt.unwrap();
    let (water_still_png, water_flow_png) = water_res?;
    let skybox_pngs = sky_res?;
    let cloud_mask_png = cloud_mask_res?;
    let (mut anim_lookup, mut anim_entries) = anim_res;
    let animated_count = anim_entries.len();
    atlas::add_terrain_tiles(
        &grid, &resolved_models, &atlas, &atlas_png, &mut anim_lookup, &mut anim_entries,
    )?;
    let total_materials_count = 7 + anim_entries.len() + door_pngs.len() + skybox_pngs.len();
    let dt_atlas = t2.elapsed().as_secs_f64();
    timings.push(("Atlas & Skybox".to_string(), dt_atlas));
    emit!(
        13,
        &format!(
            "{} atlas {}x{} ({}), {} animated textures, {} isolated tiles, {} door textures in {:.2}s",
            if atlas_cache_hit { "Reused cached" } else { "Built" },
            atlas.width,
            atlas.height,
            atlas_hash8,
            animated_count,
            anim_entries.len() - animated_count,
            door_pngs.len(),
            dt_atlas
        )
    );

    // Stage 4: 3D Greedy Collision (runs first so temporary voxel masks are freed before meshing)
    check_cancel()?;
    emit!(
        14,
        &format!(
            "Computing {}x{} chunk 3D collision geometry...",
            eff_chunk_size, eff_chunk_size
        )
    );
    let t_terrain = Instant::now();
    let mut terrain = terrain::TerrainPlan::default();
    if opts.terrain_mode.enabled(&opts.optimization_profile, grid.coords) {
        let palette = terrain_materials::palette_faces(
            &grid, &resolved_models, &anim_lookup, &anim_entries, &asset_category, &atlas,
            &features, Some(&biome_colormaps),
        );
        if opts.remove_sealed_cavities {
            features.reachable_bits = mesher::compute_reachable_voxels(&grid, &palette.opaque, &features);
        }
        terrain = terrain::plan(&grid, &palette, &features, mod_snapshot.as_ref(), origin_mc, eff_scale);
        timings.push(("World geometry".to_string(), t_terrain.elapsed().as_secs_f64()));
        check_cancel()?;
    }
    let t3 = Instant::now();
    let build_collision = |mask: &[u64]| crate::collision::build_world_collision_with_terrain(
        &grid,
        Some(&resolved_models),
        mod_snapshot.as_ref(),
        origin_mc,
        eff_scale,
        eff_chunk_size,
        eff_water_mode,
        eff_seal_cut,
        mask,
    );
    let mut col_res = build_collision(&terrain.bits);
    if !terrain.brushes.is_empty() {
        // If scripted entities or forced collision consume the brush budget,
        // restore both original representations together before generating SMDs.
        let budget = vmf_builder::terrain_brush_budget(&col_res, &features, opts.force_vmf_brushes);
        if terrain.brushes.len() > budget {
            emit!(16, "[Terrain] VMF brush budget reserved for gameplay and collision. Keeping model geometry.");
            terrain = terrain::TerrainPlan::default();
            drop(col_res);
            col_res = build_collision(&[]);
        }
    }
    let terrain_count = terrain.brushes.len();
    let terrain_sides = terrain.brushes.iter().flat_map(|b| b.faces.iter().flatten()).count();
    terrain.apply_mesh_mask(&mut features);
    emit!(17, &format!(
        "[Terrain] {} voxels, {} exposed block faces -> {} world brushes, {} textured sides",
        terrain.blocks, terrain.exposed_faces, terrain_count, terrain_sides
    ));
    let dt_col = t3.elapsed().as_secs_f64();
    timings.push(("Greedy Collision".to_string(), dt_col));
    emit!(
        20,
        &format!(
            "Built collision: {} solid boxes, {} water pools, {} hazards, {} physics zones in {:.2}s",
            col_res.all_solid_boxes.len(),
            col_res.water_pools.len(),
            col_res.hazard_boxes.len(),
            col_res.physics_zones.len(),
            dt_col
        )
    );
    emit!(
        20,
        &format!(
            "[Water] voxels={}, regions={}, native_brushes={}, runtime_volumes={}, lost_water_voxels={}, mem={:.1}KB",
            col_res.water_stats.total_water_voxels,
            col_res.water_stats.connected_water_regions,
            col_res.water_stats.native_water_brushes,
            col_res.water_stats.runtime_water_volumes,
            col_res.water_stats.lost_water_voxels,
            col_res.water_stats.water_mem_bytes as f64 / 1024.0
        )
    );

    // Stage 5: Streaming Chunk Meshing + Direct SMD & QC Generation
    check_cancel()?;
    emit!(21, "Meshing chunks and writing .smd / _phys.smd / .qc files...");
    let t4 = Instant::now();
    let smd_dir = work_dir.join("smd");
    if !opts.reuse_cache {
        let _ = std::fs::remove_dir_all(&smd_dir);
    }
    std::fs::create_dir_all(&smd_dir).map_err(|e| e.to_string())?;

    let sy = grid.coords.size_y();
    let eff_vcs = if eff_vert_chunk > 0 && eff_vert_chunk < sy {
        eff_vert_chunk.max(8)
    } else {
        sy.max(1)
    };
    let ncy = sy.div_ceil(eff_vcs).max(1);
    let expected_chunks = grid.coords.size_x().div_ceil(eff_chunk_size.max(1))
        * ncy
        * grid.coords.size_z().div_ceil(eff_chunk_size.max(1));
    let done_chunks = AtomicUsize::new(0);
    let total_tris_written = AtomicU64::new(0);
    let mesh_prog_gate = Mutex::new((Instant::now(), 0usize));

    let mesh_opts = MesherOptions {
        cull_hidden_faces: opts.cull_hidden_faces,
        optimize_grass_snow: opts.optimize_grass_snow,
        optimize_distant_foliage: opts.optimize_distant_foliage,
        remove_sealed_cavities: opts.remove_sealed_cavities,
        vertical_chunk_size: eff_vert_chunk,
        seal_cut_boundaries: eff_seal_cut,
    };
    let collision_slice = |b: &crate::collision::CollisionBox| {
        let mid_z = (b.box_coords[2] + b.box_coords[5]) * 0.5;
        let mc_y = mid_z / eff_scale + origin_mc[1];
        let gy = (mc_y - grid.coords.min_y as f64).floor().max(0.0) as usize;
        (gy / eff_vcs).min(ncy - 1) as i32
    };
    let streamed = crate::mesher::stream_world_chunks_with_options_and_water(
        &grid,
        &resolved_models,
        &atlas,
        &sign_atlas,
        &features,
        mod_snapshot.as_ref(),
        origin_mc,
        eff_scale,
        eff_chunk_size,
        &anim_lookup,
        Some(&biome_colormaps),
        mesh_opts,
        &col_res.native_water_voxels_bits,
        |mut cm| {
            let chunk_key = (cm.cx, cm.cy, cm.cz);
            cm.origin_source = terrain::open_origin(cm.origin_source, &terrain.brushes);
            let tri_count = cm.solid_tris.len() + cm.foliage_tris.len() + cm.translucent_tris.len();
            let c_bmin = cm.bounds_min;
            let c_bmax = cm.bounds_max;
            let c_stats = cm.stats.clone();
            let empty_boxes = Vec::new();
            let col_boxes_all = col_res
                .per_chunk
                .get(&(cm.cx, cm.cz))
                .unwrap_or(&empty_boxes);
            let filtered_boxes: Vec<crate::collision::CollisionBox>;
            let c_boxes: &[crate::collision::CollisionBox] = if ncy > 1 && !col_boxes_all.is_empty() {
                filtered_boxes = col_boxes_all
                    .iter()
                    .filter(|b| collision_slice(b) == cm.cy)
                    .cloned()
                    .collect();
                &filtered_boxes
            } else {
                col_boxes_all.as_slice()
            };
            let (art, deferred_sec) = emit_chunk_smds_and_qcs_deferred_secondary(
                &cm,
                c_boxes,
                &smd_dir,
                &asset_category,
                col_batch_limit,
                &opts.name,
            )?;
            drop(cm);
            let done = done_chunks.fetch_add(1, Ordering::Relaxed) + 1;
            let tris_acc = total_tris_written.fetch_add(tri_count as u64, Ordering::Relaxed) + tri_count as u64;
            if let Ok(mut gate) = mesh_prog_gate.try_lock() {
                let (last_t, last_done) = *gate;
                if done == expected_chunks || (done - last_done >= 10 && last_t.elapsed().as_secs_f64() >= 1.2) {
                    *gate = (Instant::now(), done);
                    let pct = 21 + ((done * 14) / expected_chunks.max(1)) as u32;
                    let msg = format!(
                        "Meshing & SMD/QC: {}/{} chunks ({:.2}M tris, {:.1}s elapsed)",
                        done,
                        expected_chunks,
                        tris_acc as f64 / 1_000_000.0,
                        t4.elapsed().as_secs_f64()
                    );
                    if let Ok(mut g) = dbg_log.lock() {
                        g.write_line(t_total.elapsed().as_secs_f64(), &format!("[{:>3}%] {}", pct.min(35), msg));
                    }
                    println!("[{:>3}%] {}", pct.min(35), msg);
                    let _ = std::io::Write::flush(&mut std::io::stdout());
                }
            }
            Ok((art, deferred_sec, c_bmin, c_bmax, c_stats, chunk_key))
        },
    )?;

    let mut bmin = [f64::INFINITY; 3];
    let mut bmax = [f64::NEG_INFINITY; 3];
    let mut chunk_artifacts = Vec::with_capacity(streamed.len() + 32);
    let mut all_deferred_sec = Vec::new();
    let mut total_mesh_stats = MeshStats {
        optimized_grass_overlays,
        ..Default::default()
    };
    for brush in &terrain.brushes {
        for i in 0..3 {
            bmin[i] = bmin[i].min(brush.bounds[i]);
            bmax[i] = bmax[i].max(brush.bounds[i + 3]);
        }
    }
    let mut emitted = std::collections::HashSet::new();
    for (art, deferred_sec, c_bmin, c_bmax, c_stats, chunk_key) in streamed {
        if terrain_count > 0 {
            emitted.insert(chunk_key);
        }
        total_mesh_stats.merge(&c_stats);
        for i in 0..3 {
            bmin[i] = bmin[i].min(c_bmin[i]);
            bmax[i] = bmax[i].max(c_bmax[i]);
        }
        if !art.model_rel_path.is_empty()
            || art.translucent_model_rel_path.is_some()
            || art.foliage_model_rel_path.is_some()
            || !art.extra_collision_models.is_empty()
            || !art.overflow_boxes.is_empty()
        {
            chunk_artifacts.push(art);
        }
        all_deferred_sec.extend(deferred_sec);
    }
    // A slice can lose its final visual triangle but retain collision-only
    // geometry (for example a cut seal). The mesh callback skips empty slices.
    if terrain_count > 0 && !opts.force_vmf_brushes {
        for (&(cx, cz), boxes) in &col_res.per_chunk {
            if ncy == 1 && emitted.contains(&(cx, 0, cz)) {
                continue;
            }
            let mut leftover = std::collections::BTreeMap::<_, Vec<_>>::new();
            for b in boxes {
                if !emitted.contains(&(cx, collision_slice(b), cz)) {
                    leftover.entry(b.surface_prop).or_default().push(b.clone());
                }
            }
            for (surface, boxes) in leftover {
                all_deferred_sec.push(((cx.div_euclid(4), cz.div_euclid(4)), surface, boxes));
            }
        }
    }
    let regional_col_arts = emit_regional_collision_artifacts(
        all_deferred_sec,
        &smd_dir,
        &asset_category,
        col_batch_limit,
        &opts.name,
        &terrain.brushes,
    )?;
    let regional_col_count = regional_col_arts.len();
    chunk_artifacts.extend(regional_col_arts);
    let total_studiomdl_models: usize = chunk_artifacts
        .iter()
        .map(|ch| {
            usize::from(ch.qc_path.is_file())
                + usize::from(ch.translucent_qc_path.as_ref().is_some_and(|p| p.is_file()))
                + usize::from(ch.foliage_qc_path.as_ref().is_some_and(|p| p.is_file()))
                + ch.extra_collision_models.len()
        })
        .sum();
    if regional_col_count > 0 {
        emit!(
            35,
            &format!(
                "Batched secondary surface collisions into {} regional models ({} total StudioMDL models)",
                regional_col_count, total_studiomdl_models
            )
        );
    }

    // Free heavy voxel/atlas/per-chunk structures immediately before StudioMDL compilation
    let sky_roof_grid = compute_sky_roof_grid(&grid, origin_mc, eff_scale);
    let (span_x, span_z) = (grid.coords.size_x(), grid.coords.size_z());
    let mod_snapshot_report = mod_snapshot.as_ref().map(|s| s.report.clone());
    drop(grid);
    drop(resolved_models);
    drop(mod_snapshot);
    drop(atlas);
    drop(sign_atlas);
    drop(anim_lookup);
    drop(biome_colormaps);
    col_res.per_chunk.clear();
    col_res.per_chunk.shrink_to_fit();
    col_res.native_water_voxels_bits.clear();
    col_res.native_water_voxels_bits.shrink_to_fit();
    features.reachable_bits = Vec::new();
    features.skip_mesh_bits.clear();
    features.skip_mesh_bits.shrink_to_fit();

    let dt_smd = t4.elapsed().as_secs_f64();
    timings.push(("Meshing & SMD/QC".to_string(), dt_smd));
    emit!(
        35,
        &format!(
            "Generated {} chunk SMDs ({:.2}M tris) in {:.2}s",
            chunk_artifacts.len(),
            total_tris_written.load(Ordering::Relaxed) as f64 / 1_000_000.0,
            dt_smd
        )
    );

    struct StagedGameFilesGuard {
        model_guard: Option<compiler::StagedModelGuard>,
        vmt_paths: Vec<PathBuf>,
    }
    impl StagedGameFilesGuard {
        fn finish(mut self) -> Result<(), String> {
            let model_res = match self.model_guard.take() {
                Some(guard) => guard.finish(),
                None => Ok(()),
            };
            if !self.vmt_paths.is_empty() {
                compiler::cleanup_staged_files(&self.vmt_paths);
                self.vmt_paths.clear();
            }
            model_res
        }
    }
    impl Drop for StagedGameFilesGuard {
        fn drop(&mut self) {
            let _ = self.model_guard.take();
            if !self.vmt_paths.is_empty() {
                compiler::cleanup_staged_files(&self.vmt_paths);
            }
        }
    }
    let staged_model_rels: Vec<String> = if !opts.import_to_gmod {
        let mut paths = Vec::new();
        for ch in &chunk_artifacts {
            if !ch.model_rel_path.is_empty() {
                paths.push(ch.model_rel_path.clone());
            }
            if let Some(ref tm) = ch.translucent_model_rel_path {
                if !tm.is_empty() {
                    paths.push(tm.clone());
                }
            }
            if let Some(ref fm) = ch.foliage_model_rel_path {
                if !fm.is_empty() {
                    paths.push(fm.clone());
                }
            }
            for (_, col_mdl) in &ch.extra_collision_models {
                if !col_mdl.is_empty() {
                    paths.push(col_mdl.clone());
                }
            }
        }
        paths
    } else {
        Vec::new()
    };
    let mut staged_guard = StagedGameFilesGuard {
        model_guard: if !opts.import_to_gmod && !tools.game_dir.as_os_str().is_empty() {
            Some(compiler::StagedModelGuard::prepare(
                &tools.game_dir,
                &staged_model_rels,
                &work_dir,
            )?)
        } else {
            None
        },
        vmt_paths: Vec::new(),
    };

    // Stage 6: Compile Materials & Static Props (VTFCmd + StudioMDL)
    check_cancel()?;
    emit!(36, "Compiling VTF/VMT materials and StudioMDL props...");
    let t5 = Instant::now();
    let cancel_ref = opts.cancel_flag.as_deref();

    let compile_mats_fn = || -> Result<compiler::VtfCompileStats, String> {
        let mut total = compiler::VtfCompileStats::default();
        let t_mats = Instant::now();
        let s1 = compiler::compile_materials_with_options_ex(
            &tools,
            &asset_category,
            &atlas_png,
            Some(&leaves_atlas_png),
            &sign_png,
            &door_pngs,
            &skybox_pngs,
            &addon_dir,
            opts.import_to_gmod,
            opts.reuse_cache,
            eff_ao_strength,
            eff_foliage_quality,
            cancel_ref,
        )?;
        let s2 = compiler::compile_water_materials_ex(
            &tools,
            &asset_category,
            &water_still_png,
            &water_flow_png,
            &addon_dir,
            opts.import_to_gmod,
            opts.reuse_cache,
            cancel_ref,
        )?;
        let s3 = compiler::compile_cloud_fade_mask_ex(
            &tools,
            &cloud_mask_png,
            &addon_dir,
            opts.import_to_gmod,
            opts.reuse_cache,
            cancel_ref,
        )?;
        let s4 = compiler::compile_animated_materials_ex(
            &tools,
            &asset_category,
            &anim_entries,
            &addon_dir,
            opts.import_to_gmod,
            opts.reuse_cache,
        )?;
        terrain_materials::write_materials(
            &terrain.brushes, &addon_dir, opts.import_to_gmod.then_some(tools.game_dir.as_path()),
        )?;
        for s in [s1, s2, s3, s4] {
            total.process_spawns += s.process_spawns;
            total.cache_hits += s.cache_hits;
            total.dedup_hits += s.dedup_hits;
            total.copy_ops += s.copy_ops;
            total.bytes_written += s.bytes_written;
            total.total_tool_wall_secs += s.total_tool_wall_secs;
        }
        total.wall_secs = t_mats.elapsed().as_secs_f64();
        Ok(total)
    };

    let mdl_prog_gate = Mutex::new(Instant::now());
    let (mat_res, mdl_res) = rayon::join(compile_mats_fn, || {
        compiler::compile_chunk_models_cached_weighted_ex(
            &tools,
            &mut chunk_artifacts,
            &addon_dir,
            true,
            eff_max_workers,
            opts.reuse_cache,
            cancel_ref,
            |done, total, cached, done_w, total_w, cached_w, chunk_name| {
                if let Ok(mut last_t) = mdl_prog_gate.try_lock() {
                    if done == total || last_t.elapsed().as_secs_f64() >= 1.5 {
                        *last_t = Instant::now();
                        let elapsed = t5.elapsed().as_secs_f64();
                        let pct = (36 + ((done_w * 39) / total_w.max(1)) as u32).min(75);
                        let eta_str = if done > cached && done < total && elapsed > 0.5 {
                            let rem_w = total_w.saturating_sub(done_w) as f64;
                            let comp_w = done_w.saturating_sub(cached_w) as f64;
                            if comp_w > 0.0 && total_w > 0 {
                                let rate_w = comp_w / elapsed;
                                if rate_w > 0.1 {
                                    format!(", ETA ~{:.0}s", rem_w / rate_w)
                                } else {
                                    String::new()
                                }
                            } else {
                                let rem = (total - done) as f64;
                                let rate = (done - cached) as f64 / elapsed;
                                if rate > 0.01 {
                                    format!(", ETA ~{:.0}s", rem / rate)
                                } else {
                                    String::new()
                                }
                            }
                        } else {
                            String::new()
                        };
                        let msg = format!(
                            "StudioMDL: {}/{} models ({} cached, {:.1}s elapsed{}) [{}]",
                            done, total, cached, elapsed, eta_str, chunk_name
                        );
                        if let Ok(mut g) = dbg_log.lock() {
                            g.write_line(t_total.elapsed().as_secs_f64(), &format!("[{:>3}%] {}", pct, msg));
                        }
                        println!("[{:>3}%] {}", pct, msg);
                        let _ = std::io::Write::flush(&mut std::io::stdout());
                    }
                }
            },
        )
    });
    let vtf_stats = mat_res?;
    let (_, mdl_stats) = mdl_res?;
    drop(anim_entries);
    let dt_mdl = t5.elapsed().as_secs_f64();
    timings.push(("VTFCmd (Materials)".to_string(), vtf_stats.wall_secs));
    timings.push(("StudioMDL (Props)".to_string(), mdl_stats.wall_secs));
    timings.push(("Stage 6 Wall (Mat+Prop)".to_string(), dt_mdl));
    let vtf_prof = format!(
        "[Profile] VTFCmd: wall={:.3}s spawns={} cache_hits={} dedup_hits={} copies={} bytes_written={} tool_sum={:.3}s",
        vtf_stats.wall_secs,
        vtf_stats.process_spawns,
        vtf_stats.cache_hits,
        vtf_stats.dedup_hits,
        vtf_stats.copy_ops,
        vtf_stats.bytes_written,
        vtf_stats.total_tool_wall_secs
    );
    let mdl_prof = format!(
        "[Profile] StudioMDL: wall={:.3}s models={} compiled={} cache_hits={} spawns={} workers={} copy_sync={:.3}s slowest={:.3}s ({}) sum={:.3}s",
        mdl_stats.wall_secs,
        mdl_stats.total_models,
        mdl_stats.compiled_models,
        mdl_stats.cache_hits,
        mdl_stats.process_spawns,
        mdl_stats.workers_used,
        mdl_stats.copy_sync_secs,
        mdl_stats.max_single_model_secs,
        mdl_stats.slowest_model_name,
        mdl_stats.sum_model_wall_secs
    );
    if let Ok(mut g) = dbg_log.lock() {
        g.write_line(t_total.elapsed().as_secs_f64(), &vtf_prof);
        g.write_line(t_total.elapsed().as_secs_f64(), &mdl_prof);
    }
    println!("{}", vtf_prof);
    println!("{}", mdl_prof);
    emit!(
        75,
        &format!(
            "Compiled {} chunk models and materials in {:.2}s ({} cached)",
            chunk_artifacts.len(),
            dt_mdl,
            mdl_stats.cache_hits
        )
    );

    // Stage 7: Build VMF
    check_cancel()?;
    emit!(76, "Generating Source Engine VMF level...");
    let t6 = Instant::now();
    if !bmin[0].is_finite() {
        bmin = [-512.0, -512.0, 0.0];
        bmax = [512.0, 512.0, 512.0];
    }

    let spawn_pts_src: Vec<[f64; 3]> = features.spawn_points_mc
        .iter()
        .map(|sp| {
            let s = mc_point_to_source(*sp, origin_mc, eff_scale);
            [s[0] as f64, s[1] as f64, s[2] as f64]
        })
        .collect();

    let auto_fast_vrad = !opts.hq_light && (span_x > 250 || span_z > 250);
    let passes = compiler::CompilePasses::new(opts.fast_vrad, auto_fast_vrad, terrain_count > 0);
    let effective_fast_vrad = passes.fast_vrad;
    let cloud_z = (bmax[2] + 32.0 * eff_scale).max(bmax[2] + 640.0).min(14_500.0);
    let fog_cfg = compute_fog_and_clip_distances(
        bmin,
        bmax,
        eff_scale,
        &opts.lighting_style,
        &opts.fog_mode,
        opts.view_distance_blocks,
        opts.foliage_distance_blocks,
        opts.hq_light,
        effective_fast_vrad,
        Some(cloud_z),
    );
    let atmo_opts = VmfAtmosphereOptions {
        fog_mode: opts.fog_mode.clone(),
        view_distance_blocks: opts.view_distance_blocks,
        foliage_distance_blocks: opts.foliage_distance_blocks,
        fast_vrad: effective_fast_vrad,
        cloud_z: Some(cloud_z),
        sky_name: Some(sky_name.clone()),
        emit_core_occluders: false,
        terrain: terrain.brushes,
    };

    let vmf_path = work_dir.join(format!("{}.vmf", opts.map_name));
    let vmf_problems = build_vmf_checked_with_options(
        &VmfBuildParams {
            output_vmf: &vmf_path,
            category: &asset_category,
            bounds_min: bmin,
            bounds_max: bmax,
            chunks: &chunk_artifacts,
            all_solid_boxes: &col_res.all_solid_boxes,
            ladder_boxes: &col_res.ladder_boxes,
            water_pools: &col_res.water_pools,
            hazard_boxes: &col_res.hazard_boxes,
            core_occluders: &col_res.core_occluders,
            doors: &features.doors,
            buttons: &features.buttons,
            lights: &features.lights,
            spawn_points_source: &spawn_pts_src,
            lighting_style: &opts.lighting_style,
            hq_light: opts.hq_light,
            scale_factor: eff_scale,
            force_vmf_brushes: opts.force_vmf_brushes,
        },
        opts.spawn.pitch,
        opts.spawn.yaw,
        &atmo_opts,
    )?;
    drop(atmo_opts);
    let chunk_count = chunk_artifacts.len();
    let door_count = features.doors.len();
    let mut protected_cache_paths: std::collections::HashSet<PathBuf> =
        std::collections::HashSet::new();
    protected_cache_paths.insert(atlas_png.clone());
    protected_cache_paths.insert(leaves_atlas_png.clone());
    protected_cache_paths.insert(atlas_meta.clone());
    for ch in &chunk_artifacts {
        if !ch.qc_path.as_os_str().is_empty() {
            protected_cache_paths.insert(ch.qc_path.clone());
        }
        if let Some(ref p) = ch.translucent_qc_path {
            protected_cache_paths.insert(p.clone());
        }
        if let Some(ref p) = ch.foliage_qc_path {
            protected_cache_paths.insert(p.clone());
        }
        for (cqc, _) in &ch.extra_collision_models {
            protected_cache_paths.insert(cqc.clone());
        }
    }
    drop(chunk_artifacts);
    let lights_count = features.lights.len();
    // Free remaining VMF geometry/feature buffers before spawning VBSP/VVIS/VRAD
    col_res.all_solid_boxes.clear();
    col_res.all_solid_boxes.shrink_to_fit();
    col_res.ladder_boxes.clear();
    col_res.ladder_boxes.shrink_to_fit();
    col_res.water_pools.clear();
    col_res.water_pools.shrink_to_fit();
    let span_y = norm_coords.size_y();
    let light_report = std::mem::take(&mut features.light_report);
    let light_grid = features.light_grid.take();
    let hazard_volume_count = col_res.hazard_boxes.len();
    col_res.hazard_boxes.clear();
    col_res.hazard_boxes.shrink_to_fit();
    col_res.core_occluders.clear();
    col_res.core_occluders.shrink_to_fit();
    drop(features);

    if opts.export_vmf {
        let vmf_filename = format!("{}.vmf", opts.map_name);
        let addon_vmf = addon_dir.join(&vmf_filename);
        if let Err(e) = std::fs::copy(&vmf_path, &addon_vmf) {
            eprintln!(
                "[Pipeline] Warning: Failed copying VMF to {}: {}",
                addon_vmf.display(),
                e
            );
        } else {
            println!("[Pipeline] Exported VMF: {}", addon_vmf.display());
        }
        if opts.import_to_gmod && !tools.game_dir.as_os_str().is_empty() {
            let mapsrc_dir = tools.game_dir.join("mapsrc");
            if let Err(e) = std::fs::create_dir_all(&mapsrc_dir) {
                eprintln!(
                    "[Pipeline] Warning: Failed creating mapsrc dir {}: {}",
                    mapsrc_dir.display(),
                    e
                );
            } else {
                let game_vmf = mapsrc_dir.join(&vmf_filename);
                if let Err(e) = std::fs::copy(&vmf_path, &game_vmf) {
                    eprintln!(
                        "[Pipeline] Warning: Failed copying VMF to {}: {}",
                        game_vmf.display(),
                        e
                    );
                }
            }
        }
    }
    for warn in vmf_problems {
        let wmsg = format!("[Pipeline] Warning (VMF check): {}", warn);
        if let Ok(mut g) = dbg_log.lock() {
            g.write_line(t_total.elapsed().as_secs_f64(), &wmsg);
        }
        println!("{}", wmsg);
        on_progress(78, &wmsg);
    }
    let dt_vmf = t6.elapsed().as_secs_f64();
    timings.push(("VMF Generation".to_string(), dt_vmf));
    emit!(
        78,
        &format!(
            "Generated VMF ({} props, {} lights, {} doors) in {:.2}s",
            chunk_count, lights_count, door_count, dt_vmf
        )
    );

    // Stage 8: Compile BSP (VBSP + VVIS + VRAD) & GLua Physics
    check_cancel()?;
    if auto_fast_vrad && !opts.fast_vrad {
        emit!(
            78,
            &format!(
                "Large region ({}x{} blocks): auto-enabling -fast VRAD. VVIS: {}.",
                span_x, span_z, if passes.fast_vvis { "-fast" } else { "full unless portal budget exceeded" }
            )
        );
    }
    emit!(
        78,
        &format!(
            "[Lighting] Compile settings: requested_fast={} effective_fast={} hq_light={} style={} ao_strength={:.2} vrad={}",
            opts.fast_vrad,
            effective_fast_vrad,
            opts.hq_light,
            opts.lighting_style,
            eff_ao_strength,
            tools.vrad.file_name().and_then(|s| s.to_str()).unwrap_or("unknown")
        )
    );

    if !opts.import_to_gmod && !tools.game_dir.as_os_str().is_empty() {
        staged_guard.vmt_paths.extend(compiler::stage_bsp_materials(
            &addon_dir,
            &tools.game_dir,
            &asset_category,
        )?);
    }

    emit!(79, "Compiling BSP (VBSP / VVIS / VRAD)...");
    let t7 = Instant::now();
    let mut bsp_pct = 79u32;
    let light_ctx = light_grid.as_ref().map(|g| bsp_lighting::VertexLightContext {
        light_grid: g,
        ao_strength: eff_ao_strength,
    });
    let bsp_res = compile_bsp_map_cancellable_with_diag(
        &tools,
        &vmf_path,
        &opts.map_name,
        &addon_dir,
        opts.import_to_gmod,
        passes,
        opts.hq_light,
        &opts.lighting_style,
        eff_ao_strength,
        light_ctx,
        opts.cancel_flag.as_deref(),
        |line| {
            let next_pct = if line.contains("Emitting static props") {
                81
            } else if line.contains("Running VVIS") {
                84
            } else if line.contains("Running VRAD") {
                88
            } else if line.contains("BuildFacelights") {
                90
            } else if line.contains("BounceLight") {
                92
            } else if line.contains("ComputeStaticPropLighting") {
                94
            } else if line.contains("ComputeLeafAmbient") {
                96
            } else if line.contains("Post-processing static prop lighting") {
                97
            } else {
                bsp_pct
            };
            if next_pct > bsp_pct {
                bsp_pct = next_pct;
                if let Ok(mut g) = dbg_log.lock() {
                    g.write_line(t_total.elapsed().as_secs_f64(), &format!("[{:>3}%] {}", bsp_pct, line));
                }
                println!("[{:>3}%] {}", bsp_pct, line);
            } else {
                if let Ok(mut g) = dbg_log.lock() {
                    g.write_line(t_total.elapsed().as_secs_f64(), line);
                }
                println!("{}", line);
            }
            let _ = std::io::Write::flush(&mut std::io::stdout());
            on_progress(bsp_pct, line);
        },
    );
    let restore_res = staged_guard.finish();
    let (final_bsp, bsp_validation, stitch_report) = match (bsp_res, restore_res) {
        (Ok(res), Ok(())) => res,
        (Err(e), Ok(())) => {
            emit!(
                79,
                &format!(
                    "[Cache] Compiled chunk models preserved in {} for --reuse-cache",
                    addon_dir.display()
                )
            );
            if let Ok(mut g) = dbg_log.lock() {
                g.write_line(t_total.elapsed().as_secs_f64(), &format!("Status: FAILED - {}", e));
            }
            return Err(e);
        }
        (Ok(_), Err(re)) => {
            if let Ok(mut g) = dbg_log.lock() {
                g.write_line(t_total.elapsed().as_secs_f64(), &format!("Status: FAILED - {}", re));
            }
            return Err(re);
        }
        (Err(e), Err(re)) => {
            let combined = format!("{}\nAlso failed restoring staged game files: {}", e, re);
            if let Ok(mut g) = dbg_log.lock() {
                g.write_line(t_total.elapsed().as_secs_f64(), &format!("Status: FAILED - {}", combined));
            }
            return Err(combined);
        }
    };
    let dt_bsp = t7.elapsed().as_secs_f64();
    timings.push(("VBSP/VVIS/VRAD".to_string(), dt_bsp));

    {
        let lighting_report_json = serde_json::json!({
            "map_name": opts.map_name,
            "region": {
                "size_x": span_x,
                "size_y": span_y,
                "size_z": span_z,
                "chunk_size": opts.chunk_size,
                "chunks_emitted": chunk_count,
            },
            "settings": {
                "lighting_style": opts.lighting_style,
                "scale": eff_scale,
                "requested_fast_vrad": opts.fast_vrad,
                "auto_fast_vrad": auto_fast_vrad,
                "effective_fast_vrad": effective_fast_vrad,
                "hq_light": opts.hq_light,
                "ao_strength": eff_ao_strength,
                "vrad_binary": tools.vrad.file_name().and_then(|s| s.to_str()).unwrap_or("unknown"),
                "import_to_gmod": opts.import_to_gmod,
            },
            "geometry": {
                "terrain_mode": opts.terrain_mode,
                "world_brushes": terrain_count,
                "textured_sides": terrain_sides,
                "replaced_voxels": terrain.blocks,
                "exposed_block_faces": terrain.exposed_faces,
                "model_triangles": total_tris_written.load(Ordering::Relaxed),
            },
            "light_selection": light_report,
            "bsp_validation": bsp_validation,
            "lighting_stitch": stitch_report,
            "hazard_volumes": hazard_volume_count,
            "stage_timings_secs": timings,
            "bsp_path": final_bsp.display().to_string(),
        });
        let report_path = work_dir.join("lighting_report.json");
        if let Ok(text) = serde_json::to_string_pretty(&lighting_report_json) {
            if let Err(e) = std::fs::write(&report_path, text) {
                emit!(97, &format!("[Lighting] Warning: failed writing {}: {}", report_path.display(), e));
            } else {
                emit!(97, &format!("[Lighting] Wrote {}", report_path.display()));
            }
        }
    }

    check_cancel()?;
    emit!(98, "Installing GLua Minecraft physics scripts & metadata...");
    let addon_lua = addon_dir.join("lua");
    let game_lua = tools.game_dir.join("lua");
    let mut lua_dests = vec![addon_lua.as_path()];
    if opts.import_to_gmod && !tools.game_dir.as_os_str().is_empty() {
        lua_dests.push(game_lua.as_path());
    }
    install_mc_physics_files(
        &opts.map_name,
        &lua_dests,
        eff_scale,
        opts.mc_physics,
        &col_res.physics_zones,
    )?;
    install_parkour_marker_files(&opts.map_name, &lua_dests, eff_scale, &parkour_markers)?;
    let sky_pal = palette_for_style(&opts.lighting_style);
    install_atmosphere_files_full(
        &lua_dests,
        &MapAtmosphereLuaConfig {
            map_name: &opts.map_name,
            enabled: fog_cfg.enabled,
            fog_color: fog_cfg.fog_color,
            fog_start: fog_cfg.fog_start,
            fog_end: fog_cfg.fog_end,
            fog_max_density: fog_cfg.fog_max_density,
            farz: fog_cfg.farz,
            lighting_style: &opts.lighting_style,
            skyname: &sky_name,
            sky_zenith: sky_pal.zenith,
            sky_horizon: sky_pal.horizon,
            view_distance_blocks: fog_cfg.view_distance_blocks,
            cloud_fade_end: fog_cfg.cloud_fade_end,
            foliage_fade_min: fog_cfg.foliage_fade_min,
            foliage_fade_max: fog_cfg.foliage_fade_max,
            sky_roof: Some(&sky_roof_grid),
        },
    )?;
    install_cloud_files_with_atmosphere(
        &opts.map_name,
        &lua_dests,
        eff_scale,
        cloud_z,
        &eff_cloud_mode,
        &sky_pal,
        fog_cfg.farz,
        fog_cfg.cloud_fade_end,
        opts.cloud_smooth_fade,
    )?;

    if let Err(e) = write_addon_metadata(&addon_dir, &opts.map_name) {
        eprintln!("[Pipeline] Warning: failed writing addon.json: {}", e);
    }
    if let Err(e) = compiler::save_map_thumbnail_image(
        &map_preview_512,
        &opts.map_name,
        &addon_dir,
        if opts.import_to_gmod && !tools.game_dir.as_os_str().is_empty() {
            Some(tools.game_dir.as_path())
        } else {
            None
        },
    ) {
        eprintln!("[Pipeline] Warning: failed saving orthographic map preview: {}", e);
    }

    emit!(99, "Creating standalone .gma addon package...");
    let t_gma = Instant::now();
    let gma_out = addon_dir
        .parent()
        .unwrap_or(&opts.output_dir)
        .join(format!("{}.gma", opts.map_name));
    let (gma_path, gma_error) = match compiler::create_gma_addon(
        &tools,
        &addon_dir,
        &gma_out,
        &opts.map_name,
        |msg| {
            if let Ok(mut g) = dbg_log.lock() {
                g.write_line(t_total.elapsed().as_secs_f64(), msg);
            }
            println!("{}", msg);
            let _ = std::io::Write::flush(&mut std::io::stdout());
            on_progress(99, msg);
        },
    ) {
        Ok(p) => (Some(p), None),
        Err(e) => {
            let warn_msg = format!(
                "BSP compiled successfully, but failed creating new GMA addon: {}",
                e
            );
            if let Ok(mut g) = dbg_log.lock() {
                g.write_line(
                    t_total.elapsed().as_secs_f64(),
                    &format!("[Pipeline] Warning: {}", warn_msg),
                );
            }
            eprintln!("[Pipeline] Warning: {}", warn_msg);
            on_progress(99, &format!("[Pipeline] Warning: {}", warn_msg));
            (None, Some(e))
        }
    };
    timings.push(("GMA Packing".to_string(), t_gma.elapsed().as_secs_f64()));

    // Enforce bounded cache size by oldest modification time while protecting active export files.
    let prune_stats = compiler::enforce_cache_size_limit(
        &work_dir,
        compiler::resolve_cache_max_bytes(),
        &protected_cache_paths,
    );
    if prune_stats.evicted_files > 0 {
        println!(
            "[Cache] Pruned {} stale files ({:.2} MiB); remaining {:.2} MiB",
            prune_stats.evicted_files,
            prune_stats.evicted_bytes as f64 / (1024.0 * 1024.0),
            prune_stats.total_bytes_after as f64 / (1024.0 * 1024.0)
        );
    }

    let total_secs = t_total.elapsed().as_secs_f64();
    let (cur_ram_mb, peak_ram_mb) = query_process_memory_mb();
    let bsp_bytes = final_bsp.metadata().map(|m| m.len()).unwrap_or(0);
    let bsp_mb = bsp_bytes as f64 / (1024.0 * 1024.0);
    let gma_bytes = gma_path
        .as_ref()
        .and_then(|p| p.metadata().ok())
        .map(|m| m.len())
        .unwrap_or(0);
    let stats_line = format!(
        "[Stats] potential_faces={} culled_internal={} culled_chunk_boundary={} optimized_grass_overlays={} culled_snow_faces={} culled_sealed_cavities={} opaque_tris={} foliage_tris={} cutout_tris={} translucent_tris={} models={} materials={} mesh_s={:.3} studiomdl_s={:.3} bsp_bytes={} gma_bytes={} peak_ram_mib={:.1} fog_enabled={} fog_start={} fog_end={} farz={} cloud_fade_end={:.0} foliage_fade={}..{}",
        total_mesh_stats.potential_faces,
        total_mesh_stats.culled_internal_faces,
        total_mesh_stats.culled_chunk_boundary_faces,
        total_mesh_stats.optimized_grass_overlays,
        total_mesh_stats.culled_snow_faces,
        total_mesh_stats.culled_sealed_cavity_faces,
        total_mesh_stats.opaque_tris,
        total_mesh_stats.foliage_tris,
        total_mesh_stats.cutout_tris,
        total_mesh_stats.translucent_tris,
        total_studiomdl_models,
        total_materials_count,
        dt_smd,
        dt_mdl,
        bsp_bytes,
        gma_bytes,
        peak_ram_mb,
        fog_cfg.enabled,
        fog_cfg.fog_start,
        fog_cfg.fog_end,
        fog_cfg.farz,
        fog_cfg.cloud_fade_end,
        fog_cfg.foliage_fade_min,
        fog_cfg.foliage_fade_max,
    );
    if let Ok(mut g) = dbg_log.lock() {
        g.write_line(total_secs, &stats_line);
    }
    println!("{}", stats_line);
    let summary = PipelineSummary {
        warnings,
        bsp_path: final_bsp.clone(),
        gma_path: gma_path.clone(),
        gma_error: gma_error.clone(),
        chunk_count,
        door_count,
        total_secs,
        stage_timings: timings.clone(),
        mod_snapshot_report,
    };
    let status_line = summary.status_log_line();
    emit!(
        100,
        &match gma_error {
            Some(ref err) => format!(
                "Done with warnings! Map: {} ({:.1} MB) in {:.2}s [Peak RAM: {:.1} MiB] [GMA FAILED: {}]",
                final_bsp.display(),
                bsp_mb,
                total_secs,
                peak_ram_mb,
                err
            ),
            None => format!(
                "Done! Map: {} ({:.1} MB) in {:.2}s (Peak RAM: {:.1} MiB, Current: {:.1} MiB)",
                final_bsp.display(),
                bsp_mb,
                total_secs,
                peak_ram_mb,
                cur_ram_mb
            ),
        }
    );
    if let Ok(mut g) = dbg_log.lock() {
        g.write_line(total_secs, &status_line);
        g.write_line(
            total_secs,
            &format!("Playable Map: maps/{}.bsp -> {}", opts.map_name, final_bsp.display()),
        );
        if let Some(ref gp) = gma_path {
            g.write_line(total_secs, &format!("Standalone GMA Addon: {}", gp.display()));
        } else if let Some(ref err) = gma_error {
            g.write_line(total_secs, &format!("GMA Error: {}", err));
        }
        for (stage, secs) in &timings {
            g.write_line(total_secs, &format!("  {:<28} {:>6.3}s", stage, secs));
        }
        g.write_line(total_secs, &format!("  {:<28} {:>6.3}s", "TOTAL", total_secs));
    }
    println!("{}", status_line);
    println!("Playable Map: maps/{}.bsp -> {}", opts.map_name, final_bsp.display());
    if let Some(ref gp) = gma_path {
        println!("Standalone GMA Addon: {}", gp.display());
    } else if let Some(ref err) = gma_error {
        println!("GMA Error: {}", err);
    }
    println!("=== Stage Timings ===");
    for (stage, secs) in &timings {
        println!("  {:<28} {:>6.3}s", stage, secs);
    }
    println!("  {:<28} {:>6.3}s", "TOTAL", total_secs);

    Ok(summary)
}

fn is_cli_explicit(matches: &clap::ArgMatches, id: &str) -> bool {
    matches.value_source(id) == Some(ValueSource::CommandLine)
}

pub fn build_gui_launch_config(args: &CliArgs, matches: &clap::ArgMatches) -> GuiLaunchConfig {
    let (parsed_coords, startup_error, auto_start) = if args.coords.is_empty() {
        (None, None, args.auto_start)
    } else {
        match args.parsed_coords() {
            Ok(c) => (Some(c), None, args.auto_start),
            Err(e) => {
                let msg = format!("Error parsing --coords: {}", e);
                eprintln!("{}", msg);
                (None, Some(msg), false)
            }
        }
    };
    let lang_opt = args.lang.as_deref().map(|l| {
        if l.trim().eq_ignore_ascii_case("ru") {
            UiLang::Ru
        } else {
            UiLang::En
        }
    });
    let import_opt = if args.no_import_to_gmod {
        Some(false)
    } else if is_cli_explicit(matches, "import_to_gmod") {
        Some(true)
    } else {
        None
    };
    let mc_phys_opt = if args.no_mc_physics {
        Some(false)
    } else if is_cli_explicit(matches, "mc_physics") {
        Some(true)
    } else {
        None
    };
    let hq_opt = if is_cli_explicit(matches, "hq_light") || args.preset.is_some() {
        Some(args.effective_hq_light())
    } else {
        None
    };
    let fast_opt = if is_cli_explicit(matches, "fast_vrad") || args.preset.is_some() {
        Some(args.effective_fast_vrad())
    } else {
        None
    };
    let brushes_opt = if args.vmf_brushes || is_cli_explicit(matches, "collision_mode") {
        Some(args.effective_vmf_brushes())
    } else {
        None
    };
    let reuse_opt = if is_cli_explicit(matches, "reuse_cache") || args.preset.as_deref() == Some("preview") {
        Some(args.effective_reuse_cache())
    } else {
        None
    };

    let gui_world = if args.world.as_ref().is_some_and(|p| p.is_dir()) {
        args.world.clone()
    } else if let Some(ref inst_query) = args.instance {
        let cfg = resolve_config_path(args.config.as_deref());
        let all = instances::discover_all_instances(cfg.as_deref(), &[]);
        instances::find_instance_by_query(&all, inst_query)
            .and_then(|inst| instances::resolve_world_in_instance(inst, args.world.as_deref()))
            .or_else(|| args.world.clone())
    } else {
        args.world.clone()
    };

    GuiLaunchConfig {
        resource_packs: args.pack_selection(),
        world: gui_world,
        coords: parsed_coords,
        dimension: is_cli_explicit(matches, "dimension").then(|| args.dimension.clone()),
        name: args.name.clone(),
        category: is_cli_explicit(matches, "category").then(|| args.category.clone()),
        map_name: args.map.clone(),
        output_dir: is_cli_explicit(matches, "output_dir").then(|| args.output_dir.clone()),
        config_path: args.config.clone(),
        lighting_style: is_cli_explicit(matches, "lighting_style")
            .then(|| args.lighting_style.clone()),
        scale: args.scale,
        mc_physics: mc_phys_opt,
        hq_light: hq_opt,
        fast_vrad: fast_opt,
        export_vmf: args.export_vmf.then_some(true),
        import_to_gmod: import_opt,
        force_vmf_brushes: brushes_opt,
        chunk_size: is_cli_explicit(matches, "chunk_size").then_some(args.chunk_size),
        max_workers: args.max_workers,
        max_convex: args.max_convex,
        reuse_cache: reuse_opt,
        debug_log: args.debug_log.clone(),
        mod_snapshot: args.mod_snapshot.clone(),
        startup_error,
        auto_start,
        lang: lang_opt,
    }
}

#[cfg(all(windows, not(test)))]
fn attach_parent_console_if_cli() {
    #[link(name = "kernel32")]
    extern "system" {
        fn AttachConsole(dw_process_id: u32) -> i32;
        fn GetStdHandle(n_std_handle: u32) -> isize;
    }
    const STD_OUTPUT_HANDLE: u32 = (-11i32) as u32;
    const ATTACH_PARENT_PROCESS: u32 = u32::MAX;

    let mut argc = 0usize;
    let mut has_gui = false;
    let mut force_cli_console = false;
    for arg in std::env::args_os() {
        argc += 1;
        if argc > 1 {
            let s = arg.to_string_lossy();
            if s == "--gui" {
                has_gui = true;
            } else if matches!(
                s.as_ref(),
                "-h" | "--help"
                    | "-V"
                    | "--version"
                    | "--check-env"
                    | "--check-environment"
                    | "--detect-tools"
                    | "--list-instances"
            ) {
                force_cli_console = true;
            }
        }
    }
    if argc <= 1 || (has_gui && !force_cli_console) {
        return;
    }
    unsafe {
        let h = GetStdHandle(STD_OUTPUT_HANDLE);
        if h == 0 || h == -1 {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

fn main() {
    #[cfg(all(windows, not(test)))]
    attach_parent_console_if_cli();
    // Deeply nested modded NBT chunks can exceed Windows' default 1 MB thread stack.
    let _ = rayon::ThreadPoolBuilder::new()
        .stack_size(16 * 1024 * 1024)
        .build_global();
    let raw_argc = std::env::args_os().len();
    let matches = CliArgs::command().get_matches();
    let args = CliArgs::from_arg_matches(&matches).unwrap_or_else(|e| e.exit());

    if args.check_env {
        let cfg = resolve_config_path(args.config.as_deref());
        let ok = run_env_check(cfg.as_deref(), args.clean, args.effective_lang(), args.json);
        std::process::exit(if ok { 0 } else { 1 });
    }

    if args.detect_tools {
        let target_cfg = args.config.clone().unwrap_or_else(|| {
            resolve_config_path(None).unwrap_or_else(|| PathBuf::from("config.json"))
        });
        match detect_tools_and_save(&target_cfg) {
            Ok(tools) => {
                if args.json {
                    let payload = serde_json::json!({
                        "config_path": target_cfg.display().to_string(),
                        "studiomdl_path": tools.studiomdl.display().to_string(),
                        "vtfcmd_path": tools.vtfcmd.display().to_string(),
                        "vbsp_path": tools.vbsp.display().to_string(),
                        "vvis_path": tools.vvis.display().to_string(),
                        "vrad_path": tools.vrad.display().to_string(),
                        "game_dir": tools.game_dir.display().to_string(),
                        "hammer_path": tools.hammer.as_ref().map(|p| p.display().to_string()),
                        "vanilla_jar_path": tools.vanilla_jar.as_ref().map(|p| p.display().to_string()),
                        "world_path": tools.world_path.as_ref().map(|p| p.display().to_string()),
                        "scale_factor": tools.scale_factor,
                        "max_convex_pieces": tools.max_convex_pieces,
                    });
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".to_string())
                    );
                } else {
                    println!("\n================ Auto-Detected External Tools ================");
                    println!("  studiomdl_path   : {}", tools.studiomdl.display());
                    println!("  vtfcmd_path      : {}", tools.vtfcmd.display());
                    println!("  vbsp_path        : {}", tools.vbsp.display());
                    println!("  vvis_path        : {}", tools.vvis.display());
                    println!("  vrad_path        : {}", tools.vrad.display());
                    println!("  game_dir         : {}", tools.game_dir.display());
                    println!(
                        "  hammer_path      : {}",
                        tools
                            .hammer
                            .as_ref()
                            .map(|p| p.display().to_string())
                            .unwrap_or_else(|| "<not set>".to_string())
                    );
                    println!(
                        "  vanilla_jar_path : {}",
                        tools
                            .vanilla_jar
                            .as_ref()
                            .map(|p| p.display().to_string())
                            .unwrap_or_else(|| "<not set>".to_string())
                    );
                    println!(
                        "  world_path       : {}",
                        tools
                            .world_path
                            .as_ref()
                            .map(|p| p.display().to_string())
                            .unwrap_or_else(|| "<not set>".to_string())
                    );
                    println!("==============================================================");
                    println!("Configuration written to: {}\n", target_cfg.display());
                }
                return;
            }
            Err(e) => {
                eprintln!("Error detecting tools: {}", e);
                std::process::exit(1);
            }
        }
    }

    if args.list_instances {
        let cfg = resolve_config_path(args.config.as_deref());
        let found = instances::discover_all_instances(cfg.as_deref(), &[]);
        if args.json {
            println!(
                "{}",
                serde_json::to_string_pretty(&found).unwrap_or_else(|_| "[]".to_string())
            );
        } else {
            let is_ru = args.effective_lang().eq_ignore_ascii_case("ru");
            println!("{}", "=".repeat(78));
            if is_ru {
                println!("  Сборки Minecraft ({})", found.len());
            } else {
                println!("  Minecraft instances ({})", found.len());
            }
            println!("{}", "=".repeat(78));
            if found.is_empty() {
                if is_ru {
                    println!("  Инстансы и папки saves не найдены.");
                } else {
                    println!("  No instances or saves folders found.");
                }
            } else {
                for inst in &found {
                    let meta = match (inst.mc_version.as_deref(), inst.loader.as_deref()) {
                        (Some(v), Some(l)) => format!("{} / {}", v, l),
                        (Some(v), None) => v.to_string(),
                        (None, Some(l)) => l.to_string(),
                        (None, None) => "-".to_string(),
                    };
                    let world_names: Vec<&str> =
                        inst.worlds.iter().map(|w| w.name.as_str()).collect();
                    println!(
                        "  [{:<7}] {} ({})",
                        inst.launcher.short_label(),
                        inst.name,
                        meta
                    );
                    println!("            saves: {}", inst.saves_dir.display());
                    if !world_names.is_empty() {
                        println!(
                            "            {}: {}",
                            if is_ru { "миры" } else { "worlds" },
                            world_names.join(", ")
                        );
                    }
                }
            }
            println!("{}", "=".repeat(78));
        }
        return;
    }

    if args.should_launch_gui(raw_argc) {
        let cfg = build_gui_launch_config(&args, &matches);
        if let Err(e) = run_gui_with_config(cfg) {
            eprintln!("GUI error: {}", e);
            std::process::exit(1);
        }
        return;
    }

    let opts = cli_pipeline_options(&args, &matches).unwrap_or_else(|e| {
        eprintln!("Error: {e}");
        std::process::exit(2);
    });

    run_cli_export(&args, opts);
}

fn cli_pipeline_options(args: &CliArgs, matches: &clap::ArgMatches) -> Result<PipelineOptions, String> {
    let mut opts = if let Some(path) = &args.project {
        let (proj, warnings) = project::McgmProject::load_from_file(path)?;
        for warning in warnings {
            eprintln!("[Project] Warning: {warning}");
        }
        proj.to_pipeline_options(path.parent())
    } else {
        // A zero chunk size enables adaptive sizing for standalone CLI exports.
        PipelineOptions { chunk_size: 0, ..Default::default() }
    };
    if args.project.is_none() || !args.coords.is_empty() {
        opts.coords = args.parsed_coords().map_err(|e| format!("parsing --coords: {e}"))?;
    }

    let config_cand = resolve_config_path(args.config.as_deref());
    let tools = std::cell::LazyCell::new(|| load_tool_paths(config_cand.as_deref()));

    opts.world_dir = if let Some(ref inst_query) = args.instance {
        let all = instances::discover_all_instances(config_cand.as_deref(), &[]);
        let Some(inst) = instances::find_instance_by_query(&all, inst_query) else {
            let avail: Vec<String> = all
                .iter()
                .map(|i| format!("{} ({})", i.name, i.launcher.short_label()))
                .collect();
            return Err(format!(
                "instance '{}' not found. Available instances: {}",
                inst_query,
                if avail.is_empty() {
                    "<none>".to_string()
                } else {
                    avail.join(", ")
                }
            ));
        };
        if let Some(resolved) = instances::resolve_world_in_instance(inst, args.world.as_deref()) {
            eprintln!(
                "[Pipeline] Selected instance '{}' -> world: {}",
                inst.name,
                resolved.display()
            );
            resolved
        } else {
            return Err(format!(
                "no matching world found in instance '{}' (saves: {}).",
                inst.name,
                inst.saves_dir.display()
            ));
        }
    } else if let Some(w) = args.world.clone() {
        w
    } else if args.project.is_some() {
        opts.world_dir
    } else if let Some(auto_w) = auto_select_world(&tools) {
        eprintln!("[Pipeline] Auto-selected Minecraft world: {}", auto_w.display());
        auto_w
    } else {
        return Err("--world is required in CLI mode (and no default world was found).".into());
    };

    let explicit = |id| is_cli_explicit(matches, id);
    if args.project.is_none() || args.name.is_some() {
        opts.name = args.effective_name_for_world(Some(&opts.world_dir));
    }
    if args.project.is_none() || args.map.is_some() {
        opts.map_name = args.effective_map_for_world(Some(&opts.world_dir));
    }
    if explicit("category") {
        opts.category = args.effective_category();
    }
    if args.project.is_none() && args.scale.is_none() {
        opts.scale = tools.scale_factor;
    }
    opts.scale = args.effective_scale(opts.scale);
    opts.config_path = args.config.clone();
    opts.debug_log = args.debug_log.clone();
    opts.strict = args.strict;
    opts.max_workers = args.max_workers.unwrap_or(opts.max_workers);
    opts.max_convex = args.max_convex.unwrap_or(opts.max_convex);
    if let Some(snapshot) = &args.mod_snapshot {
        opts.mod_snapshot = Some(snapshot.clone());
    }
    if let Some(packs) = args.pack_selection() {
        opts.resource_packs = Some(packs);
    }
    if args.no_import_to_gmod || explicit("import_to_gmod") {
        opts.import_to_gmod = args.effective_import_to_gmod();
    }
    if args.mc_physics || args.no_mc_physics {
        opts.mc_physics = !args.no_mc_physics;
    }
    if args.vmf_brushes || explicit("collision_mode") {
        opts.force_vmf_brushes = args.effective_vmf_brushes();
    }
    if args.hq_light || args.preset.is_some() {
        opts.hq_light = args.effective_hq_light();
    }
    if args.fast_vrad || args.preset.is_some() {
        opts.fast_vrad = args.effective_fast_vrad();
    }
    opts.reuse_cache |= args.effective_reuse_cache();
    opts.export_vmf |= args.export_vmf;
    opts.cloud_smooth_fade &= !args.no_cloud_smooth_fade;
    opts.cull_hidden_faces &= !args.no_cull_hidden_faces;
    opts.optimize_grass_snow &= !args.no_optimize_grass_snow;
    opts.optimize_distant_foliage &= !args.no_optimize_distant_foliage;
    opts.remove_sealed_cavities |= args.remove_sealed_cavities;
    opts.seal_cut_boundaries |= args.seal_cut_boundaries;
    opts.full_height |= args.full_height;
    opts.multi_map |= args.multi_map;

    // Clap fills in defaults even when the flag was omitted. Keep saved values in that case.
    macro_rules! copy_explicit {
        ($($field:ident),+ $(,)?) => {
            $(if explicit(stringify!($field)) {
                opts.$field.clone_from(&args.$field);
            })+
        };
    }
    copy_explicit!(
        dimension, output_dir, lighting_style, chunk_size, fog_mode, ao_strength, brightness,
        saturation, water_mode, vertical_chunk_size, foliage_quality, tile_size,
    );
    if explicit("clouds") {
        opts.cloud_mode = args.clouds.clone();
    }
    if explicit("view_distance") {
        opts.view_distance_blocks = args.view_distance;
    }
    if explicit("foliage_distance") {
        opts.foliage_distance_blocks = args.foliage_distance;
    }
    if explicit("terrain_mode") {
        opts.terrain_mode = args.terrain_mode;
    }
    if explicit("profile") {
        opts.optimization_profile = args.profile.clone();
    }
    if explicit("spawn_mode") {
        opts.spawn.mode = match args.spawn_mode.as_str() {
            "world" => spawn::SpawnMode::WorldSpawn,
            "center" => spawn::SpawnMode::RegionCenter,
            "auto" => spawn::SpawnMode::AutoSafe,
            "custom" => spawn::SpawnMode::Custom,
            _ => spawn::SpawnMode::PlayerLast,
        };
    }
    if let [x, y, z] = args.spawn_pos.as_slice() {
        opts.spawn.custom_mc = Some([*x, *y, *z]);
    }
    if explicit("spawn_yaw") {
        opts.spawn.yaw = args.spawn_yaw;
    }

    let mut cli_filter = filter::BlockFilterConfig {
        exclude_ids: args.exclude_blocks.clone(),
        exclude_namespaces: args.exclude_mods.clone(),
        exclude_masks: args.exclude_masks.clone(),
        ..Default::default()
    };
    for p in &args.filter_presets {
        let preset = match p.trim().to_ascii_lowercase().as_str() {
            "no_vegetation" => Some(filter::FilterPreset::NoVegetation),
            "no_water" => Some(filter::FilterPreset::NoWater),
            "no_lava" => Some(filter::FilterPreset::NoLava),
            "no_snow" => Some(filter::FilterPreset::NoSnow),
            "no_glass" => Some(filter::FilterPreset::NoGlass),
            "no_bedrock" => Some(filter::FilterPreset::NoBedrock),
            "vanilla_only" => Some(filter::FilterPreset::VanillaOnly),
            "selected_mods_only" => Some(filter::FilterPreset::SelectedModsOnly),
            "structures_only" => Some(filter::FilterPreset::StructuresOnly),
            _ => None,
        };
        if let Some(pr) = preset {
            cli_filter.presets.push(pr);
        }
    }
    for raw_rep in &args.replace_blocks {
        cli_filter.replacements.push(filter::parse_replacement_rule(raw_rep)?);
    }
    if !cli_filter.is_empty() {
        opts.block_filter = cli_filter;
    }
    Ok(opts)
}

fn run_cli_export(args: &CliArgs, opts: PipelineOptions) {
    if args.analyze {
        let code = match anvil::analysis::analyze(&opts) {
            Ok(report) => {
                if args.json {
                    println!("{}", serde_json::json!(report));
                } else {
                    println!("{}", report.summary(args.effective_lang() == "ru"));
                }
                report.exit_code(opts.strict)
            }
            Err(error) => {
                if args.json {
                    println!("{}", serde_json::json!({"error": error}));
                } else {
                    eprintln!("{error}");
                }
                1
            }
        };
        std::process::exit(code);
    }
    if opts.multi_map {
        let tiles = compute_multi_map_tiles(opts.effective_coords(), opts.scale, opts.tile_size);
        println!(
            "[Multi-Map] Exporting {} linked map tiles (scale {:.2}, tile_size={})",
            tiles.len(),
            opts.scale,
            if opts.tile_size > 0 { opts.tile_size } else { choose_auto_tile_size(opts.scale) }
        );
        let mut any_partial = false;
        for (r, c, tile_coords) in tiles {
            let mut tile_opts = opts.clone();
            tile_opts.coords = tile_coords;
            tile_opts.multi_map = false;
            tile_opts.full_height = false;
            if tile_opts.name == opts.name {
                tile_opts.name = format!("{}_r{}_c{}", opts.name, r, c);
            }
            tile_opts.map_name = format!("{}_r{}_c{}", opts.map_name, r, c);
            println!(
                "[Multi-Map] Tile r{} c{}: coords=({},{},{})..({},{},{}) -> {}",
                r, c,
                tile_coords.min_x, tile_coords.min_y, tile_coords.min_z,
                tile_coords.max_x, tile_coords.max_y, tile_coords.max_z,
                tile_opts.map_name
            );
            match run_export_pipeline(tile_opts, |_, _| {}) {
                Ok(summary) => {
                    println!("{}", summary.format_cli_report());
                    if summary.outcome_status() == ExportOutcomeStatus::PartialSuccess {
                        any_partial = true;
                    }
                }
                Err(e) => {
                    eprintln!("Status: FAILED on tile r{} c{} - {}", r, c, e);
                    std::process::exit(EXIT_CODE_FAILED);
                }
            }
        }
        if any_partial {
            std::process::exit(EXIT_CODE_PARTIAL_SUCCESS);
        }
        return;
    }
    match run_export_pipeline(opts, |_, _| {}) {
        Ok(summary) => {
            println!("{}", summary.format_cli_report());
            if summary.outcome_status() == ExportOutcomeStatus::PartialSuccess {
                if let Some(ref gma_err) = summary.gma_error {
                    eprintln!("GMA Error: {}", gma_err);
                }
                std::process::exit(summary.outcome_status().exit_code());
            }
        }
        Err(e) => {
            eprintln!("Status: FAILED - {}", e);
            std::process::exit(EXIT_CODE_FAILED);
        }
    }
}
