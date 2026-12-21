use crate::anvil::{BlockState, VoxelGrid};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpawnMode {
    /// Last saved Minecraft player position (fallback to safe spawn if outside region).
    #[default]
    PlayerLast,
    /// Minecraft world spawn point from `level.dat`.
    WorldSpawn,
    /// Center of the selected export region.
    RegionCenter,
    /// Automatic search for the safest open solid spot near the center/player.
    AutoSafe,
    /// Explicit user-provided Minecraft coordinates `[x, y, z]`.
    Custom,
    /// Position clicked on the built-in interactive world map `[x, y, z]`.
    MapPick,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpawnConfig {
    #[serde(default)]
    pub mode: SpawnMode,
    #[serde(default)]
    pub custom_mc: Option<[f64; 3]>,
    /// Initial horizontal look angle in Source Engine degrees (0=+X, 90=+Y, 180=-X, 270=-Y).
    #[serde(default = "default_spawn_yaw")]
    pub yaw: f32,
    /// Initial vertical look pitch in Source Engine degrees (-89..89).
    #[serde(default)]
    pub pitch: f32,
}

fn default_spawn_yaw() -> f32 {
    90.0
}

impl Default for SpawnConfig {
    fn default() -> Self {
        Self {
            mode: SpawnMode::PlayerLast,
            custom_mc: None,
            yaw: 90.0,
            pitch: 0.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpawnSafetyCheck {
    pub in_bounds: bool,
    pub has_solid_support: bool,
    pub has_headroom: bool,
    pub clear_of_liquids: bool,
    pub clear_of_leaves: bool,
    pub clear_of_hazards: bool,
}

impl SpawnSafetyCheck {
    pub fn is_safe(&self) -> bool {
        self.in_bounds
            && self.has_solid_support
            && self.has_headroom
            && self.clear_of_liquids
            && self.clear_of_leaves
            && self.clear_of_hazards
    }
}

fn is_liquid(bs: &BlockState) -> bool {
    let s = bs.short_name();
    bs.is_water_tag || bs.waterlogged || s == "lava" || s == "flowing_lava"
}

fn is_leaves(bs: &BlockState) -> bool {
    bs.short_name().contains("leaves")
}

fn is_hazard(bs: &BlockState) -> bool {
    let s = bs.short_name();
    s == "lava"
        || s == "flowing_lava"
        || s == "fire"
        || s == "soul_fire"
        || s == "magma_block"
        || s == "cactus"
        || s == "campfire"
        || s == "soul_campfire"
        || s == "sweet_berry_bush"
        || s == "wither_rose"
        || s == "powder_snow"
}

fn is_passable_for_player_body(bs: &BlockState) -> bool {
    if bs.is_air {
        return true;
    }
    if is_liquid(bs) || is_leaves(bs) || is_hazard(bs) {
        return false;
    }
    let s = bs.short_name();
    matches!(
        s,
        "grass"
            | "short_grass"
            | "tall_grass"
            | "fern"
            | "large_fern"
            | "dead_bush"
            | "torch"
            | "wall_torch"
            | "soul_torch"
            | "redstone_torch"
            | "rail"
            | "powered_rail"
            | "detector_rail"
            | "activator_rail"
            | "lever"
            | "redstone_wire"
            | "leaf_litter"
    ) || s.ends_with("_carpet")
        || s.ends_with("_button")
        || s.ends_with("_pressure_plate")
        || s.ends_with("_sapling")
        || s.contains("flower")
        || s == "poppy"
        || s == "dandelion"
}

fn is_solid_walkable_support(bs: &BlockState) -> bool {
    if bs.is_air || is_liquid(bs) || is_leaves(bs) || is_hazard(bs) || is_passable_for_player_body(bs) {
        return false;
    }
    let s = bs.short_name();
    !s.ends_with("_fence")
        && !s.ends_with("_wall")
        && !s.ends_with("_pane")
        && !s.contains("cobweb")
        && !s.contains("bamboo")
}

/// Validates whether standing at Minecraft integer cell `(wx, wy, wz)` is safe for a full GMod player hull.
pub fn check_spawn_safety_mc(grid: &VoxelGrid, wx: i32, wy: i32, wz: i32) -> SpawnSafetyCheck {
    let c = grid.coords.normalized();
    let in_bounds = wx > c.min_x
        && wx < c.max_x
        && wz > c.min_z
        && wz < c.max_z
        && wy > c.min_y
        && wy + 2 <= c.max_y;

    if !in_bounds {
        return SpawnSafetyCheck {
            in_bounds: false,
            has_solid_support: false,
            has_headroom: false,
            clear_of_liquids: false,
            clear_of_leaves: false,
            clear_of_hazards: false,
        };
    }

    let floor_bs = grid.get_block(wx, wy - 1, wz);
    let has_solid_support = is_solid_walkable_support(floor_bs);

    let mut has_headroom = true;
    let mut clear_of_liquids = !is_liquid(floor_bs);
    let mut clear_of_leaves = !is_leaves(floor_bs);
    let mut clear_of_hazards = !is_hazard(floor_bs);

    // Check 3 vertical blocks (feet, torso, head clearance for GMod ~1.85-block player hull)
    for dy in 0..=2 {
        let bs = grid.get_block(wx, wy + dy, wz);
        if is_liquid(bs) {
            clear_of_liquids = false;
        }
        if is_leaves(bs) {
            clear_of_leaves = false;
        }
        if is_hazard(bs) {
            clear_of_hazards = false;
        }
        if dy < 2 && !is_passable_for_player_body(bs) {
            has_headroom = false;
        }
        if dy == 2 && !bs.is_air && !is_passable_for_player_body(bs) {
            // Allow ceiling only if there is at least 2 full clear blocks; block if solid leaf/hazard right overhead
            if is_leaves(bs) || is_hazard(bs) {
                has_headroom = false;
            }
        }
    }

    SpawnSafetyCheck {
        in_bounds,
        has_solid_support,
        has_headroom,
        clear_of_liquids,
        clear_of_leaves,
        clear_of_hazards,
    }
}

fn find_safe_y_in_column(grid: &VoxelGrid, wx: i32, wz: i32, preferred_y: i32) -> Option<i32> {
    let c = grid.coords.normalized();
    if wx <= c.min_x || wx >= c.max_x || wz <= c.min_z || wz >= c.max_z {
        return None;
    }
    let y_lo = c.min_y + 1;
    let y_hi = c.max_y - 2;
    if y_lo > y_hi {
        return None;
    }
    let clamped_pref = preferred_y.clamp(y_lo, y_hi);
    // Search outward from preferred_y first (respects indoor floors / caves)
    for delta in 0..=(y_hi - y_lo) {
        if delta == 0 {
            if check_spawn_safety_mc(grid, wx, clamped_pref, wz).is_safe() {
                return Some(clamped_pref);
            }
            continue;
        }
        if clamped_pref + delta <= y_hi
            && check_spawn_safety_mc(grid, wx, clamped_pref + delta, wz).is_safe()
        {
            return Some(clamped_pref + delta);
        }
        if clamped_pref - delta >= y_lo
            && check_spawn_safety_mc(grid, wx, clamped_pref - delta, wz).is_safe()
        {
            return Some(clamped_pref - delta);
        }
    }
    None
}

/// Resolves a safe Minecraft spawn point `[x, y, z]` honoring the user's `SpawnConfig`.
pub fn resolve_configured_spawn_mc(
    grid: &VoxelGrid,
    cfg: &SpawnConfig,
    world_spawn_mc: Option<[f64; 3]>,
) -> Option<[f64; 3]> {
    let c = grid.coords.normalized();
    if c.size_x() < 3 || c.size_z() < 3 || c.size_y() < 4 {
        return None;
    }
    let center = [
        (c.min_x + c.max_x) as f64 * 0.5 + 0.5,
        (c.min_y + c.max_y) as f64 * 0.5,
        (c.min_z + c.max_z) as f64 * 0.5 + 0.5,
    ];

    let target = match cfg.mode {
        SpawnMode::PlayerLast => grid.player_spawn_mc.or(world_spawn_mc).unwrap_or(center),
        SpawnMode::WorldSpawn => world_spawn_mc.or(grid.player_spawn_mc).unwrap_or(center),
        SpawnMode::RegionCenter | SpawnMode::AutoSafe => center,
        SpawnMode::Custom | SpawnMode::MapPick => cfg.custom_mc.unwrap_or(center),
    };

    let tx = target[0].floor() as i32;
    let ty = target[1].floor() as i32;
    let tz = target[2].floor() as i32;

    // Include the nearest interior column even when the target is outside the selection.
    let cx = tx.clamp(c.min_x + 1, c.max_x - 1);
    let cz = tz.clamp(c.min_z + 1, c.max_z - 1);
    if let Some(sy) = find_safe_y_in_column(grid, cx, cz, ty) {
        return Some([cx as f64 + 0.5, sy as f64 + 0.05, cz as f64 + 0.5]);
    }

    // Radial search around clamped target (up to 24 blocks)
    for r in 1..=24i32 {
        for dx in -r..=r {
            for dz in [-r, r] {
                if let Some(sy) = find_safe_y_in_column(grid, cx + dx, cz + dz, ty) {
                    return Some([(cx + dx) as f64 + 0.5, sy as f64 + 0.05, (cz + dz) as f64 + 0.5]);
                }
            }
        }
        for dz in (-r + 1)..=(r - 1) {
            for dx in [-r, r] {
                if let Some(sy) = find_safe_y_in_column(grid, cx + dx, cz + dz, ty) {
                    return Some([(cx + dx) as f64 + 0.5, sy as f64 + 0.05, (cz + dz) as f64 + 0.5]);
                }
            }
        }
    }

    None
}

#[test]
fn outside_target_uses_only_safe_interior_column() {
    let mut blocks = vec![0; 3 * 4 * 3];
    blocks[..9].fill(1);
    let grid = VoxelGrid {
        coords: crate::anvil::WorldCoords {
            min_x: 0, min_y: 0, min_z: 0, max_x: 2, max_y: 3, max_z: 2,
        },
        palette: vec![
            BlockState::new("minecraft:air".into(), Default::default()),
            BlockState::new("minecraft:stone".into(), Default::default()),
        ],
        air_id: 0,
        blocks,
        biome_palette: vec!["minecraft:plains".into()],
        biomes: vec![0; 36],
        signs: Default::default(),
        player_spawn_mc: Some([-8.5, 65.0, 100.5]),
    };
    assert_eq!(
        resolve_configured_spawn_mc(&grid, &SpawnConfig::default(), None),
        Some([1.5, 1.05, 1.5])
    );
}
