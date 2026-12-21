//! Turn large, homogeneous full-block runs into actual BSP world geometry.
//! The original voxel grid stays intact for light sampling and neighbour culling.
use crate::anvil::{VoxelGrid, WorldCoords};
use crate::mesher::ExtractedFeatures;
use crate::snapshot::LoadedModSnapshot;
use std::cmp::Reverse;
use std::collections::BinaryHeap;

#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    clap::ValueEnum,
    serde::Serialize,
    serde::Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum TerrainMode {
    #[default]
    Auto,
    Brushes,
    Models,
}

impl TerrainMode {
    pub fn enabled(self, profile: &str, c: WorldCoords) -> bool {
        match self {
            Self::Brushes => true,
            Self::Models => false,
            Self::Auto => match profile.trim().to_ascii_lowercase().as_str() {
                "large" | "large-world" | "large_world" => true,
                "auto" => c.size_x().max(c.size_z()) >= 256,
                _ => false,
            },
        }
    }
}

#[derive(Clone, Debug)]
pub struct BrushFace {
    pub material: String,
    pub pixels: [u32; 2],
}

#[derive(Clone, Debug)]
pub struct TerrainBrush {
    pub bounds: [f64; 6],
    // Up, Down, South, North, West, East. None is a completely covered side.
    pub faces: [Option<BrushFace>; 6],
}

#[derive(Default)]
pub struct TerrainPlan {
    pub brushes: Vec<TerrainBrush>,
    pub bits: Vec<u64>,
    pub blocks: usize,
    pub exposed_faces: usize,
}

impl TerrainPlan {
    pub fn apply_mesh_mask(&mut self, features: &mut ExtractedFeatures) {
        if self.bits.is_empty() {
            return;
        }
        for (word, existing) in self.bits.iter_mut().zip(&features.skip_mesh_bits) {
            *word |= existing;
        }
        features.skip_mesh_bits = std::mem::take(&mut self.bits);
    }
}

// Each additional structural plane can split leaves and portals. Bound both
// their number and each lightmapped face, even on checkerboard input.
pub(crate) const MAX_BRUSHES: usize = 384;
const MAX_SPAN_HU: f64 = 3072.0;
const MIN_EXPOSED_FACES: usize = 16;

#[derive(Clone, Copy, Eq, PartialEq, Ord, PartialOrd)]
struct Candidate {
    area: usize,
    lo: [usize; 3],
    hi: [usize; 3],
    sides: u8,
    variant: usize,
}

impl Candidate {
    fn mark(self, bits: &mut [u64], sx: usize, sz: usize) {
        for y in self.lo[1]..self.hi[1] {
            for z in self.lo[2]..self.hi[2] {
                let row = (y * sz + z) * sx;
                for i in row + self.lo[0]..row + self.hi[0] {
                    bits[i >> 6] |= 1 << (i & 63);
                }
            }
        }
    }

    fn measure(&mut self, size: [usize; 3], visible: impl Fn(usize) -> bool) {
        let [sx, _, sz] = size;
        let strides = [1, sx * sz, sx];
        for (face, axis) in [1, 1, 2, 2, 0, 0].into_iter().enumerate() {
            let positive = matches!(face, 0 | 2 | 5);
            let u = (axis + 1) % 3;
            let v = (axis + 2) % 3;
            let outside = if positive {
                self.hi[axis] == size[axis]
            } else {
                self.lo[axis] == 0
            };
            // Match the model mesher's open underside at the selection cut.
            if outside && face == 1 {
                continue;
            }
            let mut exposed = 0;
            if outside {
                exposed = (self.hi[u] - self.lo[u]) * (self.hi[v] - self.lo[v]);
            } else {
                let plane = if positive {
                    self.hi[axis]
                } else {
                    self.lo[axis] - 1
                };
                for a in self.lo[u]..self.hi[u] {
                    let row = plane * strides[axis] + a * strides[u];
                    for b in self.lo[v]..self.hi[v] {
                        exposed += usize::from(visible(row + b * strides[v]));
                    }
                }
            }
            if exposed > 0 {
                self.sides |= 1 << face;
                self.area += exposed;
            }
        }
    }
}

pub fn plan(
    grid: &VoxelGrid,
    palette: &crate::terrain_materials::BrushPalette,
    features: &ExtractedFeatures,
    snapshot: Option<&LoadedModSnapshot>,
    origin_mc: [f64; 3],
    scale: f64,
) -> TerrainPlan {
    let c = grid.coords;
    let (sx, sy, sz) = (c.size_x(), c.size_y(), c.size_z());
    let limit = (MAX_SPAN_HU / scale).floor() as usize;
    if scale < 1.0 || limit < 2 || !palette.any() {
        return TerrainPlan::default();
    }
    // Reuse the visitation bitmap for the final model/collision exclusion mask.
    let mut bits = features.skip_mesh_bits.clone();
    bits.resize(grid.blocks.len().div_ceil(64), 0);
    if let Some(snap) = snapshot {
        for &(x, y, z) in snap.blocks_by_pos.keys() {
            if let Some(i) = grid
                .index(x, y, z)
                .filter(|_| snap.is_covered_block(x, y, z))
            {
                bits[i >> 6] |= 1 << (i & 63);
            }
        }
    }
    // Only hide faces against known full cubes. A partial/snapshot neighbour
    // must not punch a hole in a whole wall, even if its block ID is opaque.
    let visible = |i: usize| {
        if let Some(snap) = snapshot {
            if snap.is_covered_block(
                c.min_x + (i % sx) as i32,
                c.min_y + (i / (sx * sz)) as i32,
                c.min_z + (i / sx % sz) as i32,
            ) {
                return true;
            }
        }
        if !features.reachable_bits.is_empty() {
            return features.reachable_bits[i >> 6] & (1 << (i & 63)) != 0;
        }
        !palette.opaque[grid.blocks[i] as usize]
    };
    let mut best = BinaryHeap::<Reverse<Candidate>>::with_capacity(MAX_BRUSHES + 1);
    for y in 0..sy {
        for z in 0..sz {
            let row = (y * sz + z) * sx;
            let mut x = 0;
            while x < sx {
                let pid = grid.blocks[row + x];
                let free = |i: usize| bits[i >> 6] & (1 << (i & 63)) == 0;
                if !free(row + x) || !palette.eligible(pid as usize) {
                    x += 1;
                    continue;
                }
                let Some(variant) = palette.variant(grid, features, row + x) else {
                    x += 1;
                    continue;
                };
                let available = |i: usize| {
                    grid.blocks[i] == pid
                        && free(i)
                        && palette.variant(grid, features, i) == Some(variant)
                };
                let mut end_x = x + 1;
                while end_x < sx && end_x - x < limit && available(row + end_x) {
                    end_x += 1;
                }
                let full_row = |y, z| {
                    let r: usize = (y * sz + z) * sx;
                    (r + x..r + end_x).all(available)
                };
                let mut end_z = z + 1;
                while end_z < sz && end_z - z < limit && full_row(y, end_z) {
                    end_z += 1;
                }
                let mut end_y = y + 1;
                while end_y < sy && end_y - y < limit && (z..end_z).all(|z| full_row(end_y, z)) {
                    end_y += 1;
                }
                let mut candidate = Candidate {
                    area: 0,
                    lo: [x, y, z],
                    hi: [end_x, end_y, end_z],
                    sides: 0,
                    variant,
                };
                candidate.mark(&mut bits, sx, sz);
                let dims = [end_x - x, end_y - y, end_z - z];
                x = end_x;
                // Reject isolated blocks, posts and thin trim before scoring.
                if dims.iter().filter(|&&d| d >= 2).count() < 2
                    || dims.iter().product::<usize>() < 8
                {
                    continue;
                }
                candidate.measure([sx, sy, sz], visible);
                if candidate.area >= MIN_EXPOSED_FACES
                    && (best.len() < MAX_BRUSHES || candidate.area > best.peek().unwrap().0.area)
                {
                    best.push(Reverse(candidate));
                    if best.len() > MAX_BRUSHES {
                        best.pop();
                    }
                }
            }
        }
    }
    if best.is_empty() {
        return TerrainPlan::default();
    }
    bits.fill(0);
    let mut plan = TerrainPlan {
        bits,
        ..Default::default()
    };
    for Reverse(candidate) in best.into_sorted_vec() {
        let [x, y, z] = candidate.lo;
        let pid = grid.blocks[(y * sz + z) * sx + x] as usize;
        let mats = palette.faces(pid, candidate.variant);
        let [dx, dy, dz] = std::array::from_fn(|i| candidate.hi[i] - candidate.lo[i]);
        let bounds = crate::collision::mc_box_to_source(
            c.min_x as f64 + x as f64,
            c.min_y as f64 + y as f64,
            c.min_z as f64 + z as f64,
            [0., 0., 0., dx as f64, dy as f64, dz as f64],
            origin_mc,
            scale,
        );
        let faces =
            std::array::from_fn(|i| (candidate.sides & (1 << i) != 0).then(|| mats[i].clone()));
        plan.brushes.push(TerrainBrush { bounds, faces });
        candidate.mark(&mut plan.bits, sx, sz);
        plan.blocks += dx * dy * dz;
        plan.exposed_faces += candidate.area;
    }
    plan
}

// A centroid above several columns can lie inside a hill. Move the model's
// reference point *before* writing local SMD coordinates, never the vertices.
pub fn open_origin(p: [f64; 3], brushes: &[TerrainBrush]) -> [f64; 3] {
    let overlaps = |b: &[f64; 6], i: usize| p[i] >= b[i] && p[i] <= b[i + 3];
    if !brushes
        .iter()
        .any(|brush| (0..3).all(|i| overlaps(&brush.bounds, i)))
    {
        return p;
    }
    // Leave the nearest connected stack. Jumping straight to the highest
    // roof in the column would put a cave prop's lighting origin outdoors.
    let mut best = p;
    let mut distance = f64::INFINITY;
    let mut spans = Vec::new();
    for axis in [2, 0, 1] {
        spans.clear();
        for brush in brushes {
            let b = &brush.bounds;
            if (0..3).all(|i| axis == i || overlaps(b, i)) {
                spans.push((b[axis], b[axis + 3]));
            }
        }
        spans.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        let mut start = spans[0].0;
        let mut end = spans[0].1;
        for &(lo, hi) in &spans[1..] {
            if lo <= end + 2.0 {
                end = end.max(hi);
            } else if end < p[axis] {
                (start, end) = (lo, hi);
            } else {
                break;
            }
        }
        for candidate in [end.ceil() + 1.0, start.floor() - 1.0] {
            // The underside of the selection is intentionally invisible.
            if axis == 2 && candidate < 0.0 {
                continue;
            }
            let d = (p[axis] - candidate).abs();
            if d < distance {
                best = p;
                best[axis] = candidate;
                distance = d;
            }
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terrain_origin_stays_in_cave_and_outside_joined_walls() {
        let slab = |z, top| TerrainBrush {
            bounds: [-128., -128., z, 128., 128., top],
            faces: Default::default(),
        };
        let slabs = [slab(96., 128.), slab(24., 48.), slab(0., 24.)];
        assert_eq!(open_origin([0., 0., 24.], &slabs), [0., 0., 49.]);
        assert_eq!(open_origin([0., 0., 72.], &slabs), [0., 0., 72.]);
        assert_eq!(open_origin([0., 0., 97.], &slabs), [0., 0., 95.]);
    }

    #[test]
    fn terrain_modes_respect_profile_and_explicit_choice() {
        let mut c = WorldCoords {
            min_x: 0,
            min_y: 0,
            min_z: 0,
            max_x: 254,
            max_y: 319,
            max_z: 31,
        };
        assert!(!TerrainMode::Auto.enabled("auto", c));
        assert!(TerrainMode::Brushes.enabled("quality", c));
        assert!(TerrainMode::Auto.enabled("large-world", c));
        c.max_x += 1;
        assert!(TerrainMode::Auto.enabled("auto", c));
        assert!(!TerrainMode::Auto.enabled("balanced", c));
        assert!(!TerrainMode::Models.enabled("large-world", c));
    }
}
