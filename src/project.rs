use crate::anvil::WorldCoords;
use crate::filter::BlockFilterConfig;
use crate::spawn::SpawnConfig;
use crate::PipelineOptions;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const PROJECT_FORMAT_VERSION: u32 = 1;
pub const PROJECT_EXTENSION: &str = "mcgmproj";
pub const MAX_RECENT_PROJECTS: usize = 10;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProjectCoords {
    pub min_x: i32,
    pub min_y: i32,
    pub min_z: i32,
    pub max_x: i32,
    pub max_y: i32,
    pub max_z: i32,
}

impl From<WorldCoords> for ProjectCoords {
    fn from(c: WorldCoords) -> Self {
        let n = c.normalized();
        Self {
            min_x: n.min_x,
            min_y: n.min_y,
            min_z: n.min_z,
            max_x: n.max_x,
            max_y: n.max_y,
            max_z: n.max_z,
        }
    }
}

impl From<&ProjectCoords> for WorldCoords {
    fn from(c: &ProjectCoords) -> Self {
        WorldCoords {
            min_x: c.min_x,
            min_y: c.min_y,
            min_z: c.min_z,
            max_x: c.max_x,
            max_y: c.max_y,
            max_z: c.max_z,
        }
        .normalized()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct McgmProject {
    #[serde(default = "default_project_version")]
    pub format_version: u32,
    #[serde(default)]
    pub world_path: String,
    #[serde(default = "default_dimension")]
    pub dimension: String,
    pub coords: ProjectCoords,
    #[serde(default = "default_scale")]
    pub scale: f64,
    #[serde(default = "default_name")]
    pub name: String,
    #[serde(default = "default_map_name")]
    pub map_name: String,
    #[serde(default = "default_category")]
    pub category: String,
    #[serde(default = "default_output_dir")]
    pub output_dir: String,
    #[serde(default = "default_true")]
    pub import_to_gmod: bool,
    #[serde(default)]
    pub export_vmf: bool,
    #[serde(default)]
    pub resource_packs: Vec<String>,
    #[serde(default)]
    pub no_resource_packs: bool,
    #[serde(default = "default_lighting")]
    pub lighting_style: String,
    #[serde(default)]
    pub hq_light: bool,
    #[serde(default)]
    pub fast_vrad: bool,
    #[serde(default = "default_one_f32")]
    pub ao_strength: f32,
    #[serde(default = "default_one_f32")]
    pub brightness: f32,
    #[serde(default = "default_one_f32")]
    pub saturation: f32,
    #[serde(default = "default_clouds")]
    pub cloud_mode: String,
    #[serde(default = "default_fog_mode")]
    pub fog_mode: String,
    #[serde(default)]
    pub view_distance_blocks: u32,
    #[serde(default = "default_true")]
    pub cloud_smooth_fade: bool,
    #[serde(default = "default_true")]
    pub cull_hidden_faces: bool,
    #[serde(default = "default_true")]
    pub optimize_grass_snow: bool,
    #[serde(default = "default_true")]
    pub optimize_distant_foliage: bool,
    #[serde(default)]
    pub foliage_distance_blocks: u32,
    #[serde(default)]
    pub remove_sealed_cavities: bool,
    #[serde(default = "default_true")]
    pub mc_physics: bool,
    #[serde(default)]
    pub force_vmf_brushes: bool,
    #[serde(default = "default_chunk_size")]
    pub chunk_size: usize,
    #[serde(default)]
    pub max_workers: usize,
    #[serde(default)]
    pub max_convex: usize,
    #[serde(default)]
    pub reuse_cache: bool,
    #[serde(default)]
    pub mod_snapshot: Option<String>,
    #[serde(default)]
    pub block_filter: BlockFilterConfig,
    #[serde(default)]
    pub spawn: SpawnConfig,
    #[serde(default = "default_profile")]
    pub optimization_profile: String,
    #[serde(default)]
    pub terrain_mode: crate::terrain::TerrainMode,
    #[serde(default = "default_water_mode")]
    pub water_mode: String,
    #[serde(default)]
    pub vertical_chunk_size: usize,
    #[serde(default)]
    pub seal_cut_boundaries: bool,
    #[serde(default = "default_foliage_quality")]
    pub foliage_quality: String,
    #[serde(default)]
    pub full_height: bool,
    #[serde(default)]
    pub multi_map: bool,
    #[serde(default)]
    pub tile_size: usize,
}

fn default_project_version() -> u32 {
    PROJECT_FORMAT_VERSION
}
fn default_dimension() -> String {
    "overworld".to_string()
}
fn default_scale() -> f64 {
    39.37
}
fn default_name() -> String {
    "mc_export".to_string()
}
fn default_map_name() -> String {
    "gm_mc_export".to_string()
}
fn default_category() -> String {
    "custom_mc".to_string()
}
fn default_output_dir() -> String {
    "output".to_string()
}
fn default_lighting() -> String {
    "minecraft".to_string()
}
fn default_clouds() -> String {
    "animated".to_string()
}
fn default_fog_mode() -> String {
    "auto".to_string()
}
fn default_true() -> bool {
    true
}
fn default_one_f32() -> f32 {
    1.0
}
fn default_chunk_size() -> usize {
    32
}
fn default_profile() -> String {
    "auto".to_string()
}
fn default_water_mode() -> String {
    "auto".to_string()
}
fn default_foliage_quality() -> String {
    "fancy".to_string()
}

impl Default for McgmProject {
    fn default() -> Self {
        Self::from_pipeline_options(&PipelineOptions::default())
    }
}

impl McgmProject {
    pub fn from_pipeline_options(opts: &PipelineOptions) -> Self {
        let (resource_packs, no_resource_packs) = match &opts.resource_packs {
            None => (Vec::new(), false),
            Some(v) if v.is_empty() => (Vec::new(), true),
            Some(v) => (
                v.iter().map(|p| p.to_string_lossy().to_string()).collect(),
                false,
            ),
        };
        Self {
            format_version: PROJECT_FORMAT_VERSION,
            world_path: opts.world_dir.to_string_lossy().to_string(),
            dimension: opts.dimension.clone(),
            coords: ProjectCoords::from(opts.coords),
            scale: opts.scale,
            name: opts.name.clone(),
            map_name: opts.map_name.clone(),
            category: opts.category.clone(),
            output_dir: opts.output_dir.to_string_lossy().to_string(),
            import_to_gmod: opts.import_to_gmod,
            export_vmf: opts.export_vmf,
            resource_packs,
            no_resource_packs,
            lighting_style: opts.lighting_style.clone(),
            hq_light: opts.hq_light,
            fast_vrad: opts.fast_vrad,
            ao_strength: opts.ao_strength,
            brightness: opts.brightness,
            saturation: opts.saturation,
            cloud_mode: opts.cloud_mode.clone(),
            fog_mode: opts.fog_mode.clone(),
            view_distance_blocks: opts.view_distance_blocks,
            cloud_smooth_fade: opts.cloud_smooth_fade,
            cull_hidden_faces: opts.cull_hidden_faces,
            optimize_grass_snow: opts.optimize_grass_snow,
            optimize_distant_foliage: opts.optimize_distant_foliage,
            foliage_distance_blocks: opts.foliage_distance_blocks,
            remove_sealed_cavities: opts.remove_sealed_cavities,
            mc_physics: opts.mc_physics,
            force_vmf_brushes: opts.force_vmf_brushes,
            chunk_size: opts.chunk_size,
            max_workers: opts.max_workers,
            max_convex: opts.max_convex,
            reuse_cache: opts.reuse_cache,
            mod_snapshot: opts
                .mod_snapshot
                .as_ref()
                .map(|p| p.to_string_lossy().to_string()),
            block_filter: opts.block_filter.clone(),
            spawn: opts.spawn.clone(),
            optimization_profile: opts.optimization_profile.clone(),
            terrain_mode: opts.terrain_mode,
            water_mode: opts.water_mode.clone(),
            vertical_chunk_size: opts.vertical_chunk_size,
            seal_cut_boundaries: opts.seal_cut_boundaries,
            foliage_quality: opts.foliage_quality.clone(),
            full_height: opts.full_height,
            multi_map: opts.multi_map,
            tile_size: opts.tile_size,
        }
    }

    pub fn to_pipeline_options(&self, base_dir: Option<&Path>) -> PipelineOptions {
        let resolve = |raw: &str| -> PathBuf {
            let p = PathBuf::from(raw);
            if p.is_absolute() || raw.trim().is_empty() {
                p
            } else if let Some(base) = base_dir {
                let joined = base.join(&p);
                if joined.exists() {
                    joined
                } else {
                    p
                }
            } else {
                p
            }
        };
        let resource_packs = if self.no_resource_packs {
            Some(Vec::new())
        } else if !self.resource_packs.is_empty() {
            Some(self.resource_packs.iter().map(|s| resolve(s)).collect())
        } else {
            None
        };
        PipelineOptions {
            world_dir: resolve(&self.world_path),
            coords: WorldCoords::from(&self.coords),
            dimension: self.dimension.clone(),
            name: self.name.clone(),
            category: self.category.clone(),
            map_name: self.map_name.clone(),
            output_dir: resolve(&self.output_dir),
            config_path: None,
            import_to_gmod: self.import_to_gmod,
            export_vmf: self.export_vmf,
            lighting_style: self.lighting_style.clone(),
            hq_light: self.hq_light,
            resource_packs,
            strict: false,
            fast_vrad: self.fast_vrad,
            mc_physics: self.mc_physics,
            force_vmf_brushes: self.force_vmf_brushes,
            scale: self.scale,
            chunk_size: self.chunk_size,
            max_workers: self.max_workers,
            max_convex: self.max_convex,
            reuse_cache: self.reuse_cache,
            cancel_flag: None,
            debug_log: None,
            mod_snapshot: self
                .mod_snapshot
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(resolve),
            cloud_mode: self.cloud_mode.clone(),
            fog_mode: self.fog_mode.clone(),
            view_distance_blocks: self.view_distance_blocks,
            cloud_smooth_fade: self.cloud_smooth_fade,
            cull_hidden_faces: self.cull_hidden_faces,
            optimize_grass_snow: self.optimize_grass_snow,
            optimize_distant_foliage: self.optimize_distant_foliage,
            foliage_distance_blocks: self.foliage_distance_blocks,
            remove_sealed_cavities: self.remove_sealed_cavities,
            ao_strength: self.ao_strength,
            brightness: self.brightness,
            saturation: self.saturation,
            block_filter: self.block_filter.clone(),
            spawn: self.spawn.clone(),
            optimization_profile: self.optimization_profile.clone(),
            terrain_mode: self.terrain_mode,
            water_mode: self.water_mode.clone(),
            vertical_chunk_size: self.vertical_chunk_size,
            seal_cut_boundaries: self.seal_cut_boundaries,
            foliage_quality: self.foliage_quality.clone(),
            full_height: self.full_height,
            multi_map: self.multi_map,
            tile_size: self.tile_size,
        }
    }

    pub fn save_to_file(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Failed creating directory {}: {}", parent.display(), e))?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| format!("Failed serializing project JSON: {}", e))?;
        std::fs::write(path, json)
            .map_err(|e| format!("Failed saving project {}: {}", path.display(), e))
    }

    /// Loads a `.mcgmproj` JSON file and returns `(project, portability_warnings)` so missing paths
    /// from another computer are reported gracefully without failing to open the project.
    pub fn load_from_file(path: &Path) -> Result<(Self, Vec<String>), String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("Failed reading project {}: {}", path.display(), e))?;
        let proj: Self = serde_json::from_str(text.trim_start_matches('\u{feff}'))
            .map_err(|e| format!("Invalid .mcgmproj JSON in {}: {}", path.display(), e))?;
        if proj.format_version == 0 || proj.format_version > PROJECT_FORMAT_VERSION {
            return Err(format!(
                "Unsupported project format_version {} (supported: 1..={})",
                proj.format_version, PROJECT_FORMAT_VERSION
            ));
        }

        let base_dir = path.parent();
        let mut warnings = Vec::new();
        let check_path = |raw: &str| -> bool {
            let p = PathBuf::from(raw);
            if p.exists() {
                return true;
            }
            if !p.is_absolute() {
                if let Some(base) = base_dir {
                    return base.join(&p).exists();
                }
            }
            false
        };

        if !proj.world_path.trim().is_empty() && !check_path(&proj.world_path) {
            warnings.push(format!("World path not found on this PC: {}", proj.world_path));
        }
        for rp in &proj.resource_packs {
            if !rp.trim().is_empty() && !check_path(rp) {
                warnings.push(format!("Resource pack not found: {}", rp));
            }
        }
        if let Some(ref snap) = proj.mod_snapshot {
            if !snap.trim().is_empty() && !check_path(snap) {
                warnings.push(format!("Mod snapshot path not found: {}", snap));
            }
        }

        Ok((proj, warnings))
    }
}

pub fn recent_projects_file_path() -> Option<PathBuf> {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .map(|d| d.join("mcgm").join("recent_projects.json"))
}

pub fn load_recent_projects(path: &Path) -> Vec<PathBuf> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<String>>(&text)
        .unwrap_or_default()
        .into_iter()
        .map(PathBuf::from)
        .take(MAX_RECENT_PROJECTS)
        .collect()
}

pub fn push_recent_project(path: &Path, project_file: &Path) -> Result<Vec<PathBuf>, String> {
    let mut list = load_recent_projects(path);
    let canon = project_file.to_string_lossy().to_string();
    list.retain(|p| !p.to_string_lossy().eq_ignore_ascii_case(&canon));
    list.insert(0, project_file.to_path_buf());
    list.truncate(MAX_RECENT_PROJECTS);

    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let strs: Vec<String> = list
        .iter()
        .map(|p| p.to_string_lossy().to_string())
        .collect();
    let json = serde_json::to_string_pretty(&strs).map_err(|e| e.to_string())?;
    std::fs::write(path, json).map_err(|e| e.to_string())?;
    Ok(list)
}
