use crate::anvil::{BlockState, VoxelGrid};
use crate::assets::split_namespaced;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilterPreset {
    NoVegetation,
    NoWater,
    NoLava,
    NoSnow,
    NoGlass,
    NoBedrock,
    VanillaOnly,
    SelectedModsOnly,
    StructuresOnly,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockReplacement {
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockFilterConfig {
    #[serde(default)]
    pub presets: Vec<FilterPreset>,
    #[serde(default)]
    pub include_ids: Vec<String>,
    #[serde(default)]
    pub exclude_ids: Vec<String>,
    #[serde(default)]
    pub include_namespaces: Vec<String>,
    #[serde(default)]
    pub exclude_namespaces: Vec<String>,
    #[serde(default)]
    pub exclude_categories: Vec<String>,
    #[serde(default)]
    pub exclude_masks: Vec<String>,
    #[serde(default)]
    pub replacements: Vec<BlockReplacement>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FilterApplyStats {
    pub removed_voxels: usize,
    pub replaced_voxels: usize,
    pub removed_states: usize,
    pub replaced_states: usize,
}

impl BlockFilterConfig {
    pub fn is_empty(&self) -> bool {
        self.presets.is_empty()
            && self.include_ids.is_empty()
            && self.exclude_ids.is_empty()
            && self.include_namespaces.is_empty()
            && self.exclude_namespaces.is_empty()
            && self.exclude_categories.is_empty()
            && self.exclude_masks.is_empty()
            && self.replacements.is_empty()
    }
}

/// Parses a block replacement rule in `from -> to` or `from=to` syntax.
pub fn parse_replacement_rule(raw: &str) -> Result<BlockReplacement, String> {
    let (lhs, rhs) = raw
        .split_once("->")
        .or_else(|| raw.split_once('='))
        .ok_or_else(|| format!("Invalid replacement rule '{}': expected 'from -> to'", raw))?;
    let from = normalize_block_id(lhs);
    let to = normalize_block_id(rhs);
    if from.is_empty() || to.is_empty() {
        return Err(format!("Empty block ID in replacement rule '{}'", raw));
    }
    Ok(BlockReplacement { from, to })
}

pub fn normalize_block_id(raw: &str) -> String {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() {
        return s;
    }
    if s.contains(':') {
        s
    } else {
        format!("minecraft:{}", s)
    }
}

/// Wildcard glob matcher supporting `*` (any sequence) and `?` (single char), case-insensitive.
pub fn wildcard_matches(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.trim().to_ascii_lowercase().chars().collect();
    let t: Vec<char> = text.trim().to_ascii_lowercase().chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_pi, mut star_ti) = (None, 0usize);

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            pi += 1;
            star_ti = ti;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

pub fn block_matches_category(bs: &BlockState, category: &str) -> bool {
    let s = bs.short_name();
    match category.trim().to_ascii_lowercase().as_str() {
        "vegetation" | "plants" | "foliage" => {
            s.contains("leaves")
                || s.contains("sapling")
                || s.contains("flower")
                || s.contains("tulip")
                || s.contains("orchid")
                || s.contains("poppy")
                || s.contains("dandelion")
                || s.contains("fern")
                || s.contains("bush")
                || s.contains("vine")
                || s.contains("seagrass")
                || s.contains("kelp")
                || s.contains("mushroom")
                || s.contains("bamboo")
                || s.contains("sugar_cane")
                || s.contains("lily_pad")
                || s.contains("cactus")
                || s.contains("azalea")
                || s.contains("moss")
                || s == "grass"
                || s == "short_grass"
                || s == "tall_grass"
                || s == "dead_bush"
                || s == "leaf_litter"
        }
        "water" => bs.is_water_tag || s == "water" || s == "flowing_water" || s == "bubble_column",
        "lava" => s == "lava" || s == "flowing_lava",
        "snow" => s == "snow" || s == "snow_layer" || s == "snow_block" || s == "powder_snow",
        "glass" => s.contains("glass"),
        "bedrock" => s == "bedrock",
        "natural_terrain" | "terrain" => {
            matches!(
                s,
                "stone"
                    | "deepslate"
                    | "granite"
                    | "diorite"
                    | "andesite"
                    | "tuff"
                    | "calcite"
                    | "dirt"
                    | "coarse_dirt"
                    | "rooted_dirt"
                    | "grass_block"
                    | "podzol"
                    | "mycelium"
                    | "sand"
                    | "red_sand"
                    | "sandstone"
                    | "red_sandstone"
                    | "gravel"
                    | "clay"
                    | "mud"
                    | "bedrock"
                    | "netherrack"
                    | "soul_sand"
                    | "soul_soil"
                    | "basalt"
                    | "end_stone"
                    | "terracotta"
                    | "water"
                    | "lava"
                    | "snow"
                    | "snow_block"
                    | "ice"
                    | "packed_ice"
                    | "blue_ice"
            ) || s.ends_with("_ore")
                || block_matches_category(bs, "vegetation")
        }
        _ => false,
    }
}

fn should_exclude_block(bs: &BlockState, cfg: &BlockFilterConfig) -> bool {
    if bs.is_air {
        return false;
    }
    let full_id = bs.name.to_ascii_lowercase();
    let (ns, short) = split_namespaced(&full_id);

    // Explicit include lists act as whitelist when non-empty
    if !cfg.include_ids.is_empty() {
        let matched = cfg.include_ids.iter().any(|id| {
            let norm = normalize_block_id(id);
            norm == full_id || wildcard_matches(id, &full_id) || wildcard_matches(id, &short)
        });
        if !matched {
            return true;
        }
    }

    // SelectedModsOnly / include_namespaces whitelist
    let has_selected_mods = cfg.presets.contains(&FilterPreset::SelectedModsOnly);
    if !cfg.include_namespaces.is_empty() || has_selected_mods {
        let allowed = cfg
            .include_namespaces
            .iter()
            .any(|n| n.trim().eq_ignore_ascii_case(&ns));
        if !allowed {
            return true;
        }
    }

    // Presets
    for &preset in &cfg.presets {
        let hit = match preset {
            FilterPreset::NoVegetation => block_matches_category(bs, "vegetation"),
            FilterPreset::NoWater => block_matches_category(bs, "water"),
            FilterPreset::NoLava => block_matches_category(bs, "lava"),
            FilterPreset::NoSnow => block_matches_category(bs, "snow"),
            FilterPreset::NoGlass => block_matches_category(bs, "glass"),
            FilterPreset::NoBedrock => block_matches_category(bs, "bedrock"),
            FilterPreset::VanillaOnly => ns != "minecraft",
            FilterPreset::SelectedModsOnly => false,
            FilterPreset::StructuresOnly => block_matches_category(bs, "natural_terrain"),
        };
        if hit {
            return true;
        }
    }

    // Exclude namespaces
    if cfg
        .exclude_namespaces
        .iter()
        .any(|n| n.trim().eq_ignore_ascii_case(&ns))
    {
        return true;
    }

    // Exclude categories
    if cfg
        .exclude_categories
        .iter()
        .any(|cat| block_matches_category(bs, cat))
    {
        return true;
    }

    // Exclude exact IDs
    if cfg
        .exclude_ids
        .iter()
        .any(|id| normalize_block_id(id) == full_id)
    {
        return true;
    }

    // Exclude wildcard masks
    if cfg
        .exclude_masks
        .iter()
        .any(|m| !m.trim().is_empty() && (wildcard_matches(m, &full_id) || wildcard_matches(m, &short)))
    {
        return true;
    }

    false
}

/// Applies block filtering and block replacement rules directly on `VoxelGrid`
/// before meshing, collision, lighting, and atlas generation so every downstream
/// stage automatically recomputes exposed faces, AO, lighting, and collisions.
pub fn apply_block_filters(grid: &mut VoxelGrid, cfg: &BlockFilterConfig) -> FilterApplyStats {
    if cfg.is_empty() {
        return FilterApplyStats::default();
    }

    // Build replacement map (normalized source ID -> normalized target ID)
    let mut rep_map: HashMap<String, String> = HashMap::new();
    for r in &cfg.replacements {
        let from = normalize_block_id(&r.from);
        let to = normalize_block_id(&r.to);
        if !from.is_empty() && !to.is_empty() && from != to {
            rep_map.insert(from, to);
        }
    }

    let air_id = grid.air_id;
    let mut remap: Vec<u16> = (0..grid.palette.len() as u16).collect();
    let mut removed_palette_ids = vec![false; grid.palette.len()];
    let mut replaced_palette_ids = vec![false; grid.palette.len()];
    let mut new_palette = grid.palette.clone();
    let mut key_to_id: HashMap<String, u16> = HashMap::new();
    for (idx, bs) in new_palette.iter().enumerate() {
        key_to_id.insert(bs.canonical_key.clone(), idx as u16);
    }

    let mut stats = FilterApplyStats::default();
    let strip_waterlogged = cfg.presets.contains(&FilterPreset::NoWater)
        || cfg
            .exclude_categories
            .iter()
            .any(|c| c.eq_ignore_ascii_case("water"));

    for pid in 0..grid.palette.len() {
        let orig = &grid.palette[pid];
        if orig.is_air {
            continue;
        }
        if should_exclude_block(orig, cfg) {
            remap[pid] = air_id;
            removed_palette_ids[pid] = true;
            stats.removed_states += 1;
            continue;
        }

        let lower_name = orig.name.to_ascii_lowercase();
        let target_name = rep_map.get(&lower_name).cloned();
        let need_water_strip = strip_waterlogged && orig.waterlogged;

        if target_name.is_some() || need_water_strip {
            let new_name = target_name.unwrap_or_else(|| orig.name.clone());
            let mut new_props: BTreeMap<String, String> = orig.props.clone();
            if need_water_strip {
                new_props.insert("waterlogged".to_string(), "false".to_string());
            }
            let new_bs = BlockState::new(new_name, new_props);
            let new_pid = if let Some(&existing) = key_to_id.get(&new_bs.canonical_key) {
                existing
            } else if new_palette.len() < u16::MAX as usize {
                let id = new_palette.len() as u16;
                key_to_id.insert(new_bs.canonical_key.clone(), id);
                new_palette.push(new_bs);
                id
            } else {
                pid as u16
            };
            if new_pid != pid as u16 {
                remap[pid] = new_pid;
                replaced_palette_ids[pid] = true;
                stats.replaced_states += 1;
            }
        }
    }

    if stats.removed_states == 0 && stats.replaced_states == 0 {
        return stats;
    }

    for slot in &mut grid.blocks {
        let old = *slot as usize;
        if old < remap.len() {
            let mapped = remap[old];
            if mapped != *slot {
                if removed_palette_ids[old] {
                    stats.removed_voxels += 1;
                } else if replaced_palette_ids[old] {
                    stats.replaced_voxels += 1;
                }
                *slot = mapped;
            }
        }
    }
    grid.palette = new_palette;
    stats
}
