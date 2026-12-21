use crate::anvil::VoxelGrid;
use crate::assets::{BiomeColormaps, FaceDir, ResolvedBlockModel};
use crate::atlas::{AnimatedMaterialEntry, RenderBucket, TexRequestKey, TextureAtlas, TILE_NAMES};
use crate::collision::{classify_solid_block, classify_surface_prop, SolidClass};
use crate::mesher::{blend_at, mixed_tint, vegetation_palette, ExtractedFeatures, Vegetation};
use crate::terrain::{BrushFace, TerrainBrush};
use std::collections::{HashMap, HashSet};
use std::path::Path;

pub struct BrushPalette {
    pub(crate) opaque: Vec<bool>,
    // An empty row is ineligible. A single slot is independent of the biome.
    // Only tinted blocks need a slot per biome and retained blend.
    variants: Vec<Vec<Option<usize>>>,
    sets: Vec<[BrushFace; 6]>,
    colors: Vec<Vegetation>,
}

impl BrushPalette {
    pub fn any(&self) -> bool {
        !self.sets.is_empty()
    }

    pub fn eligible(&self, pid: usize) -> bool {
        !self.variants[pid].is_empty()
    }

    pub fn variant(
        &self,
        grid: &VoxelGrid,
        features: &ExtractedFeatures,
        index: usize,
    ) -> Option<usize> {
        let pid = grid.blocks[index] as usize;
        let variants = &self.variants[pid];
        if variants.len() <= 1 {
            return (!variants.is_empty()).then_some(0);
        }

        // Match the indices used by the model mesher, including blends at cell edges.
        let sx = grid.coords.size_x();
        let sz = grid.coords.size_z();
        let (x, y, z) = (index % sx, index / (sx * sz), index / sx % sz);
        let bid = features
            .blends
            .get(&pid)
            .and_then(|blends| {
                let color = blend_at(grid, &self.colors, x, y, z)?;
                blends
                    .binary_search(&color)
                    .ok()
                    .map(|i| self.colors.len() + i)
            })
            .unwrap_or_else(|| grid.get_biome_id(x, y, z));
        variants[bid].map(|_| bid)
    }

    pub fn faces(&self, pid: usize, variant: usize) -> &[BrushFace; 6] {
        &self.sets[self.variants[pid][variant].expect("terrain variant has no material")]
    }
}

#[allow(clippy::too_many_arguments)]
pub fn palette_faces(
    grid: &VoxelGrid,
    models: &[ResolvedBlockModel],
    lookup: &HashMap<TexRequestKey, (String, RenderBucket)>,
    entries: &[AnimatedMaterialEntry],
    category: &str,
    atlas: &TextureAtlas,
    features: &ExtractedFeatures,
    colormaps: Option<&BiomeColormaps>,
) -> BrushPalette {
    let mut tiles: HashMap<&str, HashMap<_, _>> = HashMap::new();
    for (key, (name, bucket)) in lookup {
        if *bucket != RenderBucket::TerrainOpaque
            || !TILE_NAMES.contains(&name.as_str())
            || atlas
                .rects
                .get(key)
                .is_none_or(|rect| rect.bucket != *bucket)
        {
            continue;
        }
        let Some(entry) = entries.iter().find(|e| e.mat_name == *name) else {
            continue;
        };
        let [frame] = entry.frames.as_slice() else {
            continue;
        };
        if entry.unlit_emissive || entry.bucket != *bucket || entry.fps != 0.0 {
            continue;
        }
        tiles.entry(key.tex_ref.as_str()).or_default().insert(
            key.tint_rgb,
            (name.as_str(), [frame.width(), frame.height()]),
        );
    }

    let category = category.trim_matches(['/', '\\']);
    let mut variants = vec![Vec::new(); grid.palette.len()];
    let mut sets = Vec::new();
    let mut indices = HashMap::new();
    let num_biomes = grid.biome_palette.len().max(1);
    for (pid, state) in grid.palette.iter().enumerate() {
        if state.waterlogged
            || !crate::mesher::is_full_opaque_occluder(state)
            || classify_solid_block(state) != SolidClass::FullOpaque
            || state.prop("lit") == Some("true")
            || crate::mesher::block_light_spec(state).is_some()
        {
            continue;
        }
        let Some(ResolvedBlockModel::Elements(elements)) = models.get(pid) else {
            continue;
        };
        let [cube] = elements.as_slice() else {
            continue;
        };
        if cube.from != [0.; 3]
            || cube.to != [16.; 3]
            || cube.rotation.is_some()
            || [cube.rot_x, cube.rot_y, cube.rot_z]
                .iter()
                .any(|r| r % 360 != 0)
            || cube.faces.len() != 6
            || cube.faces.iter().any(|(&dir, f)| {
                f.rotation % 360 != 0
                    || f.uv.is_some_and(|uv| uv != [0., 0., 16., 16.])
                    || f.cullface.is_some_and(|cull| cull != dir)
                    || !tiles.contains_key(f.texture.as_str())
            })
        {
            continue;
        }
        use FaceDir::*;
        let sources = [Up, Down, South, North, West, East].map(|dir| {
            let f = &cube.faces[&dir];
            let source = crate::atlas::tint_source(&state.name, &f.texture, f.tint_index);
            (&tiles[f.texture.as_str()], source)
        });
        let surface = classify_surface_prop(state).as_source_str();
        let blends = features
            .blends
            .get(&pid)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let count = if sources.iter().any(|(_, s)| s.varies()) {
            num_biomes + blends.len()
        } else {
            1
        };
        let mut row: Vec<_> = (0..count)
            .map(|bid| {
                let biome = grid
                    .biome_palette
                    .get(bid)
                    .or_else(|| grid.biome_palette.first())
                    .map(String::as_str)
                    .unwrap_or("minecraft:plains");
                let [up, down, south, north, west, east] = sources.map(|(colors, source)| {
                    let tint = if bid >= num_biomes {
                        mixed_tint(source, blends[bid - num_biomes])
                            .or_else(|| source.resolve(biome, colormaps))
                    } else {
                        source.resolve(biome, colormaps)
                    };
                    colors.get(&tint).copied()
                });
                // A missing isolated tile keeps this variant in the model mesh.
                let faces = [up?, down?, south?, north?, west?, east?];
                let index = indices.entry((surface, faces)).or_insert_with(|| {
                    sets.push(faces.map(|(tile, pixels)| BrushFace {
                        material: format!("{category}/{tile}_{surface}_brush"),
                        pixels,
                    }));
                    sets.len() - 1
                });
                Some(*index)
            })
            .collect();
        if row.iter().all(|v| *v == row[0]) {
            if row[0].is_none() {
                continue;
            }
            row.truncate(1);
            row.shrink_to_fit();
        }
        variants[pid] = row;
    }
    BrushPalette {
        opaque: crate::mesher::palette_occluders(grid, models),
        variants,
        sets,
        colors: vegetation_palette(grid, colormaps),
    }
}

pub fn write_materials(
    brushes: &[TerrainBrush],
    addon_dir: &Path,
    game_dir: Option<&Path>,
) -> Result<(), String> {
    let mut materials = HashSet::new();
    let mut textures = HashSet::new();
    let game_dir = game_dir.filter(|p| !p.as_os_str().is_empty());
    for face in brushes.iter().flat_map(|b| b.faces.iter().flatten()) {
        let material = face.material.as_str();
        if !materials.insert(material) {
            continue;
        }
        let invalid = || format!("Invalid terrain material {material}");
        let (category, stem) = material.rsplit_once('/').ok_or_else(invalid)?;
        let (tile, surface) = stem
            .strip_suffix("_brush")
            .and_then(|s| s.rsplit_once('_'))
            .ok_or_else(invalid)?;
        if !TILE_NAMES.contains(&tile) || category != crate::cli::sanitize_safe_category(category) {
            return Err(invalid());
        }
        // Model tiles clamp both texture axes. Reuse their exact graded mip chain,
        // clearing just CLAMPS and CLAMPT on a separate, repeating brush texture.
        let texture = format!("{category}/{tile}_brush");
        if textures.insert((category, tile)) {
            let src = addon_dir.join(format!("materials/models/{category}/{tile}.vtf"));
            let mut data = std::fs::read(&src).map_err(|e| format!("{}: {e}", src.display()))?;
            if data.len() < 80 || !data.starts_with(b"VTF\0") {
                return Err(format!("Invalid terrain tile {}", src.display()));
            }
            data[20] &= !(0x04 | 0x08);
            for root in std::iter::once(addon_dir).chain(game_dir) {
                crate::atlas::atomic_write_bytes(
                    &root.join(format!("materials/{texture}.vtf")),
                    &data,
                )?;
            }
        }
        for root in std::iter::once(addon_dir).chain(game_dir) {
            crate::compiler::generate_vmt(
                &root.join(format!("materials/{material}.vmt")),
                "LightmappedGeneric",
                &texture,
                surface,
                false,
                false,
                false,
                false,
                false,
            )?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anvil::{BlockState, WorldCoords};
    use crate::assets::{ModelElement, ModelFace};
    use crate::atlas::UvRect;
    use image::{Rgba, RgbaImage};

    fn cube(name: &str) -> ModelElement {
        use FaceDir::*;
        let faces = [Up, Down, South, North, West, East]
            .into_iter()
            .map(|dir| {
                (
                    dir,
                    ModelFace {
                        texture: format!("minecraft:block/{name}"),
                        cullface: Some(dir),
                        rotation: 0,
                        tint_index: None,
                        uv: None,
                    },
                )
            })
            .collect();
        ModelElement {
            from: [0.; 3],
            to: [16.; 3],
            rotation: None,
            faces,
            rot_x: 0,
            rot_y: 0,
            rot_z: 0,
            uvlock: false,
        }
    }

    struct Tiles {
        features: ExtractedFeatures,
        atlas: TextureAtlas,
        lookup: HashMap<TexRequestKey, (String, RenderBucket)>,
        entries: Vec<AnimatedMaterialEntry>,
    }

    impl Tiles {
        fn new(grid: &VoxelGrid, models: &[ResolvedBlockModel]) -> Self {
            let (features, requests) =
                crate::mesher::extract_features_and_requests(grid, models, [0.; 3], 39.37);
            let rect = UvRect {
                bucket: RenderBucket::TerrainOpaque,
                u_min: 0.,
                u_max: 1.,
                v_top: 1.,
                v_bot: 0.,
            };
            let atlas = TextureAtlas {
                image: RgbaImage::from_pixel(32, 16, Rgba([255; 4])),
                width: 32,
                height: 16,
                pad: 0,
                rects: requests.into_iter().map(|k| (k, rect)).collect(),
            };
            let tmp = tempfile::tempdir().unwrap();
            let png = tmp.path().join("atlas.png");
            crate::atlas::save_png_fast(&atlas.image, &png).unwrap();
            let mut lookup = HashMap::new();
            let mut entries = Vec::new();
            crate::atlas::add_terrain_tiles(grid, models, &atlas, &png, &mut lookup, &mut entries)
                .unwrap();

            Self {
                features,
                atlas,
                lookup,
                entries,
            }
        }

        fn palette(&self, grid: &VoxelGrid, models: &[ResolvedBlockModel]) -> BrushPalette {
            palette_faces(
                grid,
                models,
                &self.lookup,
                &self.entries,
                "mc/gm_map",
                &self.atlas,
                &self.features,
                None,
            )
        }
    }

    fn grass_model() -> ResolvedBlockModel {
        let mut grass = cube("grass_block_side");
        grass.faces.get_mut(&FaceDir::Up).unwrap().texture =
            "minecraft:block/grass_block_top".into();
        grass.faces.get_mut(&FaceDir::Down).unwrap().texture = "minecraft:block/dirt".into();
        let mut overlay = cube("grass_block_side_overlay");
        overlay
            .faces
            .retain(|d, _| !matches!(d, FaceDir::Up | FaceDir::Down));
        for face in overlay.faces.values_mut() {
            face.tint_index = Some(0);
        }
        ResolvedBlockModel::Elements(vec![grass, overlay])
    }

    fn grid(names: &[&str], blocks: Vec<u16>) -> VoxelGrid {
        VoxelGrid {
            coords: WorldCoords {
                min_x: -2,
                min_y: 0,
                min_z: 0,
                max_x: blocks.len() as i32 - 3,
                max_y: 0,
                max_z: 0,
            },
            palette: names
                .iter()
                .map(|&name| BlockState::new(name.into(), Default::default()))
                .collect(),
            air_id: 0,
            biome_palette: vec!["minecraft:plains".into()],
            biomes: vec![0; blocks.len()],
            blocks,
            signs: HashMap::new(),
            player_spawn_mc: None,
        }
    }

    #[test]
    fn only_opaque_full_cubes_use_brush_tiles() {
        let mut grid = grid(
            &["air", "stone", "dirt", "oak_planks", "grass_block"],
            vec![1, 2, 3, 4],
        );
        let mut models = vec![
            ResolvedBlockModel::Empty,
            ResolvedBlockModel::Elements(vec![cube("stone")]),
            ResolvedBlockModel::Elements(vec![cube("dirt")]),
            ResolvedBlockModel::Elements(vec![cube("oak_planks")]),
            grass_model(),
        ];
        assert_eq!(
            crate::mesher::optimize_grass_overlay_models(&grid.palette, &mut models),
            1
        );
        let mut tiles = Tiles::new(&grid, &models);
        let palette = tiles.palette(&grid, &models);
        assert!(palette.any());
        assert!(!palette.eligible(0));
        for (index, surface) in ["rock", "dirt", "wood", "grass"].into_iter().enumerate() {
            assert_eq!(palette.variant(&grid, &tiles.features, index), Some(0));
            for side in palette.faces(index + 1, 0) {
                assert_eq!(side.pixels, [32, 16]);
                assert!(side.material.ends_with(&format!("_{surface}_brush")));
            }
        }
        let grass = palette.faces(4, 0);
        assert_ne!(grass[0].material, grass[2].material);
        assert_eq!(
            grass[1].material,
            palette.faces(2, 0)[0].material.replace("_dirt_", "_grass_")
        );

        tiles
            .lookup
            .retain(|key, _| !key.tex_ref.ends_with("grass_block_top"));
        grid.palette[1] = BlockState::new("glowstone".into(), Default::default());
        let ResolvedBlockModel::Elements(dirt) = &mut models[2] else {
            panic!()
        };
        dirt[0].to[1] = 15.;
        let ResolvedBlockModel::Elements(wood) = &mut models[3] else {
            panic!()
        };
        wood[0].faces.get_mut(&FaceDir::North).unwrap().rotation = 90;
        assert!(!tiles.palette(&grid, &models).any());

        // A tile name alone does not guarantee a static, opaque material.
        grid.palette[1] = BlockState::new("stone".into(), Default::default());
        let tile = &tiles.lookup[&TexRequestKey {
            tex_ref: "minecraft:block/stone".into(),
            tint_rgb: None,
        }]
            .0;
        let i = tiles
            .entries
            .iter()
            .position(|e| e.mat_name == *tile)
            .unwrap();
        tiles.entries[i].bucket = RenderBucket::TerrainCutout;
        assert!(!tiles.palette(&grid, &models).eligible(1));
        tiles.entries[i].bucket = RenderBucket::TerrainOpaque;
        tiles.entries[i].frames.push(RgbaImage::new(32, 16));
        assert!(!tiles.palette(&grid, &models).eligible(1));
    }

    #[test]
    fn grass_brushes_use_the_same_blended_top_and_side_tints_as_models() {
        let mut grid = grid(&["air", "grass_block"], vec![1; 4]);
        grid.biome_palette.push("minecraft:desert".into());
        grid.biomes = vec![0, 1]; // Two compact biome cells meeting at world X = 0.
        let mut models = vec![ResolvedBlockModel::Empty, grass_model()];
        crate::mesher::optimize_grass_overlay_models(&grid.palette, &mut models);
        let mut tiles = Tiles::new(&grid, &models);
        let palette = tiles.palette(&grid, &models);
        for (x, red) in [145, 160, 176, 191].into_iter().enumerate() {
            let bid = palette.variant(&grid, &tiles.features, x).unwrap();
            let sides = palette.faces(1, bid);
            let mut checked = 0;
            for (key, (tile, _)) in &tiles.lookup {
                if key.tint_rgb.is_some_and(|rgb| rgb[0] == red) {
                    let i = if key.tex_ref.ends_with("grass_block_top") {
                        0
                    } else {
                        2
                    };
                    assert_eq!(sides[i].material, format!("mc/gm_map/{tile}_grass_brush"));
                    checked += 1;
                }
            }
            assert_eq!(checked, 2);
        }

        // Without the blended side tile, this cell must keep its original model.
        tiles.lookup.retain(|key, _| {
            !key.tex_ref.starts_with(crate::atlas::COMPOSITE_TEX_PREFIX)
                || key.tint_rgb.is_none_or(|rgb| rgb[0] != 160)
        });
        let remaining = tiles.palette(&grid, &models);
        for x in 0..4 {
            let bid = remaining.variant(&grid, &tiles.features, x);
            assert_eq!(bid.is_some(), x != 1);
        }
    }

    #[test]
    fn terrain_terraces_preserve_tunnel_shadow_and_skylight() {
        use crate::mesher::{compute_world_origin_mc, mc_point_to_source};
        const WIDTH: usize = 48;
        let mut g = grid(&["air", "stone"], vec![0; WIDTH * WIDTH * 12]);
        g.coords.min_x = 0;
        g.coords.max_x = 47;
        g.coords.max_z = 47;
        g.coords.max_y = 11;
        for y in 0..12 {
            for z in 0..WIDTH {
                for x in 0..WIDTH {
                    let inset = y / 3 * 4;
                    let hills = inset..WIDTH - inset;
                    let passage = (2..6).contains(&y) && (22..26).contains(&x);
                    let shaft = y >= 6 && (22..26).contains(&x) && (22..26).contains(&z);
                    if hills.contains(&x) && hills.contains(&z) && !passage && !shaft {
                        g.blocks[(y * WIDTH + z) * WIDTH + x] = 1;
                    }
                }
            }
        }
        let models = [
            ResolvedBlockModel::Empty,
            ResolvedBlockModel::Elements(vec![cube("stone")]),
        ];
        let tiles = Tiles::new(&g, &models);
        let palette = tiles.palette(&g, &models);
        let origin = compute_world_origin_mc(&g);
        let plan = crate::terrain::plan(&g, &palette, &tiles.features, None, origin, 39.37);
        // Compare vertical sight lines against voxel columns. This checks direct
        // sky access only, independent of VRAD's indirect bounces and filtering.
        let mut shadowed = 0;
        let mut lit = 0;
        for z in 0..48 {
            for x in 22..26 {
                let p = mc_point_to_source([x as f64 + 0.5, 3.5, z as f64 + 0.5], origin, 39.37);
                let covered = plan.brushes.iter().any(|brush| {
                    let b = brush.bounds;
                    b[5] > f64::from(p[2])
                        && (0..2).all(|a| b[a] < f64::from(p[a]) && f64::from(p[a]) < b[a + 3])
                });
                let expected = (4..12).any(|y| !g.get_block(x, y, z).is_air);
                assert_eq!(covered, expected, "direct sky at {x},3,{z}");
                if covered {
                    shadowed += 1;
                } else {
                    lit += 1;
                }
            }
        }
        assert_eq!((shadowed, lit), (112, 80));
        eprintln!(
            "Terraced tunnel: {} world brushes, {shadowed} blocked sky rays, {lit} open",
            plan.brushes.len()
        );
    }

    #[test]
    fn terrain_budget_only_masks_selected_islands_and_respects_exclusions() {
        use crate::terrain::{plan, MAX_BRUSHES};
        // 400 disjoint 4x4 islands, more candidates than the structural budget.
        let mut grid = grid(
            &["air", "stone"],
            (0..10000)
                .map(|i| u16::from(i % 5 < 4 && (i / 100) % 5 < 4))
                .collect(),
        );
        grid.coords.max_x = grid.coords.min_x + 99;
        grid.coords.max_z = grid.coords.min_z + 99;
        let models = [
            ResolvedBlockModel::Empty,
            ResolvedBlockModel::Elements(vec![cube("stone")]),
        ];
        let mut tiles = Tiles::new(&grid, &models);
        let palette = tiles.palette(&grid, &models);
        let origin = crate::mesher::compute_world_origin_mc(&grid);
        let excluded = 100 * 51 + 51;
        tiles.features.skip_mesh_bits = vec![0; grid.blocks.len().div_ceil(64)];
        tiles.features.skip_mesh_bits[excluded / 64] |= 1 << (excluded % 64);
        let mut terrain = plan(&grid, &palette, &tiles.features, None, origin, 32.);
        assert_eq!(terrain.brushes.len(), MAX_BRUSHES);
        assert!(terrain.blocks < 400 * 16);
        let mut cells = vec![false; grid.blocks.len()];
        for brush in &terrain.brushes {
            let [x0, y0, _, x1, y1, _] = brush.bounds;
            for x in (x0 / 32. + 50.) as usize..(x1 / 32. + 50.) as usize {
                for z in (50. - y1 / 32.) as usize..(50. - y0 / 32.) as usize {
                    let i = z * 100 + x;
                    assert_eq!(grid.blocks[i], 1);
                    assert_ne!(i, excluded);
                    assert!(!cells[i]);
                    cells[i] = true;
                }
            }
        }
        for (i, &covered) in cells.iter().enumerate() {
            assert_eq!(terrain.bits[i / 64] & (1 << (i % 64)) != 0, covered);
        }
        terrain.apply_mesh_mask(&mut tiles.features);
        assert_ne!(
            tiles.features.skip_mesh_bits[excluded / 64] & (1 << (excluded % 64)),
            0
        );
    }

    #[test]
    fn brush_texture_wraps_without_changing_model_tile_or_mips() {
        let temp = tempfile::tempdir().unwrap();
        let addon = temp.path().join("addon");
        let game = temp.path().join("game");
        let category = "mc/gm_map";
        let src = addon.join("materials/models/mc/gm_map/tile_00.vtf");
        let frame = RgbaImage::from_fn(16, 16, |x, y| Rgba([x as u8, y as u8, 32, 255]));
        crate::compiler::write_vtf_frames(&src, &[frame], true).unwrap();
        let mut expected = std::fs::read(&src).unwrap();
        let face = |surface| {
            Some(BrushFace {
                material: format!("{category}/tile_00_{surface}_brush"),
                pixels: [16; 2],
            })
        };
        let brushes = [TerrainBrush {
            bounds: [0., 0., 0., 80., 40., 40.],
            faces: [face("dirt"), face("grass"), face("grass"), None, None, None],
        }];
        write_materials(&brushes, &addon, None).unwrap();
        assert_eq!(std::fs::read(&src).unwrap(), expected);
        assert_eq!(expected[20] & 0x0c, 0x0c);
        expected[20] &= !0x0c;
        let dir = "materials/mc/gm_map";
        assert_eq!(std::fs::read_dir(addon.join(dir)).unwrap().count(), 3);
        let staged = crate::compiler::stage_bsp_materials(&addon, &game, category).unwrap();
        let verify = || {
            let path = game.join(dir);
            assert_eq!(
                std::fs::read(path.join("tile_00_brush.vtf")).unwrap(),
                expected
            );
            for surface in ["dirt", "grass"] {
                let vmt =
                    std::fs::read_to_string(path.join(format!("tile_00_{surface}_brush.vmt")))
                        .unwrap();
                assert!(vmt.contains("LightmappedGeneric"));
                assert!(vmt.contains("\"$basetexture\" \"mc/gm_map/tile_00_brush\""));
                assert!(vmt.contains(&format!("\"$surfaceprop\" \"{surface}\"")));
            }
        };
        verify();
        crate::compiler::cleanup_staged_files(&staged);
        assert!(!game.join(dir).join("tile_00_brush.vtf").exists());
        write_materials(&brushes, &addon, Some(&game)).unwrap();
        verify();
    }
}
