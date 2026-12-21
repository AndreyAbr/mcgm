use super::{local_range, plan_region, visit_region_chunks_opts, SectionBlocks};
use crate::PipelineOptions;
use std::collections::HashSet;
use std::sync::atomic::Ordering;

#[derive(serde::Serialize)]
pub struct Report {
    pub min: [i32; 3],
    pub max: [i32; 3],
    pub size: [usize; 3],
    pub clamped: bool,
    pub grid_bytes: u64,
    pub chunks_requested: usize,
    pub chunks_read: usize,
    pub blocks: usize,
    pub block_states: usize,
    pub signs: usize,
    pub issues: Vec<String>,
}

impl Report {
    pub fn exit_code(&self, strict: bool) -> i32 {
        if self.blocks == 0 || (strict && !self.issues.is_empty()) {
            1
        } else if !self.issues.is_empty() {
            2
        } else {
            0
        }
    }

    pub fn summary(&self, ru: bool) -> String {
        let [x, y, z] = self.size;
        let mib = self.grid_bytes as f64 / 1048576.;
        let mut lines = vec![format!("{x} × {y} × {z}   {:?} → {:?}", self.min, self.max)];
        if self.clamped {
            lines.push(
                if ru {
                    "Область обрезана по лимиту Source."
                } else {
                    "Selection clipped to Source limits."
                }
                .into(),
            );
        }
        let (chunks, blocks, states, signs, memory, errors) = if ru {
            (
                "Прочитано чанков",
                "Блоков без воздуха",
                "Состояний блоков",
                "Табличек",
                "Сетки блоков и биомов",
                "Ошибок чтения",
            )
        } else {
            (
                "Chunks read",
                "Non-air blocks",
                "Block states",
                "Signs",
                "Block and biome grids",
                "Read errors",
            )
        };
        lines.extend([
            format!("{chunks}: {} / {}", self.chunks_read, self.chunks_requested),
            format!(
                "{blocks}: {}   {states}: {}",
                self.blocks, self.block_states
            ),
            format!("{signs}: {}", self.signs),
            format!("{memory}: {mib:.2} MiB"),
            format!("{errors}: {}", self.issues.len()),
        ]);
        if self.blocks == 0 {
            lines.push(
                if ru {
                    "Нет блоков для экспорта. Проверьте координаты и измерение."
                } else {
                    "No blocks to export. Check coordinates and dimension."
                }
                .into(),
            );
        }
        lines.extend(self.issues.iter().take(5).cloned());
        lines.join("\n")
    }
}

pub fn analyze(opts: &PipelineOptions) -> Result<Report, String> {
    let requested = opts.effective_coords();
    let plan = plan_region(&opts.world_dir, &opts.dimension, requested, opts.scale)?;
    let c = plan.coords;
    let cells =
        |lo: i32, hi: i32, step: i32| (hi.div_euclid(step) - lo.div_euclid(step) + 1) as u64;
    let biomes =
        cells(c.min_x, c.max_x, 4) * cells(c.min_y, c.max_y, 4) * cells(c.min_z, c.max_z, 4);
    let mut report = Report {
        min: [c.min_x, c.min_y, c.min_z],
        max: [c.max_x, c.max_y, c.max_z],
        size: [c.size_x(), c.size_y(), c.size_z()],
        clamped: c != requested,
        grid_bytes: (plan.total_voxels as u64 + biomes) * 2,
        chunks_requested: (cells(c.min_x, c.max_x, 16) * cells(c.min_z, c.max_z, 16)) as usize,
        chunks_read: 0,
        blocks: 0,
        block_states: 0,
        signs: 0,
        issues: Vec::new(),
    };
    let cancelled = || {
        opts.cancel_flag
            .as_ref()
            .is_some_and(|f| f.load(Ordering::Relaxed))
    };
    let mut states = HashSet::new();
    let mut used: Vec<bool> = Vec::new();
    for path in plan.mca_paths {
        if cancelled() {
            break;
        }
        visit_region_chunks_opts(&path, c, false, &mut report.issues, |chunk| {
            if cancelled() {
                return false;
            }
            report.chunks_read += 1;
            report.signs += chunk
                .signs
                .iter()
                .filter(|s| c.contains(s.x, s.y, s.z))
                .count();
            let xs = local_range(c.min_x, c.max_x, chunk.chunk_x);
            let zs = local_range(c.min_z, c.max_z, chunk.chunk_z);
            used.clear();
            used.resize(chunk.local_palette.len(), false);
            for section in chunk.sections {
                match section.block_indices {
                    SectionBlocks::Uniform(id) => {
                        let i = id as usize;
                        if !chunk.local_palette[i].is_air {
                            let y_cnt = local_range(c.min_y, c.max_y, section.sec_y).len();
                            report.blocks += y_cnt * zs.len() * xs.len();
                            used[i] = true;
                        }
                    }
                    SectionBlocks::Dense(block_indices) => {
                        for y in local_range(c.min_y, c.max_y, section.sec_y) {
                            for z in zs.clone() {
                                let start = y * 256 + z * 16;
                                for &id in &block_indices[start + xs.start..start + xs.end] {
                                    let i = id as usize;
                                    if !chunk.local_palette[i].is_air {
                                        report.blocks += 1;
                                        used[i] = true;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            for (state, &seen) in chunk.local_palette.into_iter().zip(used.iter()) {
                if seen {
                    states.insert(state.canonical_key);
                }
            }
            true
        });
    }
    if cancelled() {
        return Err("__CANCELLED__".into());
    }
    report.block_states = states.len();
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anvil::WorldCoords;

    #[test]
    fn empty_selection_counts_cells_across_zero_and_clips_to_source() {
        let world = tempfile::tempdir().unwrap();
        std::fs::create_dir(world.path().join("region")).unwrap();
        let mut opts = PipelineOptions {
            world_dir: world.path().to_owned(),
            coords: WorldCoords {
                min_x: -1,
                min_y: -1,
                min_z: -1,
                max_x: 0,
                max_y: 0,
                max_z: 0,
            },
            scale: 39.37,
            ..Default::default()
        };
        let empty = analyze(&opts).unwrap();
        assert_eq!(empty.size, [2; 3]);
        assert_eq!(empty.grid_bytes, 32);
        assert_eq!((empty.chunks_requested, empty.chunks_read), (4, 0));
        assert!(empty.issues.is_empty());
        assert_eq!(empty.exit_code(false), 1);

        opts.full_height = true;
        let full = analyze(&opts).unwrap();
        assert_eq!(full.min, [-1, -64, -1]);
        assert_eq!(full.max, [0, 319, 0]);
        assert_eq!(full.size, [2, 384, 2]);
        assert_eq!(full.grid_bytes, (2 * 384 * 2 + 2 * 96 * 2) * 2);
        assert!(!full.clamped);

        opts.full_height = false;
        opts.coords.min_x = -400;
        opts.coords.max_x = 400;
        let clipped = analyze(&opts).unwrap();
        assert!(clipped.clamped);
        assert_eq!(clipped.size, [800, 2, 2]);
        opts.cancel_flag = Some(std::sync::Arc::new(std::sync::atomic::AtomicBool::new(
            true,
        )));
        assert_eq!(analyze(&opts).err().as_deref(), Some("__CANCELLED__"));
    }

    #[test]
    fn analysis_does_not_start_other_commands() {
        use clap::Parser;
        for flag in [
            "--gui",
            "--auto-start",
            "--check-env",
            "--detect-tools",
            "--list-instances",
        ] {
            assert!(crate::cli::CliArgs::try_parse_from(["mcgm", "--analyze", flag]).is_err());
        }
    }
}
