use super::{compute_fluid_block_corners, mc_point_to_source, BlockLight, PaletteCullInfo, VoxelGrid};
use std::collections::{BTreeMap, HashSet, VecDeque};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize)]
pub enum LightCategory {
    Torch,
    Lantern,
    FullBlock,
    Lava,
    Fire,
    Magma,
    GlowLichen,
    Amethyst,
    Redstone,
    Portal,
    Candle,
    LightBlock,
    Modded,
}

impl LightCategory {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Torch => "torch",
            Self::Lantern => "lantern",
            Self::FullBlock => "full_block",
            Self::Lava => "lava",
            Self::Fire => "fire",
            Self::Magma => "magma",
            Self::GlowLichen => "glow_lichen",
            Self::Amethyst => "amethyst",
            Self::Redstone => "redstone",
            Self::Portal => "portal",
            Self::Candle => "candle",
            Self::LightBlock => "light_block",
            Self::Modded => "modded",
        }
    }

    pub fn from_block_name(name: &str, priority: u8) -> Self {
        if priority == 2 {
            return Self::Lava;
        }
        let s = name.split(':').next_back().unwrap_or(name);
        if s.contains("torch") && !s.contains("redstone") {
            Self::Torch
        } else if s.contains("lantern") {
            Self::Lantern
        } else if s == "fire" || s == "soul_fire" || s == "campfire" || s == "soul_campfire" {
            Self::Fire
        } else if s == "magma_block" {
            Self::Magma
        } else if s == "glow_lichen" {
            Self::GlowLichen
        } else if s.contains("amethyst") {
            Self::Amethyst
        } else if s.contains("redstone") {
            Self::Redstone
        } else if s.contains("portal") {
            Self::Portal
        } else if s.contains("candle") {
            Self::Candle
        } else if s == "light" {
            Self::LightBlock
        } else if priority == 0 {
            Self::FullBlock
        } else {
            Self::Modded
        }
    }

    pub fn tier(self) -> u8 {
        match self {
            Self::Lava => 2,
            Self::Torch | Self::Lantern | Self::FullBlock | Self::Fire | Self::LightBlock | Self::Modded => 0,
            Self::Magma | Self::GlowLichen | Self::Amethyst | Self::Redstone | Self::Portal | Self::Candle => 1,
        }
    }
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct CategoryLightStats {
    pub detected: usize,
    pub selected: usize,
    pub dropped_overlap: usize,
    pub dropped_budget: usize,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct LightSelectionReport {
    pub total_detected: usize,
    pub total_selected: usize,
    pub relocated_boundary_lights: usize,
    pub excluded_enclosed_or_oob_lights: usize,
    pub anvil_sky_coverage: f64,
    pub anvil_block_coverage: f64,
    pub used_fallback_sky: bool,
    pub used_fallback_block: bool,
    pub by_category: BTreeMap<String, CategoryLightStats>,
    pub warnings: Vec<String>,
}

impl LightSelectionReport {
    pub fn format_summary_line(&self) -> String {
        format!(
            "[Lighting] detected={} selected={} excluded_oob_enc={} relocated_boundary={} anvil_sky={:.0}% anvil_block={:.0}% fallback=(sky:{}, block:{}) warnings={}",
            self.total_detected,
            self.total_selected,
            self.excluded_enclosed_or_oob_lights,
            self.relocated_boundary_lights,
            self.anvil_sky_coverage * 100.0,
            self.anvil_block_coverage * 100.0,
            self.used_fallback_sky,
            self.used_fallback_block,
            self.warnings.len(),
        )
    }
}

/// Compact hybrid (SkyLight, BlockLight) grid packed as 1 byte per voxel:
/// high nibble = SkyLight (0..=15), low nibble = BlockLight (0..=15).
#[derive(Debug, Clone)]
pub struct HybridLightGrid {
    pub coords: crate::anvil::WorldCoords,
    pub origin_mc: [f64; 3],
    pub scale: f64,
    pub data: Vec<u8>,
}

impl HybridLightGrid {
    #[inline]
    fn get_packed(&self, x: i32, y: i32, z: i32) -> Option<(u8, u8)> {
        if !self.coords.contains(x, y, z) {
            return None;
        }
        let dx = (x - self.coords.min_x) as usize;
        let dy = (y - self.coords.min_y) as usize;
        let dz = (z - self.coords.min_z) as usize;
        let sx = self.coords.size_x();
        let sz = self.coords.size_z();
        let b = *self.data.get((dy * sz + dz) * sx + dx)?;
        Some(((b >> 4) & 0x0F, b & 0x0F))
    }

    /// Samples `(sky, block)` near a Source-space vertex position biased slightly along
    /// the outward face normal (`+0.25 * scale`). Falls back to the unbiased voxel if OOB.
    pub fn sample_source_pos(&self, src_pos: [f32; 3], src_norm: [f32; 3]) -> (u8, u8) {
        if !self.scale.is_finite() || self.scale <= 0.0 || self.data.is_empty() {
            return (0, 0);
        }
        let bias = 0.25 * self.scale as f32;
        let biased = [
            src_pos[0] + src_norm[0] * bias,
            src_pos[1] + src_norm[1] * bias,
            src_pos[2] + src_norm[2] * bias,
        ];
        let to_mc = |p: [f32; 3]| -> [i32; 3] {
            [
                (f64::from(p[0]) / self.scale + self.origin_mc[0]).floor() as i32,
                (f64::from(p[2]) / self.scale + self.origin_mc[1]).floor() as i32,
                (-f64::from(p[1]) / self.scale + self.origin_mc[2]).floor() as i32,
            ]
        };
        let [bx, by, bz] = to_mc(biased);
        if let Some(sb) = self.get_packed(bx, by, bz) {
            if sb != (0, 0) {
                return sb;
            }
        }
        let [ux, uy, uz] = to_mc(src_pos);
        let biased_val = self.get_packed(bx, by, bz);
        let unbiased_val = self.get_packed(ux, uy, uz);
        match (biased_val, unbiased_val) {
            (Some(a), Some(b)) => (a.0.max(b.0), a.1.max(b.1)),
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => (0, 0),
        }
    }
}

pub(super) struct RawLightCandidate {
    pub block: [i32; 3],
    pub point: [f64; 3],
    pub priority: u8,
    pub level: u8,
    pub color: &'static str,
    pub brightness: i32,
}

pub(super) fn emission_level(block: &super::BlockState) -> u8 {
    let value = |key, default| block.prop(key).and_then(|v| v.parse::<u8>().ok()).unwrap_or(default);
    match block.short_name() {
        "light" => value("level", 15).min(15),
        "torch" | "wall_torch" | "end_rod" => 14,
        "furnace" | "smoker" | "blast_furnace" => 13,
        "nether_portal" => 11,
        "soul_torch" | "soul_wall_torch" | "soul_lantern" | "soul_fire" | "soul_campfire" => 10,
        "redstone_torch" | "redstone_wall_torch" | "glow_lichen" => 7,
        "magma_block" => 3,
        "sea_pickle" => 3 + 3 * value("pickles", 1).clamp(1, 4),
        "respawn_anchor" => [0, 3, 7, 11, 15][value("charges", 0).min(4) as usize],
        s if s == "candle" || s.ends_with("_candle") || s.ends_with("_candle_cake") => {
            3 * value("candles", 1).clamp(1, 4)
        }
        _ => 15,
    }
}

pub(super) fn clamp_point_in_grid(grid: &VoxelGrid, p: [f64; 3]) -> [f64; 3] {
    let c = &grid.coords;
    const MARGIN: f64 = 0.05;
    [
        p[0].clamp(c.min_x as f64 + MARGIN, c.max_x as f64 + 1.0 - MARGIN),
        p[1].clamp(c.min_y as f64 + MARGIN, c.max_y as f64 + 1.0 - MARGIN),
        p[2].clamp(c.min_z as f64 + MARGIN, c.max_z as f64 + 1.0 - MARGIN),
    ]
}

pub(super) fn snapshot_position(
    grid: &VoxelGrid,
    b: &crate::snapshot::SnapshotBlockEntry,
) -> Option<[f64; 3]> {
    if !grid.coords.contains(b.x, b.y, b.z) {
        return None;
    }
    let center = [b.x as f64 + 0.5, b.y as f64 + 0.5, b.z as f64 + 0.5];
    if !b.has_collision && b.collision_boxes.is_empty() {
        return Some(clamp_point_in_grid(grid, center));
    }
    for (dx, dy, dz) in [(0, 1, 0), (0, -1, 0), (1, 0, 0), (-1, 0, 0), (0, 0, 1), (0, 0, -1)] {
        let (nx, ny, nz) = (b.x + dx, b.y + dy, b.z + dz);
        if grid.coords.contains(nx, ny, nz) && grid.get_block(nx, ny, nz).is_air {
            return Some(clamp_point_in_grid(
                grid,
                [
                    center[0] + dx as f64 * 0.65,
                    center[1] + dy as f64 * 0.65,
                    center[2] + dz as f64 * 0.65,
                ],
            ));
        }
    }
    None
}

pub(super) fn lava_position(
    grid: &VoxelGrid,
    info: &[PaletteCullInfo],
    x: i32,
    y: i32,
    z: i32,
) -> Option<[f64; 3]> {
    if !grid.coords.contains(x, y, z) {
        return None;
    }
    let center = [x as f64 + 0.5, y as f64 + 0.5, z as f64 + 0.5];
    if grid.coords.contains(x, y + 1, z) && grid.get_block(x, y + 1, z).is_air {
        let corners = compute_fluid_block_corners(grid, info, x, y, z, false);
        let height = corners.into_iter().fold(0.0_f32, f32::max);
        // Raise pool lights enough to reach horizontal banks at a useful angle.
        // Thin flows should still follow the surface rather than float above it.
        let lift = 0.15 + 0.6 * f64::from(height);
        return Some(clamp_point_in_grid(
            grid,
            [center[0], y as f64 + f64::from(height) + lift, center[2]],
        ));
    }
    // A covered flow can still illuminate a gallery through an exposed side.
    for (dx, dy, dz) in [(1, 0, 0), (-1, 0, 0), (0, 0, 1), (0, 0, -1), (0, -1, 0)] {
        let (nx, ny, nz) = (x + dx, y + dy, z + dz);
        if grid.coords.contains(nx, ny, nz) && grid.get_block(nx, ny, nz).is_air {
            return Some(clamp_point_in_grid(
                grid,
                [
                    center[0] + dx as f64 * 0.65,
                    center[1] + dy as f64 * 0.65,
                    center[2] + dz as f64 * 0.65,
                ],
            ));
        }
    }
    None
}

// One byte per voxel, reused for sky exposure and then for each family of block lights.
// The field estimates coverage for VRAD selection. VRAD still bakes the actual RGB values.
struct LightField<'a> {
    grid: &'a VoxelGrid,
    loss: Vec<u8>,
    levels: Vec<u8>,
    queue: VecDeque<usize>,
}

impl<'a> LightField<'a> {
    fn new(grid: &'a VoxelGrid, opaque: &[bool]) -> Self {
        let loss = grid.palette.iter().zip(opaque).map(|(block, &solid)| {
            let s = block.short_name();
            if s == "tinted_glass" {
                15
            } else if block.is_water_tag || super::is_leaves_name(s) {
                2
            } else if s.ends_with("glass") || s.ends_with("glass_pane") {
                1
            } else if solid {
                15
            } else {
                1
            }
        }).collect();
        Self {
            grid,
            loss,
            levels: vec![0; grid.blocks.len()],
            queue: VecDeque::new(),
        }
    }

    fn neighbors(&self, i: usize) -> impl Iterator<Item = usize> {
        let sx = self.grid.coords.size_x();
        let plane = sx * self.grid.coords.size_z();
        let x = i % sx;
        let row = i % plane;
        [
            (x > 0).then(|| i - 1),
            (x + 1 < sx).then_some(i + 1),
            (row >= sx).then(|| i - sx),
            (row + sx < plane).then_some(i + sx),
            i.checked_sub(plane),
            (i + plane < self.levels.len()).then_some(i + plane),
        ].into_iter().flatten()
    }

    fn propagate(&mut self) {
        while let Some(i) = self.queue.pop_front() {
            let level = self.levels[i];
            for j in self.neighbors(i) {
                let next = level.saturating_sub(self.loss[self.grid.blocks[j] as usize]);
                if next > self.levels[j] {
                    self.levels[j] = next;
                    if next > 1 {
                        self.queue.push_back(j);
                    }
                }
            }
        }
    }

    fn skylight(&mut self) {
        let plane = self.grid.coords.size_x() * self.grid.coords.size_z();
        for i in (0..self.levels.len()).rev() {
            let above = self.levels.get(i + plane).copied().unwrap_or(15);
            let loss = self.loss[self.grid.blocks[i] as usize];
            self.levels[i] = if above == 15 && loss == 1 {
                15
            } else {
                above.saturating_sub(loss)
            };
        }
        // Only enqueue the lit edges of shadows, avoiding a queue of every outdoor voxel.
        for i in 0..self.levels.len() {
            let level = self.levels[i];
            if level > 1 && self.neighbors(i).any(|j| {
                self.levels[j] + self.loss[self.grid.blocks[j] as usize] < level
            }) {
                self.queue.push_back(i);
            }
        }
        self.propagate();
    }

    fn cell(&self, candidate: &RawLightCandidate) -> usize {
        let [x, y, z] = candidate.point.map(|v| v.floor() as i32);
        let [bx, by, bz] = candidate.block;
        self.grid.index(x, y, z).unwrap_or_else(|| self.grid.index(bx, by, bz).unwrap())
    }
}

pub(super) fn select_lights_with_report(
    grid: &VoxelGrid,
    opaque: &[bool],
    mut candidates: Vec<RawLightCandidate>,
    origin: [f64; 3],
    scale: f64,
    has_sky: bool,
    anvil_lights: Option<&crate::anvil::AnvilLightVolume>,
) -> (Vec<BlockLight>, LightSelectionReport, HybridLightGrid) {
    const LIMIT: usize = 1200;
    const LAVA_LIMIT: usize = 240;
    const LAVA_RESERVED: usize = 48;
    const PRIMARY_LIMIT: usize = LIMIT;
    const SECONDARY_LIMIT: usize = 180;

    let mut report = LightSelectionReport {
        total_detected: candidates.len(),
        anvil_sky_coverage: anvil_lights.map(|a| a.meta.sky_coverage_ratio()).unwrap_or(0.0),
        anvil_block_coverage: anvil_lights.map(|a| a.meta.block_coverage_ratio()).unwrap_or(0.0),
        ..Default::default()
    };

    let mut field = LightField::new(grid, opaque);
    let mut used_fallback_sky = false;
    if has_sky {
        if let Some(av) = anvil_lights.filter(|a| a.meta.has_usable_sky()) {
            let sx = grid.coords.size_x();
            let sz = grid.coords.size_z();
            let mut missing_any = false;
            for gy in 0..grid.coords.size_y() {
                let wy = grid.coords.min_y + gy as i32;
                for gz in 0..sz {
                    let wz = grid.coords.min_z + gz as i32;
                    let row = (gy * sz + gz) * sx;
                    for gx in 0..sx {
                        let wx = grid.coords.min_x + gx as i32;
                        if let Some(s) = av.get_sky(wx, wy, wz) {
                            field.levels[row + gx] = s;
                        } else {
                            missing_any = true;
                        }
                    }
                }
            }
            if missing_any {
                used_fallback_sky = true;
                for i in 0..field.levels.len() {
                    let level = field.levels[i];
                    if level > 1
                        && field.neighbors(i).any(|j| {
                            field.levels[j] + field.loss[grid.blocks[j] as usize] < level
                        })
                    {
                        field.queue.push_back(i);
                    }
                }
                field.propagate();
            }
        } else {
            used_fallback_sky = true;
            field.skylight();
        }
    }
    report.used_fallback_sky = used_fallback_sky;
    report.used_fallback_block = !anvil_lights.is_some_and(|a| a.meta.has_usable_block());

    // Preserve the computed/loaded SkyLight values in the high nibble of our hybrid grid.
    let mut hybrid_data = vec![0u8; grid.blocks.len()];
    for (dst, &sky) in hybrid_data.iter_mut().zip(field.levels.iter()) {
        *dst = sky.min(15) << 4;
    }

    if candidates.is_empty() {
        // Still seed BlockLight nibble from saved Anvil block light if available.
        if let Some(av) = anvil_lights.filter(|a| a.meta.has_usable_block()) {
            let sx = grid.coords.size_x();
            let sz = grid.coords.size_z();
            for gy in 0..grid.coords.size_y() {
                let wy = grid.coords.min_y + gy as i32;
                for gz in 0..sz {
                    let wz = grid.coords.min_z + gz as i32;
                    let row = (gy * sz + gz) * sx;
                    for gx in 0..sx {
                        let wx = grid.coords.min_x + gx as i32;
                        if let Some(b) = av.get_block(wx, wy, wz) {
                            hybrid_data[row + gx] |= b.min(15);
                        }
                    }
                }
            }
        }
        return (
            Vec::new(),
            report,
            HybridLightGrid {
                coords: grid.coords,
                origin_mc: origin,
                scale,
                data: hybrid_data,
            },
        );
    }

    let category_of = |c: &RawLightCandidate| -> LightCategory {
        let [bx, by, bz] = c.block;
        let name = grid.get_block(bx, by, bz).short_name();
        LightCategory::from_block_name(name, c.priority)
    };

    for c in &candidates {
        let cat = category_of(c);
        report.by_category.entry(cat.as_str().to_string()).or_default().detected += 1;
    }

    // A single retained light represents a patch of exposed lava. Limit the
    // contribution to its four immediate neighbors even on very large lakes.
    for candidate in candidates.iter_mut().filter(|c| c.priority == 2) {
        let [x, y, z] = candidate.block;
        if !grid.coords.contains(x, y + 1, z) || !grid.get_block(x, y + 1, z).is_air {
            continue;
        }
        for (dx, dz) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
            if grid.coords.contains(x + dx, y, z + dz)
                && grid.coords.contains(x + dx, y + 1, z + dz)
                && super::is_lava_name(grid.get_block(x + dx, y, z + dz).short_name())
                && grid.get_block(x + dx, y + 1, z + dz).is_air
            {
                candidate.brightness += 40;
            }
        }
    }

    // Prefer dark rooms and avoid anchoring a whole pool's light at its first corner.
    // Give each 16³ region one turn before filling a large lake or dense building.
    candidates.sort_by_cached_key(|c| {
        let i = field.cell(c);
        let bank = field.neighbors(i).any(|j| opaque[grid.blocks[j] as usize]);
        let patch = if c.priority == 2 { c.brightness } else { 0 };
        let cat = category_of(c);
        (
            cat.tier(),
            field.levels[i],
            std::cmp::Reverse(patch),
            !bank,
            cat,
            15 - c.level,
            c.block,
        )
    });

    let mut regions = HashSet::new();
    let (mut first, mut rest): (Vec<_>, Vec<_>) = candidates.iter().partition(|c| {
        let region = c.block.map(|v| v.div_euclid(16));
        regions.insert((c.priority, region))
    });
    first.append(&mut rest);

    let mut lights = Vec::new();
    let mut lava = Vec::new();

    // Lava has independent coverage so a nearby torch cannot suppress its warm light.
    // Primary functional lights (torches, lanterns, full blocks) run before secondary ambient
    // (glow lichen, amethyst, magma) so lichen can never starve torches or lava.
    for tier in [2u8, 0, 1] {
        if tier != 1 {
            field.levels.fill(0);
        }
        let (limit, spacing, half, end) = match tier {
            2 => (LAVA_LIMIT, 4, 2.75, 7.5),
            0 => (PRIMARY_LIMIT, 3, 2.75, 9.5),
            _ => (SECONDARY_LIMIT, 5, 2.25, 6.5),
        };
        let mut count = 0usize;
        let mut budget_warned = false;
        for c in first.iter().filter(|c| category_of(c).tier() == tier) {
            let cat_key = category_of(c).as_str().to_string();
            let total_cap = if tier == 2 { LIMIT } else { LIMIT.saturating_sub(lava.len().min(LAVA_RESERVED)) };
            if count >= limit || lights.len() >= total_cap {
                if !budget_warned {
                    report.warnings.push(format!(
                        "Light budget reached for tier {tier} (cap={limit}, selected={count})"
                    ));
                    budget_warned = true;
                }
                report.by_category.entry(cat_key).or_default().dropped_budget += 1;
                continue;
            }
            let i = field.cell(c);
            // BlockLight decays along connected paths. Solid walls stop propagation.
            if field.levels[i] > c.level.saturating_sub(spacing) {
                report.by_category.entry(cat_key).or_default().dropped_overlap += 1;
                continue;
            }
            field.levels[i] = c.level;
            field.queue.push_back(i);
            field.propagate();
            let clamped = clamp_point_in_grid(grid, c.point);
            let light = BlockLight {
                pos: mc_point_to_source(clamped, origin, scale).map(f64::from),
                color: c.color.to_owned(),
                brightness: c.brightness,
                dist50: (half * scale) as i32,
                dist0: (end * scale) as i32,
            };
            if tier == 2 {
                lava.push(light);
            } else {
                lights.push(light);
            }
            report.by_category.entry(cat_key).or_default().selected += 1;
            count += 1;
        }
        // Merge propagated block light from this tier into the hybrid grid low nibble.
        for (dst, &blk) in hybrid_data.iter_mut().zip(field.levels.iter()) {
            let cur = *dst & 0x0F;
            let best = cur.max(blk.min(15));
            *dst = (*dst & 0xF0) | best;
        }
    }

    // Override/augment BlockLight nibble with saved Anvil block light wherever valid.
    if let Some(av) = anvil_lights.filter(|a| a.meta.has_usable_block()) {
        let sx = grid.coords.size_x();
        let sz = grid.coords.size_z();
        for gy in 0..grid.coords.size_y() {
            let wy = grid.coords.min_y + gy as i32;
            for gz in 0..sz {
                let wz = grid.coords.min_z + gz as i32;
                let row = (gy * sz + gz) * sx;
                for gx in 0..sx {
                    let wx = grid.coords.min_x + gx as i32;
                    if let Some(b) = av.get_block(wx, wy, wz) {
                        let cur = hybrid_data[row + gx] & 0x0F;
                        hybrid_data[row + gx] = (hybrid_data[row + gx] & 0xF0) | cur.max(b.min(15));
                    }
                }
            }
        }
    }

    lights.extend(lava.into_iter().take(LIMIT - lights.len()));
    report.total_selected = lights.len();
    (
        lights,
        report,
        HybridLightGrid {
            coords: grid.coords,
            origin_mc: origin,
            scale,
            data: hybrid_data,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anvil::{BlockState, WorldCoords};
    use std::collections::{BTreeMap, HashMap};

    fn make_grid(sx: i32, sy: i32, sz: i32, blocks_in: &[((i32, i32, i32), &str)]) -> VoxelGrid {
        let coords = WorldCoords {
            min_x: 0,
            max_x: sx - 1,
            min_y: 0,
            max_y: sy - 1,
            min_z: 0,
            max_z: sz - 1,
        };
        let mut palette = vec![BlockState::new("minecraft:air".to_string(), BTreeMap::new())];
        let mut pmap: HashMap<String, u16> = HashMap::new();
        pmap.insert(palette[0].canonical_key.clone(), 0);
        let mut blocks = vec![0u16; (sx * sy * sz) as usize];
        for &((x, y, z), name) in blocks_in {
            let bs = BlockState::new(name.to_string(), BTreeMap::new());
            let id = *pmap.entry(bs.canonical_key.clone()).or_insert_with(|| {
                let id = palette.len() as u16;
                palette.push(bs);
                id
            });
            let idx = ((y * sz + z) * sx + x) as usize;
            blocks[idx] = id;
        }
        VoxelGrid {
            coords,
            palette,
            air_id: 0,
            blocks,
            biome_palette: vec!["minecraft:plains".to_string()],
            biomes: vec![0u16; (sx * sy * sz) as usize],
            signs: HashMap::new(),
            player_spawn_mc: None,
        }
    }

    #[test]
    fn filtered_emitters_do_not_leave_saved_block_light() {
        use crate::filter::{apply_block_filters, parse_replacement_rule, BlockFilterConfig};

        let world = tempfile::tempdir().unwrap();
        let region = world.path().join("region");
        std::fs::create_dir(&region).unwrap();
        let mut mca = vec![0; 3 * 4096];
        mca[..4].copy_from_slice(&[0, 0, 2, 1]);
        mca[8192..8197].copy_from_slice(&[0, 0, 0, 1, 0x83]);
        std::fs::write(region.join("r.0.0.mca"), mca).unwrap();
        let mut block = vec![0i8; 2048];
        block[0] = 0xDEu8 as i8; // torch at X=0, neighbor at X=1
        let nbt = fastnbt::nbt!({
            "sections": [{"Y": 0i8, "BlockLight": fastnbt::ByteArray::new(block)}]
        });
        std::fs::write(region.join("c.0.0.mcc"), fastnbt::to_bytes(&nbt).unwrap()).unwrap();

        let opts = crate::PipelineOptions {
            world_dir: world.path().to_owned(),
            ..Default::default()
        };
        let mut filters = BlockFilterConfig {
            exclude_ids: vec!["minecraft:stone".into()],
            ..Default::default()
        };
        let mut grid = make_grid(2, 1, 1, &[((0, 0, 0), "minecraft:torch")]);
        let stats = apply_block_filters(&mut grid, &filters);
        let saved = opts.saved_lighting(grid.coords, opts.scale, &stats).unwrap().unwrap();
        assert_eq!(saved.get_block(1, 0, 0), Some(13));

        let mut replaced = grid.clone();
        filters.replacements.push(parse_replacement_rule("torch -> stone").unwrap());
        let stats = apply_block_filters(&mut replaced, &filters);
        assert!(opts.saved_lighting(grid.coords, opts.scale, &stats).unwrap().is_none());

        filters.exclude_ids.push("minecraft:torch".into());
        let stats = apply_block_filters(&mut grid, &filters);
        let saved = opts.saved_lighting(grid.coords, opts.scale, &stats).unwrap();
        let (_, report, light) = select_lights_with_report(
            &grid, &[false, false], vec![], [0.0; 3], opts.scale, true, saved.as_ref(),
        );
        assert!(report.used_fallback_block);
        assert_eq!(light.data, [0xF0, 0xF0]);
    }

    #[test]
    fn test_boundary_light_never_out_of_bounds() {
        let grid = make_grid(4, 4, 4, &[((3, 3, 3), "minecraft:lava")]);
        let info = super::super::build_palette_cull_info(&grid.palette, &[false; 2]);
        // Lava at top cut (y=3) must NOT float above max_y+1 (4.0)
        let p = lava_position(&grid, &info, 3, 3, 3).expect("exposed side should yield point");
        assert!(p[0] >= 0.0 && p[0] <= 4.0);
        assert!(p[1] >= 0.0 && p[1] <= 4.0);
        assert!(p[2] >= 0.0 && p[2] <= 4.0);
        // Out-of-bounds block returns None
        assert!(lava_position(&grid, &info, 4, 3, 3).is_none());
    }

    #[test]
    fn test_adaptive_light_budget_and_wall_isolation() {
        // Build a 32x4x4 corridor with a solid wall at x=16, 200 glow_lichen, 1 torch, 1 lava.
        let mut placements: Vec<((i32, i32, i32), &str)> = Vec::new();
        for y in 0..4 {
            for z in 0..4 {
                placements.push(((16, y, z), "minecraft:stone"));
            }
        }
        placements.push(((2, 1, 1), "minecraft:torch"));
        placements.push(((20, 1, 1), "minecraft:lava"));
        for x in 0..32 {
            if x == 16 {
                continue;
            }
            for z in 0..4 {
                placements.push(((x, 0, z), "minecraft:glow_lichen"));
            }
        }
        let grid = make_grid(32, 4, 4, &placements);
        let opaque: Vec<bool> = grid
            .palette
            .iter()
            .map(|b| b.short_name() == "stone")
            .collect();
        let mut cands = Vec::new();
        cands.push(RawLightCandidate {
            block: [2, 1, 1],
            point: [2.5, 1.5, 1.5],
            priority: 0,
            level: 14,
            color: "255 210 150",
            brightness: 140,
        });
        cands.push(RawLightCandidate {
            block: [20, 1, 1],
            point: [20.5, 1.5, 1.5],
            priority: 2,
            level: 15,
            color: "255 125 45",
            brightness: 160,
        });
        for x in 0..32 {
            if x == 16 {
                continue;
            }
            for z in 0..4 {
                cands.push(RawLightCandidate {
                    block: [x, 0, z],
                    point: [x as f64 + 0.5, 0.5, z as f64 + 0.5],
                    priority: 1,
                    level: 7,
                    color: "200 220 200",
                    brightness: 40,
                });
            }
        }
        let (lights, report, hgrid) =
            select_lights_with_report(&grid, &opaque, cands, [0.0, 0.0, 0.0], 39.37, false, None);
        assert!(!lights.is_empty());
        assert_eq!(report.by_category.get("torch").map(|s| s.selected), Some(1));
        assert_eq!(report.by_category.get("lava").map(|s| s.selected), Some(1));
        assert!(report.by_category.get("glow_lichen").map(|s| s.selected).unwrap_or(0) <= 180);
        // has_sky=false means SkyLight nibble must be 0 everywhere.
        assert!(hgrid.data.iter().all(|b| (b >> 4) == 0));
    }
}
