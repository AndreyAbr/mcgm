use crate::anvil::{BlockState, VoxelGrid};
use crate::assets::{split_namespaced, BiomeColormaps, FaceDir, ModelElement, ObjTri, ResolvedBlockModel};
use crate::atlas::{
    tint_source, effective_biome_tint_with_colormaps, sign_base_key, RenderBucket, SignAtlas, TexRequestKey,
    TextureAtlas, UvRect,
};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet};

#[derive(Debug, Clone)]
pub struct MeshTri {
    pub material: Cow<'static, str>, // "terrain_opaque", "terrain_cutout", "terrain_translucent", "sign_atlas", "mc_water_flow"
    pub pos: [[f32; 3]; 3],
    pub norm: [[f32; 3]; 3],
    pub uv: [[f32; 2]; 3],
}

#[derive(Debug, Clone, Copy)]
pub struct MesherOptions {
    pub cull_hidden_faces: bool,
    pub optimize_grass_snow: bool,
    pub optimize_distant_foliage: bool,
    pub remove_sealed_cavities: bool,
    pub vertical_chunk_size: usize,
    pub seal_cut_boundaries: bool,
}

impl Default for MesherOptions {
    fn default() -> Self {
        Self {
            cull_hidden_faces: true,
            optimize_grass_snow: true,
            optimize_distant_foliage: true,
            remove_sealed_cavities: false,
            vertical_chunk_size: 0,
            seal_cut_boundaries: false,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct MeshStats {
    pub potential_faces: u64,
    pub culled_internal_faces: u64,
    pub culled_chunk_boundary_faces: u64,
    pub optimized_grass_overlays: u64,
    pub culled_snow_faces: u64,
    pub culled_sealed_cavity_faces: u64,
    pub opaque_tris: u64,
    pub foliage_tris: u64,
    pub cutout_tris: u64,
    pub translucent_tris: u64,
}

impl MeshStats {
    pub fn merge(&mut self, other: &Self) {
        self.potential_faces += other.potential_faces;
        self.culled_internal_faces += other.culled_internal_faces;
        self.culled_chunk_boundary_faces += other.culled_chunk_boundary_faces;
        self.optimized_grass_overlays += other.optimized_grass_overlays;
        self.culled_snow_faces += other.culled_snow_faces;
        self.culled_sealed_cavity_faces += other.culled_sealed_cavity_faces;
        self.opaque_tris += other.opaque_tris;
        self.foliage_tris += other.foliage_tris;
        self.cutout_tris += other.cutout_tris;
        self.translucent_tris += other.translucent_tris;
    }
}

#[derive(Debug, Clone)]
pub struct ChunkMesh {
    pub cx: i32,
    pub cy: i32,
    pub cz: i32,
    pub name: String,
    pub origin_source: [f64; 3],
    pub bounds_min: [f64; 3],
    pub bounds_max: [f64; 3],
    pub solid_tris: Vec<MeshTri>,       // terrain_opaque + terrain_cutout + sign_atlas
    pub foliage_tris: Vec<MeshTri>,     // optional separated distant decorative vegetation
    pub translucent_tris: Vec<MeshTri>, // terrain_translucent
    #[allow(dead_code)]
    pub has_cutout: bool,
    pub stats: MeshStats,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InteractableDoor {
    pub mc_pos: [i32; 3],
    pub box_coords: [f64; 6],
    pub origin: [f64; 3], // hinge pivot
    pub facing: String,
    pub hinge: String,
    pub open: bool,
    pub spawnflags: u32,
    pub mat_name: String, // door_<type>
    pub short_type: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InteractableButton {
    pub kind: String, // "button" or "lever"
    pub box_coords: [f64; 6],
    pub origin: [f64; 3],
    pub facing: String,
    pub face: String,
    pub move_dir: [f64; 3],
    pub target_ids: Vec<String>,
    pub powered: bool,
    pub material: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlockLight {
    pub pos: [f64; 3],
    pub color: String,
    pub brightness: i32,
    pub dist50: i32,
    pub dist0: i32,
}

#[derive(Debug, Clone)]
pub struct ParkourMarker {
    pub id: String,
    pub kind: crate::anvil::ParkourMarkerKind,
    pub name: String,
    pub mc_pos: [i32; 3],
    pub is_wall: bool,
    pub zone_min: [f64; 3],
    pub zone_max: [f64; 3],
    pub anchor_pos: [f64; 3],
    pub forward_dir: [f64; 2],
    pub yaw: f64,
}

#[derive(Debug, Clone, Default)]
pub struct ExtractedFeatures {
    pub ambient_occlusion: bool,
    pub(crate) blends: HashMap<usize, Vec<Vegetation>>,
    pub doors: Vec<InteractableDoor>,
    pub door_block_names: HashSet<String>,
    pub door_voxels: HashSet<(i32, i32, i32)>,
    pub flat_water_voxels: HashSet<(i32, i32, i32)>,
    pub skip_mesh_bits: Vec<u64>,
    pub buttons: Vec<InteractableButton>,
    pub lights: Vec<BlockLight>,
    pub spawn_points_mc: Vec<[f64; 3]>,
}

#[derive(Clone, Copy)]
enum NameMatch {
    Prefix(&'static str),
    Suffix(&'static str),
    Contains(&'static str),
}

impl NameMatch {
    #[inline]
    fn matches(self, s: &str) -> bool {
        match self {
            Self::Prefix(p) => s.starts_with(p),
            Self::Suffix(p) => s.ends_with(p),
            Self::Contains(p) => s.contains(p),
        }
    }
}

#[derive(Clone, Copy)]
struct OccluderRule {
    matcher: NameMatch,
    except: Option<&'static str>,
}

const NON_OCCLUDER_EXACT: &[&str] = &[
    "farmland",
    "leaves",
    "iron_bars",
    "ice",
    "frosted_ice",
    "slime_block",
    "honey_block",
    "cobweb",
    "ladder",
    "vine",
    "dandelion",
    "poppy",
    "blue_orchid",
    "allium",
    "azure_bluet",
    "oxeye_daisy",
    "lily_of_the_valley",
    "wither_rose",
    "rose_bush",
    "peony",
    "lilac",
    "pitcher_plant",
    "pitcher_crop",
    "wildflowers",
    "open_eyeblossom",
    "closed_eyeblossom",
    "eyeblossom",
    "dead_bush",
    "bush",
    "sugar_cane",
    "wheat",
    "carrots",
    "potatoes",
    "beetroots",
    "nether_wart",
    "cocoa",
    "red_mushroom",
    "brown_mushroom",
    "crimson_fungus",
    "warped_fungus",
    "crimson_roots",
    "warped_roots",
    "hanging_roots",
    "mangrove_roots",
    "nether_sprouts",
    "glow_lichen",
    "sculk_vein",
    "resin_clump",
    "seagrass",
    "tall_seagrass",
    "kelp",
    "kelp_plant",
    "lily_pad",
    "sea_pickle",
    "frogspawn",
    "azalea",
    "flowering_azalea",
    "spore_blossom",
    "big_dripleaf",
    "small_dripleaf",
    "mangrove_propagule",
    "pale_hanging_moss",
    "chorus_plant",
    "redstone_wire",
    "repeater",
    "comparator",
    "tripwire",
    "tripwire_hook",
    "daylight_detector",
    "stonecutter",
    "grindstone",
    "beacon",
    "conduit",
    "end_portal_frame",
    "dragon_egg",
    "turtle_egg",
    "sniffer_egg",
    "cake",
    "candle",
    "pointed_dripstone",
    "lightning_rod",
    "heavy_core",
    "decorated_pot",
    "amethyst_cluster",
    "end_portal",
    "end_gateway",
    "nether_portal",
    "barrier",
    "light",
    "structure_void",
    "piston_head",
    "moving_piston",
    "spawner",
    "mob_spawner",
    "trial_spawner",
    "vault",
    "copper_golem_statue",
    "lever",
    "lava",
    "flowing_lava",
    "water",
    "flowing_water",
    "cactus",
    "anvil",
    "chipped_anvil",
    "damaged_anvil",
    "enchanting_table",
    "brewing_stand",
    "hopper",
    "cauldron",
    "lectern",
    "bell",
    "chain",
    "end_rod",
    "composter",
    "scaffolding",
    "bamboo",
    "flower_pot",
    "leaf_litter",
    "fallen_leaves",
    "leaf_carpet",
    "pink_petals",
    "sculk_sensor",
    "calibrated_sculk_sensor",
    "sculk_shrieker",
    "dried_ghast",
];

const NON_OCCLUDER_RULES: &[OccluderRule] = &[
    OccluderRule { matcher: NameMatch::Prefix("potted_"), except: None },
    OccluderRule { matcher: NameMatch::Suffix("_leaves"), except: None },
    OccluderRule { matcher: NameMatch::Suffix("_stairs"), except: None },
    OccluderRule { matcher: NameMatch::Suffix("_fence"), except: None },
    OccluderRule { matcher: NameMatch::Suffix("_fence_gate"), except: None },
    OccluderRule { matcher: NameMatch::Suffix("_wall"), except: None },
    OccluderRule { matcher: NameMatch::Suffix("_pane"), except: None },
    OccluderRule { matcher: NameMatch::Suffix("_door"), except: None },
    OccluderRule { matcher: NameMatch::Suffix("_trapdoor"), except: None },
    OccluderRule { matcher: NameMatch::Suffix("_bed"), except: None },
    OccluderRule { matcher: NameMatch::Suffix("_tulip"), except: None },
    OccluderRule { matcher: NameMatch::Suffix("_bush"), except: None },
    OccluderRule { matcher: NameMatch::Suffix("_stem"), except: Some("mushroom_stem") },
    OccluderRule { matcher: NameMatch::Suffix("_coral"), except: None },
    OccluderRule { matcher: NameMatch::Suffix("_cake"), except: None },
    OccluderRule { matcher: NameMatch::Suffix("_candle"), except: None },
    OccluderRule { matcher: NameMatch::Suffix("_head"), except: None },
    OccluderRule { matcher: NameMatch::Suffix("_skull"), except: None },
    OccluderRule { matcher: NameMatch::Suffix("_amethyst_bud"), except: None },
    OccluderRule { matcher: NameMatch::Suffix("shulker_box"), except: None },
    OccluderRule { matcher: NameMatch::Suffix("_grate"), except: None },
    OccluderRule { matcher: NameMatch::Suffix("_bars"), except: None },
    OccluderRule { matcher: NameMatch::Suffix("_chain"), except: None },
    OccluderRule { matcher: NameMatch::Suffix("_lightning_rod"), except: None },
    OccluderRule { matcher: NameMatch::Suffix("_shelf"), except: None },
    OccluderRule { matcher: NameMatch::Suffix("_copper_golem_statue"), except: None },
    OccluderRule { matcher: NameMatch::Suffix("_cauldron"), except: None },
    OccluderRule { matcher: NameMatch::Contains("leaves"), except: None },
    OccluderRule { matcher: NameMatch::Contains("glass"), except: None },
    OccluderRule { matcher: NameMatch::Contains("torch"), except: None },
    OccluderRule { matcher: NameMatch::Contains("lantern"), except: None },
    OccluderRule { matcher: NameMatch::Contains("sign"), except: None },
    OccluderRule { matcher: NameMatch::Contains("banner"), except: None },
    OccluderRule { matcher: NameMatch::Contains("chest"), except: None },
    OccluderRule { matcher: NameMatch::Contains("sapling"), except: None },
    OccluderRule { matcher: NameMatch::Contains("flower"), except: None },
    OccluderRule { matcher: NameMatch::Contains("vine"), except: None },
    OccluderRule { matcher: NameMatch::Contains("_coral_fan"), except: None },
    OccluderRule { matcher: NameMatch::Contains("grass"), except: Some("grass_block") },
    OccluderRule { matcher: NameMatch::Contains("fern"), except: None },
    OccluderRule { matcher: NameMatch::Contains("rail"), except: None },
    OccluderRule { matcher: NameMatch::Contains("button"), except: None },
    OccluderRule { matcher: NameMatch::Contains("pressure_plate"), except: None },
    OccluderRule { matcher: NameMatch::Contains("carpet"), except: None },
    OccluderRule { matcher: NameMatch::Contains("fire"), except: None },
];

const CREATE_NON_OCCLUDER_TOKENS: &[&str] = &[
    "cogwheel", "shaft", "belt", "pipe", "track", "girder", "funnel", "chute", "wheel",
];

pub fn is_full_opaque_occluder(state: &BlockState) -> bool {
    if state.is_air || state.is_water_tag {
        return false;
    }
    let s = state.short_name();
    if NON_OCCLUDER_EXACT.contains(&s) {
        return false;
    }
    let is_solid_opaque_override = matches!(
        s,
        "sea_lantern"
            | "jack_o_lantern"
            | "crimson_stem"
            | "warped_stem"
            | "stripped_crimson_stem"
            | "stripped_warped_stem"
            | "mushroom_stem"
            | "nether_wart_block"
            | "brown_mushroom_block"
            | "red_mushroom_block"
            | "muddy_mangrove_roots"
            | "dried_kelp_block"
    ) || s.ends_with("_coral_block")
        || s.ends_with("_block");
    if !is_solid_opaque_override
        && NON_OCCLUDER_RULES
            .iter()
            .any(|r| r.matcher.matches(s) && r.except != Some(s))
    {
        return false;
    }
    if s == "snow" {
        let layers: i32 = state.prop("layers").and_then(|v| v.parse().ok()).unwrap_or(1);
        return layers >= 8;
    }
    if s.ends_with("_slab") {
        return state.prop("type") == Some("double");
    }
    if state.name.starts_with("create:") && CREATE_NON_OCCLUDER_TOKENS.iter().any(|t| s.contains(t)) {
        return false;
    }
    true
}

#[inline]
fn is_carpet_name(s: &str) -> bool {
    s.ends_with("_carpet") || s == "carpet" || s == "moss_carpet" || s == "pale_moss_carpet"
}

#[inline]
fn is_lava_name(s: &str) -> bool {
    s == "lava" || s == "flowing_lava"
}

#[inline]
fn is_water_host(bs: &BlockState) -> bool {
    bs.is_water_tag
        || bs.waterlogged
        || matches!(
            bs.short_name(),
            "seagrass" | "tall_seagrass" | "kelp" | "kelp_plant"
        )
}

#[inline]
fn is_leaves_name(s: &str) -> bool {
    if matches!(
        s,
        "leaf_litter" | "fallen_leaves" | "leaf_carpet" | "pink_petals" | "moss_carpet"
    ) {
        return false;
    }
    s == "leaves" || s.ends_with("_leaves") || s.contains("leaves")
}

#[inline]
fn is_self_culling_translucent(s: &str) -> bool {
    matches!(
        s,
        "ice" | "frosted_ice" | "slime_block" | "honey_block" | "nether_portal"
    )
}

#[cfg(test)]
pub fn should_cull_face(self_block: &BlockState, neighbor_block: &BlockState, face: FaceDir) -> bool {
    should_cull_face_with_occluder(self_block, neighbor_block, is_full_opaque_occluder(neighbor_block), face)
}

const CULL_AIR: u16 = 1 << 0;
const CULL_WATER: u16 = 1 << 1;
const CULL_LAVA: u16 = 1 << 2;
const CULL_LEAVES: u16 = 1 << 3;
const CULL_SNOW: u16 = 1 << 4;
const CULL_CARPET: u16 = 1 << 5;
const CULL_FARMLAND_OR_PATH: u16 = 1 << 6;
const CULL_OCCLUDER: u16 = 1 << 7;
const CULL_WATER_HOST: u16 = 1 << 8;
const CULL_BOTTOM_SLAB: u16 = 1 << 9;
const CULL_TOP_SLAB: u16 = 1 << 10;
const CULL_SLAB: u16 = CULL_BOTTOM_SLAB | CULL_TOP_SLAB;

#[derive(Clone, Copy)]
struct PaletteCullInfo {
    pid: u16,
    flags: u16,
    snow_layers: u8,
    fluid_level: u8,
    opaque_face_mask: u8, // bit 0..5 = FaceDir full opaque boundary coverage
    self_cull_group: u16, // 0 = none, >0 = glass/ice/slime/honey/nether_portal group id
}

#[inline]
fn face_dir_bit(dir: FaceDir) -> u8 {
    match dir {
        FaceDir::Up => 1 << 0,
        FaceDir::Down => 1 << 1,
        FaceDir::North => 1 << 2,
        FaceDir::South => 1 << 3,
        FaceDir::East => 1 << 4,
        FaceDir::West => 1 << 5,
    }
}

/// Returns true for small decorative non-structural plants suitable for separate distant culling.
/// Never matches grass_block, dirt, leaves, logs, crops, vines, or potted plants.
pub fn is_distant_foliage_block(state: &BlockState) -> bool {
    if state.is_air || state.is_water_tag {
        return false;
    }
    let s = state.short_name();
    if matches!(
        s,
        "grass_block"
            | "dirt"
            | "coarse_dirt"
            | "podzol"
            | "mycelium"
            | "snow"
            | "snow_block"
            | "vine"
            | "sugar_cane"
            | "bamboo"
            | "cactus"
            | "seagrass"
            | "tall_seagrass"
            | "kelp"
            | "kelp_plant"
            | "lily_pad"
    ) || s.starts_with("potted_")
        || s.contains("leaves")
        || s.ends_with("_log")
        || s.ends_with("_stem")
        || s.ends_with("_block")
    {
        return false;
    }
    matches!(
        s,
        "short_grass"
            | "tall_grass"
            | "grass"
            | "fern"
            | "large_fern"
            | "dead_bush"
            | "short_dry_grass"
            | "tall_dry_grass"
            | "bush"
            | "firefly_bush"
            | "dandelion"
            | "poppy"
            | "blue_orchid"
            | "allium"
            | "azure_bluet"
            | "oxeye_daisy"
            | "cornflower"
            | "lily_of_the_valley"
            | "wither_rose"
            | "sunflower"
            | "lilac"
            | "rose_bush"
            | "peony"
            | "torchflower"
            | "pitcher_plant"
            | "pink_petals"
            | "wildflowers"
            | "open_eyeblossom"
            | "closed_eyeblossom"
            | "eyeblossom"
            | "cactus_flower"
            | "red_mushroom"
            | "brown_mushroom"
            | "crimson_fungus"
            | "warped_fungus"
            | "crimson_roots"
            | "warped_roots"
            | "nether_sprouts"
            | "leaf_litter"
            | "fallen_leaves"
            | "sweet_berry_bush"
    ) || s.ends_with("_tulip")
}

/// Merges two-layer full-cube grass/overlay models (e.g. `minecraft:grass_block`) into a single
/// composited opaque cube using `mcgm_composite::<base>|<overlay>`, eliminating duplicate coplanar quads.
/// Returns the number of palette entries optimized.
pub fn optimize_grass_overlay_models(
    palette: &[BlockState],
    models: &mut [ResolvedBlockModel],
) -> usize {
    let mut optimized = 0usize;
    let is_full_cube_unrotated = |el: &ModelElement| {
        el.rotation.is_none()
            && el.rot_x == 0
            && el.rot_y == 0
            && el.rot_z == 0
            && el.from.iter().all(|&v| v.abs() < 0.01)
            && el.to.iter().all(|&v| (v - 16.0).abs() < 0.01)
    };
    let horiz = [FaceDir::North, FaceDir::South, FaceDir::East, FaceDir::West];

    for (pid, model) in models.iter_mut().enumerate() {
        let Some(bs) = palette.get(pid) else { continue };
        if !is_full_opaque_occluder(bs) {
            continue;
        }
        let ResolvedBlockModel::Elements(els) = model else { continue };
        if els.len() != 2 || !is_full_cube_unrotated(&els[0]) || !is_full_cube_unrotated(&els[1]) {
            continue;
        }
        if els[0].faces.len() != 6 || els[1].faces.len() != 4 {
            continue;
        }
        let can_merge = horiz.iter().all(|dir| {
            let Some(base_f) = els[0].faces.get(dir) else { return false };
            let Some(ov_f) = els[1].faces.get(dir) else { return false };
            ov_f.tint_index.is_some()
                && base_f.tint_index.is_none()
                && base_f.rotation == ov_f.rotation
                && base_f.uv == ov_f.uv
                && !base_f.texture.starts_with(crate::atlas::COMPOSITE_TEX_PREFIX)
                && !ov_f.texture.starts_with(crate::atlas::COMPOSITE_TEX_PREFIX)
        });
        if !can_merge {
            continue;
        }
        let ov_faces = els.pop().unwrap().faces;
        let base_el = &mut els[0];
        for dir in horiz {
            if let (Some(base_f), Some(ov_f)) = (base_el.faces.get_mut(&dir), ov_faces.get(&dir)) {
                base_f.texture = format!(
                    "{}{}|{}",
                    crate::atlas::COMPOSITE_TEX_PREFIX,
                    base_f.texture,
                    ov_f.texture
                );
                base_f.tint_index = ov_f.tint_index;
            }
        }
        optimized += 1;
    }
    optimized
}

fn build_palette_cull_info(palette: &[BlockState], palette_occluder: &[bool]) -> Vec<PaletteCullInfo> {
    let mut self_cull_map: HashMap<String, u16> = HashMap::new();
    let mut next_group: u16 = 1;

    palette
        .iter()
        .enumerate()
        .map(|(pid, bs)| {
            let s = bs.short_name();
            let mut flags = 0u16;
            if bs.is_air {
                flags |= CULL_AIR;
            }
            if bs.is_water_tag {
                flags |= CULL_WATER;
            }
            if is_water_host(bs) {
                flags |= CULL_WATER_HOST;
            }
            if is_lava_name(s) {
                flags |= CULL_LAVA;
            }
            if is_leaves_name(s) {
                flags |= CULL_LEAVES;
            }
            if s == "snow" {
                flags |= CULL_SNOW;
            }
            if is_carpet_name(s) {
                flags |= CULL_CARPET;
            }
            if matches!(s, "farmland" | "dirt_path") {
                flags |= CULL_FARMLAND_OR_PATH;
            }
            if palette_occluder.get(pid).copied().unwrap_or(false) {
                flags |= CULL_OCCLUDER;
            }

            let snow_layers = if s == "snow" {
                bs.prop("layers").and_then(|v| v.parse::<u8>().ok()).unwrap_or(1)
            } else {
                0
            };
            let fluid_level = if bs.is_water_tag || is_lava_name(s) {
                bs.prop("level").and_then(|v| v.parse::<u8>().ok()).unwrap_or(0)
            } else {
                0
            };
            let self_cull_group = if (s.contains("glass") && !s.ends_with("_pane")) || is_self_culling_translucent(s) {
                *self_cull_map.entry(s.to_string()).or_insert_with(|| {
                    let g = next_group;
                    next_group = next_group.saturating_add(1);
                    g
                })
            } else {
                0
            };

            PaletteCullInfo {
                pid: pid as u16,
                flags,
                snow_layers,
                fluid_level,
                opaque_face_mask: 0,
                self_cull_group,
            }
        })
        .collect()
}

#[inline]
fn should_cull_pid(
    self_info: PaletteCullInfo,
    nei_info: PaletteCullInfo,
    face: FaceDir,
    use_directional_mask: bool,
) -> bool {
    if (nei_info.flags & CULL_AIR) != 0 {
        return false;
    }
    let is_horiz = !matches!(face, FaceDir::Up | FaceDir::Down);
    if is_horiz && (self_info.flags & nei_info.flags & CULL_SLAB) != 0 {
        return true;
    }
    if !is_horiz && ((self_info.flags & nei_info.flags) & CULL_WATER) != 0 {
        return true;
    }
    if !is_horiz && (self_info.flags & CULL_WATER) != 0 && (nei_info.flags & CULL_WATER_HOST) != 0 {
        return true;
    }
    if (self_info.flags & (CULL_WATER | CULL_LAVA)) != 0
        && is_horiz
        && (nei_info.flags & CULL_FARMLAND_OR_PATH) != 0
        && self_info.fluid_level < 8
    {
        return true;
    }
    if !is_horiz && ((self_info.flags & nei_info.flags) & CULL_LAVA) != 0 {
        return true;
    }
    if ((self_info.flags & nei_info.flags) & CULL_LEAVES) != 0 {
        return true;
    }
    if self_info.self_cull_group != 0 && self_info.self_cull_group == nei_info.self_cull_group {
        return true;
    }
    if ((self_info.flags & nei_info.flags) & CULL_SNOW) != 0
        && is_horiz
        && nei_info.snow_layers >= self_info.snow_layers
    {
        return true;
    }
    if ((self_info.flags & nei_info.flags) & CULL_CARPET) != 0 && is_horiz {
        return true;
    }
    if (nei_info.flags & CULL_OCCLUDER) != 0 {
        return true;
    }
    if use_directional_mask {
        let opp_bit = face_dir_bit(face_dir_opposite(face));
        if (nei_info.opaque_face_mask & opp_bit) != 0 {
            return true;
        }
    }
    false
}

#[inline]
#[cfg(test)]
fn should_cull_face_with_occluder(
    self_block: &BlockState,
    neighbor_block: &BlockState,
    neighbor_is_occluder: bool,
    face: FaceDir,
) -> bool {
    if neighbor_block.is_air {
        return false;
    }
    if self_block.is_water_tag && neighbor_block.is_water_tag {
        return true;
    }
    let s_self = self_block.short_name();
    let s_nei = neighbor_block.short_name();
    if (self_block.is_water_tag || is_lava_name(s_self))
        && !matches!(face, FaceDir::Up | FaceDir::Down)
        && matches!(s_nei, "farmland" | "dirt_path")
    {
        let lvl: i32 = self_block
            .prop("level")
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        if lvl < 8 {
            return true;
        }
    }
    if is_lava_name(s_self) && is_lava_name(s_nei) {
        return true;
    }
    if is_leaves_name(s_self) && is_leaves_name(s_nei) {
        return true;
    }
    if s_self.contains("glass") && !s_self.ends_with("_pane") && s_self == s_nei {
        return true;
    }
    if is_self_culling_translucent(s_self) && s_self == s_nei {
        return true;
    }
    if s_self == "snow" && s_nei == "snow" && !matches!(face, FaceDir::Up | FaceDir::Down) {
        let l_self: i32 = self_block.prop("layers").and_then(|v| v.parse().ok()).unwrap_or(1);
        let l_nei: i32 = neighbor_block.prop("layers").and_then(|v| v.parse().ok()).unwrap_or(1);
        if l_nei >= l_self {
            return true;
        }
    }
    if is_carpet_name(s_self) && is_carpet_name(s_nei) && !matches!(face, FaceDir::Up | FaceDir::Down) {
        return true;
    }
    neighbor_is_occluder
}

fn model_has_full_cube(model: &ResolvedBlockModel) -> bool {
    match model {
        ResolvedBlockModel::Elements(els) => els.iter().any(|el| {
            el.rotation.is_none()
                && el.faces.len() >= 6
                && el.from[0] <= 0.01
                && el.from[1] <= 0.01
                && el.from[2] <= 0.01
                && el.to[0] >= 15.99
                && el.to[1] >= 15.99
                && el.to[2] >= 15.99
        }),
        ResolvedBlockModel::Obj(_) | ResolvedBlockModel::Empty => false,
    }
}

pub fn compute_world_origin_mc(grid: &VoxelGrid) -> [f64; 3] {
    let c = grid.coords;
    [
        (c.min_x as f64 + c.max_x as f64) * 0.5 + 0.5,
        c.min_y as f64,
        (c.min_z as f64 + c.max_z as f64) * 0.5 + 0.5,
    ]
}

#[inline]
pub fn mc_point_to_source(mc: [f64; 3], origin_mc: [f64; 3], scale: f64) -> [f32; 3] {
    [
        ((mc[0] - origin_mc[0]) * scale) as f32,
        (-(mc[2] - origin_mc[2]) * scale) as f32,
        ((mc[1] - origin_mc[1]) * scale) as f32,
    ]
}

#[inline]
pub fn mc_normal_to_source(n: [f32; 3]) -> [f32; 3] {
    [n[0], -n[2], n[1]]
}

struct PaletteFeatMeta {
    seen_start: usize,
    blend: bool,
    biome_count: usize,
    is_air: bool,
    is_door: bool,
    is_fence_gate: bool,
    is_trapdoor: bool,
    is_trigger: bool,
    is_flat_water_candidate: bool,
    is_flowing_water: bool,
    is_occluder: bool,
    contains_flat_water: bool,
    below_ok_for_flat_water: bool,
    light_spec: Option<(&'static str, i32, u8)>,
}

type RawLightCandidate = (u8, i32, i32, i32, f64, f64, f64, String, i32);

// Use the same coordinates and rounding during request collection and baking.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) struct Vegetation([[u8; 3]; 2]);

fn vegetation_palette(grid: &VoxelGrid, colormaps: Option<&BiomeColormaps>) -> Vec<Vegetation> {
    grid.biome_palette
        .iter()
        .map(|name| {
            let (grass, foliage, _) = match colormaps {
                Some(cm) => cm.sample_biome_tints(name),
                None => crate::assets::collect_known_biome_tints(name),
            };
            Vegetation([grass, foliage])
        })
        .collect()
}

// A three-block span crosses at most one 4-block biome cell boundary.
// Coalesce samples in the same cell before looking up any colors.
fn blend_axis(i: usize, size: usize, min: i32, compact: bool) -> [(usize, u16); 3] {
    let lo = i.saturating_sub(1);
    let hi = (i + 1).min(size - 1);
    let mut samples = [(i, 1), (lo, u16::from(i != lo)), (hi, u16::from(i != hi))];
    if compact {
        let local = (min + i as i32).rem_euclid(4);
        if local != 0 {
            samples[0].1 += samples[1].1;
            samples[1].1 = 0;
        }
        if local != 3 {
            samples[0].1 += samples[2].1;
            samples[2].1 = 0;
        }
    }
    samples
}

fn blend_at(
    grid: &VoxelGrid,
    colors: &[Vegetation],
    x: usize,
    y: usize,
    z: usize,
) -> Option<Vegetation> {
    let compact = grid.biomes.len() != grid.blocks.len();
    let xs = blend_axis(x, grid.coords.size_x(), grid.coords.min_x, compact);
    let zs = blend_axis(z, grid.coords.size_z(), grid.coords.min_z, compact);
    if xs[1].1 + xs[2].1 + zs[1].1 + zs[2].1 == 0 {
        return None;
    }
    let center = colors[grid.get_biome_id(x, y, z)];
    let mut sum = [[0u16; 3]; 2];
    let mut count = 0;
    for (nz, wz) in zs {
        if wz == 0 { continue; }
        for (nx, wx) in xs {
            if wx == 0 { continue; }
            let weight = wx * wz;
            let sample = if nx == x && nz == z { center } else { colors[grid.get_biome_id(nx, y, nz)] };
            count += weight;
            for (dst, rgb) in sum.iter_mut().zip(sample.0) {
                for (v, c) in dst.iter_mut().zip(rgb) {
                    *v += u16::from(c) * weight;
                }
            }
        }
    }
    let result = Vegetation(sum.map(|rgb| rgb.map(|v| ((v + count / 2) / count) as u8)));
    (result != center).then_some(result)
}

// Keep the same bounded subset regardless of Rayon worker order.
fn remember_blend(set: &mut BTreeSet<Vegetation>, color: Vegetation) {
    if set.len() == 32 && set.last().is_some_and(|&last| color >= last) {
        return;
    }
    if set.insert(color) && set.len() > 32 {
        set.pop_last();
    }
}

fn mixed_tint(source: crate::atlas::TintSource, color: Vegetation) -> Option<[u8; 3]> {
    match source {
        crate::atlas::TintSource::Grass => Some(color.0[0]),
        crate::atlas::TintSource::Foliage => Some(color.0[1]),
        _ => None,
    }
}

struct SliceFeatureAcc {
    blends: HashMap<usize, BTreeSet<Vegetation>>,
    doors: Vec<InteractableDoor>,
    door_block_names: HashSet<String>,
    door_voxels: Vec<(i32, i32, i32)>,
    flat_water_voxels: Vec<(i32, i32, i32)>,
    raw_triggers: Vec<([i32; 3], InteractableButton)>,
    raw_lights: Vec<RawLightCandidate>,
    seen_pid_biome: Vec<u64>,
}

impl SliceFeatureAcc {
    fn new(seen_words: usize) -> Self {
        Self {
            doors: Vec::new(),
            door_block_names: HashSet::new(),
            door_voxels: Vec::new(),
            flat_water_voxels: Vec::new(),
            raw_triggers: Vec::new(),
            raw_lights: Vec::new(),
            blends: HashMap::new(),
            seen_pid_biome: vec![0u64; seen_words],
        }
    }

    fn merge(mut self, other: Self) -> Self {
        for (pid, values) in other.blends {
            let colors = self.blends.entry(pid).or_default();
            for color in values {
                remember_blend(colors, color);
            }
        }
        self.doors.extend(other.doors);
        self.door_block_names.extend(other.door_block_names);
        self.door_voxels.extend(other.door_voxels);
        self.flat_water_voxels.extend(other.flat_water_voxels);
        self.raw_triggers.extend(other.raw_triggers);
        self.raw_lights.extend(other.raw_lights);
        for (dst, src) in self.seen_pid_biome.iter_mut().zip(other.seen_pid_biome.iter()) {
            *dst |= *src;
        }
        self
    }
}

#[allow(dead_code)]
pub fn extract_features_and_requests(
    grid: &VoxelGrid,
    models: &[ResolvedBlockModel],
    origin_mc: [f64; 3],
    scale: f64,
) -> (ExtractedFeatures, HashSet<TexRequestKey>) {
    extract_features_and_requests_with_colormaps(grid, models, origin_mc, scale, None)
}

pub fn extract_features_and_requests_with_colormaps(
    grid: &VoxelGrid,
    models: &[ResolvedBlockModel],
    origin_mc: [f64; 3],
    scale: f64,
    colormaps: Option<&BiomeColormaps>,
) -> (ExtractedFeatures, HashSet<TexRequestKey>) {
    let mut feat = ExtractedFeatures::default();
    let mut requests = HashSet::new();

    let c = grid.coords;
    let sx = c.size_x();
    let sy = c.size_y();
    let sz = c.size_z();

    let num_biomes = grid.biome_palette.len().max(1);
    let colors = vegetation_palette(grid, colormaps);
    let mut seen_bits = 0;

    let pal_meta: Vec<PaletteFeatMeta> = grid
        .palette
        .iter()
        .enumerate()
        .map(|(pid, bs)| {
            // Fixed-color models need only one bit, even in a multi-biome world.
            let mut varies = false;
            let mut blend = false;
            if num_biomes > 1 {
                if let Some(ResolvedBlockModel::Elements(elements)) = models.get(pid) {
                    for face in elements.iter().flat_map(|el| el.faces.values()) {
                        let source = tint_source(&bs.name, &face.texture, face.tint_index);
                        varies |= source.varies();
                        if matches!(source, crate::atlas::TintSource::Grass | crate::atlas::TintSource::Foliage) {
                            blend = !bs.is_water_tag;
                            break;
                        }
                    }
                }
            }
            let biome_count = if varies { num_biomes } else { 1 };
            let seen_start = seen_bits;
            seen_bits += biome_count;
            let sname = bs.short_name();
            let is_occluder = is_full_opaque_occluder(bs);
            let is_flat_water_candidate = crate::collision::is_water_brush_eligible(bs)
                || matches!(sname, "seagrass" | "tall_seagrass" | "kelp" | "kelp_plant");
            let is_flowing_water = bs.is_water_tag
                && bs
                    .prop("level")
                    .and_then(|v| v.parse::<u8>().ok())
                    .unwrap_or(0)
                    >= 1;
            let contains_flat_water = is_flat_water_candidate
                || is_occluder
                || matches!(sname, "farmland" | "dirt_path");
            let below_ok_for_flat_water = bs.is_water_tag || is_occluder || !bs.is_air;
            PaletteFeatMeta {
                seen_start,
                blend,
                biome_count,
                is_air: bs.is_air,
                is_door: sname.ends_with("_door"),
                is_fence_gate: sname.ends_with("_fence_gate"),
                is_trapdoor: sname.ends_with("_trapdoor"),
                is_trigger: sname.ends_with("_button") || sname == "lever",
                is_flat_water_candidate,
                is_flowing_water,
                is_occluder,
                contains_flat_water,
                below_ok_for_flat_water,
                light_spec: block_light_spec(bs),
            }
        })
        .collect();

    let seen_words = seen_bits.div_ceil(64);
    let mut acc = (0..sy)
        .into_par_iter()
        .fold(
            || SliceFeatureAcc::new(seen_words),
            |mut acc, gy| {
                let wy = c.min_y + gy as i32;
                for gz in 0..sz {
                    let wz = c.min_z + gz as i32;
                    let row = (gy * sz + gz) * sx;
                    for gx in 0..sx {
                        let wx = c.min_x + gx as i32;
                        let pid = grid.blocks[row + gx] as usize;
                        let pm = &pal_meta[pid];
                        if pm.is_air {
                            continue;
                        }
                        let bs = &grid.palette[pid];
                        let sname = bs.short_name();

                        // Doors
                        if pm.is_door {
                            acc.door_voxels.push((wx, wy, wz));
                            acc.door_block_names.insert(bs.name.clone());
                            let half = bs.prop("half").unwrap_or("lower");
                            let below_is_door = wy > c.min_y && {
                                let bl_pid = grid.blocks[((gy - 1) * sz + gz) * sx + gx] as usize;
                                pal_meta[bl_pid].is_door
                                    && grid.palette[bl_pid].prop("half") != Some("upper")
                            };
                            if half == "lower" || !below_is_door {
                                let upper_bs = if half == "lower" && gy + 1 < sy {
                                    let ab_pid = grid.blocks[((gy + 1) * sz + gz) * sx + gx] as usize;
                                    if pal_meta[ab_pid].is_door
                                        && grid.palette[ab_pid].prop("half") == Some("upper")
                                    {
                                        Some(&grid.palette[ab_pid])
                                    } else {
                                        None
                                    }
                                } else {
                                    None
                                };
                                let is_two_high = upper_bs.is_some();
                                let facing = bs.prop("facing").unwrap_or("north").to_string();
                                let hinge = bs
                                    .prop("hinge")
                                    .or_else(|| upper_bs.and_then(|u| u.prop("hinge")))
                                    .unwrap_or("left")
                                    .to_string();
                                let open = bs.prop("open").map(|v| v == "true").unwrap_or(false);
                                let (door_box, origin, spawnflags) = compute_door_geometry(
                                    wx,
                                    wy,
                                    wz,
                                    if is_two_high { 2.0 } else { 1.0 },
                                    &facing,
                                    &hinge,
                                    open,
                                    origin_mc,
                                    scale,
                                );
                                let (_, short) = split_namespaced(&bs.name);
                                let mat_name = format!("door_{}", short.replace('/', "_"));
                                acc.doors.push(InteractableDoor {
                                    mc_pos: [wx, wy, wz],
                                    box_coords: door_box,
                                    origin,
                                    facing,
                                    hinge,
                                    open,
                                    spawnflags,
                                    mat_name,
                                    short_type: short.to_string(),
                                });
                            }
                            continue;
                        }

                        // Fence gates
                        if pm.is_fence_gate {
                            acc.door_voxels.push((wx, wy, wz));
                            acc.door_block_names.insert(bs.name.clone());
                            let facing = bs.prop("facing").unwrap_or("north").to_string();
                            let open = bs.prop("open").map(|v| v == "true").unwrap_or(false);
                            let in_wall = bs.prop("in_wall").map(|v| v == "true").unwrap_or(false);
                            let (gate_box, origin, spawnflags) = compute_fence_gate_geometry(
                                wx, wy, wz, &facing, open, in_wall, origin_mc, scale,
                            );
                            let (_, short) = split_namespaced(&bs.name);
                            acc.doors.push(InteractableDoor {
                                mc_pos: [wx, wy, wz],
                                box_coords: gate_box,
                                origin,
                                facing,
                                hinge: "left".to_string(),
                                open,
                                spawnflags,
                                mat_name: format!("door_{}", short.replace('/', "_")),
                                short_type: short.to_string(),
                            });
                            continue;
                        }

                        // Trapdoors (interactive func_door_rotating around X/Y axis)
                        if pm.is_trapdoor {
                            acc.door_voxels.push((wx, wy, wz));
                            acc.door_block_names.insert(bs.name.clone());
                            let facing = bs.prop("facing").unwrap_or("north").to_string();
                            let half = bs.prop("half").unwrap_or("bottom").to_string();
                            let open = bs.prop("open").map(|v| v == "true").unwrap_or(false);
                            let (trap_box, origin, spawnflags) = compute_trapdoor_geometry(
                                wx, wy, wz, &facing, &half, open, origin_mc, scale,
                            );
                            let (_, short) = split_namespaced(&bs.name);
                            acc.doors.push(InteractableDoor {
                                mc_pos: [wx, wy, wz],
                                box_coords: trap_box,
                                origin,
                                facing,
                                hinge: half,
                                open,
                                spawnflags,
                                mat_name: format!("door_{}", short.replace('/', "_")),
                                short_type: short.to_string(),
                            });
                            continue;
                        }

                        // Buttons & Levers (collected and proximity-filtered against doors/gates below)
                        if pm.is_trigger {
                            acc.door_block_names.insert(bs.name.clone());
                            let (_, short) = split_namespaced(&bs.name);
                            let is_lever = sname == "lever";
                            let facing = bs.prop("facing").unwrap_or("south").to_string();
                            let face = bs.prop("face").unwrap_or("wall").to_string();
                            let powered = bs.prop("powered").map(|v| v == "true").unwrap_or(false);
                            let (bx0, by0, bz0, bx1, by1, bz1, move_dir) = if is_lever {
                                match face.as_str() {
                                    "floor" => (0.3125, 0.0, 0.25, 0.6875, 0.25, 0.75, [0.0, -1.0, 0.0]),
                                    "ceiling" => (0.3125, 0.75, 0.25, 0.6875, 1.0, 0.75, [0.0, 1.0, 0.0]),
                                    _ => match facing.as_str() {
                                        "south" => (0.3125, 0.25, 0.0, 0.6875, 0.75, 0.25, [0.0, 0.0, -1.0]),
                                        "north" => (0.3125, 0.25, 0.75, 0.6875, 0.75, 1.0, [0.0, 0.0, 1.0]),
                                        "east" => (0.0, 0.25, 0.3125, 0.25, 0.75, 0.6875, [-1.0, 0.0, 0.0]),
                                        _ => (0.75, 0.25, 0.3125, 1.0, 0.75, 0.6875, [1.0, 0.0, 0.0]),
                                    },
                                }
                            } else {
                                match face.as_str() {
                                    "floor" => (0.3125, 0.0, 0.375, 0.6875, 0.125, 0.625, [0.0, -1.0, 0.0]),
                                    "ceiling" => (0.3125, 0.875, 0.375, 0.6875, 1.0, 0.625, [0.0, 1.0, 0.0]),
                                    _ => match facing.as_str() {
                                        "south" => (0.3125, 0.375, 0.0, 0.6875, 0.625, 0.125, [0.0, 0.0, -1.0]),
                                        "north" => (0.3125, 0.375, 0.875, 0.6875, 0.625, 1.0, [0.0, 0.0, 1.0]),
                                        "east" => (0.0, 0.375, 0.3125, 0.125, 0.625, 0.6875, [-1.0, 0.0, 0.0]),
                                        _ => (0.875, 0.375, 0.3125, 1.0, 0.625, 0.6875, [1.0, 0.0, 0.0]),
                                    },
                                }
                            };
                            let p0 = mc_point_to_source(
                                [wx as f64 + bx0, wy as f64 + by0, wz as f64 + bz0],
                                origin_mc,
                                scale,
                            );
                            let p1 = mc_point_to_source(
                                [wx as f64 + bx1, wy as f64 + by1, wz as f64 + bz1],
                                origin_mc,
                                scale,
                            );
                            let box_coords = [
                                p0[0].min(p1[0]) as f64,
                                p0[1].min(p1[1]) as f64,
                                p0[2].min(p1[2]) as f64,
                                p0[0].max(p1[0]) as f64,
                                p0[1].max(p1[1]) as f64,
                                p0[2].max(p1[2]) as f64,
                            ];
                            let origin = [
                                (box_coords[0] + box_coords[3]) * 0.5,
                                (box_coords[1] + box_coords[4]) * 0.5,
                                (box_coords[2] + box_coords[5]) * 0.5,
                            ];
                            acc.raw_triggers.push((
                                [wx, wy, wz],
                                InteractableButton {
                                    kind: if is_lever { "lever" } else { "button" }.to_string(),
                                    box_coords,
                                    origin,
                                    facing,
                                    face,
                                    move_dir,
                                    target_ids: Vec::new(),
                                    powered,
                                    material: format!("door_{}", short.replace('/', "_")),
                                },
                            ));
                        }

                        // Contained flat water pool voxels (rendered as BSP water brushes)
                        if pm.is_flat_water_candidate {
                            let above_flowing = gy + 1 < sy
                                && pal_meta[grid.blocks[((gy + 1) * sz + gz) * sx + gx] as usize]
                                    .is_flowing_water;
                            let below_ok = if gy > 0 {
                                pal_meta[grid.blocks[((gy - 1) * sz + gz) * sx + gx] as usize]
                                    .below_ok_for_flat_water
                            } else {
                                wy == c.min_y
                            };
                            if !above_flowing && below_ok {
                                let open_x_pos = gx + 1 < sx
                                    && !pal_meta[grid.blocks[row + gx + 1] as usize].contains_flat_water;
                                let open_x_neg = gx > 0
                                    && !pal_meta[grid.blocks[row + gx - 1] as usize].contains_flat_water;
                                let open_z_pos = gz + 1 < sz
                                    && !pal_meta[grid.blocks[(gy * sz + gz + 1) * sx + gx] as usize]
                                        .contains_flat_water;
                                let open_z_neg = gz > 0
                                    && !pal_meta[grid.blocks[(gy * sz + gz - 1) * sx + gx] as usize]
                                        .contains_flat_water;
                                if !(open_x_pos || open_x_neg || open_z_pos || open_z_neg) {
                                    acc.flat_water_voxels.push((wx, wy, wz));
                                }
                            }
                        }

                        // Block lights (offset emitters cleanly out of opaque model geometry into open air)
                        if let Some((col, br, prio)) = pm.light_spec {
                            let mut lx = wx as f64 + 0.5;
                            let mut ly = wy as f64 + 0.55;
                            let mut lz = wz as f64 + 0.5;
                            let mut emit_light = true;
                            if sname == "wall_torch" || sname == "soul_wall_torch" || sname.ends_with("_wall_torch") {
                                match bs.prop("facing").unwrap_or("north") {
                                    "north" => lz -= 0.22,
                                    "south" => lz += 0.22,
                                    "east" => lx += 0.22,
                                    "west" => lx -= 0.22,
                                    _ => {}
                                }
                                ly = wy as f64 + 0.86;
                            } else if sname == "torch" || sname == "soul_torch" || sname.ends_with("_torch") {
                                ly = wy as f64 + 0.78;
                            } else if sname == "campfire" || sname == "soul_campfire" {
                                ly = wy as f64 + 0.90;
                            } else if sname == "lantern" || sname == "soul_lantern" || sname.ends_with("_lantern") {
                                if bs.prop("hanging") == Some("true") {
                                    let below_open = gy == 0
                                        || !pal_meta[grid.blocks[((gy - 1) * sz + gz) * sx + gx] as usize]
                                            .is_occluder;
                                    ly = if below_open { wy as f64 - 0.15 } else { wy as f64 + 0.05 };
                                } else {
                                    ly = wy as f64 + 0.65;
                                }
                            } else if matches!(sname, "lava" | "flowing_lava") {
                                // Lava surface meshes sit at wy + 0.875 (below full block top) and
                                // still blocks/flowing blocks can occlude a light placed at +0.5.
                                // Prefer placing above the lava surface; otherwise offset into an
                                // adjacent non-occluding block, or skip if completely buried.
                                let above_open = !c.contains(wx, wy + 1, wz)
                                    || !pal_meta[grid.blocks
                                        [((gy + 1) * sz + gz) * sx + gx] as usize]
                                        .is_occluder;
                                if above_open {
                                    ly = wy as f64 + 1.15;
                                } else {
                                    let mut found_air = None;
                                    for (dx, dy, dz) in
                                        [(1, 0, 0), (-1, 0, 0), (0, 0, 1), (0, 0, -1), (0, -1, 0)]
                                    {
                                        let nx = wx + dx;
                                        let ny = wy + dy;
                                        let nz = wz + dz;
                                        if !c.contains(nx, ny, nz) {
                                            found_air = Some((dx, dy, dz));
                                            break;
                                        }
                                        let n_pid = grid.blocks[((gy as i32 + dy) as usize * sz
                                            + (gz as i32 + dz) as usize)
                                            * sx
                                            + (gx as i32 + dx) as usize]
                                            as usize;
                                        if !pal_meta[n_pid].is_occluder {
                                            found_air = Some((dx, dy, dz));
                                            break;
                                        }
                                    }
                                    if let Some((dx, dy, dz)) = found_air {
                                        lx += dx as f64 * 0.65;
                                        ly = wy as f64 + 0.5 + dy as f64 * 0.65;
                                        lz += dz as f64 * 0.65;
                                    } else {
                                        emit_light = false;
                                    }
                                }
                            } else if is_full_block_light_emitter(sname) {
                                let mut found_air = None;
                                for (dx, dy, dz) in
                                    [(0, -1, 0), (0, 1, 0), (1, 0, 0), (-1, 0, 0), (0, 0, 1), (0, 0, -1)]
                                {
                                    let nx = wx + dx;
                                    let ny = wy + dy;
                                    let nz = wz + dz;
                                    if !c.contains(nx, ny, nz) {
                                        found_air = Some((dx, dy, dz));
                                        break;
                                    }
                                    let n_pid = grid.blocks[((gy as i32 + dy) as usize * sz
                                        + (gz as i32 + dz) as usize)
                                        * sx
                                        + (gx as i32 + dx) as usize] as usize;
                                    if !pal_meta[n_pid].is_occluder {
                                        found_air = Some((dx, dy, dz));
                                        break;
                                    }
                                }
                                if let Some((dx, dy, dz)) = found_air {
                                    lx += dx as f64 * 0.65;
                                    ly = wy as f64 + 0.5 + dy as f64 * 0.65;
                                    lz += dz as f64 * 0.65;
                                } else {
                                    emit_light = false;
                                }
                            }
                            if emit_light {
                                let s_pt = mc_point_to_source([lx, ly, lz], origin_mc, scale);
                                acc.raw_lights.push((
                                    prio,
                                    wy,
                                    wz,
                                    wx,
                                    s_pt[0] as f64,
                                    s_pt[1] as f64,
                                    s_pt[2] as f64,
                                    col.to_string(),
                                    br,
                                ));
                            }
                        }

                        // Collect texture requests (deduplicated per (pid, biome_idx) via thread-local bitset)
                        let bid = if pm.biome_count > 1 {
                            grid.get_biome_id(gx, gy, gz)
                        } else {
                            0
                        };
                        if pm.blend {
                            if let Some(color) = blend_at(grid, &colors, gx, gy, gz) {
                                remember_blend(acc.blends.entry(pid).or_default(), color);
                            }
                        }
                        let seen_idx = pm.seen_start + bid;
                        let word = seen_idx >> 6;
                        let bit = 1u64 << (seen_idx & 63);
                        if (acc.seen_pid_biome[word] & bit) == 0 {
                            acc.seen_pid_biome[word] |= bit;
                        }
                    }
                }
                acc
            },
        )
        .reduce(|| SliceFeatureAcc::new(seen_words), SliceFeatureAcc::merge);

    // Deterministic ordering matching sequential (gy, gz, gx) scan
    acc.doors.sort_by_key(|d| (d.mc_pos[1], d.mc_pos[2], d.mc_pos[0]));
    acc.raw_triggers.sort_by_key(|(p, _)| (p[1], p[2], p[0]));

    for (pid, blends) in acc.blends {
        if let ResolvedBlockModel::Elements(elements) = &models[pid] {
            for face in elements.iter().flat_map(|el| el.faces.values()) {
                let source = tint_source(&grid.palette[pid].name, &face.texture, face.tint_index);
                for &color in &blends {
                    if let Some(rgb) = mixed_tint(source, color) {
                        requests.insert(TexRequestKey {tex_ref: face.texture.clone(), tint_rgb: Some(rgb)});
                    }
                }
            }
            feat.blends.insert(pid, blends.into_iter().collect());
        }
    }
    feat.doors = acc.doors;
    feat.door_block_names = acc.door_block_names;
    feat.door_voxels = acc.door_voxels.into_iter().collect();
    feat.flat_water_voxels = acc.flat_water_voxels.into_iter().collect();
    let mut raw_triggers = acc.raw_triggers;

    for pid in 0..grid.palette.len() {
        let bs = &grid.palette[pid];
        if bs.is_air {
            continue;
        }
        let pm = &pal_meta[pid];
        for bid in 0..pm.biome_count {
            let seen_idx = pm.seen_start + bid;
            if (acc.seen_pid_biome[seen_idx >> 6] & (1u64 << (seen_idx & 63))) == 0 {
                continue;
            }
            let biome_id = grid
                .biome_palette
                .get(bid)
                .map(|s| s.as_str())
                .unwrap_or("minecraft:plains");
            match &models[pid] {
                ResolvedBlockModel::Elements(els) => {
                    for el in els {
                        for f in el.faces.values() {
                            let tint = effective_biome_tint_with_colormaps(
                                &bs.name,
                                &f.texture,
                                f.tint_index,
                                biome_id,
                                colormaps,
                            );
                            requests.insert(TexRequestKey {
                                tex_ref: f.texture.clone(),
                                tint_rgb: tint,
                            });
                        }
                    }
                }
                ResolvedBlockModel::Obj(tris) => {
                    for t in tris {
                        requests.insert(TexRequestKey {
                            tex_ref: t.texture.clone(),
                            tint_rgb: None,
                        });
                    }
                }
                ResolvedBlockModel::Empty => {}
            }
        }
    }

    // Link buttons & levers within 2 blocks of doors/fence_gates and exclude linked ones from static mesh
    for ([tx, ty, tz], mut btn) in raw_triggers.drain(..) {
        let mut linked = Vec::new();
        for (idx, door) in feat.doors.iter().enumerate() {
            let [dx, dy, dz] = door.mc_pos;
            let dist_low = (tx - dx).abs().max((ty - dy).abs()).max((tz - dz).abs());
            let dist_high = (tx - dx).abs().max((ty - (dy + 1)).abs()).max((tz - dz).abs());
            if dist_low.min(dist_high) <= 2 {
                linked.push(format!("mc_door_{}_{}", idx, door.short_type));
            }
        }
        if !linked.is_empty() {
            btn.target_ids = linked;
            feat.buttons.push(btn);
            feat.door_voxels.insert((tx, ty, tz));
        }
    }

    // Build compact O(1) bitset for door_voxels (doors are emitted as interactive entities).
    // Water voxels are no longer skipped unconditionally here: only native VMF water brushes
    // (passed via native_water_bits) are skipped during chunk meshing.
    let total_voxels = grid.blocks.len();
    if !feat.door_voxels.is_empty() {
        let mut bits = vec![0u64; total_voxels.div_ceil(64)];
        for &(vx, vy, vz) in &feat.door_voxels {
            if let Some(idx) = grid.index(vx, vy, vz) {
                bits[idx >> 6] |= 1u64 << (idx & 63);
            }
        }
        feat.skip_mesh_bits = bits;
    }

    // Sort lights by priority (0=torches/lanterns/campfires first, 1=magma/crying_obsidian, 2=lava)
    // and descending Y so surface lights are never crowded out by underground lava/magma.
    acc.raw_lights
        .sort_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)).then_with(|| a.2.cmp(&b.2)).then_with(|| a.3.cmp(&b.3)));

    let total_light_candidates = acc.raw_lights.len();
    let cell_size = (6.5 * scale).max(1e-3);
    let inv_cell = 1.0 / cell_size;
    let mut light_grid: HashMap<(i32, i32, i32), Vec<usize>> = HashMap::new();
    let mut prio1_count = 0usize;
    let mut prio2_count = 0usize;

    for (prio, wy, _wz, _wx, lx, ly, lz, col, br) in acc.raw_lights {
        if feat.lights.len() >= 1200 {
            eprintln!(
                "[Mesher] Warning: block light budget reached (1200); dropping {} lower-priority \
                 light candidates (underground lava/magma drops first)",
                total_light_candidates - feat.lights.len()
            );
            break;
        }
        if prio == 1 && prio1_count >= 250 {
            continue;
        }
        if prio == 2 && (prio2_count >= 200 || (wy < 0 && feat.lights.len() >= 900)) {
            continue;
        }
        let (min_dist, dist50, dist0) = match prio {
            0 => (3.0 * scale, (2.75 * scale) as i32, (9.5 * scale) as i32),
            1 => (5.0 * scale, (2.25 * scale) as i32, (6.5 * scale) as i32),
            _ => (6.5 * scale, (2.75 * scale) as i32, (7.5 * scale) as i32),
        };
        let min_dist_sq = min_dist * min_dist;
        let cx = (lx * inv_cell).floor() as i32;
        let cy = (ly * inv_cell).floor() as i32;
        let cz = (lz * inv_cell).floor() as i32;
        let mut too_close = false;
        'cell_scan: for ddx in -1..=1 {
            for ddy in -1..=1 {
                for ddz in -1..=1 {
                    if let Some(bucket) = light_grid.get(&(cx + ddx, cy + ddy, cz + ddz)) {
                        for &li in bucket {
                            let existing = &feat.lights[li];
                            let dx = existing.pos[0] - lx;
                            let dy = existing.pos[1] - ly;
                            let dz = existing.pos[2] - lz;
                            if dx * dx + dy * dy + dz * dz < min_dist_sq {
                                too_close = true;
                                break 'cell_scan;
                            }
                        }
                    }
                }
            }
        }
        if !too_close {
            let idx = feat.lights.len();
            light_grid.entry((cx, cy, cz)).or_default().push(idx);
            feat.lights.push(BlockLight {
                pos: [lx, ly, lz],
                color: col,
                brightness: br,
                dist50,
                dist0,
            });
            if prio == 1 {
                prio1_count += 1;
            } else if prio == 2 {
                prio2_count += 1;
            }
        }
    }

    // Discover 4-8 safe open-sky 3x3 walkable spawn candidates inside region
    if let Some(sp) = preferred_ground_spawn(grid) {
        feat.spawn_points_mc.push(sp);
    }
    discover_safe_spawn_points(grid, &mut feat.spawn_points_mc);

    (feat, requests)
}

pub(crate) fn preferred_ground_spawn(grid: &VoxelGrid) -> Option<[f64; 3]> {
    let pos = grid.player_spawn_mc?;
    let [x, y, z] = pos.map(|v| v.floor() as i32);
    if !grid.coords.contains(x, y, z) {
        return None;
    }
    // A creative-mode save may be in mid-air. Never descend through a canopy or water.
    for floor in (grid.coords.min_y..=y).rev() {
        let block = grid.get_block(x, floor, z);
        if is_unsafe_spawn_block(block) {
            return None;
        }
        if block.is_air || matches!(block.short_name(), "grass" | "short_grass" | "tall_grass") {
            continue;
        }
        let feet = floor + 1;
        if feet + 1 > grid.coords.max_y {
            return None;
        }
        for dx in -1..=1 {
            for dz in -1..=1 {
                for dy in 0..=1 {
                    let neighbor = grid.get_block(x + dx, feet + dy, z + dz);
                    if is_unsafe_spawn_block(neighbor)
                        || (dx == 0 && dz == 0 && !is_safe_headroom_block(neighbor))
                    {
                        return None;
                    }
                }
            }
        }
        return Some([pos[0], feet as f64, pos[2]]);
    }
    None
}

fn is_unsafe_spawn_block(bs: &BlockState) -> bool {
    let s = bs.short_name();
    is_leaves_name(s)
        || bs.is_water_tag
        || is_lava_name(s)
        || s.contains("magma")
        || s == "cactus"
        || s == "fire"
        || s == "soul_fire"
        || s == "campfire"
        || s == "soul_campfire"
        || s == "powder_snow"
        || s.contains("berry_bush")
        || s == "wither_rose"
        || s == "cobweb"
        || s == "pointed_dripstone"
}

fn is_safe_headroom_block(bs: &BlockState) -> bool {
    if bs.is_air {
        return true;
    }
    if is_unsafe_spawn_block(bs) {
        return false;
    }
    !is_full_opaque_occluder(bs)
}

fn discover_safe_spawn_points(grid: &VoxelGrid, out: &mut Vec<[f64; 3]>) {
    let c = grid.coords;
    let sx = c.size_x();
    let sy = c.size_y();
    let sz = c.size_z();
    if sx == 0 || sy < 3 || sz == 0 {
        return;
    }
    let slice_sz = sx * sz;
    let pal_occ: Vec<bool> = grid.palette.iter().map(is_full_opaque_occluder).collect();
    let pal_unsafe: Vec<bool> = grid.palette.iter().map(is_unsafe_spawn_block).collect();
    let pal_headroom: Vec<bool> = grid.palette.iter().map(is_safe_headroom_block).collect();

    let is_headroom = |gx: usize, gy: usize, gz: usize| -> bool {
        let pid = grid.blocks[gy * slice_sz + gz * sx + gx] as usize;
        pal_headroom[pid]
    };
    let is_safe_floor = |gx: usize, gy: usize, gz: usize| -> bool {
        let pid = grid.blocks[gy * slice_sz + gz * sx + gx] as usize;
        pal_occ[pid] && !pal_unsafe[pid]
    };

    let min_sep_sq = 1.5 * 1.5; // ~48-60 HU at default scale
    let push_if_far = |out: &mut Vec<[f64; 3]>, pt: [f64; 3]| {
        if out.len() >= 8 {
            return;
        }
        let far = out.iter().all(|p| {
            (p[0] - pt[0]).powi(2) + (p[1] - pt[1]).powi(2) + (p[2] - pt[2]).powi(2) >= min_sep_sq
        });
        if far {
            out.push(pt);
        }
    };

    // Scan columns in expanding Chebyshev rings from the center outward, top-down per column.
    // Open-sky 3x3 candidates found near the center are accepted immediately.
    let cx_mid = sx / 2;
    let cz_mid = sz / 2;
    let max_r = sx.max(sz);
    let mut fallback_1x1: Vec<[f64; 3]> = Vec::new();
    let mut fallback_interior_3x3: Vec<[f64; 3]> = Vec::new();

    for r in 0..max_r {
        if out.len() >= 8 {
            break;
        }
        let gx_lo = cx_mid.saturating_sub(r);
        let gx_hi = (cx_mid + r).min(sx - 1);
        let gz_lo = cz_mid.saturating_sub(r);
        let gz_hi = (cz_mid + r).min(sz - 1);

        for gz in gz_lo..=gz_hi {
            if out.len() >= 8 {
                break;
            }
            for gx in gx_lo..=gx_hi {
                if r > 0 && gx != gx_lo && gx != gx_hi && gz != gz_lo && gz != gz_hi {
                    continue;
                }
                let wx = c.min_x + gx as i32;
                let wz = c.min_z + gz as i32;
                let mut seen_opaque_above = false;

                for gy in (0..sy - 2).rev() {
                    let pid = grid.blocks[gy * slice_sz + gz * sx + gx] as usize;
                    if !pal_occ[pid] {
                        continue;
                    }
                    let sky_open = !seen_opaque_above;
                    seen_opaque_above = true;

                    if pal_unsafe[pid] {
                        continue;
                    }
                    if !is_headroom(gx, gy + 1, gz) || !is_headroom(gx, gy + 2, gz) {
                        continue;
                    }
                    let mut clear_3x3 = true;
                    'nb: for dx in -1isize..=1 {
                        let nx = gx as isize + dx;
                        if nx < 0 || nx >= sx as isize {
                            continue;
                        }
                        for dz in -1isize..=1 {
                            let nz = gz as isize + dz;
                            if nz < 0 || nz >= sz as isize {
                                continue;
                            }
                            let ux = nx as usize;
                            let uz = nz as usize;
                            if !is_headroom(ux, gy + 1, uz)
                                || !is_headroom(ux, gy + 2, uz)
                                || !is_safe_floor(ux, gy, uz)
                            {
                                clear_3x3 = false;
                                break 'nb;
                            }
                        }
                    }

                    let wy = c.min_y + gy as i32;
                    let pt = [wx as f64 + 0.5, wy as f64 + 1.1, wz as f64 + 0.5];
                    let on_edge = (sx > 2 && (gx == 0 || gx + 1 == sx)) || (sz > 2 && (gz == 0 || gz + 1 == sz));

                    if clear_3x3 && sky_open && !on_edge {
                        push_if_far(out, pt);
                        if out.len() >= 8 {
                            break;
                        }
                    } else if clear_3x3 && fallback_interior_3x3.len() < 32 {
                        fallback_interior_3x3.push(pt);
                    } else if fallback_1x1.len() < 32 {
                        fallback_1x1.push(pt);
                    }
                }
            }
        }
    }

    for pt in fallback_interior_3x3.into_iter().chain(fallback_1x1) {
        if out.len() >= 8 {
            break;
        }
        push_if_far(out, pt);
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn compute_fence_gate_geometry(
    wx: i32,
    wy: i32,
    wz: i32,
    facing: &str,
    open: bool,
    in_wall: bool,
    origin_mc: [f64; 3],
    scale: f64,
) -> ([f64; 6], [f64; 3], u32) {
    let (mx0, mz0, mx1, mz1, px, pz) = match facing {
        "north" => {
            if open {
                (0.0, -0.375, 0.25, 0.625, 0.125, 0.5)
            } else {
                (0.0, 0.375, 1.0, 0.625, 0.125, 0.5)
            }
        }
        "south" => {
            if open {
                (0.0, 0.375, 0.25, 1.375, 0.125, 0.5)
            } else {
                (0.0, 0.375, 1.0, 0.625, 0.125, 0.5)
            }
        }
        "east" => {
            if open {
                (0.375, 0.0, 1.375, 0.25, 0.5, 0.125)
            } else {
                (0.375, 0.0, 0.625, 1.0, 0.5, 0.125)
            }
        }
        _ => {
            // "west"
            if open {
                (-0.375, 0.0, 0.625, 0.25, 0.5, 0.125)
            } else {
                (0.375, 0.0, 0.625, 1.0, 0.5, 0.125)
            }
        }
    };
    let y_off = if in_wall { -3.0 / 16.0 } else { 0.0 };
    let p0 = mc_point_to_source(
        [wx as f64 + mx0, wy as f64 + y_off, wz as f64 + mz0],
        origin_mc,
        scale,
    );
    let p1 = mc_point_to_source(
        [wx as f64 + mx1, wy as f64 + 1.0 + y_off, wz as f64 + mz1],
        origin_mc,
        scale,
    );
    let box_coords = [
        p0[0].min(p1[0]) as f64,
        p0[1].min(p1[1]) as f64,
        p0[2].min(p1[2]) as f64,
        p0[0].max(p1[0]) as f64,
        p0[1].max(p1[1]) as f64,
        p0[2].max(p1[2]) as f64,
    ];
    let piv = mc_point_to_source(
        [wx as f64 + px, wy as f64 + 0.5 + y_off, wz as f64 + pz],
        origin_mc,
        scale,
    );
    let default_reverse = matches!(facing, "south" | "west");
    let reverse_flag = if default_reverse ^ open { 2 } else { 0 };
    let spawnflags = 304 | reverse_flag;
    (box_coords, [piv[0] as f64, piv[1] as f64, piv[2] as f64], spawnflags)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn compute_trapdoor_geometry(
    wx: i32,
    wy: i32,
    wz: i32,
    facing: &str,
    half: &str,
    open: bool,
    origin_mc: [f64; 3],
    scale: f64,
) -> ([f64; 6], [f64; 3], u32) {
    let t = 3.0 / 16.0;
    let ht = 3.0 / 32.0;
    let is_top = half == "top";
    let py = if is_top { 1.0 - ht } else { ht };

    let (mx0, my0, mz0, mx1, my1, mz1) = if open {
        match facing {
            "south" => (0.0, 0.0, 0.0, 1.0, 1.0, t),
            "east" => (0.0, 0.0, 0.0, t, 1.0, 1.0),
            "west" => (1.0 - t, 0.0, 0.0, 1.0, 1.0, 1.0),
            _ => (0.0, 0.0, 1.0 - t, 1.0, 1.0, 1.0),
        }
    } else if is_top {
        (0.0, 1.0 - t, 0.0, 1.0, 1.0, 1.0)
    } else {
        (0.0, 0.0, 0.0, 1.0, t, 1.0)
    };

    let (px, pz, axis_flag, closed_cw) = match facing {
        "south" => (0.5, ht, 64u32, !is_top),
        "east" => (ht, 0.5, 128u32, !is_top),
        "west" => (1.0 - ht, 0.5, 128u32, is_top),
        _ => (0.5, 1.0 - ht, 64u32, is_top),
    };

    let p0 = mc_point_to_source([wx as f64 + mx0, wy as f64 + my0, wz as f64 + mz0], origin_mc, scale);
    let p1 = mc_point_to_source([wx as f64 + mx1, wy as f64 + my1, wz as f64 + mz1], origin_mc, scale);
    let box_coords = [
        p0[0].min(p1[0]) as f64,
        p0[1].min(p1[1]) as f64,
        p0[2].min(p1[2]) as f64,
        p0[0].max(p1[0]) as f64,
        p0[1].max(p1[1]) as f64,
        p0[2].max(p1[2]) as f64,
    ];
    let piv = mc_point_to_source([wx as f64 + px, wy as f64 + py, wz as f64 + pz], origin_mc, scale);
    let reverse_flag = if closed_cw ^ open { 2 } else { 0 };
    let spawnflags = 304 | axis_flag | reverse_flag;
    (box_coords, [piv[0] as f64, piv[1] as f64, piv[2] as f64], spawnflags)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn compute_door_geometry(
    wx: i32,
    wy: i32,
    wz: i32,
    height: f64,
    facing: &str,
    hinge: &str,
    open: bool,
    origin_mc: [f64; 3],
    scale: f64,
) -> ([f64; 6], [f64; 3], u32) {
    let thick = 3.0 / 16.0;
    let ht = thick / 2.0;
    let (px, pz) = match facing {
        "south" => (if hinge == "left" { 1.0 - ht } else { ht }, ht),
        "west" => (1.0 - ht, if hinge == "left" { 1.0 - ht } else { ht }),
        "east" => (ht, if hinge == "left" { ht } else { 1.0 - ht }),
        _ => (if hinge == "left" { ht } else { 1.0 - ht }, 1.0 - ht),
    };
    let eff_facing = if !open {
        facing
    } else if hinge == "left" {
        match facing {
            "north" => "east",
            "east" => "south",
            "south" => "west",
            _ => "north",
        }
    } else {
        match facing {
            "north" => "west",
            "west" => "south",
            "south" => "east",
            _ => "north",
        }
    };
    let (mx0, mz0, mx1, mz1) = match eff_facing {
        "south" => (0.0, 0.0, 1.0, thick),
        "west" => (1.0 - thick, 0.0, 1.0, 1.0),
        "east" => (0.0, 0.0, thick, 1.0),
        _ => (0.0, 1.0 - thick, 1.0, 1.0),
    };

    let p0 = mc_point_to_source([wx as f64 + mx0, wy as f64, wz as f64 + mz0], origin_mc, scale);
    let p1 = mc_point_to_source(
        [wx as f64 + mx1, wy as f64 + height, wz as f64 + mz1],
        origin_mc,
        scale,
    );
    let box_coords = [
        p0[0].min(p1[0]) as f64,
        p0[1].min(p1[1]) as f64,
        p0[2].min(p1[2]) as f64,
        p0[0].max(p1[0]) as f64,
        p0[1].max(p1[1]) as f64,
        p0[2].max(p1[2]) as f64,
    ];
    let piv = mc_point_to_source(
        [wx as f64 + px, wy as f64 + height * 0.5, wz as f64 + pz],
        origin_mc,
        scale,
    );
    // Source Engine func_door_rotating: bit 2 (Reverse Dir) = clockwise (-90 deg around +Z),
    // bit 2 = 0 = counter-clockwise (+90 deg around +Z). With mc_z -> -src_y, a closed left-hinged
    // door must swing CCW (0) into the block, and a closed right-hinged door swings CW (2).
    let reverse_flag = if (hinge == "right") ^ open { 2 } else { 0 };
    let spawnflags = 304 | reverse_flag;
    (box_coords, [piv[0] as f64, piv[1] as f64, piv[2] as f64], spawnflags)
}

fn is_full_block_light_emitter(s: &str) -> bool {
    matches!(
        s,
        "glowstone"
            | "sea_lantern"
            | "shroomlight"
            | "jack_o_lantern"
            | "redstone_lamp"
            | "beacon"
            | "crying_obsidian"
            | "magma_block"
            | "furnace"
            | "blast_furnace"
            | "smoker"
            | "respawn_anchor"
    ) || s.ends_with("_froglight")
        || s == "froglight"
        || s == "copper_bulb"
        || s.ends_with("_copper_bulb")
}

fn block_light_spec(bs: &BlockState) -> Option<(&'static str, i32, u8)> {
    let s = bs.short_name();
    match s {
        "torch" | "wall_torch" => Some(("255 202 125", 130, 0)),
        "soul_torch" | "soul_wall_torch" => Some(("115 225 255", 105, 0)),
        "lantern" => Some(("255 208 135", 150, 0)),
        "soul_lantern" => Some(("115 225 255", 115, 0)),
        "glowstone" | "shroomlight" | "jack_o_lantern" => Some(("255 215 140", 145, 0)),
        "sea_lantern" | "end_rod" => Some(("225 245 255", 135, 0)),
        "redstone_lamp" if bs.prop("lit") == Some("true") => Some(("255 200 125", 140, 0)),
        "campfire" if bs.prop("lit") != Some("false") => Some(("255 168 85", 165, 0)),
        "soul_campfire" if bs.prop("lit") != Some("false") => Some(("100 225 255", 135, 0)),
        "beacon" => Some(("190 250 255", 150, 0)),
        "ochre_froglight" | "verdant_froglight" | "pearlescent_froglight" | "froglight" => {
            Some(("255 230 195", 135, 0))
        }
        "copper_torch" | "copper_wall_torch" => Some(("140 255 185", 135, 0)),
        _ if s == "copper_lantern" || s.ends_with("_copper_lantern") => {
            Some(("145 255 190", 140, 0))
        }
        _ if (s == "copper_bulb" || s.ends_with("_copper_bulb"))
            && bs.prop("lit") == Some("true") =>
        {
            if s.contains("oxidized") {
                Some(("175 155 110", 65, 0))
            } else if s.contains("weathered") {
                Some(("215 170 115", 90, 0))
            } else if s.contains("exposed") {
                Some(("245 180 120", 115, 0))
            } else {
                Some(("255 190 120", 140, 0))
            }
        }
        "firefly_bush" => Some(("220 255 140", 75, 1)),
        "open_eyeblossom" => Some(("255 150 60", 65, 1)),
        "crying_obsidian" => Some(("160 80 255", 70, 1)),
        "magma_block" => Some(("255 125 45", 75, 1)),
        "lava" | "flowing_lava" => Some(("255 125 45", 105, 2)),
        "redstone_torch" | "redstone_wall_torch" if bs.prop("lit") != Some("false") => {
            Some(("255 40 30", 65, 1))
        }
        "furnace" | "blast_furnace" | "smoker" if bs.prop("lit") == Some("true") => {
            Some(("255 180 100", 115, 0))
        }
        "fire" => Some(("255 170 75", 135, 0)),
        "soul_fire" => Some(("100 225 255", 100, 0)),
        "end_portal" | "end_gateway" => Some(("170 120 255", 135, 0)),
        "conduit" => Some(("160 245 255", 140, 0)),
        "enchanting_table" => Some(("175 130 255", 80, 1)),
        "ender_chest" => Some(("140 90 220", 80, 1)),
        "glow_lichen" => Some(("190 235 215", 65, 1)),
        "amethyst_cluster" => Some(("200 135 255", 60, 1)),
        "sea_pickle" if bs.prop("waterlogged") == Some("true") => Some(("180 255 190", 90, 1)),
        "cave_vines" | "cave_vines_plant" if bs.prop("berries") == Some("true") => {
            Some(("255 215 110", 110, 0))
        }
        "respawn_anchor"
            if bs
                .prop("charges")
                .and_then(|v| v.parse::<u8>().ok())
                .unwrap_or(0)
                > 0 =>
        {
            Some(("190 100 255", 115, 0))
        }
        _ if (s == "candle" || s.ends_with("_candle") || s.ends_with("_candle_cake"))
            && bs.prop("lit") == Some("true") =>
        {
            Some(("255 205 130", 85, 0))
        }
        _ if (s.ends_with("_torch") || s.ends_with("_lantern") || s.ends_with("_lamp"))
            && bs.prop("lit") != Some("false") =>
        {
            Some(("255 205 130", 130, 0))
        }
        _ => None,
    }
}

#[inline]
fn wrap_obj_uv(v: f32) -> f32 {
    if (v - 1.0).abs() < 1e-5 {
        1.0
    } else if (0.0..=1.0).contains(&v) {
        v
    } else {
        v.rem_euclid(1.0)
    }
}

#[allow(clippy::too_many_arguments)]
fn compute_chunk_open_air_origin(
    grid: &VoxelGrid,
    palette_occluder: &[bool],
    x0: usize,
    x1: usize,
    y0: usize,
    y1: usize,
    z0: usize,
    z1: usize,
    origin_mc: [f64; 3],
    scale: f64,
) -> [f64; 3] {
    let c = grid.coords;
    let sx = c.size_x();
    let sz = c.size_z();

    let mut sum_x = 0.0f64;
    let mut sum_y = 0.0f64;
    let mut sum_z = 0.0f64;
    let mut count = 0usize;

    for gz in z0..z1 {
        let wz = c.min_z + gz as i32;
        for gx in x0..x1 {
            let wx = c.min_x + gx as i32;
            for gy in (y0..y1).rev() {
                let wy = c.min_y + gy as i32;
                let pid = grid.blocks[(gy * sz + gz) * sx + gx] as usize;
                if !grid.palette[pid].is_air && palette_occluder[pid] {
                    let ab1 = grid.get_block_id(wx, wy + 1, wz) as usize;
                    let ab2 = grid.get_block_id(wx, wy + 2, wz) as usize;
                    if !palette_occluder[ab1] && !palette_occluder[ab2] {
                        sum_x += wx as f64 + 0.5;
                        sum_y += wy as f64 + 1.5;
                        sum_z += wz as f64 + 0.5;
                        count += 1;
                    }
                    break;
                }
            }
        }
    }

    let (mx, my, mz) = if count > 0 {
        (sum_x / count as f64, sum_y / count as f64, sum_z / count as f64)
    } else {
        // Fallback for chunks without full opaque occluders (e.g. pure water/leaves/glass):
        // average actual non-air voxels in the chunk slice so the origin stays strictly inside the skybox.
        let mut na_x = 0.0f64;
        let mut na_y = 0.0f64;
        let mut na_z = 0.0f64;
        let mut na_cnt = 0usize;
        for gz in z0..z1 {
            let wz = c.min_z + gz as i32;
            for gx in x0..x1 {
                let wx = c.min_x + gx as i32;
                for gy in y0..y1 {
                    let pid = grid.blocks[(gy * sz + gz) * sx + gx] as usize;
                    if !grid.palette[pid].is_air {
                        na_x += wx as f64 + 0.5;
                        na_y += (c.min_y + gy as i32) as f64 + 0.5;
                        na_z += wz as f64 + 0.5;
                        na_cnt += 1;
                    }
                }
            }
        }
        if na_cnt > 0 {
            (na_x / na_cnt as f64, na_y / na_cnt as f64, na_z / na_cnt as f64)
        } else {
            (
                c.min_x as f64 + ((x0 + x1) as f64) * 0.5,
                c.min_y as f64 + ((y0 + y1) as f64) * 0.5,
                c.min_z as f64 + ((z0 + z1) as f64) * 0.5,
            )
        }
    };
    // Clamp strictly inside the exported world bounds so prop_static origins are never outside the skybox.
    let cx = mx.clamp(c.min_x as f64 + 0.1, (c.max_x + 1) as f64 - 0.1);
    let cy = my.clamp(c.min_y as f64 + 0.1, (c.max_y + 1) as f64 - 0.1);
    let cz = mz.clamp(c.min_z as f64 + 0.1, (c.max_z + 1) as f64 - 0.1);
    let s = mc_point_to_source([cx, cy, cz], origin_mc, scale);
    [s[0] as f64, s[1] as f64, s[2] as f64]
}

#[derive(Clone)]
struct BakedBiomeFace {
    uvs: [[f32; 2]; 4],
    mat_name: Cow<'static, str>,
    is_translucent: bool,
    is_cutout: bool,
}

#[derive(Clone)]
struct BakedFace {
    contact: Option<Contact>,
    world_dir: FaceDir,
    cull_dir: Option<FaceDir>,
    corners_mc: [[f32; 3]; 4],
    corners_mc_full_top: Option<[[f32; 3]; 4]>,
    norm_src: [f32; 3],
    per_biome: Vec<BakedBiomeFace>,
    is_water_overlay: bool,
}

#[derive(Clone)]
enum BakedModel {
    Faces {
        faces: Vec<BakedFace>,
        is_fluid: bool,
        is_water: bool,
        has_water_overlay: bool,
        needs_biome: bool,
        can_skip_interior: bool,
    },
    Obj(Vec<ObjTri>),
    Empty,
}

// A slab name alone does not guarantee a solid half-cube in a resource pack.
fn opaque_slab_mask(model: &ResolvedBlockModel, baked: &BakedModel) -> u16 {
    let ResolvedBlockModel::Elements(elements) = model else { return 0 };
    let [el] = elements.as_slice() else { return 0 };
    let BakedModel::Faces { faces, .. } = baked else { return 0 };
    if el.rotation.is_some() || el.rot_x != 0 || el.rot_z != 0 || el.rot_y % 90 != 0
        || faces.len() != 6
        || faces.iter().any(|f| {
            f.cull_dir.is_some_and(|d| d != f.world_dir)
                || f.per_biome.iter().any(|m| m.is_translucent || m.is_cutout)
        })
    {
        return 0;
    }
    if el.from == [0., 0., 0.] && el.to == [16., 8., 16.] {
        CULL_BOTTOM_SLAB
    } else if el.from == [0., 8., 0.] && el.to == [16., 16., 16.] {
        CULL_TOP_SLAB
    } else {
        0
    }
}

fn has_full_horizontal_face(faces: &[BakedFace], dir: FaceDir) -> bool {
    faces.iter().any(|bf| {
        if bf.world_dir != dir {
            return false;
        }
        let mut min_x = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut min_z = f32::INFINITY;
        let mut max_z = f32::NEG_INFINITY;
        for p in &bf.corners_mc {
            min_x = min_x.min(p[0]);
            max_x = max_x.max(p[0]);
            min_z = min_z.min(p[2]);
            max_z = max_z.max(p[2]);
            match dir {
                FaceDir::Up if p[1] < 0.99 => return false,
                FaceDir::Down if p[1] > 0.01 => return false,
                FaceDir::Up | FaceDir::Down => {}
                _ => return false,
            }
        }
        min_x <= 0.01 && max_x >= 0.99 && min_z <= 0.01 && max_z >= 0.99
    })
}

fn append_water_overlay_faces(baked_faces: &mut Vec<BakedFace>) {
    const TOP_Y: f32 = 14.2 / 16.0;
    const WATER_UVS: [[f32; 2]; 4] = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];

    let skip_top = has_full_horizontal_face(baked_faces, FaceDir::Up);
    let skip_down = has_full_horizontal_face(baked_faces, FaceDir::Down);

    for dir in [
        FaceDir::Up,
        FaceDir::Down,
        FaceDir::North,
        FaceDir::South,
        FaceDir::East,
        FaceDir::West,
    ] {
        if (dir == FaceDir::Up && skip_top) || (dir == FaceDir::Down && skip_down) {
            continue;
        }
        let (corners_mc, corners_mc_full_top) = match dir {
            FaceDir::Up => (
                [
                    [0.0, TOP_Y, 1.0],
                    [1.0, TOP_Y, 1.0],
                    [1.0, TOP_Y, 0.0],
                    [0.0, TOP_Y, 0.0],
                ],
                None,
            ),
            FaceDir::Down => (
                [
                    [0.0, 0.0, 0.0],
                    [1.0, 0.0, 0.0],
                    [1.0, 0.0, 1.0],
                    [0.0, 0.0, 1.0],
                ],
                None,
            ),
            FaceDir::North => (
                [
                    [1.0, 0.0, 0.0],
                    [0.0, 0.0, 0.0],
                    [0.0, TOP_Y, 0.0],
                    [1.0, TOP_Y, 0.0],
                ],
                Some([
                    [1.0, 0.0, 0.0],
                    [0.0, 0.0, 0.0],
                    [0.0, 1.0, 0.0],
                    [1.0, 1.0, 0.0],
                ]),
            ),
            FaceDir::South => (
                [
                    [0.0, 0.0, 1.0],
                    [1.0, 0.0, 1.0],
                    [1.0, TOP_Y, 1.0],
                    [0.0, TOP_Y, 1.0],
                ],
                Some([
                    [0.0, 0.0, 1.0],
                    [1.0, 0.0, 1.0],
                    [1.0, 1.0, 1.0],
                    [0.0, 1.0, 1.0],
                ]),
            ),
            FaceDir::East => (
                [
                    [1.0, 0.0, 1.0],
                    [1.0, 0.0, 0.0],
                    [1.0, TOP_Y, 0.0],
                    [1.0, TOP_Y, 1.0],
                ],
                Some([
                    [1.0, 0.0, 1.0],
                    [1.0, 0.0, 0.0],
                    [1.0, 1.0, 0.0],
                    [1.0, 1.0, 1.0],
                ]),
            ),
            FaceDir::West => (
                [
                    [0.0, 0.0, 0.0],
                    [0.0, 0.0, 1.0],
                    [0.0, TOP_Y, 1.0],
                    [0.0, TOP_Y, 0.0],
                ],
                Some([
                    [0.0, 0.0, 0.0],
                    [0.0, 0.0, 1.0],
                    [0.0, 1.0, 1.0],
                    [0.0, 1.0, 0.0],
                ]),
            ),
        };
        let p0 = [corners_mc[0][0], -corners_mc[0][2], corners_mc[0][1]];
        let p1 = [corners_mc[1][0], -corners_mc[1][2], corners_mc[1][1]];
        let p2 = [corners_mc[2][0], -corners_mc[2][2], corners_mc[2][1]];
        let norm_src = compute_quad_normal(p0, p1, p2);
        baked_faces.push(BakedFace {
            contact: None,
            world_dir: dir,
            cull_dir: Some(dir),
            corners_mc,
            corners_mc_full_top,
            norm_src,
            per_biome: vec![BakedBiomeFace {
                uvs: WATER_UVS,
                mat_name: Cow::Borrowed("mc_water_still"),
                is_translucent: true,
                is_cutout: false,
            }],
            is_water_overlay: true,
        });
    }
}

// Coordinates in the two world axes tangent to the face, in block units.
#[derive(Clone, Copy)]
struct Contact {
    lo: [f32; 2],
    hi: [f32; 2],
}

impl Contact {
    fn project(dir: FaceDir, corners: &[[f32; 3]; 4]) -> Self {
        let axes = match dir {
            FaceDir::Up | FaceDir::Down => [0, 2],
            FaceDir::North | FaceDir::South => [0, 1],
            FaceDir::East | FaceDir::West => [1, 2],
        };
        Self {
            lo: axes.map(|i| corners.iter().map(|p| p[i]).fold(f32::INFINITY, f32::min)),
            hi: axes.map(|i| corners.iter().map(|p| p[i]).fold(f32::NEG_INFINITY, f32::max)),
        }
    }

    fn overlaps(self, other: Self) -> bool {
        (0..2).all(|i| self.lo[i] < other.hi[i] && other.lo[i] < self.hi[i])
    }

    fn covers(self, other: Self) -> bool {
        (0..2).all(|i| self.lo[i] <= other.lo[i] && self.hi[i] >= other.hi[i])
    }

    // Only called for validated, axis-aligned solid multipart models.
    fn boundary(dir: FaceDir, corners: &[[f32; 3]; 4], materials: &[BakedBiomeFace]) -> Option<Self> {
        let d = dir.offset();
        let axis = d.iter().position(|&v| v != 0)?;
        let plane = if d[axis] > 0 { 1. } else { 0. };
        if corners.iter().all(|p| p[axis] == plane)
            && materials.iter().all(|m| m.mat_name == "terrain_opaque")
        {
            Some(Self::project(dir, corners))
        } else {
            None
        }
    }
}

type FacePlanes = Vec<(FaceDir, f32, Contact)>;

fn bake_element_corners(
    orig_dir: FaceDir,
    el: &ModelElement,
    f0: [f32; 3],
    f1: [f32; 3],
    emitted_planes: &mut Option<&mut FacePlanes>,
    apply_zero_thick_offset: bool,
) -> [[f32; 3]; 4] {
    let mut local_corners = match orig_dir {
        FaceDir::Up => [
            [f0[0], f1[1], f1[2]],
            [f1[0], f1[1], f1[2]],
            [f1[0], f1[1], f0[2]],
            [f0[0], f1[1], f0[2]],
        ],
        FaceDir::Down => [
            [f0[0], f0[1], f0[2]],
            [f1[0], f0[1], f0[2]],
            [f1[0], f0[1], f1[2]],
            [f0[0], f0[1], f1[2]],
        ],
        FaceDir::North => [
            [f1[0], f0[1], f0[2]],
            [f0[0], f0[1], f0[2]],
            [f0[0], f1[1], f0[2]],
            [f1[0], f1[1], f0[2]],
        ],
        FaceDir::South => [
            [f0[0], f0[1], f1[2]],
            [f1[0], f0[1], f1[2]],
            [f1[0], f1[1], f1[2]],
            [f0[0], f1[1], f1[2]],
        ],
        FaceDir::East => [
            [f1[0], f0[1], f1[2]],
            [f1[0], f0[1], f0[2]],
            [f1[0], f1[1], f0[2]],
            [f1[0], f1[1], f1[2]],
        ],
        FaceDir::West => [
            [f0[0], f0[1], f0[2]],
            [f0[0], f0[1], f1[2]],
            [f0[0], f1[1], f1[2]],
            [f0[0], f1[1], f0[2]],
        ],
    };

    let opposite = face_dir_opposite(orig_dir);
    let is_zero_thick_pair = el.faces.contains_key(&opposite)
        && match orig_dir {
            FaceDir::Up | FaceDir::Down => (f1[1] - f0[1]).abs() < 1e-4,
            FaceDir::North | FaceDir::South => (f1[2] - f0[2]).abs() < 1e-4,
            FaceDir::East | FaceDir::West => (f1[0] - f0[0]).abs() < 1e-4,
        };
    if is_zero_thick_pair && apply_zero_thick_offset {
        let off = orig_dir.offset();
        let eps = 0.003_f32;
        for p in &mut local_corners {
            p[0] += off[0] as f32 * eps;
            p[1] += off[1] as f32 * eps;
            p[2] += off[2] as f32 * eps;
        }
    }

    let mut pm_corners = [[0.0f32; 3]; 4];
    for (i, &p_el) in local_corners.iter().enumerate() {
        let mut pm = p_el;
        if let Some(ref er) = el.rotation {
            if let Some([rx, ry, rz]) = er.euler_xyz {
                if rx.abs() > 1e-4 {
                    pm = rotate_element_point(pm, er.origin, 'x', rx, false);
                }
                if ry.abs() > 1e-4 {
                    pm = rotate_element_point(pm, er.origin, 'y', ry, false);
                }
                if rz.abs() > 1e-4 {
                    pm = rotate_element_point(pm, er.origin, 'z', rz, false);
                }
                if er.rescale {
                    let o = [er.origin[0] / 16.0, er.origin[1] / 16.0, er.origin[2] / 16.0];
                    let dom_rad = rx.abs().max(ry.abs()).max(rz.abs()).to_radians();
                    let (s, c) = dom_rad.sin_cos();
                    let k = 1.0 / c.abs().max(s.abs()).max(1e-6);
                    pm = [
                        o[0] + (pm[0] - o[0]) * k,
                        o[1] + (pm[1] - o[1]) * k,
                        o[2] + (pm[2] - o[2]) * k,
                    ];
                }
            } else {
                pm = rotate_element_point(pm, er.origin, er.axis, er.angle, er.rescale);
            }
        }
        pm_corners[i] = apply_blockstate_rot(pm, el.rot_x, el.rot_y, el.rot_z);
    }

    let world_dir = orig_dir.rotate_xyz(el.rot_x, el.rot_y, el.rot_z);
    if el.rotation.is_none() {
        if let Some(ref mut planes) = emitted_planes {
            let plane_coord = match world_dir {
                FaceDir::Up | FaceDir::Down => pm_corners[0][1],
                FaceDir::North | FaceDir::South => pm_corners[0][2],
                FaceDir::East | FaceDir::West => pm_corners[0][0],
            };
            // Disjoint coplanar faces (e.g. two stair halves) need no offset.
            let rect = Contact::project(world_dir, &pm_corners);
            if planes.iter().any(|&(d, c, r)| d == world_dir && (c - plane_coord).abs() < 1e-4 && r.overlaps(rect)) {
                let off = world_dir.offset();
                let eps = 0.002_f32;
                for pm in &mut pm_corners {
                    pm[0] += off[0] as f32 * eps;
                    pm[1] += off[1] as f32 * eps;
                    pm[2] += off[2] as f32 * eps;
                }
            } else {
                planes.push((world_dir, plane_coord, rect));
            }
        }
    }
    pm_corners
}

// A triangle in StudioMDL's SMD format has a single material and no vertex RGB.
// Average the four voxel-corner occlusion scores to avoid a diagonal seam.
pub(crate) const AO_MATERIALS: [(&str, f32); 3] = [
    ("terrain_ao_light", 0.92),
    ("terrain_ao_medium", 0.82),
    ("terrain_ao_dark", 0.72),
];

fn face_ao(dir: FaceDir, solid: impl Fn([i32; 3]) -> bool) -> Option<&'static str> {
    let n = dir.offset();
    let (a, b) = match dir {
        FaceDir::Up | FaceDir::Down => (0, 2),
        FaceDir::North | FaceDir::South => (0, 1),
        FaceDir::East | FaceDir::West => (1, 2),
    };
    let sample = |u, v| {
        let mut d = n;
        d[a] = u;
        d[b] = v;
        solid(d) as usize
    };
    let sides = [sample(-1, 0), sample(1, 0), sample(0, -1), sample(0, 1)];
    let mut score = 0;
    for i in 0..2 {
        for j in 0..2 {
            let adjacent = sides[i] + sides[2 + j];
            score += if adjacent == 2 {
                3
            } else {
                adjacent + sample(i as i32 * 2 - 1, j as i32 * 2 - 1)
            };
        }
    }
    match score {
        0 => None,
        1..=3 => Some(AO_MATERIALS[0].0),
        4..=7 => Some(AO_MATERIALS[1].0),
        _ => Some(AO_MATERIALS[2].0),
    }
}

// Multipart fence arms can be rotated independently of the post.
// For quarter turns the two opposite corners still determine the exact box.
struct PartBounds {
    min: [f32; 3],
    max: [f32; 3],
}

impl PartBounds {
    fn new(el: &ModelElement) -> Self {
        let rotate =
            |p: [f32; 3]| apply_blockstate_rot(p.map(|v| v / 16.), el.rot_x, el.rot_y, el.rot_z);
        let a = rotate(el.from);
        let b = rotate(el.to);
        Self {
            min: std::array::from_fn(|i| a[i].min(b[i])),
            max: std::array::from_fn(|i| a[i].max(b[i])),
        }
    }

    fn buried(&self, dir: FaceDir, parts: &[Self]) -> bool {
        let d = dir.offset();
        let axis = d.iter().position(|&v| v != 0).unwrap();
        let plane = if d[axis] > 0 {
            self.max[axis]
        } else {
            self.min[axis]
        };
        parts.iter().any(|other| {
            (0..3).all(|i| {
                if i != axis {
                    other.min[i] <= self.min[i] && other.max[i] >= self.max[i]
                } else if d[i] > 0 {
                    other.min[i] <= plane && other.max[i] > plane
                } else {
                    other.min[i] < plane && other.max[i] >= plane
                }
            })
        })
    }
}

fn bake_palette_models(
    features: &ExtractedFeatures,
    grid: &VoxelGrid,
    models: &[ResolvedBlockModel],
    palette_occluder: &[bool],
    atlas: &TextureAtlas,
    animated_mats: &HashMap<TexRequestKey, (String, RenderBucket)>,
    colormaps: Option<&BiomeColormaps>,
) -> Vec<BakedModel> {
    let biome_palette = &grid.biome_palette;
    let num_biomes = biome_palette.len().max(1);

    grid.palette
        .iter()
        .enumerate()
        .map(|(pid, bs)| {
            if bs.is_air {
                return BakedModel::Empty;
            }
            let has_water_overlay = !bs.is_water_tag && is_water_host(bs);
            let els = match models.get(pid) {
                Some(ResolvedBlockModel::Obj(tris)) => return BakedModel::Obj(tris.clone()),
                Some(ResolvedBlockModel::Elements(els)) => els.as_slice(),
                _ if has_water_overlay => &[],
                _ => return BakedModel::Empty,
            };
            let is_water = bs.is_water_tag;
            let is_fluid = is_water || is_lava_name(bs.short_name());
            let self_is_occluder = palette_occluder[pid];
            let track_planes = els.len() > 1;
            let solid_parts = track_planes && els.len() <= 32
                && (bs.short_name().ends_with("_stairs") || bs.short_name().ends_with("_fence"))
                && !has_water_overlay
                && els.iter().all(|el| el.rotation.is_none() && !el.faces.is_empty()
                    && [el.rot_x, el.rot_y, el.rot_z].iter().all(|r| r % 90 == 0)
                    && (0..3).all(|i| el.to[i] > el.from[i])
                    && el.faces.values().all(|face| {
                        let key = TexRequestKey {tex_ref:face.texture.clone(), tint_rgb:None};
                        !animated_mats.contains_key(&key)
                            && atlas.rects.get(&key).is_some_and(|rect| rect.bucket == RenderBucket::TerrainOpaque)
                    }));
            let parts = solid_parts.then(|| els.iter().map(PartBounds::new).collect::<Vec<_>>());
            let mut emitted_planes: FacePlanes = Vec::new();
            let mut baked_faces = Vec::new();

            for (index, el) in els.iter().enumerate() {
                        let f0 = [el.from[0] / 16.0, el.from[1] / 16.0, el.from[2] / 16.0];
                        let f1 = [el.to[0] / 16.0, el.to[1] / 16.0, el.to[2] / 16.0];
                        let f1_full = [f1[0], 1.0, f1[2]];

                        for (&orig_dir, face) in &el.faces {
                            let world_dir = orig_dir.rotate_xyz(el.rot_x, el.rot_y, el.rot_z);
                            if parts.as_ref().is_some_and(|boxes| boxes[index].buried(world_dir, boxes)) {
                                continue;
                            }
                            let cull_dir = if el.rotation.is_none()
                                && (face.cullface.is_some()
                                    || (self_is_occluder && is_full_face_rect(orig_dir, el.from, el.to)))
                            {
                                Some(
                                    face.cullface
                                        .map(|cd| cd.rotate_xyz(el.rot_x, el.rot_y, el.rot_z))
                                        .unwrap_or(world_dir),
                                )
                            } else {
                                None
                            };

                            let is_zero_thick_face = match orig_dir {
                                FaceDir::Up | FaceDir::Down => (f1[1] - f0[1]).abs() < 1e-4,
                                FaceDir::North | FaceDir::South => (f1[2] - f0[2]).abs() < 1e-4,
                                FaceDir::East | FaceDir::West => (f1[0] - f0[0]).abs() < 1e-4,
                            };
                            let opposite = face_dir_opposite(orig_dir);
                            let is_zero_thick_pair = is_zero_thick_face && el.faces.contains_key(&opposite);

                            // Check material bucket before emitting geometry so $nocull 1 cutout/translucent
                            // zero-thickness planes emit only a single non-flickering quad.
                            let first_biome = biome_palette.first().map(|s| s.as_str()).unwrap_or("minecraft:plains");
                            let source = tint_source(&bs.name, &face.texture, face.tint_index);
                            let first_tint = if is_water {
                                None
                            } else {
                                source.resolve(first_biome, colormaps)
                            };
                            let first_key = TexRequestKey {
                                tex_ref: face.texture.clone(),
                                tint_rgb: first_tint,
                            };
                            let first_bucket = if is_water {
                                RenderBucket::TerrainTranslucent
                            } else if let Some((_, ab)) = animated_mats.get(&first_key).or_else(|| {
                                animated_mats.get(&TexRequestKey {
                                    tex_ref: face.texture.clone(),
                                    tint_rgb: None,
                                })
                            }) {
                                *ab
                            } else {
                                atlas.get_or_default(&first_key).bucket
                            };
                            let is_nocull_mat = matches!(
                                first_bucket,
                                RenderBucket::TerrainCutout | RenderBucket::TerrainTranslucent
                            ) || (is_zero_thick_pair
                                && first_bucket == RenderBucket::TerrainCutoutCull);
                            if is_zero_thick_pair
                                && is_nocull_mat
                                && matches!(orig_dir, FaceDir::South | FaceDir::West | FaceDir::Down)
                            {
                                continue;
                            }

                            let mut plane_opt = if track_planes {
                                Some(&mut emitted_planes)
                            } else {
                                None
                            };
                            let corners_mc = bake_element_corners(
                                orig_dir,
                                el,
                                f0,
                                f1,
                                &mut plane_opt,
                                !is_nocull_mat,
                            );
                            let corners_mc_full_top = if is_fluid && (f1[1] - 1.0).abs() > 1e-4 {
                                let mut no_planes: Option<&mut FacePlanes> = None;
                                Some(bake_element_corners(orig_dir, el, f0, f1_full, &mut no_planes, false))
                            } else {
                                None
                            };

                            let p0 = [corners_mc[0][0], -corners_mc[0][2], corners_mc[0][1]];
                            let p1 = [corners_mc[1][0], -corners_mc[1][2], corners_mc[1][1]];
                            let p2 = [corners_mc[2][0], -corners_mc[2][2], corners_mc[2][1]];
                            let norm_src = if is_zero_thick_face
                                && matches!(
                                    first_bucket,
                                    RenderBucket::TerrainCutout
                                        | RenderBucket::TerrainCutoutCull
                                        | RenderBucket::TerrainLeaves
                                ) {
                                [0.0, 0.0, 1.0]
                            } else {
                                compute_quad_normal(p0, p1, p2)
                            };

                            let raw_uv = face
                                .uv
                                .unwrap_or_else(|| default_face_uv(orig_dir, el.from, el.to));
                            let u0 = (raw_uv[0] / 16.0).clamp(0.0, 1.0);
                            let v0 = (raw_uv[1] / 16.0).clamp(0.0, 1.0);
                            let u1 = (raw_uv[2] / 16.0).clamp(0.0, 1.0);
                            let v1 = (raw_uv[3] / 16.0).clamp(0.0, 1.0);
                            let base_uvs = [[u0, v1], [u1, v1], [u1, v0], [u0, v0]];
                            let uvlock_rot = if el.uvlock {
                                let rx = (el.rot_x % 360 + 360) % 360;
                                let ry = (el.rot_y % 360 + 360) % 360;
                                match orig_dir {
                                    FaceDir::Up => {
                                        if rx == 180 {
                                            ry
                                        } else {
                                            (360 - ry) % 360
                                        }
                                    }
                                    FaceDir::Down => {
                                        if rx == 180 {
                                            (360 - ry) % 360
                                        } else {
                                            ry
                                        }
                                    }
                                    _ if rx == 180 => 180,
                                    _ => 0,
                                }
                            } else {
                                0
                            };
                            let face_steps = (((face.rotation % 360) + 360) % 360) / 90;
                            let f0_idx = (face_steps as usize) % 4;
                            let f1_idx = (1 + face_steps as usize) % 4;
                            let f2_idx = (2 + face_steps as usize) % 4;
                            let f3_idx = (3 + face_steps as usize) % 4;
                            let mut face_uvs = [
                                base_uvs[f0_idx],
                                base_uvs[f1_idx],
                                base_uvs[f2_idx],
                                base_uvs[f3_idx],
                            ];
                            if el.uvlock && uvlock_rot != 0 {
                                let uvlock_steps = (((uvlock_rot % 360) + 360) % 360) / 90;
                                for uv in &mut face_uvs {
                                    for _ in 0..uvlock_steps {
                                        let du = uv[0] - 0.5;
                                        let dv = uv[1] - 0.5;
                                        uv[0] = (0.5 + dv).clamp(0.0, 1.0);
                                        uv[1] = (0.5 - du).clamp(0.0, 1.0);
                                    }
                                }
                            }

                            if is_water {
                                let map_standalone = |u: f32, v: f32| -> [f32; 2] { [u, 1.0 - v] };
                                let water_uvs = [
                                    map_standalone(face_uvs[0][0], face_uvs[0][1]),
                                    map_standalone(face_uvs[1][0], face_uvs[1][1]),
                                    map_standalone(face_uvs[2][0], face_uvs[2][1]),
                                    map_standalone(face_uvs[3][0], face_uvs[3][1]),
                                ];
                                baked_faces.push(BakedFace {
                                    contact: None,
                                    world_dir,
                                    cull_dir,
                                    corners_mc,
                                    corners_mc_full_top,
                                    norm_src,
                                    per_biome: vec![BakedBiomeFace {
                                        uvs: water_uvs,
                                        mat_name: Cow::Borrowed(if world_dir == FaceDir::Down {
                                            "mc_water_still"
                                        } else {
                                            "mc_water_flow"
                                        }),
                                        is_translucent: true,
                                        is_cutout: false,
                                    }],
                                    is_water_overlay: false,
                                });
                            } else {
                                let blends = features.blends.get(&pid).map(Vec::as_slice).unwrap_or_default();
                                let variants = if source.varies() { num_biomes + blends.len() } else { 1 };
                                let mut per_biome = Vec::with_capacity(variants);
                                for bid in 0..variants {
                                    let biome_id = biome_palette
                                        .get(bid)
                                        .map(|s| s.as_str())
                                        .unwrap_or("minecraft:plains");
                                    let tint = if bid >= num_biomes {
                                        mixed_tint(source, blends[bid - num_biomes]).or(first_tint)
                                    } else if bid == 0 { first_tint } else { source.resolve(biome_id, colormaps) };
                                    let req_key = TexRequestKey {
                                        tex_ref: face.texture.clone(),
                                        tint_rgb: tint,
                                    };
                                    let anim_hit = animated_mats.get(&req_key).or_else(|| {
                                        animated_mats.get(&TexRequestKey {
                                            tex_ref: face.texture.clone(),
                                            tint_rgb: None,
                                        })
                                    });
                                    if let Some((anim_name, anim_bucket)) = anim_hit {
                                        let map_standalone = |u: f32, v: f32| -> [f32; 2] { [u, 1.0 - v] };
                                        per_biome.push(BakedBiomeFace {
                                            uvs: [
                                                map_standalone(face_uvs[0][0], face_uvs[0][1]),
                                                map_standalone(face_uvs[1][0], face_uvs[1][1]),
                                                map_standalone(face_uvs[2][0], face_uvs[2][1]),
                                                map_standalone(face_uvs[3][0], face_uvs[3][1]),
                                            ],
                                            mat_name: Cow::Owned(anim_name.clone()),
                                            is_translucent: *anim_bucket == RenderBucket::TerrainTranslucent,
                                            is_cutout: matches!(
                                                *anim_bucket,
                                                RenderBucket::TerrainCutout
                                                    | RenderBucket::TerrainCutoutCull
                                                    | RenderBucket::TerrainLeaves
                                            ),
                                        });
                                    } else {
                                        let uv_rect = atlas.get_or_default(&req_key);
                                        let eff_bucket = if is_zero_thick_pair
                                            && uv_rect.bucket == RenderBucket::TerrainCutoutCull
                                        {
                                            RenderBucket::TerrainCutout
                                        } else {
                                            uv_rect.bucket
                                        };
                                        per_biome.push(BakedBiomeFace {
                                            uvs: [
                                                uv_rect.map_uv(face_uvs[0][0], face_uvs[0][1]),
                                                uv_rect.map_uv(face_uvs[1][0], face_uvs[1][1]),
                                                uv_rect.map_uv(face_uvs[2][0], face_uvs[2][1]),
                                                uv_rect.map_uv(face_uvs[3][0], face_uvs[3][1]),
                                            ],
                                            mat_name: Cow::Borrowed(if is_zero_thick_pair && eff_bucket == RenderBucket::TerrainTranslucent {
                                                "terrain_glass_sheet"
                                            } else {
                                                eff_bucket.material_name()
                                            }),
                                            is_translucent: eff_bucket == RenderBucket::TerrainTranslucent,
                                            is_cutout: matches!(
                                                eff_bucket,
                                                RenderBucket::TerrainCutout
                                                    | RenderBucket::TerrainCutoutCull
                                                    | RenderBucket::TerrainLeaves
                                            ),
                                        });
                                    }
                                }
                                baked_faces.push(BakedFace {
                                    contact: parts.as_ref().and_then(|_| {
                                        Contact::boundary(world_dir, &corners_mc, &per_biome)
                                    }),
                                    world_dir,
                                    cull_dir,
                                    corners_mc,
                                    corners_mc_full_top,
                                    norm_src,
                                    per_biome,
                                    is_water_overlay: false,
                                });
                            }
                        }
                    }

                    if has_water_overlay {
                        append_water_overlay_faces(&mut baked_faces);
                    }

                    BakedModel::Faces {
                        // An uncullable face (custom model, overlay) must still be emitted.
                        can_skip_interior: self_is_occluder && !is_fluid && !has_water_overlay
                            && baked_faces.iter().all(|face| face.cull_dir.is_some()),
                        needs_biome: baked_faces.iter().any(|f| f.per_biome.len() > 1),
                        faces: baked_faces,
                        is_fluid,
                        is_water,
                        has_water_overlay,
                    }
        })
        .collect()
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub fn mesh_world_chunks_with_chunk_size(
    grid: &VoxelGrid,
    models: &[ResolvedBlockModel],
    atlas: &TextureAtlas,
    sign_atlas: &SignAtlas,
    features: &ExtractedFeatures,
    origin_mc: [f64; 3],
    scale: f64,
    chunk_size: usize,
) -> Vec<ChunkMesh> {
    stream_world_chunks_with_animated(
        grid,
        models,
        atlas,
        sign_atlas,
        features,
        origin_mc,
        scale,
        chunk_size,
        &HashMap::new(),
        Ok,
    )
    .unwrap_or_default()
}

#[inline]
fn fluid_corner_at(corners: [f32; 4], x: f32, z: f32) -> f32 {
    match (x >= 0.5, z >= 0.5) {
        (false, false) => corners[0], // NW
        (true, false) => corners[1],  // NE
        (true, true) => corners[2],   // SE
        (false, true) => corners[3],  // SW
    }
}

fn compute_fluid_block_corners(
    grid: &VoxelGrid,
    cull_info: &[PaletteCullInfo],
    wx: i32,
    wy: i32,
    wz: i32,
    is_water: bool,
) -> [f32; 4] {
    let same_above_flag = if is_water { CULL_WATER_HOST } else { CULL_LAVA };
    let ab_pid = grid.get_block_id(wx, wy + 1, wz) as usize;
    if (cull_info[ab_pid].flags & same_above_flag) != 0 {
        return [1.0, 1.0, 1.0, 1.0];
    }

    let same_pure_flag = if is_water { CULL_WATER } else { CULL_LAVA };
    let corner_offsets = [(0, 0), (1, 0), (1, 1), (0, 1)];
    let mut out = [8.0 / 9.0; 4];

    for (ci, &(ox, oz)) in corner_offsets.iter().enumerate() {
        let vx = wx + ox;
        let vz = wz + oz;
        let dx_diag = if ox == 0 { -1 } else { 1 };
        let dz_diag = if oz == 0 { -1 } else { 1 };
        let diag_x = wx + dx_diag;
        let diag_z = wz + dz_diag;
        let ortho_x_flags = cull_info[grid.get_block_id(diag_x, wy, wz) as usize].flags;
        let ortho_z_flags = cull_info[grid.get_block_id(wx, wy, diag_z) as usize].flags;
        let diag_blocked = (ortho_x_flags & same_above_flag) == 0
            && (ortho_x_flags & CULL_OCCLUDER) != 0
            && (ortho_z_flags & same_above_flag) == 0
            && (ortho_z_flags & CULL_OCCLUDER) != 0;

        let mut sum = 0.0f32;
        let mut weight = 0.0f32;
        let mut full_corner = false;
        for &(nx, nz) in &[
            (vx - 1, vz - 1),
            (vx, vz - 1),
            (vx - 1, vz),
            (vx, vz),
        ] {
            if diag_blocked && nx == diag_x && nz == diag_z {
                continue;
            }
            let npid = grid.get_block_id(nx, wy, nz) as usize;
            let ninfo = cull_info[npid];
            if (ninfo.flags & same_above_flag) != 0 {
                let ab_npid = grid.get_block_id(nx, wy + 1, nz) as usize;
                if (cull_info[ab_npid].flags & same_above_flag) != 0 {
                    full_corner = true;
                    break;
                }
            }
            if (ninfo.flags & same_pure_flag) != 0 {
                let lvl = ninfo.fluid_level;
                let h = if lvl == 0 || lvl >= 8 {
                    8.0 / 9.0
                } else {
                    (8.0 - lvl as f32) / 9.0
                };
                if h >= 0.8 {
                    sum += h * 10.0;
                    weight += 10.0;
                } else {
                    sum += h;
                    weight += 1.0;
                }
            } else if is_water && (ninfo.flags & CULL_WATER_HOST) != 0 {
                let h = 14.2 / 16.0;
                sum += h * 10.0;
                weight += 10.0;
            } else if (ninfo.flags & CULL_OCCLUDER) == 0 {
                let sname = grid.palette[npid].short_name();
                if !sname.ends_with("_slab") && !sname.ends_with("_stairs") {
                    weight += 1.0;
                }
            }
        }
        out[ci] = if full_corner {
            1.0
        } else if weight > 0.0 {
            (sum / weight).clamp(0.05, 1.0)
        } else {
            8.0 / 9.0
        };
    }

    out
}

#[cfg(test)]
pub(crate) fn compute_fluid_block_corners_for_test(
    grid: &VoxelGrid,
    wx: i32,
    wy: i32,
    wz: i32,
    is_water: bool,
) -> [f32; 4] {
    let palette_occluder: Vec<bool> = grid.palette.iter().map(is_full_opaque_occluder).collect();
    let cull_info = build_palette_cull_info(&grid.palette, &palette_occluder);
    compute_fluid_block_corners(grid, &cull_info, wx, wy, wz, is_water)
}

/// Computes unified normalized Minecraft-space water flow vector `(fx, fy, fz)`
/// from fluid corner heights and 4-neighbor level drop-offs.
fn compute_water_flow_vector_with_corners(
    grid: &VoxelGrid,
    cull_info: &[PaletteCullInfo],
    wx: i32,
    wy: i32,
    wz: i32,
    sc: [f32; 4],
) -> [f32; 3] {
    let self_pid = grid.get_block_id(wx, wy, wz) as usize;
    let self_cull = cull_info[self_pid];
    let dh_dx = ((sc[1] - sc[0]) + (sc[2] - sc[3])) * 0.5;
    let dh_dz = ((sc[3] - sc[0]) + (sc[2] - sc[1])) * 0.5;
    let mut fx = -dh_dx;
    let mut fz = -dh_dz;
    if fx * fx + fz * fz < 1e-6 {
        let self_lvl = self_cull.fluid_level;
        let self_eff = if self_lvl == 0 || self_lvl >= 8 {
            8i32
        } else {
            8 - self_lvl as i32
        };
        let mut nfx = 0.0f32;
        let mut nfz = 0.0f32;
        for &(dx, dz) in &[(1i32, 0i32), (-1, 0), (0, 1), (0, -1)] {
            let npid = grid.get_block_id(wx + dx, wy, wz + dz) as usize;
            let ninfo = cull_info[npid];
            let n_eff_opt = if (ninfo.flags & CULL_WATER) != 0 {
                let nl = ninfo.fluid_level;
                Some(if nl == 0 || nl >= 8 { 8i32 } else { 8 - nl as i32 })
            } else if (ninfo.flags & CULL_WATER_HOST) != 0 {
                Some(8i32)
            } else if (ninfo.flags & CULL_OCCLUDER) == 0 {
                let bpid = grid.get_block_id(wx + dx, wy - 1, wz + dz) as usize;
                let binfo = cull_info[bpid];
                if (binfo.flags & CULL_WATER) != 0 {
                    let bl = binfo.fluid_level;
                    Some((if bl == 0 || bl >= 8 { 8i32 } else { 8 - bl as i32 }) - 8)
                } else {
                    None
                }
            } else {
                None
            };
            if let Some(n_eff) = n_eff_opt {
                let diff = (self_eff - n_eff) as f32;
                nfx += dx as f32 * diff;
                nfz += dz as f32 * diff;
            }
        }
        fx = nfx;
        fz = nfz;
    }

    let len_sq = fx * fx + fz * fz;
    let (dfx, dfz) = if len_sq >= 1e-6 {
        let inv_len = 1.0 / len_sq.sqrt();
        (fx * inv_len, fz * inv_len)
    } else {
        (0.0, 0.0)
    };

    let ab_pid = grid.get_block_id(wx, wy + 1, wz) as usize;
    let bl_pid = grid.get_block_id(wx, wy - 1, wz) as usize;
    let is_falling = (self_cull.flags & CULL_WATER) != 0
        && (self_cull.fluid_level >= 8 || (cull_info[ab_pid].flags & CULL_WATER_HOST) != 0)
        && (cull_info[bl_pid].flags & CULL_OCCLUDER) == 0;
    let fy = if is_falling { -1.0 } else { 0.0 };

    [dfx, fy, dfz]
}

pub(crate) struct WaterFlowContext {
    cull_info: Vec<PaletteCullInfo>,
}

impl WaterFlowContext {
    pub fn new(grid: &VoxelGrid) -> Self {
        let palette_occluder: Vec<bool> = grid.palette.iter().map(is_full_opaque_occluder).collect();
        let cull_info = build_palette_cull_info(&grid.palette, &palette_occluder);
        Self { cull_info }
    }

    pub fn flow_at(&self, grid: &VoxelGrid, wx: i32, wy: i32, wz: i32) -> [f32; 3] {
        let sc = compute_fluid_block_corners(grid, &self.cull_info, wx, wy, wz, true);
        compute_water_flow_vector_with_corners(grid, &self.cull_info, wx, wy, wz, sc)
    }
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub fn stream_world_chunks_with_animated<T: Send, F>(
    grid: &VoxelGrid,
    models: &[ResolvedBlockModel],
    atlas: &TextureAtlas,
    sign_atlas: &SignAtlas,
    features: &ExtractedFeatures,
    origin_mc: [f64; 3],
    scale: f64,
    chunk_size: usize,
    animated_mats: &HashMap<TexRequestKey, (String, RenderBucket)>,
    emit_chunk: F,
) -> Result<Vec<T>, String>
where
    F: Fn(ChunkMesh) -> Result<T, String> + Sync,
{
    stream_world_chunks_with_snapshot(
        grid,
        models,
        atlas,
        sign_atlas,
        features,
        None,
        origin_mc,
        scale,
        chunk_size,
        animated_mats,
        emit_chunk,
    )
}

#[allow(dead_code)]
#[allow(clippy::too_many_arguments)]
pub fn stream_world_chunks_with_snapshot<T: Send, F>(
    grid: &VoxelGrid,
    models: &[ResolvedBlockModel],
    atlas: &TextureAtlas,
    sign_atlas: &SignAtlas,
    features: &ExtractedFeatures,
    snapshot: Option<&crate::snapshot::LoadedModSnapshot>,
    origin_mc: [f64; 3],
    scale: f64,
    chunk_size: usize,
    animated_mats: &HashMap<TexRequestKey, (String, RenderBucket)>,
    emit_chunk: F,
) -> Result<Vec<T>, String>
where
    F: Fn(ChunkMesh) -> Result<T, String> + Sync,
{
    stream_world_chunks_with_snapshot_and_colormaps(
        grid,
        models,
        atlas,
        sign_atlas,
        features,
        snapshot,
        origin_mc,
        scale,
        chunk_size,
        animated_mats,
        None,
        emit_chunk,
    )
}

fn compute_reachable_voxels(
    grid: &VoxelGrid,
    palette_occluder: &[bool],
    features: &ExtractedFeatures,
) -> Vec<u64> {
    let sx = grid.coords.size_x();
    let sy = grid.coords.size_y();
    let sz = grid.coords.size_z();
    let total = grid.blocks.len();
    let mut visited = vec![0u64; total.div_ceil(64)];
    if total == 0 {
        return visited;
    }
    let mut queue: Vec<usize> = Vec::with_capacity(sx * sz * 2);
    macro_rules! try_seed {
        ($idx:expr) => {{
            let idx = $idx;
            let pid = grid.blocks[idx] as usize;
            if !palette_occluder[pid] {
                let word = idx >> 6;
                let bit = 1u64 << (idx & 63);
                if (visited[word] & bit) == 0 {
                    visited[word] |= bit;
                    queue.push(idx);
                }
            }
        }};
    }

    for gy in 0..sy {
        for gz in 0..sz {
            let row = (gy * sz + gz) * sx;
            if gy == sy - 1 || gz == 0 || gz == sz - 1 {
                for gx in 0..sx {
                    try_seed!(row + gx);
                }
            } else {
                try_seed!(row);
                if sx > 1 {
                    try_seed!(row + sx - 1);
                }
            }
        }
    }
    for &(wx, wy, wz) in &features.door_voxels {
        if let Some(idx) = grid.index(wx, wy, wz) {
            try_seed!(idx);
        }
    }
    for sp in &features.spawn_points_mc {
        let wx = sp[0].floor() as i32;
        let wy = sp[1].floor() as i32;
        let wz = sp[2].floor() as i32;
        for dy in 0..=1 {
            if let Some(idx) = grid.index(wx, wy + dy, wz) {
                try_seed!(idx);
            }
        }
    }

    let stride_y = sx * sz;
    let mut head = 0usize;
    while head < queue.len() {
        let idx = queue[head];
        head += 1;
        let gx = idx % sx;
        let rem = idx / sx;
        let gz = rem % sz;
        let gy = rem / sz;
        if gx > 0 {
            try_seed!(idx - 1);
        }
        if gx + 1 < sx {
            try_seed!(idx + 1);
        }
        if gz > 0 {
            try_seed!(idx - sx);
        }
        if gz + 1 < sz {
            try_seed!(idx + sx);
        }
        if gy > 0 {
            try_seed!(idx - stride_y);
        }
        if gy + 1 < sy {
            try_seed!(idx + stride_y);
        }
    }
    visited
}

#[allow(clippy::too_many_arguments)]
pub fn stream_world_chunks_with_snapshot_and_colormaps<T: Send, F>(
    grid: &VoxelGrid,
    models: &[ResolvedBlockModel],
    atlas: &TextureAtlas,
    sign_atlas: &SignAtlas,
    features: &ExtractedFeatures,
    snapshot: Option<&crate::snapshot::LoadedModSnapshot>,
    origin_mc: [f64; 3],
    scale: f64,
    chunk_size: usize,
    animated_mats: &HashMap<TexRequestKey, (String, RenderBucket)>,
    colormaps: Option<&BiomeColormaps>,
    emit_chunk: F,
) -> Result<Vec<T>, String>
where
    F: Fn(ChunkMesh) -> Result<T, String> + Sync,
{
    stream_world_chunks_with_options(
        grid,
        models,
        atlas,
        sign_atlas,
        features,
        snapshot,
        origin_mc,
        scale,
        chunk_size,
        animated_mats,
        colormaps,
        MesherOptions {
            optimize_distant_foliage: false,
            ..MesherOptions::default()
        },
        emit_chunk,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn stream_world_chunks_with_options<T: Send, F>(
    grid: &VoxelGrid,
    models: &[ResolvedBlockModel],
    atlas: &TextureAtlas,
    sign_atlas: &SignAtlas,
    features: &ExtractedFeatures,
    snapshot: Option<&crate::snapshot::LoadedModSnapshot>,
    origin_mc: [f64; 3],
    scale: f64,
    chunk_size: usize,
    animated_mats: &HashMap<TexRequestKey, (String, RenderBucket)>,
    colormaps: Option<&BiomeColormaps>,
    mesh_opts: MesherOptions,
    emit_chunk: F,
) -> Result<Vec<T>, String>
where
    F: Fn(ChunkMesh) -> Result<T, String> + Sync,
{
    stream_world_chunks_with_options_and_water(
        grid,
        models,
        atlas,
        sign_atlas,
        features,
        snapshot,
        origin_mc,
        scale,
        chunk_size,
        animated_mats,
        colormaps,
        mesh_opts,
        &[],
        emit_chunk,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn stream_world_chunks_with_options_and_water<T: Send, F>(
    grid: &VoxelGrid,
    models: &[ResolvedBlockModel],
    atlas: &TextureAtlas,
    sign_atlas: &SignAtlas,
    features: &ExtractedFeatures,
    snapshot: Option<&crate::snapshot::LoadedModSnapshot>,
    origin_mc: [f64; 3],
    scale: f64,
    chunk_size: usize,
    animated_mats: &HashMap<TexRequestKey, (String, RenderBucket)>,
    colormaps: Option<&BiomeColormaps>,
    mesh_opts: MesherOptions,
    native_water_bits: &[u64],
    emit_chunk: F,
) -> Result<Vec<T>, String>
where
    F: Fn(ChunkMesh) -> Result<T, String> + Sync,
{
    use rayon::prelude::*;

    let cs = chunk_size.max(1);
    let c = grid.coords;
    let sx = c.size_x();
    let sy = c.size_y();
    let sz = c.size_z();
    let ncx = sx.div_ceil(cs);
    let ncz = sz.div_ceil(cs);
    let vcs = if mesh_opts.vertical_chunk_size > 0 && mesh_opts.vertical_chunk_size < sy {
        mesh_opts.vertical_chunk_size.max(8)
    } else {
        sy.max(1)
    };
    let ncy = sy.div_ceil(vcs).max(1);

    let mut chunk_coords = Vec::with_capacity(ncx * ncy * ncz);
    for cz_i in 0..ncz {
        for cy_i in 0..ncy {
            for cx_i in 0..ncx {
                chunk_coords.push((cx_i as i32, cy_i as i32, cz_i as i32));
            }
        }
    }

    let palette_occluder: Vec<bool> = grid
        .palette
        .iter()
        .enumerate()
        .map(|(pid, bs)| {
            is_full_opaque_occluder(bs)
                && models.get(pid).map(model_has_full_cube).unwrap_or(false)
        })
        .collect();
    let shade: Vec<bool> = grid.palette.iter().enumerate()
        .map(|(pid, bs)| features.ambient_occlusion && palette_occluder[pid] && block_light_spec(bs).is_none())
        .collect();
    let palette_is_sign: Vec<bool> = grid
        .palette
        .iter()
        .map(|bs| crate::atlas::is_sign_block_name(bs.short_name()))
        .collect();
    let palette_is_foliage: Vec<bool> = grid
        .palette
        .iter()
        .map(|bs| mesh_opts.optimize_distant_foliage && is_distant_foliage_block(bs))
        .collect();
    let colors = vegetation_palette(grid, colormaps);
    let mut cull_info = build_palette_cull_info(&grid.palette, &palette_occluder);
    let baked_models = bake_palette_models(features, grid, models, &palette_occluder, atlas, animated_mats, colormaps);
    for (pid, model) in models.iter().take(cull_info.len()).enumerate() {
        if grid.palette[pid].short_name().ends_with("_slab") {
            cull_info[pid].flags |= opaque_slab_mask(model, &baked_models[pid]);
        }
        if let BakedModel::Faces { faces, is_fluid, .. } = &baked_models[pid] {
            if !*is_fluid {
                let mut mask = 0u8;
                for bf in faces {
                    if bf.per_biome.iter().any(|m| m.is_translucent || m.is_cutout) {
                        continue;
                    }
                    let d = bf.world_dir.offset();
                    let Some(axis) = d.iter().position(|&v| v != 0) else { continue };
                    let plane = if d[axis] > 0 { 1.0 } else { 0.0 };
                    if bf.corners_mc.iter().all(|p| (p[axis] - plane).abs() < 0.01) {
                        let c = Contact::project(bf.world_dir, &bf.corners_mc);
                        if c.lo[0] <= 0.01 && c.hi[0] >= 0.99 && c.lo[1] <= 0.01 && c.hi[1] >= 0.99 {
                            mask |= face_dir_bit(bf.world_dir);
                        }
                    }
                }
                cull_info[pid].opaque_face_mask = mask;
            }
        }
    }
    let reachable_bits = if mesh_opts.remove_sealed_cavities {
        compute_reachable_voxels(grid, &palette_occluder, features)
    } else {
        Vec::new()
    };
    let has_reachable_bits = !reachable_bits.is_empty();
    // Store only boundary rectangles, shared by every instance of a palette entry.
    let contacts: Vec<Vec<_>> = baked_models.iter().map(|model| match model {
        BakedModel::Faces { faces, .. } => faces.iter().filter_map(|f| {
            f.contact.map(|rect| (face_dir_opposite(f.world_dir), rect))
        }).collect(),
        _ => Vec::new(),
    }).collect();
    let has_skip_bits = !features.skip_mesh_bits.is_empty();
    let has_native_water_bits = !native_water_bits.is_empty();
    let mut snap_bits: Vec<u64> = Vec::new();
    let mut has_snap_bits = false;
    if let Some(snap) = snapshot {
        if !snap.blocks_by_pos.is_empty() && !grid.blocks.is_empty() {
            snap_bits.resize(grid.blocks.len().div_ceil(64), 0);
            for &(vx, vy, vz) in snap.blocks_by_pos.keys() {
                if snap.is_covered_block(vx, vy, vz) {
                    if let Some(idx) = grid.index(vx, vy, vz) {
                        snap_bits[idx >> 6] |= 1u64 << (idx & 63);
                        has_snap_bits = true;
                    }
                }
            }
        }
    }
    let ox = origin_mc[0];
    let oy = origin_mc[1];
    let oz = origin_mc[2];

    let seal_uv_rect = if mesh_opts.seal_cut_boundaries {
        Some(
            atlas
                .rects
                .get(&TexRequestKey {
                    tex_ref: "minecraft:block/bedrock".to_string(),
                    tint_rgb: None,
                })
                .or_else(|| {
                    atlas.rects.get(&TexRequestKey {
                        tex_ref: "minecraft:block/stone".to_string(),
                        tint_rgb: None,
                    })
                })
                .copied()
                .unwrap_or_else(|| {
                    atlas.get_or_default(&TexRequestKey {
                        tex_ref: "minecraft:block/bedrock".to_string(),
                        tint_rgb: None,
                    })
                }),
        )
    } else {
        None
    };

    chunk_coords
        .into_par_iter()
        .filter_map(|(cx_i, cy_i, cz_i)| {
            let x0 = (cx_i as usize) * cs;
            let x1 = (x0 + cs).min(sx);
            let y0 = (cy_i as usize) * vcs;
            let y1 = (y0 + vcs).min(sy);
            let z0 = (cz_i as usize) * cs;
            let z1 = (z0 + cs).min(sz);

            let origin_source = compute_chunk_open_air_origin(
                grid,
                &palette_occluder,
                x0,
                x1,
                y0,
                y1,
                z0,
                z1,
                origin_mc,
                scale,
            );

            let mut solid_tris = Vec::new();
            let mut foliage_tris = Vec::new();
            let mut translucent_tris = Vec::new();
            let mut has_cutout = false;
            let mut stats = MeshStats::default();
            let mut bmin = [f64::INFINITY; 3];
            let mut bmax = [f64::NEG_INFINITY; 3];

            let cw = x1 - x0;
            let cd = z1 - z0;
            let mut flat_water_mask = vec![false; cw * cd];

            if y0 == 0 {
                if let Some(s_rect) = seal_uv_rect {
                    let mut seal_mask = vec![false; cw * cd];
                    let mut any_seal = false;
                    for gz in z0..z1 {
                        let row = gz * sx;
                        for gx in x0..x1 {
                            let pid = grid.blocks[row + gx] as usize;
                            if !palette_occluder[pid] {
                                seal_mask[(gz - z0) * cw + (gx - x0)] = true;
                                any_seal = true;
                            }
                        }
                    }
                    if any_seal {
                        let wy_seal = c.min_y as f64;
                        let norm_up = [0.0f32, 0.0f32, 1.0f32];
                        let uv0 = s_rect.map_uv(0.0, 0.0);
                        let uv1 = s_rect.map_uv(1.0, 0.0);
                        let uv2 = s_rect.map_uv(1.0, 1.0);
                        let uv3 = s_rect.map_uv(0.0, 1.0);
                        for lz in 0..cd {
                            let mut lx = 0usize;
                            while lx < cw {
                                if !seal_mask[lz * cw + lx] {
                                    lx += 1;
                                    continue;
                                }
                                let mut w = 1usize;
                                while lx + w < cw && seal_mask[lz * cw + (lx + w)] {
                                    w += 1;
                                }
                                let mut d = 1usize;
                                'seal_d: while lz + d < cd {
                                    for dx in 0..w {
                                        if !seal_mask[(lz + d) * cw + (lx + dx)] {
                                            break 'seal_d;
                                        }
                                    }
                                    d += 1;
                                }
                                for dz in 0..d {
                                    for dx in 0..w {
                                        seal_mask[(lz + dz) * cw + (lx + dx)] = false;
                                    }
                                }
                                let wx0 = (c.min_x + (x0 + lx) as i32) as f64;
                                let wx1 = wx0 + w as f64;
                                let wz0 = (c.min_z + (z0 + lz) as i32) as f64;
                                let wz1 = wz0 + d as f64;
                                let p0 = [
                                    ((wx0 - ox) * scale) as f32,
                                    (-(wz1 - oz) * scale) as f32,
                                    ((wy_seal - oy) * scale) as f32,
                                ];
                                let p1 = [
                                    ((wx1 - ox) * scale) as f32,
                                    (-(wz1 - oz) * scale) as f32,
                                    ((wy_seal - oy) * scale) as f32,
                                ];
                                let p2 = [
                                    ((wx1 - ox) * scale) as f32,
                                    (-(wz0 - oz) * scale) as f32,
                                    ((wy_seal - oy) * scale) as f32,
                                ];
                                let p3 = [
                                    ((wx0 - ox) * scale) as f32,
                                    (-(wz0 - oz) * scale) as f32,
                                    ((wy_seal - oy) * scale) as f32,
                                ];
                                expand_bounds(&mut bmin, &mut bmax, p0);
                                expand_bounds(&mut bmin, &mut bmax, p1);
                                expand_bounds(&mut bmin, &mut bmax, p2);
                                expand_bounds(&mut bmin, &mut bmax, p3);
                                stats.opaque_tris += 2;
                                solid_tris.push(MeshTri {
                                    material: Cow::Borrowed("terrain_opaque"),
                                    pos: [p0, p1, p2],
                                    norm: [norm_up; 3],
                                    uv: [uv0, uv1, uv2],
                                });
                                solid_tris.push(MeshTri {
                                    material: Cow::Borrowed("terrain_opaque"),
                                    pos: [p0, p2, p3],
                                    norm: [norm_up; 3],
                                    uv: [uv0, uv2, uv3],
                                });
                                lx += w;
                            }
                        }
                    }
                }
            }

            for gy in y0..y1 {
                let wy = c.min_y + gy as i32;
                let mut has_flat_water_in_layer = false;
                for gz in z0..z1 {
                    let wz = c.min_z + gz as i32;
                    let row = (gy * sz + gz) * sx;
                    for gx in x0..x1 {
                        let v_idx = row + gx;
                        if has_skip_bits && ((features.skip_mesh_bits[v_idx >> 6] >> (v_idx & 63)) & 1) != 0 {
                            continue;
                        }
                        let wx = c.min_x + gx as i32;
                        if has_snap_bits && ((snap_bits[v_idx >> 6] >> (v_idx & 63)) & 1) != 0 {
                            if let Some(snap) = snapshot {
                                if let Some(entry) = snap.covered_block(wx, wy, wz) {
                                    if let Some(ref mesh_id) = entry.mesh_id {
                                        if let Some(tris) = snap.meshes.get(mesh_id) {
                                            for st in tris {
                                                let uv_rect = atlas.get_or_default(&TexRequestKey {
                                                    tex_ref: crate::snapshot::snapshot_tex_ref(&st.texture_id),
                                                    tint_rgb: st.tint_rgb,
                                                });
                                                let (mat, is_translucent) = match st.render_layer {
                                                    crate::snapshot::SnapshotRenderLayer::Translucent => {
                                                        (Cow::Borrowed("terrain_translucent"), true)
                                                    }
                                                    crate::snapshot::SnapshotRenderLayer::Cutout => {
                                                        has_cutout = true;
                                                        (Cow::Borrowed("terrain_cutout"), false)
                                                    }
                                                    crate::snapshot::SnapshotRenderLayer::Solid => {
                                                        match uv_rect.bucket {
                                                            RenderBucket::TerrainTranslucent => {
                                                                (Cow::Borrowed("terrain_translucent"), true)
                                                            }
                                                            RenderBucket::TerrainCutout
                                                            | RenderBucket::TerrainCutoutCull
                                                            | RenderBucket::TerrainLeaves => {
                                                                has_cutout = true;
                                                                (Cow::Borrowed(uv_rect.bucket.material_name()), false)
                                                            }
                                                            RenderBucket::TerrainOpaque => {
                                                                (Cow::Borrowed("terrain_opaque"), false)
                                                            }
                                                        }
                                                    }
                                                };
                                                let p0 = mc_point_to_source(
                                                    [
                                                        wx as f64 + st.pos[0][0] as f64,
                                                        wy as f64 + st.pos[0][1] as f64,
                                                        wz as f64 + st.pos[0][2] as f64,
                                                    ],
                                                    origin_mc,
                                                    scale,
                                                );
                                                let p1 = mc_point_to_source(
                                                    [
                                                        wx as f64 + st.pos[1][0] as f64,
                                                        wy as f64 + st.pos[1][1] as f64,
                                                        wz as f64 + st.pos[1][2] as f64,
                                                    ],
                                                    origin_mc,
                                                    scale,
                                                );
                                                let p2 = mc_point_to_source(
                                                    [
                                                        wx as f64 + st.pos[2][0] as f64,
                                                        wy as f64 + st.pos[2][1] as f64,
                                                        wz as f64 + st.pos[2][2] as f64,
                                                    ],
                                                    origin_mc,
                                                    scale,
                                                );
                                                expand_bounds(&mut bmin, &mut bmax, p0);
                                                expand_bounds(&mut bmin, &mut bmax, p1);
                                                expand_bounds(&mut bmin, &mut bmax, p2);
                                                let n_src = mc_normal_to_source(st.normal);
                                                let tri = MeshTri {
                                                    material: mat,
                                                    pos: [p0, p1, p2],
                                                    norm: [n_src; 3],
                                                    uv: [
                                                        uv_rect.map_uv(st.uv[0][0], st.uv[0][1]),
                                                        uv_rect.map_uv(st.uv[1][0], st.uv[1][1]),
                                                        uv_rect.map_uv(st.uv[2][0], st.uv[2][1]),
                                                    ],
                                                };
                                                if is_translucent {
                                                    translucent_tris.push(tri);
                                                } else {
                                                    solid_tris.push(tri);
                                                }
                                            }
                                        }
                                    }
                                    continue;
                                }
                            }
                        }
                        let pid = grid.blocks[v_idx] as usize;
                        if pid == grid.air_id as usize || grid.palette[pid].is_air {
                            continue;
                        }
                        let is_native_water = has_native_water_bits
                            && ((native_water_bits[v_idx >> 6] >> (v_idx & 63)) & 1) != 0;
                        if is_native_water && grid.palette[pid].is_water_tag {
                            continue;
                        }

                        // Special geometry for sign text panels
                        if palette_is_sign[pid] {
                            emit_sign_geometry(
                                &grid.palette[pid],
                                wx,
                                wy,
                                wz,
                                sign_atlas,
                                atlas,
                                origin_mc,
                                scale,
                                &mut solid_tris,
                                &mut bmin,
                                &mut bmax,
                            );
                            continue;
                        }

                        match &baked_models[pid] {
                            BakedModel::Faces {
                                faces,
                                is_fluid,
                                is_water,
                                has_water_overlay,
                                needs_biome,
                                can_skip_interior,
                            } => {
                                // Test the six world neighbors before biome blending and face iteration.
                                // Chunk edges are internal unless they coincide with selection bounds.
                                if mesh_opts.cull_hidden_faces
                                    && *can_skip_interior
                                    && gx > 0
                                    && gx + 1 < sx
                                    && gz > 0
                                    && gz + 1 < sz
                                    && gy > 0
                                    && gy + 1 < sy
                                {
                                    let opaque = |idx: usize| palette_occluder[grid.blocks[idx] as usize];
                                    if opaque(v_idx - 1) && opaque(v_idx + 1)
                                        && opaque(v_idx - sx) && opaque(v_idx + sx)
                                        && opaque(v_idx - sx * sz) && opaque(v_idx + sx * sz)
                                    {
                                        stats.potential_faces += faces.len() as u64;
                                        stats.culled_internal_faces += faces.len() as u64;
                                        continue;
                                    }
                                }
                                let self_cull = cull_info[pid];
                                let same_fluid_above = if *has_water_overlay {
                                    let ab_pid = grid.get_block_id(wx, wy + 1, wz) as usize;
                                    (cull_info[ab_pid].flags & CULL_WATER_HOST) != 0
                                } else {
                                    false
                                };
                                let self_fluid_corners = if *is_fluid {
                                    Some(compute_fluid_block_corners(
                                        grid,
                                        &cull_info,
                                        wx,
                                        wy,
                                        wz,
                                        *is_water,
                                    ))
                                } else {
                                    None
                                };
                                let bid = if !*needs_biome {
                                    0
                                } else if let Some(blends) = features.blends.get(&pid) {
                                    blend_at(grid, &colors, gx, gy, gz)
                                        .and_then(|c| blends.binary_search(&c).ok())
                                        .map(|i| colors.len() + i)
                                        .unwrap_or_else(|| grid.get_biome_id(gx, gy, gz))
                                } else {
                                    grid.get_biome_id(gx, gy, gz)
                                };

                                // Use the world strides even at chunk boundaries. A linear
                                // offset alone would wrap a row onto the next one.
                                let neighbor = |dir| {
                                    let idx = match dir {
                                        FaceDir::West if gx > 0 => v_idx - 1,
                                        FaceDir::East if gx + 1 < sx => v_idx + 1,
                                        FaceDir::North if gz > 0 => v_idx - sx,
                                        FaceDir::South if gz + 1 < sz => v_idx + sx,
                                        FaceDir::Down if gy > 0 => v_idx - sx * sz,
                                        FaceDir::Up if gy + 1 < sy => v_idx + sx * sz,
                                        _ => return cull_info[grid.air_id as usize],
                                    };
                                    cull_info[grid.blocks[idx] as usize]
                                };

                                for bf in faces {
                                    if bf.is_water_overlay && is_native_water {
                                        continue;
                                    }
                                    stats.potential_faces += 1;
                                    if wy == c.min_y && bf.world_dir == FaceDir::Down
                                        && bf.corners_mc.iter().all(|p| p[1].abs() < 1e-5)
                                    {
                                        stats.culled_internal_faces += 1;
                                        continue;
                                    }
                                    let dir_offset = |dir: FaceDir| -> (i32, i32, i32) {
                                        match dir {
                                            FaceDir::West => (-1, 0, 0),
                                            FaceDir::East => (1, 0, 0),
                                            FaceDir::North => (0, 0, -1),
                                            FaceDir::South => (0, 0, 1),
                                            FaceDir::Down => (0, -1, 0),
                                            FaceDir::Up => (0, 1, 0),
                                        }
                                    };
                                    let adjacent = bf.cull_dir.map(neighbor);
                                    let mut adj_cull_for_snow: Option<PaletteCullInfo> = None;
                                    if let (Some(cull_dir), Some(nb_cull)) = (bf.cull_dir, adjacent) {
                                        let (dx, dy, dz) = dir_offset(cull_dir);
                                        let nx = wx + dx;
                                        let ny = wy + dy;
                                        let nz = wz + dz;
                                        let nb_covered_by_snapshot = has_snap_bits
                                            && snapshot.is_some_and(|s| s.is_covered_block(nx, ny, nz));
                                        let is_chunk_boundary = (gx as i32 + dx) < x0 as i32
                                            || (gx as i32 + dx) >= x1 as i32
                                            || (gz as i32 + dz) < z0 as i32
                                            || (gz as i32 + dz) >= z1 as i32;
                                        if bf.is_water_overlay {
                                            if mesh_opts.cull_hidden_faces
                                                && !nb_covered_by_snapshot
                                                && (nb_cull.flags & CULL_AIR) == 0
                                                && (nb_cull.flags & (CULL_WATER_HOST | CULL_OCCLUDER)) != 0
                                            {
                                                stats.culled_internal_faces += 1;
                                                if is_chunk_boundary {
                                                    stats.culled_chunk_boundary_faces += 1;
                                                }
                                                continue;
                                            }
                                        } else if mesh_opts.cull_hidden_faces
                                            && !nb_covered_by_snapshot
                                            && should_cull_pid(
                                                self_cull,
                                                nb_cull,
                                                cull_dir,
                                                mesh_opts.optimize_grass_snow && !*is_fluid,
                                            )
                                        {
                                            stats.culled_internal_faces += 1;
                                            if is_chunk_boundary {
                                                stats.culled_chunk_boundary_faces += 1;
                                            }
                                            if ((self_cull.flags | nb_cull.flags) & CULL_SNOW) != 0 {
                                                stats.culled_snow_faces += 1;
                                            }
                                            continue;
                                        }
                                        if has_reachable_bits && !nb_covered_by_snapshot {
                                            if let Some(n_idx) = grid.index(nx, ny, nz) {
                                                if !palette_occluder[grid.blocks[n_idx] as usize]
                                                    && ((reachable_bits[n_idx >> 6] >> (n_idx & 63)) & 1) == 0
                                                {
                                                    stats.culled_internal_faces += 1;
                                                    stats.culled_sealed_cavity_faces += 1;
                                                    continue;
                                                }
                                            }
                                        }
                                        adj_cull_for_snow = Some(nb_cull);
                                    }
                                    if mesh_opts.cull_hidden_faces {
                                        if let Some(rect) = bf.contact {
                                            let (dx, dy, dz) = dir_offset(bf.world_dir);
                                            let nb_covered_by_snapshot = has_snap_bits
                                                && snapshot.is_some_and(|s| s.is_covered_block(wx + dx, wy + dy, wz + dz));
                                            if !nb_covered_by_snapshot {
                                                let nb = adjacent.filter(|_| bf.cull_dir == Some(bf.world_dir))
                                                    .unwrap_or_else(|| neighbor(bf.world_dir));
                                                if contacts[nb.pid as usize].iter().any(|&(dir, cover)| {
                                                    dir == bf.world_dir && cover.covers(rect)
                                                }) {
                                                    stats.culled_internal_faces += 1;
                                                    continue;
                                                }
                                            }
                                        }
                                    }
                                    let bf_biome = &bf.per_biome[bid.min(bf.per_biome.len() - 1)];
                                    let mut uvs = bf_biome.uvs;
                                    let mut norm_src = bf.norm_src;
                                    let mut material = bf_biome.mat_name.clone();
                                    let mut flip_diag = false;
                                    let mut corners = if let Some(sc) = self_fluid_corners {
                                        let mut mc = bf.corners_mc;
                                        match bf.world_dir {
                                            FaceDir::Up => {
                                                for pm in &mut mc {
                                                    pm[1] = fluid_corner_at(sc, pm[0], pm[2]);
                                                }
                                                let dh_dx = ((sc[1] - sc[0]) + (sc[2] - sc[3])) * 0.5;
                                                let dh_dz = ((sc[3] - sc[0]) + (sc[2] - sc[1])) * 0.5;
                                                let n_len = (dh_dx * dh_dx + dh_dz * dh_dz + 1.0).sqrt();
                                                norm_src = [-dh_dx / n_len, dh_dz / n_len, 1.0 / n_len];

                                                let d02 = (mc[0][1] - mc[2][1]).abs();
                                                let d13 = (mc[1][1] - mc[3][1]).abs();
                                                flip_diag = d02 > d13;

                                                if *is_water {
                                                    let flow = compute_water_flow_vector_with_corners(
                                                        grid,
                                                        &cull_info,
                                                        wx,
                                                        wy,
                                                        wz,
                                                        sc,
                                                    );
                                                    let dfx = flow[0];
                                                    let dfz = flow[2];
                                                    if dfx * dfx + dfz * dfz < 1e-6 {
                                                        if !*has_water_overlay
                                                            && sc.iter().all(|&h| (h - (8.0 / 9.0)).abs() < 1e-4)
                                                        {
                                                            flat_water_mask[(gz - z0) * cw + (gx - x0)] = true;
                                                            has_flat_water_in_layer = true;
                                                            continue;
                                                        }
                                                        material = Cow::Borrowed("mc_water_still");
                                                        for i in 0..4 {
                                                            uvs[i][0] = mc[i][0];
                                                            uvs[i][1] = 1.0 - mc[i][2];
                                                        }
                                                    } else {
                                                        material = Cow::Borrowed("mc_water_flow");
                                                        let cu = ((wx as f32 + 0.5) * (-dfz) + (wz as f32 + 0.5) * dfx).floor();
                                                        let cv = (-((wx as f32 + 0.5) * dfx + (wz as f32 + 0.5) * dfz)).floor();
                                                        for i in 0..4 {
                                                            let gx_w = wx as f32 + mc[i][0];
                                                            let gz_w = wz as f32 + mc[i][2];
                                                            uvs[i][0] = (gx_w * (-dfz) + gz_w * dfx) - cu;
                                                            uvs[i][1] = -(gx_w * dfx + gz_w * dfz) - cv;
                                                        }
                                                    }
                                                }
                                            }
                                            FaceDir::North
                                            | FaceDir::South
                                            | FaceDir::East
                                            | FaceDir::West => {
                                                let [dx, _, dz] = bf.world_dir.offset();
                                                let nb_cull = adjacent
                                                    .filter(|_| bf.cull_dir == Some(bf.world_dir))
                                                    .unwrap_or_else(|| neighbor(bf.world_dir));
                                                let same_pure = if *is_water { CULL_WATER } else { CULL_LAVA };
                                                let nei_corners: Option<[f32; 4]> =
                                                    if (nb_cull.flags & same_pure) != 0 {
                                                        // Exposed neighbors sample the same two world-space
                                                        // corners. A covered neighbor can only be higher.
                                                        // Only a full-height column can expose a step wall.
                                                        if sc != [1.0; 4] {
                                                            continue;
                                                        }
                                                        Some(compute_fluid_block_corners(
                                                            grid,
                                                            &cull_info,
                                                            wx + dx,
                                                            wy,
                                                            wz + dz,
                                                            *is_water,
                                                        ))
                                                    } else if *is_water
                                                        && (nb_cull.flags & CULL_WATER_HOST) != 0
                                                    {
                                                        Some([14.2 / 16.0; 4])
                                                    } else {
                                                        None
                                                    };

                                                if let Some(nc) = nei_corners {
                                                    let (sa, sb, na, nb) = match bf.world_dir {
                                                        FaceDir::North => (sc[0], sc[1], nc[3], nc[2]),
                                                        FaceDir::South => (sc[3], sc[2], nc[0], nc[1]),
                                                        FaceDir::East => (sc[1], sc[2], nc[0], nc[3]),
                                                        FaceDir::West => (sc[0], sc[3], nc[1], nc[2]),
                                                        _ => unreachable!(),
                                                    };
                                                    if sa <= na + 1e-4 && sb <= nb + 1e-4 {
                                                        continue;
                                                    }
                                                }

                                                for pm in &mut mc {
                                                    let h_self = fluid_corner_at(sc, pm[0], pm[2]);
                                                    let h_bot = if let Some(nc) = nei_corners {
                                                        let h_nei = fluid_corner_at(
                                                            nc,
                                                            pm[0] - dx as f32,
                                                            pm[2] - dz as f32,
                                                        );
                                                        h_nei.min(h_self)
                                                    } else {
                                                        0.0
                                                    };
                                                    if pm[1] > 0.01 {
                                                        pm[1] = h_self;
                                                    } else {
                                                        pm[1] = h_bot;
                                                    }
                                                }

                                                let span_a = mc[3][1] - mc[0][1];
                                                let span_b = mc[2][1] - mc[1][1];
                                                if span_a <= 1e-4 && span_b <= 1e-4 {
                                                    continue;
                                                }
                                                let y_top_max = mc[2][1].max(mc[3][1]);
                                                let y_bot_min = mc[0][1].min(mc[1][1]);
                                                if y_top_max - y_bot_min <= 1e-4 {
                                                    continue;
                                                }
                                                if *is_water {
                                                    material = Cow::Borrowed("mc_water_flow");
                                                }
                                                if !matches!(
                                                    material.as_ref(),
                                                    "terrain_opaque"
                                                        | "terrain_cutout"
                                                        | "terrain_cutout_cull"
                                                        | "terrain_translucent"
                                                ) {
                                                    for i in 0..4 {
                                                        uvs[i][1] = mc[i][1].clamp(0.0, 1.0);
                                                    }
                                                }
                                            }
                                            FaceDir::Down => {
                                                if *is_water {
                                                    material = Cow::Borrowed("mc_water_still");
                                                }
                                            }
                                        }
                                        mc
                                    } else if same_fluid_above {
                                        *bf.corners_mc_full_top.as_ref().unwrap_or(&bf.corners_mc)
                                    } else {
                                        bf.corners_mc
                                    };
                                    // Snow layer partial side clipping against shorter neighboring snow layers or bottom slabs
                                    if mesh_opts.optimize_grass_snow
                                        && (self_cull.flags & CULL_SNOW) != 0
                                        && !matches!(bf.world_dir, FaceDir::Up | FaceDir::Down)
                                    {
                                        if let Some(nb_cull) = adj_cull_for_snow {
                                            let clip_y = if (nb_cull.flags & CULL_SNOW) != 0
                                                && nb_cull.snow_layers > 0
                                                && nb_cull.snow_layers < self_cull.snow_layers
                                            {
                                                Some(nb_cull.snow_layers as f32 * 2.0 / 16.0)
                                            } else if (nb_cull.flags & CULL_BOTTOM_SLAB) != 0 {
                                                Some(0.5)
                                            } else {
                                                None
                                            };
                                            if let Some(y_clip) = clip_y {
                                                let y_self = self_cull.snow_layers.max(1) as f32 * 2.0 / 16.0;
                                                if y_clip >= y_self - 1e-4 {
                                                    stats.culled_internal_faces += 1;
                                                    stats.culled_snow_faces += 1;
                                                    continue;
                                                }
                                                let t = (y_clip / y_self).clamp(0.0, 1.0);
                                                let v_top = uvs[2][1];
                                                let v_bot = uvs[0][1];
                                                let v_new = v_bot + (v_top - v_bot) * t;
                                                corners[0][1] = y_clip;
                                                corners[1][1] = y_clip;
                                                uvs[0][1] = v_new;
                                                uvs[1][1] = v_new;
                                                stats.culled_snow_faces += 1;
                                            }
                                        }
                                    }
                                    if bf_biome.is_cutout {
                                        has_cutout = true;
                                    }
                                    let mut pts_src = [[0.0f32; 3]; 4];
                                    let wxf = wx as f64;
                                    let wyf = wy as f64;
                                    let wzf = wz as f64;
                                    for (i, &pm) in corners.iter().enumerate() {
                                        let sx_p = ((wxf + pm[0] as f64 - ox) * scale) as f32;
                                        let sy_p = (-(wzf + pm[2] as f64 - oz) * scale) as f32;
                                        let sz_p = ((wyf + pm[1] as f64 - oy) * scale) as f32;
                                        let p_s = [sx_p, sy_p, sz_p];
                                        expand_bounds(&mut bmin, &mut bmax, p_s);
                                        pts_src[i] = p_s;
                                    }

                                    if shade[pid] && material == "terrain_opaque" && bf.cull_dir == Some(bf.world_dir) {
                                        let shadow = face_ao(bf.world_dir, |[dx,dy,dz]| {
                                            let (x,y,z) = (gx.wrapping_add_signed(dx as isize), gy.wrapping_add_signed(dy as isize), gz.wrapping_add_signed(dz as isize));
                                            x < sx && y < sy && z < sz && palette_occluder[grid.blocks[(y * sz + z) * sx + x] as usize]
                                        });
                                        if let Some(name) = shadow {
                                            material = Cow::Borrowed(name);
                                        }
                                    }
                                    let (i0, i1, i2, j0, j1, j2) = if flip_diag {
                                        (0, 1, 3, 1, 2, 3)
                                    } else {
                                        (0, 1, 2, 0, 2, 3)
                                    };
                                    let tri1 = MeshTri {
                                        material: material.clone(),
                                        pos: [pts_src[i0], pts_src[i1], pts_src[i2]],
                                        norm: [norm_src; 3],
                                        uv: [uvs[i0], uvs[i1], uvs[i2]],
                                    };
                                    let tri2 = MeshTri {
                                        material,
                                        pos: [pts_src[j0], pts_src[j1], pts_src[j2]],
                                        norm: [norm_src; 3],
                                        uv: [uvs[j0], uvs[j1], uvs[j2]],
                                    };
                                    if bf_biome.is_translucent {
                                        stats.translucent_tris += 2;
                                        translucent_tris.push(tri1);
                                        translucent_tris.push(tri2);
                                    } else if palette_is_foliage[pid] {
                                        stats.foliage_tris += 2;
                                        foliage_tris.push(tri1);
                                        foliage_tris.push(tri2);
                                    } else {
                                        if bf_biome.is_cutout {
                                            stats.cutout_tris += 2;
                                        } else {
                                            stats.opaque_tris += 2;
                                        }
                                        solid_tris.push(tri1);
                                        solid_tris.push(tri2);
                                    }
                                }
                            }
                            BakedModel::Obj(tris) => {
                                for ot in tris {
                                    let uv_rect = atlas.get_or_default(&TexRequestKey {
                                        tex_ref: ot.texture.clone(),
                                        tint_rgb: None,
                                    });
                                    let mat = Cow::Borrowed(uv_rect.bucket.material_name());
                                    if matches!(
                                        uv_rect.bucket,
                                        RenderBucket::TerrainCutout
                                            | RenderBucket::TerrainCutoutCull
                                            | RenderBucket::TerrainLeaves
                                    ) {
                                        has_cutout = true;
                                    }
                                    let p0 = mc_point_to_source(
                                        [
                                            wx as f64 + ot.positions[0][0] as f64,
                                            wy as f64 + ot.positions[0][1] as f64,
                                            wz as f64 + ot.positions[0][2] as f64,
                                        ],
                                        origin_mc,
                                        scale,
                                    );
                                    let p1 = mc_point_to_source(
                                        [
                                            wx as f64 + ot.positions[1][0] as f64,
                                            wy as f64 + ot.positions[1][1] as f64,
                                            wz as f64 + ot.positions[1][2] as f64,
                                        ],
                                        origin_mc,
                                        scale,
                                    );
                                    let p2 = mc_point_to_source(
                                        [
                                            wx as f64 + ot.positions[2][0] as f64,
                                            wy as f64 + ot.positions[2][1] as f64,
                                            wz as f64 + ot.positions[2][2] as f64,
                                        ],
                                        origin_mc,
                                        scale,
                                    );
                                    expand_bounds(&mut bmin, &mut bmax, p0);
                                    expand_bounds(&mut bmin, &mut bmax, p1);
                                    expand_bounds(&mut bmin, &mut bmax, p2);
                                    let tri = MeshTri {
                                        material: mat,
                                        pos: [p0, p1, p2],
                                        norm: [
                                            mc_normal_to_source(ot.normals[0]),
                                            mc_normal_to_source(ot.normals[1]),
                                            mc_normal_to_source(ot.normals[2]),
                                        ],
                                        uv: [
                                            uv_rect.map_uv(wrap_obj_uv(ot.uvs[0][0]), 1.0 - wrap_obj_uv(ot.uvs[0][1])),
                                            uv_rect.map_uv(wrap_obj_uv(ot.uvs[1][0]), 1.0 - wrap_obj_uv(ot.uvs[1][1])),
                                            uv_rect.map_uv(wrap_obj_uv(ot.uvs[2][0]), 1.0 - wrap_obj_uv(ot.uvs[2][1])),
                                        ],
                                    };
                                    if uv_rect.bucket == RenderBucket::TerrainTranslucent {
                                        translucent_tris.push(tri);
                                    } else {
                                        solid_tris.push(tri);
                                    }
                                }
                            }
                            BakedModel::Empty => {}
                        }
                    }
                }
                if has_flat_water_in_layer {
                    let wy_top = wy as f64 + (8.0 / 9.0);
                    let norm_up = [0.0f32, 0.0f32, 1.0f32];
                    for lz in 0..cd {
                        let mut lx = 0usize;
                        while lx < cw {
                            if !flat_water_mask[lz * cw + lx] {
                                lx += 1;
                                continue;
                            }
                            let mut w = 1usize;
                            while lx + w < cw && flat_water_mask[lz * cw + (lx + w)] {
                                w += 1;
                            }
                            let mut d = 1usize;
                            'outer_d: while lz + d < cd {
                                for dx in 0..w {
                                    if !flat_water_mask[(lz + d) * cw + (lx + dx)] {
                                        break 'outer_d;
                                    }
                                }
                                d += 1;
                            }
                            for dz in 0..d {
                                for dx in 0..w {
                                    flat_water_mask[(lz + dz) * cw + (lx + dx)] = false;
                                }
                            }
                            let wx0 = (c.min_x + (x0 + lx) as i32) as f64;
                            let wx1 = wx0 + w as f64;
                            let wz0 = (c.min_z + (z0 + lz) as i32) as f64;
                            let wz1 = wz0 + d as f64;
                            let p0 = [
                                ((wx0 - ox) * scale) as f32,
                                (-(wz1 - oz) * scale) as f32,
                                ((wy_top - oy) * scale) as f32,
                            ];
                            let p1 = [
                                ((wx1 - ox) * scale) as f32,
                                (-(wz1 - oz) * scale) as f32,
                                ((wy_top - oy) * scale) as f32,
                            ];
                            let p2 = [
                                ((wx1 - ox) * scale) as f32,
                                (-(wz0 - oz) * scale) as f32,
                                ((wy_top - oy) * scale) as f32,
                            ];
                            let p3 = [
                                ((wx0 - ox) * scale) as f32,
                                (-(wz0 - oz) * scale) as f32,
                                ((wy_top - oy) * scale) as f32,
                            ];
                            expand_bounds(&mut bmin, &mut bmax, p0);
                            expand_bounds(&mut bmin, &mut bmax, p1);
                            expand_bounds(&mut bmin, &mut bmax, p2);
                            expand_bounds(&mut bmin, &mut bmax, p3);
                            let wf = w as f32;
                            let df = d as f32;
                            let uv0 = [0.0f32, 0.0f32];
                            let uv1 = [wf, 0.0f32];
                            let uv2 = [wf, df];
                            let uv3 = [0.0f32, df];
                            stats.translucent_tris += 2;
                            translucent_tris.push(MeshTri {
                                material: Cow::Borrowed("mc_water_still"),
                                pos: [p0, p1, p2],
                                norm: [norm_up; 3],
                                uv: [uv0, uv1, uv2],
                            });
                            translucent_tris.push(MeshTri {
                                material: Cow::Borrowed("mc_water_still"),
                                pos: [p0, p2, p3],
                                norm: [norm_up; 3],
                                uv: [uv0, uv2, uv3],
                            });
                            lx += w;
                        }
                    }
                }
            }

            if solid_tris.is_empty() && foliage_tris.is_empty() && translucent_tris.is_empty() {
                return None;
            }
            if !bmin[0].is_finite() {
                bmin = origin_source;
                bmax = origin_source;
            }
            let chunk_name = if ncy > 1 {
                format!("chunk_{}_{}_{}", cx_i, cy_i, cz_i)
            } else {
                format!("chunk_{}_{}", cx_i, cz_i)
            };
            let cm = ChunkMesh {
                cx: cx_i,
                cy: cy_i,
                cz: cz_i,
                name: chunk_name,
                origin_source,
                bounds_min: bmin,
                bounds_max: bmax,
                solid_tris,
                foliage_tris,
                translucent_tris,
                has_cutout,
                stats,
            };
            Some(emit_chunk(cm))
        })
        .collect::<Result<Vec<T>, String>>()
}

fn expand_bounds(bmin: &mut [f64; 3], bmax: &mut [f64; 3], p: [f32; 3]) {
    for i in 0..3 {
        bmin[i] = bmin[i].min(p[i] as f64);
        bmax[i] = bmax[i].max(p[i] as f64);
    }
}

#[inline]
fn face_dir_opposite(d: FaceDir) -> FaceDir {
    match d {
        FaceDir::Up => FaceDir::Down,
        FaceDir::Down => FaceDir::Up,
        FaceDir::North => FaceDir::South,
        FaceDir::South => FaceDir::North,
        FaceDir::East => FaceDir::West,
        FaceDir::West => FaceDir::East,
    }
}

fn is_full_face_rect(dir: FaceDir, from: [f32; 3], to: [f32; 3]) -> bool {
    let near = |a: f32, b: f32| (a - b).abs() < 0.01;
    match dir {
        FaceDir::Up => near(to[1], 16.0) && near(from[0], 0.0) && near(to[0], 16.0) && near(from[2], 0.0) && near(to[2], 16.0),
        FaceDir::Down => near(from[1], 0.0) && near(from[0], 0.0) && near(to[0], 16.0) && near(from[2], 0.0) && near(to[2], 16.0),
        FaceDir::North => near(from[2], 0.0) && near(from[0], 0.0) && near(to[0], 16.0) && near(from[1], 0.0) && near(to[1], 16.0),
        FaceDir::South => near(to[2], 16.0) && near(from[0], 0.0) && near(to[0], 16.0) && near(from[1], 0.0) && near(to[1], 16.0),
        FaceDir::East => near(to[0], 16.0) && near(from[1], 0.0) && near(to[1], 16.0) && near(from[2], 0.0) && near(to[2], 16.0),
        FaceDir::West => near(from[0], 0.0) && near(from[1], 0.0) && near(to[1], 16.0) && near(from[2], 0.0) && near(to[2], 16.0),
    }
}

fn default_face_uv(dir: FaceDir, from: [f32; 3], to: [f32; 3]) -> [f32; 4] {
    match dir {
        FaceDir::Up => [from[0], from[2], to[0], to[2]],
        FaceDir::Down => [from[0], 16.0 - to[2], to[0], 16.0 - from[2]],
        FaceDir::North => [16.0 - to[0], 16.0 - to[1], 16.0 - from[0], 16.0 - from[1]],
        FaceDir::South => [from[0], 16.0 - to[1], to[0], 16.0 - from[1]],
        FaceDir::East => [16.0 - to[2], 16.0 - to[1], 16.0 - from[2], 16.0 - from[1]],
        FaceDir::West => [from[2], 16.0 - to[1], to[2], 16.0 - from[1]],
    }
}

fn rotate_element_point(p: [f32; 3], origin_px: [f32; 3], axis: char, angle_deg: f32, rescale: bool) -> [f32; 3] {
    let o = [origin_px[0] / 16.0, origin_px[1] / 16.0, origin_px[2] / 16.0];
    let rad = angle_deg.to_radians();
    let (s, c) = rad.sin_cos();
    let mut dx = p[0] - o[0];
    let mut dy = p[1] - o[1];
    let mut dz = p[2] - o[2];
    match axis {
        'x' => {
            let ny = dy * c - dz * s;
            let nz = dy * s + dz * c;
            dy = ny;
            dz = nz;
            if rescale {
                let k = 1.0 / c.abs().max(s.abs()).max(1e-6);
                dy *= k;
                dz *= k;
            }
        }
        'z' => {
            let nx = dx * c - dy * s;
            let ny = dx * s + dy * c;
            dx = nx;
            dy = ny;
            if rescale {
                let k = 1.0 / c.abs().max(s.abs()).max(1e-6);
                dx *= k;
                dy *= k;
            }
        }
        _ => {
            let nx = dx * c + dz * s;
            let nz = -dx * s + dz * c;
            dx = nx;
            dz = nz;
            if rescale {
                let k = 1.0 / c.abs().max(s.abs()).max(1e-6);
                dx *= k;
                dz *= k;
            }
        }
    }
    [o[0] + dx, o[1] + dy, o[2] + dz]
}

fn apply_blockstate_rot(p: [f32; 3], rot_x: i32, rot_y: i32, rot_z: i32) -> [f32; 3] {
    let mut x = p[0] - 0.5;
    let mut y = p[1] - 0.5;
    let mut z = p[2] - 0.5;
    let rx_steps = rot_x.rem_euclid(360) / 90;
    for _ in 0..rx_steps {
        let ny = z;
        let nz = -y;
        y = ny;
        z = nz;
    }
    let ry_steps = rot_y.rem_euclid(360) / 90;
    for _ in 0..ry_steps {
        let nx = -z;
        let nz = x;
        x = nx;
        z = nz;
    }
    let rz_steps = rot_z.rem_euclid(360) / 90;
    for _ in 0..rz_steps {
        let nx = y;
        let ny = -x;
        x = nx;
        y = ny;
    }
    [x + 0.5, y + 0.5, z + 0.5]
}

fn compute_quad_normal(a: [f32; 3], b: [f32; 3], c: [f32; 3]) -> [f32; 3] {
    let u = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
    let v = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
    let nx = u[1] * v[2] - u[2] * v[1];
    let ny = u[2] * v[0] - u[0] * v[2];
    let nz = u[0] * v[1] - u[1] * v[0];
    let len = (nx * nx + ny * ny + nz * nz).sqrt().max(1e-6);
    [nx / len, ny / len, nz / len]
}

#[inline]
fn sign_orientation(bs: &BlockState) -> (bool, f32) {
    let sname = bs.short_name();
    let is_wall = sname.contains("wall_sign") || sname.contains("wall_hanging_sign");
    let yaw_deg: f32 = if is_wall {
        match bs.prop("facing").unwrap_or("north") {
            "south" => 0.0,
            "west" => 90.0,
            "north" => 180.0,
            _ => 270.0, // east
        }
    } else {
        let rot: f32 = bs.prop("rotation").and_then(|v| v.parse().ok()).unwrap_or(0.0);
        rot * 22.5
    };
    (is_wall, yaw_deg)
}

#[inline]
fn rotate_sign_local_xz(px: f64, pz: f64, yaw_deg: f64) -> (f64, f64) {
    let rad = yaw_deg.to_radians();
    let (s, c) = rad.sin_cos();
    let dx = px - 0.5;
    let dz = pz - 0.5;
    (dx * c - dz * s + 0.5, dx * s + dz * c + 0.5)
}

/// Builds parkour activation zones and safe respawn anchors from `[mcgm checkpoint]` /
/// `[mcgm finish]` front-side signs using the map's MC -> Source coordinate transform.
pub fn extract_parkour_markers(
    grid: &VoxelGrid,
    origin_mc: [f64; 3],
    scale: f64,
) -> Vec<ParkourMarker> {
    let mut keys: Vec<(i32, i32, i32)> = grid.signs.keys().copied().collect();
    keys.sort();

    let mut markers = Vec::new();
    for (wx, wy, wz) in keys {
        let Some(sign) = grid.signs.get(&(wx, wy, wz)) else {
            continue;
        };
        let Some(parsed) = crate::anvil::parse_parkour_sign(sign) else {
            continue;
        };

        let bs = grid.get_block(wx, wy, wz);
        let (is_wall, yaw_deg) = sign_orientation(bs);
        let yaw_f64 = yaw_deg as f64;
        let rad = yaw_f64.to_radians();
        let fx_src = -rad.sin();
        let fy_src = -rad.cos();
        let src_yaw = fy_src.atan2(fx_src).to_degrees();

        let (px0, px1, py0, py1, pz0, pz1, anchor_x, anchor_y, anchor_z) = if is_wall {
            (-0.15, 1.15, -0.85, 1.35, 0.08, 1.45, 0.5, 0.0, 0.75)
        } else {
            (-0.25, 1.25, -0.85, 1.35, -0.15, 1.35, 0.5, 0.0, 0.5)
        };

        let mut zmin = [f64::INFINITY; 3];
        let mut zmax = [f64::NEG_INFINITY; 3];
        for px in [px0, px1] {
            for pz in [pz0, pz1] {
                let (rx, rz) = rotate_sign_local_xz(px, pz, yaw_f64);
                for py in [py0, py1] {
                    let pt = mc_point_to_source(
                        [wx as f64 + rx, wy as f64 + py, wz as f64 + rz],
                        origin_mc,
                        scale,
                    );
                    zmin[0] = zmin[0].min(pt[0] as f64);
                    zmin[1] = zmin[1].min(pt[1] as f64);
                    zmin[2] = zmin[2].min(pt[2] as f64);
                    zmax[0] = zmax[0].max(pt[0] as f64);
                    zmax[1] = zmax[1].max(pt[1] as f64);
                    zmax[2] = zmax[2].max(pt[2] as f64);
                }
            }
        }

        let (arx, arz) = rotate_sign_local_xz(anchor_x, anchor_z, yaw_f64);
        let anchor_src = mc_point_to_source(
            [wx as f64 + arx, wy as f64 + anchor_y, wz as f64 + arz],
            origin_mc,
            scale,
        );

        markers.push(ParkourMarker {
            id: format!("{}_{}_{}_{}", parsed.kind.as_str(), wx, wy, wz),
            kind: parsed.kind,
            name: parsed.name,
            mc_pos: [wx, wy, wz],
            is_wall,
            zone_min: zmin,
            zone_max: zmax,
            anchor_pos: [
                anchor_src[0] as f64,
                anchor_src[1] as f64,
                anchor_src[2] as f64,
            ],
            forward_dir: [fx_src, fy_src],
            yaw: src_yaw,
        });
    }
    markers
}

#[allow(clippy::too_many_arguments)]
fn emit_sign_geometry(
    bs: &BlockState,
    wx: i32,
    wy: i32,
    wz: i32,
    sign_atlas: &SignAtlas,
    _atlas: &TextureAtlas,
    origin_mc: [f64; 3],
    scale: f64,
    solid_tris: &mut Vec<MeshTri>,
    bmin: &mut [f64; 3],
    bmax: &mut [f64; 3],
) {
    let (is_wall, yaw_deg) = sign_orientation(bs);
    let sname = bs.short_name();
    let is_hanging = sname.contains("hanging_sign");
    let is_wall_hanging = sname.contains("wall_hanging_sign");
    let key_front = format!("{},{},{},front", wx, wy, wz);
    let key_back = format!("{},{},{},back", wx, wy, wz);

    let (x0, x1, y0, y1, z_center) = if is_hanging {
        (0.0625f32, 0.9375f32, 0.0f32, 0.625f32, 0.50f32)
    } else if is_wall {
        (0.02f32, 0.98f32, 0.28f32, 0.78f32, 0.04f32)
    } else {
        (0.02f32, 0.98f32, 0.56f32, 1.06f32, 0.50f32)
    };
    let z_front = z_center + 0.035;
    let z_back = z_center - 0.035;

    let rot_y_pt = |px: f32, py: f32, pz: f32| -> [f32; 3] {
        let rad = yaw_deg.to_radians();
        let (s, c) = rad.sin_cos();
        let dx = px - 0.5;
        let dz = pz - 0.5;
        let rx = dx * c - dz * s + 0.5;
        let rz = dx * s + dz * c + 0.5;
        mc_point_to_source(
            [wx as f64 + rx as f64, wy as f64 + py as f64, wz as f64 + rz as f64],
            origin_mc,
            scale,
        )
    };

    let push_quad = |pts: [[f32; 3]; 4], uvs: [[f32; 2]; 4], tris: &mut Vec<MeshTri>, bmin: &mut [f64; 3], bmax: &mut [f64; 3]| {
        for p in &pts {
            expand_bounds(bmin, bmax, *p);
        }
        let n = compute_quad_normal(pts[0], pts[1], pts[2]);
        tris.push(MeshTri {
            material: Cow::Borrowed("sign_atlas"),
            pos: [pts[0], pts[1], pts[2]],
            norm: [n; 3],
            uv: [uvs[0], uvs[1], uvs[2]],
        });
        tris.push(MeshTri {
            material: Cow::Borrowed("sign_atlas"),
            pos: [pts[0], pts[2], pts[3]],
            norm: [n; 3],
            uv: [uvs[0], uvs[2], uvs[3]],
        });
    };

    let base_key = sign_base_key(&bs.name);
    let base_rect = sign_atlas
        .rects
        .get(&base_key)
        .or_else(|| sign_atlas.rects.values().next());
    let base_quad_uvs = if let Some(uvr) = base_rect {
        [
            uvr.map_uv(0.0, 1.0),
            uvr.map_uv(1.0, 1.0),
            uvr.map_uv(1.0, 0.0),
            uvr.map_uv(0.0, 0.0),
        ]
    } else {
        [[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]]
    };
    let edge_uvs = if let Some(uvr) = base_rect {
        [
            uvr.map_uv(0.0, 0.25),
            uvr.map_uv(1.0, 0.25),
            uvr.map_uv(1.0, 0.0),
            uvr.map_uv(0.0, 0.0),
        ]
    } else {
        [[0.0, 0.25], [1.0, 0.25], [1.0, 0.0], [0.0, 0.0]]
    };

    let quad_uvs = |rect_opt: Option<&UvRect>| -> [[f32; 2]; 4] {
        if let Some(uvr) = rect_opt {
            [
                uvr.map_uv(0.0, 1.0),
                uvr.map_uv(1.0, 1.0),
                uvr.map_uv(1.0, 0.0),
                uvr.map_uv(0.0, 0.0),
            ]
        } else {
            base_quad_uvs
        }
    };

    // Closed 6-face sign board
    let f_pts = [
        rot_y_pt(x0, y0, z_front),
        rot_y_pt(x1, y0, z_front),
        rot_y_pt(x1, y1, z_front),
        rot_y_pt(x0, y1, z_front),
    ];
    push_quad(f_pts, quad_uvs(sign_atlas.rects.get(&key_front)), solid_tris, bmin, bmax);

    let b_pts = [
        rot_y_pt(x1, y0, z_back),
        rot_y_pt(x0, y0, z_back),
        rot_y_pt(x0, y1, z_back),
        rot_y_pt(x1, y1, z_back),
    ];
    push_quad(b_pts, quad_uvs(sign_atlas.rects.get(&key_back)), solid_tris, bmin, bmax);

    let top_pts = [
        rot_y_pt(x0, y1, z_front),
        rot_y_pt(x1, y1, z_front),
        rot_y_pt(x1, y1, z_back),
        rot_y_pt(x0, y1, z_back),
    ];
    push_quad(top_pts, edge_uvs, solid_tris, bmin, bmax);

    let bot_pts = [
        rot_y_pt(x0, y0, z_back),
        rot_y_pt(x1, y0, z_back),
        rot_y_pt(x1, y0, z_front),
        rot_y_pt(x0, y0, z_front),
    ];
    push_quad(bot_pts, edge_uvs, solid_tris, bmin, bmax);

    let left_pts = [
        rot_y_pt(x0, y0, z_back),
        rot_y_pt(x0, y0, z_front),
        rot_y_pt(x0, y1, z_front),
        rot_y_pt(x0, y1, z_back),
    ];
    push_quad(left_pts, edge_uvs, solid_tris, bmin, bmax);

    let right_pts = [
        rot_y_pt(x1, y0, z_front),
        rot_y_pt(x1, y0, z_back),
        rot_y_pt(x1, y1, z_back),
        rot_y_pt(x1, y1, z_front),
    ];
    push_quad(right_pts, edge_uvs, solid_tris, bmin, bmax);

    if is_hanging {
        let mut push_box = |bx0: f32, by0: f32, bz0: f32, bx1: f32, by1: f32, bz1: f32| {
            push_quad(
                [rot_y_pt(bx0, by0, bz1), rot_y_pt(bx1, by0, bz1), rot_y_pt(bx1, by1, bz1), rot_y_pt(bx0, by1, bz1)],
                edge_uvs, solid_tris, bmin, bmax,
            );
            push_quad(
                [rot_y_pt(bx1, by0, bz0), rot_y_pt(bx0, by0, bz0), rot_y_pt(bx0, by1, bz0), rot_y_pt(bx1, by1, bz0)],
                edge_uvs, solid_tris, bmin, bmax,
            );
            push_quad(
                [rot_y_pt(bx0, by0, bz0), rot_y_pt(bx0, by0, bz1), rot_y_pt(bx0, by1, bz1), rot_y_pt(bx0, by1, bz0)],
                edge_uvs, solid_tris, bmin, bmax,
            );
            push_quad(
                [rot_y_pt(bx1, by0, bz1), rot_y_pt(bx1, by0, bz0), rot_y_pt(bx1, by1, bz0), rot_y_pt(bx1, by1, bz1)],
                edge_uvs, solid_tris, bmin, bmax,
            );
            push_quad(
                [rot_y_pt(bx0, by1, bz1), rot_y_pt(bx1, by1, bz1), rot_y_pt(bx1, by1, bz0), rot_y_pt(bx0, by1, bz0)],
                edge_uvs, solid_tris, bmin, bmax,
            );
            push_quad(
                [rot_y_pt(bx0, by0, bz0), rot_y_pt(bx1, by0, bz0), rot_y_pt(bx1, by0, bz1), rot_y_pt(bx0, by0, bz1)],
                edge_uvs, solid_tris, bmin, bmax,
            );
        };
        let chain_top = if is_wall_hanging {
            // Horizontal top crossbar for wall hanging signs
            push_box(0.0, 0.875, 0.375, 1.0, 1.0, 0.625);
            0.875f32
        } else {
            1.0f32
        };
        // Two hanging chains connecting the board top up to the ceiling/crossbar
        push_box(0.1875, y1, 0.46875, 0.25, chain_top, 0.53125);
        push_box(0.75, y1, 0.46875, 0.8125, chain_top, 0.53125);
    } else if !is_wall {
        // Closed 4-face standing post
        let p_front = [
            rot_y_pt(0.45, 0.0, 0.55),
            rot_y_pt(0.55, 0.0, 0.55),
            rot_y_pt(0.55, 0.56, 0.55),
            rot_y_pt(0.45, 0.56, 0.55),
        ];
        push_quad(p_front, edge_uvs, solid_tris, bmin, bmax);

        let p_back = [
            rot_y_pt(0.55, 0.0, 0.45),
            rot_y_pt(0.45, 0.0, 0.45),
            rot_y_pt(0.45, 0.56, 0.45),
            rot_y_pt(0.55, 0.56, 0.45),
        ];
        push_quad(p_back, edge_uvs, solid_tris, bmin, bmax);

        let p_left = [
            rot_y_pt(0.45, 0.0, 0.45),
            rot_y_pt(0.45, 0.0, 0.55),
            rot_y_pt(0.45, 0.56, 0.55),
            rot_y_pt(0.45, 0.56, 0.45),
        ];
        push_quad(p_left, edge_uvs, solid_tris, bmin, bmax);

        let p_right = [
            rot_y_pt(0.55, 0.0, 0.55),
            rot_y_pt(0.55, 0.0, 0.45),
            rot_y_pt(0.55, 0.56, 0.45),
            rot_y_pt(0.55, 0.56, 0.55),
        ];
        push_quad(p_right, edge_uvs, solid_tris, bmin, bmax);
    }
}

#[cfg(test)]
mod biome_bake_tests {
    use super::*;
    use crate::anvil::WorldCoords;
    use crate::assets::ModelFace;

    #[test]
    fn biome_face_storage() {
        let names = [
            "stone",
            "spruce_leaves",
            "birch_leaves",
            "oak_leaves",
            "grass_block_top",
        ];
        let mut palette = Vec::new();
        let mut models = Vec::new();
        let mut rects = HashMap::new();
        let biomes: Vec<_> = (0..32)
            .map(|i| format!("test:{}", if i % 2 == 0 { "desert" } else { "plains" }))
            .collect();
        for i in 0..500 {
            let name = names[i % names.len()];
            let texture = format!("minecraft:block/{name}");
            let bs = BlockState::new(format!("minecraft:{name}"), Default::default());
            for (j, biome) in biomes.iter().take(2).enumerate() {
                let key = TexRequestKey {
                    tex_ref: texture.clone(),
                    tint_rgb: crate::atlas::effective_biome_tint(&bs.name, &texture, None, biome),
                };
                rects.entry(key).or_insert(UvRect {
                    bucket: RenderBucket::TerrainOpaque,
                    u_min: j as f32 * 0.5,
                    u_max: (j + 1) as f32 * 0.5,
                    v_top: 1.,
                    v_bot: 0.,
                });
            }
            palette.push(bs);
            let faces = [
                FaceDir::Up,
                FaceDir::Down,
                FaceDir::North,
                FaceDir::South,
                FaceDir::West,
                FaceDir::East,
            ]
            .into_iter()
            .map(|dir| {
                (
                    dir,
                    ModelFace {
                        uv: None,
                        texture: texture.clone(),
                        rotation: 0,
                        tint_index: None,
                        cullface: Some(dir),
                    },
                )
            })
            .collect();
            models.push(ResolvedBlockModel::Elements(vec![ModelElement {
                from: [0.; 3],
                to: [16.; 3],
                rotation: None,
                faces,
                rot_x: 0,
                rot_y: 0,
                rot_z: 0,
                uvlock: false,
            }]));
        }
        let grid = VoxelGrid {
            coords: WorldCoords {
                min_x: 0,
                max_x: 0,
                min_y: 0,
                max_y: 0,
                min_z: 0,
                max_z: 0,
            },
            palette,
            air_id: 0,
            blocks: vec![0],
            biome_palette: biomes,
            biomes: vec![0],
            signs: HashMap::new(),
            player_spawn_mc: None,
        };
        let atlas = TextureAtlas {
            image: image::RgbaImage::new(1, 1),
            width: 1,
            height: 1,
            rects,
            pad: 0,
        };
        let baked = bake_palette_models(
            &ExtractedFeatures::default(),
            &grid,
            &models,
            &[false; 500],
            &atlas,
            &HashMap::new(),
            None,
        );
        let mut count = 0;
        for (i, model) in baked.iter().enumerate() {
            let BakedModel::Faces { faces, .. } = model else {
                panic!()
            };
            assert_eq!(faces.len(), 6);
            for face in faces {
                count += face.per_biome.len();
                let first = &face.per_biome[0];
                let second = &face.per_biome[1.min(face.per_biome.len() - 1)];
                assert_eq!(first.uvs != second.uvs, i % 5 >= 3);
            }
        }
        // Three fixed and two biome-dependent materials per group of five cubes.
        assert_eq!(count, 100 * 6 * (3 + 2 * 32));
    }
}
