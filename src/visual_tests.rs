use crate::anvil::{BlockState, VoxelGrid, WorldCoords};
use crate::assets::{FaceDir, ModelElement, ModelFace, ResolvedBlockModel};
use crate::atlas::{
    classify_texture_bucket, RenderBucket, SignAtlas, TexRequestKey, TextureAtlas, UvRect,
};
use crate::mesher::{extract_features_and_requests, mesh_world_chunks_with_chunk_size, MeshTri};
use image::{Rgba, RgbaImage};
use std::collections::HashMap;

fn element(texture: &str, from: [f32; 3], to: [f32; 3]) -> ModelElement {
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
                texture: texture.into(),
                rotation: 0,
                tint_index: None,
                cullface: None,
            },
        )
    })
    .collect();
    ModelElement {
        from,
        to,
        rotation: None,
        faces,
        rot_x: 0,
        rot_y: 0,
        rot_z: 0,
        uvlock: false,
    }
}

fn world(name: &str, width: i32, blocks: Vec<u16>) -> VoxelGrid {
    let height = blocks.len() as i32 / width;
    VoxelGrid {
        coords: WorldCoords {
            min_x: -2,
            max_x: width - 3,
            min_y: 0,
            max_y: height - 1,
            min_z: 0,
            max_z: 0,
        },
        palette: vec![
            BlockState::new("air".into(), Default::default()),
            BlockState::new(name.into(), Default::default()),
        ],
        air_id: 0,
        biomes: vec![0; blocks.len()],
        blocks,
        biome_palette: vec!["minecraft:plains".into()],
        signs: HashMap::new(),
        player_spawn_mc: None,
    }
}

fn mesh(
    grid: &VoxelGrid,
    parts: Vec<ModelElement>,
    bucket: RenderBucket,
    ao: bool,
    cs: usize,
) -> Vec<MeshTri> {
    let models = [
        ResolvedBlockModel::Empty,
        ResolvedBlockModel::Elements(parts),
    ];
    let (mut features, keys) = extract_features_and_requests(grid, &models, [0.; 3], 1.);
    features.ambient_occlusion = ao;
    let rects = keys
        .into_iter()
        .map(|k: TexRequestKey| {
            // Encode tint in U to verify the material actually used by the mesh.
            let u = k.tint_rgb.map_or(0., |c| f32::from(c[0]) / 256.);
            (
                k,
                UvRect {
                    bucket,
                    u_min: u,
                    u_max: u,
                    v_top: 1.,
                    v_bot: 0.,
                },
            )
        })
        .collect();
    let atlas = TextureAtlas {
        width: 1,
        height: 1,
        image: RgbaImage::new(1, 1),
        rects,
        pad: 0,
    };
    let signs = SignAtlas {
        image: RgbaImage::new(1, 1),
        rects: HashMap::new(),
    };
    mesh_world_chunks_with_chunk_size(
        grid,
        &models,
        &atlas,
        &signs,
        &features,
        [-2., 0., 0.],
        1.,
        cs,
    )
    .into_iter()
    .flat_map(|c| c.solid_tris.into_iter().chain(c.translucent_tris))
    .collect()
}

#[test]
fn vegetation_blends_across_negative_coordinates_and_chunk_edges() {
    let mut grid = world("grass_block", 4, vec![1; 4]);
    grid.biome_palette.push("minecraft:desert".into());
    grid.biomes = vec![0, 1]; // Two 4x4x4 cells separated by x=0.
    for (name, tex, expected) in [
        ("grass_block", "grass_block_top", [145, 160, 176, 191]),
        ("oak_leaves", "oak_leaves", [119, 137, 156, 174]),
        ("spruce_leaves", "spruce_leaves", [97; 4]),
    ] {
        grid.palette[1] = BlockState::new(name.into(), Default::default());
        let mut top = element(tex, [0.; 3], [16.; 3]);
        top.faces.retain(|d, _| *d == FaceDir::Up);
        for size in [1, 2, 4] {
            let triangles = mesh(
                &grid,
                vec![top.clone()],
                RenderBucket::TerrainOpaque,
                false,
                size,
            );
            assert_eq!(triangles.len(), 8);
            for t in triangles {
                let x = (t.pos.iter().map(|p| p[0]).sum::<f32>() / 3.) as usize;
                assert_eq!((t.uv[0][0] * 256.) as u8, expected[x]);
            }
        }
    }
}

#[test]
fn stair_and_fence_contacts_preserve_exposed_surfaces() {
    let cube = |lo, hi| element("oak_planks", lo, hi);
    for (name, mut parts) in [
        (
            "oak_stairs",
            vec![cube([0.; 3], [16., 8., 16.]), cube([0., 8., 8.], [16.; 3])],
        ),
        (
            "oak_fence",
            vec![
                cube([6., 0., 6.], [10., 16., 10.]),
                cube([10., 6., 7.], [16., 9., 9.]),
            ],
        ),
    ] {
        if name == "oak_fence" {
            parts[1].rot_y = 90;
        }
        let grid = world(name, 1, vec![1]);
        let opaque = mesh(&grid, parts.clone(), RenderBucket::TerrainOpaque, false, 1);
        let cutout = mesh(&grid, parts, RenderBucket::TerrainCutoutCull, false, 1);
        assert_eq!(opaque.len(), 20, "{name}");
        assert_eq!(cutout.len(), 22, "{name}");
    }
}

#[test]
fn glass_alpha_and_double_sided_sheet() {
    let mut img = RgbaImage::from_pixel(16, 16, Rgba([255, 255, 255, 0]));
    img.put_pixel(0, 0, Rgba([255; 4]));
    assert_eq!(
        classify_texture_bucket("minecraft:block/glass", &img),
        RenderBucket::TerrainCutoutCull
    );
    for x in 0..16 {
        img.put_pixel(x, 1, Rgba([255, 255, 255, 130]));
    }
    let bucket = classify_texture_bucket("minecraft:block/glass", &img);
    assert_eq!(bucket, RenderBucket::TerrainTranslucent);
    let mut sheet = element("glass", [0., 0., 8.], [16., 16., 8.]);
    sheet
        .faces
        .retain(|d, _| matches!(d, FaceDir::North | FaceDir::South));
    let triangles = mesh(
        &world("glass_pane", 1, vec![1]),
        vec![sheet],
        bucket,
        true,
        1,
    );
    assert_eq!(triangles.len(), 2);
    assert!(triangles
        .iter()
        .all(|t| t.material == "terrain_glass_sheet"));
}

#[test]
fn ao_darkens_nearby_opaque_faces_without_extra_triangles() {
    let grid = world("stone", 2, vec![1, 1, 0, 1]);
    let parts = vec![element("stone", [0.; 3], [16.; 3])];
    let regular = mesh(&grid, parts.clone(), RenderBucket::TerrainOpaque, false, 1);
    let shaded = mesh(&grid, parts, RenderBucket::TerrainOpaque, true, 1);
    assert_eq!(regular.len(), shaded.len());
    assert!(regular.iter().all(|t| t.material == "terrain_opaque"));
    assert!(shaded.iter().any(|t| t.material == "terrain_ao_light"));
    assert!(shaded.iter().any(|t| t.material == "terrain_opaque"));
}

#[test]
fn compact_and_dense_biome_grids_match_at_four_way_boundaries() {
    let mut grid = world("grass_block", 4, vec![1; 16]);
    grid.coords.max_y = 0;
    grid.coords.min_z = -2;
    grid.coords.max_z = 1;
    grid.biome_palette
        .extend(["desert".into(), "forest".into(), "badlands".into()]);
    grid.biomes = vec![0, 1, 2, 3];
    let mut top = element("grass_block_top", [0.; 3], [16.; 3]);
    top.faces.retain(|d, _| *d == FaceDir::Up);
    let render = |g: &VoxelGrid| {
        let mut data = mesh(g, vec![top.clone()], RenderBucket::TerrainOpaque, false, 2)
            .into_iter()
            .map(|t| {
                let x = t.pos.iter().map(|p| p[0]).sum::<f32>() / 3.;
                let z = -t.pos.iter().map(|p| p[1]).sum::<f32>() / 3.;
                (
                    x.floor() as i32,
                    z.floor() as i32,
                    (t.uv[0][0] * 256.) as u8,
                )
            })
            .collect::<Vec<_>>();
        data.sort_unstable();
        data
    };
    let compact = render(&grid);
    grid.biomes = vec![0, 0, 1, 1, 0, 0, 1, 1, 2, 2, 3, 3, 2, 2, 3, 3];
    assert_eq!(compact.len(), 32);
    assert_eq!(compact, render(&grid));
}

#[test]
fn adjacent_stairs_and_fences_across_chunks() {
    let part = |lo, hi| element("oak_planks", lo, hi);
    for (name, parts, expected) in [
        (
            "oak_stairs",
            vec![part([0.; 3], [16., 8., 16.]), part([0., 8., 8.], [16.; 3])],
            20 * 32 - 8 * 31,
        ),
        (
            "oak_fence",
            vec![
                part([6., 0., 6.], [10., 16., 10.]),
                part([10., 6., 7.], [16., 9., 9.]),
                part([0., 6., 7.], [6., 9., 9.]),
            ],
            30 * 32 - 4 * 31,
        ),
    ] {
        let grid = world(name, 32, vec![1; 32]);
        let tris = mesh(&grid, parts.clone(), RenderBucket::TerrainOpaque, false, 16);
        let split = mesh(&grid, parts.clone(), RenderBucket::TerrainOpaque, true, 1);
        assert_eq!(split.len(), tris.len());
        let single = mesh(
            &world(name, 1, vec![1]),
            parts.clone(),
            RenderBucket::TerrainOpaque,
            false,
            1,
        );
        let cutout = mesh(
            &grid,
            parts.clone(),
            RenderBucket::TerrainCutoutCull,
            false,
            16,
        );
        let one_cutout = mesh(
            &world(name, 1, vec![1]),
            parts,
            RenderBucket::TerrainCutoutCull,
            false,
            1,
        );
        assert_eq!(cutout.len(), one_cutout.len() * 32);
        assert_eq!(single.len(), if name == "oak_stairs" { 20 } else { 30 });
        assert_eq!(tris.len(), expected);
    }
}

#[test]
fn fence_contacts_keep_partial_faces_and_gaps() {
    let grid = world("oak_fence", 2, vec![1, 1]);
    let arm = |from, to| element("oak_planks", from, to);
    for (left, expected) in [
        // Overlap by one pixel, neither side covers the other.
        (arm([0., 7., 7.], [6., 10., 9.]), 4),
        // Only the smaller west face is hidden.
        (arm([0., 7., 7.], [6., 9., 9.]), 2),
        // Both caps must remain when a pack leaves a small gap.
        (arm([0.25, 6., 7.], [6., 9., 9.]), 4),
    ] {
        let parts = vec![arm([10., 6., 7.], [16., 9., 9.]), left];
        let tris = mesh(&grid, parts, RenderBucket::TerrainOpaque, false, 1);
        let caps: Vec<_> = tris
            .iter()
            .filter(|t| t.pos.iter().all(|p| (p[0] - 1.).abs() < 0.02))
            .collect();
        assert_eq!(caps.len(), expected);
        if expected == 2 {
            assert!(caps.iter().any(|t| t.pos.iter().any(|p| p[2] == 6. / 16.)));
        }
    }
}

#[test]
fn dense_stone_with_cavity() {
    let n = 16usize;
    let mut grid = world("stone", n as i32, vec![1; n * n * n]);
    grid.coords.max_y = n as i32 - 1;
    grid.coords.max_z = n as i32 - 1;
    grid.blocks[(8 * n + 8) * n + 8] = 0;
    let parts = vec![element("stone", [0.; 3], [16.; 3])];
    for chunk_size in [8, 16] {
        let tris = mesh(
            &grid,
            parts.clone(),
            RenderBucket::TerrainOpaque,
            true,
            chunk_size,
        );
        // The export omits the underside. All six walls of the cavity remain.
        assert_eq!(tris.len(), 2 * (5 * n * n + 6));
        let cavity = tris.iter().filter(|t| {
            t.pos
                .iter()
                .flatten()
                .all(|v| (8.0..=9.0).contains(&v.abs()))
        });
        assert_eq!(cavity.count(), 12);
    }
}
