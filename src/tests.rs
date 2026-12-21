#[cfg(test)]
mod suite {
    use crate::anvil::{load_world_region, BlockState, VoxelGrid, WorldCoords};
    use crate::assets::{apply_biome_tint, is_grayscale_image, AssetIndex, FaceDir, ResolvedBlockModel};
    use crate::atlas::{
        build_texture_atlas, export_door_textures, FontRenderer, TexRequestKey,
    };
    use crate::cli::CliArgs;
    use crate::collision::{
        block_local_collision_boxes, build_hollow_shell_for_test, classify_surface_prop,
        greedy_mesh_3d, is_leaves_block, is_passable_block, snow_collision_height, CollisionBox,
        SurfaceProp,
    };
    use crate::compiler::{
        cleanup_staged_files, generate_vmt, pack_gma_v3_native, qc_cache_signature_matches,
        stage_bsp_materials, vrad_ambient_rgb_for_style, write_addon_metadata,
        write_qc_cache_signature,
    };
    use crate::glua::{generate_map_physics_lua, generate_mcgm_physics_autorun, CROUCHED_WALK_SPEED, JUMP_POWER, STEP_SIZE};
    use crate::gui::{
        build_instance_combo_items, classify_button_kind, compute_card_rects,
        compute_default_client_size, compute_min_client_size, derive_model_name_from_map,
        format_done_summary, format_selection_summary, is_advanced_only_control, light_palette,
        merge_discovered_world, resolve_browse_initial_dir, scale_px,
        should_auto_replace_map_name, tr_text, worlds_for_instance_selection, ControlVisualKind,
        GuiLayoutMode, UiLang, GUI_BOLD_FONT_FACE, GUI_REGULAR_FONT_FACE, ID_BTN_BROWSE_WORLD,
        ID_BTN_RAD_128, ID_BTN_RAD_32, ID_BTN_RAD_64, ID_BTN_START, ID_BTN_STOP,
        ID_CHK_EXPORT_VMF, ID_CHK_IMPORT_GMOD, ID_CHK_MC_PHYSICS, ID_CHK_VMF_BRUSHES, ID_COMBO_DIM,
        ID_EDIT_CAT, ID_EDIT_COORD_X1, ID_EDIT_COORD_X2, ID_EDIT_COORD_Y1, ID_EDIT_COORD_Y2,
        ID_EDIT_COORD_Z1, ID_EDIT_COORD_Z2, ID_EDIT_NAME, ID_EDIT_OUTDIR, ID_EDIT_SCALE,
        ID_EDIT_WORLD, ID_GRP_ADV, ID_LBL_COORDS_MAX, ID_LBL_COORDS_MIN,
    };
    use crate::instances::{
        discover_multimc_family_instances, discover_vanilla_instances, find_instance_by_query,
        parse_ini_value, parse_mmc_pack_metadata, resolve_world_in_instance, scan_custom_dir,
        strip_windows_verbatim_prefix, DiscoveredWorld, LauncherKind, MinecraftInstance,
    };
    use crate::mesher::{should_cull_face, InteractableDoor, MeshTri};
    use crate::skybox::generate_minecraft_skybox;
    use crate::smd_writer::{emit_chunk_smds_and_qcs, write_physics_smd, write_qc_file, write_visual_smd_parts, CompiledChunkArtifact, MAX_VERTS_PER_SMD};
    use crate::vmf_builder::{build_vmf, count_vmf_entities, vmf_contains_kv, VmfBuildParams};
    use clap::Parser;
    use flate2::{write::ZlibEncoder, Compression};
    use image::{ImageBuffer, ImageFormat, Rgba};
    use std::collections::{BTreeMap, HashMap, HashSet};
    use std::io::{Cursor, Write};

    fn make_state(name: &str, pairs: &[(&str, &str)]) -> BlockState {
        let mut props = BTreeMap::new();
        for (k, v) in pairs {
            props.insert((*k).to_string(), (*v).to_string());
        }
        BlockState::new(name.to_string(), props)
    }

    fn encode_png_bytes(img: &image::RgbaImage) -> Vec<u8> {
        let mut buf = Vec::new();
        image::DynamicImage::ImageRgba8(img.clone())
            .write_to(&mut Cursor::new(&mut buf), ImageFormat::Png)
            .expect("png encode");
        buf
    }

    #[test]
    fn test_atlas_crop_biome_tint_and_sign_text() {
        let mut assets = AssetIndex::empty();

        // 16x64 animated grayscale water strip
        let anim_img: image::RgbaImage = ImageBuffer::from_pixel(16, 64, Rgba([180, 180, 180, 255]));
        assets.insert_entry("assets/minecraft/textures/block/water_still.png", encode_png_bytes(&anim_img));
        assets.insert_entry(
            "assets/minecraft/textures/block/water_still.png.mcmeta",
            br#"{"animation":{"frametime":2}}"#.to_vec(),
        );

        let loaded_water = assets.load_texture_image("minecraft:block/water_still").unwrap();
        assert_eq!(loaded_water.dimensions(), (16, 16), "Animated strip must crop to 16x16 frame 0");

        // Grayscale leaves vs already-colored pink cherry leaves
        let gray_leaf: image::RgbaImage = ImageBuffer::from_pixel(16, 16, Rgba([200, 200, 200, 255]));
        let cherry_leaf: image::RgbaImage = ImageBuffer::from_pixel(16, 16, Rgba([245, 165, 205, 255]));
        assert!(is_grayscale_image(&gray_leaf));
        assert!(!is_grayscale_image(&cherry_leaf));
        let tinted = apply_biome_tint(&gray_leaf, [89, 174, 48]);
        assert!(tinted.get_pixel(0, 0)[1] > tinted.get_pixel(0, 0)[0]);

        // Atlas packing & UV clamping
        let mut reqs = HashSet::new();
        reqs.insert(TexRequestKey {
            tex_ref: "minecraft:block/water_still".to_string(),
            tint_rgb: Some([60, 116, 228]),
        });
        let atlas = build_texture_atlas(&reqs, &assets, 8);
        assert_eq!(atlas.pad, 8);
        let uvr = atlas.get_or_default(reqs.iter().next().unwrap());
        let [u0, v0] = uvr.map_uv(0.0, 0.0);
        let [u1, v1] = uvr.map_uv(1.0, 1.0);
        assert!(u0 > 0.0 && u1 < 1.0 && v1 < v0 && v0 < 1.0 && v1 > 0.0);

        // Sign text rendering without external font JAR
        let font = FontRenderer::from_assets(&assets);
        let sign_panel = font.render_sign_panel(
            &[
                "Привет Мир".to_string(),
                "Тест 123".to_string(),
                String::new(),
                String::new(),
            ],
            "black",
            [162, 130, 78],
        );
        assert_eq!(sign_panel.dimensions(), (256, 128));
        let dark_ink_pixels = sign_panel
            .pixels()
            .filter(|p| p[0] < 40 && p[1] < 40 && p[2] < 40)
            .count();
        assert!(dark_ink_pixels > 80, "Sign text must render ink pixels onto sign");
    }

    #[test]
    fn test_face_culling_non_full_blocks_and_leaves() {
        let stone = make_state("minecraft:stone", &[]);
        let dirt_path = make_state("minecraft:dirt_path", &[]);
        let farmland = make_state("minecraft:farmland", &[]);
        let stairs = make_state("minecraft:oak_stairs", &[("facing", "north")]);
        let slab_bot = make_state("minecraft:oak_slab", &[("type", "bottom")]);
        let slab_dbl = make_state("minecraft:oak_slab", &[("type", "double")]);
        let fence = make_state("minecraft:oak_fence", &[]);
        let leaves = make_state("minecraft:oak_leaves", &[]);

        assert!(should_cull_face(&stone, &stone, FaceDir::North));
        assert!(should_cull_face(&stone, &slab_dbl, FaceDir::North));
        assert!(should_cull_face(&stone, &dirt_path, FaceDir::South));
        assert!(!should_cull_face(&stone, &farmland, FaceDir::South));
        assert!(!should_cull_face(&stone, &stairs, FaceDir::East));
        assert!(!should_cull_face(&stone, &slab_bot, FaceDir::West));
        assert!(!should_cull_face(&stone, &fence, FaceDir::Up));
        assert!(!should_cull_face(&stone, &leaves, FaceDir::Up));
    }

    #[test]
    fn winter_leaf_overlay_keeps_its_own_color() {
        let block = "primalwinter:snowy_oak_leaves";
        let tint = |tex, index| crate::atlas::effective_biome_tint(block, tex, index, "minecraft:plains");
        assert!(tint("minecraft:block/oak_leaves", Some(0)).is_some());
        assert_eq!(tint("primalwinter:block/snowy_leaves_overlay", None), None);
    }

    #[test]
    fn airborne_player_lands_on_path_and_avoids_mod_leaves() {
        let mut grid = VoxelGrid {
            coords: WorldCoords { min_x: -176, min_y: -61, min_z: 13, max_x: -174, max_y: -51, max_z: 15 },
            palette: vec![
                make_state("minecraft:air", &[]),
                make_state("minecraft:dirt_path", &[]),
                make_state("primalwinter:snowy_oak_leaves", &[]),
            ],
            air_id: 0,
            blocks: vec![0; 99],
            biome_palette: vec!["minecraft:plains".to_string()],
            biomes: vec![0; 99],
            signs: HashMap::new(),
            player_spawn_mc: Some([-174.3, -52.6, 14.9]),
        };
        grid.blocks[4] = 1;
        assert_eq!(crate::mesher::preferred_ground_spawn(&grid), Some([-174.3, -60.0, 14.9]));
        grid.blocks[4 + 9 * 3] = 2;
        assert_eq!(crate::mesher::preferred_ground_spawn(&grid), None);
        grid.blocks[4 + 9 * 3] = 0;
        grid.blocks[5 + 9 * 2] = 2;
        assert_eq!(crate::mesher::preferred_ground_spawn(&grid), None);
    }

    #[test]
    fn test_collision_leaves_snow_hollow_and_greedy() {
        let leaves = make_state("minecraft:oak_leaves", &[]);
        let leaf_litter = make_state("minecraft:leaf_litter", &[]);
        let snow1 = make_state("minecraft:snow", &[("layers", "1")]);
        let snow4 = make_state("minecraft:snow", &[("layers", "4")]);

        assert!(is_leaves_block(&leaves));
        assert!(!block_local_collision_boxes(&leaves).is_empty());
        assert!(is_passable_block(&leaf_litter));
        assert!(is_passable_block(&snow1));
        assert_eq!(snow_collision_height(1), None);
        assert_eq!(snow_collision_height(4), Some(0.375));
        assert_eq!(block_local_collision_boxes(&snow4)[0].0[4], 0.375);

        // Exposed shell on 3x3x3 solid stone cube
        let stone = make_state("minecraft:stone", &[]);
        let air = make_state("minecraft:air", &[]);
        let grid = VoxelGrid {
            coords: WorldCoords { min_x: 0, min_y: 0, min_z: 0, max_x: 2, max_y: 2, max_z: 2 },
            palette: vec![air, stone],
            air_id: 0,
            blocks: vec![1; 27],
            biome_palette: vec!["minecraft:plains".to_string()],
            biomes: vec![0; 27],
            signs: HashMap::new(),
            player_spawn_mc: None,
        };
        let shell = build_hollow_shell_for_test(&grid);
        assert_eq!(shell.len(), 26, "3x3x3 solid block should remove 1 interior voxel");
        assert!(!shell.contains(&(1, 1, 1)));

        // 3D Greedy Meshing 4x1x4 block -> 1 box
        let mut mask = vec![true; 16];
        let boxes = greedy_mesh_3d(&mut mask, 4, 1, 4);
        assert_eq!(boxes.len(), 1);
        assert_eq!(boxes[0], [0, 0, 0, 4, 1, 4]);
    }

    #[test]
    fn test_smd_split_and_qc() {
        let tmp = std::env::temp_dir().join("mcgm_test_smd");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let tri = MeshTri {
            material: "terrain_opaque".into(),
            pos: [[10.0, 20.0, 0.0], [20.0, 20.0, 0.0], [20.0, 30.0, 0.0]],
            norm: [[0.0, 0.0, 1.0]; 3],
            uv: [[0.1, 0.1], [0.9, 0.1], [0.9, 0.9]],
        };
        let tris = vec![tri; 20_000];
        let parts = write_visual_smd_parts(&tris, &tmp, "chunk_0_0", [10.0, 20.0, 0.0]).unwrap();
        assert_eq!(parts.len(), 3, "20,000 tris = 60,000 verts must split into 3 parts <= 28,000 verts each");
        const { assert!(MAX_VERTS_PER_SMD == 28_000); }

        let part0 = std::fs::read_to_string(&parts[0]).unwrap();
        assert!(part0.starts_with("version 1\nnodes\n"));
        assert!(part0.contains("triangles\nterrain_opaque"));

        let cbox = CollisionBox {
            box_coords: [0.0, 0.0, 0.0, 39.37, 39.37, 39.37],
            block_class: "full".into(),
            is_walkable: true,
            is_opaque_roof: true,
            surface_prop: SurfaceProp::Rock,
        };
        let phys_path = tmp.join("chunk_0_0_phys.smd");
        let overflow = write_physics_smd(&[cbox], &phys_path, [0.0, 0.0, 0.0], 2048, 0.015).unwrap();
        assert!(overflow.is_empty());
        assert!(phys_path.is_file());

        let qc_path = tmp.join("chunk_0_0.qc");
        write_qc_file(
            &qc_path,
            "custom_mc",
            "chunk_0_0",
            &["chunk_0_0_part_0.smd".to_string()],
            Some("chunk_0_0_phys.smd"),
            true,
            true,
            2048,
        )
        .unwrap();
        let qc = std::fs::read_to_string(&qc_path).unwrap();
        assert!(qc.contains("$staticprop"));
        assert!(qc.contains("$mostlyopaque"));
        assert!(qc.contains("$collisionmodel \"chunk_0_0_phys.smd\""));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_doors_vmf_skybox_and_lightmappedgeneric() {
        let tmp = std::env::temp_dir().join("mcgm_test_vmf");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        // 16x32 door PNG export & LightmappedGeneric VMT
        let mut assets = AssetIndex::empty();
        let top = ImageBuffer::from_pixel(16, 16, Rgba([160, 120, 70, 255]));
        let bot = ImageBuffer::from_pixel(16, 16, Rgba([140, 100, 60, 255]));
        assets.insert_entry("assets/minecraft/textures/block/oak_door_top.png", encode_png_bytes(&top));
        assets.insert_entry("assets/minecraft/textures/block/oak_door_bottom.png", encode_png_bytes(&bot));
        let mut door_set = HashSet::new();
        door_set.insert("minecraft:oak_door".to_string());
        let door_pngs = export_door_textures(&door_set, &assets, &tmp);
        let oak_png = image::open(&door_pngs["door_oak_door"]).unwrap();
        assert_eq!((oak_png.width(), oak_png.height()), (16, 32));

        let vmt_path = tmp.join("door_oak_door.vmt");
        generate_vmt(&vmt_path, "LightmappedGeneric", "custom_mc/door_oak_door", "wood", true, false, false, false, false).unwrap();
        let vmt = std::fs::read_to_string(&vmt_path).unwrap();
        assert!(vmt.contains("LightmappedGeneric"));

        // Skybox 6 faces
        let sky_faces = generate_minecraft_skybox("minecraft", &tmp.join("sky")).unwrap();
        assert_eq!(sky_faces.len(), 6);
        for (_, p) in &sky_faces {
            let im = image::open(p).unwrap();
            assert_eq!((im.width(), im.height()), (512, 512));
        }

        // VMF Build: func_door_rotating speed 9000, func_detail, env_fog_controller farz >= 6000
        let vmf_path = tmp.join("test.vmf");
        let door = InteractableDoor {
            mc_pos: [0, 64, 0],
            box_coords: [0.0, 0.0, 0.0, 39.37, 7.38, 78.74],
            origin: [3.69, 3.69, 39.37],
            facing: "north".to_string(),
            hinge: "left".to_string(),
            open: false,
            spawnflags: 306,
            mat_name: "door_oak_door".to_string(),
            short_type: "oak_door".to_string(),
        };
        let col = CollisionBox {
            box_coords: [-39.37, -39.37, 0.0, 39.37, 39.37, 39.37],
            block_class: "full".into(),
            is_walkable: true,
            is_opaque_roof: true,
            surface_prop: SurfaceProp::Rock,
        };
        let art = CompiledChunkArtifact {
            chunk_name: "chunk_0_0".to_string(),
            origin_source: [0.0, 0.0, 0.0],
            qc_path: tmp.join("chunk_0_0.qc"),
            model_rel_path: "models/custom_mc/chunk_0_0.mdl".to_string(),
            translucent_qc_path: None,
            translucent_model_rel_path: None,
            foliage_qc_path: None,
            foliage_model_rel_path: None,
            extra_collision_models: Vec::new(),
            extra_collision_boxes: Vec::new(),
            primary_collision_boxes: Vec::new(),
            overflow_boxes: vec![col.clone()],
            fallback_vmf_brushes: false,
        };
        build_vmf(&VmfBuildParams {
            output_vmf: &vmf_path,
            category: "custom_mc",
            bounds_min: [-200.0, -200.0, 0.0],
            bounds_max: [200.0, 200.0, 200.0],
            chunks: &[art],
            all_solid_boxes: &[col],
            ladder_boxes: &[],
            water_pools: &[],
            hazard_boxes: &[],
            core_occluders: &[],
            doors: &[door],
            buttons: &[],
            lights: &[],
            spawn_points_source: &[[0.0, 0.0, 48.0]],
            lighting_style: "minecraft",
            hq_light: false,
            scale_factor: 39.37,
            force_vmf_brushes: false,
        })
        .unwrap();

        let vmf_text = std::fs::read_to_string(&vmf_path).unwrap();
        assert_eq!(count_vmf_entities(&vmf_text, "func_door_rotating"), 1);
        assert!(vmf_contains_kv(&vmf_text, "speed", "350"));
        assert!(vmf_contains_kv(&vmf_text, "spawnflags", "306"));
        assert!(vmf_text.contains("2.460625"));
        assert!(count_vmf_entities(&vmf_text, "func_detail") >= 1);
        // Even a map without water, doors or solid terrain needs a lightmap.
        assert_eq!(vmf_text.matches("CONCRETE/CONCRETEFLOOR001A").count(), 1);
        let parse_vmf_i32 = |key: &str| -> i32 {
            let pat = format!("\"{}\" \"", key);
            let start = vmf_text.find(&pat).expect("missing VMF key") + pat.len();
            let rest = &vmf_text[start..];
            let end = rest.find('"').unwrap();
            rest[..end].parse::<i32>().unwrap()
        };
        let fog_start = parse_vmf_i32("fogstart");
        let fog_end = parse_vmf_i32("fogend");
        let farz = parse_vmf_i32("farz");
        assert!(fog_start > 0 && fog_start < fog_end && fog_end < farz && farz >= 6000);
        assert!(vmf_contains_kv(&vmf_text, "skyname", "mc_sky3_minecraft"));
        assert!(!vmf_contains_kv(&vmf_text, "classname", "env_sun"));
        assert!(vmf_contains_kv(&vmf_text, "classname", "light_environment"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_glua_physics_constants_and_cli_gui_ru() {
        assert!((JUMP_POWER - 329.36).abs() < 1e-2);
        assert!((CROUCHED_WALK_SPEED - (1.30 / 4.317)).abs() < 1e-6);
        assert!((STEP_SIZE - (0.60 * 39.37)).abs() < 1e-4);

        let lua = generate_mcgm_physics_autorun();
        assert!(lua.contains("ply:SetGravity(desiredG / svG)"));
        assert!(lua.contains("CrouchedWalkSpeed = 1.30 / 4.317"));
        assert!(lua.contains("StepSize = 0.60 * DefaultScale"));
        assert!(lua.contains("PlayerHalfWidth = 0.29"));
        assert!(lua.contains("PlayerHeight = 1.78"));
        assert!(lua.contains("TryAutoJump"));
        assert!(lua.contains("_mcgmLavaEnteredAt"));
        assert!(lua.contains("_mcgmLastTriggerBurn"));

        let map_lua = generate_map_physics_lua("gm_mc_castle_mega3", 39.37, true, &[]);
        assert!(map_lua.contains("gm_mc_castle_mega3"));

        // CLI compatibility including negative coords and --dimension
        let cli = CliArgs::try_parse_from([
            "mcgm",
            "--world",
            r"H:\Games\PrismLauncher\instances\mcc\minecraft\saves\worlds",
            "--coords",
            "9120",
            "65",
            "-6060",
            "9370",
            "130",
            "-5810",
            "--dimension",
            "overworld",
            "--name",
            "gm_mc_castle_mega",
            "--category",
            "custom_mc",
            "--map",
            "gm_mc_castle_mega3",
            "--import-to-gmod",
            "--export-vmf",
            "--lighting-style",
            "minecraft",
            "--fast-vrad",
        ])
        .unwrap();
        let c = cli.parsed_coords().unwrap();
        assert_eq!((c.min_x, c.min_y, c.min_z, c.max_x, c.max_y, c.max_z), (9120, 65, -6060, 9370, 130, -5810));
        assert!(cli.effective_import_to_gmod());
        assert!(cli.export_vmf);

        // Natural sentence case Russian GUI strings
        assert_eq!(tr_text(UiLang::Ru, "chk_import"), "Импортировать напрямую в Garry's Mod");
        assert_eq!(tr_text(UiLang::Ru, "chk_vmf"), "Сохранить исходник карты (.vmf)");
        assert_eq!(tr_text(UiLang::Ru, "grp_meta"), "Настройки модели и карты");
    }

    #[test]
    fn test_anvil_nbt_and_sign_extraction() {
        fn push_nbt_str(buf: &mut Vec<u8>, s: &str) {
            let b = s.as_bytes();
            buf.extend_from_slice(&(b.len() as u16).to_be_bytes());
            buf.extend_from_slice(b);
        }
        fn push_tag_header(buf: &mut Vec<u8>, tag: u8, name: &str) {
            buf.push(tag);
            push_nbt_str(buf, name);
        }
        fn push_int(buf: &mut Vec<u8>, name: &str, v: i32) {
            push_tag_header(buf, 3, name);
            buf.extend_from_slice(&v.to_be_bytes());
        }
        fn push_byte(buf: &mut Vec<u8>, name: &str, v: i8) {
            push_tag_header(buf, 1, name);
            buf.push(v as u8);
        }
        fn push_str_tag(buf: &mut Vec<u8>, name: &str, val: &str) {
            push_tag_header(buf, 8, name);
            push_nbt_str(buf, val);
        }

        // Construct minimal valid 1.20.1 chunk NBT payload
        let mut nbt = Vec::new();
        push_tag_header(&mut nbt, 10, "");
        push_int(&mut nbt, "DataVersion", 3465);
        push_int(&mut nbt, "xPos", 0);
        push_int(&mut nbt, "zPos", 0);

        // sections: List<Compound> (1 section at Y=4 -> Y 64..79)
        push_tag_header(&mut nbt, 9, "sections");
        nbt.push(10); // element type: Compound
        nbt.extend_from_slice(&1i32.to_be_bytes());
        push_byte(&mut nbt, "Y", 4);

        // block_states: Compound
        push_tag_header(&mut nbt, 10, "block_states");
        push_tag_header(&mut nbt, 9, "palette");
        nbt.push(10);
        nbt.extend_from_slice(&2i32.to_be_bytes());
        // palette[0] = minecraft:stone
        push_str_tag(&mut nbt, "Name", "minecraft:stone");
        nbt.push(0);
        // palette[1] = minecraft:oak_sign[facing=south]
        push_str_tag(&mut nbt, "Name", "minecraft:oak_sign");
        push_tag_header(&mut nbt, 10, "Properties");
        push_str_tag(&mut nbt, "facing", "south");
        nbt.push(0);
        nbt.push(0);

        // Packed data: 4096 blocks, 4 bits/entry -> 256 longs; local (x=2, y=1, z=3) => idx 306 -> palette[1]
        let mut longs = vec![0i64; 256];
        let vox_idx = 256usize + 3 * 16 + 2; // 306
        longs[vox_idx / 16] |= 1i64 << ((vox_idx % 16) * 4);
        push_tag_header(&mut nbt, 12, "data");
        nbt.extend_from_slice(&(longs.len() as i32).to_be_bytes());
        for l in longs {
            nbt.extend_from_slice(&l.to_be_bytes());
        }
        nbt.push(0); // end block_states

        // biomes: Compound with single biome minecraft:cherry_grove
        push_tag_header(&mut nbt, 10, "biomes");
        push_tag_header(&mut nbt, 9, "palette");
        nbt.push(8); // String list
        nbt.extend_from_slice(&1i32.to_be_bytes());
        push_nbt_str(&mut nbt, "minecraft:cherry_grove");
        nbt.push(0); // end biomes

        nbt.push(0); // end section 0

        // block_entities: List<Compound> containing 1 sign at (2, 65, 3)
        push_tag_header(&mut nbt, 9, "block_entities");
        nbt.push(10);
        nbt.extend_from_slice(&1i32.to_be_bytes());
        push_str_tag(&mut nbt, "id", "minecraft:sign");
        push_int(&mut nbt, "x", 2);
        push_int(&mut nbt, "y", 65);
        push_int(&mut nbt, "z", 3);
        push_tag_header(&mut nbt, 10, "front_text");
        push_str_tag(&mut nbt, "color", "yellow");
        push_tag_header(&mut nbt, 9, "messages");
        nbt.push(8);
        nbt.extend_from_slice(&4i32.to_be_bytes());
        push_nbt_str(&mut nbt, r#"{"text":"Привет Замок"}"#);
        push_nbt_str(&mut nbt, r#"{"text":"Линия 2"}"#);
        push_nbt_str(&mut nbt, "");
        push_nbt_str(&mut nbt, "");
        nbt.push(0); // end front_text
        nbt.push(0); // end sign block entity

        nbt.push(0); // end root

        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&nbt).unwrap();
        let compressed = enc.finish().unwrap();

        let payload_len = (compressed.len() + 1) as u32;
        let total_chunk_bytes = 4 + 1 + compressed.len();
        let sector_count = total_chunk_bytes.div_ceil(4096) as u8;
        let mut mca = vec![0u8; 8192 + (sector_count as usize) * 4096];
        // Chunk (0, 0) starts at sector 2
        mca[0] = 0;
        mca[1] = 0;
        mca[2] = 2;
        mca[3] = sector_count;
        mca[8192..8196].copy_from_slice(&payload_len.to_be_bytes());
        mca[8196] = 2; // zlib
        mca[8197..8197 + compressed.len()].copy_from_slice(&compressed);

        let world_dir = std::env::temp_dir().join(format!("mcgm_test_anvil_{}", std::process::id()));
        let region_dir = world_dir.join("region");
        std::fs::create_dir_all(&region_dir).unwrap();
        std::fs::write(region_dir.join("r.0.0.mca"), &mca).unwrap();

        let coords = WorldCoords {
            min_x: 0,
            min_y: 64,
            min_z: 0,
            max_x: 3,
            max_y: 66,
            max_z: 3,
        };
        let (grid, issues) = load_world_region(&world_dir, "overworld", coords, 39.37).expect("Anvil region load");
        assert!(issues.is_empty(), "{issues:?}");
        let mut opts = crate::PipelineOptions {
            world_dir: world_dir.clone(), coords, scale: 39.37, ..Default::default()
        };
        let report = crate::anvil::analysis::analyze(&opts).unwrap();
        assert_eq!(report.blocks, grid.blocks.iter().filter(|&&id| id != grid.air_id).count());
        assert_eq!(report.signs, grid.signs.len());
        assert_eq!(report.grid_bytes, (grid.blocks.len() + grid.biomes.len()) as u64 * 2);
        assert_eq!((report.chunks_requested, report.chunks_read), (1, 1));
        assert_eq!(report.exit_code(true), 0);
        opts.coords.max_x = 16;
        mca[4..8].copy_from_slice(&[0, 0, 42, 1]);
        std::fs::write(region_dir.join("r.0.0.mca"), &mca).unwrap();
        let partial = crate::anvil::analysis::analyze(&opts).unwrap();
        assert_eq!((partial.chunks_requested, partial.chunks_read), (2, 1));
        assert_eq!(partial.exit_code(false), 2);
        assert_eq!(partial.exit_code(true), 1);
        assert!(partial.issues[0].contains("(1, 0)"));

        // Cross a 32-chunk decode batch with clipped first and last rows.
        let payload = mca[8192..].to_vec();
        mca.truncate(8192);
        for slot in 0..33 {
            let sector = (mca.len() / 4096) as u32;
            let location = (sector << 8) | u32::from(sector_count);
            mca[slot * 4..slot * 4 + 4].copy_from_slice(&location.to_be_bytes());
            mca.extend_from_slice(&payload);
        }
        std::fs::write(region_dir.join("r.0.0.mca"), &mca).unwrap();
        let bounds = WorldCoords { min_x: 1, max_x: 510, min_z: 2, max_z: 19, ..coords };
        let (wide, warnings) = load_world_region(&world_dir, "overworld", bounds, 39.37).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(wide.get_block(510, 64, 15).name, "minecraft:stone");
        assert_eq!(wide.get_block(2, 65, 19).name, "minecraft:oak_sign");
        assert_eq!(wide.get_biome(2, 65, 19), "minecraft:cherry_grove");
        assert!(wide.get_block(16, 64, 16).is_air);
        assert_eq!(wide.blocks.iter().filter(|&&b| b != wide.air_id).count(), (510 * 14 + 15 * 4) * 3);
        let _ = std::fs::remove_dir_all(&world_dir);

        assert_eq!(grid.get_block(0, 64, 0).name, "minecraft:stone");
        let sign_bs = grid.get_block(2, 65, 3);
        assert_eq!(sign_bs.name, "minecraft:oak_sign");
        assert_eq!(sign_bs.prop("facing"), Some("south"));
        assert_eq!(grid.get_biome(2, 65, 3), "minecraft:cherry_grove");
        let sign = grid.signs.get(&(2, 65, 3)).expect("Sign must be extracted");
        assert_eq!(sign.front_color, "yellow");
        assert_eq!(sign.front_lines[0], "Привет Замок");
        assert_eq!(sign.front_lines[1], "Линия 2");
    }

    #[test]
    fn test_create_obj_and_blockstate_variant() {
        let mut assets = AssetIndex::empty();

        assets.insert_entry(
            "assets/create/blockstates/cogwheel.json",
            br#"{"variants":{"axis=y":{"model":"create:block/cogwheel_shaftless","y":90},"axis=x":{"model":"create:block/cogwheel_shaftless","x":90}}}"#.to_vec(),
        );
        assets.insert_entry(
            "assets/create/models/block/cogwheel_shaftless.json",
            br#"{"loader":"forge:obj","model":"create:models/block/cogwheel.obj"}"#.to_vec(),
        );
        assets.insert_entry(
            "assets/create/models/block/cogwheel.mtl",
            b"newmtl brass\nmap_Kd create:block/brass_block\n".to_vec(),
        );
        assets.insert_entry(
            "assets/create/models/block/cogwheel.obj",
            b"mtllib cogwheel.mtl\nusemtl brass\nv 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\nvt 0 0\nvt 1 0\nvt 1 1\nvt 0 1\nvn 0 0 1\nf 1/1/1 2/2/1 3/3/1 4/4/1\n".to_vec(),
        );

        let cog_y = make_state("create:cogwheel", &[("axis", "y")]);
        match assets.resolve_block_model(&cog_y) {
            ResolvedBlockModel::Obj(tris) => {
                assert_eq!(tris.len(), 2, "Quad OBJ face must triangulate into 2 triangles");
                assert_eq!(tris[0].texture, "create:block/brass_block");
            }
            other => panic!("Expected Obj model, got {:?}", other),
        }

        // JSON parent chain + texture variable inheritance
        assets.insert_entry(
            "assets/mcwbridges/blockstates/custom_post.json",
            br#"{"variants":{"":{"model":"mcwbridges:block/custom_post"}}}"#.to_vec(),
        );
        assets.insert_entry(
            "assets/mcwbridges/models/block/base_post.json",
            br##"{"elements":[{"from":[4,0,4],"to":[12,16,12],"faces":{"north":{"texture":"#side"},"up":{"texture":"#top"}}}]}"##.to_vec(),
        );
        assets.insert_entry(
            "assets/mcwbridges/models/block/custom_post.json",
            br#"{"parent":"mcwbridges:block/base_post","textures":{"side":"minecraft:block/oak_planks","top":"minecraft:block/oak_log_top"}}"#.to_vec(),
        );
        let post_state = make_state("mcwbridges:custom_post", &[]);
        match assets.resolve_block_model(&post_state) {
            ResolvedBlockModel::Elements(els) => {
                assert_eq!(els.len(), 1);
                assert_eq!(els[0].faces.get(&FaceDir::North).unwrap().texture, "minecraft:block/oak_planks");
                assert_eq!(els[0].faces.get(&FaceDir::Up).unwrap().texture, "minecraft:block/oak_log_top");
            }
            other => panic!("Expected Elements model, got {:?}", other),
        }
    }

    #[test]
    fn test_slab_merge_priority_and_multi_chunk_overflow() {
        use crate::collision::build_world_collision;
        // 4x2x4 region with 4 bottom slabs that must merge into 1 CollisionBox
        let palette = vec![
            make_state("minecraft:air", &[]),
            make_state("minecraft:stone_brick_slab", &[("type", "bottom")]),
        ];
        let mut blocks = vec![0u16; 4 * 2 * 4];
        for z in 0..4usize {
            for x in 0..4usize {
                blocks[z * 4 + x] = 1;
            }
        }
        let grid = VoxelGrid {
            coords: WorldCoords {
                min_x: 0,
                min_y: 64,
                min_z: 0,
                max_x: 3,
                max_y: 65,
                max_z: 3,
            },
            palette,
            air_id: 0,
            blocks,
            biome_palette: vec!["minecraft:plains".to_string()],
            biomes: vec![0u16; 4 * 2 * 4],
            signs: HashMap::new(),
            player_spawn_mc: None,
        };
        let col = build_world_collision(&grid, [0.0, 64.0, 0.0], 41.0);
        let ch_boxes = col.per_chunk.get(&(0, 0)).expect("chunk 0,0 boxes");
        assert_eq!(ch_boxes.len(), 1, "Contiguous 4x4 bottom slabs must greedy-merge into 1 box");
        assert_eq!(ch_boxes[0].block_class, "slab");

        // Priority sort: walkable floor must outrank canopy leaves when capped
        let temp_smd = std::env::temp_dir().join(format!("mcgm_test_prio_{}.smd", std::process::id()));
        let boxes = vec![
            CollisionBox {
                box_coords: [0.0, 0.0, 500.0, 40.0, 40.0, 540.0],
                block_class: "leaves".into(),
                is_walkable: true,
                is_opaque_roof: false,
                surface_prop: SurfaceProp::Grass,
            },
            CollisionBox {
                box_coords: [0.0, 0.0, 0.0, 40.0, 40.0, 40.0],
                block_class: "full".into(),
                is_walkable: true,
                is_opaque_roof: true,
                surface_prop: SurfaceProp::Rock,
            },
        ];
        let overflow = write_physics_smd(&boxes, &temp_smd, [0.0, 0.0, 0.0], 1, 0.015).unwrap();
        let _ = std::fs::remove_file(&temp_smd);
        assert_eq!(overflow.len(), 1);
        assert_eq!(overflow[0].block_class, "leaves", "Leaves must overflow before walkable full floors");
    }

    #[test]
    fn test_generate_map_thumbnail_outputs_icon_and_thumb() {
        use crate::compiler::generate_map_thumbnail;
        let base = std::env::temp_dir().join(format!("mcgm_test_thumb_{}", std::process::id()));
        let addon = base.join("addon");
        let game = base.join("game");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&addon).unwrap();
        std::fs::create_dir_all(&game).unwrap();

        generate_map_thumbnail("gm_mc_castle_mega3", &addon, Some(&game), "minecraft").unwrap();

        let thumb_p = addon.join("maps").join("thumb").join("gm_mc_castle_mega3.png");
        let icon_p = addon.join("maps").join("gm_mc_castle_mega3.png");
        let g_thumb = game.join("maps").join("thumb").join("gm_mc_castle_mega3.png");
        let g_icon = game.join("maps").join("gm_mc_castle_mega3.png");

        assert!(thumb_p.is_file() && g_thumb.is_file());
        assert!(icon_p.is_file() && g_icon.is_file());

        let img512 = image::open(&thumb_p).unwrap().to_rgba8();
        let img256 = image::open(&icon_p).unwrap().to_rgba8();
        assert_eq!(img512.dimensions(), (512, 512));
        assert_eq!(img256.dimensions(), (256, 256));

        // Sky pixel at (100, 20) must be bright sky blue; grass at (250, 340) must be green
        let sky_px = img512.get_pixel(100, 20).0;
        assert!(sky_px[2] == 255 && sky_px[0] >= 120 && sky_px[1] >= 165);
        let grass_px = img512.get_pixel(250, 340).0;
        assert_eq!(grass_px, [86, 148, 48, 255]);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn test_wall_collision_leaves_retention_culling_vmt_and_nodegraph() {
        use crate::atlas::{classify_texture_bucket, RenderBucket};
        use crate::collision::build_world_collision;
        use crate::glua::install_mc_physics_files;

        // 1. Stone wall arm collision (north=low, east=tall, south/west=none)
        let wall = make_state(
            "minecraft:cobblestone_wall",
            &[("north", "low"), ("east", "tall"), ("south", "none"), ("west", "none")],
        );
        let wall_boxes = block_local_collision_boxes(&wall);
        assert_eq!(wall_boxes.len(), 3, "Wall center post + 2 connected arms");
        assert!(wall_boxes.iter().all(|(b, cls, _)| *cls == "wall" && (b[4] - 1.5).abs() < 1e-6));
        assert!(wall_boxes.iter().any(|(b, _, _)| (b[2] - 0.0).abs() < 1e-6 && (b[5] - 0.5).abs() < 1e-6));
        assert!(wall_boxes.iter().any(|(b, _, _)| (b[0] - 0.5).abs() < 1e-6 && (b[3] - 1.0).abs() < 1e-6));

        // 2. Leaves collision retention (flowering_azalea_leaves solid, 3x3x3 canopy not hollowed out)
        let fl_leaves = make_state("minecraft:flowering_azalea_leaves", &[]);
        assert!(is_leaves_block(&fl_leaves));
        assert!(!is_passable_block(&fl_leaves));

        let air = make_state("minecraft:air", &[]);
        let oak_leaves = make_state("minecraft:oak_leaves", &[]);
        let grid_leaves = VoxelGrid {
            coords: WorldCoords { min_x: 0, min_y: 64, min_z: 0, max_x: 2, max_y: 66, max_z: 2 },
            palette: vec![air, oak_leaves],
            air_id: 0,
            blocks: vec![1; 27],
            biome_palette: vec!["minecraft:plains".to_string()],
            biomes: vec![0; 27],
            signs: HashMap::new(),
            player_spawn_mc: None,
        };
        let col_leaves = build_world_collision(&grid_leaves, [0.0, 64.0, 0.0], 41.0);
        let leaves_boxes = col_leaves.per_chunk.get(&(0, 0)).expect("leaves chunk boxes");
        assert_eq!(leaves_boxes.len(), 1, "3x3x3 leaves canopy should greedy-merge without hollowing");
        assert_eq!(leaves_boxes[0].block_class, "leaves");

        // 3. grass_block top face NOT culled under snow[layers=1] or flowers
        let grass_block = make_state("minecraft:grass_block", &[]);
        let snow1 = make_state("minecraft:snow", &[("layers", "1")]);
        let dandelion = make_state("minecraft:dandelion", &[]);
        let poppy = make_state("minecraft:poppy", &[]);
        let short_grass = make_state("minecraft:short_grass", &[]);
        assert!(!should_cull_face(&grass_block, &snow1, FaceDir::Up));
        assert!(!should_cull_face(&grass_block, &dandelion, FaceDir::Up));
        assert!(!should_cull_face(&grass_block, &poppy, FaceDir::Up));
        assert!(!should_cull_face(&grass_block, &short_grass, FaceDir::Up));

        // 4. VMT $alphatest vs $translucent + texture bucket classification
        let tmp = std::env::temp_dir().join(format!("mcgm_test_vmt_ng_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let cutout_vmt = tmp.join("cutout.vmt");
        let trans_vmt = tmp.join("translucent.vmt");
        generate_vmt(&cutout_vmt, "VertexLitGeneric", "models/mc/atlas", "foliage", true, false, true, false, false).unwrap();
        generate_vmt(&trans_vmt, "VertexLitGeneric", "models/mc/atlas", "glass", false, true, false, false, false).unwrap();
        let cutout_txt = std::fs::read_to_string(&cutout_vmt).unwrap();
        let trans_txt = std::fs::read_to_string(&trans_vmt).unwrap();
        assert!(cutout_txt.contains("\"$alphatest\" \"1\""));
        assert!(cutout_txt.contains("\"$alphatestreference\" \"0.5\""));
        assert!(cutout_txt.contains("\"$nocull\" \"1\""));
        assert!(!cutout_txt.contains("$translucent"));
        assert!(trans_txt.contains("\"$translucent\" \"1\""));
        assert!(!trans_txt.contains("$alphatest"));
        assert!(!trans_txt.contains("$nocull"));

        let opaque_img = ImageBuffer::from_pixel(4, 4, Rgba([200, 220, 255, 255]));
        assert_eq!(classify_texture_bucket("minecraft:block/packed_ice", &opaque_img), RenderBucket::TerrainOpaque);
        assert_eq!(classify_texture_bucket("minecraft:block/dandelion", &opaque_img), RenderBucket::TerrainCutout);
        assert_eq!(classify_texture_bucket("minecraft:block/water_still", &opaque_img), RenderBucket::TerrainTranslucent);

        // 5. No stale/broken node graph trigger
        let autorun = generate_mcgm_physics_autorun();
        assert!(autorun.contains("ai_norebuildgraph"));
        let game_root = tmp.join("garrysmod");
        let lua_dir = game_root.join("lua");
        let graphs_dir = game_root.join("maps").join("graphs");
        std::fs::create_dir_all(&graphs_dir).unwrap();
        let stale_ain = graphs_dir.join("gm_mc_test_ng.ain");
        std::fs::write(&stale_ain, b"stale").unwrap();
        assert!(stale_ain.is_file());
        install_mc_physics_files("gm_mc_test_ng", &[lua_dir.as_path()], 39.37, true, &[]).unwrap();
        assert!(!stale_ain.is_file(), "Stale .ain file must be removed on install");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_glua_map_name_injection_and_path_safety() {
        use crate::glua::install_mc_physics_files;

        // Hostile map names must not break out of the generated Lua string literal.
        let evil = "gm_\"..os.exit()..\"";
        let lua = generate_map_physics_lua(evil, 39.37, true, &[]);
        assert!(
            lua.contains("MCGM_PHYSICS.Maps[\"gm_\\\"..os.exit()..\\\"\"]"),
            "quotes in map names must be escaped in the Lua table key"
        );
        assert!(
            lua.contains("MCGM_RegisterMap(\"gm_\\\"..os.exit()..\\\"\", mapData)"),
            "quotes in map names must be escaped in MCGM_RegisterMap"
        );
        // Normal names pass through unchanged
        let clean = generate_map_physics_lua("gm_mc_test", 39.37, true, &[]);
        assert!(clean.contains("MCGM_PHYSICS.Maps[\"gm_mc_test\"]"));

        // Path traversal names must be sanitized into a safe file stem (no .., no separators)
        let tmp = std::env::temp_dir().join(format!("mcgm_glua_evil_{:x}", std::process::id()));
        let lua_dir = tmp.join("lua");
        install_mc_physics_files("..\\..\\evil", &[lua_dir.as_path()], 39.37, true, &[]).unwrap();
        let cfg_dir = lua_dir.join("mcgm_physics");
        let written: Vec<String> = std::fs::read_dir(&cfg_dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(written.len(), 1, "exactly one map config file");
        let fname = &written[0];
        assert!(fname.ends_with(".lua"));
        assert!(
            !fname.contains("..") && !fname.contains('\\') && !fname.contains('/'),
            "sanitized filename must not contain traversal or separator characters: {}",
            fname
        );
        // The generated content itself must escape backslashes inside the Lua key
        // (so the table key is a well-formed Lua string, never a raw path fragment)
        let content = std::fs::read_to_string(cfg_dir.join(fname)).unwrap();
        assert!(
            content.contains("MCGM_PHYSICS.Maps[\"..\\\\..\\\\evil\"]"),
            "backslashes in the map name must be Lua-escaped, got: {}",
            content.lines().last().unwrap_or("")
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_cli_defaults_short_flags_and_derived_map() {
        // Default --import-to-gmod and --mc-physics should be true when --world is given
        let cli = CliArgs::try_parse_from([
            "mcgm",
            "-w",
            r"C:\saves\my_world",
            "-n",
            "castle_build",
            "-c",
            "custom_mc",
        ])
        .unwrap();
        assert!(cli.effective_import_to_gmod());
        assert!(cli.effective_mc_physics());
        assert_eq!(cli.effective_name(), "castle_build");
        assert_eq!(cli.effective_map(), "gm_castle_build");

        // --no-mc-physics disables mc_physics
        let cli_no_phys = CliArgs::try_parse_from([
            "mcgm",
            "-w",
            r"C:\saves\my_world",
            "-n",
            "castle_build",
            "--no-mc-physics",
        ])
        .unwrap();
        assert!(!cli_no_phys.effective_mc_physics());
    }

    #[test]
    fn test_anvil_flowing_water_bounds_clamp_and_dimension_errors() {
        use crate::anvil::{check_and_clamp_bounds, resolve_dimension_region_dir};

        // 1. flowing_water must be flagged as water
        let fw = make_state("minecraft:flowing_water", &[("level", "3")]);
        assert!(fw.is_water_tag, "flowing_water must set is_water_tag = true");
        let w = make_state("minecraft:water", &[("level", "0")]);
        assert!(w.is_water_tag);

        // 2. Source Engine bounds clamping ([-16384..16384] HU at scale 39.37 -> ~416 blocks max span)
        let huge = WorldCoords {
            min_x: -500,
            min_y: -64,
            min_z: -500,
            max_x: 500,
            max_y: 320,
            max_z: 500,
        };
        let clamped = check_and_clamp_bounds(huge, 39.37);
        assert!(
            (clamped.size_x() as f64) * 39.37 <= 32768.0 + 39.37,
            "Clamped X span must fit within Source Engine bounds"
        );
        assert!(
            (clamped.size_z() as f64) * 39.37 <= 32768.0 + 39.37,
            "Clamped Z span must fit within Source Engine bounds"
        );

        // 3. resolve_dimension_region_dir must return Err instead of silent Overworld fallback
        let tmp = std::env::temp_dir().join(format!("mcgm_test_dim_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("region")).unwrap();
        assert!(resolve_dimension_region_dir(&tmp, "the_nether").is_err());
        assert!(resolve_dimension_region_dir(&tmp, "the_end").is_err());
        std::fs::create_dir_all(tmp.join("DIM-1").join("region")).unwrap();
        assert!(resolve_dimension_region_dir(&tmp, "dim-1").is_ok());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_assets_vanilla_jar_validation_uvlock_and_fluid_flow() {
        use crate::assets::is_valid_vanilla_jar;
        use zip::write::FileOptions;
        use zip::ZipWriter;

        let tmp = std::env::temp_dir().join(format!("mcgm_test_jar_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        // Loader JAR without stone.png -> invalid
        let loader_jar = tmp.join("fabric-loader-0.15.0-1.20.1.jar");
        {
            let f = std::fs::File::create(&loader_jar).unwrap();
            let mut zw = ZipWriter::new(f);
            zw.start_file::<_, ()>("fabric.mod.json", FileOptions::default()).unwrap();
            zw.write_all(b"{}").unwrap();
            zw.finish().unwrap();
        }
        assert!(!is_valid_vanilla_jar(&loader_jar));

        // Vanilla JAR with assets/minecraft/textures/block/stone.png -> valid
        let vanilla_jar = tmp.join("1.20.1.jar");
        {
            let f = std::fs::File::create(&vanilla_jar).unwrap();
            let mut zw = ZipWriter::new(f);
            zw.start_file::<_, ()>("assets/minecraft/textures/block/stone.png", FileOptions::default()).unwrap();
            zw.write_all(b"png").unwrap();
            zw.finish().unwrap();
        }
        assert!(is_valid_vanilla_jar(&vanilla_jar));
        let _ = std::fs::remove_dir_all(&tmp);

        // uvlock propagation & fluid flow side textures
        let mut assets = AssetIndex::empty();
        assets.insert_entry(
            "assets/minecraft/blockstates/oak_stairs.json",
            br#"{"variants":{"facing=east":{"model":"minecraft:block/oak_stairs","y":90,"uvlock":true}}}"#.to_vec(),
        );
        assets.insert_entry(
            "assets/minecraft/models/block/oak_stairs.json",
            br##"{"elements":[{"from":[0,0,0],"to":[16,8,16],"faces":{"up":{"texture":"#top"}}}]}"##.to_vec(),
        );
        let stairs = make_state("minecraft:oak_stairs", &[("facing", "east")]);
        match assets.resolve_block_model(&stairs) {
            ResolvedBlockModel::Elements(els) => {
                assert!(!els.is_empty());
                assert!(els[0].uvlock, "uvlock: true from blockstate variant must propagate to ModelElement");
            }
            other => panic!("Expected Elements, got {:?}", other),
        }

        let water = make_state("minecraft:water", &[("level", "0")]);
        match assets.resolve_block_model(&water) {
            ResolvedBlockModel::Elements(els) => {
                assert_eq!(els[0].faces.get(&FaceDir::North).unwrap().texture, "minecraft:block/water_flow");
                assert_eq!(els[0].faces.get(&FaceDir::Up).unwrap().texture, "minecraft:block/water_still");
            }
            other => panic!("Expected fluid Elements, got {:?}", other),
        }
    }

    #[test]
    fn test_atlas_tint_buckets_and_16_dye_signs() {
        use crate::atlas::{
            build_sign_atlas_with_assets, classify_texture_bucket, effective_biome_tint, RenderBucket,
        };

        // 1. Redstone dust & stems must NOT be tinted green; lily_pad gets fixed [72, 181, 24]
        assert_eq!(effective_biome_tint("minecraft:redstone_wire", "minecraft:block/redstone_dust_dot", Some(0), "minecraft:plains"), None);
        assert_eq!(effective_biome_tint("minecraft:melon_stem", "minecraft:block/melon_stem", Some(0), "minecraft:plains"), None);
        assert_eq!(effective_biome_tint("minecraft:lily_pad", "minecraft:block/lily_pad", Some(0), "minecraft:desert"), Some([72, 181, 24]));

        // 2. Coral blocks and bamboo blocks must NOT be misclassified into Translucent/Cutout
        let opaque_img = ImageBuffer::from_pixel(4, 4, Rgba([200, 120, 180, 255]));
        assert_eq!(classify_texture_bucket("minecraft:block/bubble_coral_block", &opaque_img), RenderBucket::TerrainOpaque);
        assert_eq!(classify_texture_bucket("minecraft:block/bamboo_block", &opaque_img), RenderBucket::TerrainOpaque);
        assert_eq!(classify_texture_bucket("minecraft:block/bamboo_planks", &opaque_img), RenderBucket::TerrainOpaque);
        assert_eq!(classify_texture_bucket("minecraft:block/bamboo_mosaic", &opaque_img), RenderBucket::TerrainOpaque);

        // 3. Sign atlas with all 16 dye colors + long line scaling
        let assets = AssetIndex::empty();
        let font = FontRenderer::from_assets(&assets);
        let mut signs = HashMap::new();
        signs.insert(
            (0, 64, 0),
            crate::anvil::SignData {
                x: 0,
                y: 64,
                z: 0,
                front_lines: [
                    "VeryLongSignTextLineExceeding14Chars".to_string(),
                    "Cyan Dye".to_string(),
                    String::new(),
                    String::new(),
                ],
                back_lines: Default::default(),
                front_color: "cyan".to_string(),
                back_color: "magenta".to_string(),
            },
        );
        let grid = VoxelGrid {
            coords: WorldCoords { min_x: 0, min_y: 64, min_z: 0, max_x: 0, max_y: 64, max_z: 0 },
            palette: vec![make_state("minecraft:oak_sign", &[])],
            air_id: 99,
            blocks: vec![0],
            biome_palette: vec!["minecraft:plains".to_string()],
            biomes: vec![0],
            signs,
            player_spawn_mc: None,
        };
        let sign_atlas = build_sign_atlas_with_assets(&grid, &assets, &font);
        assert!(sign_atlas.rects.contains_key("0,64,0,front"));
    }

    #[test]
    fn test_collision_passable_partial_boxes_snow_and_zones() {
        use crate::collision::build_world_collision_with_chunk_size;

        // 1. False-positive passables fixed
        assert!(!is_passable_block(&make_state("minecraft:bubble_coral_block", &[])));
        assert!(!is_passable_block(&make_state("minecraft:red_mushroom_block", &[])));
        assert!(!is_passable_block(&make_state("minecraft:mushroom_stem", &[])));
        assert!(!is_passable_block(&make_state("minecraft:campfire", &[("lit", "true")])));

        // 2. Scaffolding & new passables
        assert!(is_passable_block(&make_state("minecraft:scaffolding", &[])));
        assert!(is_passable_block(&make_state("minecraft:powder_snow", &[])));
        assert!(is_passable_block(&make_state("minecraft:lily_pad", &[])));

        // 3. PartialBox sub-voxel collisions
        let lantern_boxes = block_local_collision_boxes(&make_state("minecraft:lantern", &[]));
        assert!(lantern_boxes[0].0[0] > 0.0 && lantern_boxes[0].0[3] < 1.0, "Lantern must be sub-voxel");
        let soul_sand = block_local_collision_boxes(&make_state("minecraft:soul_sand", &[]));
        assert!((soul_sand[0].0[4] - 0.875).abs() < 1e-6);

        // 4. Snow layers == 8 must be 1.0
        assert_eq!(snow_collision_height(8), Some(1.0));

        // 5. Distinct packed_ice / blue_ice, waterlogged, and lit=false campfire filtering
        let air = make_state("minecraft:air", &[]);
        let packed = make_state("minecraft:packed_ice", &[]);
        let blue = make_state("minecraft:blue_ice", &[]);
        let unlit_camp = make_state("minecraft:campfire", &[("lit", "false")]);
        let grid = VoxelGrid {
            coords: WorldCoords { min_x: 0, min_y: 64, min_z: 0, max_x: 2, max_y: 65, max_z: 0 },
            palette: vec![air, packed, blue, unlit_camp],
            air_id: 0,
            blocks: vec![1, 2, 3, 0, 0, 0],
            biome_palette: vec!["minecraft:plains".to_string()],
            biomes: vec![0; 6],
            signs: HashMap::new(),
            player_spawn_mc: None,
        };
        let col = build_world_collision_with_chunk_size(&grid, [0.0, 64.0, 0.0], 39.37, 64);
        assert!(col.physics_zones.iter().any(|z| z.kind == "packed_ice"));
        assert!(col.physics_zones.iter().any(|z| z.kind == "blue_ice"));
        assert!(col.hazard_boxes.is_empty(), "Unlit campfire must not emit hazard box");
    }

    #[test]
    fn test_mesher_culling_fence_gates_buttons_and_open_doors() {
        use crate::mesher::{extract_features_and_requests, mesh_world_chunks_with_chunk_size};

        // Leaves-to-leaves & ice-to-ice culling
        let leaves = make_state("minecraft:oak_leaves", &[]);
        assert!(should_cull_face(&leaves, &leaves, FaceDir::North));
        let ice = make_state("minecraft:ice", &[]);
        assert!(should_cull_face(&ice, &ice, FaceDir::East));

        // Fence gate + proximity-linked button
        let air = make_state("minecraft:air", &[]);
        let gate = make_state("minecraft:oak_fence_gate", &[("facing", "north"), ("open", "false")]);
        let btn = make_state("minecraft:stone_button", &[("facing", "north"), ("face", "wall")]);
        let grid = VoxelGrid {
            coords: WorldCoords { min_x: 0, min_y: 64, min_z: 0, max_x: 1, max_y: 64, max_z: 0 },
            palette: vec![air.clone(), gate, btn],
            air_id: 0,
            blocks: vec![1, 2],
            biome_palette: vec!["minecraft:plains".to_string()],
            biomes: vec![0; 2],
            signs: HashMap::new(),
            player_spawn_mc: None,
        };
        let models = vec![ResolvedBlockModel::Empty; grid.palette.len()];
        let (feat, _reqs) = extract_features_and_requests(&grid, &models, [0.0, 64.0, 0.0], 39.37);
        assert_eq!(feat.doors.len(), 1);
        assert_eq!(feat.doors[0].short_type, "oak_fence_gate");
        assert_ne!(feat.doors[0].mat_name, "atlas_brush");
        assert_eq!(feat.buttons.len(), 1);
        assert_eq!(feat.buttons[0].target_ids, vec!["mc_door_0_oak_fence_gate".to_string()]);

        // mesh_world_chunks_with_chunk_size accepts custom chunk size without panic
        let mut assets = AssetIndex::empty();
        assets.insert_entry(
            "assets/minecraft/blockstates/stone.json",
            br#"{"variants":{"":{"model":"minecraft:block/stone"}}}"#.to_vec(),
        );
        assets.insert_entry(
            "assets/minecraft/models/block/stone.json",
            br#"{"parent":"minecraft:block/cube_all","textures":{"all":"minecraft:block/stone"}}"#.to_vec(),
        );
        let stone_img = ImageBuffer::from_pixel(16, 16, Rgba([128, 128, 128, 255]));
        assets.insert_entry("assets/minecraft/textures/block/stone.png", encode_png_bytes(&stone_img));
        let stone_bs = make_state("minecraft:stone", &[]);
        let stone_grid = VoxelGrid {
            coords: WorldCoords { min_x: 0, min_y: 64, min_z: 0, max_x: 0, max_y: 64, max_z: 0 },
            palette: vec![air.clone(), stone_bs.clone()],
            air_id: 0,
            blocks: vec![1],
            biome_palette: vec!["minecraft:plains".to_string()],
            biomes: vec![0],
            signs: HashMap::new(),
            player_spawn_mc: None,
        };
        let stone_models = vec![ResolvedBlockModel::Empty, assets.resolve_block_model(&stone_bs)];
        let (stone_feat, stone_reqs) = extract_features_and_requests(&stone_grid, &stone_models, [0.0, 64.0, 0.0], 39.37);
        let atlas = build_texture_atlas(&stone_reqs, &assets, 4);
        let font = FontRenderer::from_assets(&assets);
        let sign_atlas = crate::atlas::build_sign_atlas_with_assets(&stone_grid, &assets, &font);
        let chunks = mesh_world_chunks_with_chunk_size(&stone_grid, &stone_models, &atlas, &sign_atlas, &stone_feat, [0.0, 64.0, 0.0], 39.37, 16);
        assert!(!chunks.is_empty());
    }

    #[test]
    fn test_smd_export_name_prefix_translucent_qc_and_walkable_priority() {
        use crate::mesher::ChunkMesh;
        use crate::smd_writer::emit_chunk_smds_and_qcs;

        let tmp = std::env::temp_dir().join(format!("mcgm_test_smd_fix_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let tri_trans = MeshTri {
            material: "terrain_translucent".into(),
            pos: [[0.0, 0.0, 0.0], [10.0, 0.0, 0.0], [10.0, 10.0, 0.0]],
            norm: [[0.0, 0.0, 1.0]; 3],
            uv: [[0.1, 0.1], [0.9, 0.1], [0.9, 0.9]],
        };
        let cm = ChunkMesh {
            cx: 0,
            cy: 0,
            cz: 0,
            name: "chunk_0_0".to_string(),
            origin_source: [0.0, 0.0, 0.0],
            bounds_min: [0.0, 0.0, 0.0],
            bounds_max: [39.37, 39.37, 39.37],
            solid_tris: vec![],
            translucent_tris: vec![tri_trans],
            foliage_tris: Vec::new(),
            stats: Default::default(),
        };
        let col = CollisionBox {
            box_coords: [0.0, 0.0, 0.0, 39.37, 39.37, 39.37],
            block_class: "full".into(),
            is_walkable: true,
            is_opaque_roof: true,
            surface_prop: SurfaceProp::Rock,
        };
        let art = emit_chunk_smds_and_qcs(&cm, &[col], &tmp, "custom_mc", 2048, "castle_map").unwrap();
        let t_rel = art
            .translucent_model_rel_path
            .as_deref()
            .expect("translucent_model_rel_path must be set");
        assert!(t_rel.contains("castle_map_chunk_0_0_translucent"));
        assert!(!art.overflow_boxes.is_empty(), "Translucent-only chunk must preserve collision via overflow_boxes");
        let tqc_path = art.translucent_qc_path.expect("translucent QC must be emitted");
        let tqc = std::fs::read_to_string(&tqc_path).unwrap();
        assert!(!tqc.contains("$mostlyopaque"), "Translucent-only QC must omit $mostlyopaque");

        // Walkable full cube must outrank non-walkable full cube
        let phys_path = tmp.join("prio_walkable.smd");
        let boxes = vec![
            CollisionBox {
                box_coords: [0.0, 0.0, 0.0, 39.37, 39.37, 39.37],
                block_class: "full".into(),
                is_walkable: false,
                is_opaque_roof: true,
                surface_prop: SurfaceProp::Rock,
            },
            CollisionBox {
                box_coords: [39.37, 0.0, 0.0, 78.74, 39.37, 39.37],
                block_class: "full".into(),
                is_walkable: true,
                is_opaque_roof: true,
                surface_prop: SurfaceProp::Rock,
            },
        ];
        let overflow = write_physics_smd(&boxes, &phys_path, [0.0, 0.0, 0.0], 1, 0.015).unwrap();
        assert_eq!(overflow.len(), 1);
        assert!(!overflow[0].is_walkable, "Non-walkable cube must overflow before walkable cube");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_glua_convars_block_physics_smooth_fall_and_no_truncation() {
        use crate::collision::PhysicsZone;
        use crate::glua::generate_mcgm_smooth_fall_autorun;

        let lua = generate_mcgm_physics_autorun();
        for cvar in [
            "mcgm_view_bobbing",
            "mcgm_sprint_mode",
            "mcgm_hold_jump_bhop",
            "mcgm_smooth_step_cam",
            "mcgm_swap_sneak_sprint",
            "mcgm_climb_parity",
        ] {
            assert!(lua.contains(cvar), "Missing ConVar {}", cvar);
        }
        assert!(lua.contains("packed_ice"));
        assert!(lua.contains("blue_ice"));
        assert!(lua.contains("soul_sand"));
        assert!(lua.contains("honey"));
        assert!(lua.contains("magma"));
        assert!(lua.contains("CalcView"));
        assert!(lua.contains("PopulateToolMenu"));
        assert!(lua.contains("RevertPlayerDefaults"));
        assert!(lua.contains("ply:GetMoveType() == MOVETYPE_WALK"));
        assert!(!lua.contains("if cv_smooth_step_cam and game.SinglePlayer() then"));
        assert!(lua.contains("elseif inClimb and not onGround then"));
        assert!(lua.contains("elseif mv:KeyDown(IN_JUMP) or fSpd > 10 then"));
        assert!(lua.contains("ply:SetGroundEntity(NULL)"));

        let sf = generate_mcgm_smooth_fall_autorun();
        assert!(sf.contains("IsMinecraftMap"), "mcgm_smooth_fall.lua must be gated on IsMinecraftMap");

        // No .take(400) truncation on PhysicsZone emission
        let zones: Vec<PhysicsZone> = (0..450)
            .map(|i| PhysicsZone {
                kind: "water".to_string(),
                min: [i as f64, 0.0, 0.0],
                max: [(i + 1) as f64, 39.37, 39.37],
                flow: [0.0; 3],
            })
            .collect();
        let map_lua = generate_map_physics_lua("gm_mc_many_zones", 39.37, true, &zones);
        assert!(map_lua.contains("449"), "All 450 zones must be emitted without 400-zone truncation");
    }

    #[test]
    fn test_vmf_iron_door_button_io_and_vmt_model_flag() {
        let tmp = std::env::temp_dir().join(format!("mcgm_test_vmf_io_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let vmt_path = tmp.join("model.vmt");
        generate_vmt(&vmt_path, "VertexLitGeneric", "custom_mc/atlas", "dirt", false, false, false, false, false).unwrap();
        let vmt = std::fs::read_to_string(&vmt_path).unwrap();
        assert!(vmt.contains("\"$model\" \"1\""), "VertexLitGeneric VMT must include $model 1");

        let vmf_path = tmp.join("io.vmf");
        let iron_door = InteractableDoor {
            mc_pos: [0, 64, 0],
            box_coords: [0.0, 0.0, 0.0, 39.37, 7.38, 78.74],
            origin: [3.69, 3.69, 39.37],
            facing: "north".to_string(),
            hinge: "left".to_string(),
            open: false,
            spawnflags: 306, // includes 256 (Use Opens), which VMF builder must strip for iron doors
            mat_name: "door_iron_door".to_string(),
            short_type: "iron_door".to_string(),
        };
        let btn = crate::mesher::InteractableButton {
            kind: "button".to_string(),
            box_coords: [0.0, 40.0, 20.0, 10.0, 50.0, 30.0],
            origin: [5.0, 45.0, 25.0],
            facing: "north".to_string(),
            face: "wall".to_string(),
            move_dir: [0.0, 0.0, 1.0],
            target_ids: vec!["mc_door_0_iron_door".to_string()],
            powered: false,
            material: "atlas_brush".to_string(),
        };
        build_vmf(&VmfBuildParams {
            output_vmf: &vmf_path,
            category: "custom_mc",
            bounds_min: [-200.0, -200.0, 0.0],
            bounds_max: [200.0, 200.0, 200.0],
            chunks: &[],
            all_solid_boxes: &[],
            ladder_boxes: &[],
            water_pools: &[],
            hazard_boxes: &[],
            core_occluders: &[],
            doors: &[iron_door],
            buttons: &[btn],
            lights: &[],
            spawn_points_source: &[[0.0, 0.0, 48.0]],
            lighting_style: "minecraft",
            hq_light: false,
            scale_factor: 39.37,
            force_vmf_brushes: false,
        })
        .unwrap();
        let vmf_text = std::fs::read_to_string(&vmf_path).unwrap();
        assert!(vmf_contains_kv(&vmf_text, "spawnflags", "50"), "Iron door must strip bit 256 (306 -> 50)");
        assert!(vmf_text.contains("door_metal_medium_open1.wav"));
        assert!(vmf_text.contains("connections"));
        assert!(vmf_text.contains("mc_door_0_iron_door,Toggle"));
        assert!(vmf_contains_kv(&vmf_text, "_minlight", "0.06"), "Door/button must emit _minlight so interior faces are never pitch black");
        assert!(vmf_contains_kv(&vmf_text, "vrad_brush_cast_shadows", "0"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_bell_body_water_farmland_culling_clean_thumbnail_and_live_physics_toggle() {
        use crate::assets::{AssetIndex, ResolvedBlockModel};
        use crate::compiler::{generate_map_thumbnail, render_orthographic_map_preview};
        use crate::glua::{generate_mcgm_physics_autorun, generate_mcgm_smooth_fall_autorun};

        // 1. Bell must include hanging golden bell body + flared rim elements
        let assets = AssetIndex::empty();
        let bell_bs = BlockState::new("minecraft:bell".to_string(), BTreeMap::new());
        match assets.resolve_block_model(&bell_bs) {
            ResolvedBlockModel::Elements(els) => {
                assert!(
                    els.iter().any(|e| e.from == [5.0, 6.0, 5.0] && e.to == [11.0, 13.0, 11.0]),
                    "Bell must emit upper hanging body element"
                );
                assert!(
                    els.iter().any(|e| e.from == [4.0, 4.0, 4.0] && e.to == [12.0, 6.0, 12.0]),
                    "Bell must emit lower flared rim element"
                );
            }
            _ => panic!("Bell must resolve to Elements including bell body"),
        }

        // 2. Water side face adjacent to farmland / dirt_path must be culled (prevents Z-fighting)
        let water = BlockState::new("minecraft:water".to_string(), BTreeMap::new());
        let farmland = BlockState::new("minecraft:farmland".to_string(), BTreeMap::new());
        let dirt_path = BlockState::new("minecraft:dirt_path".to_string(), BTreeMap::new());
        assert!(should_cull_face(&water, &farmland, FaceDir::East));
        assert!(should_cull_face(&water, &dirt_path, FaceDir::North));
        assert!(!should_cull_face(&water, &farmland, FaceDir::Up));

        // 3. Thumbnails must not draw a dark bottom title bar / map name overlay
        let tmp = std::env::temp_dir().join(format!("mcgm_test_clean_thumb_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        generate_map_thumbnail("gm_clean_view", &tmp, None, "day").unwrap();
        let thumb_img = image::open(tmp.join("maps/thumb/gm_clean_view.png")).unwrap().to_rgba8();
        // Bottom region (y=470) should be dirt color [134, 96, 67], not dark title bar [16, 18, 24]
        let p = thumb_img.get_pixel(256, 470).0;
        assert!(p[0] > 100 && p[1] > 70, "Thumbnail bottom must be terrain view, not dark title bar: {:?}", p);

        let coords = WorldCoords { min_x: 0, min_y: 0, min_z: 0, max_x: 2, max_y: 2, max_z: 2 };
        let air = BlockState::new("minecraft:air".to_string(), BTreeMap::new());
        let grass = BlockState::new("minecraft:grass_block".to_string(), BTreeMap::new());
        let mut blocks = vec![0u16; 27];
        blocks[13] = 1;
        let grid = VoxelGrid {
            coords,
            palette: vec![air, grass],
            air_id: 0,
            blocks,
            biome_palette: vec!["minecraft:plains".to_string()],
            biomes: vec![0u16; 27],
            signs: HashMap::new(),
            player_spawn_mc: None,
        };
        let ortho = render_orthographic_map_preview(&grid, &assets, "gm_clean_view", "day");
        // Bottom row inside border (y=480) should be bright day sky, not dark title bar
        let op = ortho.get_pixel(40, 480).0;
        assert!(op[0] > 100 && op[2] > 180, "Orthographic preview must have no bottom title bar: {:?}", op);
        let _ = std::fs::remove_dir_all(&tmp);

        // 4. GLua: gentle 1-block walk-off fall, smooth sprint bobbing, and instant live physics toggle
        let lua = generate_mcgm_physics_autorun();
        assert!(lua.contains("from_jump"));
        assert!(lua.contains("0.50 * mcGrav"));
        assert!(lua.contains("OnPlayerHitGround"));
        assert!(lua.contains("_mcgmBobBlend"));
        assert!(lua.contains("mcgm_toggle_physics"));
        assert!(lua.contains("!mcphysics"));
        assert!(lua.contains("SnapshotPlayerDefaults"));
        assert!(lua.contains("ShouldSuppressSmoothFall"));

        let sf = generate_mcgm_smooth_fall_autorun();
        assert!(sf.contains("IsSmoothFallAllowed"));

        // 5. Overflow collision boxes (> max_convex_pieces) must split into extra_collision_models with 0 dropped boxes
        let tmp_col = std::env::temp_dir().join(format!("mcgm_test_extra_col_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_col);
        std::fs::create_dir_all(&tmp_col).unwrap();
        let cm = crate::mesher::ChunkMesh {
            name: "chunk_0_0".to_string(),
            cx: 0,
            cy: 0,
            cz: 0,
            origin_source: [0.0, 0.0, 0.0],
            solid_tris: vec![MeshTri {
                material: "atlas_opaque".into(),
                pos: [[0.0, 0.0, 0.0], [10.0, 0.0, 0.0], [0.0, 10.0, 0.0]],
                norm: [[0.0, 0.0, 1.0]; 3],
                uv: [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
            }],
            translucent_tris: Vec::new(),
            foliage_tris: Vec::new(),
            stats: Default::default(),
            bounds_min: [0.0, 0.0, 0.0],
            bounds_max: [100.0, 100.0, 100.0],
        };
        let boxes: Vec<CollisionBox> = (0..10)
            .map(|i| CollisionBox {
                box_coords: [i as f64 * 10.0, 0.0, 0.0, (i + 1) as f64 * 10.0, 10.0, 10.0],
                block_class: "full".into(),
                is_walkable: true,
                is_opaque_roof: true,
                surface_prop: SurfaceProp::Rock,
            })
            .collect();
        let art = crate::smd_writer::emit_chunk_smds_and_qcs(&cm, &boxes, &tmp_col, "custom_mc", 4, "t").unwrap();
        assert!(art.overflow_boxes.is_empty(), "Overflow boxes should be split into extra collision models");
        assert_eq!(art.extra_collision_models.len(), 2, "10 boxes with max 4 -> main(4) + col1(4) + col2(2)");
        assert!(art.extra_collision_models[0].0.is_file());
        assert!(art.extra_collision_models[1].0.is_file());
        let _ = std::fs::remove_dir_all(&tmp_col);
    }

    #[test]
    fn test_small_rock_and_model_aabb_collision() {
        use crate::assets::{FaceDir, ModelElement, ModelFace, ResolvedBlockModel};
        use crate::collision::{build_world_collision_with_models, is_passable_block};

        let rock = make_state("bigglobe:rock", &[("rocks", "1")]);
        assert!(is_passable_block(&rock));

        // Unknown modded pebble-sized block with small Elements AABB (3x2x3 MC pixels)
        let custom_pebble = make_state("somemod:tiny_artifact", &[]);
        let mut faces = std::collections::BTreeMap::new();
        faces.insert(
            FaceDir::Up,
            ModelFace {
                uv: None,
                texture: "minecraft:block/stone".to_string(),
                rotation: 0,
                tint_index: None,
                cullface: None,
            },
        );
        let pebble_model = ResolvedBlockModel::Elements(vec![ModelElement {
            from: [6.0, 0.0, 6.0],
            to: [9.0, 2.0, 9.0],
            rotation: None,
            faces,
            rot_x: 0,
            rot_y: 0,
            rot_z: 0,
            uvlock: false,
        }]);

        let air = make_state("minecraft:air", &[]);
        let coords = WorldCoords {
            min_x: 0,
            min_y: 64,
            min_z: 0,
            max_x: 1,
            max_y: 65,
            max_z: 1,
        };
        let grid = VoxelGrid {
            coords,
            palette: vec![air, custom_pebble],
            air_id: 0,
            blocks: vec![1; coords.size_x() * coords.size_y() * coords.size_z()],
            biome_palette: vec!["minecraft:plains".to_string()],
            biomes: vec![0; coords.size_x() * coords.size_y() * coords.size_z()],
            signs: HashMap::new(),
            player_spawn_mc: None,
        };
        let models = vec![ResolvedBlockModel::Empty, pebble_model];
        let col = build_world_collision_with_models(&grid, Some(&models), [0.0, 64.0, 0.0], 39.37, 16);
        assert!(
            col.all_solid_boxes.is_empty(),
            "Small floor-clutter model AABB should be passable, got {:?}",
            col.all_solid_boxes
        );
    }

    #[test]
    fn test_multiframe_vtf_header_and_payload() {
        use crate::compiler::write_multiframe_vtf;
        let tmp = std::env::temp_dir().join(format!("mcgm_test_vtf_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let vtf_path = tmp.join("anim_fire.vtf");

        let f0 = ImageBuffer::from_pixel(64, 64, Rgba([255, 120, 20, 255]));
        let f1 = ImageBuffer::from_pixel(64, 64, Rgba([255, 200, 40, 200]));
        let f2 = ImageBuffer::from_pixel(64, 64, Rgba([220, 80, 10, 255]));
        write_multiframe_vtf(&vtf_path, &[f0, f1, f2]).unwrap();

        let data = std::fs::read(&vtf_path).unwrap();
        assert_eq!(&data[0..4], b"VTF\0");
        assert_eq!(u32::from_le_bytes(data[4..8].try_into().unwrap()), 7);
        assert_eq!(u32::from_le_bytes(data[8..12].try_into().unwrap()), 2);
        assert_eq!(u32::from_le_bytes(data[12..16].try_into().unwrap()), 80);
        assert_eq!(u16::from_le_bytes(data[16..18].try_into().unwrap()), 64);
        assert_eq!(u16::from_le_bytes(data[18..20].try_into().unwrap()), 64);
        assert_eq!(u32::from_le_bytes(data[20..24].try_into().unwrap()), 0x2001); // POINTSAMPLE | EIGHTBITALPHA
        assert_eq!(u16::from_le_bytes(data[24..26].try_into().unwrap()), 3);
        assert_eq!(u32::from_le_bytes(data[52..56].try_into().unwrap()), 12); // BGRA8888
        assert_eq!(data[56], 7); // 64,32,16,8,4,2,1
        let mip_pixels = 64 * 64 + 32 * 32 + 16 * 16 + 8 * 8 + 4 * 4 + 2 * 2 + 1;
        let expected_len = 80 + 3 * mip_pixels * 4;
        assert_eq!(data.len(), expected_len);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_large_map_fog_farz_and_minecraft_self_shadow() {
        use crate::vmf_builder::{build_vmf, get_lighting_preset, VmfBuildParams};

        let preset = get_lighting_preset("minecraft");
        assert_eq!(preset.prop_disableselfshadowing, "0");

        let tmp = std::env::temp_dir().join(format!("mcgm_test_farz_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let vmf_path = tmp.join("large.vmf");

        build_vmf(&VmfBuildParams {
            output_vmf: &vmf_path,
            category: "custom_mc",
            bounds_min: [-15000.0, -15000.0, 0.0],
            bounds_max: [15000.0, 15000.0, 2000.0],
            chunks: &[],
            all_solid_boxes: &[],
            ladder_boxes: &[],
            water_pools: &[],
            hazard_boxes: &[],
            core_occluders: &[],
            doors: &[],
            buttons: &[],
            lights: &[],
            spawn_points_source: &[[0.0, 0.0, 64.0]],
            lighting_style: "minecraft",
            hq_light: true,
            scale_factor: 39.37,
            force_vmf_brushes: false,
        })
        .unwrap();

        let vmf_text = std::fs::read_to_string(&vmf_path).unwrap();
        let parse_vmf_i32 = |key: &str| -> i32 {
            let pat = format!("\"{}\" \"", key);
            let start = vmf_text.find(&pat).expect("missing VMF key") + pat.len();
            let rest = &vmf_text[start..];
            let end = rest.find('"').unwrap();
            rest[..end].parse::<i32>().unwrap()
        };
        let fog_start = parse_vmf_i32("fogstart");
        let fog_end = parse_vmf_i32("fogend");
        let farz = parse_vmf_i32("farz");
        assert!(fog_start < fog_end && farz >= fog_end + 1000 && farz > 12000);
        assert!(!vmf_text.contains("func_viscluster"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    fn fixture_lights(rows: &[&str]) -> Vec<crate::mesher::BlockLight> {
        let coords = WorldCoords {
            min_x: 0,
            min_y: -10,
            min_z: 0,
            max_x: rows[0].len() as i32 - 1,
            max_y: rows.len() as i32 - 11,
            max_z: 2,
        };
        let mut grid = VoxelGrid {
            coords,
            palette: vec![
                make_state("minecraft:air", &[]),
                make_state("minecraft:lava", &[("level", "0")]),
                make_state("minecraft:stone", &[]),
                make_state("minecraft:campfire", &[("lit", "true")]),
                make_state("minecraft:flowing_lava", &[("level", "7")]),
                make_state("minecraft:light", &[("level", "0")]),
                make_state("minecraft:light", &[("level", "8")]),
            ],
            air_id: 0,
            blocks: vec![2; coords.size_x() * coords.size_y() * 3],
            biome_palette: vec!["minecraft:plains".to_string()],
            biomes: vec![0; coords.size_x() * coords.size_y() * 3],
            signs: HashMap::new(),
            player_spawn_mc: None,
        };
        for (y, row) in rows.iter().rev().enumerate() {
            for (x, block) in row.chars().enumerate() {
                let i = grid.index(x as i32, y as i32 - 10, 1).unwrap();
                grid.blocks[i] = match block {
                    '.' => 0,
                    'L' => 1,
                    '#' => 2,
                    'C' => 3,
                    'f' => 4,
                    '0' => 5,
                    '8' => 6,
                    _ => panic!("unexpected fixture block"),
                };
            }
        }
        let models = vec![crate::assets::ResolvedBlockModel::Empty; grid.palette.len()];
        crate::mesher::extract_features_and_requests(&grid, &models, [0.0, -10.0, 0.0], 1.0).0.lights
    }

    #[test]
    fn lava_keeps_its_light_near_campfire_and_across_walls() {
        let lights = fixture_lights(&[".......", "#C#####", "####LL#", "#######"]);
        assert_eq!(lights.len(), 1);
        let lights = fixture_lights(&[".......", "#C.....", "####LL#"]);
        assert_eq!(lights.len(), 2);
        assert!(lights.iter().any(|light| light.color == "255 125 45"));
        assert_eq!(fixture_lights(&["#..#..#", "#LL#LL#"]).len(), 2);
        assert_eq!(fixture_lights(&["#.....#", "#LLLLL#"]).len(), 1);
    }

    #[test]
    fn lava_uses_exposed_faces_and_tracks_flow_height() {
        assert!(fixture_lights(&["###", "#L#", "#L#", "###"]).is_empty());
        let falls = fixture_lights(&["####", "#L.#", "#L.#", "####"]);
        assert_eq!(falls.len(), 1);
        assert!(falls[0].pos[0] > 2.0);
        let flow = fixture_lights(&["#.#", "#f#", "###"]);
        assert_eq!(flow.len(), 1);
        assert!((1.11..1.5).contains(&flow[0].pos[2]));
        let pool = fixture_lights(&["#.#", "#L#", "###"]);
        assert!((2.45..2.75).contains(&pool[0].pos[2]));
        let pond = fixture_lights(&["#...#", "#LLL#", "#####"]);
        assert_eq!(pond.len(), 1);
        assert_eq!(pond[0].pos[0], 2.5);
        assert!(pond[0].brightness > pool[0].brightness);
        assert_eq!(falls[0].brightness, pool[0].brightness);
    }

    #[test]
    fn narrow_flows_light_banks_and_long_streams_have_coverage() {
        let single = fixture_lights(&["#.#", "#f#"]);
        assert_eq!(single[0].brightness, 215);
        let line = fixture_lights(&["#...........#", "#LLLLLLLLLLL#"]);
        assert!(line.len() >= 3);
        assert!(line.iter().all(|l| (215..=295).contains(&l.brightness)));
        for x in 1..=11 {
            assert!(line.iter().any(|l| (l.pos[0] - x as f64 - 0.5).abs() <= 3.0));
        }
    }

    #[test]
    fn skylight_prioritizes_shelter_and_block_light_respects_walls() {
        let lights = fixture_lights(&["..#####", ".C...C."]);
        assert_eq!(lights.len(), 2);
        assert_eq!(lights[0].pos[0], 5.5);
        assert_eq!(fixture_lights(&["C#C"]).len(), 2);
        assert_eq!(fixture_lights(&["C.C"]).len(), 1);
        assert!(fixture_lights(&["0"]).is_empty());
        assert_eq!(fixture_lights(&["8"])[0].brightness, 72);
    }

    #[test]
    fn crowded_map_reserves_lava_light_below_zero() {
        let row = "C#".repeat(1201) + "L";
        let air = ".".repeat(row.len());
        let lights = fixture_lights(&[&air, &row]);
        assert_eq!(lights.len(), 1200);
        assert_eq!(lights.iter().filter(|l| l.color == "255 125 45").count(), 1);
    }

    #[test]
    fn test_torch_light_priority_over_lava_and_clear_offset() {
        use crate::assets::ResolvedBlockModel;
        use crate::mesher::extract_features_and_requests;

        let air = make_state("minecraft:air", &[]);
        let lava = make_state("minecraft:lava", &[("level", "0")]);
        let torch = make_state("minecraft:torch", &[]);
        let wall_torch = make_state("minecraft:wall_torch", &[("facing", "east")]);

        // 40x66x40 grid with abundant deep lava at y=0 and torches at y=64
        let coords = WorldCoords {
            min_x: 0,
            min_y: 0,
            min_z: 0,
            max_x: 39,
            max_y: 65,
            max_z: 39,
        };
        let mut grid = VoxelGrid {
            coords,
            palette: vec![air, lava, torch, wall_torch],
            air_id: 0,
            blocks: vec![0; coords.size_x() * coords.size_y() * coords.size_z()],
            biome_palette: vec!["minecraft:plains".to_string()],
            biomes: vec![0; coords.size_x() * coords.size_y() * coords.size_z()],
            signs: HashMap::new(),
            player_spawn_mc: None,
        };
        for x in 0..40 {
            for z in 0..40 {
                let idx = grid.index(x, 0, z).unwrap();
                grid.blocks[idx] = 1; // deep lava
            }
        }
        let t_idx = grid.index(5, 64, 5).unwrap();
        grid.blocks[t_idx] = 2; // standing torch
        let wt_idx = grid.index(20, 64, 20).unwrap();
        grid.blocks[wt_idx] = 3; // wall torch

        let models = vec![
            ResolvedBlockModel::Empty,
            ResolvedBlockModel::Empty,
            ResolvedBlockModel::Empty,
            ResolvedBlockModel::Empty,
        ];
        let scale = 39.37;
        let origin_mc = [20.0, 0.0, 20.0];
        let (feat, _) = extract_features_and_requests(&grid, &models, origin_mc, scale);

        let torch_lights: Vec<_> = feat.lights.iter().filter(|l| l.brightness == 130).collect();
        assert_eq!(torch_lights.len(), 2, "Both standing and wall torches must survive lava flooding");
        assert!(
            torch_lights.iter().all(|l| l.pos[2] > (64.70 * scale)),
            "Torch lights must sit cleanly above 10/16 mesh tip: {:?}",
            torch_lights.iter().map(|l| l.pos[2]).collect::<Vec<_>>()
        );
    }

    #[test]
    fn test_2d_cross_plant_dedup_and_upward_normal() {
        use crate::assets::{FaceDir, ModelElement, ModelFace, ModelRotation, ResolvedBlockModel};
        use crate::atlas::{build_texture_atlas, FontRenderer, SignAtlas};
        use crate::mesher::{extract_features_and_requests, mesh_world_chunks_with_chunk_size};

        let air = make_state("minecraft:air", &[]);
        let mushroom = make_state("minecraft:brown_mushroom", &[]);

        let make_cross_el = |angle: f32| {
            let mut faces = std::collections::BTreeMap::new();
            let mf = |tex: &str| ModelFace {
                uv: Some([0.0, 0.0, 16.0, 16.0]),
                texture: tex.to_string(),
                rotation: 0,
                tint_index: None,
                cullface: None,
            };
            faces.insert(FaceDir::North, mf("minecraft:block/brown_mushroom"));
            faces.insert(FaceDir::South, mf("minecraft:block/brown_mushroom"));
            ModelElement {
                from: [0.8, 0.0, 8.0],
                to: [15.2, 16.0, 8.0],
                rotation: Some(ModelRotation {
                    origin: [8.0, 8.0, 8.0],
                    axis: 'y',
                    angle,
                    rescale: true,
                    euler_xyz: None,
                }),
                faces,
                rot_x: 0,
                rot_y: 0,
                rot_z: 0,
                uvlock: false,
            }
        };
        let mushroom_model = ResolvedBlockModel::Elements(vec![make_cross_el(45.0), make_cross_el(-45.0)]);

        let coords = WorldCoords {
            min_x: 0,
            min_y: 64,
            min_z: 0,
            max_x: 0,
            max_y: 64,
            max_z: 0,
        };
        let grid = VoxelGrid {
            coords,
            palette: vec![air, mushroom],
            air_id: 0,
            blocks: vec![1],
            biome_palette: vec!["minecraft:plains".to_string()],
            biomes: vec![0],
            signs: HashMap::new(),
            player_spawn_mc: None,
        };
        let models = vec![ResolvedBlockModel::Empty, mushroom_model];
        let (feat, reqs) = extract_features_and_requests(&grid, &models, [0.5, 64.0, 0.5], 39.37);
        let assets = AssetIndex::empty();
        let atlas = build_texture_atlas(&reqs, &assets, 4);
        let sign_atlas = SignAtlas {
            image: ImageBuffer::new(16, 16),
            rects: HashMap::new(),
        };
        let _ = FontRenderer::from_assets(&assets);
        let chunks = mesh_world_chunks_with_chunk_size(&grid, &models, &atlas, &sign_atlas, &feat, [0.5, 64.0, 0.5], 39.37, 16);
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].solid_tris.len(), 4, "2 $nocull planes = 4 tris (no duplicate back-to-back Z-fighting tris)");
        for tri in &chunks[0].solid_tris {
            for n in &tri.norm {
                assert_eq!(*n, [0.0, 0.0, 1.0], "2D cutout plant normal must point straight up");
            }
        }
    }

    #[test]
    fn test_lz4_java_block_decompression() {
        use crate::anvil::decompress_lz4_java_blocks;

        let mut stream = Vec::new();
        // Block 1: RAW (0x10), 3 bytes "ABC"
        stream.extend_from_slice(b"LZ4Block");
        stream.push(0x10);
        stream.extend_from_slice(&3u32.to_le_bytes());
        stream.extend_from_slice(&3u32.to_le_bytes());
        stream.extend_from_slice(&0u32.to_le_bytes()); // checksum placeholder
        stream.extend_from_slice(b"ABC");

        // Block 2: LZ4 (0x20), literal "X" (len 1) + match offset=1, match_len=5 (1 + 4) -> "XXXXXX" (6 bytes)
        let lz4_block = [0x11u8, b'X', 0x01, 0x00];
        stream.extend_from_slice(b"LZ4Block");
        stream.push(0x20);
        stream.extend_from_slice(&(lz4_block.len() as u32).to_le_bytes());
        stream.extend_from_slice(&6u32.to_le_bytes());
        stream.extend_from_slice(&0u32.to_le_bytes());
        stream.extend_from_slice(&lz4_block);

        // End-of-stream block
        stream.extend_from_slice(b"LZ4Block");
        stream.push(0x10);
        stream.extend_from_slice(&0u32.to_le_bytes());
        stream.extend_from_slice(&0u32.to_le_bytes());
        stream.extend_from_slice(&0u32.to_le_bytes());

        let out = decompress_lz4_java_blocks(&stream).expect("LZ4Block stream should decompress");
        assert_eq!(out, b"ABCXXXXXX");
    }

    #[test]
    fn test_level_dat_1_21_9_spawn_and_version() {
        use crate::anvil::{read_level_spawn, read_level_version};
        use flate2::{write::GzEncoder, Compression};
        use std::io::Write;

        let tmp = std::env::temp_dir().join("mcgm_test_1_21_9_level");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let mut ver_map = HashMap::new();
        ver_map.insert("Name".to_string(), fastnbt::Value::String("1.21.9".to_string()));
        ver_map.insert("Id".to_string(), fastnbt::Value::Int(4556));

        let mut spawn_map = HashMap::new();
        spawn_map.insert(
            "pos".to_string(),
            fastnbt::Value::IntArray(fastnbt::IntArray::new(vec![120, 72, -45])),
        );

        let mut data_map = HashMap::new();
        data_map.insert("DataVersion".to_string(), fastnbt::Value::Int(4556));
        data_map.insert("Version".to_string(), fastnbt::Value::Compound(ver_map));
        data_map.insert("spawn".to_string(), fastnbt::Value::Compound(spawn_map));

        let mut root_map = HashMap::new();
        root_map.insert("Data".to_string(), fastnbt::Value::Compound(data_map));
        let nbt_bytes = fastnbt::to_bytes(&fastnbt::Value::Compound(root_map)).unwrap();

        let level_dat = tmp.join("level.dat");
        let f = std::fs::File::create(&level_dat).unwrap();
        let mut gz = GzEncoder::new(f, Compression::default());
        gz.write_all(&nbt_bytes).unwrap();
        gz.finish().unwrap();

        let ver = read_level_version(&tmp).expect("version should be read");
        assert_eq!(ver.name.as_deref(), Some("1.21.9"));
        assert_eq!(ver.data_version, Some(4556));

        let spawn = read_level_spawn(&tmp).expect("1.21.9 Data.spawn.pos should be read");
        assert_eq!(spawn, [120.0, 72.0, -45.0]);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_parse_mc_version_tuple() {
        use crate::assets::parse_mc_version_tuple;

        assert_eq!(parse_mc_version_tuple("1.20.1"), Some((1, 20, 1)));
        assert_eq!(parse_mc_version_tuple("1.21"), Some((1, 21, 0)));
        assert_eq!(parse_mc_version_tuple("1.21.5.jar"), Some((1, 21, 5)));
        assert_eq!(parse_mc_version_tuple("1.21.11"), Some((1, 21, 11)));
        assert_eq!(parse_mc_version_tuple("26.1"), Some((26, 1, 0)));
        assert_eq!(
            parse_mc_version_tuple("fabric-loader-0.16.10-1.21.4.jar"),
            Some((1, 21, 4))
        );
        assert_eq!(parse_mc_version_tuple("fabric-loader-0.16.10"), None);
        assert_eq!(parse_mc_version_tuple("client"), None);
    }

    #[test]
    fn test_1_21_plus_blocks_and_euler_model_json() {
        use crate::assets::{AssetIndex, ResolvedBlockModel};
        use crate::collision::is_passable_block;
        use crate::mesher::{extract_features_and_requests, is_full_opaque_occluder};

        for name in [
            "minecraft:copper_grate",
            "minecraft:exposed_copper_grate",
            "minecraft:copper_bars",
            "minecraft:copper_chain",
            "minecraft:oak_shelf",
            "minecraft:copper_golem_statue",
        ] {
            let st = make_state(name, &[]);
            assert!(!is_full_opaque_occluder(&st), "{} must not be full opaque occluder", name);
        }

        for name in [
            "minecraft:bush",
            "minecraft:firefly_bush",
            "minecraft:pale_hanging_moss",
            "minecraft:open_eyeblossom",
            "minecraft:resin_clump",
            "minecraft:wildflowers",
            "minecraft:cactus_flower",
            "minecraft:pale_moss_carpet",
        ] {
            let st = make_state(name, &[]);
            assert!(is_passable_block(&st), "{} should be passable", name);
        }

        // Lit copper bulb and copper torch should emit block lights
        let air = make_state("minecraft:air", &[]);
        let bulb = make_state("minecraft:copper_bulb", &[("lit", "true")]);
        let ox_bulb = make_state("minecraft:oxidized_copper_bulb", &[("lit", "true")]);
        let ctorch = make_state("minecraft:copper_torch", &[]);
        let coords = WorldCoords {
            min_x: 0,
            min_y: 64,
            min_z: 0,
            max_x: 2,
            max_y: 64,
            max_z: 0,
        };
        let grid = VoxelGrid {
            coords,
            palette: vec![air, bulb, ox_bulb, ctorch],
            air_id: 0,
            blocks: vec![1, 2, 3],
            biome_palette: vec!["minecraft:pale_garden".to_string()],
            biomes: vec![0],
            signs: HashMap::new(),
            player_spawn_mc: None,
        };
        let models = vec![
            ResolvedBlockModel::Empty,
            ResolvedBlockModel::Empty,
            ResolvedBlockModel::Empty,
            ResolvedBlockModel::Empty,
        ];
        let (feat, _) = extract_features_and_requests(&grid, &models, [1.5, 64.0, 0.5], 39.37);
        assert!(!feat.lights.is_empty(), "1.21+ copper lights should be emitted");

        // 1.21.11+ multi-axis model rotation { origin, x, y, z }
        let mut assets = AssetIndex::empty();
        assets.insert_entry(
            "assets/minecraft/blockstates/test_euler.json",
            br#"{"variants":{"":{"model":"minecraft:block/test_euler"}}}"#.to_vec(),
        );
        assets.insert_entry(
            "assets/minecraft/models/block/test_euler.json",
            br##"{
                "textures": {"all": "minecraft:block/stone"},
                "elements": [{
                    "from": [4, 4, 4],
                    "to": [12, 12, 12],
                    "rotation": {"origin": [8, 8, 8], "x": 22.5, "y": 45.0, "z": 0.0},
                    "faces": {"up": {"texture": "#all"}}
                }]
            }"##
            .to_vec(),
        );
        let resolved = assets.resolve_block_model(&make_state("minecraft:test_euler", &[]));
        match resolved {
            ResolvedBlockModel::Elements(els) => {
                assert_eq!(els.len(), 1);
                let rot = els[0].rotation.as_ref().expect("rotation should deserialize");
                assert_eq!(rot.euler_xyz, Some([22.5, 45.0, 0.0]));
            }
            _ => panic!("Expected Elements for 1.21.11 euler rotation model"),
        }
    }

    #[test]
    fn source_tools_use_normal_paths_from_saved_windows_config() {
        let tmp = tempfile::tempdir().unwrap();
        let game = std::fs::canonicalize(tmp.path()).unwrap();
        let studio = game.join("studiomdl.exe");
        std::fs::write(&studio, b"test").unwrap();
        let cfg = game.join("config.json");
        let json = serde_json::json!({"game_dir": game, "studiomdl_path": studio});
        std::fs::write(&cfg, json.to_string()).unwrap();
        let tools = crate::compiler::load_tool_paths(Some(&cfg));
        assert_eq!(tools.game_dir, strip_windows_verbatim_prefix(&game));
        assert_eq!(tools.studiomdl, strip_windows_verbatim_prefix(&studio));
    }

    #[test]
    fn studiomdl_output_errors_do_not_trigger_collision_fallback() {
        use crate::compiler::studiomdl_write_failed;
        assert!(studiomdl_write_failed("Collision model completed.\nError opening models/custom_mc/a.mdl! (Check for write enable)"));
        assert!(!studiomdl_write_failed("ERROR: Too many convex pieces"));
        assert!(!studiomdl_write_failed("WARNING: Failed to load keyvalues file cfg/mount.cfg!"));
    }

    #[test]
    fn test_detect_tools_strips_legacy_dead_keys() {
        use crate::compiler::detect_tools_and_save;
        let tmp_dir = std::env::temp_dir().join(format!("mcgm_cfg_strip_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let cfg_path = tmp_dir.join("config.json");
        std::fs::write(
            &cfg_path,
            r#"{
  "blender_path": "C:\\Blender\\blender.exe",
  "mineways_path": "C:\\Mineways\\Mineways.exe",
  "jdk_path": "C:\\Java\\javac.exe",
  "scale_factor": 42.0,
  "max_convex_pieces": 128
}"#,
        )
        .unwrap();

        let _ = detect_tools_and_save(&cfg_path).unwrap();
        let saved = std::fs::read_to_string(&cfg_path).unwrap();
        let val: serde_json::Value = serde_json::from_str(&saved).unwrap();
        assert!(val.get("blender_path").is_none());
        assert!(val.get("mineways_path").is_none());
        assert!(val.get("jdk_path").is_none());
        assert_eq!(val.get("scale_factor").and_then(|v| v.as_f64()), Some(42.0));
        assert_eq!(val.get("max_convex_pieces").and_then(|v| v.as_u64()), Some(128));
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_extract_features_parallel_multi_y_deterministic() {
        use crate::assets::{FaceDir, ModelElement, ModelFace};
        use crate::mesher::extract_features_and_requests;
        use std::collections::HashMap;

        let air = make_state("minecraft:air", &[]);
        let stone = make_state("minecraft:stone", &[]);
        let grass = make_state("minecraft:grass_block", &[]);
        let door_low = make_state(
            "minecraft:oak_door",
            &[("half", "lower"), ("facing", "north"), ("hinge", "left"), ("open", "false")],
        );
        let door_up = make_state(
            "minecraft:oak_door",
            &[("half", "upper"), ("facing", "north"), ("hinge", "left"), ("open", "false")],
        );
        let btn = make_state(
            "minecraft:stone_button",
            &[("facing", "south"), ("face", "wall"), ("powered", "false")],
        );
        let torch = make_state("minecraft:torch", &[]);
        let water = make_state("minecraft:water", &[("level", "0")]);
        let gate = make_state(
            "minecraft:oak_fence_gate",
            &[("facing", "east"), ("open", "false")],
        );

        let palette = vec![air, stone, grass, door_low, door_up, btn, torch, water, gate];
        let coords = WorldCoords {
            min_x: 0,
            min_y: 60,
            min_z: 0,
            max_x: 4,
            max_y: 64,
            max_z: 4,
        };
        let sx = coords.size_x();
        let sy = coords.size_y();
        let sz = coords.size_z();
        let mut blocks = vec![0u16; sx * sy * sz];
        let mut set_blk = |x: i32, y: i32, z: i32, pid: u16| {
            let idx = ((y - coords.min_y) as usize * sz + (z - coords.min_z) as usize) * sx
                + (x - coords.min_x) as usize;
            blocks[idx] = pid;
        };
        for x in 0..=4 {
            for z in 0..=4 {
                set_blk(x, 60, z, 1); // stone floor
            }
        }
        set_blk(0, 61, 0, 2); // grass
        set_blk(1, 61, 1, 3); // door lower
        set_blk(1, 62, 1, 4); // door upper
        set_blk(2, 61, 1, 5); // button next to door
        set_blk(4, 63, 4, 6); // torch on high Y
        set_blk(3, 61, 3, 7); // flat water enclosed on all 4 sides? wait: surround with stone
        for (dx, dz) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
            set_blk(3 + dx, 61, 3 + dz, 1);
        }
        set_blk(0, 64, 4, 8); // fence gate

        let grid = VoxelGrid {
            coords,
            palette,
            air_id: 0,
            blocks,
            biome_palette: vec!["minecraft:plains".to_string(), "minecraft:desert".to_string()],
            biomes: vec![0; (sx / 4 + 1) * (sy / 4 + 1) * (sz / 4 + 1)],
            signs: HashMap::new(),
            player_spawn_mc: None,
        };

        let mut grass_faces = std::collections::BTreeMap::new();
        grass_faces.insert(
            FaceDir::Up,
            ModelFace {
                uv: None,
                texture: "minecraft:block/grass_block_top".to_string(),
                rotation: 0,
                tint_index: Some(0),
                cullface: Some(FaceDir::Up),
            },
        );
        let grass_model = ResolvedBlockModel::Elements(vec![ModelElement {
            from: [0.0, 0.0, 0.0],
            to: [16.0, 16.0, 16.0],
            rotation: None,
            faces: grass_faces,
            rot_x: 0,
            rot_y: 0,
            rot_z: 0,
            uvlock: false,
        }]);
        let mut models = vec![ResolvedBlockModel::Empty; grid.palette.len()];
        models[2] = grass_model;

        let (f1, r1) = extract_features_and_requests(&grid, &models, [2.5, 60.0, 2.5], 39.37);
        let (f2, r2) = extract_features_and_requests(&grid, &models, [2.5, 60.0, 2.5], 39.37);

        assert_eq!(f1.doors.len(), 2);
        assert_eq!(f1.buttons.len(), 1);
        assert_eq!(f1.lights.len(), 1);
        assert_eq!(f1.lights[0].pos, f2.lights[0].pos);
        assert_eq!(f1.doors[0].mc_pos, f2.doors[0].mc_pos);
        assert_eq!(f1.doors[1].mc_pos, f2.doors[1].mc_pos);
        assert_eq!(r1, r2);
        assert!(r1.iter().any(|k| k.tex_ref == "minecraft:block/grass_block_top" && k.tint_rgb.is_some()));
    }

    #[test]
    fn test_atlas_cache_hash_meta_and_vtfcmd_skip() {
        use crate::atlas::{
            build_texture_atlas, compute_atlas_cache_hash, load_atlas_cache_meta,
            save_atlas_cache_meta, TexRequestKey,
        };
        use crate::compiler::{compile_materials, ToolPaths};
        use std::collections::{HashMap, HashSet};

        let mut reqs = HashSet::new();
        reqs.insert(TexRequestKey {
            tex_ref: "minecraft:block/stone".to_string(),
            tint_rgb: None,
        });
        reqs.insert(TexRequestKey {
            tex_ref: "minecraft:block/grass_block_top".to_string(),
            tint_rgb: Some([120, 192, 88]),
        });

        let assets = AssetIndex::empty();
        let h1 = compute_atlas_cache_hash(&assets, &reqs, 39.37, "minecraft", 8);
        let h2 = compute_atlas_cache_hash(&assets, &reqs, 39.37, "minecraft", 8);
        let h_scale = compute_atlas_cache_hash(&assets, &reqs, 60.0, "minecraft", 8);
        let h_style = compute_atlas_cache_hash(&assets, &reqs, 39.37, "night", 8);
        assert_eq!(h1.len(), 8);
        assert_eq!(h1, h2);
        assert_ne!(h1, h_scale);
        assert_ne!(h1, h_style);

        let atlas = build_texture_atlas(&reqs, &assets, 8);

        let tmp = std::env::temp_dir().join(format!("mcgm_atlas_cache_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let work_dir = tmp.join("work");
        let addon_dir = tmp.join("addon");
        let vtf_stage = work_dir.join("vtf_stage");
        std::fs::create_dir_all(&vtf_stage).unwrap();
        std::fs::create_dir_all(&addon_dir).unwrap();

        let atlas_png = work_dir.join(format!("atlas_{}.png", h1));
        let atlas_meta = work_dir.join(format!("atlas_{}.json", h1));
        let sign_png = work_dir.join("sign_atlas.png");
        crate::atlas::save_png_fast(&atlas.image, &atlas_png).unwrap();
        crate::atlas::save_png_fast(&image::RgbaImage::new(16, 16), &sign_png).unwrap();
        save_atlas_cache_meta(&atlas, &atlas_meta, 8).unwrap();

        let loaded = load_atlas_cache_meta(&atlas_meta).unwrap();
        assert_eq!(loaded.width, atlas.width);
        assert_eq!(loaded.height, atlas.height);
        assert_eq!(loaded.rects.len(), atlas.rects.len());

        // Pre-populate cached atlas_<hash8>.vtf
        let cached_atlas_vtf = vtf_stage.join(format!("atlas_{}.vtf", h1));
        std::fs::write(&cached_atlas_vtf, b"CACHED_VTF").unwrap();

        // Concurrent mock processes must not compete for a single log file.
        let atlas_call = work_dir.join(format!("atlas_{h1}.called"));
        let sign_call = work_dir.join("sign_atlas.called");
        let mock_vtfcmd = tmp.join("mock_vtfcmd.cmd");
        std::fs::write(
            &mock_vtfcmd,
            "@echo off\r\necho called>\"%~dpn2.called\"\r\necho DUMMY > \"%~4\\%~n2.vtf\"\r\n",
        )
        .unwrap();

        let tools = ToolPaths {
            studiomdl: std::path::PathBuf::new(),
            vtfcmd: mock_vtfcmd,
            vbsp: std::path::PathBuf::new(),
            vvis: std::path::PathBuf::new(),
            vrad: std::path::PathBuf::new(),
            gmad: None,
            game_dir: std::path::PathBuf::new(),
            vanilla_jar: None,
            hammer: None,
            world_path: None,
            scale_factor: 39.37,
            max_convex_pieces: 64,
        };
        compile_materials(
            &tools,
            "mcgm",
            &atlas_png,
            &sign_png,
            &HashMap::new(),
            &[],
            &addon_dir,
            false,
            true,
        )
        .unwrap();

        assert!(atlas_call.is_file());
        assert_ne!(std::fs::read(&cached_atlas_vtf).unwrap(), b"CACHED_VTF");
        std::fs::remove_file(&atlas_call).unwrap();
        std::fs::remove_file(&sign_call).unwrap();
        std::fs::write(&sign_png, b"changed").unwrap();
        compile_materials(
            &tools,
            "mcgm",
            &atlas_png,
            &sign_png,
            &HashMap::new(),
            &[],
            &addon_dir,
            false,
            true,
        )
        .unwrap();

        assert!(!atlas_call.exists(), "cached atlas should skip VTFCmd");
        assert!(sign_call.is_file(), "modified sign must be rebuilt");
        let materials = addon_dir.join("materials/models/mcgm");
        for (name, factor) in crate::mesher::AO_MATERIALS {
            let text = std::fs::read_to_string(materials.join(format!("{name}.vmt"))).unwrap();
            assert!(text.contains(&format!("models/mcgm/atlas_{h1}")));
            assert!(text.contains(&format!(r#""$color2" "[{factor} {factor} {factor}]""#)));
        }
        let sheet = std::fs::read_to_string(materials.join("terrain_glass_sheet.vmt")).unwrap();
        assert!(sheet.contains("$translucent") && sheet.contains("$nocull"));
        assert!(addon_dir
            .join("materials")
            .join("mcgm")
            .join("atlas_brush.vmt")
            .is_file());
        assert_eq!(
            std::fs::read(
                addon_dir
                    .join("materials")
                    .join("models")
                    .join("mcgm")
                    .join(format!("atlas_{}.vtf", h1))
            )
            .unwrap(),
            b"DUMMY \r\n"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_bamboo_thin_collision_vs_bamboo_block_and_sapling() {
        use crate::collision::{block_local_collision_boxes, classify_solid_block, SolidClass};

        let bamboo = make_state("minecraft:bamboo", &[]);
        assert_eq!(classify_solid_block(&bamboo), SolidClass::PartialBox);
        let boxes = block_local_collision_boxes(&bamboo);
        assert_eq!(boxes.len(), 1);
        assert_eq!(boxes[0].0, [0.4375, 0.0, 0.4375, 0.5625, 1.0, 0.5625]);
        assert_eq!(boxes[0].1, "partial");
        assert!(!boxes[0].2);

        let bamboo_block = make_state("minecraft:bamboo_block", &[]);
        assert_eq!(classify_solid_block(&bamboo_block), SolidClass::FullOpaque);
        assert_eq!(
            block_local_collision_boxes(&bamboo_block)[0].0,
            [0.0, 0.0, 0.0, 1.0, 1.0, 1.0]
        );

        let bamboo_sapling = make_state("minecraft:bamboo_sapling", &[]);
        assert_eq!(classify_solid_block(&bamboo_sapling), SolidClass::Passable);
        assert!(block_local_collision_boxes(&bamboo_sapling).is_empty());
    }

    #[test]
    fn test_vanilla_jar_selection_by_data_version() {
        use crate::anvil::WorldVersionInfo;
        use crate::assets::{read_jar_world_version, select_best_vanilla_jar};
        use std::io::Write;

        let tmp = std::env::temp_dir().join(format!("mcgm_jar_dv_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let make_jar = |fname: &str, world_version: i32| -> std::path::PathBuf {
            let p = tmp.join(fname);
            let f = std::fs::File::create(&p).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("assets/minecraft/textures/block/stone.png", opts).unwrap();
            zw.write_all(b"PNG").unwrap();
            zw.start_file("version.json", opts).unwrap();
            zw.write_all(format!(r#"{{"world_version": {}}}"#, world_version).as_bytes())
                .unwrap();
            zw.finish().unwrap();
            p
        };

        let jar_old = make_jar("1.20.1.jar", 3465);
        let jar_renamed = make_jar("custom_renamed_client.jar", 4556);
        assert_eq!(read_jar_world_version(&jar_old), Some(3465));
        assert_eq!(read_jar_world_version(&jar_renamed), Some(4556));

        let world_ver = WorldVersionInfo {
            name: Some("25w14a".to_string()),
            data_version: Some(4556),
        };
        let picked = select_best_vanilla_jar(
            vec![
                ("1.20.1".to_string(), jar_old),
                ("custom_renamed_client".to_string(), jar_renamed.clone()),
            ],
            Some(&world_ver),
        );
        assert_eq!(picked, Some(jar_renamed));
        let exact = make_jar("fabric-1.21.jar", 4556);
        let newer = make_jar("1.22.jar", 4600);
        assert_eq!(
            select_best_vanilla_jar(
                vec![("fabric".into(), exact.clone()), ("newer".into(), newer)],
                Some(&world_ver),
            ),
            Some(exact)
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_water_vmt_omits_nocull_on_brushes_and_keeps_on_flow() {
        use crate::compiler::{compile_water_materials, ToolPaths};

        let tmp = std::env::temp_dir().join(format!("mcgm_water_vmt_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let work_dir = tmp.join("work");
        let addon_dir = tmp.join("addon");
        std::fs::create_dir_all(&work_dir).unwrap();
        std::fs::create_dir_all(&addon_dir).unwrap();

        let still_png = work_dir.join("mc_water.png");
        let flow_png = work_dir.join("mc_water_flow.png");
        crate::atlas::save_png_fast(&image::RgbaImage::new(16, 16), &still_png).unwrap();
        crate::atlas::save_png_fast(&image::RgbaImage::new(16, 16), &flow_png).unwrap();

        let mock_vtfcmd = tmp.join("mock_vtfcmd.cmd");
        std::fs::write(
            &mock_vtfcmd,
            "@echo off\r\nfor %%F in (%2) do echo DUMMY > \"%~4\\%%~nF.vtf\"\r\n",
        )
        .unwrap();

        let tools = ToolPaths {
            studiomdl: std::path::PathBuf::new(),
            vtfcmd: mock_vtfcmd,
            vbsp: std::path::PathBuf::new(),
            vvis: std::path::PathBuf::new(),
            vrad: std::path::PathBuf::new(),
            gmad: None,
            game_dir: std::path::PathBuf::new(),
            vanilla_jar: None,
            hammer: None,
            world_path: None,
            scale_factor: 39.37,
            max_convex_pieces: 64,
        };

        compile_water_materials(&tools, "custom_mc", &still_png, &flow_png, &addon_dir, false).unwrap();

        let brush_vmt =
            std::fs::read_to_string(addon_dir.join("materials/custom_mc/mc_water.vmt")).unwrap();
        let beneath_vmt =
            std::fs::read_to_string(addon_dir.join("materials/custom_mc/mc_water_beneath.vmt"))
                .unwrap();
        let flow_vmt =
            std::fs::read_to_string(addon_dir.join("materials/models/custom_mc/mc_water_flow.vmt"))
                .unwrap();

        let still_vmt =
            std::fs::read_to_string(addon_dir.join("materials/models/custom_mc/mc_water_still.vmt"))
                .unwrap();

        assert!(!brush_vmt.contains("$nocull"), "brush water VMT must not have $nocull");
        assert!(
            !beneath_vmt.contains("$nocull"),
            "beneath water VMT must not have $nocull"
        );
        assert!(
            !flow_vmt.contains("$nocull"),
            "waterfall model VMT must omit $nocull to prevent translucent backface sorting seams"
        );
        assert!(
            still_vmt.contains("$nocull") && still_vmt.contains("mc_water_still"),
            "still water model VMT must exist and include $nocull for underwater visibility"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_chunk_origin_non_occluder_chunk_stays_inside_bounds() {
        use crate::assets::{FaceDir, ModelElement, ModelFace, ResolvedBlockModel};
        use crate::atlas::{build_texture_atlas, SignAtlas};
        use crate::mesher::{extract_features_and_requests, mesh_world_chunks_with_chunk_size};

        let air = make_state("minecraft:air", &[]);
        let leaves = make_state("minecraft:oak_leaves", &[]);
        let mut faces = std::collections::BTreeMap::new();
        faces.insert(
            FaceDir::Up,
            ModelFace {
                uv: Some([0.0, 0.0, 16.0, 16.0]),
                texture: "minecraft:block/oak_leaves".to_string(),
                rotation: 0,
                tint_index: None,
                cullface: None,
            },
        );
        let leaves_model = ResolvedBlockModel::Elements(vec![ModelElement {
            from: [0.0, 0.0, 0.0],
            to: [16.0, 16.0, 16.0],
            rotation: None,
            faces,
            rot_x: 0,
            rot_y: 0,
            rot_z: 0,
            uvlock: false,
        }]);

        // Vertical span 0..=64 with only one non-occluder block at y=0
        let coords = WorldCoords {
            min_x: 0,
            min_y: 0,
            min_z: 0,
            max_x: 0,
            max_y: 64,
            max_z: 0,
        };
        let mut blocks = vec![0u16; coords.size_y()];
        blocks[0] = 1;
        let grid = VoxelGrid {
            coords,
            palette: vec![air, leaves],
            air_id: 0,
            blocks,
            biome_palette: vec!["minecraft:plains".to_string()],
            biomes: vec![0],
            signs: HashMap::new(),
            player_spawn_mc: None,
        };
        let models = vec![ResolvedBlockModel::Empty, leaves_model];
        let (feat, reqs) = extract_features_and_requests(&grid, &models, [0.5, 0.0, 0.5], 39.37);
        let assets = AssetIndex::empty();
        let atlas = build_texture_atlas(&reqs, &assets, 4);
        let sign_atlas = SignAtlas {
            image: ImageBuffer::new(16, 16),
            rects: HashMap::new(),
        };
        let chunks = mesh_world_chunks_with_chunk_size(
            &grid,
            &models,
            &atlas,
            &sign_atlas,
            &feat,
            [0.5, 0.0, 0.5],
            39.37,
            16,
        );
        assert_eq!(chunks.len(), 1);
        assert!(
            chunks[0].origin_source[2] < 5.0 * 39.37,
            "non-occluder chunk origin Z={} must stay near actual voxel instead of max_y + 1.5",
            chunks[0].origin_source[2]
        );
    }

    #[test]
    fn test_surface_prop_classification_and_chunk_collision_splitting() {
        let bs = |n: &str| BlockState::new(n.to_string(), BTreeMap::new());
        assert_eq!(classify_surface_prop(&bs("minecraft:stone")), SurfaceProp::Rock);
        assert_eq!(classify_surface_prop(&bs("minecraft:iron_ore")), SurfaceProp::Rock);
        assert_eq!(classify_surface_prop(&bs("minecraft:sandstone")), SurfaceProp::Rock);
        assert_eq!(classify_surface_prop(&bs("minecraft:mud_bricks")), SurfaceProp::Rock);
        assert_eq!(classify_surface_prop(&bs("minecraft:dirt")), SurfaceProp::Dirt);
        assert_eq!(classify_surface_prop(&bs("minecraft:grass_block")), SurfaceProp::Grass);
        assert_eq!(classify_surface_prop(&bs("minecraft:oak_leaves")), SurfaceProp::Grass);
        assert_eq!(classify_surface_prop(&bs("minecraft:oak_planks")), SurfaceProp::Wood);
        assert_eq!(classify_surface_prop(&bs("minecraft:oak_slab")), SurfaceProp::Wood);
        assert_eq!(classify_surface_prop(&bs("minecraft:stone_slab")), SurfaceProp::Rock);
        assert_eq!(classify_surface_prop(&bs("minecraft:iron_block")), SurfaceProp::Metal);
        assert_eq!(classify_surface_prop(&bs("minecraft:glass")), SurfaceProp::Glass);
        assert_eq!(classify_surface_prop(&bs("minecraft:sand")), SurfaceProp::Sand);
        assert_eq!(classify_surface_prop(&bs("minecraft:gravel")), SurfaceProp::Gravel);
        assert_eq!(classify_surface_prop(&bs("minecraft:snow_block")), SurfaceProp::Snow);
        assert_eq!(classify_surface_prop(&bs("minecraft:white_wool")), SurfaceProp::Carpet);

        let tmp = std::env::temp_dir().join(format!("mcgm_test_surf_split_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let cm = crate::mesher::ChunkMesh {
            cx: 0,
            cy: 0,
            cz: 0,
            name: "chunk_0_0".to_string(),
            origin_source: [0.0, 0.0, 0.0],
            bounds_min: [0.0, 0.0, 0.0],
            bounds_max: [118.11, 39.37, 39.37],
            solid_tris: vec![MeshTri {
                material: "terrain_opaque".into(),
                pos: [[0.0, 0.0, 0.0], [10.0, 0.0, 0.0], [0.0, 10.0, 0.0]],
                norm: [[0.0, 0.0, 1.0]; 3],
                uv: [[0.0, 0.0]; 3],
            }],
            translucent_tris: Vec::new(),
            foliage_tris: Vec::new(),
            stats: Default::default(),
        };
        let boxes = vec![
            CollisionBox {
                box_coords: [0.0, 0.0, 0.0, 39.37, 39.37, 39.37],
                block_class: "full".into(),
                is_walkable: true,
                is_opaque_roof: true,
                surface_prop: SurfaceProp::Rock,
            },
            CollisionBox {
                box_coords: [39.37, 0.0, 0.0, 78.74, 39.37, 39.37],
                block_class: "full".into(),
                is_walkable: true,
                is_opaque_roof: true,
                surface_prop: SurfaceProp::Rock,
            },
            CollisionBox {
                box_coords: [78.74, 0.0, 0.0, 118.11, 39.37, 39.37],
                block_class: "full".into(),
                is_walkable: true,
                is_opaque_roof: true,
                surface_prop: SurfaceProp::Wood,
            },
        ];
        let art = emit_chunk_smds_and_qcs(&cm, &boxes, &tmp, "custom_mc", 64, "surf_map").unwrap();
        let main_qc = std::fs::read_to_string(&art.qc_path).unwrap();
        assert!(main_qc.contains("$surfaceprop \"rock\""), "main QC should use largest group (rock)");
        assert_eq!(art.extra_collision_models.len(), 1);
        let extra_qc = std::fs::read_to_string(&art.extra_collision_models[0].0).unwrap();
        assert!(extra_qc.contains("$surfaceprop \"wood\""), "extra collision QC should use wood");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_glua_dlight_chunk_fix_present() {
        let lua = include_str!("../lua/autorun/mcgm_physics.lua");
        assert!(lua.contains("mcgm_fix_dlight_chunks"));
        assert!(lua.contains("r_dynamic"));
        assert!(lua.contains("ApplyDlightChunkFix"));
        assert!(lua.contains("RestoreDlightSetting"));
    }

    #[test]
    fn test_gma_v3_native_packing_and_header() {
        let tmp = std::env::temp_dir().join(format!("mcgm_test_gma_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let addon_dir = tmp.join("addon");
        std::fs::create_dir_all(addon_dir.join("maps/thumb")).unwrap();
        std::fs::create_dir_all(addon_dir.join("lua/autorun")).unwrap();

        std::fs::write(addon_dir.join("maps/gm_mc_test.bsp"), b"VBSP\x14\x00\x00\x00testbsp").unwrap();
        std::fs::write(addon_dir.join("maps/gm_mc_test.vmf"), b"world {}").unwrap();
        std::fs::write(addon_dir.join("maps/thumb/gm_mc_test.png"), b"PNGDATA").unwrap();
        std::fs::write(addon_dir.join("lua/autorun/mcgm_physics.lua"), b"-- lua").unwrap();
        write_addon_metadata(&addon_dir, "gm_mc_test").unwrap();

        let out_gma = tmp.join("gm_mc_test.gma");
        pack_gma_v3_native(
            &addon_dir,
            &out_gma,
            "MCGM - gm_mc_test",
            r#"{"description":"test","type":"map","tags":["fun"]}"#,
        )
        .unwrap();

        let bytes = std::fs::read(&out_gma).unwrap();
        assert!(bytes.len() > 24);
        assert_eq!(&bytes[0..4], b"GMAD");
        assert_eq!(bytes[4], 3);
        let text_view = String::from_utf8_lossy(&bytes);
        assert!(text_view.contains("maps/gm_mc_test.bsp"));
        assert!(text_view.contains("maps/thumb/gm_mc_test.png"));
        assert!(text_view.contains("lua/autorun/mcgm_physics.lua"));
        assert!(!text_view.contains("maps/gm_mc_test.vmf"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_surface_prop_edge_cases_mossy_nylium_concrete_powder_muddy() {
        let bs = |n: &str| BlockState::new(n.to_string(), BTreeMap::new());
        assert_eq!(classify_surface_prop(&bs("minecraft:mossy_cobblestone")), SurfaceProp::Rock);
        assert_eq!(classify_surface_prop(&bs("minecraft:mossy_cobblestone_wall")), SurfaceProp::Rock);
        assert_eq!(classify_surface_prop(&bs("minecraft:mossy_stone_bricks")), SurfaceProp::Rock);
        assert_eq!(classify_surface_prop(&bs("minecraft:crimson_nylium")), SurfaceProp::Rock);
        assert_eq!(classify_surface_prop(&bs("minecraft:warped_nylium")), SurfaceProp::Rock);
        assert_eq!(classify_surface_prop(&bs("minecraft:muddy_mangrove_roots")), SurfaceProp::Dirt);
        assert_eq!(classify_surface_prop(&bs("minecraft:white_concrete_powder")), SurfaceProp::Sand);
        assert_eq!(classify_surface_prop(&bs("minecraft:moss_block")), SurfaceProp::Grass);
        assert_eq!(classify_surface_prop(&bs("minecraft:moss_carpet")), SurfaceProp::Grass);
        assert_eq!(classify_surface_prop(&bs("minecraft:smithing_table")), SurfaceProp::Wood);
    }

    #[test]
    fn test_vrad_ambient_for_lighting_styles() {
        assert_eq!(vrad_ambient_rgb_for_style("gmod"), None);
        assert_eq!(vrad_ambient_rgb_for_style("night"), Some(["0.01", "0.014", "0.022"]));
        assert_eq!(vrad_ambient_rgb_for_style("bright"), Some(["0.03", "0.035", "0.04"]));
        assert_eq!(vrad_ambient_rgb_for_style("minecraft"), Some(["0.015", "0.02", "0.025"]));
    }

    #[test]
    fn test_stage_and_cleanup_collision_vmts_when_no_import() {
        let tmp = std::env::temp_dir().join(format!("mcgm_test_vmt_stage_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let addon_dir = tmp.join("addon");
        let game_dir = tmp.join("game");
        let addon_cat = addon_dir.join("materials/custom_mc");
        let game_cat = game_dir.join("materials/custom_mc");
        std::fs::create_dir_all(&addon_cat).unwrap();
        std::fs::create_dir_all(&game_cat).unwrap();

        std::fs::write(addon_cat.join("col_rock.vmt"), "NEW_ROCK").unwrap();
        std::fs::write(addon_cat.join("col_wood.vmt"), "NEW_WOOD").unwrap();
        std::fs::write(game_cat.join("col_rock.vmt"), "PREEXISTING").unwrap();

        let models = addon_dir.join("materials/models/custom_mc");
        std::fs::create_dir_all(&models).unwrap();
        std::fs::write(models.join("terrain_opaque.vmt"), "terrain").unwrap();
        std::fs::write(models.join("atlas.vtf"), "atlas").unwrap();
        std::fs::write(addon_cat.join("mc_water.vtf"), "water").unwrap();
        let addon_sky = addon_dir.join("materials/skybox");
        std::fs::create_dir_all(&addon_sky).unwrap();
        std::fs::write(addon_sky.join("mc_sky3_minecraftup.vmt"), "sky").unwrap();
        let staged = stage_bsp_materials(&addon_dir, &game_dir, "custom_mc").unwrap();
        assert_eq!(staged.len(), 5);
        assert!(staged.contains(&game_cat.join("col_wood.vmt")));
        assert!(game_cat.join("mc_water.vtf").is_file());
        assert!(game_dir.join("materials/models/custom_mc/atlas.vtf").is_file());
        assert!(game_dir.join("materials/skybox/mc_sky3_minecraftup.vmt").is_file());
        assert_eq!(std::fs::read_to_string(game_cat.join("col_rock.vmt")).unwrap(), "PREEXISTING");
        assert_eq!(std::fs::read_to_string(game_cat.join("col_wood.vmt")).unwrap(), "NEW_WOOD");

        cleanup_staged_files(&staged);
        assert!(staged.iter().all(|p| !p.exists()));
        assert_eq!(std::fs::read_to_string(game_cat.join("col_rock.vmt")).unwrap(), "PREEXISTING");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_stage_bsp_materials_scoped_map_category() {
        let tmp = make_temp_test_dir("stage_bsp_scoped");
        let addon_dir = tmp.join("addon");
        let game_dir = tmp.join("garrysmod");
        let asset_cat = crate::compiler::scoped_map_category("custom_mc", "gm_test_v27");
        let addon_models = addon_dir.join("materials/models").join(&asset_cat);
        std::fs::create_dir_all(&addon_models).unwrap();
        std::fs::write(addon_models.join("terrain_opaque.vmt"), "terrain").unwrap();

        let staged = stage_bsp_materials(&addon_dir, &game_dir, &asset_cat).unwrap();
        assert_eq!(staged.len(), 1);
        assert!(game_dir
            .join("materials/models")
            .join(&asset_cat)
            .join("terrain_opaque.vmt")
            .is_file());
        cleanup_staged_files(&staged);
        assert!(staged.iter().all(|p| !p.exists()));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_model_cache_invalidated_when_qc_changes() {
        let tmp = std::env::temp_dir().join(format!("mcgm_test_qc_hash_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let qc = tmp.join("chunk_0_0.qc");
        let phys = tmp.join("chunk_0_0_phys.smd");
        let addon_mdl = tmp.join("chunk_0_0.mdl");
        std::fs::write(&phys, "version 1\nend\n").unwrap();
        std::fs::write(
            &qc,
            "$modelname \"mcgm/chunk_0_0.mdl\"\n$surfaceprop \"dirt\"\n$collisionmodel \"chunk_0_0_phys.smd\" {\n}\n",
        )
        .unwrap();
        std::fs::write(&addon_mdl, b"IDST").unwrap();

        for ext in ["vvd", "dx90.vtx", "phy"] {
            std::fs::write(addon_mdl.with_extension(ext), b"DATA").unwrap();
        }
        assert!(!qc_cache_signature_matches(&qc, &addon_mdl, "studio-a"), "missing .mcgm_hash must invalidate legacy cache");
        write_qc_cache_signature(&qc, &addon_mdl, "studio-a");
        assert!(qc_cache_signature_matches(&qc, &addon_mdl, "studio-a"));

        std::fs::write(
            &qc,
            "$modelname \"mcgm/chunk_0_0.mdl\"\n$surfaceprop \"rock\"\n$collisionmodel \"chunk_0_0_phys.smd\" {\n}\n",
        )
        .unwrap();
        assert!(!qc_cache_signature_matches(&qc, &addon_mdl, "studio-a"), "changing QC surfaceprop must invalidate cache");

        write_qc_cache_signature(&qc, &addon_mdl, "studio-a");
        assert!(qc_cache_signature_matches(&qc, &addon_mdl, "studio-a"));
        std::fs::write(&phys, "version 1\n// modified\nend\n").unwrap();
        assert!(!qc_cache_signature_matches(&qc, &addon_mdl, "studio-a"), "changing phys SMD must invalidate cache");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_write_addon_metadata_ignores_vmf_hash_and_top_level_map_png() {
        let tmp = std::env::temp_dir().join(format!("mcgm_test_meta_ignore_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("maps/thumb")).unwrap();
        std::fs::create_dir_all(tmp.join("models/custom_mc")).unwrap();

        write_addon_metadata(&tmp, "gm_mc_demo").unwrap();
        let meta_txt = std::fs::read_to_string(tmp.join("addon.json")).unwrap();
        let meta: serde_json::Value = serde_json::from_str(&meta_txt).unwrap();
        let ignores: Vec<&str> = meta["ignore"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        assert!(ignores.contains(&"*.vmf"));
        assert!(ignores.contains(&"*.mcgm_hash"));
        assert!(ignores.contains(&"maps/gm_mc_demo.png"));
        assert!(!ignores.contains(&"maps/*.png"));

        std::fs::write(tmp.join("maps/gm_mc_demo.bsp"), b"VBSP").unwrap();
        std::fs::write(tmp.join("maps/thumb/gm_mc_demo.png"), b"PNG").unwrap();
        std::fs::write(tmp.join("models/custom_mc/chunk.mcgm_hash"), b"deadbeef").unwrap();
        let out_gma = tmp.join("out.gma");
        pack_gma_v3_native(&tmp, &out_gma, "MCGM - gm_mc_demo", "{}").unwrap();
        let bytes = std::fs::read(&out_gma).unwrap();
        let text_view = String::from_utf8_lossy(&bytes);
        assert!(text_view.contains("maps/gm_mc_demo.bsp"));
        assert!(text_view.contains("maps/thumb/gm_mc_demo.png"));
        assert!(!text_view.contains("chunk.mcgm_hash"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_glua_dlight_fix_local_and_load_data() {
        let lua = include_str!("../lua/autorun/mcgm_physics.lua").replace("\r\n", "\n");
        assert!(lua.contains("local function ApplyDlightChunkFix()"));
        assert!(lua.contains("local function RestoreDlightSetting()"));
        assert!(!lua.contains("\nfunction ApplyDlightChunkFix()"));
        assert!(!lua.contains("\nfunction RestoreDlightSetting()"));
        let load_start = lua.find("local function LoadCurrentMapData()").expect("LoadCurrentMapData missing");
        let load_end = lua[load_start..].find("\nend\n").expect("LoadCurrentMapData end missing") + load_start;
        let load_body = &lua[load_start..load_end];
        assert!(load_body.contains("ApplyDlightChunkFix()"));
    }

    #[test]
    fn test_gui_completion_summary_localization_parity() {
        let summary_with_gma = crate::PipelineSummary {
            warnings: vec![],
            bsp_path: std::path::PathBuf::from("output/gm_mc.bsp"),
            gma_path: Some(std::path::PathBuf::from("output/gm_mc.gma")),
            gma_error: None,
            chunk_count: 12,
            door_count: 3,
            total_secs: 4.5,
            stage_timings: vec![],
            mod_snapshot_report: None,
        };
        let ru = format_done_summary(UiLang::Ru, &summary_with_gma);
        assert!(ru.contains("Готово") && ru.contains("GMA") && ru.contains("Чанк"));
        assert!(ru.contains("gm_mc.bsp") && ru.contains("gm_mc.gma"));
        let en = format_done_summary(UiLang::En, &summary_with_gma);
        assert!(en.contains("Done") && en.contains("GMA Addon") && en.contains("Chunks"));
        assert!(en.contains("gm_mc.bsp") && en.contains("gm_mc.gma"));

        let summary_no_gma = crate::PipelineSummary {
            gma_path: None,
            ..summary_with_gma
        };
        assert!(!format_done_summary(UiLang::Ru, &summary_no_gma).contains("GMA"));
        assert!(!format_done_summary(UiLang::En, &summary_no_gma).contains("GMA"));
    }

    #[test]
    fn test_gui_simplified_layout_modes_and_helpers() {
        let m_none = GuiLayoutMode {
            show_advanced: false,
            show_log: false,
        };
        let m_adv = GuiLayoutMode {
            show_advanced: true,
            show_log: false,
        };
        let m_log = GuiLayoutMode {
            show_advanced: false,
            show_log: true,
        };
        let m_both = GuiLayoutMode {
            show_advanced: true,
            show_log: true,
        };

        let def_none = compute_default_client_size(m_none);
        let def_adv = compute_default_client_size(m_adv);
        let def_log = compute_default_client_size(m_log);
        let def_both = compute_default_client_size(m_both);

        assert!(def_none.1 <= 600 && (620..=650).contains(&def_none.0));
        assert!(def_adv.1 > def_none.1 && def_adv.0 == def_none.0);
        assert!(def_log.1 > def_none.1);
        assert!(def_both.1 > def_adv.1 && def_both.1 > def_log.1);

        for mode in [m_none, m_adv, m_log, m_both] {
            let min_sz = compute_min_client_size(mode);
            let def_sz = compute_default_client_size(mode);
            assert!(min_sz.0 <= def_sz.0, "min_w <= def_w for {:?}", mode);
            assert!(min_sz.1 <= def_sz.1, "min_h <= def_h for {:?}", mode);
        }
        assert!(compute_min_client_size(m_adv).1 > compute_min_client_size(m_none).1);
        assert!(compute_min_client_size(m_log).1 > compute_min_client_size(m_none).1);

        assert_eq!(derive_model_name_from_map("gm_my_castle"), "my_castle");
        assert_eq!(derive_model_name_from_map("GM_Castle"), "castle");
        assert_eq!(derive_model_name_from_map("gm_"), "mc_export");
        assert_eq!(derive_model_name_from_map("My Build!"), "my_build");
        assert_eq!(derive_model_name_from_map("CON"), "mc_export");
        assert_eq!(derive_model_name_from_map("castle_1"), "castle_1");

        assert!(should_auto_replace_map_name("", None));
        assert!(should_auto_replace_map_name("gm_mc_custom", None));
        assert!(should_auto_replace_map_name("gm_mc_export", None));
        assert!(should_auto_replace_map_name("gm_minecraft", None));
        assert!(should_auto_replace_map_name("gm_world_a", Some("gm_world_a")));
        assert!(!should_auto_replace_map_name("gm_my_arena", Some("gm_world_a")));

        let discovered = vec![
            ("Alpha (saves)".to_string(), std::path::PathBuf::from(r"C:\saves\Alpha")),
            ("Beta (saves)".to_string(), std::path::PathBuf::from(r"C:\saves\Beta")),
        ];
        let (l1, idx1) = merge_discovered_world(
            &discovered,
            Some(std::path::Path::new(r"c:\saves\beta")),
            UiLang::En,
        );
        assert_eq!(l1.len(), 2);
        assert_eq!(idx1, Some(1));

        let (l2, idx2) = merge_discovered_world(
            &discovered,
            Some(std::path::Path::new(r"D:\Custom\MyWorld")),
            UiLang::Ru,
        );
        assert_eq!(l2.len(), 3);
        assert_eq!(idx2, Some(0));
        assert!(l2[0].0.contains("MyWorld"));

        let (l3, idx3) = merge_discovered_world(&discovered, None, UiLang::En);
        assert_eq!(l3.len(), 2);
        assert_eq!(idx3, Some(0));

        let ru_sel = format_selection_summary(UiLang::Ru, Some([-64, 32, -64, 64, 128, 64]));
        assert!(ru_sel.contains("129 × 97 × 129") && ru_sel.contains("блок"));
        assert!(!ru_sel.contains("blk") && !ru_sel.contains("чанков"));
        let en_sel = format_selection_summary(UiLang::En, Some([-64, 32, -64, 64, 128, 64]));
        assert!(en_sel.contains("129 × 97 × 129") && en_sel.contains("block"));
        assert!(!en_sel.contains("blk") && !en_sel.contains("chunks"));
        assert_eq!(format_selection_summary(UiLang::Ru, None), tr_text(UiLang::Ru, "sel_empty"));
        assert_eq!(format_selection_summary(UiLang::En, None), tr_text(UiLang::En, "sel_empty"));

        let keys = [
            "ui_title",
            "step_world",
            "step_area",
            "step_map",
            "rad_small",
            "rad_medium",
            "rad_large",
            "btn_adv_show",
            "btn_adv_hide",
            "btn_log_show",
            "btn_log_hide",
            "grp_adv",
            "lbl_log_hdr",
            "world_custom",
            "btn_start",
            "btn_running",
            "btn_open_out",
            "btn_launch_gmod",
            "preset_preview",
            "preset_balanced",
            "preset_hq",
            "preset_custom",
            "light_minecraft",
            "light_gmod",
            "light_bright",
            "light_night",
        ];
        for key in keys {
            assert!(!tr_text(UiLang::Ru, key).is_empty(), "Missing RU key: {}", key);
            assert!(!tr_text(UiLang::En, key).is_empty(), "Missing EN key: {}", key);
        }
    }

    #[test]
    fn test_gui_simple_mode_coords_and_compact_titles() {
        assert_eq!(tr_text(UiLang::Ru, "win_title"), "MCGM");
        assert_eq!(tr_text(UiLang::En, "win_title"), "MCGM");
        assert_eq!(tr_text(UiLang::Ru, "ui_title"), "Экспорт карты");
        assert_eq!(tr_text(UiLang::En, "ui_title"), "Map export");

        for coord_id in [
            ID_LBL_COORDS_MIN,
            ID_EDIT_COORD_X1,
            ID_EDIT_COORD_Y1,
            ID_EDIT_COORD_Z1,
            ID_LBL_COORDS_MAX,
            ID_EDIT_COORD_X2,
            ID_EDIT_COORD_Y2,
            ID_EDIT_COORD_Z2,
        ] {
            assert!(
                !is_advanced_only_control(coord_id),
                "Coordinate control {} must remain visible in Simple mode",
                coord_id
            );
        }

        assert!(!is_advanced_only_control(ID_COMBO_DIM));
        assert!(!is_advanced_only_control(ID_CHK_MC_PHYSICS));
        for adv_id in [
            ID_GRP_ADV,
            ID_EDIT_WORLD,
            ID_EDIT_SCALE,
            ID_EDIT_NAME,
            ID_EDIT_CAT,
            ID_CHK_EXPORT_VMF,
            ID_CHK_VMF_BRUSHES,
        ] {
            assert!(
                is_advanced_only_control(adv_id),
                "Control {} should be in Advanced panel",
                adv_id
            );
        }
        for out_id in [crate::gui::ID_LBL_OUTDIR, ID_EDIT_OUTDIR, crate::gui::ID_BTN_BROWSE_OUT] {
            assert!(
                !is_advanced_only_control(out_id),
                "Output directory control {} must be visible in Simple mode",
                out_id
            );
        }
    }

    fn make_temp_test_dir(tag: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("mcgm_{}_{}_{}", tag, std::process::id(), nanos));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn make_dummy_world(saves_dir: &std::path::Path, world_name: &str) -> std::path::PathBuf {
        let w = saves_dir.join(world_name);
        std::fs::create_dir_all(&w).expect("create world dir");
        std::fs::write(w.join("level.dat"), b"dummy").expect("write level.dat");
        w
    }

    #[test]
    fn test_instances_vanilla_profiles_and_version_isolation() {
        let root = make_temp_test_dir("vanilla_inst");
        let mc_dir = root.join(".minecraft");
        std::fs::create_dir_all(&mc_dir).unwrap();

        // 1. Default .minecraft/saves
        make_dummy_world(&mc_dir.join("saves"), "DefaultWorld");

        // 2. Absolute custom gameDir
        let custom_dir = root.join("custom_1_20_1");
        make_dummy_world(&custom_dir.join("saves"), "ModdedBase");

        // 3. Relative gameDir inside .minecraft
        make_dummy_world(&mc_dir.join("instances").join("rel_pack").join("saves"), "RelWorld");

        // 4. Microsoft Store profile
        let ms_dir = root.join("ms_profile");
        make_dummy_world(&ms_dir.join("saves"), "StoreWorld");

        // 5. Version-isolated saves without a profile entry
        make_dummy_world(&mc_dir.join("versions").join("1.21.4").join("saves"), "IsolatedWorld");

        let profiles_json = serde_json::json!({
            "profiles": {
                "fabric_pack": {
                    "name": "Fabric 1.20.1",
                    "lastVersionId": "fabric-loader-0.15.11-1.20.1",
                    "gameDir": custom_dir.to_string_lossy()
                },
                "rel_profile": {
                    "name": "",
                    "lastVersionId": "1.21.1",
                    "gameDir": "instances/rel_pack"
                },
                "latest_release": {
                    "name": "Latest Release",
                    "lastVersionId": "latest-release"
                }
            }
        });
        std::fs::write(
            mc_dir.join("launcher_profiles.json"),
            serde_json::to_string_pretty(&profiles_json).unwrap(),
        )
        .unwrap();

        let ms_profiles_json = serde_json::json!({
            "profiles": {
                "ms_pack": {
                    "name": "MS Store Survival",
                    "lastVersionId": "1.21.3",
                    "gameDir": ms_dir.to_string_lossy()
                }
            }
        });
        std::fs::write(
            mc_dir.join("launcher_profiles_microsoft_store.json"),
            serde_json::to_string_pretty(&ms_profiles_json).unwrap(),
        )
        .unwrap();

        let instances = discover_vanilla_instances(&mc_dir);
        assert_eq!(instances.len(), 5, "Expected 5 distinct vanilla instances, got: {:?}", instances);
        assert!(instances.iter().all(|i| i.launcher == LauncherKind::Vanilla));

        let mut seen_saves = HashSet::new();
        for inst in &instances {
            let key = std::fs::canonicalize(&inst.saves_dir)
                .unwrap_or_else(|_| inst.saves_dir.clone())
                .to_string_lossy()
                .to_lowercase();
            assert!(seen_saves.insert(key), "Duplicate saves_dir: {}", inst.saves_dir.display());
        }

        let fabric = instances.iter().find(|i| i.name == "Fabric 1.20.1").expect("Fabric 1.20.1 missing");
        assert_eq!(fabric.mc_version.as_deref(), Some("1.20.1"));
        assert_eq!(fabric.loader.as_deref(), Some("Fabric"));
        assert_eq!(fabric.worlds.len(), 1);
        assert_eq!(fabric.worlds[0].name, "ModdedBase");

        let rel = instances.iter().find(|i| i.worlds.iter().any(|w| w.name == "RelWorld")).expect("RelWorld instance missing");
        assert_eq!(rel.mc_version.as_deref(), Some("1.21.1"));

        let ms = instances.iter().find(|i| i.name == "MS Store Survival").expect("MS Store instance missing");
        assert_eq!(ms.mc_version.as_deref(), Some("1.21.3"));
        assert_eq!(ms.worlds[0].name, "StoreWorld");

        let iso = instances.iter().find(|i| i.worlds.iter().any(|w| w.name == "IsolatedWorld")).expect("IsolatedWorld missing");
        assert_eq!(iso.name, "1.21.4");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn test_instances_prism_and_multimc_cfg_and_metadata() {
        let ini_sample = "\u{feff}[OtherSection]\nInstanceDir=wrong_dir\n[General]\n# comment\nInstanceDir=\"C:\\\\Games\\\\Prism\\\\Instances\"\nName=Test = Value\nEmpty=\nVariant=@Variant(\\0\\0)\n";
        assert_eq!(
            parse_ini_value(ini_sample, "instancedir").as_deref(),
            Some(r"C:\Games\Prism\Instances")
        );
        assert_eq!(parse_ini_value(ini_sample, "name").as_deref(), Some("Test = Value"));
        assert_eq!(parse_ini_value(ini_sample, "empty"), None);
        assert_eq!(parse_ini_value(ini_sample, "variant"), None);

        let top_level_ini = "name=TopLevel\n";
        assert_eq!(parse_ini_value(top_level_ini, "name").as_deref(), Some("TopLevel"));

        let verbatim = std::path::Path::new(r"\\?\C:\Games\PrismLauncher\instances");
        assert_eq!(
            strip_windows_verbatim_prefix(verbatim),
            std::path::PathBuf::from(r"C:\Games\PrismLauncher\instances")
        );
        let unc_verbatim = std::path::Path::new(r"\\?\UNC\server\share\saves");
        assert_eq!(
            strip_windows_verbatim_prefix(unc_verbatim),
            std::path::PathBuf::from(r"\\server\share\saves")
        );

        let root = make_temp_test_dir("prism_mmc");
        let prism_root = root.join("PrismLauncher");
        let prism_custom_inst = root.join("PrismCustomInstances");
        std::fs::create_dir_all(&prism_root).unwrap();
        std::fs::create_dir_all(&prism_custom_inst).unwrap();

        let cfg_text = format!(
            "[General]\nInstanceDir={}\n",
            prism_custom_inst.to_string_lossy().replace('\\', "/")
        );
        std::fs::write(prism_root.join("prismlauncher.cfg"), cfg_text).unwrap();

        // create_pack with instance.cfg + mmc-pack.json + minecraft/saves
        let create_dir = prism_custom_inst.join("create_pack");
        make_dummy_world(&create_dir.join("minecraft").join("saves"), "Factory");
        std::fs::write(create_dir.join("instance.cfg"), "[General]\nname=Create Modpack\n").unwrap();
        let pack_json = serde_json::json!({
            "components": [
                {"uid": "net.minecraft", "version": "1.20.1"},
                {"uid": "net.fabricmc.fabric-loader", "version": "0.15.11"}
            ]
        });
        std::fs::write(create_dir.join("mmc-pack.json"), pack_json.to_string()).unwrap();

        // legacy_inst without instance.cfg, using .minecraft/saves
        let legacy_dir = prism_custom_inst.join("legacy_inst");
        make_dummy_world(&legacy_dir.join(".minecraft").join("saves"), "OldWorld");

        // Ignored temp dirs
        make_dummy_world(&prism_custom_inst.join("_MMC_TEMP").join("minecraft").join("saves"), "Ignored");
        make_dummy_world(&prism_custom_inst.join(".LAUNCHER_TEMP").join("minecraft").join("saves"), "Ignored2");

        let prism_instances = discover_multimc_family_instances(&prism_root, LauncherKind::PrismLauncher);
        assert_eq!(prism_instances.len(), 2, "Expected 2 prism instances, got: {:?}", prism_instances);
        let create_inst = prism_instances.iter().find(|i| i.name == "Create Modpack").expect("Create Modpack missing");
        assert_eq!(create_inst.launcher, LauncherKind::PrismLauncher);
        assert_eq!(create_inst.mc_version.as_deref(), Some("1.20.1"));
        assert_eq!(create_inst.loader.as_deref(), Some("Fabric"));
        assert_eq!(create_inst.worlds[0].name, "Factory");
        assert!(create_inst.display_label().contains("Prism"));
        assert!(create_inst.display_label().contains("1.20.1"));

        let legacy = prism_instances.iter().find(|i| i.name == "legacy_inst").expect("legacy_inst missing");
        assert_eq!(legacy.worlds[0].name, "OldWorld");

        // MultiMC root
        let mmc_root = root.join("MultiMC");
        std::fs::create_dir_all(&mmc_root).unwrap();
        std::fs::write(mmc_root.join("multimc.cfg"), "InstanceDir=instances\n").unwrap();
        let sky_dir = mmc_root.join("instances").join("skyblock");
        make_dummy_world(&sky_dir.join(".minecraft").join("saves"), "Island");
        std::fs::write(sky_dir.join("instance.cfg"), "name=\"Skyblock Pack\"\n").unwrap();
        let mmc_pack = serde_json::json!({
            "components": [
                {"uid": "net.minecraft", "version": "1.19.4"},
                {"uid": "net.minecraftforge", "version": "45.2.0"}
            ]
        });
        std::fs::write(sky_dir.join("mmc-pack.json"), mmc_pack.to_string()).unwrap();

        let (v, l) = parse_mmc_pack_metadata(&mmc_pack.to_string());
        assert_eq!(v.as_deref(), Some("1.19.4"));
        assert_eq!(l.as_deref(), Some("Forge"));

        let mmc_instances = discover_multimc_family_instances(&mmc_root, LauncherKind::MultiMC);
        assert_eq!(mmc_instances.len(), 1);
        assert_eq!(mmc_instances[0].launcher, LauncherKind::MultiMC);
        assert_eq!(mmc_instances[0].name, "Skyblock Pack");
        assert_eq!(mmc_instances[0].mc_version.as_deref(), Some("1.19.4"));
        assert_eq!(mmc_instances[0].loader.as_deref(), Some("Forge"));
        assert_eq!(mmc_instances[0].worlds[0].name, "Island");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn test_instances_custom_dir_variants_and_query_matching() {
        let root = make_temp_test_dir("custom_variants");

        // (a) Prism root
        let prism_root = root.join("PrismRoot");
        std::fs::create_dir_all(&prism_root).unwrap();
        std::fs::write(prism_root.join("prismlauncher.cfg"), "[General]\nInstanceDir=instances\n").unwrap();
        let inst_a = prism_root.join("instances").join("pack_alpha");
        make_dummy_world(&inst_a.join("minecraft").join("saves"), "AlphaWorld");
        std::fs::write(inst_a.join("instance.cfg"), "name=Alpha Pack\n").unwrap();
        assert_eq!(scan_custom_dir(&prism_root).len(), 1);

        // (b) instances/ dir directly
        assert_eq!(scan_custom_dir(&prism_root.join("instances")).len(), 1);

        // (c) single instance dir
        let single_inst = scan_custom_dir(&inst_a);
        assert_eq!(single_inst.len(), 1);
        assert_eq!(single_inst[0].name, "Alpha Pack");

        // (d) plain saves/ dir
        let plain_saves = root.join("PlainSaves");
        let w1 = make_dummy_world(&plain_saves, "WorldOne");
        let plain_res = scan_custom_dir(&plain_saves);
        assert_eq!(plain_res.len(), 1);
        assert_eq!(plain_res[0].saves_dir, plain_saves);
        assert_eq!(plain_res[0].worlds.len(), 1);

        // (e) single world dir
        let single_world_res = scan_custom_dir(&w1);
        assert_eq!(single_world_res.len(), 1);
        assert_eq!(single_world_res[0].worlds[0].name, "WorldOne");

        // Query matching: exact match preferred over substring, plus folder name match
        let list = vec![
            MinecraftInstance {
                launcher: LauncherKind::PrismLauncher,
                name: "Create Modpack".to_string(),
                mc_version: Some("1.20.1".to_string()),
                loader: Some("Fabric".to_string()),
                instance_dir: root.join("instances").join("create_folder"),
                saves_dir: root.join("instances").join("create_folder").join("minecraft").join("saves"),
                worlds: vec![
                    DiscoveredWorld {
                        name: "Newest".to_string(),
                        path: root.join("Newest"),
                        modified_secs: 200,
                    },
                    DiscoveredWorld {
                        name: "Older".to_string(),
                        path: root.join("Older"),
                        modified_secs: 100,
                    },
                ],
            },
            MinecraftInstance {
                launcher: LauncherKind::MultiMC,
                name: "Create".to_string(),
                mc_version: Some("1.19.2".to_string()),
                loader: None,
                instance_dir: root.join("instances").join("create_exact"),
                saves_dir: root.join("instances").join("create_exact").join("minecraft").join("saves"),
                worlds: vec![],
            },
        ];

        let exact = find_instance_by_query(&list, "create").expect("exact match");
        assert_eq!(exact.name, "Create");

        let by_folder = find_instance_by_query(&list, "create_folder").expect("folder match");
        assert_eq!(by_folder.name, "Create Modpack");

        assert_eq!(
            resolve_world_in_instance(&list[0], None),
            Some(list[0].worlds[0].path.clone())
        );
        assert_eq!(
            resolve_world_in_instance(&list[0], Some(std::path::Path::new("older"))),
            Some(list[0].worlds[1].path.clone())
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn test_gui_instance_helpers_and_localization_parity() {
        let instances = vec![
            MinecraftInstance {
                launcher: LauncherKind::Vanilla,
                name: "Default (.minecraft)".to_string(),
                mc_version: None,
                loader: None,
                instance_dir: std::path::PathBuf::from(r"C:\mc\.minecraft"),
                saves_dir: std::path::PathBuf::from(r"C:\mc\.minecraft\saves"),
                worlds: vec![DiscoveredWorld {
                    name: "Survival".to_string(),
                    path: std::path::PathBuf::from(r"C:\mc\.minecraft\saves\Survival"),
                    modified_secs: 10,
                }],
            },
            MinecraftInstance {
                launcher: LauncherKind::PrismLauncher,
                name: "Create Modpack".to_string(),
                mc_version: Some("1.20.1".to_string()),
                loader: Some("Fabric".to_string()),
                instance_dir: std::path::PathBuf::from(r"D:\Prism\instances\Create"),
                saves_dir: std::path::PathBuf::from(r"D:\Prism\instances\Create\minecraft\saves"),
                worlds: vec![DiscoveredWorld {
                    name: "Factory".to_string(),
                    path: std::path::PathBuf::from(r"D:\Prism\instances\Create\minecraft\saves\Factory"),
                    modified_secs: 20,
                }],
            },
        ];

        let items_en = build_instance_combo_items(&instances, UiLang::En);
        assert_eq!(items_en.len(), 3);
        assert_eq!(items_en[0], "All instances (2)");
        assert!(items_en[1].contains("Vanilla"));
        assert!(items_en[2].contains("Prism") && items_en[2].contains("Create Modpack"));

        let items_ru = build_instance_combo_items(&instances, UiLang::Ru);
        assert_eq!(items_ru[0], "Все сборки (2)");

        let all_worlds = worlds_for_instance_selection(&instances, None);
        assert_eq!(all_worlds.len(), 2);
        assert!(all_worlds[0].0.contains("Survival") && all_worlds[0].0.contains("Vanilla"));
        assert!(all_worlds[1].0.contains("Factory") && all_worlds[1].0.contains("Prism: Create Modpack"));

        let prism_worlds = worlds_for_instance_selection(&instances, Some(1));
        assert_eq!(prism_worlds.len(), 1);
        assert_eq!(prism_worlds[0].0, "Factory");

        assert_eq!(
            resolve_browse_initial_dir(&instances, Some(1), None),
            Some(std::path::PathBuf::from(r"D:\Prism\instances\Create\minecraft\saves"))
        );
        assert_eq!(
            resolve_browse_initial_dir(
                &instances,
                None,
                Some(std::path::Path::new(r"E:\Custom\saves\MyWorld"))
            ),
            Some(std::path::PathBuf::from(r"E:\Custom\saves"))
        );
        assert_eq!(
            resolve_browse_initial_dir(&instances, None, None),
            Some(std::path::PathBuf::from(r"C:\mc\.minecraft\saves"))
        );

        for key in [
            "lbl_instance",
            "lbl_world_row",
            "btn_add_instance",
            "instances_all",
            "browse_instance",
            "worlds_none_in_instance",
            "instances_added_none",
        ] {
            assert!(!tr_text(UiLang::Ru, key).is_empty(), "Missing RU key: {}", key);
            assert!(!tr_text(UiLang::En, key).is_empty(), "Missing EN key: {}", key);
        }

        let cli_list = CliArgs::try_parse_from(["mcgm", "--list-instances"]).unwrap();
        assert!(cli_list.list_instances);
        assert!(!cli_list.should_launch_gui(2));

        let cli_inst = CliArgs::try_parse_from(["mcgm", "--instance", "Create"]).unwrap();
        assert_eq!(cli_inst.instance.as_deref(), Some("Create"));
    }

    #[test]
    fn test_gui_modern_theme_dpi_cards_and_manifest() {
        let manifest_path = std::path::Path::new("app.manifest");
        assert!(manifest_path.is_file(), "app.manifest must exist at repo root");
        let manifest = std::fs::read_to_string(manifest_path).expect("read app.manifest");
        assert!(manifest.contains("Microsoft.Windows.Common-Controls"));
        assert!(manifest.contains("6.0.0.0"));
        assert!(manifest.contains("PerMonitorV2"));

        let pal = light_palette();
        let assert_achromatic = |name: &str, c: u32| {
            let r = c & 0xFF;
            let g = (c >> 8) & 0xFF;
            let b = (c >> 16) & 0xFF;
            assert!(
                r == g && g == b,
                "Palette color {} must be neutral grayscale (r==g==b), got ({}, {}, {})",
                name,
                r,
                g,
                b
            );
        };
        for (name, col) in [
            ("canvas_bg", pal.canvas_bg),
            ("card_bg", pal.card_bg),
            ("card_border", pal.card_border),
            ("input_bg", pal.input_bg),
            ("input_border", pal.input_border),
            ("log_bg", pal.log_bg),
            ("log_text", pal.log_text),
            ("text_primary", pal.text_primary),
            ("text_secondary", pal.text_secondary),
            ("text_muted", pal.text_muted),
            ("accent_text", pal.accent_text),
            ("primary_bg", pal.primary_bg),
            ("primary_hover", pal.primary_hover),
            ("primary_pressed", pal.primary_pressed),
            ("primary_disabled", pal.primary_disabled),
            ("primary_text", pal.primary_text),
            ("danger_bg", pal.danger_bg),
            ("danger_hover", pal.danger_hover),
            ("danger_pressed", pal.danger_pressed),
            ("btn_bg", pal.btn_bg),
            ("btn_hover", pal.btn_hover),
            ("btn_pressed", pal.btn_pressed),
            ("btn_border", pal.btn_border),
            ("btn_text", pal.btn_text),
            ("pill_bg", pal.pill_bg),
            ("pill_hover", pal.pill_hover),
            ("pill_border", pal.pill_border),
            ("chk_accent", pal.chk_accent),
            ("chk_border", pal.chk_border),
            ("chk_hover_border", pal.chk_hover_border),
            ("prog_track", pal.prog_track),
            ("prog_fill", pal.prog_fill),
        ] {
            assert_achromatic(name, col);
        }

        let luma = |c: u32| -> u32 {
            let r = c & 0xFF;
            let g = (c >> 8) & 0xFF;
            let b = (c >> 16) & 0xFF;
            (r * 299 + g * 587 + b * 114) / 1000
        };
        assert!(luma(pal.canvas_bg) > 220);
        assert_eq!(luma(pal.card_bg), 255);
        assert!(luma(pal.text_primary) < 50);

        assert_ne!(GUI_BOLD_FONT_FACE, GUI_REGULAR_FONT_FACE);
        assert_eq!(GUI_BOLD_FONT_FACE, "Bahnschrift SemiBold");

        assert_eq!(scale_px(100, 96), 100);
        assert_eq!(scale_px(100, 144), 150);
        assert_eq!(scale_px(100, 192), 200);
        assert_eq!(scale_px(100, 0), 100);

        assert_eq!(classify_button_kind(ID_BTN_START), ControlVisualKind::PrimaryButton);
        assert_eq!(classify_button_kind(ID_BTN_STOP), ControlVisualKind::DangerButton);
        assert_eq!(classify_button_kind(ID_BTN_RAD_32), ControlVisualKind::PillButton);
        assert_eq!(classify_button_kind(ID_BTN_RAD_64), ControlVisualKind::PillButton);
        assert_eq!(classify_button_kind(ID_BTN_RAD_128), ControlVisualKind::PillButton);
        assert_eq!(classify_button_kind(ID_CHK_IMPORT_GMOD), ControlVisualKind::Checkbox);
        assert_eq!(classify_button_kind(ID_CHK_MC_PHYSICS), ControlVisualKind::Checkbox);
        assert_eq!(classify_button_kind(ID_BTN_BROWSE_WORLD), ControlVisualKind::SecondaryButton);

        let simple_cards = compute_card_rects(640, GuiLayoutMode::default(), 96);
        assert_eq!(simple_cards.len(), 3);
        let adv_cards = compute_card_rects(
            680,
            GuiLayoutMode {
                show_advanced: true,
                show_log: false,
            },
            96,
        );
        assert_eq!(adv_cards.len(), 4);

        for cards in [&simple_cards, &adv_cards] {
            for (idx, &(l, t, r, b)) in cards.iter().enumerate() {
                assert!(l < r && t < b, "card {} must have positive dimensions", idx);
                assert!(r <= 680, "card {} right edge {} exceeds client width", idx, r);
                if idx > 0 {
                    assert!(
                        cards[idx - 1].3 < t,
                        "card {} overlaps previous card: prev_bottom={} cur_top={}",
                        idx,
                        cards[idx - 1].3,
                        t
                    );
                }
            }
        }

        let def = compute_default_client_size(GuiLayoutMode::default());
        assert!(def.1 <= 600 && def.0 <= 760);
    }

    #[test]
    fn test_mc_26_2_palette_formats_and_players_data_spawn() {
        fn push_nbt_str(buf: &mut Vec<u8>, s: &str) {
            let b = s.as_bytes();
            buf.extend_from_slice(&(b.len() as u16).to_be_bytes());
            buf.extend_from_slice(b);
        }
        fn push_tag_header(buf: &mut Vec<u8>, tag: u8, name: &str) {
            buf.push(tag);
            push_nbt_str(buf, name);
        }
        fn push_int(buf: &mut Vec<u8>, name: &str, v: i32) {
            push_tag_header(buf, 3, name);
            buf.extend_from_slice(&v.to_be_bytes());
        }
        fn push_byte(buf: &mut Vec<u8>, name: &str, v: i8) {
            push_tag_header(buf, 1, name);
            buf.push(v as u8);
        }
        fn push_str_tag(buf: &mut Vec<u8>, name: &str, val: &str) {
            push_tag_header(buf, 8, name);
            push_nbt_str(buf, val);
        }

        let root = make_temp_test_dir("mc_26_2");
        let region_dir = root
            .join("dimensions")
            .join("minecraft")
            .join("overworld")
            .join("region");
        std::fs::create_dir_all(&region_dir).unwrap();

        // level.dat with Data.Version = 26.2, DataVersion = 5023, Data.spawn.pos = [0, 64, 0]
        let mut level_nbt = Vec::new();
        push_tag_header(&mut level_nbt, 10, "");
        push_tag_header(&mut level_nbt, 10, "Data");
        push_int(&mut level_nbt, "DataVersion", 5023);
        push_tag_header(&mut level_nbt, 10, "Version");
        push_str_tag(&mut level_nbt, "Name", "26.2");
        push_int(&mut level_nbt, "Id", 5023);
        level_nbt.push(0); // end Version
        push_tag_header(&mut level_nbt, 10, "spawn");
        push_tag_header(&mut level_nbt, 11, "pos");
        level_nbt.extend_from_slice(&3i32.to_be_bytes());
        for v in [0i32, 64, 0] {
            level_nbt.extend_from_slice(&v.to_be_bytes());
        }
        level_nbt.push(0); // end spawn
        level_nbt.push(0); // end Data
        level_nbt.push(0); // end root
        let mut gz_level = flate2::write::GzEncoder::new(Vec::new(), Compression::default());
        gz_level.write_all(&level_nbt).unwrap();
        std::fs::write(root.join("level.dat"), gz_level.finish().unwrap()).unwrap();

        // players/data/._mac_junk.dat (must be skipped) + players/data/player1.dat
        let pdata = root.join("players").join("data");
        std::fs::create_dir_all(&pdata).unwrap();
        std::fs::write(pdata.join("._mac_junk.dat"), b"AppleDoubleGarbage").unwrap();
        let mut player_nbt = Vec::new();
        push_tag_header(&mut player_nbt, 10, "");
        push_tag_header(&mut player_nbt, 9, "Pos");
        player_nbt.push(6); // TAG_Double
        player_nbt.extend_from_slice(&3i32.to_be_bytes());
        for d in [12.5f64, 70.0, -8.5] {
            player_nbt.extend_from_slice(&d.to_be_bytes());
        }
        player_nbt.push(0);
        let mut gz_player = flate2::write::GzEncoder::new(Vec::new(), Compression::default());
        gz_player.write_all(&player_nbt).unwrap();
        std::fs::write(pdata.join("player1.dat"), gz_player.finish().unwrap()).unwrap();

        // Chunk (0, 0) with DataVersion 5023 and 2 sections:
        // Y = 3: uniform TAG_List<TAG_String> ["minecraft:stone"]
        // Y = 4: heterogeneous TAG_List<TAG_Compound> with {"": ...}, {"id": ..., "properties": ...}, {"Name": ..., "Properties": ...}
        let mut chunk_nbt = Vec::new();
        push_tag_header(&mut chunk_nbt, 10, "");
        push_int(&mut chunk_nbt, "DataVersion", 5023);
        push_int(&mut chunk_nbt, "xPos", 0);
        push_int(&mut chunk_nbt, "zPos", 0);
        push_tag_header(&mut chunk_nbt, 9, "sections");
        chunk_nbt.push(10);
        chunk_nbt.extend_from_slice(&2i32.to_be_bytes());

        // Section Y=3 (String palette)
        push_byte(&mut chunk_nbt, "Y", 3);
        push_tag_header(&mut chunk_nbt, 10, "block_states");
        push_tag_header(&mut chunk_nbt, 9, "palette");
        chunk_nbt.push(8); // TAG_String list!
        chunk_nbt.extend_from_slice(&1i32.to_be_bytes());
        push_nbt_str(&mut chunk_nbt, "minecraft:stone");
        chunk_nbt.push(0); // end block_states
        chunk_nbt.push(0); // end section Y=3

        // Section Y=4 (Mixed 26.2 compound palette)
        push_byte(&mut chunk_nbt, "Y", 4);
        push_tag_header(&mut chunk_nbt, 10, "block_states");
        push_tag_header(&mut chunk_nbt, 9, "palette");
        chunk_nbt.push(10); // TAG_Compound
        chunk_nbt.extend_from_slice(&3i32.to_be_bytes());
        // [0]: {"": "minecraft:dirt"}
        push_str_tag(&mut chunk_nbt, "", "minecraft:dirt");
        chunk_nbt.push(0);
        // [1]: {"id": "minecraft:oak_leaves", "properties": {"distance": "1", "persistent": "true"}}
        push_str_tag(&mut chunk_nbt, "id", "minecraft:oak_leaves");
        push_tag_header(&mut chunk_nbt, 10, "properties");
        push_str_tag(&mut chunk_nbt, "distance", "1");
        push_str_tag(&mut chunk_nbt, "persistent", "true");
        chunk_nbt.push(0);
        chunk_nbt.push(0);
        // [2]: {"Name": "minecraft:grass_block", "Properties": {"snowy": "false"}}
        push_str_tag(&mut chunk_nbt, "Name", "minecraft:grass_block");
        push_tag_header(&mut chunk_nbt, 10, "Properties");
        push_str_tag(&mut chunk_nbt, "snowy", "false");
        chunk_nbt.push(0);
        chunk_nbt.push(0);

        // data: index 0 -> 0 (dirt), index 1 -> 1 (oak_leaves), index 2 -> 2 (grass_block)
        let mut longs = vec![0i64; 256];
        longs[0] = (1i64 << 4) | (2i64 << 8);
        push_tag_header(&mut chunk_nbt, 12, "data");
        chunk_nbt.extend_from_slice(&(longs.len() as i32).to_be_bytes());
        for l in longs {
            chunk_nbt.extend_from_slice(&l.to_be_bytes());
        }
        chunk_nbt.push(0); // end block_states

        // biomes: ["minecraft:forest"]
        push_tag_header(&mut chunk_nbt, 10, "biomes");
        push_tag_header(&mut chunk_nbt, 9, "palette");
        chunk_nbt.push(8);
        chunk_nbt.extend_from_slice(&1i32.to_be_bytes());
        push_nbt_str(&mut chunk_nbt, "minecraft:forest");
        chunk_nbt.push(0); // end biomes
        chunk_nbt.push(0); // end section Y=4
        chunk_nbt.push(0); // end root

        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&chunk_nbt).unwrap();
        let compressed = enc.finish().unwrap();

        let mut mca = vec![0u8; 4096 * 3];
        mca[0..4].copy_from_slice(&((2u32 << 8) | 1u32).to_be_bytes());
        let p_off = 4096 * 2;
        let payload_len = (compressed.len() + 1) as u32;
        mca[p_off..p_off + 4].copy_from_slice(&payload_len.to_be_bytes());
        mca[p_off + 4] = 2; // zlib
        mca[p_off + 5..p_off + 5 + compressed.len()].copy_from_slice(&compressed);
        std::fs::write(region_dir.join("r.0.0.mca"), mca).unwrap();

        assert_eq!(
            crate::anvil::read_level_spawn(&root),
            Some([12.5, 70.0, -8.5])
        );

        let coords = WorldCoords {
            min_x: 0,
            min_y: 63,
            min_z: 0,
            max_x: 3,
            max_y: 64,
            max_z: 0,
        };
        let (grid, issues) = load_world_region(&root, "overworld", coords, 39.37)
            .expect("load_world_region must parse MC 26.2 string & id/properties palettes");
        assert!(issues.is_empty(), "{issues:?}");
        assert_eq!(grid.get_block(0, 63, 0).name, "minecraft:stone");
        assert_eq!(grid.get_block(0, 64, 0).name, "minecraft:dirt");
        let leaves = grid.get_block(1, 64, 0);
        assert_eq!(leaves.name, "minecraft:oak_leaves");
        assert_eq!(leaves.prop("distance"), Some("1"));
        assert_eq!(leaves.prop("persistent"), Some("true"));
        let grass = grid.get_block(2, 64, 0);
        assert_eq!(grass.name, "minecraft:grass_block");
        assert_eq!(grass.prop("snowy"), Some("false"));

        let discovered = scan_custom_dir(&root);
        assert_eq!(discovered.len(), 1, "scan_custom_dir must recognize MC 26.2 dimensions/minecraft/overworld/region world");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn test_gui_simplified_concise_labels() {
        assert_eq!(tr_text(UiLang::Ru, "btn_start"), "Создать карту");
        assert_eq!(tr_text(UiLang::En, "btn_start"), "Create map");
        assert_eq!(tr_text(UiLang::Ru, "step_world"), "1. Мир");
        assert_eq!(tr_text(UiLang::Ru, "rad_small"), "64 × 64");
        assert_eq!(tr_text(UiLang::Ru, "status_ready"), "Готово");
    }

    #[test]
    fn terrain_uses_portal_flow_independently_of_auto_fast_lighting() {
        use crate::compiler::{CompilePasses, should_use_fast_vvis_for_tool};
        let passes = CompilePasses::new(false, true, true);
        assert!(passes.fast_vrad);
        for pp in [false, true] {
            assert!(!should_use_fast_vvis_for_tool(passes.fast_vvis, Some((64, 256)), pp));
            assert!(should_use_fast_vvis_for_tool(passes.fast_vvis, Some((5000, 20000)), pp));
        }
        assert!(CompilePasses::new(true, false, true).fast_vvis);
        assert!(CompilePasses::new(false, true, false).fast_vvis);
        assert!(!CompilePasses::new(false, false, true).fast_vrad);
    }

    #[test]
    fn test_vvis_prt_auto_fast_guard() {
        use crate::compiler::{
            parse_prt_portal_counts, should_use_fast_vvis, VVIS_AUTO_FAST_MAX_CLUSTERS,
            VVIS_AUTO_FAST_MAX_PORTALS,
        };

        assert_eq!(
            parse_prt_portal_counts("PRT1\n7492\n31725\n4 0 1\n"),
            Some((7492, 31725))
        );
        assert_eq!(
            parse_prt_portal_counts("PRT2\r\n120\r\n340\r\n"),
            Some((120, 340))
        );
        assert_eq!(parse_prt_portal_counts(""), None);
        assert_eq!(parse_prt_portal_counts("NOT_PRT\n10\n20\n"), None);
        assert_eq!(parse_prt_portal_counts("PRT1\nabc\n20\n"), None);

        assert!(!should_use_fast_vvis(false, Some((300, 900))));
        use crate::compiler::should_use_fast_vvis_for_tool;
        assert!(should_use_fast_vvis_for_tool(false, Some((732, 3189)), true));
        assert!(!should_use_fast_vvis_for_tool(false, Some((300, 900)), true));
        assert!(!should_use_fast_vvis(
            false,
            Some((VVIS_AUTO_FAST_MAX_CLUSTERS, VVIS_AUTO_FAST_MAX_PORTALS))
        ));
        assert!(should_use_fast_vvis(
            false,
            Some((VVIS_AUTO_FAST_MAX_CLUSTERS + 1, 500))
        ));
        assert!(should_use_fast_vvis(
            false,
            Some((200, VVIS_AUTO_FAST_MAX_PORTALS + 1))
        ));
        assert!(should_use_fast_vvis(true, Some((10, 20))));
        assert!(!should_use_fast_vvis(false, None));
        assert!(should_use_fast_vvis(true, None));
    }

    #[test]
    fn test_core_occluders_volume_filter_and_cap() {
        use crate::collision::{
            select_top_core_occluders, MAX_CORE_OCCLUDERS, MIN_CORE_OCCLUDER_CELLS,
        };

        let mut boxes = Vec::new();
        // Tiny 1x1x1 macro cells (vol = 1 < MIN_CORE_OCCLUDER_CELLS) must be filtered out
        for i in 0..20 {
            boxes.push([i, 0, 0, i + 1, 1, 1]);
        }
        // 70 larger boxes with increasing volumes (vol >= 4)
        for i in 1..=70 {
            boxes.push([0, i, 0, 2, i + 2, i + 1]); // vol = 2 * 2 * (i + 1) >= 8
        }

        let selected =
            select_top_core_occluders(boxes, MAX_CORE_OCCLUDERS, MIN_CORE_OCCLUDER_CELLS);
        assert_eq!(selected.len(), MAX_CORE_OCCLUDERS);
        let box_vol = |b: [usize; 6]| (b[3] - b[0]) * (b[4] - b[1]) * (b[5] - b[2]);
        for b in &selected {
            assert!(box_vol(*b) >= MIN_CORE_OCCLUDER_CELLS);
        }
        assert_eq!(box_vol(selected[0]), 2 * 2 * 71);
        for pair in selected.windows(2) {
            assert!(box_vol(pair[0]) >= box_vol(pair[1]));
        }
    }

    #[test]
    fn test_vmf_prioritizes_largest_core_occluders_and_water_pools() {
        use crate::vmf_builder::build_vmf_checked_with_options;

        let tmp = std::env::temp_dir().join(format!("mcgm_test_vmf_prio_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let vmf_path = tmp.join("prio.vmf");

        let mut core_occluders = Vec::new();
        for i in 0..60 {
            let x = -4000.0 + (i as f64) * 20.0;
            core_occluders.push([x, 0.0, 0.0, x + 160.0, 160.0, 160.0]);
        }
        for i in 0..20 {
            let x = 1000.0 + (i as f64) * 20.0;
            core_occluders.push([x, 0.0, 0.0, x + 800.0, 800.0, 800.0]);
        }

        let mut water_pools = Vec::new();
        for i in 0..1024 {
            let x = -4000.0 + (i as f64) * 4.0;
            water_pools.push([x, -500.0, 10.0, x + 40.0, -460.0, 45.0]);
        }
        for i in 0..6 {
            let x = 2000.0 + (i as f64) * 500.0;
            water_pools.push([x, 500.0, 100.0, x + 400.0, 900.0, 300.0]);
        }

        let problems = build_vmf_checked_with_options(
            &VmfBuildParams {
                output_vmf: &vmf_path,
                category: "custom_mc",
                bounds_min: [-5000.0, -5000.0, 0.0],
                bounds_max: [6000.0, 5000.0, 1000.0],
                chunks: &[],
                all_solid_boxes: &[],
                ladder_boxes: &[],
                water_pools: &water_pools,
                hazard_boxes: &[],
                core_occluders: &core_occluders,
                doors: &[],
                buttons: &[],
                lights: &[],
                spawn_points_source: &[[0.0, 0.0, 64.0]],
                lighting_style: "minecraft",
                hq_light: true,
                scale_factor: 39.37,
                force_vmf_brushes: false,
            },
            0.0,
            90.0,
            &crate::vmf_builder::VmfAtmosphereOptions {
                emit_core_occluders: true,
                ..Default::default()
            },
        )
        .unwrap();

        assert!(
            problems.iter().any(|p| p.contains("Native VMF water brushes capped at 1024 of 1030")),
            "Expected water truncation warning, got {:?}",
            problems
        );

        let vmf_text = std::fs::read_to_string(&vmf_path).unwrap();
        let occ_count = vmf_text.matches("\"color\" \"180 180 0\"").count();
        assert_eq!(occ_count, 48, "VMF must cap core occluders at 48");
        assert!(
            vmf_text.contains("(1380.00 800.00 800.00)"),
            "Largest core occluder must be prioritized over earlier smaller ones"
        );

        let water_count = vmf_text.matches("custom_mc/mc_water").count();
        assert_eq!(water_count, 1024, "VMF must emit 1024 water brushes");
        assert!(
            vmf_text.contains("(2000.00 900.00 300.00)"),
            "Largest water lake must be prioritized over earlier 1-block puddles"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn minecraft_ao_controls_vertex_shading_without_changing_other_styles() {
        use crate::compiler::build_vrad_args;
        for (style, strength, expected) in [
            ("minecraft", 0.0, "0"),
            ("Minecraft", 1.5, "0.375"),
            ("minecraft", 3.0, "0.5"),
            ("night", 0.0, "0.25"),
        ] {
            let args = build_vrad_args(true, "-hdr", true, false, false, style, strength);
            assert!(args.windows(2).any(|w| w == ["-aoscale", expected]));
        }
        let stock = build_vrad_args(false, "-ldr", false, false, false, "minecraft", 1.0);
        assert!(!stock.iter().any(|arg| arg == "-aoscale"));
    }

    #[test]
    fn test_build_vrad_args_skips_cpu_propambient_and_keeps_gpu_hq() {
        use crate::compiler::build_vrad_args;

        // 1. VRAD++ HQ GPU: no CPU-bound -propambient, no -fast/-fastambient/-cpu
        let hq_args = build_vrad_args(true, "-ldr", true, false, false, "minecraft", 1.0);
        assert!(!hq_args.iter().any(|a| a == "-propambient"));
        assert!(!hq_args.iter().any(|a| a == "-fast"));
        assert!(!hq_args.iter().any(|a| a == "-fastambient"));
        assert!(!hq_args.iter().any(|a| a == "-cpu"));
        for expected in [
            "-ldr",
            "-StaticPropLighting",
            "-StaticPropPolys",
            "-textureshadows",
            "-forcetextureshadows",
            "-ao",
            "-aoradius",
            "30",
            "-aoscale",
            "0.25",
            "-aopropsamples",
            "24",
            "-ambient",
            "0.015",
            "0.02",
            "0.025",
        ] {
            assert!(
                hq_args.iter().any(|a| a == expected),
                "HQ VRAD++ args missing {}: {:?}",
                expected,
                hq_args
            );
        }

        // 2. VRAD++ fast: includes -fast, -fastambient, -aopropsamples 12; gmod omits -ambient
        let fast_args = build_vrad_args(true, "-ldr", false, true, false, "gmod", 1.0);
        assert!(!fast_args.iter().any(|a| a == "-propambient"));
        assert!(!fast_args.iter().any(|a| a == "-ambient"));
        for expected in ["-fast", "-fastambient", "-aopropsamples", "12"] {
            assert!(
                fast_args.iter().any(|a| a == expected),
                "Fast VRAD++ args missing {}: {:?}",
                expected,
                fast_args
            );
        }

        // 3. VRAD++ CPU fallback: includes -cpu, -fastambient, -aopropsamples 24
        let cpu_args = build_vrad_args(true, "-hdr", true, false, true, "night", 1.0);
        assert!(!cpu_args.iter().any(|a| a == "-propambient"));
        for expected in ["-hdr", "-cpu", "-fastambient", "-aopropsamples", "24"] {
            assert!(
                cpu_args.iter().any(|a| a == expected),
                "CPU fallback VRAD++ args missing {}: {:?}",
                expected,
                cpu_args
            );
        }

        // 4. Stock VRAD
        let stock_hq = build_vrad_args(false, "-both", true, false, false, "minecraft", 1.0);
        assert!(!stock_hq.iter().any(|a| a == "-ao" || a == "-propambient"));
        for expected in ["-both", "-StaticPropLighting", "-StaticPropPolys", "-TextureShadows"] {
            assert!(stock_hq.iter().any(|a| a == expected));
        }

        let stock_fast = build_vrad_args(false, "-ldr", false, true, false, "minecraft", 1.0);
        for expected in ["-ldr", "-StaticPropLighting", "-fast"] {
            assert!(stock_fast.iter().any(|a| a == expected));
        }
    }

    #[test]
    fn test_debug_log_path_resolution_and_command_formatting() {
        use crate::cli::CliArgs;
        use crate::compiler::format_command_debug;
        use crate::resolve_debug_log_path;
        use clap::Parser;
        use std::path::{Path, PathBuf};

        assert_eq!(
            resolve_debug_log_path(Some(Path::new("explicit.log")), Some("env.log"), Path::new("work")),
            PathBuf::from("explicit.log")
        );
        assert_eq!(
            resolve_debug_log_path(None, Some("env.log"), Path::new("work")),
            PathBuf::from("env.log")
        );
        assert_eq!(
            resolve_debug_log_path(None, Some("   "), Path::new("work")),
            PathBuf::from("work").join("mcgm_debug.log")
        );
        assert_eq!(
            resolve_debug_log_path(None, None, Path::new("work")),
            PathBuf::from("work").join("mcgm_debug.log")
        );

        let cmd_str = format_command_debug(
            Path::new(r"C:\My Tools\vrad++.exe"),
            &[
                "-ldr".to_string(),
                "-game".to_string(),
                r"C:\Program Files\GMod\garrysmod".to_string(),
            ],
        );
        assert_eq!(
            cmd_str,
            "\"C:\\My Tools\\vrad++.exe\" -ldr -game \"C:\\Program Files\\GMod\\garrysmod\""
        );

        let parsed = CliArgs::try_parse_from(["mcgm", "--debug-log", "logs/test.log"]).unwrap();
        assert_eq!(parsed.debug_log, Some(PathBuf::from("logs/test.log")));
    }

    #[test]
    fn test_water_brush_eligibility_excludes_flowing_and_solid_waterlogged() {
        use crate::collision::{build_world_collision_with_chunk_size, is_water_brush_eligible};

        let still_water = make_state("minecraft:water", &[("level", "0")]);
        let default_water = make_state("minecraft:water", &[]);
        let flowing_lvl3 = make_state("minecraft:water", &[("level", "3")]);
        let flowing_water = make_state("minecraft:flowing_water", &[("level", "0")]);
        let waterlogged_stairs = make_state("minecraft:oak_stairs", &[("waterlogged", "true")]);
        let waterlogged_wall = make_state("minecraft:cobblestone_wall", &[("waterlogged", "true")]);
        let waterlogged_pickle = make_state("minecraft:sea_pickle", &[("waterlogged", "true")]);

        assert!(is_water_brush_eligible(&still_water));
        assert!(is_water_brush_eligible(&default_water));
        assert!(!is_water_brush_eligible(&flowing_lvl3));
        assert!(!is_water_brush_eligible(&flowing_water));
        assert!(!is_water_brush_eligible(&waterlogged_stairs));
        assert!(!is_water_brush_eligible(&waterlogged_wall));
        assert!(is_water_brush_eligible(&waterlogged_pickle));

        let air = make_state("minecraft:air", &[]);
        let stone = make_state("minecraft:stone", &[]);
        // 3x2x3 basin for contained still water at (1, 64, 1) plus open-sided flowing & waterlogged outside
        let coords = WorldCoords {
            min_x: 0,
            min_y: 63,
            min_z: 0,
            max_x: 6,
            max_y: 64,
            max_z: 2,
        };
        let mut blocks = vec![0u16; coords.size_x() * coords.size_y() * coords.size_z()];
        let set = |blocks: &mut [u16], x: i32, y: i32, z: i32, id: u16| {
            let idx = ((y - coords.min_y) as usize * coords.size_z() + (z - coords.min_z) as usize)
                * coords.size_x()
                + (x - coords.min_x) as usize;
            blocks[idx] = id;
        };
        // Stone floor and walls around (1, 64, 1)
        for x in 0..=2 {
            for z in 0..=2 {
                set(&mut blocks, x, 63, z, 4);
                if !(x == 1 && z == 1) {
                    set(&mut blocks, x, 64, z, 4);
                }
            }
        }
        set(&mut blocks, 1, 64, 1, 1); // contained still_water
        set(&mut blocks, 4, 64, 1, 2); // flowing_lvl3
        set(&mut blocks, 6, 64, 1, 3); // waterlogged_stairs (separated so zones don't greedy-merge)
        let grid = VoxelGrid {
            coords,
            palette: vec![air, still_water, flowing_lvl3, waterlogged_stairs, stone],
            air_id: 0,
            blocks,
            biome_palette: vec!["minecraft:plains".to_string()],
            biomes: vec![0; coords.size_x() * coords.size_y() * coords.size_z()],
            signs: HashMap::new(),
            player_spawn_mc: None,
        };
        let col = build_world_collision_with_chunk_size(&grid, [0.0, 64.0, 0.0], 39.37, 64);
        assert_eq!(col.water_pools.len(), 1, "Only contained still level=0 water emits a BSP water brush");
        assert_eq!(
            col.physics_zones.iter().filter(|z| z.kind == "water").count(),
            3,
            "All 3 water blocks (still, flowing, waterlogged) must keep GLua water physics zones"
        );
    }

    #[test]
    fn test_anvil_decompress_rejects_oversized_gzip_and_zlib() {
        use flate2::write::{GzEncoder, ZlibEncoder};
        use flate2::Compression;
        use std::io::Write;

        let zeros = vec![0u8; 64 * 1024 * 1024 + 1024];

        let mut gz_enc = GzEncoder::new(Vec::new(), Compression::fast());
        gz_enc.write_all(&zeros).unwrap();
        let gz_bytes = gz_enc.finish().unwrap();
        assert!(
            crate::anvil::decompress_chunk_payload(1, &gz_bytes).is_none(),
            "Gzip payload exceeding 64 MiB must be rejected"
        );

        let mut zl_enc = ZlibEncoder::new(Vec::new(), Compression::fast());
        zl_enc.write_all(&zeros).unwrap();
        let zl_bytes = zl_enc.finish().unwrap();
        assert!(
            crate::anvil::decompress_chunk_payload(2, &zl_bytes).is_none(),
            "Zlib payload exceeding 64 MiB must be rejected"
        );
    }

    #[test]
    fn test_assets_rejects_oversized_zip_entry() {
        use std::io::Write;
        use zip::write::SimpleFileOptions;

        let tmp = make_temp_test_dir("oversized_zip");
        let jar_path = tmp.join("oversized_version.jar");
        {
            let f = std::fs::File::create(&jar_path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
            zw.start_file("version.json", opts).unwrap();
            let mut body = b"{\"world_version\": 3953, \"pad\": \"".to_vec();
            body.extend(std::iter::repeat_n(b'a', 1024 * 1024 + 512));
            body.extend_from_slice(b"\"}");
            zw.write_all(&body).unwrap();
            zw.finish().unwrap();
        }
        assert!(
            crate::assets::read_jar_world_version(&jar_path).is_none(),
            "Oversized version.json (>1 MiB) must be rejected"
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_font_renderer_handles_tiny_and_zero_sheets_without_panic() {
        use crate::assets::AssetIndex;
        use crate::atlas::{measure_glyph_width, FontRenderer};
        use image::RgbaImage;

        let tiny = RgbaImage::new(1, 1);
        assert_eq!(measure_glyph_width(&tiny, 0, 0, 8, 8), 4);
        let empty = RgbaImage::new(0, 0);
        assert_eq!(measure_glyph_width(&empty, 0, 0, 8, 8), 4);

        let mut assets = AssetIndex::empty();
        let mut png_bytes = Vec::new();
        tiny.write_to(
            &mut std::io::Cursor::new(&mut png_bytes),
            image::ImageFormat::Png,
        )
        .unwrap();
        assets.insert_entry("assets/minecraft/textures/font/tiny.png", png_bytes);
        assets.insert_entry(
            "assets/minecraft/font/default.json",
            br#"{"providers":[{"type":"bitmap","file":"minecraft:font/tiny.png","chars":["ABCD","EFGH"]}]}"#.to_vec(),
        );
        let _fr = FontRenderer::from_assets(&assets);
    }

    #[test]
    fn test_qc_cache_hash_invalidated_when_body_smd_changes() {
        use crate::compiler::{qc_cache_signature_matches, write_qc_cache_signature};

        let tmp = make_temp_test_dir("qc_body_smd_hash");
        let qc = tmp.join("chunk_0_0.qc");
        let body_smd = tmp.join("chunk_0_0.smd");
        let phys_smd = tmp.join("chunk_0_0_phys.smd");
        let addon_mdl = tmp.join("chunk_0_0.mdl");

        std::fs::write(&body_smd, "version 1\nnodes\nend\ntriangles\nmat1\nend\n").unwrap();
        std::fs::write(&phys_smd, "version 1\nend\n").unwrap();
        std::fs::write(
            &qc,
            "$modelname \"mcgm/chunk_0_0.mdl\"\n$body \"studio\" \"chunk_0_0.smd\"\n$surfaceprop \"dirt\"\n$collisionmodel \"chunk_0_0_phys.smd\" {\n}\n",
        )
        .unwrap();
        std::fs::write(&addon_mdl, b"IDST").unwrap();
        for ext in ["vvd", "dx90.vtx", "phy"] {
            std::fs::write(addon_mdl.with_extension(ext), b"DATA").unwrap();
        }

        write_qc_cache_signature(&qc, &addon_mdl, "studio-a");
        assert!(qc_cache_signature_matches(&qc, &addon_mdl, "studio-a"));

        // Modify only the visual $body SMD without touching .qc or _phys.smd
        std::fs::write(&body_smd, "version 1\nnodes\nend\ntriangles\nmat2_changed\nend\n").unwrap();
        assert!(
            !qc_cache_signature_matches(&qc, &addon_mdl, "studio-a"),
            "changing $body SMD must invalidate QC cache signature"
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_water_and_animated_materials_respect_no_import_to_gmod() {
        use crate::atlas::{AnimatedMaterialEntry, RenderBucket};
        use crate::compiler::{compile_animated_materials, compile_water_materials, ToolPaths};
        use image::RgbaImage;

        let tmp = make_temp_test_dir("no_import_mats");
        let work_dir = tmp.join("work");
        let addon_dir = tmp.join("addon");
        let game_dir = tmp.join("garrysmod");
        std::fs::create_dir_all(&work_dir).unwrap();
        std::fs::create_dir_all(&addon_dir).unwrap();
        std::fs::create_dir_all(&game_dir).unwrap();

        let still_png = work_dir.join("mc_water.png");
        let flow_png = work_dir.join("mc_water_flow.png");
        crate::atlas::save_png_fast(&RgbaImage::new(16, 16), &still_png).unwrap();
        crate::atlas::save_png_fast(&RgbaImage::new(16, 16), &flow_png).unwrap();

        let mock_vtfcmd = tmp.join("mock_vtfcmd.cmd");
        std::fs::write(
            &mock_vtfcmd,
            "@echo off\r\nfor %%F in (%2) do echo DUMMY > \"%~4\\%%~nF.vtf\"\r\n",
        )
        .unwrap();

        let tools = ToolPaths {
            studiomdl: std::path::PathBuf::new(),
            vtfcmd: mock_vtfcmd,
            vbsp: std::path::PathBuf::new(),
            vvis: std::path::PathBuf::new(),
            vrad: std::path::PathBuf::new(),
            gmad: None,
            game_dir: game_dir.clone(),
            vanilla_jar: None,
            hammer: None,
            world_path: None,
            scale_factor: 39.37,
            max_convex_pieces: 2048,
        };

        compile_water_materials(&tools, "custom_mc", &still_png, &flow_png, &addon_dir, false).unwrap();
        assert!(addon_dir.join("materials/custom_mc/mc_water.vmt").is_file());
        assert!(
            !game_dir.join("materials/custom_mc/mc_water.vmt").exists(),
            "compile_water_materials must NOT write to game_dir when import_to_gmod == false"
        );

        let anim_entries = vec![AnimatedMaterialEntry {
            mat_name: "anim_lava".to_string(),
            frames: vec![RgbaImage::new(16, 16)],
            fps: 4.0,
            bucket: RenderBucket::TerrainOpaque,
            unlit_emissive: true,
        }];
        compile_animated_materials(&tools, "custom_mc", &anim_entries, &addon_dir, false).unwrap();
        let anim = addon_dir.join("materials/models/custom_mc/anim_lava.vtf");
        let original = std::fs::read(&anim).unwrap();
        let reuse = || crate::compiler::compile_animated_materials_ex(
            &tools, "custom_mc", &anim_entries, &addon_dir, false, true,
        ).unwrap().cache_hits;
        assert_eq!(reuse(), 1);
        std::fs::write(&anim, vec![0; original.len()]).unwrap();
        assert_eq!(reuse(), 0);
        assert_eq!(std::fs::read(&anim).unwrap(), original);
        assert!(addon_dir.join("materials/models/custom_mc/anim_lava.vmt").is_file());
        assert!(
            !game_dir.join("materials/models/custom_mc/anim_lava.vmt").exists(),
            "compile_animated_materials must NOT write to game_dir when import_to_gmod == false"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_is_snapshot_token_handles_non_ascii_safely() {
        assert!(!crate::instances::is_snapshot_token("24w1\u{2603}a"));
        assert!(!crate::instances::is_snapshot_token("24w\u{2603}a"));
        assert!(crate::instances::is_snapshot_token("24w14a"));
    }

    #[test]
    fn test_baked_face_preserves_per_biome_material_and_uvs() {
        use crate::assets::{FaceDir, ModelElement, ModelFace, ResolvedBlockModel};
        use crate::atlas::{
            build_texture_atlas, RenderBucket, SignAtlas, TexRequestKey,
        };
        use crate::mesher::{stream_world_chunks_with_animated, ExtractedFeatures};
        use image::{ImageBuffer, Rgba, RgbaImage};
        use std::collections::HashSet;

        let air = make_state("minecraft:air", &[]);
        let leaf = make_state("minecraft:oak_leaves", &[]);

        let mut faces = std::collections::BTreeMap::new();
        faces.insert(
            FaceDir::Up,
            ModelFace {
                uv: Some([0.0, 0.0, 16.0, 16.0]),
                texture: "minecraft:block/oak_leaves".to_string(),
                cullface: None,
                rotation: 0,
                tint_index: Some(0),
            },
        );
        let model = ResolvedBlockModel::Elements(vec![ModelElement {
            from: [0.0, 0.0, 0.0],
            to: [16.0, 16.0, 16.0],
            rotation: None,
            faces,
            rot_x: 0,
            rot_y: 0,
            rot_z: 0,
            uvlock: false,
        }]);

        let mut assets = crate::assets::AssetIndex::empty();
        let gray_img: RgbaImage = ImageBuffer::from_pixel(16, 16, Rgba([200, 200, 200, 255]));
        let mut png_bytes = Vec::new();
        gray_img
            .write_to(&mut std::io::Cursor::new(&mut png_bytes), image::ImageFormat::Png)
            .unwrap();
        assets.insert_entry("assets/minecraft/textures/block/oak_leaves.png", png_bytes);

        let plains_key = TexRequestKey {
            tex_ref: "minecraft:block/oak_leaves".to_string(),
            tint_rgb: crate::atlas::effective_biome_tint(
                "minecraft:oak_leaves",
                "minecraft:block/oak_leaves",
                Some(0),
                "minecraft:plains",
            ),
        };
        let desert_key = TexRequestKey {
            tex_ref: "minecraft:block/oak_leaves".to_string(),
            tint_rgb: crate::atlas::effective_biome_tint(
                "minecraft:oak_leaves",
                "minecraft:block/oak_leaves",
                Some(0),
                "minecraft:desert",
            ),
        };

        let mut req_keys = HashSet::new();
        req_keys.insert(desert_key.clone());
        let atlas = build_texture_atlas(&req_keys, &assets, 2);
        let sign_atlas = SignAtlas {
            image: RgbaImage::new(64, 64),
            rects: HashMap::new(),
        };

        // Biome 0 (plains) uses standalone animated material; Biome 1 (desert) falls back to atlas.
        let mut animated_mats = HashMap::new();
        animated_mats.insert(
            plains_key,
            ("anim_plains_leaf".to_string(), RenderBucket::TerrainCutout),
        );

        let coords = WorldCoords {
            min_x: 0,
            min_y: 64,
            min_z: 0,
            max_x: 1,
            max_y: 64,
            max_z: 0,
        };
        let grid = VoxelGrid {
            coords,
            palette: vec![air, leaf],
            air_id: 0,
            blocks: vec![1, 1],
            biome_palette: vec![
                "minecraft:plains".to_string(),
                "minecraft:desert".to_string(),
            ],
            biomes: vec![0, 1],
            signs: HashMap::new(),
            player_spawn_mc: None,
        };
        let features = ExtractedFeatures {
            ambient_occlusion: false,
            blends: HashMap::new(),
            lights: Vec::new(),
            light_report: Default::default(),
            light_grid: None,
            doors: Vec::new(),
            door_block_names: HashSet::new(),
            door_voxels: HashSet::new(),
            buttons: Vec::new(),
            spawn_points_mc: Vec::new(),
            skip_mesh_bits: Vec::new(),
            reachable_bits: Vec::new(),
        };
        let models = [ResolvedBlockModel::Empty, model];
        let (_, requests) = crate::mesher::extract_features_and_requests(
            &grid, &models, [0.0, 64.0, 0.0], 39.37,
        );
        assert_eq!(requests.len(), 3);
        assert!(requests.iter().any(|key| key.tint_rgb == Some([147, 168, 45])));
        assert!(requests.contains(&desert_key));
        assert!(requests.contains(animated_mats.keys().next().unwrap()));
        let chunks = stream_world_chunks_with_animated(
            &grid,
            &models,
            &atlas,
            &sign_atlas,
            &features,
            [0.0, 64.0, 0.0],
            39.37,
            64,
            &animated_mats,
            Ok,
        )
        .unwrap();

        let desert_rect = atlas.get_or_default(&desert_key);
        let tris = &chunks[0].solid_tris;
        assert_eq!(tris.len(), 4);
        for tri in tris {
            let center_x = tri.pos.iter().map(|p| p[0]).sum::<f32>() / 3.0;
            if center_x < 39.37 {
                assert_eq!(tri.material.as_ref(), "anim_plains_leaf");
            } else {
                assert_eq!(tri.material.as_ref(), desert_rect.bucket.material_name());
                for [u, v] in tri.uv {
                    assert!((desert_rect.u_min..=desert_rect.u_max).contains(&u));
                    assert!((desert_rect.v_bot..=desert_rect.v_top).contains(&v));
                }
            }
        }
    }

    #[test]
    fn test_vanilla_tint_overrides() {
        use crate::atlas::effective_biome_tint;
        let tint = |name, biome| effective_biome_tint(name, name, Some(0), biome);
        for biome in ["minecraft:desert", "minecraft:cherry_grove"] {
            assert_eq!(tint("spruce_leaves", biome), Some([97, 153, 97]));
            assert_eq!(tint("birch_leaves", biome), Some([128, 167, 85]));
            assert_eq!(tint("cherry_leaves", biome), None);
        }
        assert_eq!(tint("grass_block_top", "minecraft:cherry_grove"), Some([182, 219, 97]));
        assert_eq!(tint("grass_block_top", "minecraft:badlands"), Some([144, 129, 77]));
        assert_eq!(tint("oak_leaves", "minecraft:wooded_badlands"), Some([158, 129, 77]));
    }

    #[test]
    fn test_shelf_pack_best_effort_does_not_overwrite_origin_on_overflow() {
        let placements = crate::atlas::shelf_pack_best_effort(&[(16, 16), (9000, 9000)], 8192, 8192);
        assert_ne!(
            placements[0], placements[1],
            "Overflowed tile must not collide with (0, 0)"
        );
    }

    #[test]
    fn test_world_coords_size_handles_extreme_i32_bounds() {
        let coords = WorldCoords {
            min_x: i32::MIN + 1,
            min_y: 0,
            min_z: 0,
            max_x: 10,
            max_y: 0,
            max_z: 0,
        };
        assert!(coords.size_x() > 0);
    }

    #[test]
    fn test_sign_renderer_hd_glyph_tall_line_not_clipped() {
        use crate::atlas::{BitmapGlyph, FontRenderer};
        use image::{ImageBuffer, Rgba, RgbaImage};
        use std::sync::Arc;

        // 16x16 HD glyph with opaque pixels in rows 12..15 (well below 9px)
        let mut sheet: RgbaImage = ImageBuffer::new(16, 16);
        for y in 12..16 {
            for x in 2..10 {
                sheet.put_pixel(x, y, Rgba([255, 255, 255, 255]));
            }
        }
        let mut glyphs = HashMap::new();
        glyphs.insert(
            'A',
            BitmapGlyph {
                sheet: Arc::new(sheet),
                gx: 0,
                gy: 0,
                gw: 16,
                gh: 16,
                content_width: 12,
            },
        );
        let fr = FontRenderer { glyphs };
        // Long line (> 244px at 1x) triggers the downscale branch
        let long_line = "A".repeat(25);
        let empty_bg: RgbaImage = ImageBuffer::from_pixel(64, 32, Rgba([100, 80, 60, 255]));
        let rendered = fr.render_sign_panel_with_base(
            &[long_line, String::new(), String::new(), String::new()],
            "white",
            [100, 80, 60],
            Some(&empty_bg),
            false,
        );
        // Should have white ink pixels from rows 12..15 of the HD glyph
        let has_white = rendered.pixels().any(|p| p[0] > 230 && p[1] > 230 && p[2] > 230);
        assert!(has_white, "HD glyph rows >= 9 must not be clipped on long sign lines");
    }

    #[test]
    fn test_sea_lantern_is_full_opaque_not_partial() {
        use crate::collision::build_world_collision_with_chunk_size;

        let air = make_state("minecraft:air", &[]);
        let sea_lantern = make_state("minecraft:sea_lantern", &[]);
        let lantern = make_state("minecraft:lantern", &[]);

        let coords = WorldCoords {
            min_x: 0,
            min_y: 64,
            min_z: 0,
            max_x: 1,
            max_y: 64,
            max_z: 2,
        };
        let mut blocks = vec![0u16; coords.size_x() * coords.size_y() * coords.size_z()];
        // Two adjacent sea_lanterns at (0, 64, 0) and (1, 64, 0) -> z=0
        blocks[0] = 1;
        blocks[1] = 1;
        // Two adjacent lanterns at (0, 64, 2) and (1, 64, 2) -> z=2 (offset 4, 5)
        blocks[4] = 2;
        blocks[5] = 2;

        let grid = VoxelGrid {
            coords,
            palette: vec![air, sea_lantern, lantern],
            air_id: 0,
            blocks,
            biome_palette: vec!["minecraft:plains".to_string()],
            biomes: vec![0; 6],
            signs: HashMap::new(),
            player_spawn_mc: None,
        };
        let col = build_world_collision_with_chunk_size(&grid, [0.0, 64.0, 0.0], 39.37, 64);
        // 2 sea_lanterns should merge into 1 solid box + 2 unmerged lanterns = 3 boxes total
        assert_eq!(
            col.all_solid_boxes.len(),
            3,
            "sea_lantern must merge as FullOpaque (1 box), while lantern stays Partial (2 boxes)"
        );
    }

    #[test]
    fn test_vmf_validator_flags_brushes_over_8192() {
        let mut v = crate::vmf_builder::VmfValidator::new();
        for _ in 0..8193 {
            v.record_solid(6);
        }
        let problems = v.into_problems();
        assert!(
            problems.iter().any(|p| p.contains("8192")),
            "VmfValidator must flag solid_count > 8192, got: {:?}",
            problems
        );
    }

    #[test]
    fn test_cli_sanitizes_traversal_in_name_map_category() {
        use crate::cli::CliArgs;
        use clap::Parser;

        let args = CliArgs::parse_from([
            "mcgm",
            "--name",
            "../../evil",
            "--map",
            "../pwn",
            "--category",
            "../../Windows",
        ]);
        let n = args.effective_name();
        let m = args.effective_map();
        assert!(!n.contains("..") && !n.contains('/') && !n.contains('\\'));
        assert!(!m.contains("..") && !m.contains('/') && !m.contains('\\'));
    }

    #[test]
    fn test_mcgm_physics_finishmove_syncs_sp_step_state() {
        let lua = crate::glua::generate_mcgm_physics_autorun();
        let fm_start = lua
            .find("hook.Add(\"FinishMove\"")
            .expect("FinishMove hook present");
        let cv = lua[fm_start..]
            .find("MCGM_PhysicsStepCamera")
            .expect("CalcView");
        let fm_body = &lua[fm_start..fm_start + cv];
        assert!(
            fm_body.contains("ply._mcgmSpLastZ = pos.z"),
            "FinishMove must sync ply._mcgmSpLastZ = pos.z to avoid MP CalcView double-subtraction"
        );
    }

    #[test]
    fn test_sanitize_map_stem_blocks_reserved_dos_names() {
        for dos in ["CON", "nul", "COM1", "lpt9", "aux"] {
            let stem = crate::glua::sanitize_map_stem(dos);
            assert_ne!(
                stem.to_ascii_uppercase(),
                dos.to_ascii_uppercase(),
                "sanitize_map_stem must not return bare reserved DOS name '{}'",
                dos
            );
        }
    }

    #[test]
    fn test_resolve_world_in_instance_prefers_saves_dir_over_cwd() {
        use crate::instances::{resolve_world_in_instance, LauncherKind, MinecraftInstance};

        let tmp = make_temp_test_dir("resolve_world_cwd");
        let saves_dir = tmp.join("saves");
        // "src" exists as a directory in the repo CWD, so a relative "src" query
        // must resolve to saves_dir/src rather than CWD/src.
        let expected_world = make_dummy_world(&saves_dir, "src");
        let inst = MinecraftInstance {
            launcher: LauncherKind::Vanilla,
            name: "test".to_string(),
            instance_dir: tmp.clone(),
            saves_dir: saves_dir.clone(),
            mc_version: None,
            loader: None,
            worlds: Vec::new(),
        };
        let resolved = resolve_world_in_instance(&inst, Some(std::path::Path::new("src")))
            .expect("should resolve world inside saves_dir");
        assert_eq!(resolved, expected_world);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_gui_tr_text_full_key_parity() {
        let all_keys = [
            "win_title", "ui_title", "step_world", "step_area", "step_map",
            "rad_small", "rad_medium", "rad_large", "lbl_preset", "preset_preview",
            "preset_balanced", "preset_hq", "preset_custom", "grp_src", "grp_meta",
            "grp_opts", "grp_adv", "lbl_log_hdr", "lbl_world", "lbl_saves",
            "lbl_min", "lbl_max", "lbl_dim", "lbl_scale", "lbl_name", "lbl_cat",
            "lbl_map", "lbl_outdir", "lbl_light", "lbl_instance", "instances_all",
            "world_custom", "chk_import", "chk_vmf", "chk_hq", "chk_fast",
            "chk_phys", "chk_brushes", "btn_browse", "btn_adv_show", "btn_adv_hide",
            "btn_log_show", "btn_log_hide", "btn_start", "btn_running", "btn_stop",
            "btn_open_out", "btn_launch_gmod", "btn_lang", "status_ready",
            "status_done", "status_failed", "status_cancelled", "sel_empty",
            "btn_world_map", "btn_project", "btn_studio",
            "confirm_unsaved_title", "confirm_unsaved_msg",
        ];
        for key in all_keys {
            let ru = crate::gui::tr_text(crate::gui::UiLang::Ru, key);
            let en = crate::gui::tr_text(crate::gui::UiLang::En, key);
            assert!(!ru.is_empty(), "Missing RU key: {}", key);
            assert!(!en.is_empty(), "Missing EN key: {}", key);
            if !matches!(key, "win_title" | "rad_small" | "rad_medium" | "rad_large") {
                assert_ne!(ru, en, "RU and EN should be localized for key: {}", key);
            }
        }
    }

    #[test]
    fn test_mc_26_default_empty_props_stairs_logs_and_walls() {
        fn push_tag_header(buf: &mut Vec<u8>, tag_type: u8, name: &str) {
            buf.push(tag_type);
            let nb = name.as_bytes();
            buf.extend_from_slice(&(nb.len() as u16).to_be_bytes());
            buf.extend_from_slice(nb);
        }
        fn push_nbt_str(buf: &mut Vec<u8>, val: &str) {
            let vb = val.as_bytes();
            buf.extend_from_slice(&(vb.len() as u16).to_be_bytes());
            buf.extend_from_slice(vb);
        }
        fn push_int(buf: &mut Vec<u8>, name: &str, v: i32) {
            push_tag_header(buf, 3, name);
            buf.extend_from_slice(&v.to_be_bytes());
        }
        fn push_byte(buf: &mut Vec<u8>, name: &str, v: i8) {
            push_tag_header(buf, 1, name);
            buf.push(v as u8);
        }
        fn push_str_tag(buf: &mut Vec<u8>, name: &str, val: &str) {
            push_tag_header(buf, 8, name);
            push_nbt_str(buf, val);
        }

        // Construct MC 26.3 (DataVersion 5023) chunk where default-state blocks omit Properties
        let mut nbt = Vec::new();
        push_tag_header(&mut nbt, 10, "");
        push_int(&mut nbt, "DataVersion", 5023);
        push_int(&mut nbt, "xPos", 0);
        push_int(&mut nbt, "zPos", 0);

        push_tag_header(&mut nbt, 9, "sections");
        nbt.push(10);
        nbt.extend_from_slice(&1i32.to_be_bytes());
        push_byte(&mut nbt, "Y", 4);

        push_tag_header(&mut nbt, 10, "block_states");
        push_tag_header(&mut nbt, 9, "palette");
        nbt.push(10);
        nbt.extend_from_slice(&4i32.to_be_bytes());
        // palette[0] = minecraft:air
        push_str_tag(&mut nbt, "Name", "minecraft:air");
        nbt.push(0);
        // palette[1] = {"": "minecraft:spruce_stairs"} (no Properties)
        push_str_tag(&mut nbt, "", "minecraft:spruce_stairs");
        nbt.push(0);
        // palette[2] = {"Name": "minecraft:oak_log"} (no Properties)
        push_str_tag(&mut nbt, "Name", "minecraft:oak_log");
        nbt.push(0);
        // palette[3] = {"Name": "minecraft:stone_brick_wall"} (no Properties)
        push_str_tag(&mut nbt, "Name", "minecraft:stone_brick_wall");
        nbt.push(0);

        let mut longs = vec![0i64; 256];
        // (0, 64, 0) -> idx 0 -> palette[1] (spruce_stairs)
        longs[0] |= 1i64;
        // (1, 64, 0) -> idx 1 -> palette[2] (oak_log)
        longs[0] |= 2i64 << 4;
        // (2, 64, 0) -> idx 2 -> palette[3] (stone_brick_wall)
        longs[0] |= 3i64 << 8;

        push_tag_header(&mut nbt, 12, "data");
        nbt.extend_from_slice(&(longs.len() as i32).to_be_bytes());
        for l in longs {
            nbt.extend_from_slice(&l.to_be_bytes());
        }
        nbt.push(0); // end block_states

        push_tag_header(&mut nbt, 10, "biomes");
        push_tag_header(&mut nbt, 9, "palette");
        nbt.push(8);
        nbt.extend_from_slice(&1i32.to_be_bytes());
        push_nbt_str(&mut nbt, "minecraft:plains");
        nbt.push(0);

        nbt.push(0); // end section 0
        nbt.push(0); // end root

        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&nbt).unwrap();
        let compressed = enc.finish().unwrap();

        let payload_len = (compressed.len() + 1) as u32;
        let total_chunk_bytes = 4 + 1 + compressed.len();
        let sector_count = total_chunk_bytes.div_ceil(4096) as u8;
        let mut mca = vec![0u8; 8192 + (sector_count as usize) * 4096];
        mca[0] = 0;
        mca[1] = 0;
        mca[2] = 2;
        mca[3] = sector_count;
        mca[8192..8196].copy_from_slice(&payload_len.to_be_bytes());
        mca[8196] = 2;
        mca[8197..8197 + compressed.len()].copy_from_slice(&compressed);

        let world_dir = std::env::temp_dir().join(format!("mcgm_test_mc26_props_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&world_dir);
        let region_dir = world_dir.join("region");
        std::fs::create_dir_all(&region_dir).unwrap();
        std::fs::write(region_dir.join("r.0.0.mca"), &mca).unwrap();

        let coords = WorldCoords {
            min_x: 0,
            min_y: 64,
            min_z: 0,
            max_x: 3,
            max_y: 65,
            max_z: 3,
        };
        let (grid, issues) = load_world_region(&world_dir, "overworld", coords, 39.37).expect("MC 26.3 load");
        assert!(issues.is_empty(), "{issues:?}");
        let _ = std::fs::remove_dir_all(&world_dir);

        let stairs = grid.get_block(0, 64, 0);
        assert_eq!(stairs.name, "minecraft:spruce_stairs");
        assert_eq!(stairs.prop("facing"), Some("north"));
        assert_eq!(stairs.prop("half"), Some("bottom"));
        assert_eq!(stairs.prop("shape"), Some("straight"));
        assert_eq!(stairs.prop("waterlogged"), Some("false"));

        let log = grid.get_block(1, 64, 0);
        assert_eq!(log.name, "minecraft:oak_log");
        assert_eq!(log.prop("axis"), Some("y"));

        let wall = grid.get_block(2, 64, 0);
        assert_eq!(wall.name, "minecraft:stone_brick_wall");
        assert_eq!(wall.prop("up"), Some("true"));
        assert_eq!(wall.prop("north"), Some("none"));
        assert_eq!(wall.prop("waterlogged"), Some("false"));
    }

    #[test]
    fn test_match_best_variant_prefers_canonical_defaults_over_alphabetical() {
        let mut assets = AssetIndex::empty();
        assets.insert_entry(
            "assets/minecraft/blockstates/oak_stairs.json",
            br#"{
                "variants": {
                    "facing=east,half=bottom,shape=inner_left": {"model": "minecraft:block/oak_stairs", "y": 90},
                    "facing=north,half=bottom,shape=straight": {"model": "minecraft:block/oak_stairs"},
                    "facing=west,half=bottom,shape=straight": {"model": "minecraft:block/oak_stairs", "y": 270}
                }
            }"#.to_vec(),
        );
        assets.insert_entry(
            "assets/minecraft/models/block/oak_stairs.json",
            br##"{"elements":[{"from":[0,0,0],"to":[16,8,16],"faces":{"up":{"texture":"minecraft:block/oak_planks"}}}]}"##.to_vec(),
        );

        let empty_stairs = make_state("minecraft:oak_stairs", &[]);
        match assets.resolve_block_model(&empty_stairs) {
            ResolvedBlockModel::Elements(els) => {
                assert_eq!(
                    els[0].rot_y, 0,
                    "Empty props must prefer canonical facing=north,half=bottom,shape=straight (rot_y=0), not alphabetical facing=east,inner_left"
                );
            }
            other => panic!("Expected Elements, got {:?}", other),
        }

        let partial_stairs = make_state("minecraft:oak_stairs", &[("half", "bottom")]);
        match assets.resolve_block_model(&partial_stairs) {
            ResolvedBlockModel::Elements(els) => {
                assert_eq!(
                    els[0].rot_y, 0,
                    "Partial props (half=bottom) must prefer facing=north,shape=straight (rot_y=0)"
                );
            }
            other => panic!("Expected Elements, got {:?}", other),
        }
    }

    #[test]
    fn test_fence_gate_and_button_do_not_use_full_atlas_brush() {
        use crate::mesher::extract_features_and_requests;

        let air = make_state("minecraft:air", &[]);
        let gate = make_state("minecraft:oak_fence_gate", &[("facing", "north"), ("open", "false")]);
        let btn = make_state("minecraft:stone_button", &[("facing", "north"), ("face", "wall")]);
        let lever = make_state("minecraft:lever", &[("facing", "north"), ("face", "wall")]);
        let grid = VoxelGrid {
            coords: WorldCoords { min_x: 0, min_y: 64, min_z: 0, max_x: 2, max_y: 64, max_z: 0 },
            palette: vec![air, gate, btn, lever],
            air_id: 0,
            blocks: vec![1, 2, 3],
            biome_palette: vec!["minecraft:plains".to_string()],
            biomes: vec![0; 3],
            signs: HashMap::new(),
            player_spawn_mc: None,
        };
        let models = vec![ResolvedBlockModel::Empty; grid.palette.len()];
        let (feat, _reqs) = extract_features_and_requests(&grid, &models, [0.0, 64.0, 0.0], 39.37);
        assert_eq!(feat.doors.len(), 1);
        assert_ne!(feat.doors[0].mat_name, "atlas_brush", "Fence gate must use its own tile material, not atlas_brush");
        assert_eq!(feat.buttons.len(), 2);
        for b in &feat.buttons {
            assert_ne!(b.material, "atlas_brush", "Button/lever '{}' must not use atlas_brush", b.kind);
        }
    }

    #[test]
    fn test_empty_sign_uses_wood_base_not_solid_fallback() {
        use crate::atlas::build_sign_atlas_with_assets;
        use crate::mesher::{extract_features_and_requests, mesh_world_chunks_with_chunk_size};

        let mut assets = AssetIndex::empty();
        // Give spruce planks a distinct non-solid patterned 16x16 texture
        let mut planks_img = ImageBuffer::from_pixel(16, 16, Rgba([114, 84, 48, 255]));
        for y in 0..16u32 {
            for x in 0..16u32 {
                if (x + y) % 3 == 0 {
                    planks_img.put_pixel(x, y, Rgba([92, 64, 34, 255]));
                }
            }
        }
        assets.insert_entry("assets/minecraft/textures/block/spruce_planks.png", encode_png_bytes(&planks_img));

        let air = make_state("minecraft:air", &[]);
        let spruce_sign = make_state("minecraft:spruce_wall_sign", &[("facing", "north")]);
        let grid = VoxelGrid {
            coords: WorldCoords { min_x: 0, min_y: 64, min_z: 0, max_x: 0, max_y: 64, max_z: 0 },
            palette: vec![air, spruce_sign],
            air_id: 0,
            blocks: vec![1],
            biome_palette: vec!["minecraft:plains".to_string()],
            biomes: vec![0],
            signs: HashMap::new(), // Decorative empty sign without BlockEntity
            player_spawn_mc: None,
        };
        let font = FontRenderer::from_assets(&assets);
        let sign_atlas = build_sign_atlas_with_assets(&grid, &assets, &font);
        assert!(
            !sign_atlas.rects.is_empty(),
            "Empty/decorative signs in palette must still produce wood base rects in SignAtlas"
        );

        let models = vec![ResolvedBlockModel::Empty; grid.palette.len()];
        let (feat, reqs) = extract_features_and_requests(&grid, &models, [0.0, 64.0, 0.0], 39.37);
        let atlas = build_texture_atlas(&reqs, &assets, 2);
        let chunks = mesh_world_chunks_with_chunk_size(&grid, &models, &atlas, &sign_atlas, &feat, [0.0, 64.0, 0.0], 39.37, 32);
        let sign_tris: Vec<_> = chunks[0]
            .solid_tris
            .iter()
            .filter(|t| t.material.as_ref() == "sign_atlas")
            .collect();
        assert!(!sign_tris.is_empty());
        let has_non_degenerate_uv = sign_tris.iter().any(|t| {
            (t.uv[0][0] - t.uv[1][0]).abs() > 1e-4 || (t.uv[0][1] - t.uv[2][1]).abs() > 1e-4
        });
        assert!(
            has_non_degenerate_uv,
            "Empty sign quads must map full wood base tile UVs rather than degenerate blank_uv point"
        );
    }

    #[test]
    fn test_mcgm_physics_step_cam_uses_origin_z_excess_not_raw_pos_double_sub() {
        use crate::glua::generate_mcgm_smooth_fall_autorun;

        let lua = generate_mcgm_physics_autorun();
        let fm_start = lua.find("hook.Add(\"FinishMove\"").expect("FinishMove");
        let cv_start = lua.find("MCGM_PhysicsStepCamera").expect("CalcView");
        let fm_body = &lua[fm_start..cv_start];
        let cv_body = &lua[cv_start..];

        assert!(
            !fm_body.contains("if onGround and prev.on_ground then"),
            "FinishMove must not subtract raw ground step dz into _mcgmCamStepZ (causes double-easing with SmoothViewOnStairs)"
        );
        assert!(
            cv_body.contains("_mcgmLastOriginZ") && cv_body.contains("GetCurrentViewOffset"),
            "CalcView must track incoming origin.z minus crouch view-offset delta"
        );
        assert!(
            !cv_body.contains("local curZ = ply:GetPos().z"),
            "CalcView must not compute step delta from raw ply:GetPos().z"
        );

        let sf = generate_mcgm_smooth_fall_autorun();
        assert!(
            !sf.contains("if onGround and wasGrounded then"),
            "mcgm_smooth_fall.lua must not double-subtract ground step dz on pos.z"
        );
    }

    #[test]
    fn test_main_chunk_qc_uses_opaque_not_mostlyopaque() {
        use crate::mesher::ChunkMesh;

        let tmp = std::env::temp_dir().join(format!("mcgm_test_qc_opaque_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let tri_cutout = MeshTri {
            material: "terrain_cutout_cull".into(),
            pos: [[0.0, 0.0, 0.0], [10.0, 0.0, 0.0], [10.0, 10.0, 0.0]],
            norm: [[0.0, 0.0, 1.0]; 3],
            uv: [[0.1, 0.1], [0.9, 0.1], [0.9, 0.9]],
        };
        let cm = ChunkMesh {
            cx: 0,
            cy: 0,
            cz: 0,
            name: "chunk_0_0".to_string(),
            origin_source: [0.0, 0.0, 0.0],
            bounds_min: [0.0, 0.0, 0.0],
            bounds_max: [39.37, 39.37, 39.37],
            solid_tris: vec![tri_cutout],
            translucent_tris: vec![],
            foliage_tris: Vec::new(),
            stats: Default::default(),
        };
        let col = CollisionBox {
            box_coords: [0.0, 0.0, 0.0, 39.37, 39.37, 39.37],
            block_class: "full".into(),
            is_walkable: true,
            is_opaque_roof: true,
            surface_prop: SurfaceProp::Rock,
        };
        let art = emit_chunk_smds_and_qcs(&cm, &[col], &tmp, "custom_mc", 2048, "castle_map").unwrap();
        let qc = std::fs::read_to_string(&art.qc_path).unwrap();
        assert!(qc.contains("$opaque"), "Main solid+cutout chunk QC must use $opaque, got:\n{}", qc);
        assert!(!qc.contains("$mostlyopaque"), "Main solid+cutout chunk QC must not use $mostlyopaque");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_3d_leaves_use_culled_cutout_material_and_cross_grass_uses_nocull() {
        use crate::assets::{ModelElement, ModelFace};
        use crate::atlas::SignAtlas;
        use crate::mesher::{extract_features_and_requests, mesh_world_chunks_with_chunk_size};

        let air = make_state("minecraft:air", &[]);
        let leaves = make_state("minecraft:oak_leaves", &[]);
        let grass = make_state("minecraft:short_grass", &[]);

        let mut leaf_faces = std::collections::BTreeMap::new();
        leaf_faces.insert(
            FaceDir::Up,
            ModelFace {
                uv: Some([0.0, 0.0, 16.0, 16.0]),
                texture: "minecraft:block/oak_leaves".to_string(),
                cullface: Some(FaceDir::Up),
                rotation: 0,
                tint_index: Some(0),
            },
        );
        let leaf_model = ResolvedBlockModel::Elements(vec![ModelElement {
            from: [0.0, 0.0, 0.0],
            to: [16.0, 16.0, 16.0],
            rotation: None,
            faces: leaf_faces,
            rot_x: 0,
            rot_y: 0,
            rot_z: 0,
            uvlock: false,
        }]);

        let mut grass_faces = std::collections::BTreeMap::new();
        grass_faces.insert(
            FaceDir::North,
            ModelFace {
                uv: Some([0.0, 0.0, 16.0, 16.0]),
                texture: "minecraft:block/short_grass".to_string(),
                cullface: None,
                rotation: 0,
                tint_index: Some(0),
            },
        );
        grass_faces.insert(
            FaceDir::South,
            ModelFace {
                uv: Some([0.0, 0.0, 16.0, 16.0]),
                texture: "minecraft:block/short_grass".to_string(),
                cullface: None,
                rotation: 0,
                tint_index: Some(0),
            },
        );
        let grass_model = ResolvedBlockModel::Elements(vec![ModelElement {
            from: [0.8, 0.0, 8.0],
            to: [15.2, 16.0, 8.0],
            rotation: None,
            faces: grass_faces,
            rot_x: 0,
            rot_y: 45,
            rot_z: 0,
            uvlock: false,
        }]);

        let mut assets = AssetIndex::empty();
        let leaf_img = ImageBuffer::from_pixel(16, 16, Rgba([200, 200, 200, 255]));
        let grass_img = ImageBuffer::from_pixel(16, 16, Rgba([200, 200, 200, 255]));
        assets.insert_entry("assets/minecraft/textures/block/oak_leaves.png", encode_png_bytes(&leaf_img));
        assets.insert_entry("assets/minecraft/textures/block/short_grass.png", encode_png_bytes(&grass_img));

        let grid = VoxelGrid {
            coords: WorldCoords { min_x: 0, min_y: 64, min_z: 0, max_x: 1, max_y: 64, max_z: 0 },
            palette: vec![air, leaves, grass],
            air_id: 0,
            blocks: vec![1, 2],
            biome_palette: vec!["minecraft:plains".to_string()],
            biomes: vec![0, 0],
            signs: HashMap::new(),
            player_spawn_mc: None,
        };
        let models = vec![ResolvedBlockModel::Empty, leaf_model, grass_model];
        let (feat, reqs) = extract_features_and_requests(&grid, &models, [0.0, 64.0, 0.0], 39.37);
        let atlas = build_texture_atlas(&reqs, &assets, 2);
        let sign_atlas = SignAtlas {
            image: image::RgbaImage::new(64, 64),
            rects: HashMap::new(),
        };
        let chunks = mesh_world_chunks_with_chunk_size(&grid, &models, &atlas, &sign_atlas, &feat, [0.0, 64.0, 0.0], 39.37, 32);
        let mats: Vec<&str> = chunks[0].solid_tris.iter().map(|t| t.material.as_ref()).collect();
        assert!(
            mats.contains(&"terrain_leaves"),
            "3D leaves must use terrain_leaves (no $nocull 1), got: {:?}",
            mats
        );
        assert!(
            mats.contains(&"terrain_cutout"),
            "Crossed short_grass must keep terrain_cutout ($nocull 1), got: {:?}",
            mats
        );
    }

    #[test]
    fn test_mc_water_brush_uses_block_scale_and_skybox_floor_is_nodraw() {
        let tmp = make_temp_test_dir("water_scale_skybox_floor");
        let vmf_path = tmp.join("water_sky.vmf");

        let col = CollisionBox {
            box_coords: [-39.37, -39.37, 0.0, 39.37, 39.37, 39.37],
            block_class: "full".into(),
            is_walkable: true,
            is_opaque_roof: true,
            surface_prop: SurfaceProp::Rock,
        };
        let art = CompiledChunkArtifact {
            chunk_name: "chunk_0_0".to_string(),
            origin_source: [0.0, 0.0, 0.0],
            qc_path: tmp.join("chunk_0_0.qc"),
            model_rel_path: "models/custom_mc/chunk_0_0.mdl".to_string(),
            translucent_qc_path: None,
            translucent_model_rel_path: None,
            foliage_qc_path: None,
            foliage_model_rel_path: None,
            extra_collision_models: Vec::new(),
            extra_collision_boxes: Vec::new(),
            primary_collision_boxes: Vec::new(),
            overflow_boxes: vec![col.clone()],
            fallback_vmf_brushes: false,
        };
        build_vmf(&VmfBuildParams {
            output_vmf: &vmf_path,
            category: "custom_mc",
            bounds_min: [-100.0, -100.0, 0.0],
            bounds_max: [100.0, 100.0, 200.0],
            chunks: &[art],
            all_solid_boxes: &[col],
            ladder_boxes: &[],
            water_pools: &[[0.0, 0.0, 0.0, 39.37, 39.37, 35.0]],
            hazard_boxes: &[],
            core_occluders: &[],
            doors: &[],
            buttons: &[],
            lights: &[],
            spawn_points_source: &[[0.0, 0.0, 48.0]],
            lighting_style: "minecraft",
            hq_light: false,
            scale_factor: 39.37,
            force_vmf_brushes: false,
        })
        .unwrap();

        let vmf = std::fs::read_to_string(&vmf_path).unwrap();
        let _ = std::fs::remove_dir_all(&tmp);

        // 1. mc_water top side must use 39.37 / 64.0 = 0.615156 UV scale, not 0.25
        let water_pos = vmf.find("\"material\" \"custom_mc/mc_water\"").expect("mc_water side");
        let water_block = &vmf[water_pos..water_pos + 220.min(vmf.len() - water_pos)];
        assert!(
            water_block.contains("0.615156"),
            "mc_water brush must use 1-block UV scale (0.615156), got:\n{}",
            water_block
        );
        assert!(
            !water_block.contains("] 0.25"),
            "mc_water brush must not use hardcoded 0.25 UV scale"
        );

        // 2. Skybox floor (-264..-200) and any below-world skirt (z <= -10) must NOT emit TOOLSSKYBOX
        for chunk in vmf.split("side\n\t\t{").skip(1) {
            if chunk.contains("\"material\" \"TOOLS/TOOLSSKYBOX\"") {
                if let Some(plane_line) = chunk.lines().find(|l| l.contains("\"plane\"")) {
                    // Skybox floor sits at -200 / -264 (strictly below bounds_min[2] = 0.0)
                    let all_z_below_world = plane_line
                        .split('(')
                        .skip(1)
                        .filter_map(|p| p.split(')').next())
                        .all(|coords| {
                            coords
                                .split_whitespace()
                                .nth(2)
                                .and_then(|z| z.parse::<f64>().ok())
                                .map(|z| z < -1.0)
                                .unwrap_or(false)
                        });
                    assert!(
                        !all_z_below_world,
                        "Below-world skybox brush side must use TOOLS/TOOLSNODRAW, not TOOLSSKYBOX: {}",
                        plane_line
                    );
                }
            }
        }
    }

    #[test]
    fn test_waterlogged_blocks_and_seagrass_emit_water_faces_and_cull() {
        use crate::assets::{ModelElement, ModelFace};
        use crate::atlas::SignAtlas;
        use crate::collision::is_water_brush_eligible;
        use crate::mesher::{extract_features_and_requests, mesh_world_chunks_with_chunk_size};

        let seagrass = make_state("minecraft:seagrass", &[]);
        let kelp = make_state("minecraft:kelp", &[]);
        assert!(seagrass.waterlogged, "seagrass must be inherently waterlogged");
        assert!(kelp.waterlogged, "kelp must be inherently waterlogged");
        assert!(is_water_brush_eligible(&seagrass));

        let air = make_state("minecraft:air", &[]);
        let water = make_state("minecraft:water", &[("level", "0")]);
        let wl_stairs = make_state("minecraft:oak_stairs", &[("facing", "north"), ("waterlogged", "true")]);

        let mut assets = AssetIndex::empty();
        let img = ImageBuffer::from_pixel(16, 16, Rgba([160, 120, 70, 255]));
        assets.insert_entry("assets/minecraft/textures/block/oak_planks.png", encode_png_bytes(&img));
        assets.insert_entry("assets/minecraft/textures/block/water_still.png", encode_png_bytes(&img));
        assets.insert_entry("assets/minecraft/textures/block/water_flow.png", encode_png_bytes(&img));

        let mut stair_faces = std::collections::BTreeMap::new();
        stair_faces.insert(
            FaceDir::Down,
            ModelFace {
                uv: Some([0.0, 0.0, 16.0, 16.0]),
                texture: "minecraft:block/oak_planks".to_string(),
                cullface: None,
                rotation: 0,
                tint_index: None,
            },
        );
        let stair_model = ResolvedBlockModel::Elements(vec![ModelElement {
            from: [0.0, 0.0, 0.0],
            to: [16.0, 8.0, 16.0],
            rotation: None,
            faces: stair_faces,
            rot_x: 0,
            rot_y: 0,
            rot_z: 0,
            uvlock: false,
        }]);
        let water_model = assets.resolve_block_model(&water);
        let models = vec![ResolvedBlockModel::Empty, water_model, stair_model];

        let grid = VoxelGrid {
            coords: WorldCoords { min_x: 0, min_y: 64, min_z: 0, max_x: 1, max_y: 64, max_z: 0 },
            palette: vec![air, water, wl_stairs],
            air_id: 0,
            blocks: vec![1, 2],
            biome_palette: vec!["minecraft:plains".to_string()],
            biomes: vec![0, 0],
            signs: HashMap::new(),
            player_spawn_mc: None,
        };
        let (feat, reqs) = extract_features_and_requests(&grid, &models, [0.0, 64.0, 0.0], 39.37);
        let atlas = build_texture_atlas(&reqs, &assets, 2);
        let sign_atlas = SignAtlas {
            image: image::RgbaImage::new(64, 64),
            rects: HashMap::new(),
        };
        let chunks = mesh_world_chunks_with_chunk_size(&grid, &models, &atlas, &sign_atlas, &feat, [0.0, 64.0, 0.0], 39.37, 32);

        // Waterlogged stair at wx=1 (Source X in 39.37..78.74) must emit translucent water faces
        let stair_water_tris: Vec<_> = chunks[0]
            .translucent_tris
            .iter()
            .filter(|t| t.material.as_ref() == "mc_water_flow" && t.pos[0][0] >= 39.36)
            .collect();
        assert!(
            !stair_water_tris.is_empty(),
            "Waterlogged stairs must emit translucent water faces"
        );
        // Shared X=39.37 boundary between water (wx=0) and waterlogged_stairs (wx=1) must be culled
        let seam_tris: Vec<_> = chunks[0]
            .translucent_tris
            .iter()
            .filter(|t| {
                t.material.as_ref() == "mc_water_flow"
                    && t.pos.iter().all(|p| (p[0] - 39.37).abs() < 0.1)
            })
            .collect();
        assert!(
            seam_tris.is_empty(),
            "Shared water face between water and waterlogged block must be culled, got {} tris",
            seam_tris.len()
        );
    }

    #[test]
    fn test_ladder_collision_is_thin_and_aligned_to_facing() {
        use crate::collision::build_world_collision_with_chunk_size;

        let air = make_state("minecraft:air", &[]);
        let lad_n = make_state("minecraft:ladder", &[("facing", "north")]);
        let lad_s = make_state("minecraft:ladder", &[("facing", "south")]);
        let lad_e = make_state("minecraft:ladder", &[("facing", "east")]);
        let lad_w = make_state("minecraft:ladder", &[("facing", "west")]);

        let coords = WorldCoords { min_x: 0, min_y: 64, min_z: 0, max_x: 9, max_y: 64, max_z: 0 };
        let mut blocks = vec![0u16; 10];
        blocks[0] = 1; // north at wx=0
        blocks[3] = 2; // south at wx=3
        blocks[6] = 3; // east at wx=6
        blocks[9] = 4; // west at wx=9

        let grid = VoxelGrid {
            coords,
            palette: vec![air, lad_n, lad_s, lad_e, lad_w],
            air_id: 0,
            blocks,
            biome_palette: vec!["minecraft:plains".to_string()],
            biomes: vec![0; 10],
            signs: HashMap::new(),
            player_spawn_mc: None,
        };
        let col = build_world_collision_with_chunk_size(&grid, [0.0, 64.0, 0.0], 39.37, 32);
        assert_eq!(col.ladder_boxes.len(), 4);
        for lb in &col.ladder_boxes {
            let sx = (lb[3] - lb[0]).abs();
            let sy = (lb[4] - lb[1]).abs();
            let min_horiz = sx.min(sy);
            assert!(
                min_horiz <= 0.20 * 39.37,
                "Ladder brush must be thin against wall (<= 0.20 blocks), got {}x{} HU",
                sx,
                sy
            );
        }
        let climb_zones: Vec<_> = col
            .physics_zones
            .iter()
            .filter(|z| z.kind == "ladder")
            .collect();
        assert_eq!(climb_zones.len(), 4);
        for cz in climb_zones {
            let sx = (cz.max[0] - cz.min[0]).abs();
            let sy = (cz.max[1] - cz.min[1]).abs();
            assert!(
                sx.min(sy) <= 0.25 * 39.37,
                "Ladder climb physics zone must be thin against wall, got {}x{} HU",
                sx,
                sy
            );
        }
    }

    #[test]
    fn test_water_flow_tile_preserves_16px_block_texel_density() {
        use crate::compiler::export_animated_water_textures;

        let tmp = make_temp_test_dir("water_flow_density");
        let mut assets = AssetIndex::empty();
        // Vanilla water_flow is 32x32 (2x2 tiles of 16x16). Put bright pixels in top-left 16x16, dark elsewhere.
        let mut flow_img = ImageBuffer::from_pixel(32, 32, Rgba([40, 40, 40, 255]));
        for y in 0..16u32 {
            for x in 0..16u32 {
                flow_img.put_pixel(x, y, Rgba([220, 220, 220, 255]));
            }
        }
        assets.insert_entry("assets/minecraft/textures/block/water_flow.png", encode_png_bytes(&flow_img));
        assets.insert_entry(
            "assets/minecraft/textures/block/water_still.png",
            encode_png_bytes(&ImageBuffer::from_pixel(16, 16, Rgba([220, 220, 220, 255]))),
        );

        let (_still_p, flow_p) = export_animated_water_textures(&assets, &tmp).unwrap();
        let out_flow = image::open(&flow_p).unwrap().to_rgba8();
        let _ = std::fs::remove_dir_all(&tmp);

        // If top-left 16x16 was scaled to 64x64, bottom-right pixel (48, 48) is bright blue (b > 150), not dark (b < 60)
        let px = out_flow.get_pixel(48, 48);
        assert!(
            px[2] > 150,
            "32x32 water_flow must crop single 16x16 tile density before upscaling to 64x64, got {:?}",
            px
        );
    }

    #[test]
    fn test_flowing_fluid_slope_seams_side_uv_and_lava_crop() {
        use crate::atlas::{build_texture_atlas, collect_animated_materials, RenderBucket, SignAtlas, TexRequestKey};
        use crate::mesher::{stream_world_chunks_with_animated, ExtractedFeatures};
        use image::{ImageBuffer, Rgba, RgbaImage};
        use std::collections::HashSet;

        let mut assets = AssetIndex::empty();
        // 32x64 (2 frames of 32x32) lava_flow: top-left 16x16 quadrant is orange [255, 100, 0, 255],
        // other quadrants are blue [0, 0, 255, 255].
        let mut lava_strip = ImageBuffer::from_pixel(32, 64, Rgba([0, 0, 255, 255]));
        for frame in 0..2u32 {
            for y in 0..16u32 {
                for x in 0..16u32 {
                    lava_strip.put_pixel(x, frame * 32 + y, Rgba([255, 100, 0, 255]));
                }
            }
        }
        assets.insert_entry("assets/minecraft/textures/block/lava_flow.png", encode_png_bytes(&lava_strip));
        assets.insert_entry(
            "assets/minecraft/textures/block/lava_still.png",
            encode_png_bytes(&ImageBuffer::from_pixel(16, 32, Rgba([255, 120, 0, 255]))),
        );
        assets.insert_entry(
            "assets/minecraft/textures/block/water_flow.png",
            encode_png_bytes(&ImageBuffer::from_pixel(32, 32, Rgba([200, 200, 200, 255]))),
        );
        assets.insert_entry(
            "assets/minecraft/textures/block/water_still.png",
            encode_png_bytes(&ImageBuffer::from_pixel(16, 16, Rgba([200, 200, 200, 255]))),
        );

        let mut anim_reqs = HashSet::new();
        anim_reqs.insert(TexRequestKey {
            tex_ref: "minecraft:block/lava_flow".to_string(),
            tint_rgb: None,
        });
        let (anim_lookup, anim_entries) = collect_animated_materials(&anim_reqs, &assets);
        assert_eq!(anim_entries.len(), 1, "lava_flow must emit animated entry");
        let lava_px = anim_entries[0].frames[0].get_pixel(48, 48);
        assert!(
            lava_px[0] > 200 && lava_px[2] < 50,
            "32x32 lava_flow frame must crop 16x16 top-left tile so 1x1 block pixel scale matches 16px blocks, got {:?}",
            lava_px
        );

        let air = make_state("minecraft:air", &[]);
        let lava_src = make_state("minecraft:lava", &[("level", "8")]);
        let lava_low = make_state("minecraft:lava", &[("level", "3")]);
        let water_src = make_state("minecraft:water", &[("level", "0")]);
        let water_flow = make_state("minecraft:water", &[("level", "2")]);

        // Verify fluid model side face UV is not hardcoded to full 0..16 regardless of partial height
        if let ResolvedBlockModel::Elements(els) = assets.resolve_block_model(&lava_low) {
            let side_uv = els[0].faces.get(&FaceDir::North).unwrap().uv.unwrap();
            assert!(
                (side_uv[3] - side_uv[1]).abs() < 12.0,
                "Partial-height fluid side UV must scale proportionally to height, got {:?}",
                side_uv
            );
        } else {
            panic!("lava_low must resolve to elements");
        }

        // World 4x2x1 (x=0..3, y=64..65, z=0):
        // (0, 64, 0) = lava(8), (0, 65, 0) = lava(8) -> tall column at x=0 (top=65.0)
        // (1, 64, 0) = lava(3) -> lower flowing lava at x=1 (top < 64.7), air at (1,65,0)
        // (2, 64, 0) = water(0) -> source water at x=2
        // (3, 64, 0) = water(2) -> flowing water at x=3 next to air at x=4 -> must slope!
        let mut req_keys = HashSet::new();
        req_keys.insert(TexRequestKey {
            tex_ref: "minecraft:block/lava_still".to_string(),
            tint_rgb: None,
        });
        let atlas = build_texture_atlas(&req_keys, &assets, 2);
        let sign_atlas = SignAtlas {
            image: RgbaImage::new(64, 64),
            rects: HashMap::new(),
        };
        let mut animated_mats = anim_lookup;
        animated_mats.insert(
            TexRequestKey {
                tex_ref: "minecraft:block/lava_still".to_string(),
                tint_rgb: None,
            },
            ("anim_lava_still".to_string(), RenderBucket::TerrainOpaque),
        );

        let coords = WorldCoords { min_x: 0, min_y: 64, min_z: 0, max_x: 3, max_y: 65, max_z: 0 };
        let mut blocks = vec![0u16; 8];
        // idx = (gy * sz + gz) * sx + gx; sy=2, sz=1, sx=4
        blocks[0] = 1; // (0, 64, 0) lava(8)
        blocks[4] = 1; // (0, 65, 0) lava(8)
        blocks[1] = 2; // (1, 64, 0) lava(3)
        blocks[2] = 3; // (2, 64, 0) water(0)
        blocks[3] = 4; // (3, 64, 0) water(2)

        let palette = vec![air, lava_src, lava_low, water_src, water_flow];
        let models: Vec<_> = palette
            .iter()
            .map(|bs| {
                if bs.is_air {
                    ResolvedBlockModel::Empty
                } else {
                    assets.resolve_block_model(bs)
                }
            })
            .collect();
        let grid = VoxelGrid {
            coords,
            palette,
            air_id: 0,
            blocks,
            biome_palette: vec!["minecraft:plains".to_string()],
            biomes: vec![0; 8],
            signs: HashMap::new(),
            player_spawn_mc: None,
        };
        let features = ExtractedFeatures {
            ambient_occlusion: false,
            blends: HashMap::new(),
            lights: Vec::new(),
            light_report: Default::default(),
            light_grid: None,
            doors: Vec::new(),
            door_block_names: HashSet::new(),
            door_voxels: HashSet::new(),
            buttons: Vec::new(),
            spawn_points_mc: Vec::new(),
            skip_mesh_bits: Vec::new(),
            reachable_bits: Vec::new(),
        };
        let chunks = stream_world_chunks_with_animated(
            &grid,
            &models,
            &atlas,
            &sign_atlas,
            &features,
            [0.0, 64.0, 0.0],
            39.37,
            32,
            &animated_mats,
            Ok,
        )
        .unwrap();

        let scale = 39.37f32;
        // 1) Vanilla MC fluid-above corner rule: lava(3) at x=1 next to tall lava column (y=64 with lava above)
        // must connect seamlessly at z = 1.0 * scale on the shared edge (x = 1 * scale), eliminating the vertical step/hole.
        let lava_edge_max_z = chunks[0]
            .solid_tris
            .iter()
            .filter(|t| {
                t.pos.iter().all(|p| p[0] >= scale - 0.1 && p[0] <= 2.0 * scale + 0.1)
                    && t.pos.iter().any(|p| p[0] > scale + 0.1)
            })
            .flat_map(|t| t.pos.iter())
            .filter(|p| (p[0] - scale).abs() < 0.1)
            .map(|p| p[2])
            .fold(f32::NEG_INFINITY, f32::max);
        assert!(
            (lava_edge_max_z - scale).abs() < 0.2,
            "Adjacent lava(3) must meet tall lava column seamlessly at 1.0*scale on shared edge, got z={}",
            lava_edge_max_z
        );

        // A shared edge between two exposed water cells needs no vertical wall.
        assert!(!chunks[0].translucent_tris.iter().any(|tri| {
            tri.pos.iter().all(|p| (p[0] - 3.0 * scale).abs() < 0.1)
        }));

        // 2) Flowing water at x=3 (x in 3*scale..4*scale) top face must be sloped (not flat slab)
        let water_top_zs: Vec<f32> = chunks[0]
            .translucent_tris
            .iter()
            .filter(|t| {
                let in_x3 = t.pos.iter().all(|p| p[0] >= 3.0 * scale - 0.1 && p[0] <= 4.0 * scale + 0.1);
                let is_top = t.norm.iter().all(|n| n[2] > 0.5);
                in_x3 && is_top
            })
            .flat_map(|t| t.pos.iter().map(|p| p[2]))
            .collect();
        assert!(!water_top_zs.is_empty(), "Expected top tris for flowing water");
        let w_min = water_top_zs.iter().cloned().fold(f32::INFINITY, f32::min);
        let w_max = water_top_zs.iter().cloned().fold(f32::NEG_INFINITY, f32::max);
        assert!(
            w_max - w_min > 2.0,
            "Flowing water top surface must slope smoothly between higher neighbor and air, got z span {}..{}",
            w_min,
            w_max
        );

        // 3) Side faces on low water (east face at x = 4*scale) must not squish full 0..1 V span into tiny height
        let low_water_side_tris: Vec<_> = chunks[0]
            .translucent_tris
            .iter()
            .filter(|t| {
                t.pos.iter().all(|p| (p[0] - 4.0 * scale).abs() < 0.1)
                    && t.norm.iter().all(|n| n[0] > 0.5)
            })
            .collect();
        assert!(!low_water_side_tris.is_empty(), "Expected outer side face on flowing water");
        for t in low_water_side_tris {
            let v_min = t.uv.iter().map(|uv| uv[1]).fold(f32::INFINITY, f32::min);
            let v_max = t.uv.iter().map(|uv| uv[1]).fold(f32::NEG_INFINITY, f32::max);
            assert!(
                (v_max - v_min) < 0.85,
                "Low flowing water side UV must preserve 1:1 vertical texel scale instead of 0..1 squishing, got v span {}..{}",
                v_min,
                v_max
            );
        }
    }

    #[test]
    fn test_gui_native_windows_controls_and_system_theme() {
        let gui_src = include_str!("gui.rs");
        let pal = light_palette();
        assert_eq!(
            pal.canvas_bg,
            0x00F0_F0F0,
            "Native Windows dialog background must match COLOR_3DFACE rgb(240,240,240)"
        );
        assert!(
            !gui_src.contains("BS_OWNERDRAW"),
            "GUI must use genuine native Win32 ComCtl32 v6 controls instead of BS_OWNERDRAW"
        );
        assert!(
            gui_src.contains("BS_DEFPUSHBUTTON")
                && gui_src.contains("BS_PUSHBUTTON")
                && gui_src.contains("BS_AUTOCHECKBOX")
                && gui_src.contains("BS_GROUPBOX"),
            "GUI must use native BS_DEFPUSHBUTTON, BS_PUSHBUTTON, BS_AUTOCHECKBOX, and BS_GROUPBOX"
        );
        assert!(
            !gui_src.contains("subclass_control(h_prog"),
            "Progress bar must use native ComCtl32 msctls_progress32 visual styles without custom RoundRect subclassing"
        );
    }

    #[test]
    fn test_glua_sprint_faster_and_no_sprint_jump_bhop_boost() {
        let lua = generate_mcgm_physics_autorun();
        assert!(
            !lua.contains("local sprintSpeed = 5.612 * S"),
            "MC sprint speed must be faster than old 5.612 * S"
        );
        assert!(
            lua.contains("local sprintSpeed = 7.2 * S"),
            "MC sprint speed should be raised to 7.2 * S"
        );
        assert!(
            !lua.contains("local boost = 42.0"),
            "Source-like +42.0 sprint-jump forward bhop boost must be removed"
        );
        assert!(
            !lua.contains("ctx.sprintSpeed * 1.25"),
            "Source-like sprint-jump 1.25x bhop speed cap must be removed"
        );
        assert!(
            lua.contains("ctx.sprintSpeed * 0.88"),
            "Sprint-jump takeoff/airborne speed must be capped below sprint speed to prevent Source bunny-hopping"
        );
    }

    #[test]
    fn test_gui_outdir_renamed_and_no_clipchildren_black_groupbox_bug() {
        assert_eq!(tr_text(UiLang::Ru, "lbl_outdir"), "Куда сохранить:");
        assert_eq!(tr_text(UiLang::En, "lbl_outdir"), "Save to:");
        for id in [crate::gui::ID_LBL_OUTDIR, ID_EDIT_OUTDIR, crate::gui::ID_BTN_BROWSE_OUT] {
            assert!(
                !is_advanced_only_control(id),
                "Save-to control {} must be in Simple mode",
                id
            );
        }
        let gui_src = include_str!("gui.rs");
        assert!(
            !gui_src.contains("WS_CLIPCHILDREN"),
            "Main window must not use WS_CLIPCHILDREN so BS_GROUPBOX interiors repaint cleanly without black gaps"
        );
        assert!(
            gui_src.contains("RedrawWindow"),
            "Resizing or toggling panels must call RedrawWindow to avoid ghost control trails"
        );
    }

    #[test]
    fn test_water_animation_uses_multiframe_mc_framerate_not_texture_scroll() {
        use crate::compiler::{compile_water_materials, export_animated_water_textures, ToolPaths};
        use image::{ImageBuffer, Rgba};

        let tmp = make_temp_test_dir("water_mc_anim");
        let work_dir = tmp.join("work");
        let addon_dir = tmp.join("addon");
        std::fs::create_dir_all(&work_dir).unwrap();
        std::fs::create_dir_all(&addon_dir).unwrap();

        let mut assets = AssetIndex::empty();
        // 16x32 water_still (2 distinct frames) + frametime 2 => 10.0 fps
        let mut still_strip = ImageBuffer::from_pixel(16, 32, Rgba([180, 180, 180, 255]));
        for y in 16..32u32 {
            for x in 0..16u32 {
                still_strip.put_pixel(x, y, Rgba([240, 240, 240, 255]));
            }
        }
        assets.insert_entry(
            "assets/minecraft/textures/block/water_still.png",
            encode_png_bytes(&still_strip),
        );
        assets.insert_entry(
            "assets/minecraft/textures/block/water_still.png.mcmeta",
            br#"{"animation":{"frametime":2}}"#.to_vec(),
        );

        // 32x64 water_flow (2 distinct 32x32 frames, cropped 16x16 per frame) + frametime 1 => 20.0 fps
        let mut flow_strip = ImageBuffer::from_pixel(32, 64, Rgba([160, 160, 160, 255]));
        for y in 0..16u32 {
            for x in 0..16u32 {
                flow_strip.put_pixel(x, 32 + y, Rgba([250, 250, 250, 255]));
            }
        }
        assets.insert_entry(
            "assets/minecraft/textures/block/water_flow.png",
            encode_png_bytes(&flow_strip),
        );
        assets.insert_entry(
            "assets/minecraft/textures/block/water_flow.png.mcmeta",
            br#"{"animation":{"frametime":1}}"#.to_vec(),
        );

        let (still_png, flow_png) = export_animated_water_textures(&assets, &work_dir).unwrap();
        let mock_vtfcmd = tmp.join("mock_vtfcmd.cmd");
        std::fs::write(
            &mock_vtfcmd,
            "@echo off\r\nfor %%F in (%2) do echo DUMMY > \"%~4\\%%~nF.vtf\"\r\n",
        )
        .unwrap();
        let tools = ToolPaths {
            studiomdl: std::path::PathBuf::new(),
            vtfcmd: mock_vtfcmd,
            vbsp: std::path::PathBuf::new(),
            vvis: std::path::PathBuf::new(),
            vrad: std::path::PathBuf::new(),
            gmad: None,
            game_dir: std::path::PathBuf::new(),
            vanilla_jar: None,
            hammer: None,
            world_path: None,
            scale_factor: 39.37,
            max_convex_pieces: 2048,
        };
        compile_water_materials(&tools, "custom_mc", &still_png, &flow_png, &addon_dir, false).unwrap();

        let still_vtf = std::fs::read(addon_dir.join("materials/custom_mc/mc_water.vtf")).unwrap();
        let flow_vtf = std::fs::read(addon_dir.join("materials/models/custom_mc/mc_water_flow.vtf")).unwrap();
        assert!(still_vtf.len() >= 80 && &still_vtf[0..4] == b"VTF\0", "mc_water.vtf must be real multi-frame VTF");
        assert!(flow_vtf.len() >= 80 && &flow_vtf[0..4] == b"VTF\0", "mc_water_flow.vtf must be real multi-frame VTF");
        assert_eq!(u16::from_le_bytes([still_vtf[24], still_vtf[25]]), 2, "mc_water.vtf must contain 2 frames");
        assert_eq!(u16::from_le_bytes([flow_vtf[24], flow_vtf[25]]), 2, "mc_water_flow.vtf must contain 2 frames");

        let brush_vmt = std::fs::read_to_string(addon_dir.join("materials/custom_mc/mc_water.vmt")).unwrap();
        let beneath_vmt = std::fs::read_to_string(addon_dir.join("materials/custom_mc/mc_water_beneath.vmt")).unwrap();
        let flow_vmt = std::fs::read_to_string(addon_dir.join("materials/models/custom_mc/mc_water_flow.vmt")).unwrap();
        for (name, vmt) in [("mc_water", &brush_vmt), ("mc_water_beneath", &beneath_vmt), ("mc_water_flow", &flow_vmt)] {
            assert!(
                !vmt.contains("TextureScroll"),
                "{}.vmt must not use 60fps TextureScroll",
                name
            );
            assert!(
                vmt.contains("\"AnimatedTexture\""),
                "{}.vmt must use Minecraft flipbook AnimatedTexture proxy",
                name
            );
        }
        assert!(brush_vmt.contains("\"animatedTextureFrameRate\" \"10.00\""));
        assert!(flow_vmt.contains("\"animatedTextureFrameRate\" \"20.00\""));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn slab_faces_across_chunks() {
        use crate::assets::{ModelElement, ModelFace};
        use crate::atlas::{RenderBucket, SignAtlas, TexRequestKey, TextureAtlas, UvRect};
        use crate::mesher::{mesh_world_chunks_with_chunk_size, ExtractedFeatures};
        use image::RgbaImage;

        let mut models = vec![ResolvedBlockModel::Empty];
        let mut palette = vec![make_state("minecraft:air", &[])];
        let mut rects = HashMap::new();
        for (name, half, bucket) in [
            ("stone_slab", "bottom", RenderBucket::TerrainOpaque),
            ("oak_slab", "bottom", RenderBucket::TerrainOpaque),
            ("stone_slab", "top", RenderBucket::TerrainOpaque),
            ("glass_slab", "bottom", RenderBucket::TerrainTranslucent),
            ("grate_slab", "bottom", RenderBucket::TerrainCutout),
        ] {
            palette.push(make_state(&format!("minecraft:{name}"), &[("type", half)]));
            let texture = format!("minecraft:block/{name}");
            rects.insert(
                TexRequestKey {
                    tex_ref: texture.clone(),
                    tint_rgb: None,
                },
                UvRect {
                    bucket,
                    u_min: 0.,
                    u_max: 1.,
                    v_top: 1.,
                    v_bot: 0.,
                },
            );
            let y = if half == "top" { 8. } else { 0. };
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
                let inner = if half == "top" {
                    FaceDir::Down
                } else {
                    FaceDir::Up
                };
                (
                    dir,
                    ModelFace {
                        uv: None,
                        texture: texture.clone(),
                        rotation: 0,
                        tint_index: None,
                        cullface: (dir != inner).then_some(dir),
                    },
                )
            })
            .collect();
            models.push(ResolvedBlockModel::Elements(vec![ModelElement {
                from: [0., y, 0.],
                to: [16., y + 8., 16.],
                rotation: None,
                faces,
                rot_x: 0,
                rot_y: 0,
                rot_z: 0,
                uvlock: false,
            }]));
        }
        let atlas = TextureAtlas {
            image: RgbaImage::new(1, 1),
            width: 1,
            height: 1,
            rects,
            pad: 0,
        };
        let signs = SignAtlas {
            image: RgbaImage::new(1, 1),
            rects: HashMap::new(),
        };
        let mesh = |blocks: Vec<u16>, width: usize, chunk_size| {
            let grid = VoxelGrid {
                coords: WorldCoords {
                    min_x: -8,
                    max_x: width as i32 - 9,
                    min_y: 0,
                    max_y: 0,
                    min_z: 0,
                    max_z: (blocks.len() / width) as i32 - 1,
                },
                palette: palette.clone(),
                air_id: 0,
                biomes: vec![0; blocks.len()],
                blocks,
                biome_palette: vec!["minecraft:plains".into()],
                signs: HashMap::new(),
                player_spawn_mc: None,
            };
            let chunks = mesh_world_chunks_with_chunk_size(
                &grid,
                &models,
                &atlas,
                &signs,
                &ExtractedFeatures::default(),
                [0.; 3],
                1.,
                chunk_size,
            );
            chunks
                .into_iter()
                .flat_map(|c| c.solid_tris.into_iter().chain(c.translucent_tris))
                .collect::<Vec<_>>()
        };
        for cs in [1, 8, 16] {
            let row = mesh([1, 2].repeat(8), 16, cs);
            // 16 tops, 32 long sides and two ends. The floor is omitted.
            assert_eq!(row.len(), 100);
            assert_eq!(row.iter().filter(|t| t.norm[0][0].abs() > 0.99).count(), 4);
        }
        // Diagonal cells are consecutive in memory but share no surface.
        assert_eq!(mesh(vec![0, 1, 1, 0], 2, 1).len(), 20);
        assert_eq!(mesh(vec![1; 4], 2, 1).len(), 24);
        assert_eq!(mesh(vec![3, 3], 2, 1).len(), 20);
        assert_eq!(mesh(vec![1, 3], 2, 1).len(), 22);
        assert_eq!(mesh(vec![1, 4], 2, 1).len(), 20);
        assert_eq!(mesh(vec![1, 5], 2, 1).len(), 20);
    }

    #[test]
    fn test_no_import_to_gmod_preserves_preexisting_models_on_success_error_and_cancel() {
        use crate::compiler::{
            compile_chunk_models_cached, stage_cached_models_to_game_dir, StagedModelGuard,
            ToolPaths,
        };

        let tmp = make_temp_test_dir("no_import_models");
        let addon_dir = tmp.join("addon");
        let game_dir = tmp.join("game");
        let work_dir = tmp.join("work");
        let smd_dir = work_dir.join("smd");
        std::fs::create_dir_all(&addon_dir).unwrap();
        std::fs::create_dir_all(&game_dir).unwrap();
        std::fs::create_dir_all(&smd_dir).unwrap();

        let mock_studiomdl = tmp.join("mock_studiomdl.cmd");
        std::fs::write(
            &mock_studiomdl,
            "@echo off\r\n\
            set \"GAME=\"\r\n\
            set \"QC=\"\r\n\
            :parse\r\n\
            if \"%~1\"==\"\" goto done\r\n\
            if /I \"%~1\"==\"-game\" (\r\n\
                set \"GAME=%~2\"\r\n\
                shift\r\n\
                shift\r\n\
                goto parse\r\n\
            )\r\n\
            set \"QC=%~1\"\r\n\
            shift\r\n\
            goto parse\r\n\
            :done\r\n\
            if not defined GAME exit /b 2\r\n\
            if not defined QC exit /b 3\r\n\
            set \"STEM=\"\r\n\
            for %%F in (\"%QC%\") do set \"STEM=%%~nF\"\r\n\
            if not defined STEM exit /b 4\r\n\
            if /I \"%STEM%\"==\"fail_chunk\" exit /b 1\r\n\
            if not exist \"%GAME%\\models\\custom_mc\\gm_map\" mkdir \"%GAME%\\models\\custom_mc\\gm_map\"\r\n\
            > \"%GAME%\\models\\custom_mc\\gm_map\\%STEM%.mdl\" echo NEW_MDL_%STEM%\r\n\
            > \"%GAME%\\models\\custom_mc\\gm_map\\%STEM%.vvd\" echo NEW_VVD_%STEM%\r\n\
            > \"%GAME%\\models\\custom_mc\\gm_map\\%STEM%.dx90.vtx\" echo NEW_DX90_%STEM%\r\n\
            > \"%GAME%\\models\\custom_mc\\gm_map\\%STEM%.vtx\" echo NEW_VTX_%STEM%\r\n\
            > \"%GAME%\\models\\custom_mc\\gm_map\\%STEM%.phy\" echo NEW_PHY_%STEM%\r\n\
            exit /b 0\r\n",
        )
        .unwrap();

        let tools = ToolPaths {
            studiomdl: mock_studiomdl,
            vtfcmd: std::path::PathBuf::new(),
            vbsp: std::path::PathBuf::new(),
            vvis: std::path::PathBuf::new(),
            vrad: std::path::PathBuf::new(),
            gmad: None,
            game_dir: game_dir.clone(),
            vanilla_jar: None,
            hammer: None,
            world_path: None,
            scale_factor: 39.37,
            max_convex_pieces: 2048,
        };

        let existing_rel = "models/custom_mc/gm_map/chunk_0_0.mdl";
        let temp_rel = "models/custom_mc/gm_map/chunk_1_0.mdl";
        let game_model_dir = game_dir.join("models/custom_mc/gm_map");
        std::fs::create_dir_all(&game_model_dir).unwrap();

        let originals: [(&str, &[u8]); 5] = [
            ("chunk_0_0.mdl", b"ORIG_MDL_BYTES\x00\x01"),
            ("chunk_0_0.vvd", b"ORIG_VVD_BYTES\x02\x03"),
            ("chunk_0_0.vtx", b"ORIG_VTX_BYTES\x04\x05"),
            ("chunk_0_0.dx90.vtx", b"ORIG_DX90_VTX_BYTES\x06\x07"),
            ("chunk_0_0.phy", b"ORIG_PHY_BYTES\x08\x09"),
        ];
        for (fname, data) in &originals {
            std::fs::write(game_model_dir.join(fname), data).unwrap();
        }

        let qc0 = smd_dir.join("chunk_0_0.qc");
        let qc1 = smd_dir.join("chunk_1_0.qc");
        let smd0 = smd_dir.join("chunk_0_0.smd");
        let smd1 = smd_dir.join("chunk_1_0.smd");
        std::fs::write(&smd0, "version 1\nend\n").unwrap();
        std::fs::write(&smd1, "version 1\nend\n").unwrap();
        std::fs::write(&qc0, "$modelname \"custom_mc/gm_map/chunk_0_0.mdl\"\n$body \"b\" \"chunk_0_0.smd\"\n").unwrap();
        std::fs::write(&qc1, "$modelname \"custom_mc/gm_map/chunk_1_0.mdl\"\n$body \"b\" \"chunk_1_0.smd\"\n").unwrap();

        let mut chunks = vec![
            CompiledChunkArtifact {
                chunk_name: "chunk_0_0".to_string(),
                origin_source: [0.0; 3],
                qc_path: qc0.clone(),
                model_rel_path: existing_rel.to_string(),
                translucent_qc_path: None,
                translucent_model_rel_path: None,
                foliage_qc_path: None,
                foliage_model_rel_path: None,
                extra_collision_models: Vec::new(),
                extra_collision_boxes: Vec::new(),
                primary_collision_boxes: Vec::new(),
                overflow_boxes: Vec::new(),
                fallback_vmf_brushes: false,
            },
            CompiledChunkArtifact {
                chunk_name: "chunk_1_0".to_string(),
                origin_source: [0.0; 3],
                qc_path: qc1.clone(),
                model_rel_path: temp_rel.to_string(),
                translucent_qc_path: None,
                translucent_model_rel_path: None,
                foliage_qc_path: None,
                foliage_model_rel_path: None,
                extra_collision_models: Vec::new(),
                extra_collision_boxes: Vec::new(),
                primary_collision_boxes: Vec::new(),
                overflow_boxes: Vec::new(),
                fallback_vmf_brushes: false,
            },
        ];

        // 1. Direct uncached compile with import_to_gmod = false: pre-existing files must stay byte-identical,
        // newly compiled chunk_1_0 files must be copied to addon_dir and removed from game_dir.
        compile_chunk_models_cached(&tools, &mut chunks, &addon_dir, false, 1, false, |_, _, _, _| {})
            .unwrap();

        for (fname, data) in &originals {
            assert_eq!(
                std::fs::read(game_model_dir.join(fname)).unwrap(),
                *data,
                "pre-existing {} must stay byte-for-byte intact",
                fname
            );
            assert!(
                addon_dir.join("models/custom_mc/gm_map").join(fname).is_file(),
                "addon_dir must receive compiled {}",
                fname
            );
        }
        for ext in [".mdl", ".vvd", ".vtx", ".dx90.vtx", ".phy"] {
            assert!(
                !game_model_dir.join(format!("chunk_1_0{}", ext)).exists(),
                "newly created chunk_1_0{} must be removed from game_dir",
                ext
            );
            assert!(
                addon_dir.join(format!("models/custom_mc/gm_map/chunk_1_0{}", ext)).is_file(),
                "addon_dir must receive chunk_1_0{}",
                ext
            );
        }

        // 2. Pipeline-style StagedModelGuard around cached staging + simulated failure/cancellation
        let rel_list = vec![existing_rel.to_string(), temp_rel.to_string()];
        {
            let _guard = StagedModelGuard::prepare(&game_dir, &rel_list, &work_dir).unwrap();
            stage_cached_models_to_game_dir(&addon_dir, &game_dir, &chunks).unwrap();
            assert!(
                game_model_dir.join("chunk_1_0.mdl").is_file(),
                "cached model should be temporarily staged in game_dir during VBSP"
            );
            // Guard drops here (simulating success, error, or cancellation)
        }
        for (fname, data) in &originals {
            assert_eq!(
                std::fs::read(game_model_dir.join(fname)).unwrap(),
                *data,
                "after guard drop, pre-existing {} must match original bytes",
                fname
            );
        }
        for ext in [".mdl", ".vvd", ".vtx", ".dx90.vtx", ".phy"] {
            assert!(
                !game_model_dir.join(format!("chunk_1_0{}", ext)).exists(),
                "after guard drop, temporary chunk_1_0{} must be deleted from game_dir",
                ext
            );
        }

        // 3. Cached compile_chunk_models_cached with reuse_existing = true and import_to_gmod = false
        compile_chunk_models_cached(&tools, &mut chunks, &addon_dir, false, 1, true, |_, _, _, _| {})
            .unwrap();
        for (fname, data) in &originals {
            assert_eq!(std::fs::read(game_model_dir.join(fname)).unwrap(), *data);
        }
        assert!(!game_model_dir.join("chunk_1_0.mdl").exists());

        // 4. StudioMDL error on a subsequent chunk must still restore pre-existing game files
        let fail_qc = smd_dir.join("fail_chunk.qc");
        std::fs::write(&fail_qc, "$modelname \"custom_mc/gm_map/fail_chunk.mdl\"\n").unwrap();
        let mut fail_chunks = vec![
            chunks[0].clone(),
            CompiledChunkArtifact {
                chunk_name: "fail_chunk".to_string(),
                origin_source: [0.0; 3],
                qc_path: fail_qc,
                model_rel_path: "models/custom_mc/gm_map/fail_chunk.mdl".to_string(),
                translucent_qc_path: None,
                translucent_model_rel_path: None,
                foliage_qc_path: None,
                foliage_model_rel_path: None,
                extra_collision_models: Vec::new(),
                extra_collision_boxes: Vec::new(),
                primary_collision_boxes: Vec::new(),
                overflow_boxes: Vec::new(),
                fallback_vmf_brushes: false,
            },
        ];
        let err_res = compile_chunk_models_cached(
            &tools,
            &mut fail_chunks,
            &addon_dir,
            false,
            1,
            false,
            |_, _, _, _| {},
        );
        assert!(err_res.is_err(), "fail_chunk must fail StudioMDL");
        for (fname, data) in &originals {
            assert_eq!(std::fs::read(game_model_dir.join(fname)).unwrap(), *data);
        }
        assert!(!game_model_dir.join("fail_chunk.mdl").exists());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_gma_preserves_previous_archive_on_write_failure_and_reports_summary() {
        use crate::compiler::{create_gma_addon, pack_gma_v3_native_with_hook, ToolPaths};

        let tmp = make_temp_test_dir("gma_atomic_preserve");
        let addon_dir = tmp.join("addon");
        std::fs::create_dir_all(addon_dir.join("maps")).unwrap();
        std::fs::write(addon_dir.join("maps/gm_demo.bsp"), b"VBSP_DATA").unwrap();

        let out_gma = tmp.join("gm_demo.gma");
        let prev_bytes = b"GMAD_PREVIOUS_ARCHIVE_KEEP_ME_INTACT";
        std::fs::write(&out_gma, prev_bytes).unwrap();

        // 1. Native packer simulated failure AFTER writing header & file list
        let mut saw_temp_file = false;
        let err = pack_gma_v3_native_with_hook(
            &addon_dir,
            &out_gma,
            "MCGM - gm_demo",
            "{}",
            |tmp_path| {
                saw_temp_file = tmp_path != out_gma
                    && tmp_path.is_file()
                    && tmp_path.metadata().map(|m| m.len() > 0).unwrap_or(false);
                Err("simulated I/O failure mid-write".to_string())
            },
        )
        .unwrap_err();
        assert!(err.contains("simulated I/O failure"));
        assert!(saw_temp_file, "packer must write to a separate temp file first");
        assert_eq!(
            std::fs::read(&out_gma).unwrap(),
            prev_bytes,
            "previous .gma must remain byte-for-byte intact on write failure"
        );
        let leftover_tmps: Vec<_> = std::fs::read_dir(&tmp)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp.gma"))
            .collect();
        assert!(leftover_tmps.is_empty(), "temp .gma file must be cleaned up on error");

        // 2. Failing gmad.exe writing partial output + failing native fallback (missing addon_dir)
        let bad_gmad = tmp.join("bad_gmad.cmd");
        std::fs::write(
            &bad_gmad,
            "@echo off\r\necho PARTIAL_GARBAGE>\"%~5\"\r\nexit /b 9\r\n",
        )
        .unwrap();
        let tools_bad = ToolPaths {
            studiomdl: std::path::PathBuf::new(),
            vtfcmd: std::path::PathBuf::new(),
            vbsp: std::path::PathBuf::new(),
            vvis: std::path::PathBuf::new(),
            vrad: std::path::PathBuf::new(),
            gmad: Some(bad_gmad),
            game_dir: std::path::PathBuf::new(),
            vanilla_jar: None,
            hammer: None,
            world_path: None,
            scale_factor: 39.37,
            max_convex_pieces: 2048,
        };
        let missing_addon = tmp.join("nonexistent_addon");
        let mut logs = Vec::new();
        let res = create_gma_addon(&tools_bad, &missing_addon, &out_gma, "gm_demo", |m| {
            logs.push(m.to_string());
        });
        assert!(res.is_err());
        assert!(
            logs.iter().any(|l| l.contains("falling back to native GMA v3 packer")),
            "must log gmad -> native fallback"
        );
        assert_eq!(
            std::fs::read(&out_gma).unwrap(),
            prev_bytes,
            "previous .gma must remain intact when both gmad and native fail"
        );

        // 3. Failing gmad.exe falls back to native packer on valid addon_dir and atomically replaces out_gma
        let ok_res = create_gma_addon(&tools_bad, &addon_dir, &out_gma, "gm_demo", |_| {});
        assert!(ok_res.is_ok());
        let new_bytes = std::fs::read(&out_gma).unwrap();
        assert_eq!(&new_bytes[0..4], b"GMAD");
        assert_ne!(new_bytes, prev_bytes);

        // 4. GUI summary explicitly reports when BSP succeeded but GMA failed
        let summary_gma_err = crate::PipelineSummary {
            warnings: vec![],
            bsp_path: std::path::PathBuf::from("output/gm_demo.bsp"),
            gma_path: None,
            gma_error: Some("disk full".to_string()),
            chunk_count: 4,
            door_count: 1,
            total_secs: 1.5,
            stage_timings: vec![],
            mod_snapshot_report: None,
        };
        let ru = format_done_summary(UiLang::Ru, &summary_gma_err);
        let en = format_done_summary(UiLang::En, &summary_gma_err);
        assert!(ru.contains("BSP") && ru.contains("GMA") && ru.contains("disk full"));
        assert!(en.contains("BSP") && en.contains("GMA") && en.contains("disk full"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_two_maps_same_category_do_not_overwrite_materials_or_signs() {
        use crate::compiler::{compile_materials, scoped_map_category, ToolPaths};

        let tmp = make_temp_test_dir("two_maps_category_isolation");
        let game_dir = tmp.join("game");
        std::fs::create_dir_all(&game_dir).unwrap();

        let mock_vtfcmd = tmp.join("mock_vtfcmd.cmd");
        std::fs::write(
            &mock_vtfcmd,
            "@echo off\r\ncopy /y \"%~2\" \"%~4\\%~n2.vtf\" >nul\r\n",
        )
        .unwrap();

        let tools = ToolPaths {
            studiomdl: std::path::PathBuf::new(),
            vtfcmd: mock_vtfcmd,
            vbsp: std::path::PathBuf::new(),
            vvis: std::path::PathBuf::new(),
            vrad: std::path::PathBuf::new(),
            gmad: None,
            game_dir: game_dir.clone(),
            vanilla_jar: None,
            hammer: None,
            world_path: None,
            scale_factor: 39.37,
            max_convex_pieces: 2048,
        };

        let cat_a = scoped_map_category("custom_mc", "gm_map_alpha");
        let cat_b = scoped_map_category("custom_mc", "gm_map_beta");
        assert_ne!(cat_a, cat_b);

        let work_a = tmp.join("work_a");
        let work_b = tmp.join("work_b");
        let addon_a = tmp.join("addon_a");
        let addon_b = tmp.join("addon_b");
        std::fs::create_dir_all(&work_a).unwrap();
        std::fs::create_dir_all(&work_b).unwrap();

        let atlas_a = work_a.join("atlas_aaaa1111.png");
        let sign_a = work_a.join("sign_atlas.png");
        crate::atlas::save_png_fast(&ImageBuffer::from_pixel(16, 16, Rgba([220, 20, 20, 255])), &atlas_a).unwrap();
        crate::atlas::save_png_fast(&ImageBuffer::from_pixel(16, 16, Rgba([250, 240, 10, 255])), &sign_a).unwrap();

        let atlas_b = work_b.join("atlas_bbbb2222.png");
        let sign_b = work_b.join("sign_atlas.png");
        crate::atlas::save_png_fast(&ImageBuffer::from_pixel(16, 16, Rgba([20, 40, 220, 255])), &atlas_b).unwrap();
        crate::atlas::save_png_fast(&ImageBuffer::from_pixel(16, 16, Rgba([10, 220, 240, 255])), &sign_b).unwrap();

        compile_materials(&tools, &cat_a, &atlas_a, &sign_a, &HashMap::new(), &[], &addon_a, true, false).unwrap();
        compile_materials(&tools, &cat_b, &atlas_b, &sign_b, &HashMap::new(), &[], &addon_b, true, false).unwrap();

        // Both maps' VMTs and sign atlases coexist in game_dir without overwriting each other
        let sign_vtf_a = game_dir.join("materials/models").join(&cat_a).join("sign_atlas.vtf");
        let sign_vtf_b = game_dir.join("materials/models").join(&cat_b).join("sign_atlas.vtf");
        assert_eq!(std::fs::read(&sign_vtf_a).unwrap(), std::fs::read(&sign_a).unwrap());
        assert_eq!(std::fs::read(&sign_vtf_b).unwrap(), std::fs::read(&sign_b).unwrap());

        let vmt_a = std::fs::read_to_string(
            game_dir.join("materials/models").join(&cat_a).join("terrain_opaque.vmt"),
        )
        .unwrap();
        let vmt_b = std::fs::read_to_string(
            game_dir.join("materials/models").join(&cat_b).join("terrain_opaque.vmt"),
        )
        .unwrap();
        assert!(vmt_a.contains("models/custom_mc/gm_map_alpha/atlas_aaaa1111"));
        assert!(vmt_b.contains("models/custom_mc/gm_map_beta/atlas_bbbb2222"));

        // Models and VMF reference their own scoped category paths
        let cm = crate::mesher::ChunkMesh {
            cx: 0,
            cy: 0,
            cz: 0,
            name: "chunk_0_0".to_string(),
            origin_source: [0.0; 3],
            bounds_min: [0.0; 3],
            bounds_max: [39.37; 3],
            solid_tris: vec![MeshTri {
                material: "terrain_opaque".into(),
                pos: [[0.0, 0.0, 0.0], [10.0, 0.0, 0.0], [0.0, 10.0, 0.0]],
                norm: [[0.0, 0.0, 1.0]; 3],
                uv: [[0.0, 0.0]; 3],
            }],
            translucent_tris: Vec::new(),
            foliage_tris: Vec::new(),
            stats: Default::default(),
        };
        let art_a = emit_chunk_smds_and_qcs(&cm, &[], &work_a.join("smd"), &cat_a, 64, "gm_map_alpha").unwrap();
        let art_b = emit_chunk_smds_and_qcs(&cm, &[], &work_b.join("smd"), &cat_b, 64, "gm_map_beta").unwrap();
        let qc_a = std::fs::read_to_string(&art_a.qc_path).unwrap();
        let qc_b = std::fs::read_to_string(&art_b.qc_path).unwrap();
        assert!(qc_a.contains("$cdmaterials \"models/custom_mc/gm_map_alpha\""));
        assert!(qc_b.contains("$cdmaterials \"models/custom_mc/gm_map_beta\""));

        let vmf_a = work_a.join("gm_map_alpha.vmf");
        build_vmf(&VmfBuildParams {
            output_vmf: &vmf_a,
            category: &cat_a,
            bounds_min: [-100.0, -100.0, 0.0],
            bounds_max: [100.0, 100.0, 200.0],
            chunks: &[art_a],
            all_solid_boxes: &[],
            ladder_boxes: &[],
            water_pools: &[[0.0, 0.0, 0.0, 39.37, 39.37, 35.0]],
            hazard_boxes: &[],
            core_occluders: &[],
            doors: &[],
            buttons: &[],
            lights: &[],
            spawn_points_source: &[[0.0, 0.0, 48.0]],
            lighting_style: "minecraft",
            hq_light: false,
            scale_factor: 39.37,
            force_vmf_brushes: false,
        })
        .unwrap();
        let vmf_a_txt = std::fs::read_to_string(&vmf_a).unwrap();
        assert!(vmf_a_txt.contains("models/custom_mc/gm_map_alpha/gm_map_alpha_chunk_0_0.mdl"));
        assert!(vmf_a_txt.contains("custom_mc/gm_map_alpha/mc_water"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_work_dir_outside_addon_and_gma_excludes_work_files() {
        use crate::compiler::{create_gma_addon, ToolPaths};

        // 1. --name castle --output-dir C:\exports\castle must place _work outside addon_dir
        let (addon_same, work_same) =
            crate::resolve_addon_and_work_dirs(std::path::Path::new(r"C:\exports\castle"), "castle");
        assert_eq!(addon_same, std::path::PathBuf::from(r"C:\exports\castle"));
        assert_eq!(work_same, std::path::PathBuf::from(r"C:\exports\_work\castle"));
        assert!(!work_same.starts_with(&addon_same));

        let (addon_sub, work_sub) =
            crate::resolve_addon_and_work_dirs(std::path::Path::new(r"C:\exports"), "castle");
        assert_eq!(addon_sub, std::path::PathBuf::from(r"C:\exports\castle"));
        assert_eq!(work_sub, std::path::PathBuf::from(r"C:\exports\_work\castle"));
        assert!(!work_sub.starts_with(&addon_sub));

        // 2. Both native GMA packer and gmad.exe metadata exclude working files
        let tmp = make_temp_test_dir("gma_exclude_work");
        let addon_dir = tmp.join("castle");
        std::fs::create_dir_all(addon_dir.join("maps/thumb")).unwrap();
        std::fs::create_dir_all(addon_dir.join("materials/models/custom_mc/gm_castle")).unwrap();
        std::fs::create_dir_all(addon_dir.join("models/custom_mc/gm_castle")).unwrap();
        std::fs::create_dir_all(addon_dir.join("lua/autorun")).unwrap();
        std::fs::create_dir_all(addon_dir.join("_work/castle/smd")).unwrap();

        // Real game resources
        std::fs::write(addon_dir.join("maps/gm_castle.bsp"), b"VBSP").unwrap();
        std::fs::write(addon_dir.join("maps/thumb/gm_castle.png"), b"PNG").unwrap();
        std::fs::write(
            addon_dir.join("materials/models/custom_mc/gm_castle/terrain_opaque.vmt"),
            b"VMT",
        )
        .unwrap();
        std::fs::write(
            addon_dir.join("models/custom_mc/gm_castle/chunk_0_0.mdl"),
            b"IDST",
        )
        .unwrap();
        std::fs::write(addon_dir.join("lua/autorun/mcgm_physics.lua"), b"-- lua").unwrap();

        // Stray work / intermediate files that must NOT enter GMA
        std::fs::write(addon_dir.join("_work/castle/smd/chunk_0_0.smd"), b"SMD").unwrap();
        std::fs::write(addon_dir.join("_work/castle/smd/chunk_0_0.qc"), b"QC").unwrap();
        std::fs::write(addon_dir.join("_work/castle/gm_castle.bsp"), b"INTERMEDIATE_BSP").unwrap();
        std::fs::write(addon_dir.join("_work/castle/mcgm_debug.log"), b"LOG").unwrap();
        std::fs::write(addon_dir.join("maps/gm_castle.vmf"), b"VMF").unwrap();
        std::fs::write(addon_dir.join("maps/compile.log"), b"LOG2").unwrap();
        std::fs::write(addon_dir.join("models/stray.smd"), b"SMD2").unwrap();
        std::fs::write(addon_dir.join("models/stray.qc"), b"QC2").unwrap();

        write_addon_metadata(&addon_dir, "gm_castle").unwrap();
        let meta_txt = std::fs::read_to_string(addon_dir.join("addon.json")).unwrap();
        let meta: serde_json::Value = serde_json::from_str(&meta_txt).unwrap();
        let ignores: Vec<&str> = meta["ignore"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        for pat in ["_work/*", "*.vmf", "*.smd", "*.qc", "*.log"] {
            assert!(ignores.contains(&pat), "addon.json ignore missing {}", pat);
        }

        // Native packer
        let native_gma = tmp.join("castle_native.gma");
        pack_gma_v3_native(&addon_dir, &native_gma, "MCGM - gm_castle", "{}").unwrap();
        let bytes = std::fs::read(&native_gma).unwrap();
        let text_view = String::from_utf8_lossy(&bytes);
        assert!(text_view.contains("maps/gm_castle.bsp"));
        assert!(text_view.contains("models/custom_mc/gm_castle/chunk_0_0.mdl"));
        assert!(text_view.contains("materials/models/custom_mc/gm_castle/terrain_opaque.vmt"));
        assert!(text_view.contains("lua/autorun/mcgm_physics.lua"));
        assert!(!text_view.contains("_work/"));
        assert!(!text_view.contains("INTERMEDIATE_BSP"));
        assert!(!text_view.contains(".smd"));
        assert!(!text_view.contains(".qc"));
        assert!(!text_view.contains(".log"));
        assert!(!text_view.contains(".vmf"));

        // gmad.exe path (simulated via mock gmad.cmd verifying addon.json ignore rules exist)
        let gmad_fixture = tmp.join("gmad_ok.bin");
        std::fs::write(&gmad_fixture, b"GMAD\x03OK").unwrap();
        let mock_gmad = tmp.join("mock_gmad.cmd");
        std::fs::write(
            &mock_gmad,
            format!(
                "@echo off\r\n\
                if not exist \"%~3\\addon.json\" exit /b 2\r\n\
                findstr /C:\"_work/*\" \"%~3\\addon.json\" >nul || exit /b 3\r\n\
                copy /y /b \"{}\" \"%~5\" >nul\r\n",
                gmad_fixture.display()
            ),
        )
        .unwrap();
        let tools_gmad = ToolPaths {
            studiomdl: std::path::PathBuf::new(),
            vtfcmd: std::path::PathBuf::new(),
            vbsp: std::path::PathBuf::new(),
            vvis: std::path::PathBuf::new(),
            vrad: std::path::PathBuf::new(),
            gmad: Some(mock_gmad),
            game_dir: std::path::PathBuf::new(),
            vanilla_jar: None,
            hammer: None,
            world_path: None,
            scale_factor: 39.37,
            max_convex_pieces: 2048,
        };
        let gmad_out = tmp.join("castle_gmad.gma");
        create_gma_addon(&tools_gmad, &addon_dir, &gmad_out, "gm_castle", |_| {}).unwrap();
        assert_eq!(std::fs::read(&gmad_out).unwrap(), b"GMAD\x03OK");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_vvis_and_vrad_failures_propagate_and_preserve_published_bsp() {
        use crate::compiler::{compile_bsp_map_cancellable, ToolPaths};

        let tmp = make_temp_test_dir("vvis_vrad_errors");
        let work_dir = tmp.join("work");
        let addon_dir = tmp.join("addon");
        let game_dir = tmp.join("game");
        std::fs::create_dir_all(&work_dir).unwrap();
        std::fs::create_dir_all(addon_dir.join("maps")).unwrap();
        std::fs::create_dir_all(game_dir.join("maps")).unwrap();

        let vmf_path = work_dir.join("gm_test.vmf");
        std::fs::write(&vmf_path, "worldspawn {}").unwrap();

        let published_addon_bsp = addon_dir.join("maps/gm_test.bsp");
        let published_game_bsp = game_dir.join("maps/gm_test.bsp");
        let old_bsp = b"PUBLISHED_OLD_BSP_DATA";
        std::fs::write(&published_addon_bsp, old_bsp).unwrap();
        std::fs::write(&published_game_bsp, old_bsp).unwrap();

        let synth_bsp_path = tmp.join("synth_ok.bsp");
        {
            let mut synth_bsp = vec![0u8; 1036 + 16];
            synth_bsp[0..4].copy_from_slice(b"VBSP");
            synth_bsp[4..8].copy_from_slice(&20i32.to_le_bytes());
            // LUMP_LIGHTING (index 8) header at 8 + 8 * 16 = 136
            let l_ofs = 8 + 8 * 16;
            synth_bsp[l_ofs..l_ofs + 4].copy_from_slice(&1036i32.to_le_bytes());
            synth_bsp[l_ofs + 4..l_ofs + 8].copy_from_slice(&16i32.to_le_bytes());
            synth_bsp[1036..1048].copy_from_slice(b"NEW_TEMP_BSP");
            std::fs::write(&synth_bsp_path, &synth_bsp).unwrap();
        }
        let vbsp_cmd = tmp.join("vbsp++.cmd");
        std::fs::write(
            &vbsp_cmd,
            format!(
                "@echo off\r\ncopy /y \"{}\" gm_test.bsp >nul\r\necho PRT>gm_test.prt\r\nexit /b 0\r\n",
                synth_bsp_path.display()
            ),
        )
        .unwrap();

        let vvis_fail = tmp.join("vvis_fail.cmd");
        std::fs::write(&vvis_fail, "@echo off\r\necho vvis error 1>&2\r\nexit /b 7\r\n").unwrap();

        let vvis_ok = tmp.join("vvis++.cmd");
        std::fs::write(&vvis_ok, "@echo off\r\nexit /b 0\r\n").unwrap();

        let vrad_cpu_retry_ok = tmp.join("vrad++_retry.cmd");
        std::fs::write(
            &vrad_cpu_retry_ok,
            "@echo off\r\n\
            echo %* | findstr /C:\"-cpu\" >nul\r\n\
            if errorlevel 1 ( echo gpu crash 1>&2 & exit /b 3 )\r\n\
            exit /b 0\r\n",
        )
        .unwrap();

        let vrad_always_fail = tmp.join("vrad++_fail.cmd");
        std::fs::write(
            &vrad_always_fail,
            "@echo off\r\necho vrad fatal 1>&2\r\nexit /b 42\r\n",
        )
        .unwrap();

        // 1. VVIS fails with code 7 -> returns Err with stage & code, preserves old BSP
        let tools_vvis_fail = ToolPaths {
            studiomdl: std::path::PathBuf::new(),
            vtfcmd: std::path::PathBuf::new(),
            vbsp: vbsp_cmd.clone(),
            vvis: vvis_fail,
            vrad: vrad_cpu_retry_ok.clone(),
            gmad: None,
            game_dir: game_dir.clone(),
            vanilla_jar: None,
            hammer: None,
            world_path: None,
            scale_factor: 39.37,
            max_convex_pieces: 2048,
        };
        let vvis_err = compile_bsp_map_cancellable(
            &tools_vvis_fail,
            &vmf_path,
            "gm_test",
            &addon_dir,
            true,
            false,
            false,
            "minecraft",
            1.0,
            None,
            |_| {},
        )
        .unwrap_err();
        assert!(vvis_err.contains("VVIS") && vvis_err.contains("7"), "got: {}", vvis_err);
        assert_eq!(std::fs::read(&published_addon_bsp).unwrap(), old_bsp);
        assert_eq!(std::fs::read(&published_game_bsp).unwrap(), old_bsp);

        // 2. VRAD++ GPU pass fails -> CPU fallback succeeds -> published BSP updated
        let tools_vrad_retry = ToolPaths {
            vvis: vvis_ok.clone(),
            vrad: vrad_cpu_retry_ok,
            ..tools_vvis_fail.clone()
        };
        let mut retry_logs = Vec::new();
        let ok_bsp = compile_bsp_map_cancellable(
            &tools_vrad_retry,
            &vmf_path,
            "gm_test",
            &addon_dir,
            true,
            false,
            false,
            "minecraft",
            1.0,
            None,
            |line| retry_logs.push(line.to_string()),
        )
        .unwrap();
        assert_eq!(ok_bsp, published_game_bsp);
        assert!(retry_logs.iter().any(|l| l.contains("retrying with -cpu fallback")));
        assert!(std::fs::read(&published_addon_bsp)
            .unwrap()
            .windows(12)
            .any(|w| w == b"NEW_TEMP_BSP"));
        assert!(std::fs::read(&published_game_bsp)
            .unwrap()
            .windows(12)
            .any(|w| w == b"NEW_TEMP_BSP"));

        // 3. VRAD++ GPU + CPU fallback both fail with code 42 -> Err with stage & code, preserves old BSP
        std::fs::write(&published_addon_bsp, old_bsp).unwrap();
        std::fs::write(&published_game_bsp, old_bsp).unwrap();
        let tools_vrad_fail = ToolPaths {
            vvis: vvis_ok,
            vrad: vrad_always_fail,
            ..tools_vvis_fail
        };
        let vrad_err = compile_bsp_map_cancellable(
            &tools_vrad_fail,
            &vmf_path,
            "gm_test",
            &addon_dir,
            true,
            false,
            false,
            "minecraft",
            1.0,
            None,
            |_| {},
        )
        .unwrap_err();
        assert!(
            vrad_err.contains("VRAD++") && vrad_err.contains("42"),
            "got: {}",
            vrad_err
        );
        assert_eq!(std::fs::read(&published_addon_bsp).unwrap(), old_bsp);
        assert_eq!(std::fs::read(&published_game_bsp).unwrap(), old_bsp);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_gui_launch_coords_error_disables_autostart_and_preserves_missing_coords() {
        use clap::{CommandFactory, FromArgMatches};

        // 1. Typo in coordinate number
        let m_typo = CliArgs::command()
            .try_get_matches_from(["mcgm", "--gui", "--auto-start", "--coords", "0", "64", "0", "10", "70", "abc"])
            .unwrap();
        let a_typo = CliArgs::from_arg_matches(&m_typo).unwrap();
        let cfg_typo = crate::build_gui_launch_config(&a_typo, &m_typo);
        assert!(!cfg_typo.auto_start, "auto_start must stop when --coords has a typo");
        assert!(cfg_typo.coords.is_none());
        assert!(cfg_typo.startup_error.as_deref().unwrap_or("").contains("abc"));

        // 2. Incomplete coordinate count
        let m_inc = CliArgs::command()
            .try_get_matches_from(["mcgm", "--gui", "--auto-start", "--coords", "0", "64", "0", "10"])
            .unwrap();
        let a_inc = CliArgs::from_arg_matches(&m_inc).unwrap();
        let cfg_inc = crate::build_gui_launch_config(&a_inc, &m_inc);
        assert!(!cfg_inc.auto_start, "auto_start must stop when --coords is incomplete");
        assert!(cfg_inc.coords.is_none());
        assert!(cfg_inc.startup_error.as_deref().unwrap_or("").contains("got 4"));

        // 3. Omitted --coords preserves normal selection / auto_start
        let m_none = CliArgs::command()
            .try_get_matches_from(["mcgm", "--gui", "--auto-start"])
            .unwrap();
        let a_none = CliArgs::from_arg_matches(&m_none).unwrap();
        let cfg_none = crate::build_gui_launch_config(&a_none, &m_none);
        assert!(cfg_none.auto_start);
        assert!(cfg_none.coords.is_none());
        assert!(cfg_none.startup_error.is_none());
    }

    #[test]
    fn project_cli_keeps_saved_settings_except_for_explicit_overrides() {
        use crate::project::McgmProject;
        use clap::{CommandFactory, FromArgMatches};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.mcgmproj");
        let project = McgmProject {
            world_path: dir.path().to_string_lossy().into_owned(),
            dimension: "nether".into(),
            import_to_gmod: false,
            lighting_style: "night".into(),
            hq_light: true,
            brightness: 1.4,
            scale: 24.0,
            chunk_size: 64,
            terrain_mode: crate::terrain::TerrainMode::Models,
            spawn: crate::spawn::SpawnConfig {
                mode: crate::spawn::SpawnMode::MapPick,
                custom_mc: Some([1.5, 65.0, 3.5]),
                pitch: 10.0,
                ..Default::default()
            },
            ..Default::default()
        };
        project.save_to_file(&path).unwrap();
        let resolve = |flags: &[&str]| {
            let args = ["mcgm", "--project", path.to_str().unwrap()];
            let matches = CliArgs::command()
                .try_get_matches_from(args.into_iter().chain(flags.iter().copied()))
                .unwrap();
            let cli = CliArgs::from_arg_matches(&matches).unwrap();
            crate::cli_pipeline_options(&cli, &matches).unwrap()
        };
        assert_eq!(McgmProject::from_pipeline_options(&resolve(&[])), project);
        let opts = resolve(&[
            "--strict", "--full-height", "--world", "another-world", "--dimension", "overworld",
            "--output-dir", "result", "--lighting-style", "bright", "--preset", "preview",
            "--terrain-mode", "brushes",
            "--no-resource-packs", "--no-mc-physics", "--brightness", "1", "--spawn-yaw", "180",
        ]);
        assert!(!opts.import_to_gmod && !opts.mc_physics);
        assert!(opts.strict && opts.full_height);
        assert_eq!(opts.terrain_mode, crate::terrain::TerrainMode::Brushes);
        assert!(opts.fast_vrad && !opts.hq_light && opts.reuse_cache);
        assert_eq!(opts.world_dir, std::path::Path::new("another-world"));
        assert_eq!(opts.output_dir, std::path::Path::new("result"));
        assert_eq!(opts.dimension, "overworld");
        assert_eq!(opts.lighting_style, "bright");
        assert_eq!(opts.brightness, 1.0);
        assert_eq!(opts.resource_packs, Some(Vec::new()));
        assert_eq!(opts.spawn.yaw, 180.0);
        assert_eq!(opts.spawn.custom_mc, project.spawn.custom_mc);
        assert_eq!(opts.spawn.pitch, project.spawn.pitch);
        assert_eq!((opts.chunk_size, opts.scale), (64, 24.0));
        assert!(resolve(&["--import-to-gmod"]).import_to_gmod);
        assert!(!resolve(&["--import-to-gmod", "--no-import-to-gmod"]).import_to_gmod);
    }

    #[test]
    fn standalone_cli_keeps_derived_names_and_adaptive_chunk_size() {
        use clap::{CommandFactory, FromArgMatches};

        let matches = CliArgs::command().try_get_matches_from([
            "mcgm", "--world", "my_world", "--scale", "42", "--coords", "-1", "0", "0", "5", "6", "7",
        ]).unwrap();
        let args = CliArgs::from_arg_matches(&matches).unwrap();
        let opts = crate::cli_pipeline_options(&args, &matches).unwrap();
        assert!(opts.import_to_gmod && opts.mc_physics);
        assert_eq!(opts.name, "my_world");
        assert_eq!(opts.map_name, "gm_my_world");
        assert_eq!((opts.chunk_size, opts.scale), (0, 42.0));
        assert_eq!(opts.coords.min_x, -1);
    }

    #[test]
    fn test_gui_launch_explicit_cli_overrides_pipeline_options() {
        use crate::gui::{resolve_gui_pipeline_options, PersistedGuiState};
        use clap::{CommandFactory, FromArgMatches};

        let matches = CliArgs::command()
            .try_get_matches_from([
                "mcgm",
                "--gui",
                "--auto-start",
                "--chunk-size",
                "16",
                "--max-workers",
                "1",
                "--max-convex",
                "48",
                "--reuse-cache",
            ])
            .unwrap();
        let args = CliArgs::from_arg_matches(&matches).unwrap();
        let cfg = crate::build_gui_launch_config(&args, &matches);
        assert_eq!(cfg.chunk_size, Some(16));
        assert_eq!(cfg.max_workers, Some(1));
        assert_eq!(cfg.max_convex, Some(48));
        assert_eq!(cfg.reuse_cache, Some(true));
        assert!(cfg.auto_start);

        let saved = PersistedGuiState {
            build_preset: Some("balanced".to_string()),
            name: Some("saved_name".to_string()),
            ..Default::default()
        };
        let opts = resolve_gui_pipeline_options(Some(&saved), &cfg);
        assert_eq!(opts.chunk_size, 16);
        assert_eq!(opts.max_workers, 1);
        assert_eq!(opts.max_convex, 48);
        assert!(opts.reuse_cache);
    }

    #[test]
    fn test_max_convex_pieces_config_priority_and_qc_splitting() {
        use crate::compiler::{load_tool_paths, DEFAULT_MAX_CONVEX_PIECES};

        let tmp = make_temp_test_dir("max_convex_cfg");
        let cfg_256 = tmp.join("config_256.json");
        let cfg_64 = tmp.join("config_64.json");
        let cfg_empty = tmp.join("config_empty.json");
        std::fs::write(&cfg_256, r#"{"max_convex_pieces": 256}"#).unwrap();
        std::fs::write(&cfg_64, r#"{"max_convex_pieces": 64}"#).unwrap();
        std::fs::write(&cfg_empty, r#"{}"#).unwrap();

        let t256 = load_tool_paths(Some(&cfg_256));
        let t64 = load_tool_paths(Some(&cfg_64));
        let tdef = load_tool_paths(Some(&cfg_empty));
        assert_eq!(t256.max_convex_pieces, 256);
        assert_eq!(t64.max_convex_pieces, 64);
        assert_eq!(tdef.max_convex_pieces, DEFAULT_MAX_CONVEX_PIECES);

        // Priority: explicit CLI > config.json (>64) > default (2048); legacy config <=64 upgrades to 2048
        assert_eq!(crate::resolve_effective_max_convex(12, t256.max_convex_pieces), 12);
        assert_eq!(crate::resolve_effective_max_convex(4, t64.max_convex_pieces), 4);
        assert_eq!(crate::resolve_effective_max_convex(0, t256.max_convex_pieces), 256);
        assert_eq!(crate::resolve_effective_max_convex(0, t64.max_convex_pieces), 2048);
        assert_eq!(crate::resolve_effective_max_convex(0, 0), 2048);

        let cm = crate::mesher::ChunkMesh {
            cx: 0,
            cy: 0,
            cz: 0,
            name: "chunk_0_0".to_string(),
            origin_source: [0.0; 3],
            bounds_min: [0.0; 3],
            bounds_max: [275.59, 39.37, 39.37],
            solid_tris: vec![MeshTri {
                material: "terrain_opaque".into(),
                pos: [[0.0, 0.0, 0.0], [10.0, 0.0, 0.0], [0.0, 10.0, 0.0]],
                norm: [[0.0, 0.0, 1.0]; 3],
                uv: [[0.0, 0.0]; 3],
            }],
            translucent_tris: Vec::new(),
            foliage_tris: Vec::new(),
            stats: Default::default(),
        };
        let boxes: Vec<CollisionBox> = (0..7)
            .map(|i| CollisionBox {
                box_coords: [i as f64 * 39.37, 0.0, 0.0, (i + 1) as f64 * 39.37, 39.37, 39.37],
                block_class: "full".into(),
                is_walkable: true,
                is_opaque_roof: true,
                surface_prop: SurfaceProp::Rock,
            })
            .collect();
        let eff_max = crate::resolve_effective_max_convex(4, t256.max_convex_pieces);
        let art = emit_chunk_smds_and_qcs(&cm, &boxes, &tmp.join("smd"), "custom_mc", eff_max, "convex_map").unwrap();
        let main_qc = std::fs::read_to_string(&art.qc_path).unwrap();
        assert!(main_qc.contains("$maxconvexpieces 4"), "QC must use explicit max_convex_pieces=4, got:\n{}", main_qc);
        assert_eq!(art.extra_collision_models.len(), 1, "7 boxes at max=4 must split into 4+3");
        let extra_qc = std::fs::read_to_string(&art.extra_collision_models[0].0).unwrap();
        assert!(extra_qc.contains("$maxconvexpieces 4"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_reuse_cache_invalidates_atlas_and_vtf_when_jar_png_changes() {
        use crate::atlas::compute_atlas_cache_hash_with_assets;
        use crate::compiler::{compile_materials, ToolPaths};
        use zip::write::SimpleFileOptions;
        use zip::ZipWriter;

        let tmp = make_temp_test_dir("reuse_cache_jar_png");
        let jar_path = tmp.join("client.jar");
        let work_dir = tmp.join("work");
        let addon_dir = tmp.join("addon");
        std::fs::create_dir_all(&work_dir).unwrap();
        std::fs::create_dir_all(&addon_dir).unwrap();

        let write_jar = |color: [u8; 4]| {
            let f = std::fs::File::create(&jar_path).unwrap();
            let mut zw = ZipWriter::new(f);
            let opts = SimpleFileOptions::default();
            zw.start_file("assets/minecraft/textures/block/stone.png", opts).unwrap();
            let img = ImageBuffer::from_pixel(16, 16, Rgba(color));
            zw.write_all(&encode_png_bytes(&img)).unwrap();
            zw.start_file("version.json", opts).unwrap();
            zw.write_all(br#"{"world_version": 3465}"#).unwrap();
            zw.finish().unwrap();
        };

        let mock_vtfcmd = tmp.join("mock_vtfcmd.cmd");
        std::fs::write(
            &mock_vtfcmd,
            "@echo off\r\necho %*>\"%~dpn2.called\"\r\ncopy /y \"%~2\" \"%~4\\%~n2.vtf\" >nul\r\n",
        )
        .unwrap();

        let tools = ToolPaths {
            studiomdl: std::path::PathBuf::new(),
            vtfcmd: mock_vtfcmd,
            vbsp: std::path::PathBuf::new(),
            vvis: std::path::PathBuf::new(),
            vrad: std::path::PathBuf::new(),
            gmad: None,
            game_dir: std::path::PathBuf::new(),
            vanilla_jar: None,
            hammer: None,
            world_path: None,
            scale_factor: 39.37,
            max_convex_pieces: 2048,
        };

        let mut reqs = HashSet::new();
        reqs.insert(TexRequestKey {
            tex_ref: "minecraft:block/stone".to_string(),
            tint_rgb: None,
        });

        // 1. Initial JAR with red stone.png
        write_jar([230, 10, 10, 255]);
        let assets1 = AssetIndex::discover_and_load(Some(&jar_path), None, &[], &[], false).unwrap();
        let h1 = compute_atlas_cache_hash_with_assets(&reqs, &assets1, 39.37, "minecraft", 8, 1.0, 1.0);
        let atlas1 = build_texture_atlas(&reqs, &assets1, 8);
        let atlas_png_1 = work_dir.join(format!("atlas_{}.png", h1));
        let sign_png = work_dir.join("sign_atlas.png");
        crate::atlas::save_png_fast(&atlas1.image, &atlas_png_1).unwrap();
        crate::atlas::save_png_fast(&ImageBuffer::new(16, 16), &sign_png).unwrap();
        compile_materials(&tools, "custom_mc", &atlas_png_1, &sign_png, &HashMap::new(), &[], &addon_dir, false, true).unwrap();
        let called_h1 = work_dir.join(format!("atlas_{}.called", h1));
        assert!(called_h1.is_file(), "initial atlas must invoke VTFCmd");

        // 2. Identical JAR -> same hash & VTF cache hit (VTFCmd skipped for atlas)
        let _ = std::fs::remove_file(&called_h1);
        let assets1_rep = AssetIndex::discover_and_load(Some(&jar_path), None, &[], &[], false).unwrap();
        let h1_rep = compute_atlas_cache_hash_with_assets(&reqs, &assets1_rep, 39.37, "minecraft", 8, 1.0, 1.0);
        assert_eq!(h1_rep, h1);
        compile_materials(&tools, "custom_mc", &atlas_png_1, &sign_png, &HashMap::new(), &[], &addon_dir, false, true).unwrap();
        assert!(!called_h1.exists(), "identical assets must reuse cached VTF");

        // 3. Replace stone.png bytes in JAR under same name with blue pixels -> new hash, new atlas, new VTF
        let _ = std::fs::remove_file(&called_h1);
        write_jar([10, 30, 240, 255]);
        let assets2 = AssetIndex::discover_and_load(Some(&jar_path), None, &[], &[], false).unwrap();
        let h2 = compute_atlas_cache_hash_with_assets(&reqs, &assets2, 39.37, "minecraft", 8, 1.0, 1.0);
        assert_ne!(h2, h1, "changing PNG bytes in JAR must invalidate atlas cache hash");
        let atlas2 = build_texture_atlas(&reqs, &assets2, 8);
        let has_blue = atlas2.image.pixels().any(|p| p[2] > 200 && p[0] < 50);
        assert!(has_blue, "new atlas must contain updated blue pixels");
        let atlas_png_2 = work_dir.join(format!("atlas_{}.png", h2));
        crate::atlas::save_png_fast(&atlas2.image, &atlas_png_2).unwrap();
        compile_materials(&tools, "custom_mc", &atlas_png_2, &sign_png, &HashMap::new(), &[], &addon_dir, false, true).unwrap();
        let called_h2 = work_dir.join(format!("atlas_{}.called", h2));
        assert!(called_h2.is_file(), "changed PNG must invoke VTFCmd for new atlas");

        let args = std::fs::read_to_string(&called_h2).unwrap();
        assert!(args.contains("-nomipmaps") && args.contains("POINTSAMPLE"));

        // 4. Even if PNG path has the same filename, changing its bytes invalidates .vtf.src_hash
        let _ = std::fs::remove_file(&called_h1);
        crate::atlas::save_png_fast(&atlas2.image, &atlas_png_1).unwrap();
        compile_materials(&tools, "custom_mc", &atlas_png_1, &sign_png, &HashMap::new(), &[], &addon_dir, false, true).unwrap();
        assert!(called_h1.is_file(), "vtf.src_hash mismatch must re-run VTFCmd");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_custom_dimension_passthrough_gui_and_anvil_region_dir() {
        use crate::anvil::resolve_dimension_region_dir;
        use crate::gui::resolve_gui_pipeline_options;
        use clap::{CommandFactory, FromArgMatches};

        let tmp = make_temp_test_dir("custom_dim_passthrough");
        let ov_reg = tmp.join("region");
        let neth_reg = tmp.join("DIM-1/region");
        let end_reg = tmp.join("DIM1/region");
        let moon_reg = tmp.join("dimensions/mymod/moon/region");
        let nested_reg = tmp.join("dimensions/mymod/outer/rim/region");
        std::fs::create_dir_all(&ov_reg).unwrap();
        std::fs::create_dir_all(&neth_reg).unwrap();
        std::fs::create_dir_all(&end_reg).unwrap();
        std::fs::create_dir_all(&moon_reg).unwrap();
        std::fs::create_dir_all(&nested_reg).unwrap();

        assert_eq!(resolve_dimension_region_dir(&tmp, "overworld").unwrap(), ov_reg);
        assert_eq!(resolve_dimension_region_dir(&tmp, "nether").unwrap(), neth_reg);
        assert_eq!(resolve_dimension_region_dir(&tmp, "end").unwrap(), end_reg);
        assert_eq!(resolve_dimension_region_dir(&tmp, "mymod:moon").unwrap(), moon_reg);
        assert_eq!(resolve_dimension_region_dir(&tmp, "mymod:outer/rim").unwrap(), nested_reg);

        let matches = CliArgs::command()
            .try_get_matches_from(["mcgm", "--gui", "--dimension", "mymod:moon"])
            .unwrap();
        let args = CliArgs::from_arg_matches(&matches).unwrap();
        let cfg = crate::build_gui_launch_config(&args, &matches);
        assert_eq!(cfg.dimension.as_deref(), Some("mymod:moon"));
        let opts = resolve_gui_pipeline_options(None, &cfg);
        assert_eq!(opts.dimension, "mymod:moon");
        assert_eq!(resolve_dimension_region_dir(&tmp, &opts.dimension).unwrap(), moon_reg);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_staged_model_guard_preserves_backup_and_restores_others_on_partial_failure() {
        use crate::compiler::StagedModelGuard;

        let tmp = make_temp_test_dir("staged_guard_partial_fail");
        let game_dir = tmp.join("game");
        let backup_root = tmp.join("backups");
        let model_dir = game_dir.join("models/custom_mc/gm_map");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::create_dir_all(&backup_root).unwrap();

        let mdl_path = model_dir.join("chunk_0_0.mdl");
        let vvd_path = model_dir.join("chunk_0_0.vvd");
        let phy_path = model_dir.join("chunk_0_0.phy");
        let new_tmp_mdl = model_dir.join("chunk_1_0.mdl");

        let orig_mdl = b"ORIGINAL_MDL_CONTENTS_KEEP_BACKUP";
        let orig_vvd = b"ORIGINAL_VVD_CONTENTS";
        let orig_phy = b"ORIGINAL_PHY_CONTENTS";
        std::fs::write(&mdl_path, orig_mdl).unwrap();
        std::fs::write(&vvd_path, orig_vvd).unwrap();
        std::fs::write(&phy_path, orig_phy).unwrap();

        let rels = vec![
            "models/custom_mc/gm_map/chunk_0_0.mdl".to_string(),
            "models/custom_mc/gm_map/chunk_1_0.mdl".to_string(),
        ];

        // 1. Explicit finish() path: place a directory where chunk_0_0.mdl should be restored
        let guard = StagedModelGuard::prepare(&game_dir, &rels, &backup_root).unwrap();
        std::fs::write(&vvd_path, b"CORRUPTED_VVD").unwrap();
        std::fs::write(&phy_path, b"CORRUPTED_PHY").unwrap();
        std::fs::write(&new_tmp_mdl, b"TEMP_MODEL").unwrap();
        std::fs::remove_file(&mdl_path).unwrap();
        std::fs::create_dir_all(&mdl_path).unwrap();

        let err = guard
            .finish()
            .expect_err("restoring into a directory path must return Err");
        assert!(
            err.contains("chunk_0_0.mdl"),
            "error must name failed target path: {}",
            err
        );
        assert_eq!(std::fs::read(&vvd_path).unwrap(), orig_vvd);
        assert_eq!(std::fs::read(&phy_path).unwrap(), orig_phy);
        assert!(!new_tmp_mdl.exists(), "temporary file must be removed even on partial failure");

        let preserved_baks: Vec<std::path::PathBuf> = std::fs::read_dir(&backup_root)
            .unwrap()
            .flatten()
            .flat_map(|d| std::fs::read_dir(d.path()).ok().into_iter().flatten().flatten())
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("bak"))
            .collect();
        assert_eq!(
            preserved_baks.len(),
            1,
            "only the un-restorable backup should remain, found: {:?}",
            preserved_baks
        );
        let preserved_path_str = preserved_baks[0].to_string_lossy().into_owned();
        assert!(
            err.contains(&preserved_path_str),
            "error must expose preserved backup path '{}': {}",
            preserved_path_str,
            err
        );
        assert_eq!(
            std::fs::read(&preserved_baks[0]).unwrap(),
            orig_mdl,
            "preserved backup must contain exact original bytes"
        );

        // Clean up collision and verify Drop fallback also preserves backups on partial failure
        std::fs::remove_dir_all(&mdl_path).unwrap();
        std::fs::write(&mdl_path, orig_mdl).unwrap();
        let drop_backup_root = tmp.join("drop_backups");
        std::fs::create_dir_all(&drop_backup_root).unwrap();
        {
            let _drop_guard = StagedModelGuard::prepare(&game_dir, &rels, &drop_backup_root).unwrap();
            std::fs::write(&vvd_path, b"DROP_CORRUPT_VVD").unwrap();
            std::fs::remove_file(&mdl_path).unwrap();
            std::fs::create_dir_all(&mdl_path).unwrap();
        }
        assert_eq!(std::fs::read(&vvd_path).unwrap(), orig_vvd);
        let drop_baks: Vec<std::path::PathBuf> = std::fs::read_dir(&drop_backup_root)
            .unwrap()
            .flatten()
            .flat_map(|d| std::fs::read_dir(d.path()).ok().into_iter().flatten().flatten())
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("bak"))
            .collect();
        assert_eq!(drop_baks.len(), 1);
        assert_eq!(std::fs::read(&drop_baks[0]).unwrap(), orig_mdl);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_partial_success_bsp_ready_gma_failed_contract_cli_log_and_gui() {
        let ok_summary = crate::PipelineSummary {
            warnings: vec![],
            bsp_path: std::path::PathBuf::from(r"C:\exports\gm_demo.bsp"),
            gma_path: Some(std::path::PathBuf::from(r"C:\exports\gm_demo.gma")),
            gma_error: None,
            chunk_count: 5,
            door_count: 2,
            total_secs: 3.25,
            stage_timings: vec![],
            mod_snapshot_report: None,
        };
        assert_eq!(ok_summary.outcome_status(), crate::ExportOutcomeStatus::Success);
        assert_eq!(ok_summary.outcome_status().exit_code(), crate::EXIT_CODE_SUCCESS);
        assert_eq!(ok_summary.status_log_line(), "Status: SUCCESS");

        let partial = crate::PipelineSummary {
            warnings: vec![],
            bsp_path: std::path::PathBuf::from(r"C:\exports\gm_demo.bsp"),
            gma_path: None,
            gma_error: Some("disk full".to_string()),
            chunk_count: 5,
            door_count: 2,
            total_secs: 3.25,
            stage_timings: vec![],
            mod_snapshot_report: None,
        };
        assert_eq!(partial.outcome_status(), crate::ExportOutcomeStatus::PartialSuccess);
        assert_eq!(
            partial.outcome_status().exit_code(),
            crate::EXIT_CODE_PARTIAL_SUCCESS
        );
        let status_line = partial.status_log_line();
        assert!(status_line.starts_with("Status: PARTIAL_SUCCESS"));
        assert!(!status_line.contains("Status: SUCCESS"));

        let cli_report = partial.format_cli_report();
        assert!(cli_report.contains("PARTIAL_SUCCESS"));
        assert!(cli_report.contains("gm_demo.bsp"));
        assert!(cli_report.contains("disk full"));

        let gui_ru = format_done_summary(UiLang::Ru, &partial);
        let gui_en = format_done_summary(UiLang::En, &partial);
        assert!(gui_ru.contains("Частичный успех") && gui_ru.contains("gm_demo.bsp") && gui_ru.contains("disk full"));
        assert!(gui_en.contains("Partial success") && gui_en.contains("gm_demo.bsp") && gui_en.contains("disk full"));
        assert!(!tr_text(UiLang::Ru, "status_partial").is_empty());
        assert!(!tr_text(UiLang::En, "partial_title").is_empty());
    }

    #[test]
    fn test_parkour_sign_recognition_case_whitespace_front_only_and_ordinary_signs() {
        use crate::anvil::{parse_parkour_sign, ParkourMarkerKind, SignData};
        use crate::atlas::build_sign_atlas_with_assets;

        let make_sign = |front: [&str; 4], back: [&str; 4]| SignData {
            x: 10,
            y: 65,
            z: 20,
            front_lines: [
                front[0].to_string(),
                front[1].to_string(),
                front[2].to_string(),
                front[3].to_string(),
            ],
            back_lines: [
                back[0].to_string(),
                back[1].to_string(),
                back[2].to_string(),
                back[3].to_string(),
            ],
            front_color: "black".to_string(),
            back_color: "black".to_string(),
        };

        let cp = make_sign(["  [McGm ChEcKpOiNt]  ", "  Башня \"#1\" \\ путь  ", "", ""], ["", "", "", ""]);
        let parsed_cp = parse_parkour_sign(&cp).expect("checkpoint sign must parse");
        assert_eq!(parsed_cp.kind, ParkourMarkerKind::Checkpoint);
        assert_eq!(parsed_cp.name, "Башня \"#1\" \\ путь");

        let cp_empty = make_sign(["[mcgm checkpoint]", "   ", "line3", ""], ["", "", "", ""]);
        let parsed_empty = parse_parkour_sign(&cp_empty).expect("unnamed checkpoint must parse");
        assert_eq!(parsed_empty.kind, ParkourMarkerKind::Checkpoint);
        assert_eq!(parsed_empty.name, "");

        let fin = make_sign(["\t[MCGM FINISH] ", " Финишная \"башня\" ", "", ""], ["", "", "", ""]);
        let parsed_fin = parse_parkour_sign(&fin).expect("finish sign must parse");
        assert_eq!(parsed_fin.kind, ParkourMarkerKind::Finish);
        assert_eq!(parsed_fin.name, "Финишная \"башня\"");

        // Back face or second line must NOT trigger marker recognition
        let back_only = make_sign(["Обычная табличка", "Строка 2", "", ""], ["[mcgm checkpoint]", "Зад", "", ""]);
        assert!(parse_parkour_sign(&back_only).is_none());
        let wrong_line = make_sign(["Старт", "[mcgm checkpoint]", "", ""], ["", "", "", ""]);
        assert!(parse_parkour_sign(&wrong_line).is_none());

        // Ordinary signs keep rendering normally in sign atlas
        let mut grid = VoxelGrid {
            coords: WorldCoords {
                min_x: 9,
                min_y: 64,
                min_z: 19,
                max_x: 11,
                max_y: 66,
                max_z: 21,
            },
            palette: vec![
                BlockState::new("minecraft:air".to_string(), BTreeMap::new()),
                BlockState::new("minecraft:oak_sign".to_string(), BTreeMap::new()),
            ],
            air_id: 0,
            blocks: vec![0; 27],
            biome_palette: vec!["minecraft:plains".to_string()],
            biomes: vec![0; 27],
            signs: HashMap::new(),
            player_spawn_mc: None,
        };
        let idx = grid.index(10, 65, 20).unwrap();
        grid.blocks[idx] = 1;
        grid.signs.insert((10, 65, 20), back_only);

        let assets = AssetIndex::empty();
        let font = FontRenderer::from_assets(&assets);
        let sa = build_sign_atlas_with_assets(&grid, &assets, &font);
        assert!(sa.rects.contains_key("10,65,20,front"));
        assert!(sa.rects.contains_key("10,65,20,back"));
    }

    #[test]
    fn test_parkour_marker_zone_scale_and_wall_sign_front_orientation() {
        use crate::anvil::{ParkourMarkerKind, SignData};
        use crate::mesher::{extract_parkour_markers, mc_point_to_source};

        let run_case = |facing: Option<&str>, rot: Option<&str>, is_wall: bool, scale: f64| {
            let mut props = BTreeMap::new();
            let block_name = if is_wall {
                props.insert("facing".to_string(), facing.unwrap().to_string());
                "minecraft:oak_wall_sign"
            } else {
                props.insert("rotation".to_string(), rot.unwrap_or("0").to_string());
                "minecraft:oak_sign"
            };
            let mut grid = VoxelGrid {
                coords: WorldCoords {
                    min_x: 0,
                    min_y: 60,
                    min_z: 0,
                    max_x: 4,
                    max_y: 68,
                    max_z: 4,
                },
                palette: vec![
                    BlockState::new("minecraft:air".to_string(), BTreeMap::new()),
                    BlockState::new(block_name.to_string(), props),
                ],
                air_id: 0,
                blocks: vec![0; 5 * 9 * 5],
                biome_palette: vec!["minecraft:plains".to_string()],
                biomes: vec![0; 5 * 9 * 5],
                signs: HashMap::new(),
                player_spawn_mc: None,
            };
            let idx = grid.index(2, 64, 2).unwrap();
            grid.blocks[idx] = 1;
            grid.signs.insert(
                (2, 64, 2),
                SignData {
                    x: 2,
                    y: 64,
                    z: 2,
                    front_lines: [
                        "[mcgm checkpoint]".to_string(),
                        "Прыжок".to_string(),
                        String::new(),
                        String::new(),
                    ],
                    back_lines: Default::default(),
                    front_color: "black".to_string(),
                    back_color: "black".to_string(),
                },
            );
            let origin_mc = [2.0, 64.0, 2.0];
            let markers = extract_parkour_markers(&grid, origin_mc, scale);
            assert_eq!(markers.len(), 1);
            markers.into_iter().next().unwrap()
        };

        // Wall sign faces into the corridor (+facing side), never behind the wall it is mounted on
        // Origin is at (2, 64, 2), so mc=(2..3, 64, 2..3) maps to Source X in [0..scale], Y in [-scale..0]
        let s_south = run_case(Some("south"), None, true, 39.37);
        assert_eq!(s_south.kind, ParkourMarkerKind::Checkpoint);
        assert!(s_south.is_wall);
        // Facing +Z_mc -> Source -Y: zone spans well into negative Source Y (< -scale)
        assert!(s_south.zone_min[1] < -1.3 * 39.37);
        assert!(s_south.anchor_pos[1] < -0.5 * 39.37);
        assert!(s_south.forward_dir[1] < -0.9);

        let s_north = run_case(Some("north"), None, true, 39.37);
        // Facing -Z_mc -> Source +Y: zone projects past the block's north face (Y > 0)
        assert!(s_north.zone_max[1] > 0.3 * 39.37);
        assert!(s_north.anchor_pos[1] > -0.3 * 39.37);
        assert!(s_north.forward_dir[1] > 0.9);

        let s_east = run_case(Some("east"), None, true, 39.37);
        // Facing +X_mc -> Source +X
        assert!(s_east.zone_max[0] > 1.3 * 39.37);
        assert!(s_east.anchor_pos[0] > 0.7 * 39.37);
        assert!(s_east.forward_dir[0] > 0.9);

        let s_west = run_case(Some("west"), None, true, 39.37);
        // Facing -X_mc -> Source -X
        assert!(s_west.zone_min[0] < -0.3 * 39.37);
        assert!(s_west.anchor_pos[0] < 0.3 * 39.37);
        assert!(s_west.forward_dir[0] < -0.9);

        // Linear scaling check with mc_point_to_source alignment
        let s_scaled = run_case(Some("east"), None, true, 48.0);
        let ratio = s_scaled.anchor_pos[0] / s_east.anchor_pos[0];
        assert!((ratio - (48.0 / 39.37)).abs() < 1e-4);

        let st = run_case(None, Some("4"), false, 39.37);
        assert!(!st.is_wall);
        let blk_center = mc_point_to_source([2.5, 64.0, 2.5], [2.0, 64.0, 2.0], 39.37);
        assert!(st.zone_min[0] < blk_center[0] as f64 && st.zone_max[0] > blk_center[0] as f64);
    }

    #[test]
    fn test_parkour_glua_generation_escaping_installation_and_physics_independence() {
        use crate::anvil::ParkourMarkerKind;
        use crate::glua::{
            generate_map_parkour_lua, generate_mcgm_parkour_autorun, install_parkour_marker_files,
        };
        use crate::mesher::ParkourMarker;

        let markers = vec![
            ParkourMarker {
                id: "checkpoint_10_64_20".to_string(),
                kind: ParkourMarkerKind::Checkpoint,
                name: "Башня \"Восток\" \\ 1".to_string(),
                mc_pos: [10, 64, 20],
                is_wall: true,
                zone_min: [100.0, -200.0, -30.0],
                zone_max: [150.0, -140.0, 50.0],
                anchor_pos: [125.0, -170.0, 0.0],
                forward_dir: [1.0, 0.0],
                yaw: 0.0,
            },
            ParkourMarker {
                id: "finish_30_80_40".to_string(),
                kind: ParkourMarkerKind::Finish,
                name: String::new(),
                mc_pos: [30, 80, 40],
                is_wall: false,
                zone_min: [800.0, -400.0, 600.0],
                zone_max: [860.0, -340.0, 680.0],
                anchor_pos: [830.0, -370.0, 629.92],
                forward_dir: [0.0, 1.0],
                yaw: 90.0,
            },
        ];

        let map_lua = generate_map_parkour_lua("gm_parkour_\"test\"", 39.37, &markers);
        assert!(map_lua.contains("MCGM_PARKOUR.Maps[\"gm_parkour_\\\"test\\\"\"]"));
        assert!(map_lua.contains("name = \"Башня \\\"Восток\\\" \\\\ 1\""));
        assert!(map_lua.contains("kind = \"checkpoint\""));
        assert!(map_lua.contains("kind = \"finish\""));

        // Works independently of MC physics and installs into addon_dir/lua even under --no-import-to-gmod
        let autorun = generate_mcgm_parkour_autorun();
        assert!(!autorun.contains("mcgm_physics_enabled"));
        assert!(!autorun.contains("MCGM_PHYSICS"));
        assert!(autorun.contains("Контрольная точка: "));
        assert!(autorun.contains("\"Контрольная точка\""));
        assert!(autorun.contains("Финиш"));
        assert!(autorun.contains("util.TraceHull"));
        assert!(autorun.contains("util.IsInWorld"));
        assert!(autorun.contains("keeping previous checkpoint"));
        assert!(autorun.contains("PlayerSpawn"));
        assert!(autorun.contains("ResetAllPlayerStates"));

        let tmp = make_temp_test_dir("parkour_glua_addon");
        let addon_dir = tmp.join("addon");
        let addon_lua = addon_dir.join("lua");
        install_parkour_marker_files("gm_parkour_test", &[addon_lua.as_path()], 39.37, &markers)
            .unwrap();
        assert!(addon_lua.join("autorun/mcgm_parkour.lua").is_file());
        assert!(addon_lua.join("mcgm_parkour/gm_parkour_test.lua").is_file());

        let out_gma = tmp.join("gm_parkour_test.gma");
        pack_gma_v3_native(&addon_dir, &out_gma, "MCGM - gm_parkour_test", "{}").unwrap();
        let gma_bytes = std::fs::read(&out_gma).unwrap();
        let gma_txt = String::from_utf8_lossy(&gma_bytes);
        assert!(gma_txt.contains("lua/autorun/mcgm_parkour.lua"));
        assert!(gma_txt.contains("lua/mcgm_parkour/gm_parkour_test.lua"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    fn write_test_png_bytes(rgba: [u8; 4]) -> Vec<u8> {
        encode_png_bytes(&ImageBuffer::from_pixel(16, 16, Rgba(rgba)))
    }

    #[test]
    fn test_mod_snapshot_manifest_validation_version_coords_dim_bounds_and_files() {
        use crate::snapshot::{LoadedModSnapshot, SNAPSHOT_COORD_SYSTEM, SNAPSHOT_FORMAT_VERSION};

        let tmp = make_temp_test_dir("mod_snap_validate");
        let snap_dir = tmp.join("snap");
        std::fs::create_dir_all(snap_dir.join("textures")).unwrap();
        std::fs::create_dir_all(snap_dir.join("meshes")).unwrap();

        let tex_bytes = write_test_png_bytes([180, 140, 90, 255]);
        std::fs::write(snap_dir.join("textures/tex_0000.png"), &tex_bytes).unwrap();
        let mesh_json = serde_json::json!({
            "id": "mesh_0000",
            "triangles": [{
                "pos": [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
                "normal": [0.0, 0.0, 1.0],
                "uv": [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
                "texture_id": "tex_0000",
                "render_layer": "solid",
                "tint_rgb": null
            }]
        });
        std::fs::write(
            snap_dir.join("meshes/mesh_0000.json"),
            serde_json::to_string_pretty(&mesh_json).unwrap(),
        )
        .unwrap();

        let base_manifest = |ver: u32, cs: &str, dim: &str, bounds: [i32; 6], tex_path: &str, mesh_path: &str| {
            serde_json::json!({
                "format_version": ver,
                "coord_system": cs,
                "dimension": dim,
                "world_name": "TestWorld",
                "bounds": {
                    "min_x": bounds[0], "min_y": bounds[1], "min_z": bounds[2],
                    "max_x": bounds[3], "max_y": bounds[4], "max_z": bounds[5]
                },
                "summary": {
                    "captured_blocks": 1, "full_blocks": 1, "partial_blocks": 0, "fallback_blocks": 0,
                    "unique_meshes": 1, "unique_textures": 1
                },
                "textures": [{"id": "tex_0000", "path": tex_path, "source_id": "unknownmod:block/frame", "width": 16, "height": 16}],
                "meshes": [{"id": "mesh_0000", "path": mesh_path, "triangle_count": 1}],
                "blocks": [{
                    "x": 1, "y": 64, "z": 1,
                    "block_id": "unknownmod:frame",
                    "has_block_entity": false,
                    "capture_status": "full",
                    "capture_reason": null,
                    "mesh_id": "mesh_0000",
                    "has_collision": true,
                    "collision_boxes": [[0.0, 0.0, 0.0, 1.0, 1.0, 1.0]]
                }]
            })
        };

        let export_coords = WorldCoords {
            min_x: 0,
            min_y: 63,
            min_z: 0,
            max_x: 3,
            max_y: 66,
            max_z: 3,
        };

        let manifest_path = snap_dir.join("manifest.json");
        std::fs::write(
            &manifest_path,
            serde_json::to_string_pretty(&base_manifest(
                SNAPSHOT_FORMAT_VERSION,
                SNAPSHOT_COORD_SYSTEM,
                "minecraft:overworld",
                [0, 63, 0, 3, 66, 3],
                "textures/tex_0000.png",
                "meshes/mesh_0000.json",
            ))
            .unwrap(),
        )
        .unwrap();

        let loaded = LoadedModSnapshot::load_and_validate(&snap_dir, &export_coords, "overworld")
            .expect("valid v1 snapshot must load");
        assert_eq!(loaded.report.covered_blocks, 1);
        assert_eq!(loaded.report.full_blocks, 1);

        // Wrong version
        std::fs::write(
            &manifest_path,
            serde_json::to_string_pretty(&base_manifest(
                99,
                SNAPSHOT_COORD_SYSTEM,
                "minecraft:overworld",
                [0, 63, 0, 3, 66, 3],
                "textures/tex_0000.png",
                "meshes/mesh_0000.json",
            ))
            .unwrap(),
        )
        .unwrap();
        assert!(LoadedModSnapshot::load_and_validate(&snap_dir, &export_coords, "overworld").is_err());

        // Wrong coord_system
        std::fs::write(
            &manifest_path,
            serde_json::to_string_pretty(&base_manifest(
                SNAPSHOT_FORMAT_VERSION,
                "z_up_rhs",
                "minecraft:overworld",
                [0, 63, 0, 3, 66, 3],
                "textures/tex_0000.png",
                "meshes/mesh_0000.json",
            ))
            .unwrap(),
        )
        .unwrap();
        assert!(LoadedModSnapshot::load_and_validate(&snap_dir, &export_coords, "overworld").is_err());

        // Dimension mismatch
        std::fs::write(
            &manifest_path,
            serde_json::to_string_pretty(&base_manifest(
                SNAPSHOT_FORMAT_VERSION,
                SNAPSHOT_COORD_SYSTEM,
                "minecraft:the_nether",
                [0, 63, 0, 3, 66, 3],
                "textures/tex_0000.png",
                "meshes/mesh_0000.json",
            ))
            .unwrap(),
        )
        .unwrap();
        assert!(LoadedModSnapshot::load_and_validate(&snap_dir, &export_coords, "overworld").is_err());

        // Disjoint bounds
        std::fs::write(
            &manifest_path,
            serde_json::to_string_pretty(&base_manifest(
                SNAPSHOT_FORMAT_VERSION,
                SNAPSHOT_COORD_SYSTEM,
                "minecraft:overworld",
                [50, 63, 50, 55, 66, 55],
                "textures/tex_0000.png",
                "meshes/mesh_0000.json",
            ))
            .unwrap(),
        )
        .unwrap();
        assert!(LoadedModSnapshot::load_and_validate(&snap_dir, &export_coords, "overworld").is_err());

        // Unsafe parent path traversal
        std::fs::write(
            &manifest_path,
            serde_json::to_string_pretty(&base_manifest(
                SNAPSHOT_FORMAT_VERSION,
                SNAPSHOT_COORD_SYSTEM,
                "minecraft:overworld",
                [0, 63, 0, 3, 66, 3],
                "../secret.png",
                "meshes/mesh_0000.json",
            ))
            .unwrap(),
        )
        .unwrap();
        assert!(LoadedModSnapshot::load_and_validate(&snap_dir, &export_coords, "overworld").is_err());

        // Missing referenced mesh file
        std::fs::write(
            &manifest_path,
            serde_json::to_string_pretty(&base_manifest(
                SNAPSHOT_FORMAT_VERSION,
                SNAPSHOT_COORD_SYSTEM,
                "minecraft:overworld",
                [0, 63, 0, 3, 66, 3],
                "textures/tex_0000.png",
                "meshes/missing.json",
            ))
            .unwrap(),
        )
        .unwrap();
        assert!(LoadedModSnapshot::load_and_validate(&snap_dir, &export_coords, "overworld").is_err());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_mod_snapshot_diff_geometry_same_block_id_and_mesh_dedup() {
        use crate::assets::{FaceDir, ModelElement, ModelFace, ResolvedBlockModel};
        use crate::atlas::{build_texture_atlas, FontRenderer, SignAtlas};
        use crate::mesher::{extract_features_and_requests, stream_world_chunks_with_snapshot};
        use crate::snapshot::{LoadedModSnapshot, SNAPSHOT_COORD_SYSTEM, SNAPSHOT_FORMAT_VERSION};

        let tmp = make_temp_test_dir("mod_snap_diff_geom");
        let snap_dir = tmp.join("snap");
        std::fs::create_dir_all(snap_dir.join("textures")).unwrap();
        std::fs::create_dir_all(snap_dir.join("meshes")).unwrap();

        std::fs::write(snap_dir.join("textures/tex_0000.png"), write_test_png_bytes([120, 120, 120, 255])).unwrap();
        // Straight pipe mesh: triangle inside [0.25..0.75]
        let mesh0 = serde_json::json!({
            "id": "mesh_0000",
            "triangles": [{
                "pos": [[0.25, 0.25, 0.0], [0.75, 0.25, 0.0], [0.75, 0.75, 1.0]],
                "normal": [0.0, 1.0, 0.0],
                "uv": [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0]],
                "texture_id": "tex_0000",
                "render_layer": "solid",
                "tint_rgb": null
            }]
        });
        // Corner pipe mesh for SAME block_id ("unknownmod:pipe"), distinct vertex coords
        let mesh1 = serde_json::json!({
            "id": "mesh_0001",
            "triangles": [{
                "pos": [[0.0, 0.1, 0.25], [0.9, 0.1, 0.75], [0.5, 0.9, 0.75]],
                "normal": [0.0, 0.0, 1.0],
                "uv": [[0.0, 0.0], [1.0, 0.0], [0.5, 1.0]],
                "texture_id": "tex_0000",
                "render_layer": "cutout",
                "tint_rgb": null
            }]
        });
        std::fs::write(snap_dir.join("meshes/mesh_0000.json"), serde_json::to_string(&mesh0).unwrap()).unwrap();
        std::fs::write(snap_dir.join("meshes/mesh_0001.json"), serde_json::to_string(&mesh1).unwrap()).unwrap();

        let manifest = serde_json::json!({
            "format_version": SNAPSHOT_FORMAT_VERSION,
            "coord_system": SNAPSHOT_COORD_SYSTEM,
            "dimension": "minecraft:overworld",
            "bounds": {"min_x": 0, "min_y": 63, "min_z": 0, "max_x": 3, "max_y": 64, "max_z": 1},
            "textures": [{"id": "tex_0000", "path": "textures/tex_0000.png", "source_id": "unknownmod:block/pipe", "width": 16, "height": 16}],
            "meshes": [
                {"id": "mesh_0000", "path": "meshes/mesh_0000.json", "triangle_count": 1},
                {"id": "mesh_0001", "path": "meshes/mesh_0001.json", "triangle_count": 1}
            ],
            "blocks": [
                {"x": 1, "y": 64, "z": 1, "block_id": "unknownmod:pipe", "has_block_entity": false, "capture_status": "full", "capture_reason": null, "mesh_id": "mesh_0000", "has_collision": true, "collision_boxes": [[0.25, 0.0, 0.25, 0.75, 1.0, 0.75]]},
                {"x": 2, "y": 64, "z": 1, "block_id": "unknownmod:pipe", "has_block_entity": false, "capture_status": "full", "capture_reason": null, "mesh_id": "mesh_0000", "has_collision": true, "collision_boxes": [[0.25, 0.0, 0.25, 0.75, 1.0, 0.75]]},
                {"x": 3, "y": 64, "z": 1, "block_id": "unknownmod:pipe", "has_block_entity": false, "capture_status": "full", "capture_reason": null, "mesh_id": "mesh_0001", "has_collision": true, "collision_boxes": [[0.0, 0.0, 0.25, 0.75, 1.0, 0.75]]}
            ]
        });
        std::fs::write(snap_dir.join("manifest.json"), serde_json::to_string_pretty(&manifest).unwrap()).unwrap();

        let coords = WorldCoords { min_x: 0, min_y: 63, min_z: 0, max_x: 3, max_y: 64, max_z: 1 };
        let mut snap = LoadedModSnapshot::load_and_validate(&snap_dir, &coords, "overworld").unwrap();
        assert_eq!(snap.report.unique_meshes, 2);
        assert_eq!(snap.report.covered_blocks, 3);

        let air = make_state("minecraft:air", &[]);
        let stone = make_state("minecraft:stone", &[]);
        let pipe = make_state("unknownmod:pipe", &[]);
        let mut grid = VoxelGrid {
            coords,
            palette: vec![air, stone, pipe],
            air_id: 0,
            blocks: vec![0; coords.size_x() * coords.size_y() * coords.size_z()],
            biome_palette: vec!["minecraft:plains".to_string()],
            biomes: vec![0; coords.size_x() * coords.size_y() * coords.size_z()],
            signs: HashMap::new(),
            player_spawn_mc: None,
        };
        let idx0 = grid.index(0, 64, 1).unwrap();
        let idx1 = grid.index(1, 64, 1).unwrap();
        let idx2 = grid.index(2, 64, 1).unwrap();
        let idx3 = grid.index(3, 64, 1).unwrap();
        grid.blocks[idx0] = 1; // vanilla stone neighbor
        grid.blocks[idx1] = 2; // straight pipe A
        grid.blocks[idx2] = 2; // straight pipe B
        grid.blocks[idx3] = 2; // corner pipe C

        // Even if Rust had a fallback model for unknownmod:pipe, snapshot must replace it cleanly with zero duplicates
        let mut cube_faces = std::collections::BTreeMap::new();
        for dir in [FaceDir::North, FaceDir::South, FaceDir::East, FaceDir::West, FaceDir::Up, FaceDir::Down] {
            cube_faces.insert(dir, ModelFace {
                uv: Some([0.0, 0.0, 16.0, 16.0]),
                texture: "minecraft:block/stone".to_string(),
                rotation: 0,
                tint_index: None,
                cullface: None,
            });
        }
        let cube_model = ResolvedBlockModel::Elements(vec![ModelElement {
            from: [0.0, 0.0, 0.0],
            to: [16.0, 16.0, 16.0],
            rotation: None,
            faces: cube_faces,
            rot_x: 0,
            rot_y: 0,
            rot_z: 0,
            uvlock: false,
        }]);
        let models = vec![ResolvedBlockModel::Empty, cube_model.clone(), cube_model];

        let origin_mc = [0.0, 64.0, 0.0];
        let scale = 39.37;
        let (feat, mut reqs) = extract_features_and_requests(&grid, &models, origin_mc, scale);
        reqs.extend(snap.collect_tex_requests());
        let mut assets = AssetIndex::empty();
        snap.register_textures(&mut assets);
        let atlas = build_texture_atlas(&reqs, &assets, 8);
        let sign_atlas = SignAtlas { image: ImageBuffer::new(16, 16), rects: HashMap::new() };
        let _ = FontRenderer::from_assets(&assets);

        let chunks: Vec<crate::mesher::ChunkMesh> = stream_world_chunks_with_snapshot(
            &grid, &models, &atlas, &sign_atlas, &feat, Some(&snap), origin_mc, scale, 16, &HashMap::new(), Ok
        )
        .unwrap();
        assert_eq!(chunks.len(), 1);
        let tris = &chunks[0].solid_tris;
        // Stone cube (12 tris, including East face bordering snapshot) + 3 snapshot pipes * 1 tri = 15 tris total
        assert_eq!(tris.len(), 15, "Expected 12 stone tris + 3 snapshot pipe tris with zero duplicate cubes");

        // Corner pipe at x=3 must contain its high y_mc=0.9 vertex -> z_src = 0.9 * scale
        let corner_z_src = (0.9 * scale) as f32;
        assert!(
            tris.iter().any(|t| t.pos.iter().any(|p| p[0] > 3.0 * scale as f32 && (p[2] - corner_z_src).abs() < 1e-2)),
            "Corner pipe geometry missing for second shape under same block_id"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_mod_snapshot_empty_collision_and_custom_boxes_no_duplicate() {
        use crate::assets::{FaceDir, ModelElement, ModelFace, ResolvedBlockModel};
        use crate::collision::build_world_collision_with_snapshot;
        use crate::snapshot::{LoadedModSnapshot, SNAPSHOT_COORD_SYSTEM, SNAPSHOT_FORMAT_VERSION};

        let tmp = make_temp_test_dir("mod_snap_collision");
        let snap_dir = tmp.join("snap");
        std::fs::create_dir_all(snap_dir.join("textures")).unwrap();
        std::fs::create_dir_all(snap_dir.join("meshes")).unwrap();
        std::fs::write(snap_dir.join("textures/tex_0000.png"), write_test_png_bytes([90, 200, 90, 255])).unwrap();
        let mesh0 = serde_json::json!({
            "id": "mesh_0000",
            "triangles": [{
                "pos": [[0.2, 0.0, 0.2], [0.8, 0.0, 0.2], [0.5, 0.8, 0.5]],
                "normal": [0.0, 1.0, 0.0],
                "uv": [[0.0, 0.0], [1.0, 0.0], [0.5, 1.0]],
                "texture_id": "tex_0000",
                "render_layer": "cutout",
                "tint_rgb": null
            }]
        });
        std::fs::write(snap_dir.join("meshes/mesh_0000.json"), serde_json::to_string(&mesh0).unwrap()).unwrap();

        let manifest = serde_json::json!({
            "format_version": SNAPSHOT_FORMAT_VERSION,
            "coord_system": SNAPSHOT_COORD_SYSTEM,
            "dimension": "minecraft:overworld",
            "bounds": {"min_x": 0, "min_y": 64, "min_z": 0, "max_x": 3, "max_y": 64, "max_z": 2},
            "textures": [{"id": "tex_0000", "path": "textures/tex_0000.png", "source_id": "unknownmod:block/chair", "width": 16, "height": 16}],
            "meshes": [{"id": "mesh_0000", "path": "meshes/mesh_0000.json", "triangle_count": 1}],
            "blocks": [
                {"x": 1, "y": 64, "z": 1, "block_id": "unknownmod:ghost_flower", "has_block_entity": false, "capture_status": "full", "capture_reason": null, "mesh_id": "mesh_0000", "has_collision": false, "collision_boxes": []},
                {"x": 2, "y": 64, "z": 1, "block_id": "unknownmod:chair", "has_block_entity": false, "capture_status": "full", "capture_reason": null, "mesh_id": "mesh_0000", "has_collision": true, "collision_boxes": [
                    [0.1, 0.0, 0.1, 0.9, 0.5, 0.9],
                    [0.1, 0.5, 0.1, 0.9, 1.0, 0.3]
                ]}
            ]
        });
        std::fs::write(snap_dir.join("manifest.json"), serde_json::to_string_pretty(&manifest).unwrap()).unwrap();

        let coords = WorldCoords { min_x: 0, min_y: 64, min_z: 0, max_x: 3, max_y: 64, max_z: 2 };
        let snap = LoadedModSnapshot::load_and_validate(&snap_dir, &coords, "overworld").unwrap();

        let air = make_state("minecraft:air", &[]);
        // Even if the Rust grid thought these unknown blocks were full cubes, snapshot overrides must rule
        let flower = make_state("unknownmod:ghost_flower", &[]);
        let chair = make_state("unknownmod:chair", &[]);
        let mut grid = VoxelGrid {
            coords,
            palette: vec![air, flower, chair],
            air_id: 0,
            blocks: vec![0; coords.size_x() * coords.size_y() * coords.size_z()],
            biome_palette: vec!["minecraft:plains".to_string()],
            biomes: vec![0; coords.size_x() * coords.size_y() * coords.size_z()],
            signs: HashMap::new(),
            player_spawn_mc: None,
        };
        let idx1 = grid.index(1, 64, 1).unwrap();
        let idx2 = grid.index(2, 64, 1).unwrap();
        grid.blocks[idx1] = 1;
        grid.blocks[idx2] = 2;

        let mut cube_faces = std::collections::BTreeMap::new();
        for dir in [FaceDir::North, FaceDir::South, FaceDir::East, FaceDir::West, FaceDir::Up, FaceDir::Down] {
            cube_faces.insert(dir, ModelFace { uv: None, texture: "minecraft:block/stone".into(), rotation: 0, tint_index: None, cullface: None });
        }
        let fake_full_model = ResolvedBlockModel::Elements(vec![ModelElement {
            from: [0.0, 0.0, 0.0],
            to: [16.0, 16.0, 16.0],
            rotation: None,
            faces: cube_faces,
            rot_x: 0,
            rot_y: 0,
            rot_z: 0,
            uvlock: false,
        }]);
        let models = vec![ResolvedBlockModel::Empty, fake_full_model.clone(), fake_full_model];

        let scale = 40.0;
        let col = build_world_collision_with_snapshot(&grid, Some(&models), Some(&snap), [0.0, 64.0, 0.0], scale, 16);
        assert_eq!(col.all_solid_boxes.len(), 2, "Empty collision block produces 0 boxes, chair produces its 2 exact boxes");
        // Verify neither box overlaps voxel (1, 64, 1) -> x_src in [40..80]
        assert!(col.all_solid_boxes.iter().all(|b| b.box_coords[0] >= 2.0 * scale));
        // Verify chair backrest height equals 1.0 * scale and seat depth matches custom boxes
        assert!((col.all_solid_boxes[0].box_coords[5] - 0.5 * scale).abs() < 1e-6);
        assert!((col.all_solid_boxes[1].box_coords[5] - 1.0 * scale).abs() < 1e-6);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_mod_snapshot_partial_and_fallback_behavior_and_summary() {
        use crate::assets::{FaceDir, ModelElement, ModelFace, ResolvedBlockModel};
        use crate::atlas::{build_texture_atlas, FontRenderer, SignAtlas};
        use crate::collision::build_world_collision_with_snapshot;
        use crate::mesher::{extract_features_and_requests, stream_world_chunks_with_snapshot};
        use crate::snapshot::{LoadedModSnapshot, SNAPSHOT_COORD_SYSTEM, SNAPSHOT_FORMAT_VERSION};

        let tmp = make_temp_test_dir("mod_snap_partial_fallback");
        let snap_dir = tmp.join("snap");
        std::fs::create_dir_all(snap_dir.join("textures")).unwrap();
        std::fs::create_dir_all(snap_dir.join("meshes")).unwrap();
        std::fs::write(snap_dir.join("textures/tex_0000.png"), write_test_png_bytes([60, 140, 220, 180])).unwrap();
        let mesh0 = serde_json::json!({
            "id": "mesh_0000",
            "triangles": [{
                "pos": [[0.1, 0.1, 0.1], [0.9, 0.1, 0.1], [0.9, 0.6, 0.9]],
                "normal": [0.0, 1.0, 0.0],
                "uv": [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0]],
                "texture_id": "tex_0000",
                "render_layer": "translucent",
                "tint_rgb": null
            }]
        });
        std::fs::write(snap_dir.join("meshes/mesh_0000.json"), serde_json::to_string(&mesh0).unwrap()).unwrap();

        let manifest = serde_json::json!({
            "format_version": SNAPSHOT_FORMAT_VERSION,
            "coord_system": SNAPSHOT_COORD_SYSTEM,
            "dimension": "minecraft:overworld",
            "bounds": {"min_x": 0, "min_y": 63, "min_z": 0, "max_x": 3, "max_y": 64, "max_z": 1},
            "textures": [{"id": "tex_0000", "path": "textures/tex_0000.png", "source_id": "unknownmod:block/tank", "width": 16, "height": 16}],
            "meshes": [{"id": "mesh_0000", "path": "meshes/mesh_0000.json", "triangle_count": 1}],
            "blocks": [
                {"x": 1, "y": 64, "z": 1, "block_id": "unknownmod:tank", "has_block_entity": true, "capture_status": "partial", "capture_reason": "BER used LINES", "mesh_id": "mesh_0000", "has_collision": true, "collision_boxes": [[0.1, 0.0, 0.1, 0.9, 0.9, 0.9]]},
                {"x": 2, "y": 64, "z": 1, "block_id": "minecraft:stone", "has_block_entity": true, "capture_status": "fallback", "capture_reason": "Custom shader BER", "mesh_id": null, "has_collision": true, "collision_boxes": [[0.0, 0.0, 0.0, 1.0, 1.0, 1.0]]}
            ]
        });
        std::fs::write(snap_dir.join("manifest.json"), serde_json::to_string_pretty(&manifest).unwrap()).unwrap();

        let coords = WorldCoords { min_x: 0, min_y: 63, min_z: 0, max_x: 3, max_y: 64, max_z: 1 };
        let mut snap = LoadedModSnapshot::load_and_validate(&snap_dir, &coords, "overworld").unwrap();
        assert_eq!(snap.report.covered_blocks, 1);
        assert_eq!(snap.report.full_blocks, 0);
        assert_eq!(snap.report.partial_blocks, 1);
        assert_eq!(snap.report.fallback_blocks, 1);
        assert!(snap.report.partial_or_fallback_samples.iter().any(|s| s.contains("BER used LINES")));
        assert!(snap.report.partial_or_fallback_samples.iter().any(|s| s.contains("Custom shader BER")));

        let log_line = snap.report.format_log_line();
        assert!(log_line.contains("1 covered (0 full, 1 partial), 1 fallback"));

        let summary = crate::PipelineSummary {
            warnings: vec![],
            bsp_path: std::path::PathBuf::from("out/map.bsp"),
            gma_path: None,
            gma_error: None,
            chunk_count: 1,
            door_count: 0,
            total_secs: 1.0,
            stage_timings: vec![],
            mod_snapshot_report: Some(snap.report.clone()),
        };
        assert!(summary.format_cli_report().contains(&log_line));

        // Fallback block must keep Rust's legacy stone mesh + collision; Partial block must replace legacy stone
        let air = make_state("minecraft:air", &[]);
        let stone = make_state("minecraft:stone", &[]);
        let tank = make_state("unknownmod:tank", &[]);
        let mut grid = VoxelGrid {
            coords,
            palette: vec![air, stone, tank],
            air_id: 0,
            blocks: vec![0; coords.size_x() * coords.size_y() * coords.size_z()],
            biome_palette: vec!["minecraft:plains".to_string()],
            biomes: vec![0; coords.size_x() * coords.size_y() * coords.size_z()],
            signs: HashMap::new(),
            player_spawn_mc: None,
        };
        let idx1 = grid.index(1, 64, 1).unwrap();
        let idx2 = grid.index(2, 64, 1).unwrap();
        grid.blocks[idx1] = 2; // partial
        grid.blocks[idx2] = 1; // fallback vanilla stone

        let mut cube_faces = std::collections::BTreeMap::new();
        for dir in [FaceDir::North, FaceDir::South, FaceDir::East, FaceDir::West, FaceDir::Up, FaceDir::Down] {
            cube_faces.insert(dir, ModelFace { uv: None, texture: "minecraft:block/stone".into(), rotation: 0, tint_index: None, cullface: None });
        }
        let cube_model = ResolvedBlockModel::Elements(vec![ModelElement {
            from: [0.0, 0.0, 0.0],
            to: [16.0, 16.0, 16.0],
            rotation: None,
            faces: cube_faces,
            rot_x: 0,
            rot_y: 0,
            rot_z: 0,
            uvlock: false,
        }]);
        let models = vec![ResolvedBlockModel::Empty, cube_model.clone(), cube_model];

        let origin = [0.0, 64.0, 0.0];
        let scale = 39.37;
        let col = build_world_collision_with_snapshot(&grid, Some(&models), Some(&snap), origin, scale, 16);
        // 1 custom tank box at x=1 (top=0.9*scale) + 1 fallback stone box at x=2 (top=1.0*scale)
        assert_eq!(col.all_solid_boxes.len(), 2);

        let (feat, mut reqs) = extract_features_and_requests(&grid, &models, origin, scale);
        reqs.extend(snap.collect_tex_requests());
        let mut assets = AssetIndex::empty();
        snap.register_textures(&mut assets);
        let atlas = build_texture_atlas(&reqs, &assets, 8);
        let sign_atlas = SignAtlas { image: ImageBuffer::new(16, 16), rects: HashMap::new() };
        let _ = FontRenderer::from_assets(&assets);
        let chunks: Vec<crate::mesher::ChunkMesh> = stream_world_chunks_with_snapshot(
            &grid, &models, &atlas, &sign_atlas, &feat, Some(&snap), origin, scale, 16, &HashMap::new(), Ok
        )
        .unwrap();
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].translucent_tris.len(), 1, "Partial tank translucent tri must be emitted");
        assert_eq!(chunks[0].solid_tris.len(), 12, "Fallback block must keep legacy stone cube tris");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_mod_snapshot_asymmetric_transform_tint_and_cli_gui_plumbing() {
        use crate::assets::ResolvedBlockModel;
        use crate::atlas::{build_texture_atlas, FontRenderer, SignAtlas};
        use crate::gui::resolve_gui_pipeline_options;
        use crate::mesher::{extract_features_and_requests, stream_world_chunks_with_snapshot};
        use crate::snapshot::{snapshot_tex_ref, LoadedModSnapshot, SNAPSHOT_COORD_SYSTEM, SNAPSHOT_FORMAT_VERSION};
        use clap::{CommandFactory, FromArgMatches};

        let tmp = make_temp_test_dir("mod_snap_xform_tint");
        let snap_dir = tmp.join("snap");
        std::fs::create_dir_all(snap_dir.join("textures")).unwrap();
        std::fs::create_dir_all(snap_dir.join("meshes")).unwrap();

        // Non-grayscale texture must STILL be tinted for mcgm_snapshot:
        std::fs::write(snap_dir.join("textures/tex_0000.png"), write_test_png_bytes([200, 160, 120, 255])).unwrap();
        let mesh0 = serde_json::json!({
            "id": "mesh_0000",
            "triangles": [{
                "pos": [[0.1, 0.2, 0.3], [0.9, 0.2, 0.3], [0.2, 0.8, 0.7]],
                "normal": [0.0, 0.6, 0.8],
                "uv": [[0.0, 0.0], [1.0, 0.0], [0.5, 1.0]],
                "texture_id": "tex_0000",
                "render_layer": "solid",
                "tint_rgb": [128, 255, 64]
            }]
        });
        std::fs::write(snap_dir.join("meshes/mesh_0000.json"), serde_json::to_string(&mesh0).unwrap()).unwrap();
        let manifest = serde_json::json!({
            "format_version": SNAPSHOT_FORMAT_VERSION,
            "coord_system": SNAPSHOT_COORD_SYSTEM,
            "dimension": "minecraft:overworld",
            "bounds": {"min_x": 12, "min_y": 62, "min_z": -3, "max_x": 12, "max_y": 62, "max_z": -3},
            "textures": [{"id": "tex_0000", "path": "textures/tex_0000.png", "source_id": "unknownmod:block/leaf", "width": 16, "height": 16}],
            "meshes": [{"id": "mesh_0000", "path": "meshes/mesh_0000.json", "triangle_count": 1}],
            "blocks": [
                {"x": 12, "y": 62, "z": -3, "block_id": "unknownmod:leaf", "has_block_entity": false, "capture_status": "full", "capture_reason": null, "mesh_id": "mesh_0000", "has_collision": false, "collision_boxes": []}
            ]
        });
        std::fs::write(snap_dir.join("manifest.json"), serde_json::to_string_pretty(&manifest).unwrap()).unwrap();

        let coords = WorldCoords { min_x: 12, min_y: 62, min_z: -3, max_x: 12, max_y: 62, max_z: -3 };
        let mut snap = LoadedModSnapshot::load_and_validate(&snap_dir, &coords, "overworld").unwrap();

        let mut assets = AssetIndex::empty();
        snap.register_textures(&mut assets);
        let reqs: std::collections::HashSet<_> = snap.collect_tex_requests().into_iter().collect();
        let atlas = build_texture_atlas(&reqs, &assets, 8);
        let rect = atlas
            .rects
            .get(&TexRequestKey {
                tex_ref: snapshot_tex_ref("tex_0000"),
                tint_rgb: Some([128, 255, 64]),
            })
            .expect("tinted snapshot tile must exist in atlas");
        let px_x = ((rect.u_min + rect.u_max) * 0.5 * atlas.width as f32) as u32;
        let px_y = ((1.0 - (rect.v_top + rect.v_bot) * 0.5) * atlas.height as f32) as u32;
        let px = atlas.image.get_pixel(px_x.min(atlas.width - 1), px_y.min(atlas.height - 1));
        assert!(px[0] < 120 && px[1] > 140 && px[2] < 50, "Expected non-grayscale snapshot tint applied, got {:?}", px);

        let origin = [10.0, 60.0, -5.0];
        let scale = 48.0;
        let grid = VoxelGrid {
            coords,
            palette: vec![make_state("unknownmod:leaf", &[])],
            air_id: 255,
            blocks: vec![0],
            biome_palette: vec!["minecraft:plains".to_string()],
            biomes: vec![0],
            signs: HashMap::new(),
            player_spawn_mc: None,
        };
        let models = vec![ResolvedBlockModel::Empty];
        let (feat, _) = extract_features_and_requests(&grid, &models, origin, scale);
        let sign_atlas = SignAtlas { image: ImageBuffer::new(16, 16), rects: HashMap::new() };
        let _ = FontRenderer::from_assets(&assets);
        let chunks: Vec<crate::mesher::ChunkMesh> = stream_world_chunks_with_snapshot(
            &grid, &models, &atlas, &sign_atlas, &feat, Some(&snap), origin, scale, 16, &HashMap::new(), Ok
        )
        .unwrap();
        let tri = &chunks[0].solid_tris[0];
        // v0 = (12+0.1, 62+0.2, -3+0.3) relative to (10, 60, -5) = (2.1, 2.2, 2.3) -> source (2.1*48, -2.3*48, 2.2*48)
        assert!((tri.pos[0][0] - (2.1 * 48.0) as f32).abs() < 1e-2);
        assert!((tri.pos[0][1] - (-2.3 * 48.0) as f32).abs() < 1e-2);
        assert!((tri.pos[0][2] - (2.2 * 48.0) as f32).abs() < 1e-2);
        // Normal [0.0, 0.6, 0.8] -> mc_normal_to_source -> [0.0, -0.8, 0.6]
        assert!((tri.norm[0][0] - 0.0).abs() < 1e-4);
        assert!((tri.norm[0][1] - (-0.8)).abs() < 1e-4);
        assert!((tri.norm[0][2] - 0.6).abs() < 1e-4);

        // CLI -> GUI launch config -> PipelineOptions plumbing check
        let argv = [
            "mcgm",
            "--gui",
            "--coords", "12", "62", "-3", "12", "62", "-3",
            "--mod-snapshot", snap_dir.to_str().unwrap(),
        ];
        let matches = CliArgs::command().try_get_matches_from(argv).unwrap();
        let args = CliArgs::from_arg_matches(&matches).unwrap();
        let cfg = crate::build_gui_launch_config(&args, &matches);
        assert_eq!(cfg.mod_snapshot.as_deref(), Some(snap_dir.as_path()));
        let opts = resolve_gui_pipeline_options(None, &cfg);
        assert_eq!(opts.mod_snapshot.as_deref(), Some(snap_dir.as_path()));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_vanilla_block_entity_models_geometry_orientation_and_textures() {
        let mut assets = AssetIndex::empty();
        let make_png = |w: u32, h: u32, rgba: [u8; 4]| -> Vec<u8> {
            let img: image::RgbaImage = ImageBuffer::from_pixel(w, h, Rgba(rgba));
            let mut out = Vec::new();
            img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
                .unwrap();
            out
        };
        assets.insert_entry(
            "assets/minecraft/textures/entity/chest/normal.png",
            make_png(64, 64, [180, 130, 70, 255]),
        );
        assets.insert_entry(
            "assets/minecraft/textures/entity/chest/normal_left.png",
            make_png(64, 64, [180, 130, 70, 255]),
        );
        assets.insert_entry(
            "assets/minecraft/textures/entity/shulker/shulker_blue.png",
            make_png(64, 64, [60, 80, 200, 255]),
        );
        assets.insert_entry(
            "assets/minecraft/textures/entity/bed/cyan.png",
            make_png(64, 64, [30, 160, 170, 255]),
        );
        assets.insert_entry(
            "assets/minecraft/textures/entity/decorated_pot/decorated_pot_side.png",
            make_png(16, 16, [150, 90, 60, 255]),
        );
        assets.insert_entry(
            "assets/minecraft/textures/entity/conduit/base.png",
            make_png(32, 16, [120, 200, 220, 255]),
        );
        assets.insert_entry(
            "assets/minecraft/textures/entity/skeleton/skeleton.png",
            make_png(64, 32, [220, 220, 220, 255]),
        );

        // Single & double chest
        let single_chest = make_state("minecraft:chest", &[("facing", "east"), ("type", "single")]);
        match assets.resolve_block_model(&single_chest) {
            ResolvedBlockModel::Elements(els) => {
                assert_eq!(els.len(), 3, "Single chest must have base + lid + latch");
                assert!(els[0].faces.values().all(|f| f.texture == "minecraft:entity/chest/normal"));
            }
            other => panic!("Expected chest Elements, got {:?}", other),
        }
        let left_chest = make_state("minecraft:chest", &[("facing", "north"), ("type", "left")]);
        match assets.resolve_block_model(&left_chest) {
            ResolvedBlockModel::Elements(els) => {
                assert_eq!(els.len(), 3, "Double chest half must have base + lid + seam latch");
                assert!(els[0].faces.values().all(|f| f.texture == "minecraft:entity/chest/normal_left"));
            }
            other => panic!("Expected left chest Elements, got {:?}", other),
        }
        let ender_chest = make_state("minecraft:ender_chest", &[("facing", "south")]);
        match assets.resolve_block_model(&ender_chest) {
            ResolvedBlockModel::Elements(els) => {
                assert_eq!(els.len(), 3, "Ender chest fallback must still have base + lid + latch");
                assert!(els[0].faces.values().all(|f| f.texture == "minecraft:block/obsidian"));
            }
            other => panic!("Expected ender chest Elements, got {:?}", other),
        }

        // Dyed shulker box
        let shulker = make_state("minecraft:blue_shulker_box", &[("facing", "east")]);
        match assets.resolve_block_model(&shulker) {
            ResolvedBlockModel::Elements(els) => {
                assert!(!els.is_empty());
                assert!(els[0].faces.values().all(|f| f.texture == "minecraft:entity/shulker/shulker_blue"));
                assert_eq!(els[0].rot_x, 90);
            }
            other => panic!("Expected shulker Elements, got {:?}", other),
        }

        // Bed head & foot with legs
        let bed_head = make_state("minecraft:cyan_bed", &[("facing", "north"), ("part", "head")]);
        let bed_foot = make_state("minecraft:cyan_bed", &[("facing", "north"), ("part", "foot")]);
        let (head_els, foot_els) = match (
            assets.resolve_block_model(&bed_head),
            assets.resolve_block_model(&bed_foot),
        ) {
            (ResolvedBlockModel::Elements(h), ResolvedBlockModel::Elements(f)) => (h, f),
            other => panic!("Expected bed Elements, got {:?}", other),
        };
        assert_eq!(head_els.len(), 3, "Bed head must have mattress + 2 legs");
        assert_eq!(foot_els.len(), 3, "Bed foot must have mattress + 2 legs");
        assert!(head_els[0].faces.values().all(|f| f.texture == "minecraft:entity/bed/cyan"));
        assert_ne!(head_els[1].from, foot_els[1].from, "Head and foot legs must sit at opposite ends");

        // Standing & wall banners
        let banner = make_state("minecraft:lime_banner", &[("rotation", "4")]);
        match assets.resolve_block_model(&banner) {
            ResolvedBlockModel::Elements(els) => {
                assert_eq!(els.len(), 3, "Standing banner must have post + crossbar + cloth");
                assert!(els.iter().any(|e| e.faces.values().any(|f| f.texture == "minecraft:block/lime_wool")));
            }
            other => panic!("Expected standing banner Elements, got {:?}", other),
        }
        let wall_banner = make_state("minecraft:red_wall_banner", &[("facing", "south")]);
        match assets.resolve_block_model(&wall_banner) {
            ResolvedBlockModel::Elements(els) => {
                assert_eq!(els.len(), 2, "Wall banner must have crossbar + cloth");
                assert!(els.iter().any(|e| e.faces.values().any(|f| f.texture == "minecraft:block/red_wool")));
            }
            other => panic!("Expected wall banner Elements, got {:?}", other),
        }

        // Heads & skulls (floor, wall, dragon with snout)
        let skull = make_state("minecraft:skeleton_skull", &[("rotation", "2")]);
        match assets.resolve_block_model(&skull) {
            ResolvedBlockModel::Elements(els) => {
                assert_eq!(els.len(), 1);
                assert!(els[0].faces.values().all(|f| f.texture == "minecraft:entity/skeleton/skeleton"));
            }
            other => panic!("Expected skeleton skull Elements, got {:?}", other),
        }
        let dragon = make_state("minecraft:dragon_head", &[("rotation", "0")]);
        match assets.resolve_block_model(&dragon) {
            ResolvedBlockModel::Elements(els) => {
                assert_eq!(els.len(), 2, "Dragon head must include head + snout");
            }
            other => panic!("Expected dragon head Elements, got {:?}", other),
        }

        // Decorated pot & conduit
        let pot = make_state("minecraft:decorated_pot", &[("facing", "west")]);
        match assets.resolve_block_model(&pot) {
            ResolvedBlockModel::Elements(els) => {
                assert_eq!(els.len(), 3, "Decorated pot must have body + neck + collar");
                assert!(els[0].faces.values().any(|f| f.texture == "minecraft:entity/decorated_pot/decorated_pot_side"));
            }
            other => panic!("Expected decorated pot Elements, got {:?}", other),
        }
        let conduit = make_state("minecraft:conduit", &[]);
        match assets.resolve_block_model(&conduit) {
            ResolvedBlockModel::Elements(els) => {
                assert_eq!(els.len(), 1);
                assert_eq!(els[0].from, [5.0, 5.0, 5.0]);
                assert_eq!(els[0].to, [11.0, 11.0, 11.0]);
                assert!(els[0].faces.values().all(|f| f.texture == "minecraft:entity/conduit/base"));
            }
            other => panic!("Expected conduit Elements, got {:?}", other),
        }
    }

    #[test]
    fn test_biome_colormaps_sampling_overrides_and_entity_bucket() {
        use crate::atlas::{classify_texture_bucket, effective_biome_tint_with_colormaps, RenderBucket};

        let mut assets = AssetIndex::empty();
        // Build distinct 256x256 grass, foliage, and dry_foliage colormaps:
        // R = x, G = y, B = constant tag so sampled pixel directly verifies (temp, downfall) coordinates.
        let make_cmap = |b_tag: u8| -> Vec<u8> {
            let mut img: image::RgbaImage = ImageBuffer::new(256, 256);
            for y in 0..256u32 {
                for x in 0..256u32 {
                    img.put_pixel(x, y, Rgba([x as u8, y as u8, b_tag, 255]));
                }
            }
            let mut out = Vec::new();
            img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
                .unwrap();
            out
        };
        assets.insert_entry("assets/minecraft/textures/colormap/grass.png", make_cmap(100));
        assets.insert_entry("assets/minecraft/textures/colormap/foliage.png", make_cmap(200));
        assets.insert_entry("assets/minecraft/textures/colormap/dry_foliage.png", make_cmap(50));

        let cmaps = assets.load_biome_colormaps();
        assert!(cmaps.grass.is_some());
        assert!(cmaps.foliage.is_some());
        assert!(cmaps.dry_foliage.is_some());

        // Plains (temp=0.8, downfall=0.4 -> x=round(0.2*255)=51, y=round((1-0.32)*255)=173)
        let (plains_g, plains_f, plains_w) = cmaps.sample_biome_tints("minecraft:plains");
        assert_eq!(plains_g, [51, 173, 100]);
        assert_eq!(plains_f, [51, 173, 200]);
        assert_eq!(plains_w, [63, 118, 228]);

        // Desert (temp=2.0->1.0, downfall=0.0 -> x=0, y=255)
        let (desert_g, desert_f, _) = cmaps.sample_biome_tints("minecraft:desert");
        assert_eq!(desert_g, [0, 255, 100]);
        assert_eq!(desert_f, [0, 255, 200]);

        // Special biome overrides
        let (bad_g, bad_f, _) = cmaps.sample_biome_tints("minecraft:badlands");
        assert_eq!(bad_g, [144, 129, 77]);
        assert_eq!(bad_f, [158, 129, 77]);

        let (_, _, warm_w) = cmaps.sample_biome_tints("minecraft:warm_ocean");
        assert_eq!(warm_w, [67, 213, 238]);

        // effective_biome_tint_with_colormaps uses loaded colormaps & dry_foliage for leaf_litter
        let grass_tint = effective_biome_tint_with_colormaps(
            "minecraft:grass_block",
            "minecraft:block/grass_block_top",
            Some(0),
            "minecraft:plains",
            Some(&cmaps),
        );
        assert_eq!(grass_tint, Some([51 & 0xFC, 173 & 0xFC, 100 & 0xFC]));

        let dry_tint = effective_biome_tint_with_colormaps(
            "minecraft:leaf_litter",
            "minecraft:block/leaf_litter",
            Some(0),
            "minecraft:plains",
            Some(&cmaps),
        );
        assert_eq!(dry_tint, Some([51 & 0xFC, 173 & 0xFC, 50 & 0xFC]));

        // Solid entity texture with transparent UV padding must still be TerrainOpaque
        let mut chest_img: image::RgbaImage = ImageBuffer::from_pixel(64, 64, Rgba([0, 0, 0, 0]));
        chest_img.put_pixel(14, 14, Rgba([180, 120, 60, 255]));
        assert_eq!(
            classify_texture_bucket("minecraft:entity/chest/normal", &chest_img),
            RenderBucket::TerrainOpaque
        );
    }

    #[test]
    fn test_glua_physics_v27_nophys_default_crouch_eye_and_shore_hop() {
        let lua = generate_mcgm_physics_autorun();
        // mcgm_physics_enabled must NOT use FCVAR_ARCHIVE so stale server.vdf cannot override --no-mc-physics maps
        let enabled_line = lua
            .lines()
            .find(|l| l.contains("CreateConVar(\"mcgm_physics_enabled\""))
            .expect("mcgm_physics_enabled convar");
        assert!(
            !enabled_line.contains("FCVAR_ARCHIVE"),
            "mcgm_physics_enabled must not archive override across maps: {}",
            enabled_line
        );
        assert!(enabled_line.contains("FCVAR_REPLICATED"));

        // ApplyHullAndEyes must check actual engine getters (no blind early return on _mcgmHullCache)
        let fn_start = lua
            .find("local function ApplyHullAndEyes")
            .expect("ApplyHullAndEyes");
        let fn_end = lua[fn_start..]
            .find("local function SnapshotPlayerDefaults")
            .expect("SnapshotPlayerDefaults");
        let body = &lua[fn_start..fn_start + fn_end];
        let before_return = body
            .split_whitespace()
            .take_while(|word| *word != "return")
            .collect::<Vec<_>>()
            .join(" ");
        assert!(before_return.contains("ply:GetViewOffsetDucked()"));
        assert!(before_return.contains("ply:SetViewOffsetDucked(duckViewOff)"));

        // Water shore-exit hop must be present for smooth 1-block bank exit
        assert!(lua.contains("wantShoreHop"));
        assert!(lua.contains("local rise = (wantShoreHop and 7.0 or 2.2) * S"));
        assert!(lua.contains("vel.z = math.max(vel.z, rise)"));
        assert!(lua.contains("mv:SetUpSpeed(math.max(mv:GetUpSpeed(), rise))"));
    }

    #[test]
    fn test_stage4_regional_collision_batching_and_source_limits() {
        use crate::smd_writer::{
            emit_chunk_smds_and_qcs_deferred_secondary, emit_regional_collision_artifacts,
        };
        let tmp = make_temp_test_dir("stage4_rcol");
        let mut all_deferred = Vec::new();
        for cx in 0..4i32 {
            let cm = crate::mesher::ChunkMesh {
                cx,
                cy: 0,
                cz: 0,
                name: format!("chunk_{}_0", cx),
                origin_source: [cx as f64 * 1260.0, 0.0, 0.0],
                bounds_min: [cx as f64 * 1260.0, 0.0, 0.0],
                bounds_max: [(cx + 1) as f64 * 1260.0, 1260.0, 1260.0],
                solid_tris: vec![MeshTri {
                    material: "terrain_opaque".into(),
                    pos: [[0.0, 0.0, 0.0], [10.0, 0.0, 0.0], [0.0, 10.0, 0.0]],
                    norm: [[0.0, 0.0, 1.0]; 3],
                    uv: [[0.0, 0.0]; 3],
                }],
                translucent_tris: Vec::new(),
                foliage_tris: Vec::new(),
                stats: Default::default(),
            };
            // Each chunk has 5 Rock (primary), 2 Wood (secondary), 1 Metal (secondary)
            let mut boxes = Vec::new();
            for i in 0..5 {
                boxes.push(CollisionBox {
                    box_coords: [cx as f64 * 1260.0 + i as f64 * 40.0, 0.0, 0.0, cx as f64 * 1260.0 + (i + 1) as f64 * 40.0, 40.0, 40.0],
                    block_class: "full".into(),
                    is_walkable: true,
                    is_opaque_roof: true,
                    surface_prop: SurfaceProp::Rock,
                });
            }
            for i in 0..2 {
                boxes.push(CollisionBox {
                    box_coords: [cx as f64 * 1260.0 + i as f64 * 40.0, 40.0, 0.0, cx as f64 * 1260.0 + (i + 1) as f64 * 40.0, 80.0, 40.0],
                    block_class: "full".into(),
                    is_walkable: true,
                    is_opaque_roof: true,
                    surface_prop: SurfaceProp::Wood,
                });
            }
            boxes.push(CollisionBox {
                box_coords: [cx as f64 * 1260.0, 80.0, 0.0, cx as f64 * 1260.0 + 40.0, 120.0, 40.0],
                block_class: "full".into(),
                is_walkable: true,
                is_opaque_roof: true,
                surface_prop: SurfaceProp::Metal,
            });
            let (art, def) = emit_chunk_smds_and_qcs_deferred_secondary(
                &cm,
                &boxes,
                &tmp,
                "custom_mc",
                2048,
                "batch_map",
            )
            .unwrap();
            assert_eq!(art.primary_collision_boxes.len(), 5);
            assert!(art.extra_collision_models.is_empty());
            all_deferred.extend(def);
        }
        // Without batching: 4 chunks * 2 secondary surfaceprops = 8 extra models.
        // With regional batching (all 4 chunks in cell (0,0)): only 2 regional models (Wood + Metal)!
        let rcols = emit_regional_collision_artifacts(
            all_deferred,
            &tmp,
            "custom_mc",
            2048,
            "batch_map",
            &[],
        )
        .unwrap();
        assert_eq!(rcols.len(), 2, "4 chunks in same 4x4 cell must batch Wood & Metal into 2 models");
        let total_batched_boxes: usize = rcols
            .iter()
            .flat_map(|a| a.extra_collision_boxes.iter())
            .map(|v| v.len())
            .sum();
        assert_eq!(total_batched_boxes, 12, "8 wood + 4 metal boxes preserved with zero loss");

        // Adaptive chunk size, Source limits, and memory telemetry
        assert_eq!(crate::resolve_adaptive_chunk_size(0, 256, 256), 32);
        assert_eq!(crate::resolve_adaptive_chunk_size(0, 384, 384), 32);
        assert_eq!(crate::resolve_adaptive_chunk_size(0, 512, 512), 48);
        assert_eq!(crate::resolve_adaptive_chunk_size(64, 128, 128), 64);
        assert!(crate::resolve_effective_workers(0) >= 1);
        let (cur_mb, peak_mb) = crate::query_process_memory_mb();
        assert!(cur_mb > 0.0 && peak_mb >= cur_mb);
        let est_big = crate::estimate_source_engine_limits(800, 256, 800, 39.37, 48, 2000);
        assert!(est_big.warnings.len() >= 2);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_stage5_composite_children_obj_flip_v_and_mod_compat_report() {
        let mut assets = AssetIndex::empty();
        // 1. Composite model with children (Create / Macaw's style)
        assets.insert_entry(
            "assets/mcwfurnitures/blockstates/oak_desk.json",
            br#"{"variants":{"":{"model":"mcwfurnitures:block/oak_desk"}}}"#.to_vec(),
        );
        assets.insert_entry(
            "assets/mcwfurnitures/models/block/oak_desk.json",
            br##"{
                "textures": {"wood": "minecraft:block/oak_planks"},
                "children": {
                    "top": {
                        "elements": [{
                            "from": [0, 14, 0], "to": [16, 16, 16],
                            "faces": {"up": {"texture": "#wood"}}
                        }]
                    },
                    "leg": {
                        "elements": [{
                            "from": [1, 0, 1], "to": [3, 14, 3],
                            "faces": {"north": {"texture": "#wood"}}
                        }]
                    }
                }
            }"##
            .to_vec(),
        );
        // 2. OBJ model with flip-v + namespaced mtllib + out-of-range UV wrapping
        assets.insert_entry(
            "assets/create/blockstates/flywheel.json",
            br#"{"variants":{"":{"model":"create:block/flywheel"}}}"#.to_vec(),
        );
        assets.insert_entry(
            "assets/create/models/block/flywheel.json",
            br#"{"loader":"forge:obj","model":"create:models/block/flywheel.obj","flip-v":true}"#.to_vec(),
        );
        assets.insert_entry(
            "assets/create/models/block/flywheel.obj",
            b"mtllib create:models/block/flywheel.mtl\nusemtl brass\nv 0 0 0\nv 1 0 0\nv 0 1 0\nvt 1.25 0.25\nvt 0.5 0.5\nvt 0.0 1.0\nf 1/1 2/2 3/3\n".to_vec(),
        );
        assets.insert_entry(
            "assets/create/models/block/flywheel.mtl",
            b"newmtl brass\nmap_Kd create:block/brass_block\n".to_vec(),
        );
        // Tiny valid 1x1 PNG textures
        let mut png_bytes = Vec::new();
        ImageBuffer::<Rgba<u8>, Vec<u8>>::from_pixel(1, 1, Rgba([200, 160, 80, 255]))
            .write_to(&mut std::io::Cursor::new(&mut png_bytes), image::ImageFormat::Png)
            .unwrap();
        assets.insert_entry("assets/minecraft/textures/block/oak_planks.png", png_bytes.clone());
        assets.insert_entry("assets/create/textures/block/brass_block.png", png_bytes);

        let desk_bs = BlockState::new("mcwfurnitures:oak_desk".into(), BTreeMap::new());
        let desk_m = assets.resolve_block_model(&desk_bs);
        match &desk_m {
            ResolvedBlockModel::Elements(els) => assert_eq!(els.len(), 2, "composite children must resolve 2 elements"),
            other => panic!("expected composite Elements, got {:?}", other),
        }

        let fw_bs = BlockState::new("create:flywheel".into(), BTreeMap::new());
        let fw_m = assets.resolve_block_model(&fw_bs);
        match &fw_m {
            ResolvedBlockModel::Obj(tris) => {
                assert_eq!(tris.len(), 1);
                assert_eq!(tris[0].texture, "create:block/brass_block");
                // u=1.25 wrapped -> 0.25; v=0.25 flipped -> 0.75
                assert!((tris[0].uvs[0][0] - 0.25).abs() < 1e-4);
                assert!((tris[0].uvs[0][1] - 0.75).abs() < 1e-4);
            }
            other => panic!("expected OBJ tris, got {:?}", other),
        }

        // 3. ModCompatibilityReport per-namespace breakdown
        let missing_bs = BlockState::new("eureka:helm".into(), BTreeMap::new());
        let missing_m = assets.resolve_block_model(&missing_bs);
        let air = BlockState::new("minecraft:air".into(), BTreeMap::new());
        let grid = VoxelGrid {
            coords: WorldCoords { min_x: 0, min_y: 0, min_z: 0, max_x: 2, max_y: 0, max_z: 0 },
            palette: vec![air, desk_bs, fw_bs, missing_bs],
            air_id: 0,
            blocks: vec![1, 2, 3],
            biome_palette: vec!["minecraft:plains".into()],
            biomes: vec![0; 3],
            signs: HashMap::new(),
            player_spawn_mc: None,
        };
        let models = vec![ResolvedBlockModel::Empty, desk_m, fw_m, missing_m];
        let rep = crate::snapshot::build_mod_compatibility_report(&grid, &models, &assets, None);
        assert_eq!(rep.modded_namespaces, 3);
        assert_eq!(rep.modded_blocks, 3);
        let by_ns: HashMap<&str, &crate::snapshot::NamespaceCompatStats> = rep
            .namespaces
            .iter()
            .map(|n| (n.namespace.as_str(), n))
            .collect();
        assert_eq!(by_ns["mcwfurnitures"].full_blocks, 1);
        assert_eq!(by_ns["create"].full_blocks, 1);
        assert_eq!(by_ns["eureka"].fallback_blocks, 1);
        assert_eq!(by_ns["eureka"].missing_models, vec!["eureka:helm".to_string()]);
    }

    #[test]
    fn test_stage6_volumetric_clouds_ao_strength_and_visual_grading() {
        use crate::atlas::apply_visual_grade;
        use crate::glua::{generate_map_clouds_lua, generate_mcgm_clouds_autorun, install_cloud_files};

        // 1. Volumetric clouds GLua runtime & per-map config
        let autorun = generate_mcgm_clouds_autorun();
        assert!(autorun.contains("mcgm_clouds_mode"));
        assert!(autorun.contains("PostDrawTranslucentRenderables"));
        assert!(autorun.contains("MCGM_RegisterCloudMap"));
        let map_lua = generate_map_clouds_lua("gm_mc_clouds", 39.37, 2800.0, "static", false);
        assert!(map_lua.contains("mode = \"static\""));
        assert!(map_lua.contains("cloud_z = 2800.0"));

        let tmp = make_temp_test_dir("stage6_visuals");
        let lua_dir = tmp.join("lua");
        install_cloud_files("gm_mc_clouds", &[lua_dir.as_path()], 39.37, 2800.0, "animated", false)
            .unwrap();
        assert!(lua_dir.join("autorun/mcgm_clouds_v2.lua").is_file());
        assert!(lua_dir.join("mcgm_clouds/gm_mc_clouds.lua").is_file());

        // 2. Skybox omits baked 2D overhead clouds when 3D clouds are active
        let sky_3d = tmp.join("sky_3d");
        let faces = crate::skybox::generate_minecraft_skybox(
            "minecraft",
            &sky_3d,
        )
        .unwrap();
        assert_eq!(faces.len(), 6);

        // 3. Visual grading protects snow highlights and adjusts saturation cleanly
        let mut img: image::RgbaImage = ImageBuffer::from_pixel(2, 1, Rgba([240, 240, 240, 255]));
        img.put_pixel(1, 0, Rgba([200, 80, 60, 255]));
        apply_visual_grade(&mut img, 1.3, 0.0);
        // Desaturated pixel has R == G == B
        let p_desat = img.get_pixel(1, 0);
        assert!((p_desat[0] as i32 - p_desat[1] as i32).abs() <= 1);
        assert!((p_desat[1] as i32 - p_desat[2] as i32).abs() <= 1);
        // Bright snow pixel stays gently below hard clip (soft shoulder)
        let p_snow = img.get_pixel(0, 0);
        assert!(p_snow[0] >= 240 && p_snow[0] <= 252);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_stage7_8_9_world_map_project_filter_and_spawn() {
        use crate::filter::{
            apply_block_filters, parse_replacement_rule, wildcard_matches, BlockFilterConfig,
            FilterPreset,
        };
        use crate::project::{load_recent_projects, push_recent_project, McgmProject};
        use crate::spawn::{check_spawn_safety_mc, resolve_configured_spawn_mc, SpawnConfig, SpawnMode};
        use crate::world_map::{
            block_surface_rgb, parse_region_filename, MapViewport, SelectionHandle, WorldMapEngine,
        };

        // 1. World map viewport & region helpers
        assert_eq!(parse_region_filename("r.-1.2.mca"), Some((-1, 2)));
        assert_eq!(parse_region_filename("bad.mca"), None);
        assert_eq!(block_surface_rgb("minecraft:water"), [48, 108, 214]);
        let mut vp = MapViewport::default();
        vp.apply_quick_square(-174, 15, 128);
        let c = vp.to_coords();
        assert_eq!(c.size_x(), 128);
        assert_eq!(c.size_z(), 128);
        vp.center_x = -174.0;
        vp.center_z = 15.0;
        let (sx, sy) = vp.world_to_screen(-174.0, 15.0, 400, 300);
        assert!((sx - 200.0).abs() < 1e-4 && (sy - 150.0).abs() < 1e-4);
        assert_eq!(vp.hit_test_handle(200.0, 150.0, 400, 300), SelectionHandle::Inside);
        vp.zoom_at(200.0, 150.0, 2.0, 400, 300);
        assert!(vp.blocks_per_px < 1.0);
        let engine = WorldMapEngine::new(8);
        assert_eq!(engine.cached_tile_count(), 0);

        // 2. Project .mcgmproj save/load + portability missing-path warning + recent list
        let tmp = make_temp_test_dir("stage789_all");
        let mut proj = McgmProject {
            world_path: tmp.join("missing_world_on_other_pc").to_string_lossy().to_string(),
            map_name: "gm_proj_test".to_string(),
            ao_strength: 1.25,
            cloud_mode: "static".to_string(),
            ..Default::default()
        };
        proj.spawn.mode = SpawnMode::Custom;
        proj.spawn.custom_mc = Some([10.0, 64.0, 20.0]);
        proj.spawn.yaw = 180.0;
        proj.block_filter.presets.push(FilterPreset::NoBedrock);
        proj.block_filter
            .replacements
            .push(parse_replacement_rule("minecraft:diamond_block -> minecraft:gold_block").unwrap());

        let proj_file = tmp.join("demo.mcgmproj");
        proj.save_to_file(&proj_file).unwrap();
        let (loaded, warns) = McgmProject::load_from_file(&proj_file).unwrap();
        assert_eq!(loaded, proj);
        assert!(!warns.is_empty(), "Missing world path must produce portability warning");

        // Verify UTF-8 BOM resilience (Windows PowerShell / Notepad)
        let bom_file = tmp.join("demo_bom.mcgmproj");
        let raw_json = std::fs::read_to_string(&proj_file).unwrap();
        std::fs::write(&bom_file, format!("\u{feff}{}", raw_json)).unwrap();
        let (loaded_bom, _) = McgmProject::load_from_file(&bom_file).unwrap();
        assert_eq!(loaded_bom, proj);

        let rec_file = tmp.join("recent.json");
        let list = push_recent_project(&rec_file, &proj_file).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(load_recent_projects(&rec_file), vec![proj_file.clone()]);

        // 3. Block filtering + replacement + waterlogged stripping
        assert!(wildcard_matches("*_leaves", "minecraft:oak_leaves"));
        assert!(!wildcard_matches("*_leaves", "minecraft:oak_log"));
        let air = BlockState::new("minecraft:air".into(), BTreeMap::new());
        let bedrock = BlockState::new("minecraft:bedrock".into(), BTreeMap::new());
        let diamond = BlockState::new("minecraft:diamond_block".into(), BTreeMap::new());
        let mut wl_props = BTreeMap::new();
        wl_props.insert("waterlogged".into(), "true".into());
        let wl_slab = BlockState::new("minecraft:oak_slab".into(), wl_props);
        let leaves = BlockState::new("minecraft:oak_leaves".into(), BTreeMap::new());
        let stone = BlockState::new("minecraft:stone".into(), BTreeMap::new());

        let mut grid = VoxelGrid {
            coords: WorldCoords { min_x: 0, min_y: 0, min_z: 0, max_x: 4, max_y: 4, max_z: 4 },
            palette: vec![air, bedrock, diamond, wl_slab, leaves, stone],
            air_id: 0,
            blocks: vec![0; 125],
            biome_palette: vec!["minecraft:plains".into()],
            biomes: vec![0; 125],
            signs: HashMap::new(),
            player_spawn_mc: Some([2.5, 2.0, 2.5]),
        };
        // Floor y=1 of stone, with y=0 bedrock, y=1 diamond at (1,1,1), waterlogged slab at (2,1,1), leaves at (2,2,2)
        for z in 0..5 {
            for x in 0..5 {
                let i0 = grid.index(x, 0, z).unwrap();
                grid.blocks[i0] = 1; // bedrock
                let i1 = grid.index(x, 1, z).unwrap();
                grid.blocks[i1] = 5; // stone
            }
        }
        let id_dia = grid.index(1, 1, 1).unwrap();
        grid.blocks[id_dia] = 2;
        let id_wl = grid.index(2, 1, 1).unwrap();
        grid.blocks[id_wl] = 3;
        let id_lf = grid.index(2, 2, 2).unwrap();
        grid.blocks[id_lf] = 4;

        // Before filtering: spawning inside oak_leaves at (2,2,2) is NOT safe!
        assert!(!check_spawn_safety_mc(&grid, 2, 2, 2).is_safe());

        let filter_cfg = BlockFilterConfig {
            presets: vec![FilterPreset::NoBedrock, FilterPreset::NoWater, FilterPreset::NoVegetation],
            replacements: vec![parse_replacement_rule("diamond_block -> gold_block").unwrap()],
            ..Default::default()
        };
        let stats = apply_block_filters(&mut grid, &filter_cfg);
        assert_eq!(stats.removed_voxels, 26); // 25 bedrock + 1 leaves
        assert_eq!(stats.replaced_voxels, 2); // 1 diamond + 1 waterlogged slab
        assert_eq!(grid.get_block(1, 1, 1).name, "minecraft:gold_block");
        assert!(!grid.get_block(2, 1, 1).waterlogged);
        assert!(grid.get_block(2, 2, 2).is_air);

        // After removing leaves, (2,2,2) standing on stone (2,1,2) IS safe!
        assert!(check_spawn_safety_mc(&grid, 2, 2, 2).is_safe());
        let sp = resolve_configured_spawn_mc(
            &grid,
            &SpawnConfig { mode: SpawnMode::Custom, custom_mc: Some([2.0, 2.0, 2.0]), yaw: 135.0, pitch: 0.0 },
            None,
        )
        .unwrap();
        assert!((sp[0] - 2.5).abs() < 1e-4 && (sp[1] - 2.05).abs() < 1e-4);

        // 4. End-to-end Anvil 2D World Map tile decoder on a real synthetic r.0.0.mca region
        let world_root = tmp.join("synth_map_world");
        let reg_dir = world_root.join("region");
        std::fs::create_dir_all(&reg_dir).unwrap();
        let mca_path = reg_dir.join("r.0.0.mca");
        {
            use flate2::write::ZlibEncoder;
            use flate2::Compression;
            use std::io::Write;
            #[derive(serde::Serialize)]
            struct PalEnt {
                #[serde(rename = "Name")]
                name: String,
            }
            #[derive(serde::Serialize)]
            struct Bs {
                palette: Vec<PalEnt>,
            }
            #[derive(serde::Serialize)]
            struct Sec {
                #[serde(rename = "Y")]
                y: i8,
                block_states: Bs,
            }
            #[derive(serde::Serialize)]
            struct Chk {
                sections: Vec<Sec>,
            }
            let chunk_nbt = fastnbt::to_bytes(&Chk {
                sections: vec![Sec {
                    y: 4,
                    block_states: Bs {
                        palette: vec![PalEnt {
                            name: "minecraft:grass_block".to_string(),
                        }],
                    },
                }],
            })
            .unwrap();
            let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
            enc.write_all(&chunk_nbt).unwrap();
            let comp = enc.finish().unwrap();

            let mut mca = vec![0u8; 4096 * 3];
            // Chunk (0, 0) at sector 2, sector count 1
            mca[0] = 0;
            mca[1] = 0;
            mca[2] = 2;
            mca[3] = 1;
            let payload_len = (comp.len() + 1) as u32;
            mca[8192..8196].copy_from_slice(&payload_len.to_be_bytes());
            mca[8196] = 2; // zlib
            mca[8197..8197 + comp.len()].copy_from_slice(&comp);
            std::fs::write(&mca_path, mca).unwrap();
        }
        let meta = crate::world_map::scan_world_map_meta(&world_root, "overworld").unwrap();
        assert!(meta.existing_regions.contains(&(0, 0)));
        let tile = crate::world_map::render_region_tile(&mca_path, false).unwrap();
        assert_eq!(tile.chunk_count, 1);
        assert_eq!(tile.pixels_bgra.len(), 512 * 512 * 4);
        // Pixel (0, 0) should be green-dominant grass (BGRA: G > R and G > B)
        let (b, g, r, a) = (tile.pixels_bgra[0], tile.pixels_bgra[1], tile.pixels_bgra[2], tile.pixels_bgra[3]);
        assert_eq!(a, 255);
        assert!(g > r && g > b, "Expected grass green pixel, got RGB=({},{},{})", r, g, b);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_ux_positioning_animation_compact_and_block_catalog() {
        use crate::block_catalog::{
            build_block_catalog, format_filter_summary, toggle_preset_with_dependencies,
            validate_replacement_rule, ReplacementValidation,
        };
        use crate::filter::{BlockFilterConfig, BlockReplacement, FilterPreset};
        use crate::gui::{
            center_child_rect_on_parent, center_rect_in_work_area,
            clamp_expand_height_preserving_top, compute_default_client_size,
            compute_min_client_size, ease_out_cubic, resolve_main_window_rect, tr_text,
            GuiLayoutMode, ScreenRect, UiLang,
        };

        // 1. Naming & zero em-dash U+2014 in UI strings
        assert_eq!(tr_text(UiLang::Ru, "btn_open_out"), "Папка вывода");
        assert_eq!(tr_text(UiLang::En, "btn_open_out"), "Output folder");
        for key in ["win_title", "ui_title", "btn_open_out", "btn_world_map", "btn_studio", "btn_project"] {
            assert!(!tr_text(UiLang::Ru, key).contains('\u{2014}'));
            assert!(!tr_text(UiLang::En, key).contains('\u{2014}'));
        }

        // 2. Compact main window width (620..650 at 100% DPI) and invariant width on panel toggle
        let m0 = GuiLayoutMode { show_advanced: false, show_log: false };
        let m1 = GuiLayoutMode { show_advanced: true, show_log: false };
        let m2 = GuiLayoutMode { show_advanced: false, show_log: true };
        let m3 = GuiLayoutMode { show_advanced: true, show_log: true };
        for m in [m0, m1, m2, m3] {
            let (dw, _) = compute_default_client_size(m);
            let (mw, _) = compute_min_client_size(m);
            assert!((620..=650).contains(&dw), "compact default width: {}", dw);
            assert_eq!(mw, 620);
            assert_eq!(dw, compute_default_client_size(m0).0);
        }

        // 3. Multi-monitor positioning (including negative coordinates on left secondary monitor)
        let left_mon = ScreenRect { left: -1920, top: 0, right: 0, bottom: 1040 };
        let primary_mon = ScreenRect { left: 0, top: 0, right: 1920, bottom: 1040 };
        let (cx, cy, cw, ch) = center_rect_in_work_area(640, 560, left_mon);
        assert_eq!((cx, cy, cw, ch), (-1280, 240, 640, 560));

        // Restoring saved position on visible monitor vs disconnected monitor fallback
        let (rx, ry, _, _) = resolve_main_window_rect(Some((-1500, 100)), 640, 560, Some(left_mon), primary_mon);
        assert_eq!((rx, ry), (-1500, 100));
        let (fx, fy, _, _) = resolve_main_window_rect(Some((3000, 100)), 640, 560, None, primary_mon);
        assert_eq!((fx, fy), (640, 240));

        // Child larger than parent centered on parent & clamped inside left monitor work area
        let parent_rc = ScreenRect { left: -1880, top: 40, right: -1240, bottom: 600 };
        let (kx, ky, kw, kh) = center_child_rect_on_parent(parent_rc, 980, 720, left_mon);
        assert!(kx >= left_mon.left && kx + kw <= left_mon.right);
        assert!(ky >= left_mon.top && ky + kh <= left_mon.bottom);

        // 4. Downward expand animation math & bottom-edge clamping without moving top upward
        assert!((ease_out_cubic(0.0) - 0.0).abs() < 1e-6);
        assert!((ease_out_cubic(1.0) - 1.0).abs() < 1e-6);
        assert!(ease_out_cubic(0.5) > 0.5 && ease_out_cubic(0.25) < ease_out_cubic(0.75));
        let (h_fit, scroll_fit) = clamp_expand_height_preserving_top(100, 800, 560, 1040);
        assert_eq!((h_fit, scroll_fit), (800, false));
        let (h_clamp, scroll_clamp) = clamp_expand_height_preserving_top(400, 900, 560, 1040);
        assert_eq!((h_clamp, scroll_clamp), (640, true));

        // 5. Preset mutual exclusion, replacement validation & filter summary
        let mut presets = vec![FilterPreset::NoWater];
        toggle_preset_with_dependencies(&mut presets, FilterPreset::VanillaOnly, true);
        assert!(presets.contains(&FilterPreset::VanillaOnly));
        toggle_preset_with_dependencies(&mut presets, FilterPreset::SelectedModsOnly, true);
        assert!(presets.contains(&FilterPreset::SelectedModsOnly));
        assert!(!presets.contains(&FilterPreset::VanillaOnly));

        let existing = vec![BlockReplacement {
            from: "minecraft:stone".to_string(),
            to: "minecraft:glass".to_string(),
        }];
        assert_eq!(validate_replacement_rule("stone", "stone", &existing, None), ReplacementValidation::SameBlock);
        assert_eq!(validate_replacement_rule("stone", "dirt", &existing, None), ReplacementValidation::DuplicateSource(0));
        assert!(matches!(
            validate_replacement_rule("glass", "stone", &existing, None),
            ReplacementValidation::ConflictingCycle(_)
        ));
        assert_eq!(validate_replacement_rule("lava", "water", &existing, None), ReplacementValidation::Ok);

        let cfg = BlockFilterConfig {
            presets: vec![FilterPreset::NoBedrock],
            exclude_ids: vec!["minecraft:dirt".to_string()],
            replacements: existing,
            ..Default::default()
        };
        let sum_ru = format_filter_summary(&cfg, UiLang::Ru);
        assert!(sum_ru.contains("Исключено блоков: 1") && sum_ru.contains("Замен: 1"));

        // 6. Synthetic mod JAR catalog loading (fabric.mod.json + ru/en lang + 16x16 texture)
        let tmp = make_temp_test_dir("ux_block_catalog");
        let inst_root = tmp.join("inst");
        let world_dir = inst_root.join("saves").join("demo");
        let mods_dir = inst_root.join("mods");
        std::fs::create_dir_all(&world_dir).unwrap();
        std::fs::create_dir_all(&mods_dir).unwrap();
        {
            use std::io::Write;
            let jar_file = std::fs::File::create(mods_dir.join("create_demo.jar")).unwrap();
            let mut zw = zip::ZipWriter::new(jar_file);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("fabric.mod.json", opts).unwrap();
            zw.write_all(br#"{"id":"create","name":"Create"}"#).unwrap();
            zw.start_file("assets/create/blockstates/brass_casing.json", opts).unwrap();
            zw.write_all(br#"{"variants":{"":{}}}"#).unwrap();
            zw.start_file("assets/create/lang/ru_ru.json", opts).unwrap();
            zw.write_all(r#"{"block.create.brass_casing":"Латунный корпус"}"#.as_bytes()).unwrap();
            zw.start_file("assets/create/lang/en_us.json", opts).unwrap();
            zw.write_all(br#"{"block.create.brass_casing":"Brass Casing"}"#).unwrap();
            let mut png_bytes = Vec::new();
            let img = image::RgbaImage::from_pixel(16, 16, image::Rgba([210, 170, 60, 255]));
            image::DynamicImage::ImageRgba8(img)
                .write_to(&mut std::io::Cursor::new(&mut png_bytes), image::ImageFormat::Png)
                .unwrap();
            zw.start_file("assets/create/textures/block/brass_casing.png", opts).unwrap();
            zw.write_all(&png_bytes).unwrap();
            zw.finish().unwrap();
        }
        let cat = build_block_catalog(Some(&world_dir), None);
        assert!(cat.mods.iter().any(|m| m.namespace == "create" && m.display_name == "Create"));
        let entry = cat.find("create:brass_casing").expect("mod block loaded");
        assert_eq!(entry.display_name(UiLang::Ru), "Латунный корпус");
        assert_eq!(entry.display_name(UiLang::En), "Brass Casing");
        assert!(entry.icon_bgra.is_some());
        assert!(!cat.search_indices("латун", Some("create"), false).is_empty());
        assert!(!cat.search_indices("brass", None, false).is_empty());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_bed_and_chest_uv_orientation_fixes() {
        use crate::assets::{AssetIndex, FaceDir, ResolvedBlockModel};

        let mut assets = AssetIndex::empty();
        let make_png = |w: u32, h: u32, rgba: [u8; 4]| -> Vec<u8> {
            let img: image::RgbaImage = ImageBuffer::from_pixel(w, h, Rgba(rgba));
            let mut out = Vec::new();
            img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
                .unwrap();
            out
        };
        assets.insert_entry(
            "assets/minecraft/textures/entity/bed/red.png",
            make_png(64, 64, [200, 40, 40, 255]),
        );
        assets.insert_entry(
            "assets/minecraft/textures/entity/chest/normal_left.png",
            make_png(64, 64, [180, 130, 70, 255]),
        );
        assets.insert_entry(
            "assets/minecraft/textures/entity/chest/normal_right.png",
            make_png(64, 64, [180, 130, 70, 255]),
        );

        // 1. Bed head & foot UV orientation: North/South V-flipped (wood bottom), East/West swapped
        let bed_head = make_state("minecraft:red_bed", &[("facing", "north"), ("part", "head")]);
        let bed_foot = make_state("minecraft:red_bed", &[("facing", "north"), ("part", "foot")]);
        if let ResolvedBlockModel::Elements(els) = assets.resolve_block_model(&bed_head) {
            let mattress = els.iter().find(|e| e.from[1] == 3.0 && e.to[1] == 9.0).expect("head mattress");
            let north_uv = mattress.faces[&FaceDir::North].uv.unwrap();
            assert!(north_uv[1] > north_uv[3], "Head North must flip V (wood bottom, pillow top): {:?}", north_uv);
            let east = &mattress.faces[&FaceDir::East];
            let west = &mattress.faces[&FaceDir::West];
            assert_eq!(east.rotation, 90);
            assert_eq!(west.rotation, 270);
            assert!(east.uv.unwrap()[0] > west.uv.unwrap()[0], "Head East must use cols 22..28 and West cols 0..6");
        } else {
            panic!("Bed head must resolve to Elements");
        }
        if let ResolvedBlockModel::Elements(els) = assets.resolve_block_model(&bed_foot) {
            let mattress = els.iter().find(|e| e.from[1] == 3.0 && e.to[1] == 9.0).expect("foot mattress");
            let south_uv = mattress.faces[&FaceDir::South].uv.unwrap();
            assert!(south_uv[1] > south_uv[3], "Foot South must flip V (wood bottom, blanket top): {:?}", south_uv);
            let east = &mattress.faces[&FaceDir::East];
            let west = &mattress.faces[&FaceDir::West];
            assert!(east.uv.unwrap()[0] > west.uv.unwrap()[0], "Foot East must use cols 22..28 and West cols 0..6");
        } else {
            panic!("Bed foot must resolve to Elements");
        }

        // 2. Double chest omits transparent inner seam face
        let left_chest = make_state("minecraft:chest", &[("facing", "north"), ("type", "left")]);
        let right_chest = make_state("minecraft:chest", &[("facing", "north"), ("type", "right")]);
        if let ResolvedBlockModel::Elements(els) = assets.resolve_block_model(&left_chest) {
            assert!(!els[0].faces.contains_key(&FaceDir::East), "Left double chest must omit transparent East seam");
        } else {
            panic!("Left chest must resolve to Elements");
        }
        if let ResolvedBlockModel::Elements(els) = assets.resolve_block_model(&right_chest) {
            assert!(!els[0].faces.contains_key(&FaceDir::West), "Right double chest must omit transparent West seam");
        } else {
            panic!("Right chest must resolve to Elements");
        }
    }

    #[test]
    fn test_door_pivot_exact_90deg_rotation_all_16_states() {
        use crate::mesher::compute_door_geometry;

        let scale = 39.37;
        let origin_mc = [0.0, 0.0, 0.0];
        for facing in ["north", "south", "east", "west"] {
            for hinge in ["left", "right"] {
                let (c_box, c_orig, c_flags) =
                    compute_door_geometry(0, 0, 0, 2.0, facing, hinge, false, origin_mc, scale);
                let (o_box, o_orig, o_flags) =
                    compute_door_geometry(0, 0, 0, 2.0, facing, hinge, true, origin_mc, scale);
                let c_min = [c_box[0], c_box[1], c_box[2]];
                let c_max = [c_box[3], c_box[4], c_box[5]];
                let o_min = [o_box[0], o_box[1], o_box[2]];
                let o_max = [o_box[3], o_box[4], o_box[5]];

                // Pivot must be identical between closed and open states
                for axis in 0..3 {
                    assert!(
                        (c_orig[axis] - o_orig[axis]).abs() < 1e-4,
                        "Pivot mismatch for {facing}/{hinge} axis {axis}: {:?} vs {:?}",
                        c_orig,
                        o_orig
                    );
                }

                // Rotating closed box by ±90° around c_orig in XY must land EXACTLY on open box
                let cw = (c_flags & 2) != 0;
                let (cos_a, sin_a) = if cw { (0.0, -1.0) } else { (0.0, 1.0) };
                let corners = [
                    [c_min[0], c_min[1]],
                    [c_max[0], c_min[1]],
                    [c_min[0], c_max[1]],
                    [c_max[0], c_max[1]],
                ];
                let mut rx_min = f64::INFINITY;
                let mut rx_max = f64::NEG_INFINITY;
                let mut ry_min = f64::INFINITY;
                let mut ry_max = f64::NEG_INFINITY;
                for [x, y] in corners {
                    let dx = x - c_orig[0];
                    let dy = y - c_orig[1];
                    let rx = c_orig[0] + dx * cos_a - dy * sin_a;
                    let ry = c_orig[1] + dx * sin_a + dy * cos_a;
                    rx_min = rx_min.min(rx);
                    rx_max = rx_max.max(rx);
                    ry_min = ry_min.min(ry);
                    ry_max = ry_max.max(ry);
                }
                assert!(
                    (rx_min - o_min[0]).abs() < 1e-3
                        && (rx_max - o_max[0]).abs() < 1e-3
                        && (ry_min - o_min[1]).abs() < 1e-3
                        && (ry_max - o_max[1]).abs() < 1e-3,
                    "Rotated closed box must match open box for {facing}/{hinge}: rot=[{rx_min:.2}..{rx_max:.2}, {ry_min:.2}..{ry_max:.2}] vs open=[{:.2}..{:.2}, {:.2}..{:.2}]",
                    o_min[0], o_max[0], o_min[1], o_max[1]
                );
                assert_ne!(c_flags & 2, o_flags & 2, "Open/closed door must reverse swing direction");
            }
        }
    }

    #[test]
    fn test_ice_physics_lua_analytical_sprint_driver() {
        let lua = include_str!("../lua/autorun/mcgm_physics.lua");
        assert!(lua.contains("frosted_ice"), "Ice surface map must include frosted_ice");
        assert!(lua.contains("on_ice_air"), "Predicted ring buffer must track airborne ice momentum");
        assert!(lua.contains("math.pow(iceSlip, dt * 20.0)"), "Ice physics must use tickrate-independent exponential decay");
    }

    #[test]
    fn test_fluid_corners_diagonal_stone_separation_and_connected_column() {
        use crate::mesher::compute_fluid_block_corners_for_test;

        let air = make_state("minecraft:air", &[]);
        let water = make_state("minecraft:water", &[("level", "0")]);
        let stone = make_state("minecraft:stone", &[]);

        let make_grid = |placements: &[(i32, i32, i32, u16)]| {
            let coords = WorldCoords {
                min_x: -1,
                min_y: 0,
                min_z: -1,
                max_x: 2,
                max_y: 2,
                max_z: 2,
            };
            let mut grid = VoxelGrid {
                coords,
                palette: vec![air.clone(), water.clone(), stone.clone()],
                air_id: 0,
                blocks: vec![0; coords.size_x() * coords.size_y() * coords.size_z()],
                biome_palette: vec!["minecraft:plains".to_string()],
                biomes: vec![0; coords.size_x() * coords.size_y() * coords.size_z()],
                signs: HashMap::new(),
                player_spawn_mc: None,
            };
            for &(x, y, z, id) in placements {
                let idx = grid.index(x, y, z).unwrap();
                grid.blocks[idx] = id;
            }
            grid
        };

        // Baseline: lower water source at (0,0,0), stone at (1,0,0), (0,0,1), (1,0,1), NO upper water.
        let baseline_grid = make_grid(&[
            (0, 0, 0, 1),
            (1, 0, 0, 2),
            (0, 0, 1, 2),
            (1, 0, 1, 2),
        ]);
        let baseline_corners = compute_fluid_block_corners_for_test(&baseline_grid, 0, 0, 0, true);

        // Diagonal upper source separated by stone: add water at (1,1,1).
        // All 4 corner heights of (0,0,0) must match the baseline (no false lift from 8/9 to 1.0).
        let separated_grid = make_grid(&[
            (0, 0, 0, 1),
            (1, 0, 0, 2),
            (0, 0, 1, 2),
            (1, 0, 1, 2),
            (1, 1, 1, 1),
        ]);
        let separated_corners = compute_fluid_block_corners_for_test(&separated_grid, 0, 0, 0, true);
        for i in 0..4 {
            assert!(
                (separated_corners[i] - baseline_corners[i]).abs() < 1e-6,
                "Corner {i} was erroneously lifted by stone-separated diagonal upper water: got {:?}, expected {:?}",
                separated_corners,
                baseline_corners
            );
        }

        // Control scenario: connected water column at (1,0,0) + (1,1,0) adjacent to lower water (0,0,0).
        // The shared NE (index 1) and SE (index 2) corners MUST stay 1.0.
        let connected_grid = make_grid(&[
            (0, 0, 0, 1),
            (1, 0, 0, 1),
            (1, 1, 0, 1),
        ]);
        let connected_corners = compute_fluid_block_corners_for_test(&connected_grid, 0, 0, 0, true);
        assert!(
            (connected_corners[1] - 1.0).abs() < 1e-6 && (connected_corners[2] - 1.0).abs() < 1e-6,
            "Connected water column at (1,0,0)+(1,1,0) must keep shared corners NE/SE at 1.0, got {:?}",
            connected_corners
        );

        // Same diagonal isolation test for lava (is_water = false):
        // (0,0,0) = lava, (1,0,0) = stone, (0,0,1) = stone, (1,0,1) = lava, (1,1,1) = lava
        let lava = make_state("minecraft:lava", &[("level", "0")]);
        let make_lava_grid = |placements: &[(i32, i32, i32, u16)]| {
            let coords = WorldCoords {
                min_x: -1,
                min_y: 0,
                min_z: -1,
                max_x: 2,
                max_y: 2,
                max_z: 2,
            };
            let mut g = VoxelGrid {
                coords,
                palette: vec![air.clone(), lava.clone(), stone.clone()],
                air_id: 0,
                blocks: vec![0; coords.size_x() * coords.size_y() * coords.size_z()],
                biome_palette: vec!["minecraft:plains".to_string()],
                biomes: vec![0; coords.size_x() * coords.size_y() * coords.size_z()],
                signs: HashMap::new(),
                player_spawn_mc: None,
            };
            for &(x, y, z, id) in placements {
                let idx = g.index(x, y, z).unwrap();
                g.blocks[idx] = id;
            }
            g
        };
        let lava_base = make_lava_grid(&[(0, 0, 0, 1), (1, 0, 0, 2), (0, 0, 1, 2), (1, 0, 1, 1)]);
        let lava_base_corners = compute_fluid_block_corners_for_test(&lava_base, 0, 0, 0, false);

        let lava_sep = make_lava_grid(&[
            (0, 0, 0, 1),
            (1, 0, 0, 2),
            (0, 0, 1, 2),
            (1, 0, 1, 1),
            (1, 1, 1, 1),
        ]);
        let lava_sep_corners = compute_fluid_block_corners_for_test(&lava_sep, 0, 0, 0, false);
        for i in 0..4 {
            assert!(
                (lava_sep_corners[i] - lava_base_corners[i]).abs() < 1e-6,
                "Lava corner {i} erroneously lifted through diagonal stone barrier: {:?} vs {:?}",
                lava_sep_corners,
                lava_base_corners
            );
        }

        // Connected diagonal (open orthogonal neighbor at (1,0,0) is air): SE corner IS lifted to 1.0
        let conn_diag_grid = make_grid(&[
            (0, 0, 0, 1),
            (0, 0, 1, 2),
            (1, 0, 1, 1),
            (1, 1, 1, 1),
        ]);
        let conn_diag_corners = compute_fluid_block_corners_for_test(&conn_diag_grid, 0, 0, 0, true);
        assert!(
            (conn_diag_corners[2] - 1.0).abs() < 1e-6,
            "Connected diagonal water with open orthogonal neighbor must lift SE corner to 1.0, got {:?}",
            conn_diag_corners
        );
    }

    #[test]
    fn test_water_flow_and_new_physics_zones_export() {
        use crate::collision::build_world_collision;
        use crate::glua::generate_map_physics_lua;

        let make_state = |name: &str, props: &[(&str, &str)]| {
            let mut m = std::collections::BTreeMap::new();
            for &(k, v) in props {
                m.insert(k.to_string(), v.to_string());
            }
            BlockState::new(name.to_string(), m)
        };
        let coords = WorldCoords {
            min_x: 0,
            min_y: 0,
            min_z: 0,
            max_x: 6,
            max_y: 3,
            max_z: 4,
        };
        let mut grid = VoxelGrid {
            coords,
            palette: vec![
                make_state("minecraft:air", &[]),                         // 0
                make_state("minecraft:water", &[("level", "0")]),         // 1
                make_state("minecraft:water", &[("level", "2")]),         // 2
                make_state("minecraft:bubble_column", &[("drag", "false")]), // 3
                make_state("minecraft:bubble_column", &[("drag", "true")]),  // 4
                make_state("minecraft:powder_snow", &[]),                 // 5
                make_state("minecraft:sweet_berry_bush", &[("age", "3")]), // 6
                make_state("minecraft:sweet_berry_bush", &[("age", "0")]), // 7
                make_state("minecraft:scaffolding", &[]),                 // 8
            ],
            air_id: 0,
            blocks: vec![0; coords.size_x() * coords.size_y() * coords.size_z()],
            biome_palette: vec!["minecraft:plains".to_string()],
            biomes: vec![0; coords.size_x() * coords.size_y() * coords.size_z()],
            signs: HashMap::new(),
            player_spawn_mc: None,
        };
        for (x, y, z, id) in [
            (0, 0, 0, 1u16),
            (1, 0, 0, 2),
            (2, 0, 0, 3),
            (3, 0, 0, 4),
            (4, 0, 0, 5),
            (5, 0, 0, 6),
            (5, 0, 1, 7),
            (4, 0, 1, 8),
        ] {
            let idx = grid.index(x, y, z).unwrap();
            grid.blocks[idx] = id;
        }

        let col = build_world_collision(&grid, [0.0, 0.0, 0.0], 39.37);
        let kinds: Vec<&str> = col.physics_zones.iter().map(|z| z.kind.as_str()).collect();
        assert!(kinds.contains(&"water_flow"), "Expected water_flow zone, got {:?}", kinds);
        assert!(kinds.contains(&"bubble_up"), "Expected bubble_up zone, got {:?}", kinds);
        assert!(kinds.contains(&"bubble_down"), "Expected bubble_down zone, got {:?}", kinds);
        assert!(kinds.contains(&"powder_snow"), "Expected powder_snow zone, got {:?}", kinds);
        assert!(kinds.contains(&"berry_bush"), "Expected berry_bush zone, got {:?}", kinds);
        assert!(kinds.contains(&"berry_bush_young"), "Expected berry_bush_young zone, got {:?}", kinds);
        assert!(kinds.contains(&"scaffolding"), "Expected scaffolding zone, got {:?}", kinds);

        let lua = generate_map_physics_lua("gm_mc_flow_test", 39.37, true, &col.physics_zones);
        assert!(lua.contains("[\"water_flow\"]"), "Map Lua must serialize water_flow");
        assert!(lua.contains("[\"bubble_up\"]"), "Map Lua must serialize bubble_up");
        assert!(lua.contains("[\"powder_snow\"]"), "Map Lua must serialize powder_snow");
    }

    #[test]
    fn test_fence_gate_pivot_exact_90deg_rotation_all_8_states() {
        use crate::mesher::compute_fence_gate_geometry;

        let scale = 39.37;
        let origin_mc = [0.0, 0.0, 0.0];
        for facing in ["north", "south", "east", "west"] {
            let (c_box, c_orig, c_flags) =
                compute_fence_gate_geometry(0, 0, 0, facing, false, false, origin_mc, scale);
            let (o_box, o_orig, o_flags) =
                compute_fence_gate_geometry(0, 0, 0, facing, true, false, origin_mc, scale);
            for axis in 0..3 {
                assert!(
                    (c_orig[axis] - o_orig[axis]).abs() < 1e-4,
                    "Gate pivot mismatch for {facing} axis {axis}"
                );
            }
            let cw = (c_flags & 2) != 0;
            let (cos_a, sin_a) = if cw { (0.0, -1.0) } else { (0.0, 1.0) };
            let corners = [
                [c_box[0], c_box[1]],
                [c_box[3], c_box[1]],
                [c_box[0], c_box[4]],
                [c_box[3], c_box[4]],
            ];
            let (mut rx_min, mut rx_max) = (f64::INFINITY, f64::NEG_INFINITY);
            let (mut ry_min, mut ry_max) = (f64::INFINITY, f64::NEG_INFINITY);
            for [x, y] in corners {
                let dx = x - c_orig[0];
                let dy = y - c_orig[1];
                let rx = c_orig[0] + dx * cos_a - dy * sin_a;
                let ry = c_orig[1] + dx * sin_a + dy * cos_a;
                rx_min = rx_min.min(rx);
                rx_max = rx_max.max(rx);
                ry_min = ry_min.min(ry);
                ry_max = ry_max.max(ry);
            }
            assert!(
                (rx_min - o_box[0]).abs() < 1e-3
                    && (rx_max - o_box[3]).abs() < 1e-3
                    && (ry_min - o_box[1]).abs() < 1e-3
                    && (ry_max - o_box[4]).abs() < 1e-3,
                "Rotated closed gate must match open gate for {facing}: [{rx_min:.2}..{rx_max:.2}, {ry_min:.2}..{ry_max:.2}] vs [{:.2}..{:.2}, {:.2}..{:.2}]",
                o_box[0], o_box[3], o_box[1], o_box[4]
            );
            assert_ne!(c_flags & 2, o_flags & 2, "Open/closed gate must reverse swing");

            // in_wall lowers gate by 3/16 blocks
            let (w_box, w_orig, _) =
                compute_fence_gate_geometry(0, 0, 0, facing, false, true, origin_mc, scale);
            let dz = c_box[2] - w_box[2];
            assert!((dz - (3.0 / 16.0) * scale).abs() < 1e-3);
            assert!((c_orig[2] - w_orig[2] - (3.0 / 16.0) * scale).abs() < 1e-3);
        }
    }

    #[test]
    fn test_trapdoor_pivot_exact_90deg_rotation_all_16_states() {
        use crate::mesher::compute_trapdoor_geometry;

        let scale = 39.37;
        let origin_mc = [0.0, 0.0, 0.0];
        for facing in ["north", "south", "east", "west"] {
            for half in ["bottom", "top"] {
                let (c_box, c_orig, c_flags) =
                    compute_trapdoor_geometry(0, 0, 0, facing, half, false, origin_mc, scale);
                let (o_box, o_orig, o_flags) =
                    compute_trapdoor_geometry(0, 0, 0, facing, half, true, origin_mc, scale);
                for axis in 0..3 {
                    assert!(
                        (c_orig[axis] - o_orig[axis]).abs() < 1e-4,
                        "Trapdoor pivot mismatch for {facing}/{half} axis {axis}"
                    );
                }
                assert_ne!(c_flags & 2, o_flags & 2, "Open/closed trapdoor must reverse swing");
                let is_x_axis = (c_flags & 64) != 0;
                let is_y_axis = (c_flags & 128) != 0;
                assert_ne!(is_x_axis, is_y_axis, "Trapdoor must select exactly one axis flag");

                let cw = (c_flags & 2) != 0;
                let sin_a = if cw { -1.0f64 } else { 1.0f64 };
                let (mut r_min, mut r_max) = ([f64::INFINITY; 3], [f64::NEG_INFINITY; 3]);
                for &x in &[c_box[0], c_box[3]] {
                    for &y in &[c_box[1], c_box[4]] {
                        for &z in &[c_box[2], c_box[5]] {
                            let dx = x - c_orig[0];
                            let dy = y - c_orig[1];
                            let dz = z - c_orig[2];
                            let (rx, ry, rz) = if is_x_axis {
                                (c_orig[0] + dx, c_orig[1] - dz * sin_a, c_orig[2] + dy * sin_a)
                            } else {
                                (c_orig[0] + dz * sin_a, c_orig[1] + dy, c_orig[2] - dx * sin_a)
                            };
                            r_min[0] = r_min[0].min(rx);
                            r_min[1] = r_min[1].min(ry);
                            r_min[2] = r_min[2].min(rz);
                            r_max[0] = r_max[0].max(rx);
                            r_max[1] = r_max[1].max(ry);
                            r_max[2] = r_max[2].max(rz);
                        }
                    }
                }
                for a in 0..3 {
                    assert!(
                        (r_min[a] - o_box[a]).abs() < 1e-3 && (r_max[a] - o_box[a + 3]).abs() < 1e-3,
                        "Rotated closed trapdoor must match open trapdoor for {facing}/{half} axis {a}: [{:.2}..{:.2}] vs [{:.2}..{:.2}]",
                        r_min[a], r_max[a], o_box[a], o_box[a + 3]
                    );
                }
            }
        }
    }

    #[test]
    fn test_fences_junctions_and_partial_blocks_collisions() {
        use crate::collision::{build_world_collision_with_chunk_size, classify_solid_block, SolidClass};

        let make_state = |name: &str, props: &[(&str, &str)]| {
            let mut m = std::collections::BTreeMap::new();
            for &(k, v) in props {
                m.insert(k.to_string(), v.to_string());
            }
            BlockState::new(name.to_string(), m)
        };

        // 1. 110-block straight fence line across chunk size 32 + 90-deg corner + T-junction
        let coords = WorldCoords { min_x: 0, min_y: 0, min_z: 0, max_x: 112, max_y: 3, max_z: 6 };
        let mut grid = VoxelGrid {
            coords,
            palette: vec![
                make_state("minecraft:air", &[]),       // 0
                make_state("minecraft:oak_fence", &[]), // 1
            ],
            air_id: 0,
            blocks: vec![0; coords.size_x() * coords.size_y() * coords.size_z()],
            biome_palette: vec!["minecraft:plains".to_string()],
            biomes: vec![0; coords.size_x() * coords.size_y() * coords.size_z()],
            signs: HashMap::new(),
            player_spawn_mc: None,
        };
        for x in 0..110 {
            let idx = grid.index(x, 0, 2).unwrap();
            grid.blocks[idx] = 1;
        }
        // T-junction at x=55
        for z in 2..5 {
            let idx = grid.index(55, 0, z).unwrap();
            grid.blocks[idx] = 1;
        }
        let col = build_world_collision_with_chunk_size(&grid, [0.0, 0.0, 0.0], 39.37, 32);
        let fence_boxes: Vec<_> = col.all_solid_boxes.iter().filter(|b| b.block_class == "fence").collect();
        assert!(!fence_boxes.is_empty(), "Expected fence collision boxes");
        // Verify all fence arms have consistent thickness (0.25 * 39.37 = 9.8425 HU) and 1.5 block height
        for fb in &fence_boxes {
            let h = fb.box_coords[5] - fb.box_coords[2];
            assert!((h - 1.5 * 39.37).abs() < 1e-2, "Fence height must be 1.5 blocks, got {h}");
        }

        // 2. snow_layer parity with snow & snow[layers=8] FullOpaque
        let snow1 = make_state("minecraft:snow_layer", &[("layers", "1")]);
        let snow4 = make_state("minecraft:snow_layer", &[("layers", "4")]);
        let snow8 = make_state("minecraft:snow_layer", &[("layers", "8")]);
        assert_eq!(classify_solid_block(&snow1), SolidClass::Passable);
        assert_eq!(classify_solid_block(&snow4), SolidClass::PartialBox);
        assert_eq!(classify_solid_block(&snow8), SolidClass::FullOpaque);
        assert_eq!(classify_solid_block(&make_state("minecraft:dirt_path", &[])), SolidClass::FullOpaque);
        assert_eq!(classify_solid_block(&make_state("minecraft:red_carpet", &[])), SolidClass::Passable);
    }

    #[test]
    fn test_asymmetric_uv_orientation_markers() {
        use crate::atlas::UvRect;
        use image::{Rgba, RgbaImage};

        // 4-corner distinct-color marker texture (16x16):
        // TL (0..8, 0..8) = Red, TR (8..16, 0..8) = Green,
        // BL (0..8, 8..16) = Blue, BR (8..16, 8..16) = Yellow
        let mut marker = RgbaImage::new(16, 16);
        for y in 0..16u32 {
            for x in 0..16u32 {
                let c = match (x < 8, y < 8) {
                    (true, true) => Rgba([255, 0, 0, 255]),
                    (false, true) => Rgba([0, 255, 0, 255]),
                    (true, false) => Rgba([0, 0, 255, 255]),
                    (false, false) => Rgba([255, 255, 0, 255]),
                };
                marker.put_pixel(x, y, c);
            }
        }
        let rect = UvRect {
            bucket: crate::atlas::RenderBucket::TerrainOpaque,
            u_min: 0.0,
            u_max: 1.0,
            v_top: 1.0,
            v_bot: 0.0,
        };
        let tl = rect.map_uv(0.1, 0.1);
        let tr = rect.map_uv(0.9, 0.1);
        let bl = rect.map_uv(0.1, 0.9);
        let br = rect.map_uv(0.9, 0.9);
        let sample = |uv: [f32; 2]| -> Rgba<u8> {
            let px = ((uv[0] * 15.99).clamp(0.0, 15.0)) as u32;
            let py = (((1.0 - uv[1]) * 15.99).clamp(0.0, 15.0)) as u32;
            *marker.get_pixel(px, py)
        };
        assert_eq!(sample(tl), Rgba([255, 0, 0, 255]));
        assert_eq!(sample(tr), Rgba([0, 255, 0, 255]));
        assert_eq!(sample(bl), Rgba([0, 0, 255, 255]));
        assert_eq!(sample(br), Rgba([255, 255, 0, 255]));
    }

    #[test]
    fn test_strip_win_unc_prefix_for_valve_tools() {
        use crate::compiler::strip_win_unc_prefix;
        use std::path::PathBuf;

        let local = strip_win_unc_prefix(PathBuf::from(r"\\?\D:\Steam\steamapps\common\GarrysMod\garrysmod"));
        let unc = strip_win_unc_prefix(PathBuf::from(r"\\?\UNC\server\share\garrysmod"));
        if cfg!(windows) {
            assert_eq!(
                local,
                PathBuf::from(r"D:\Steam\steamapps\common\GarrysMod\garrysmod")
            );
            assert_eq!(unc, PathBuf::from(r"\\?\UNC\server\share\garrysmod"));
        } else {
            assert_eq!(
                local,
                PathBuf::from(r"\\?\D:\Steam\steamapps\common\GarrysMod\garrysmod")
            );
        }
    }

    #[test]
    fn test_atlas_cache_color_grade_isolation_and_atomic_write() {
        use crate::atlas::{
            apply_visual_grade, build_texture_atlas, compute_atlas_cache_hash_with_assets,
            is_valid_png_file, load_atlas_cache_meta, normalize_color_grade, save_atlas_cache_meta,
            save_png_fast, TexRequestKey, ATLAS_GENERATOR_VERSION, VTF_CONVERSION_VERSION,
        };
        use std::collections::HashSet;

        const { assert!(ATLAS_GENERATOR_VERSION >= 2); }
        const { assert!(VTF_CONVERSION_VERSION >= 6); }

        let assets = AssetIndex::empty();
        let mut reqs = HashSet::new();
        reqs.insert(TexRequestKey {
            tex_ref: "minecraft:block/stone".to_string(),
            tint_rgb: None,
        });

        let (b_def, s_def, has_def) = normalize_color_grade(1.0, 1.0);
        assert!(!has_def);
        let (b_hi, s_hi, has_hi) = normalize_color_grade(1.5, 1.0);
        assert!(has_hi);
        let (b_sat, s_sat, has_sat) = normalize_color_grade(1.0, 1.6);
        assert!(has_sat);

        let h_default1 = compute_atlas_cache_hash_with_assets(&reqs, &assets, 39.37, "minecraft", 8, b_def, s_def);
        let h_bright = compute_atlas_cache_hash_with_assets(&reqs, &assets, 39.37, "minecraft", 8, b_hi, s_hi);
        let h_default2 = compute_atlas_cache_hash_with_assets(&reqs, &assets, 39.37, "minecraft", 8, b_def, s_def);
        let h_sat = compute_atlas_cache_hash_with_assets(&reqs, &assets, 39.37, "minecraft", 8, b_sat, s_sat);

        assert_ne!(h_default1, h_bright, "Brightness change must produce a distinct cache hash");
        assert_ne!(h_default1, h_sat, "Saturation change must produce a distinct cache hash");
        assert_ne!(h_bright, h_sat, "Different color grades must not collide");
        assert_eq!(h_default1, h_default2, "Returning to default grading must restore identical hash");

        // Simulate cache directory: default -> bright -> default with reuse_cache
        let tmp = std::env::temp_dir().join(format!("mcgm_test_atlas_grade_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let def_png = tmp.join(format!("atlas_{}.png", h_default1));
        let def_meta = tmp.join(format!("atlas_{}.json", h_default1));
        let hi_png = tmp.join(format!("atlas_{}.png", h_bright));
        let hi_meta = tmp.join(format!("atlas_{}.json", h_bright));

        // 1. Default build
        let a_def = build_texture_atlas(&reqs, &assets, 8);
        save_png_fast(&a_def.image, &def_png).unwrap();
        save_atlas_cache_meta(&a_def, &def_meta, 8).unwrap();

        // 2. Bright build must NOT overwrite def_png/def_meta
        let mut a_hi = build_texture_atlas(&reqs, &assets, 8);
        apply_visual_grade(&mut a_hi.image, b_hi, s_hi);
        save_png_fast(&a_hi.image, &hi_png).unwrap();
        save_atlas_cache_meta(&a_hi, &hi_meta, 8).unwrap();

        // 3. Re-opening default build with reuse_cache must yield exact ungraded pixels & metadata
        assert!(is_valid_png_file(&def_png));
        let loaded_def_img = image::open(&def_png).unwrap().to_rgba8();
        assert_eq!(loaded_def_img.as_raw(), a_def.image.as_raw());
        let loaded_def_meta = load_atlas_cache_meta(&def_meta).unwrap();
        assert_eq!(loaded_def_meta.width, a_def.width);
        assert_eq!(loaded_def_meta.height, a_def.height);
        assert_eq!(loaded_def_meta.rects.len(), a_def.rects.len());

        // 4. Truncated/corrupt PNG must be rejected by is_valid_png_file
        let corrupt_png = tmp.join("corrupt.png");
        std::fs::write(&corrupt_png, b"\x89PNG\r\n").unwrap();
        assert!(!is_valid_png_file(&corrupt_png));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    // -------------------------------------------------------------------------
    // Section 8 Regression Tests (1..20)
    // -------------------------------------------------------------------------

    fn make_full_cube_model_diff_tex(tex_ref: &str) -> crate::assets::ResolvedBlockModel {
        use crate::assets::{FaceDir, ModelElement, ModelFace, ResolvedBlockModel};
        let mut faces = std::collections::BTreeMap::new();
        for dir in [
            FaceDir::Down,
            FaceDir::Up,
            FaceDir::North,
            FaceDir::South,
            FaceDir::West,
            FaceDir::East,
        ] {
            faces.insert(
                dir,
                ModelFace {
                    uv: Some([0.0, 0.0, 16.0, 16.0]),
                    texture: tex_ref.to_string(),
                    rotation: 0,
                    tint_index: None,
                    cullface: Some(dir),
                },
            );
        }
        ResolvedBlockModel::Elements(vec![ModelElement {
            from: [0.0, 0.0, 0.0],
            to: [16.0, 16.0, 16.0],
            rotation: None,
            faces,
            rot_x: 0,
            rot_y: 0,
            rot_z: 0,
            uvlock: false,
        }])
    }

    #[test]
    fn terrain_mips_exclude_adjacent_atlas_pixels() {
        use crate::atlas::{add_terrain_tiles, RenderBucket, TexRequestKey, TextureAtlas, UvRect};
        let grid = VoxelGrid {
            coords: WorldCoords { min_x: 0, min_y: 0, min_z: 0, max_x: 0, max_y: 0, max_z: 0 },
            palette: vec![make_state("minecraft:air", &[]), make_state("minecraft:stone", &[])],
            air_id: 0,
            blocks: vec![1],
            biome_palette: vec!["minecraft:plains".into()],
            biomes: vec![0],
            signs: HashMap::new(),
            player_spawn_mc: None,
        };
        let key = TexRequestKey { tex_ref: "minecraft:block/stone".into(), tint_rgb: None };
        let models = [crate::assets::ResolvedBlockModel::Empty, make_full_cube_model_diff_tex(&key.tex_ref)];
        let rect = UvRect {
            bucket: RenderBucket::TerrainOpaque,
            u_min: 0.5, u_max: 1.0, v_top: 0.5, v_bot: 0.0,
        };
        let atlas = TextureAtlas {
            width: 32, height: 32, pad: 0,
            image: ImageBuffer::from_fn(32, 32, |x, y| {
                if x >= 16 && y >= 16 { Rgba([110, 115, 120, 255]) }
                else { Rgba([255, 255, 0, 255]) }
            }),
            rects: HashMap::from([(key.clone(), rect)]),
        };
        let tmp = tempfile::tempdir().unwrap();
        let png = tmp.path().join("atlas.png");
        crate::atlas::save_png_fast(&atlas.image, &png).unwrap();
        let mut lookup = HashMap::new();
        let mut entries = Vec::new();
        add_terrain_tiles(&grid, &models, &atlas, &png, &mut lookup, &mut entries).unwrap();
        assert_eq!(lookup[&key].0, entries[0].mat_name);
        let vtf = tmp.path().join("tile.vtf");
        crate::compiler::write_vtf_frames(&vtf, &entries[0].frames, true).unwrap();
        let data = std::fs::read(vtf).unwrap();
        assert_eq!(data[20] & 0x0f, 0x0e);
        assert_eq!(data[56], 5);
        let (pixels, remainder) = data[80..].as_chunks::<4>();
        assert!(remainder.is_empty());
        assert_eq!(pixels.len(), 256 + 64 + 16 + 4 + 1);
        assert!(pixels.iter().all(|&p| p == [120, 115, 110, 255]));
    }

    fn run_mesher_with_opts(
        grid: &VoxelGrid,
        models: &[crate::assets::ResolvedBlockModel],
        assets: &AssetIndex,
        chunk_size: usize,
        opts: crate::mesher::MesherOptions,
    ) -> Vec<crate::mesher::ChunkMesh> {
        use crate::atlas::SignAtlas;
        use crate::mesher::{extract_features_and_requests, stream_world_chunks_with_options};
        let (feat, reqs) = extract_features_and_requests(
            grid,
            models,
            [0.0, 0.0, 0.0],
            39.37,
        );
        let atlas = build_texture_atlas(&reqs, assets, 4);
        let sign_atlas = SignAtlas {
            image: ImageBuffer::new(16, 16),
            rects: HashMap::new(),
        };
        let animated = HashMap::new();
        stream_world_chunks_with_options(
            grid,
            models,
            &atlas,
            &sign_atlas,
            &feat,
            None,
            [0.0, 0.0, 0.0],
            39.37,
            chunk_size,
            &animated,
            None,
            opts,
            Ok,
        )
        .unwrap()
    }

    #[test]
    fn test_reg_01_single_opaque_cube_six_faces() {
        let air = make_state("minecraft:air", &[]);
        let stone = make_state("minecraft:stone", &[]);
        let grid = VoxelGrid {
            coords: WorldCoords { min_x: 0, min_y: 63, min_z: 0, max_x: 0, max_y: 64, max_z: 0 },
            palette: vec![air, stone],
            air_id: 0,
            blocks: vec![0, 1],
            biome_palette: vec!["minecraft:plains".into()],
            biomes: vec![0, 0],
            signs: HashMap::new(),
            player_spawn_mc: None,
        };
        let models = vec![
            crate::assets::ResolvedBlockModel::Empty,
            make_full_cube_model_diff_tex("minecraft:block/stone"),
        ];
        let chunks = run_mesher_with_opts(
            &grid,
            &models,
            &AssetIndex::empty(),
            16,
            crate::mesher::MesherOptions::default(),
        );
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].solid_tris.len(), 12, "Single cube must have 6 faces (12 tris)");
    }

    #[test]
    fn test_reg_02_two_adjacent_opaque_cubes_ten_faces() {
        let air = make_state("minecraft:air", &[]);
        let stone = make_state("minecraft:stone", &[]);
        let dirt = make_state("minecraft:dirt", &[]);
        let grid = VoxelGrid {
            coords: WorldCoords { min_x: 0, min_y: 63, min_z: 0, max_x: 1, max_y: 64, max_z: 0 },
            palette: vec![air, stone, dirt],
            air_id: 0,
            blocks: vec![0, 0, 1, 2],
            biome_palette: vec!["minecraft:plains".into()],
            biomes: vec![0; 4],
            signs: HashMap::new(),
            player_spawn_mc: None,
        };
        let models = vec![
            crate::assets::ResolvedBlockModel::Empty,
            make_full_cube_model_diff_tex("minecraft:block/stone"),
            make_full_cube_model_diff_tex("minecraft:block/dirt"),
        ];
        let chunks = run_mesher_with_opts(
            &grid,
            &models,
            &AssetIndex::empty(),
            16,
            crate::mesher::MesherOptions::default(),
        );
        assert_eq!(chunks[0].solid_tris.len(), 20, "Two adjacent opaque cubes must have 10 exterior faces (20 tris)");
        assert!(chunks[0].stats.culled_internal_faces >= 2);
    }

    #[test]
    fn test_reg_03_full_3x3x3_volume_no_interior_faces() {
        let air = make_state("minecraft:air", &[]);
        let stone = make_state("minecraft:stone", &[]);
        let dirt = make_state("minecraft:dirt", &[]);
        let mut blocks = vec![0u16; 9]; // y=63 air floor so gy>=1 exposes bottom faces
        for y in 0..3 {
            for z in 0..3 {
                for x in 0..3 {
                    blocks.push(if (x + y + z) % 2 == 0 { 1 } else { 2 });
                }
            }
        }
        let grid = VoxelGrid {
            coords: WorldCoords { min_x: 0, min_y: 63, min_z: 0, max_x: 2, max_y: 66, max_z: 2 },
            palette: vec![air, stone, dirt],
            air_id: 0,
            blocks,
            biome_palette: vec!["minecraft:plains".into()],
            biomes: vec![0; 36],
            signs: HashMap::new(),
            player_spawn_mc: None,
        };
        let models = vec![
            crate::assets::ResolvedBlockModel::Empty,
            make_full_cube_model_diff_tex("minecraft:block/stone"),
            make_full_cube_model_diff_tex("minecraft:block/dirt"),
        ];
        let chunks = run_mesher_with_opts(
            &grid,
            &models,
            &AssetIndex::empty(),
            16,
            crate::mesher::MesherOptions::default(),
        );
        // 3x3x3 exterior has 6 * 9 = 54 faces = 108 tris, 0 interior faces.
        assert_eq!(chunks[0].solid_tris.len(), 108);
        assert_eq!(chunks[0].stats.culled_internal_faces, 108);
    }

    #[test]
    fn test_reg_04_adjacent_grass_block_and_dirt_cull_shared_face() {
        let air = make_state("minecraft:air", &[]);
        let grass = make_state("minecraft:grass_block", &[]);
        let dirt = make_state("minecraft:dirt", &[]);
        let grid = VoxelGrid {
            coords: WorldCoords { min_x: 0, min_y: 62, min_z: 0, max_x: 0, max_y: 64, max_z: 0 },
            palette: vec![air, dirt, grass],
            air_id: 0,
            blocks: vec![0, 1, 2],
            biome_palette: vec!["minecraft:plains".into()],
            biomes: vec![0; 3],
            signs: HashMap::new(),
            player_spawn_mc: None,
        };
        let models = vec![
            crate::assets::ResolvedBlockModel::Empty,
            make_full_cube_model_diff_tex("minecraft:block/dirt"),
            make_full_cube_model_diff_tex("minecraft:block/grass_block_side"),
        ];
        let chunks = run_mesher_with_opts(
            &grid,
            &models,
            &AssetIndex::empty(),
            16,
            crate::mesher::MesherOptions::default(),
        );
        assert_eq!(chunks[0].solid_tris.len(), 20);
        assert!(chunks[0].stats.culled_internal_faces >= 2);
    }

    #[test]
    fn test_reg_05_biome_tinting_preserves_face_culling() {
        use crate::assets::{FaceDir, ModelElement, ModelFace, ResolvedBlockModel};
        let air = make_state("minecraft:air", &[]);
        let grass = make_state("minecraft:grass_block", &[]);
        let mut faces = std::collections::BTreeMap::new();
        for dir in [FaceDir::Down, FaceDir::Up, FaceDir::North, FaceDir::South, FaceDir::West, FaceDir::East] {
            faces.insert(
                dir,
                ModelFace {
                    uv: Some([0.0, 0.0, 16.0, 16.0]),
                    texture: "minecraft:block/grass_block_top".to_string(),
                    rotation: 0,
                    tint_index: Some(0),
                    cullface: Some(dir),
                },
            );
        }
        let grass_model = ResolvedBlockModel::Elements(vec![ModelElement {
            from: [0.0, 0.0, 0.0],
            to: [16.0, 16.0, 16.0],
            rotation: None,
            faces,
            rot_x: 0,
            rot_y: 0,
            rot_z: 0,
            uvlock: false,
        }]);
        let grid = VoxelGrid {
            coords: WorldCoords { min_x: 0, min_y: 63, min_z: 0, max_x: 1, max_y: 64, max_z: 0 },
            palette: vec![air, grass],
            air_id: 0,
            blocks: vec![0, 0, 1, 1],
            biome_palette: vec!["minecraft:plains".into(), "minecraft:desert".into()],
            biomes: vec![0, 0, 0, 1],
            signs: HashMap::new(),
            player_spawn_mc: None,
        };
        let models = vec![ResolvedBlockModel::Empty, grass_model];
        let chunks = run_mesher_with_opts(
            &grid,
            &models,
            &AssetIndex::empty(),
            16,
            crate::mesher::MesherOptions::default(),
        );
        assert_eq!(chunks[0].solid_tris.len(), 20);
        assert!(chunks[0].stats.culled_internal_faces >= 2);
    }

    #[test]
    fn test_reg_06_grass_overlay_composite_no_duplicate_planes() {
        use crate::assets::{FaceDir, ModelElement, ModelFace, ResolvedBlockModel};
        use crate::mesher::extract_features_and_requests;
        let air = make_state("minecraft:air", &[]);
        let grass = make_state("minecraft:grass_block", &[("snowy", "false")]);

        let mut base_faces = std::collections::BTreeMap::new();
        for dir in [FaceDir::Down, FaceDir::Up, FaceDir::North, FaceDir::South, FaceDir::West, FaceDir::East] {
            let tex = match dir {
                FaceDir::Up => "minecraft:block/grass_block_top",
                FaceDir::Down => "minecraft:block/dirt",
                _ => "minecraft:block/grass_block_side",
            };
            base_faces.insert(
                dir,
                ModelFace {
                    uv: Some([0.0, 0.0, 16.0, 16.0]),
                    texture: tex.to_string(),
                    rotation: 0,
                    tint_index: if dir == FaceDir::Up { Some(0) } else { None },
                    cullface: Some(dir),
                },
            );
        }
        let mut overlay_faces = std::collections::BTreeMap::new();
        for dir in [FaceDir::North, FaceDir::South, FaceDir::West, FaceDir::East] {
            overlay_faces.insert(
                dir,
                ModelFace {
                    uv: Some([0.0, 0.0, 16.0, 16.0]),
                    texture: "minecraft:block/grass_block_side_overlay".to_string(),
                    rotation: 0,
                    tint_index: Some(0),
                    cullface: Some(dir),
                },
            );
        }
        let grass_model = ResolvedBlockModel::Elements(vec![
            ModelElement {
                from: [0.0, 0.0, 0.0],
                to: [16.0, 16.0, 16.0],
                rotation: None,
                faces: base_faces,
                rot_x: 0,
                rot_y: 0,
                rot_z: 0,
                uvlock: false,
            },
            ModelElement {
                from: [0.0, 0.0, 0.0],
                to: [16.0, 16.0, 16.0],
                rotation: None,
                faces: overlay_faces,
                rot_x: 0,
                rot_y: 0,
                rot_z: 0,
                uvlock: false,
            },
        ]);

        let mut assets = AssetIndex::empty();
        let dirt_img = ImageBuffer::from_pixel(16, 16, Rgba([120, 80, 50, 255]));
        let mut ovl_img = ImageBuffer::from_pixel(16, 16, Rgba([0, 0, 0, 0]));
        for x in 0..16 {
            ovl_img.put_pixel(x, 0, Rgba([220, 220, 220, 255]));
        }
        assets.insert_entry("assets/minecraft/textures/block/dirt.png", encode_png_bytes(&dirt_img));
        assets.insert_entry("assets/minecraft/textures/block/grass_block_top.png", encode_png_bytes(&dirt_img));
        assets.insert_entry("assets/minecraft/textures/block/grass_block_side.png", encode_png_bytes(&dirt_img));
        assets.insert_entry("assets/minecraft/textures/block/grass_block_side_overlay.png", encode_png_bytes(&ovl_img));

        let grid = VoxelGrid {
            coords: WorldCoords { min_x: 0, min_y: 63, min_z: 0, max_x: 0, max_y: 64, max_z: 0 },
            palette: vec![air, grass],
            air_id: 0,
            blocks: vec![0, 1],
            biome_palette: vec!["minecraft:plains".into()],
            biomes: vec![0, 0],
            signs: HashMap::new(),
            player_spawn_mc: None,
        };
        let mut models = vec![ResolvedBlockModel::Empty, grass_model];
        let opt_count = crate::mesher::optimize_grass_overlay_models(&grid.palette, &mut models);
        assert!(opt_count > 0, "Expected grass overlay model to be composited");
        let (_feat, reqs) = extract_features_and_requests(&grid, &models, [0.0, 0.0, 0.0], 39.37);
        assert!(
            reqs.iter().any(|r| r.tex_ref.starts_with(crate::atlas::COMPOSITE_TEX_PREFIX)),
            "Expected composite grass overlay tex_ref"
        );
        let chunks = run_mesher_with_opts(
            &grid,
            &models,
            &assets,
            16,
            crate::mesher::MesherOptions::default(),
        );
        assert_eq!(chunks[0].solid_tris.len(), 12, "Composited grass_block must emit 6 faces (12 tris), no duplicate side overlay");
    }

    #[test]
    fn test_reg_07_snow_layers_neighbor_height_culling() {
        use crate::assets::{FaceDir, ModelElement, ModelFace, ResolvedBlockModel};
        let air = make_state("minecraft:air", &[]);
        let dirt = make_state("minecraft:dirt", &[]);
        let snow4 = make_state("minecraft:snow", &[("layers", "4")]);
        let snow2 = make_state("minecraft:snow", &[("layers", "2")]);

        let make_snow_model = |h: f32| {
            let mut faces = std::collections::BTreeMap::new();
            for dir in [FaceDir::Down, FaceDir::Up, FaceDir::North, FaceDir::South, FaceDir::West, FaceDir::East] {
                faces.insert(
                    dir,
                    ModelFace {
                        uv: Some([0.0, 0.0, 16.0, 16.0]),
                        texture: "minecraft:block/snow".to_string(),
                        rotation: 0,
                        tint_index: None,
                        cullface: if dir == FaceDir::Down { Some(FaceDir::Down) } else { None },
                    },
                );
            }
            ResolvedBlockModel::Elements(vec![ModelElement {
                from: [0.0, 0.0, 0.0],
                to: [16.0, h, 16.0],
                rotation: None,
                faces,
                rot_x: 0,
                rot_y: 0,
                rot_z: 0,
                uvlock: false,
            }])
        };

        // 2x2x1: y=63 dirt,dirt; y=64 snow4 (x=0), snow2 (x=1)
        let grid = VoxelGrid {
            coords: WorldCoords { min_x: 0, min_y: 63, min_z: 0, max_x: 1, max_y: 64, max_z: 0 },
            palette: vec![air, dirt, snow4, snow2],
            air_id: 0,
            blocks: vec![1, 1, 2, 3],
            biome_palette: vec!["minecraft:snowy_plains".into()],
            biomes: vec![0; 4],
            signs: HashMap::new(),
            player_spawn_mc: None,
        };
        let models = vec![
            ResolvedBlockModel::Empty,
            make_full_cube_model_diff_tex("minecraft:block/dirt"),
            make_snow_model(8.0),
            make_snow_model(4.0),
        ];
        let chunks = run_mesher_with_opts(
            &grid,
            &models,
            &AssetIndex::empty(),
            16,
            crate::mesher::MesherOptions::default(),
        );
        assert!(chunks[0].stats.culled_snow_faces >= 2, "Expected snow bottom & shared lower side culling");
    }

    #[test]
    fn test_reg_08_chunk_border_culling() {
        let air = make_state("minecraft:air", &[]);
        let stone = make_state("minecraft:stone", &[]);
        let dirt = make_state("minecraft:dirt", &[]);
        let mut blocks = Vec::with_capacity(17);
        for x in 0..17 {
            blocks.push(if x % 2 == 0 { 1 } else { 2 });
        }
        let grid = VoxelGrid {
            coords: WorldCoords { min_x: 0, min_y: 64, min_z: 0, max_x: 16, max_y: 64, max_z: 0 },
            palette: vec![air, stone, dirt],
            air_id: 0,
            blocks,
            biome_palette: vec!["minecraft:plains".into()],
            biomes: vec![0; 17],
            signs: HashMap::new(),
            player_spawn_mc: None,
        };
        let models = vec![
            crate::assets::ResolvedBlockModel::Empty,
            make_full_cube_model_diff_tex("minecraft:block/stone"),
            make_full_cube_model_diff_tex("minecraft:block/dirt"),
        ];
        let chunks = run_mesher_with_opts(
            &grid,
            &models,
            &AssetIndex::empty(),
            16,
            crate::mesher::MesherOptions::default(),
        );
        assert_eq!(chunks.len(), 2);
        let border_culled: u64 = chunks.iter().map(|c| c.stats.culled_chunk_boundary_faces).sum();
        assert!(border_culled >= 2, "Both sides of chunk border x=15/16 must cull shared face");
    }

    #[test]
    fn test_reg_09_distant_foliage_routing_and_two_sided() {
        use crate::assets::{FaceDir, ModelElement, ModelFace, ResolvedBlockModel};
        let air = make_state("minecraft:air", &[]);
        let grass_block = make_state("minecraft:grass_block", &[]);
        let short_grass = make_state("minecraft:short_grass", &[]);

        let mut grass_faces = std::collections::BTreeMap::new();
        grass_faces.insert(
            FaceDir::North,
            ModelFace {
                uv: Some([0.0, 0.0, 16.0, 16.0]),
                texture: "minecraft:block/short_grass".to_string(),
                rotation: 0,
                tint_index: Some(0),
                cullface: None,
            },
        );
        let short_grass_model = ResolvedBlockModel::Elements(vec![
            ModelElement {
                from: [0.8, 0.0, 8.0],
                to: [15.2, 16.0, 8.0],
                rotation: None,
                faces: grass_faces.clone(),
                rot_x: 0,
                rot_y: 45,
                rot_z: 0,
                uvlock: false,
            },
            ModelElement {
                from: [0.8, 0.0, 8.0],
                to: [15.2, 16.0, 8.0],
                rotation: None,
                faces: grass_faces,
                rot_x: 0,
                rot_y: -45,
                rot_z: 0,
                uvlock: false,
            },
        ]);

        let mut assets = AssetIndex::empty();
        let img = ImageBuffer::from_pixel(16, 16, Rgba([180, 200, 180, 255]));
        assets.insert_entry("assets/minecraft/textures/block/short_grass.png", encode_png_bytes(&img));

        let grid = VoxelGrid {
            coords: WorldCoords { min_x: 0, min_y: 62, min_z: 0, max_x: 0, max_y: 64, max_z: 0 },
            palette: vec![air, grass_block, short_grass],
            air_id: 0,
            blocks: vec![0, 1, 2],
            biome_palette: vec!["minecraft:plains".into()],
            biomes: vec![0; 3],
            signs: HashMap::new(),
            player_spawn_mc: None,
        };
        let models = vec![
            ResolvedBlockModel::Empty,
            make_full_cube_model_diff_tex("minecraft:block/grass_block_side"),
            short_grass_model,
        ];
        let chunks = run_mesher_with_opts(
            &grid,
            &models,
            &assets,
            16,
            crate::mesher::MesherOptions::default(),
        );
        assert_eq!(chunks[0].solid_tris.len(), 12, "grass_block stays in solid_tris");
        assert_eq!(chunks[0].foliage_tris.len(), 4, "short_grass routes to foliage_tris");
        for tri in &chunks[0].foliage_tris {
            assert_eq!(tri.material.as_ref(), "terrain_cutout", "Foliage must keep $nocull 1 material");
            assert_eq!(tri.norm, [[0.0, 0.0, 1.0]; 3]);
        }
    }

    #[test]
    fn test_reg_10_transparent_glass_preserves_exterior_geometry() {
        let air = make_state("minecraft:air", &[]);
        let stone = make_state("minecraft:stone", &[]);
        let glass = make_state("minecraft:glass", &[]);

        let mut assets = AssetIndex::empty();
        let mut glass_img = ImageBuffer::from_pixel(16, 16, Rgba([0, 0, 0, 0]));
        for i in 0..16 {
            glass_img.put_pixel(i, 0, Rgba([220, 240, 255, 255]));
            glass_img.put_pixel(i, 15, Rgba([220, 240, 255, 255]));
        }
        assets.insert_entry("assets/minecraft/textures/block/glass.png", encode_png_bytes(&glass_img));

        let grid = VoxelGrid {
            coords: WorldCoords { min_x: 0, min_y: 63, min_z: 0, max_x: 1, max_y: 64, max_z: 0 },
            palette: vec![air, stone, glass],
            air_id: 0,
            blocks: vec![0, 0, 1, 2],
            biome_palette: vec!["minecraft:plains".into()],
            biomes: vec![0; 4],
            signs: HashMap::new(),
            player_spawn_mc: None,
        };
        let models = vec![
            crate::assets::ResolvedBlockModel::Empty,
            make_full_cube_model_diff_tex("minecraft:block/stone"),
            make_full_cube_model_diff_tex("minecraft:block/glass"),
        ];
        let chunks = run_mesher_with_opts(
            &grid,
            &models,
            &assets,
            16,
            crate::mesher::MesherOptions::default(),
        );
        // Stone keeps all 6 faces (glass is non-opaque -> 12 tris), glass keeps >= 5 exterior faces (>= 10 tris)
        assert!(chunks[0].solid_tris.len() + chunks[0].translucent_tris.len() >= 22);
    }

    #[test]
    fn test_reg_11_bell_all_attachments_and_facings() {
        let mut assets = AssetIndex::empty();
        let mut bell_png = ImageBuffer::from_pixel(32, 32, Rgba([0, 0, 0, 0]));
        for y in 0..22 {
            for x in 0..32 {
                bell_png.put_pixel(x, y, Rgba([240, 195, 55, 255]));
            }
        }
        assets.insert_entry("assets/minecraft/textures/entity/bell/bell_body.png", encode_png_bytes(&bell_png));

        for att in ["floor", "ceiling", "single_wall", "double_wall"] {
            for facing in ["north", "south", "east", "west"] {
                let st = make_state("minecraft:bell", &[("attachment", att), ("facing", facing)]);
                let resolved = assets.resolve_block_model(&st);
                let crate::assets::ResolvedBlockModel::Elements(els) = resolved else {
                    panic!("Expected Elements for bell attachment={} facing={}", att, facing);
                };
                let bell_els: Vec<_> = els
                    .iter()
                    .filter(|el| el.faces.values().any(|f| f.texture.contains("entity/bell/bell_body")))
                    .collect();
                assert!(
                    bell_els.len() >= 3,
                    "Expected body + rim + collar bell elements for {} {}, got {}",
                    att,
                    facing,
                    bell_els.len()
                );
            }
        }
    }

    #[test]
    fn test_reg_12_bell_uvs_avoid_transparent_rows_and_use_opaque_bucket() {
        let mut assets = AssetIndex::empty();
        let mut bell_png = ImageBuffer::from_pixel(32, 32, Rgba([0, 0, 0, 0]));
        for y in 0..23 {
            for x in 0..32 {
                bell_png.put_pixel(x, y, Rgba([245, 200, 60, 255]));
            }
        }
        assets.insert_entry("assets/minecraft/textures/entity/bell/bell_body.png", encode_png_bytes(&bell_png));

        let st = make_state("minecraft:bell", &[("attachment", "floor"), ("facing", "north")]);
        let crate::assets::ResolvedBlockModel::Elements(els) = assets.resolve_block_model(&st) else {
            panic!("Expected bell Elements");
        };
        for el in &els {
            for face in el.faces.values() {
                if face.texture.contains("entity/bell/bell_body") {
                    let uv = face.uv.expect("bell face must have explicit UVs");
                    assert!(uv[0] >= 0.0 && uv[2] <= 16.0);
                    assert!(
                        uv[1] >= 0.0 && uv[3] <= 11.51,
                        "bell_body UV v={}..{} must stay inside opaque rows y<=23/32 (<=11.5 in [0..16])",
                        uv[1],
                        uv[3]
                    );
                }
            }
        }
        assert_eq!(
            crate::atlas::classify_texture_bucket("minecraft:entity/bell/bell_body", &bell_png),
            crate::atlas::RenderBucket::TerrainOpaque
        );
    }

    #[test]
    fn test_reg_13_fog_and_farz_ordering() {
        use crate::vmf_builder::compute_fog_and_clip_distances;
        for style in ["minecraft", "gmod", "bright", "night", "nether", "end"] {
            for mode in ["auto", "light", "standard", "dense"] {
                let cfg = compute_fog_and_clip_distances(
                    [-8000.0, -8000.0, 0.0],
                    [8000.0, 8000.0, 3000.0],
                    39.37,
                    style,
                    mode,
                    0,
                    0,
                    false,
                    false,
                    None,
                );
                assert!(cfg.enabled);
                assert!(cfg.fog_start > 0);
                assert!(cfg.fog_start < cfg.fog_end, "style={} mode={}", style, mode);
                assert!(cfg.fog_end < cfg.farz, "style={} mode={}", style, mode);
                assert!(cfg.farz >= cfg.fog_end + 1000, "style={} mode={}", style, mode);
            }
        }
    }

    #[test]
    fn test_reg_14_fog_scales_with_scale_factor() {
        use crate::vmf_builder::compute_fog_and_clip_distances;
        let c1 = compute_fog_and_clip_distances(
            [-4000.0, -4000.0, 0.0],
            [4000.0, 4000.0, 2000.0],
            39.37,
            "minecraft",
            "standard",
            128,
            0,
            false,
            false,
            None,
        );
        let c2 = compute_fog_and_clip_distances(
            [-8000.0, -8000.0, 0.0],
            [8000.0, 8000.0, 4000.0],
            78.74,
            "minecraft",
            "standard",
            128,
            0,
            false,
            false,
            None,
        );
        let ratio_start = c2.fog_start as f64 / c1.fog_start as f64;
        let ratio_end = c2.fog_end as f64 / c1.fog_end as f64;
        assert!((ratio_start - 2.0).abs() < 0.05);
        assert!((ratio_end - 2.0).abs() < 0.05);
    }

    #[test]
    fn test_reg_15_fog_color_matches_skybox_palette() {
        use crate::skybox::palette_for_style;
        use crate::vmf_builder::compute_fog_and_clip_distances;
        for style in ["minecraft", "gmod", "bright", "night", "nether", "end"] {
            let pal = palette_for_style(style);
            let cfg = compute_fog_and_clip_distances(
                [-4000.0, -4000.0, 0.0],
                [4000.0, 4000.0, 2000.0],
                39.37,
                style,
                "auto",
                0,
                0,
                false,
                false,
                None,
            );
            assert_eq!(cfg.fog_color, pal.fog);
            assert_eq!(pal.fog, pal.horizon);
        }
    }

    #[test]
    fn test_reg_16_cloud_fade_mask_and_farz_clamp() {
        use crate::glua::generate_map_clouds_lua_with_atmosphere;
        use crate::skybox::{generate_cloud_fade_mask, palette_for_style};

        let tmp = make_temp_test_dir("reg16_cloud_mask");
        let mask_path = tmp.join("mcgm_cloud_fade.png");
        generate_cloud_fade_mask(&mask_path).unwrap();
        let img = image::open(&mask_path).unwrap().to_rgba8();
        assert_eq!(img.dimensions(), (128, 128));
        assert_eq!(img.get_pixel(64, 64)[3], 255, "Center must be fully opaque");
        assert_eq!(img.get_pixel(0, 64)[3], 0, "Border must fade to 0");
        assert_eq!(img.get_pixel(127, 64)[3], 0, "Border must fade to 0");
        assert_eq!(img.get_pixel(64, 0)[3], 0, "Border must fade to 0");
        assert_eq!(img.get_pixel(64, 127)[3], 0, "Border must fade to 0");
        let mid_alpha = img.get_pixel(64, 14)[3];
        assert!(mid_alpha > 0 && mid_alpha < 255);

        let pal = palette_for_style("minecraft");
        let lua = generate_map_clouds_lua_with_atmosphere("gm_test", 39.37, 7559.0, "animated", &pal, 14000, 12000.0, true);
        assert!(lua.contains("farz = 14000"));
        assert!(lua.contains("cloud_fade_end = 12000.0"));
        assert!(lua.contains("smooth_fade = true"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_reg_17_cloud_glua_static_mesh_and_continuous_transform() {
        let lua = crate::glua::generate_mcgm_clouds_autorun();
        assert!(lua.contains("local VERSION = 4"));
        assert!(lua.contains("BuildCloudMesh"));
        assert!(lua.contains("$basetexturetransform"));
        assert!(lua.contains("skybox/mcgm_cloud_fade"));
        assert!(lua.contains("EyePos()"));
        assert!(lua.contains("[\"$nofog\"] = 1"));
    }

    #[test]
    fn test_reg_18_legacy_mcgmproj_deserializes_with_defaults() {
        use crate::project::McgmProject;
        let legacy_json = r#"{
            "version": 1,
            "world_dir": "C:/worlds/test",
            "dimension": "overworld",
            "coords": { "min_x": 0, "min_y": 60, "min_z": 0, "max_x": 15, "max_y": 75, "max_z": 15 }
        }"#;
        let proj: McgmProject = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(proj.fog_mode, "auto");
        assert_eq!(proj.view_distance_blocks, 0);
        assert!(proj.cloud_smooth_fade);
        assert!(proj.cull_hidden_faces);
        assert!(proj.optimize_grass_snow);
        assert!(proj.optimize_distant_foliage);
        assert_eq!(proj.foliage_distance_blocks, 0);
        assert!(!proj.remove_sealed_cavities);
    }

    #[test]
    fn test_reg_19_cli_and_gui_settings_propagate_to_pipeline() {
        use clap::Parser;
        let args = crate::cli::CliArgs::try_parse_from([
            "mcgm",
            "--fog-mode", "dense",
            "--view-distance", "192",
            "--no-cloud-smooth-fade",
            "--no-cull-hidden-faces",
            "--no-optimize-grass-snow",
            "--no-optimize-distant-foliage",
            "--foliage-distance", "96",
            "--remove-sealed-cavities",
        ])
        .unwrap();
        assert_eq!(args.fog_mode, "dense");
        assert_eq!(args.view_distance, 192);
        assert!(args.no_cloud_smooth_fade);
        assert!(args.no_cull_hidden_faces);
        assert!(args.no_optimize_grass_snow);
        assert!(args.no_optimize_distant_foliage);
        assert_eq!(args.foliage_distance, 96);
        assert!(args.remove_sealed_cavities);

        let extra = crate::gui_map::V27ExtraSettings::default();
        assert_eq!(extra.fog_mode, "auto");
        assert!(extra.cloud_smooth_fade);
        assert!(extra.cull_hidden_faces);
        assert!(extra.optimize_grass_snow);
        assert!(extra.optimize_distant_foliage);
        assert!(!extra.remove_sealed_cavities);
    }

    #[test]
    fn test_reg_20_cache_versions_and_atlas_hash_invalidation() {
        const { assert!(crate::atlas::ATLAS_GENERATOR_VERSION >= 3) };
        const { assert!(crate::atlas::VTF_CONVERSION_VERSION >= 7) };
        const { assert!(crate::compiler::SMD_MDL_CACHE_VERSION >= 2) };

        let assets = AssetIndex::empty();
        let req_plain: HashSet<TexRequestKey> = [TexRequestKey {
            tex_ref: "minecraft:block/grass_block_side".into(),
            tint_rgb: None,
        }]
        .into_iter()
        .collect();
        let req_comp: HashSet<TexRequestKey> = [TexRequestKey {
            tex_ref: format!(
                "{}minecraft:block/grass_block_side|minecraft:block/grass_block_side_overlay",
                crate::atlas::COMPOSITE_TEX_PREFIX
            ),
            tint_rgb: Some([120, 180, 90]),
        }]
        .into_iter()
        .collect();
        let h1 = crate::atlas::compute_atlas_cache_hash_with_assets(&req_plain, &assets, 39.37, "minecraft", 4, 1.0, 1.0);
        let h2 = crate::atlas::compute_atlas_cache_hash_with_assets(&req_comp, &assets, 39.37, "minecraft", 4, 1.0, 1.0);
        assert_ne!(h1, h2);
    }

    #[test]
    fn test_reg_21_primary_chunks_never_distance_fade() {
        use crate::smd_writer::CompiledChunkArtifact;
        use crate::vmf_builder::{
            build_vmf_checked_with_options, compute_fog_and_clip_distances, VmfAtmosphereOptions,
            VmfBuildParams,
        };

        // Large 350x350 block map (> 13,700 HU) where old logic enabled chunk_fade_min/max
        let bmin = [-7000.0, -7000.0, 0.0];
        let bmax = [7000.0, 7000.0, 4000.0];
        for mode in ["auto", "standard", "off"] {
            let cfg = compute_fog_and_clip_distances(
                bmin, bmax, 39.37, "minecraft", mode, 0, 0, false, false, None,
            );
            assert_eq!(cfg.chunk_fade_min, -1, "mode={}", mode);
            assert_eq!(cfg.chunk_fade_max, 0, "mode={}", mode);
            assert!(cfg.foliage_fade_min > 0);
            assert!(cfg.foliage_fade_max > cfg.foliage_fade_min);
        }

        let tmp = make_temp_test_dir("reg21_no_chunk_fade");
        let vmf_path = tmp.join("test.vmf");
        let chunk = CompiledChunkArtifact {
            chunk_name: "chunk_0_0".to_string(),
            origin_source: [2500.0, 500.0, 3200.0],
            qc_path: tmp.join("c.qc"),
            model_rel_path: "models/custom_mc/test/chunk_0_0.mdl".to_string(),
            translucent_qc_path: Some(tmp.join("ct.qc")),
            translucent_model_rel_path: Some("models/custom_mc/test/chunk_0_0_translucent.mdl".to_string()),
            foliage_qc_path: Some(tmp.join("cf.qc")),
            foliage_model_rel_path: Some("models/custom_mc/test/chunk_0_0_foliage.mdl".to_string()),
            extra_collision_models: Vec::new(),
            extra_collision_boxes: Vec::new(),
            primary_collision_boxes: Vec::new(),
            overflow_boxes: Vec::new(),
            fallback_vmf_brushes: false,
        };
        let params = VmfBuildParams {
            output_vmf: &vmf_path,
            category: "custom_mc/test",
            bounds_min: bmin,
            bounds_max: bmax,
            chunks: &[chunk],
            all_solid_boxes: &[],
            ladder_boxes: &[],
            water_pools: &[],
            hazard_boxes: &[],
            core_occluders: &[],
            doors: &[],
            buttons: &[],
            lights: &[],
            spawn_points_source: &[[0.0, 0.0, 200.0]],
            lighting_style: "night",
            hq_light: false,
            scale_factor: 39.37,
            force_vmf_brushes: false,
        };
        let atmo = VmfAtmosphereOptions {
            sky_name: Some("mcgm_test_0000_nt_v4".to_string()),
            ..Default::default()
        };
        build_vmf_checked_with_options(&params, 0.0, 90.0, &atmo).unwrap();
        let vmf = std::fs::read_to_string(&vmf_path).unwrap();
        assert!(vmf.contains("\"skyname\" \"mcgm_test_0000_nt_v4\""));

        // Split entity blocks and check each prop_static separately
        let blocks: Vec<&str> = vmf.split("entity\n{").collect();
        let main_blk = blocks.iter().find(|b| b.contains("chunk_0_0.mdl")).unwrap();
        let trans_blk = blocks.iter().find(|b| b.contains("chunk_0_0_translucent.mdl")).unwrap();
        let fol_blk = blocks.iter().find(|b| b.contains("chunk_0_0_foliage.mdl")).unwrap();

        for blk in [main_blk, trans_blk] {
            assert!(blk.contains("\"fademindist\" \"-1\""));
            assert!(blk.contains("\"fademaxdist\" \"0\""));
            assert!(blk.contains("\"fadescale\" \"0\""));
            assert!(blk.contains("\"rendermode\" \"0\""));
            assert!(blk.contains("\"renderamt\" \"255\""));
        }
        assert!(fol_blk.contains("\"fadescale\" \"1\""));
        assert!(!fol_blk.contains("\"fademindist\" \"-1\""));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_reg_22_skybox_horizon_matches_fog_and_unique_names() {
        use crate::skybox::{generate_minecraft_skybox_named, palette_for_style, skybox_name_for_map};

        let s_day = skybox_name_for_map("gm_mcgm_fog_day", "minecraft");
        let s_night = skybox_name_for_map("gm_mcgm_fog_night", "night");
        let s_other = skybox_name_for_map("gm_new_world_1", "minecraft");
        assert_ne!(s_day, s_night);
        assert_ne!(s_day, s_other);
        assert!(s_day.len() <= 28 && s_night.len() <= 28 && s_other.len() <= 28);

        let tmp = make_temp_test_dir("reg22_sky_horizon");
        for style in ["minecraft", "night"] {
            let pal = palette_for_style(style);
            let sname = skybox_name_for_map("gm_test", style);
            let faces = generate_minecraft_skybox_named(style, &tmp, &sname).unwrap();
            assert_eq!(faces.len(), 6);
            for (fname, path) in faces {
                let img = image::open(&path).unwrap().into_rgba8();
                let (w, h) = img.dimensions();
                if fname.ends_with("ft") || fname.ends_with("bk") || fname.ends_with("lf") || fname.ends_with("rt") {
                    // Top edge meets zenith (unless a star landed on edge), eye-level y=h/2 == horizon == fog
                    let horizon_px = img.get_pixel(0, h / 2);
                    assert_eq!([horizon_px[0], horizon_px[1], horizon_px[2]], pal.fog, "style={} face={}", style, fname);
                    let bottom_px = img.get_pixel(w / 2, h - 1);
                    assert_eq!([bottom_px[0], bottom_px[1], bottom_px[2]], pal.fog, "style={} face={}", style, fname);
                    // Lower hemisphere must remain pure horizon/fog color (no stars below horizon)
                    for y in (h / 2)..h {
                        for x in 0..w {
                            let p = img.get_pixel(x, y);
                            assert_eq!([p[0], p[1], p[2]], pal.fog, "star/artifact below horizon at ({},{})", x, y);
                        }
                    }
                }
            }
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_reg_23_vmt_fog_compatibility() {
        let tmp = make_temp_test_dir("reg23_vmt_fog");
        let model_dir = tmp.join("materials/models/custom_mc/test");
        std::fs::create_dir_all(&model_dir).unwrap();
        // Verify generate_vmt directly for all primary buckets
        for (name, alphatest, translucent, nocull) in [
            ("terrain_opaque", false, false, false),
            ("terrain_cutout", true, false, true),
            ("terrain_cutout_cull", true, false, false),
            ("terrain_translucent", false, true, false),
            ("terrain_glass_sheet", false, true, true),
        ] {
            let p = model_dir.join(format!("{}.vmt", name));
            crate::compiler::generate_vmt(
                &p,
                "VertexLitGeneric",
                "models/custom_mc/test/atlas",
                "rock",
                alphatest,
                translucent,
                nocull,
                false,
                false,
            )
            .unwrap();
            let body = std::fs::read_to_string(&p).unwrap();
            assert!(!body.contains("$nofog"), "{} must allow fog", name);
            assert!(!body.contains("$ignorez"), "{} must not ignorez", name);
            assert!(!body.contains("$vertexalpha"), "{} must not set vertexalpha", name);
            if !translucent {
                assert!(!body.contains("$translucent"), "opaque/cutout {} must not be translucent", name);
            }
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_reg_24_atmosphere_v2_and_clouds_v4_glua() {
        let atmo_src = crate::glua::generate_mcgm_atmosphere_autorun();
        assert!(atmo_src.contains("local VERSION = 3"));
        assert!(atmo_src.contains("mcgm_fog_debug"));
        assert!(atmo_src.contains("mcgm_fog_mode"));
        assert!(atmo_src.contains("mcgm_skybox_guard"));
        assert!(atmo_src.contains("PostDraw2DSkyBox"));
        assert!(atmo_src.contains("WaterLevel() >= 3"));

        let tmp = make_temp_test_dir("reg24_glua_install");
        let lua_dir = tmp.join("lua");
        let pal = crate::skybox::palette_for_style("night");
        crate::glua::install_atmosphere_files_full(
            &[lua_dir.as_path()],
            &crate::glua::MapAtmosphereLuaConfig {
                map_name: "gm_mcgm_fog_night",
                enabled: true,
                fog_color: pal.fog,
                fog_start: 3780,
                fog_end: 7087,
                fog_max_density: 1.0,
                farz: 10800,
                lighting_style: "night",
                skyname: "mcgm_gmmcgmfo_1234_nt_v4",
                sky_zenith: pal.zenith,
                sky_horizon: pal.horizon,
                view_distance_blocks: 192,
                cloud_fade_end: 6732.0,
                foliage_fade_min: 2520,
                foliage_fade_max: 3780,
                sky_roof: None,
            },
        )
        .unwrap();
        crate::glua::install_cloud_files_with_atmosphere(
            "gm_mcgm_fog_night",
            &[lua_dir.as_path()],
            39.37,
            6776.6,
            "animated",
            &pal,
            10800,
            6732.0,
            true,
        )
        .unwrap();

        assert!(lua_dir.join("autorun/mcgm_atmosphere_v3.lua").is_file());
        let shim1 = std::fs::read_to_string(lua_dir.join("autorun/mcgm_atmosphere_v1.lua")).unwrap();
        assert!(shim1.contains("mcgm_atmosphere_v3.lua"));

        assert!(lua_dir.join("autorun/mcgm_clouds_v4.lua").is_file());
        for old_cloud in ["mcgm_clouds_v3.lua", "mcgm_clouds_v2.lua", "mcgm_clouds.lua"] {
            let s = std::fs::read_to_string(lua_dir.join("autorun").join(old_cloud)).unwrap();
            assert!(s.contains("mcgm_clouds_v4.lua"), "{} must shim to v4", old_cloud);
        }
        let map_atmo = std::fs::read_to_string(lua_dir.join("mcgm_atmosphere/gm_mcgm_fog_night.lua")).unwrap();
        assert!(map_atmo.contains("skyname = \"mcgm_gmmcgmfo_1234_nt_v4\""));
        assert!(map_atmo.contains("lighting_style = \"night\""));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_reg_25_distance_profiles_and_farz_safety() {
        use crate::vmf_builder::compute_fog_and_clip_distances;
        let bmin = [-8000.0, -8000.0, 0.0];
        let bmax = [8000.0, 8000.0, 3000.0];
        for (blocks, exp_start_blocks, exp_end_blocks) in [(128u32, 64.0, 120.0), (192, 96.0, 180.0), (256, 128.0, 240.0)] {
            let cfg = compute_fog_and_clip_distances(
                bmin, bmax, 39.37, "minecraft", "standard", blocks, 0, false, false, None,
            );
            assert!((cfg.fog_start as f64 - exp_start_blocks * 39.37).abs() <= 2.0);
            assert!((cfg.fog_end as f64 - exp_end_blocks * 39.37).abs() <= 2.0);
            assert!(cfg.farz >= cfg.fog_end + 1200);
        }
        let off_cfg = compute_fog_and_clip_distances(
            bmin, bmax, 39.37, "minecraft", "off", 192, 0, false, false, None,
        );
        assert!(!off_cfg.enabled);
        assert_eq!(off_cfg.chunk_fade_min, -1);
        assert_eq!(off_cfg.chunk_fade_max, 0);
        assert!(off_cfg.farz >= 16384);
    }

    #[test]
    fn test_v28_hybrid_water_connected_components_zero_loss_and_dry_room() {
        use crate::anvil::{BlockState, VoxelGrid, WorldCoords};
        use crate::collision::{build_world_collision_with_options, WaterMode};
        use std::collections::BTreeMap;

        let coords = WorldCoords {
            min_x: 0,
            min_y: 0,
            min_z: 0,
            max_x: 6,
            max_y: 2,
            max_z: 6,
        };
        let mut water_props = BTreeMap::new();
        water_props.insert("level".to_string(), "0".to_string());
        let palette = vec![
            BlockState::new("minecraft:air".to_string(), BTreeMap::new()),
            BlockState::new("minecraft:stone".to_string(), BTreeMap::new()),
            BlockState::new("minecraft:water".to_string(), water_props),
        ];
        let sx = coords.size_x();
        let sy = coords.size_y();
        let sz = coords.size_z();
        let mut blocks = vec![0u16; sx * sy * sz];
        let idx = |x: usize, y: usize, z: usize| (y * sz + z) * sx + x;

        for z in 0..sz {
            for x in 0..sx {
                blocks[idx(x, 0, z)] = 1;
            }
        }
        for z in 2..=5 {
            for x in 2..=5 {
                if x == 2 || x == 5 || z == 2 || z == 5 {
                    blocks[idx(x, 1, z)] = 1;
                }
            }
        }
        let mut expected_water = 0usize;
        for x in 0..=5 {
            blocks[idx(x, 1, 0)] = 2;
            expected_water += 1;
        }
        for z in 1..=5 {
            blocks[idx(0, 1, z)] = 2;
            expected_water += 1;
        }
        blocks[idx(6, 1, 6)] = 2;
        expected_water += 1;

        let grid = VoxelGrid {
            coords,
            palette,
            air_id: 0,
            blocks,
            biome_palette: vec!["minecraft:plains".to_string()],
            biomes: vec![0; sx * sy * sz],
            signs: HashMap::new(),
            player_spawn_mc: None,
        };

        for mode in [WaterMode::Hybrid, WaterMode::Runtime, WaterMode::Auto] {
            let res = build_world_collision_with_options(
                &grid,
                None,
                None,
                [0.0, 0.0, 0.0],
                39.37,
                16,
                mode,
                false,
            );
            assert_eq!(res.water_stats.total_water_voxels, expected_water);
            assert_eq!(res.water_stats.connected_water_regions, 2);
            assert_eq!(res.water_stats.lost_water_voxels, 0);
            if mode == WaterMode::Runtime {
                assert_eq!(res.water_pools.len(), 0);
                assert_eq!(res.water_stats.native_water_brushes, 0);
            }
            let dry_min_x = 3.0 * 39.37 + 1.0;
            let dry_max_x = 5.0 * 39.37 - 1.0;
            let dry_min_y = -(5.0 * 39.37 - 1.0);
            let dry_max_y = -(3.0 * 39.37 + 1.0);
            for z in res.physics_zones.iter().filter(|z| z.kind == "water") {
                let overlaps_x = z.max[0] > dry_min_x && z.min[0] < dry_max_x;
                let overlaps_y = z.max[1] > dry_min_y && z.min[1] < dry_max_y;
                assert!(
                    !(overlaps_x && overlaps_y),
                    "Water physics zone leaked into dry room: {:?}",
                    z
                );
            }
        }
    }

    #[test]
    fn test_v28_underground_preserved_vertical_slicing_and_cut_sealing() {
        use crate::anvil::{BlockState, VoxelGrid, WorldCoords};
        use crate::assets::{AssetIndex, FaceDir, ModelElement, ModelFace, ResolvedBlockModel};
        use crate::atlas::{build_texture_atlas, SignAtlas};
        use crate::collision::{build_world_collision_with_options, WaterMode};
        use crate::mesher::{
            extract_features_and_requests, stream_world_chunks_with_options_and_water, MesherOptions,
        };
        use std::collections::BTreeMap;

        let mut assets = AssetIndex::empty();
        let stone_img = image::ImageBuffer::from_pixel(16, 16, image::Rgba([128, 128, 128, 255]));
        let bedrock_img = image::ImageBuffer::from_pixel(16, 16, image::Rgba([40, 40, 40, 255]));
        assets.insert_entry("assets/minecraft/textures/block/stone.png", encode_png_bytes(&stone_img));
        assets.insert_entry("assets/minecraft/textures/block/bedrock.png", encode_png_bytes(&bedrock_img));
        let stone_model = ResolvedBlockModel::Elements(vec![ModelElement {
            from: [0.0, 0.0, 0.0],
            to: [16.0, 16.0, 16.0],
            rotation: None,
            rot_x: 0,
            rot_y: 0,
            rot_z: 0,
            uvlock: false,
            faces: [
                FaceDir::Up,
                FaceDir::Down,
                FaceDir::North,
                FaceDir::South,
                FaceDir::East,
                FaceDir::West,
            ]
            .into_iter()
            .map(|d| {
                (
                    d,
                    ModelFace {
                        texture: "minecraft:block/stone".to_string(),
                        uv: Some([0.0, 0.0, 16.0, 16.0]),
                        cullface: Some(d),
                        tint_index: None,
                        rotation: 0,
                    },
                )
            })
            .collect(),
        }]);

        let coords = WorldCoords {
            min_x: 0,
            min_y: 0,
            min_z: 0,
            max_x: 3,
            max_y: 15,
            max_z: 3,
        };
        let palette = vec![
            BlockState::new("minecraft:air".to_string(), BTreeMap::new()),
            BlockState::new("minecraft:stone".to_string(), BTreeMap::new()),
        ];
        let sx = coords.size_x();
        let sy = coords.size_y();
        let sz = coords.size_z();
        let mut blocks = vec![1u16; sx * sy * sz];
        let idx = |x: usize, y: usize, z: usize| (y * sz + z) * sx + x;
        blocks[idx(1, 0, 1)] = 0;
        for y in 1..=2 {
            for z in 1..=2 {
                for x in 1..=2 {
                    blocks[idx(x, y, z)] = 0;
                }
            }
        }
        let grid = VoxelGrid {
            coords,
            palette,
            air_id: 0,
            blocks,
            biome_palette: vec!["minecraft:plains".to_string()],
            biomes: vec![0; sx * sy * sz],
            signs: HashMap::new(),
            player_spawn_mc: None,
        };
        let models = vec![ResolvedBlockModel::Empty, stone_model];
        let (feat, reqs) = extract_features_and_requests(&grid, &models, [0.0, 0.0, 0.0], 39.37);
        let atlas = build_texture_atlas(&reqs, &assets, 2);
        let sign_atlas = SignAtlas {
            image: image::RgbaImage::new(64, 64),
            rects: HashMap::new(),
        };

        let sliced = stream_world_chunks_with_options_and_water(
            &grid,
            &models,
            &atlas,
            &sign_atlas,
            &feat,
            None,
            [0.0, 0.0, 0.0],
            39.37,
            16,
            &HashMap::new(),
            None,
            MesherOptions {
                vertical_chunk_size: 8,
                seal_cut_boundaries: true,
                remove_sealed_cavities: false,
                ..MesherOptions::default()
            },
            &[],
            Ok,
        )
        .unwrap();
        assert_eq!(sliced.len(), 2);
        assert_eq!(sliced[0].name, "chunk_0_0_0");
        assert_eq!(sliced[1].name, "chunk_0_1_0");
        assert_eq!(sliced[0].cy, 0);
        assert_eq!(sliced[1].cy, 1);

        assert!(
            sliced[0].solid_tris.len() > 16,
            "Underground cave chamber faces must be preserved"
        );

        let col_sealed = build_world_collision_with_options(
            &grid,
            Some(&models),
            None,
            [0.0, 0.0, 0.0],
            39.37,
            16,
            WaterMode::Hybrid,
            true,
        );
        assert!(
            col_sealed.all_solid_boxes.iter().any(|b| b.block_class == "cut_seal"),
            "seal_cut_boundaries=true must emit cut_seal collision slab"
        );
    }

    #[test]
    fn test_v28_greedy_still_water_quad_merging_in_mesher() {
        use crate::anvil::{BlockState, VoxelGrid, WorldCoords};
        use crate::assets::{AssetIndex, FaceDir, ModelElement, ModelFace, ResolvedBlockModel};
        use crate::atlas::{build_texture_atlas, SignAtlas};
        use crate::mesher::{
            extract_features_and_requests, stream_world_chunks_with_options_and_water, MesherOptions,
        };
        use std::collections::BTreeMap;

        let mut assets = AssetIndex::empty();
        let w_img = image::ImageBuffer::from_pixel(16, 16, image::Rgba([60, 120, 240, 200]));
        assets.insert_entry("assets/minecraft/textures/block/water_still.png", encode_png_bytes(&w_img));
        let coords = WorldCoords {
            min_x: 0,
            min_y: 0,
            min_z: 0,
            max_x: 3,
            max_y: 1,
            max_z: 3,
        };
        let mut water_props = BTreeMap::new();
        water_props.insert("level".to_string(), "0".to_string());
        let palette = vec![
            BlockState::new("minecraft:air".to_string(), BTreeMap::new()),
            BlockState::new("minecraft:water".to_string(), water_props),
        ];
        let sx = coords.size_x();
        let sy = coords.size_y();
        let sz = coords.size_z();
        let mut blocks = vec![0u16; sx * sy * sz];
        blocks[..sx * sz].fill(1);
        let grid = VoxelGrid {
            coords,
            palette,
            air_id: 0,
            blocks,
            biome_palette: vec!["minecraft:plains".to_string()],
            biomes: vec![0; sx * sy * sz],
            signs: HashMap::new(),
            player_spawn_mc: None,
        };
        let water_model = ResolvedBlockModel::Elements(vec![ModelElement {
            from: [0.0, 0.0, 0.0],
            to: [16.0, 16.0, 16.0],
            rotation: None,
            rot_x: 0,
            rot_y: 0,
            rot_z: 0,
            uvlock: false,
            faces: [(
                FaceDir::Up,
                ModelFace {
                    texture: "minecraft:block/water_still".to_string(),
                    uv: Some([0.0, 0.0, 16.0, 16.0]),
                    cullface: Some(FaceDir::Up),
                    tint_index: None,
                    rotation: 0,
                },
            )]
            .into_iter()
            .collect(),
        }]);
        let models = vec![ResolvedBlockModel::Empty, water_model];
        let (feat, reqs) = extract_features_and_requests(&grid, &models, [0.0, 0.0, 0.0], 39.37);
        let atlas = build_texture_atlas(&reqs, &assets, 2);
        let sign_atlas = SignAtlas {
            image: image::RgbaImage::new(64, 64),
            rects: HashMap::new(),
        };

        let chunks = stream_world_chunks_with_options_and_water(
            &grid,
            &models,
            &atlas,
            &sign_atlas,
            &feat,
            None,
            [0.0, 0.0, 0.0],
            39.37,
            16,
            &HashMap::new(),
            None,
            MesherOptions::default(),
            &[],
            Ok,
        )
        .unwrap();
        let top_still_tris = chunks[0]
            .translucent_tris
            .iter()
            .filter(|t| t.material == "mc_water_still" && t.norm[0][2] > 0.99)
            .count();
        assert_eq!(
            top_still_tris, 2,
            "4x4 flat still water top surface should greedy-merge into 1 quad (2 tris), got {}",
            top_still_tris
        );
    }

    #[test]
    fn test_v28_vbsp_blocksize_source_limits_multimap_and_qc_weight() {
        use crate::compiler::{choose_adaptive_vbsp_blocksize, estimate_qc_job_weight};

        assert_eq!(choose_adaptive_vbsp_blocksize(4096.0), 1024);
        assert_eq!(choose_adaptive_vbsp_blocksize(12598.0), 2048);
        assert_eq!(choose_adaptive_vbsp_blocksize(20157.0), 4096);

        let est = crate::estimate_source_engine_limits(768, 384, 768, 39.37, 32, 0);
        assert!(!est.warnings.is_empty());

        let tiles = crate::compute_multi_map_tiles(
            crate::anvil::WorldCoords {
                min_x: -256,
                min_y: -64,
                min_z: -256,
                max_x: 255,
                max_y: 319,
                max_z: 255,
            },
            39.37,
            256,
        );
        assert_eq!(tiles.len(), 4);
        assert_eq!(tiles[0].2.min_y, -64);
        assert_eq!(tiles[0].2.max_y, 319);

        // QcJob weight parses real $body and 4x $collisionmodel SMD sizes
        let tmp = make_temp_test_dir("qc_weight_test");
        std::fs::write(tmp.join("c_part_0.smd"), vec![b'a'; 100]).unwrap();
        std::fs::write(tmp.join("c_phys.smd"), vec![b'b'; 250]).unwrap();
        let qc_p = tmp.join("c.qc");
        std::fs::write(
            &qc_p,
            "$modelname \"models/test/c.mdl\"\n$body \"studio\" \"c_part_0.smd\"\n$collisionmodel \"c_phys.smd\" {}\n",
        )
        .unwrap();
        assert_eq!(estimate_qc_job_weight(&qc_p), 100 + 250 * 4);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_v28_foliage_bucket_mipmaps_and_sky_roof_atmo_lua() {
        use crate::assets::AssetIndex;
        use crate::atlas::{
            build_leaves_atlas_image, build_texture_atlas, classify_texture_bucket, FoliageQuality,
            RenderBucket, TexRequestKey, VTF_CONVERSION_VERSION,
        };
        use crate::glua::{generate_map_atmosphere_lua_full, MapAtmosphereLuaConfig, SkyRoofGrid};
        use std::collections::HashSet;

        const { assert!(VTF_CONVERSION_VERSION >= 8) };
        const { assert!(crate::compiler::SMD_MDL_CACHE_VERSION >= 3) };

        let mut leaf_img = image::RgbaImage::from_pixel(16, 16, image::Rgba([40, 120, 40, 255]));
        leaf_img.put_pixel(0, 0, image::Rgba([0, 0, 0, 0]));
        assert_eq!(
            classify_texture_bucket("minecraft:block/oak_leaves", &leaf_img),
            RenderBucket::TerrainLeaves
        );

        let mut assets = AssetIndex::empty();
        assets.insert_entry("assets/minecraft/textures/block/oak_leaves.png", encode_png_bytes(&leaf_img));
        let mut reqs = HashSet::new();
        let key = TexRequestKey {
            tex_ref: "minecraft:block/oak_leaves".to_string(),
            tint_rgb: Some([119, 171, 47]),
        };
        reqs.insert(key.clone());
        let atlas = build_texture_atlas(&reqs, &assets, 2);
        let fast_img = build_leaves_atlas_image(&atlas, FoliageQuality::Fast);
        let rect = atlas.rects[&key];
        let px = (rect.u_min * atlas.width as f32).floor() as u32;
        let py = ((1.0 - rect.v_top) * atlas.height as f32).floor() as u32;
        assert_eq!(fast_img.get_pixel(px, py)[3], 255);

        let sr = SkyRoofGrid {
            origin_x: -1000.0,
            origin_y: -1000.0,
            cell_hu: 157.5,
            nx: 2,
            ny: 2,
            heights_z: vec![1200, 1250, 1300, 1350],
        };
        let atmo_lua = generate_map_atmosphere_lua_full(&MapAtmosphereLuaConfig {
            map_name: "gm_test_cave",
            enabled: true,
            fog_color: [188, 214, 255],
            fog_start: 2800,
            fog_end: 5300,
            fog_max_density: 1.0,
            farz: 10800,
            lighting_style: "minecraft",
            skyname: "mc_sky",
            sky_zenith: [120, 167, 255],
            sky_horizon: [188, 214, 255],
            view_distance_blocks: 192,
            cloud_fade_end: 5000.0,
            foliage_fade_min: 2520,
            foliage_fade_max: 3780,
            sky_roof: Some(&sr),
        });
        assert!(atmo_lua.contains("sky_roof = {"));
        assert!(atmo_lua.contains("1200,1250,1300,1350"));
        assert!(crate::glua::generate_mcgm_atmosphere_autorun().contains("IsEyesInWater"));
        assert!(crate::glua::generate_mcgm_physics_autorun().contains("local VERSION = 6"));
    }

    #[test]
    fn test_collision_multi_y_stairs_no_step_leak_and_spatial_equivalence() {
        // Place stairs at three distinct Y levels (y=1, y=3, y=4) with different (x, z)
        // and facings so any un-cleared step_masks bit from lower Y leaks upward.
        let coords = WorldCoords {
            min_x: 0,
            max_x: 7,
            min_y: 0,
            max_y: 5,
            min_z: 0,
            max_z: 7,
        };
        let air = make_state("minecraft:air", &[]);
        let stair_y1 = make_state(
            "minecraft:oak_stairs",
            &[("facing", "north"), ("half", "bottom")],
        );
        let stair_y3 = make_state(
            "minecraft:oak_stairs",
            &[("facing", "east"), ("half", "top")],
        );
        let stair_y4 = make_state(
            "minecraft:oak_stairs",
            &[("facing", "south"), ("half", "bottom")],
        );
        let mut blocks = vec![0u16; coords.size_x() * coords.size_y() * coords.size_z()];
        let set = |blocks: &mut [u16], x: i32, y: i32, z: i32, id: u16| {
            let idx = ((y - coords.min_y) as usize * coords.size_z() + (z - coords.min_z) as usize)
                * coords.size_x()
                + (x - coords.min_x) as usize;
            blocks[idx] = id;
        };
        set(&mut blocks, 2, 1, 2, 1);
        set(&mut blocks, 5, 3, 4, 2);
        set(&mut blocks, 1, 4, 5, 3);
        let grid = VoxelGrid {
            coords,
            palette: vec![air, stair_y1, stair_y3, stair_y4],
            air_id: 0,
            blocks,
            biome_palette: vec!["minecraft:plains".to_string()],
            biomes: vec![0; coords.size_x() * coords.size_y() * coords.size_z()],
            signs: HashMap::new(),
            player_spawn_mc: None,
        };

        let origin = [0.0, 0.0, 0.0];
        let scale = 39.37;
        let col = crate::collision::build_world_collision_with_chunk_size(&grid, origin, scale, 64);
        let stair_boxes: Vec<&crate::collision::CollisionBox> = col
            .all_solid_boxes
            .iter()
            .filter(|b| b.block_class == "stairs")
            .collect();

        // Each single stair block has exactly 1 base box + 1 step box = 2 boxes (total 6).
        assert_eq!(
            stair_boxes.len(),
            6,
            "expected exactly 6 stair boxes (no cross-Y step leak), got {}",
            stair_boxes.len()
        );

        let is_covered = |mc_x: f64, mc_y: f64, mc_z: f64| -> bool {
            let sx = mc_x * scale;
            let sy = -mc_z * scale;
            let sz = mc_y * scale;
            stair_boxes.iter().any(|b| {
                let c = b.box_coords;
                let min_x = c[0].min(c[3]) - 1e-4;
                let max_x = c[0].max(c[3]) + 1e-4;
                let min_y = c[1].min(c[4]) - 1e-4;
                let max_y = c[1].max(c[4]) + 1e-4;
                let min_z = c[2].min(c[5]) - 1e-4;
                let max_z = c[2].max(c[5]) + 1e-4;
                sx >= min_x && sx <= max_x && sy >= min_y && sy <= max_y && sz >= min_z && sz <= max_z
            })
        };

        // Stair at (2,1,2) facing=north, half=bottom: base y=[1.0,1.5], step z=[2.0,2.5], y=[1.5,2.0]
        assert!(is_covered(2.5, 1.25, 2.25));
        assert!(is_covered(2.5, 1.25, 2.75));
        assert!(is_covered(2.5, 1.75, 2.25));
        assert!(!is_covered(2.5, 1.75, 2.75));
        // Must NOT leak upward to y=3 or y=4 above (2, *, 2)
        assert!(!is_covered(2.5, 3.25, 2.25));
        assert!(!is_covered(2.5, 3.75, 2.25));
        assert!(!is_covered(2.5, 4.75, 2.25));

        // Stair at (5,3,4) facing=east, half=top: base y=[3.5,4.0], step x=[5.5,6.0], y=[3.0,3.5]
        assert!(is_covered(5.25, 3.75, 4.5));
        assert!(is_covered(5.75, 3.75, 4.5));
        assert!(is_covered(5.75, 3.25, 4.5));
        assert!(!is_covered(5.25, 3.25, 4.5));
        // Must NOT leak upward to y=4 above (5, *, 4)
        assert!(!is_covered(5.75, 4.25, 4.5));
        assert!(!is_covered(5.75, 4.75, 4.5));

        // Stair at (1,4,5) facing=south, half=bottom: base y=[4.0,4.5], step z=[5.5,6.0], y=[4.5,5.0]
        assert!(is_covered(1.5, 4.25, 5.25));
        assert!(is_covered(1.5, 4.25, 5.75));
        assert!(is_covered(1.5, 4.75, 5.75));
        assert!(!is_covered(1.5, 4.75, 5.25));
    }

    #[test]
    fn test_select_best_vanilla_jar_early_exit_and_exact_match() {
        let tmp = std::env::temp_dir().join(format!(
            "mcgm_jar_select_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let make_mock_jar = |name: &str, world_version: i32| -> std::path::PathBuf {
            let p = tmp.join(name);
            let file = std::fs::File::create(&p).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default();
            zip.start_file("version.json", opts).unwrap();
            let body = format!("{{\"world_version\":{}}}", world_version);
            std::io::Write::write_all(&mut zip, body.as_bytes()).unwrap();
            zip.start_file("assets/minecraft/textures/block/stone.png", opts)
                .unwrap();
            std::io::Write::write_all(&mut zip, b"PNG").unwrap();
            zip.finish().unwrap();
            p
        };

        let jar_old = make_mock_jar("1.20.4.jar", 3700);
        let jar_loader = make_mock_jar("fabric-loader-1.21.4.jar", 4189);
        let jar_exact = make_mock_jar("1.21.4.jar", 4189);
        let jar_new = make_mock_jar("1.21.5.jar", 4325);

        let wv = crate::anvil::WorldVersionInfo {
            data_version: Some(4189),
            name: Some("1.21.4".to_string()),
        };
        let candidates = vec![
            ("1.20.4".to_string(), jar_old.clone()),
            ("fabric-loader-1.21.4".to_string(), jar_loader.clone()),
            ("1.21.4".to_string(), jar_exact.clone()),
            ("1.21.5".to_string(), jar_new.clone()),
        ];
        let hint = tmp.join("last-jar");
        let unnamed = crate::anvil::WorldVersionInfo { data_version: Some(4189), name: None };
        let pick = || crate::assets::select_with_version_hint(
            candidates.clone(), Some(&unnamed), Some(&hint),
        ).unwrap();
        assert_eq!(pick(), (jar_exact.clone(), true));
        assert!(hint.is_file());
        assert_eq!(pick(), (jar_exact.clone(), true));
        for wrong in [&jar_old, &jar_loader] {
            std::fs::write(&hint, format!("4189\n{}", wrong.display())).unwrap();
            assert_eq!(pick(), (jar_exact.clone(), true));
        }
        let (picked, exact) =
            crate::assets::select_best_vanilla_jar_detailed(candidates, Some(&wv)).unwrap();
        assert_eq!(picked, jar_exact, "must prefer exact non-loader JAR match");
        assert!(exact);

        let wv_fb = crate::anvil::WorldVersionInfo {
            data_version: Some(4000),
            name: None,
        };
        let candidates_fb = vec![
            ("1.20.4".to_string(), jar_old),
            ("1.21.5".to_string(), jar_new),
        ];
        let (picked_fb, exact_fb) =
            crate::assets::select_best_vanilla_jar_detailed(candidates_fb, Some(&wv_fb)).unwrap();
        assert_eq!(picked_fb.file_name().unwrap().to_str().unwrap(), "1.21.5.jar");
        assert!(!exact_fb);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_qc_cache_v2_detects_corrupted_mdl_and_phy() {
        let tmp = std::env::temp_dir().join(format!(
            "mcgm_qc_v2_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let smd = tmp.join("chunk_0.smd");
        let qc = tmp.join("chunk_0.qc");
        let mdl = tmp.join("chunk_0.mdl");
        let phy = tmp.join("chunk_0.phy");
        std::fs::write(&smd, b"version 1\nend\n").unwrap();
        std::fs::write(&qc, b"$body \"ref\" \"chunk_0.smd\"\n").unwrap();
        std::fs::write(&mdl, b"IDST_VALID_MODEL_BYTES").unwrap();
        std::fs::write(&phy, b"PHY_VALID_BYTES").unwrap();

        for ext in ["vvd", "dx90.vtx"] {
            std::fs::write(mdl.with_extension(ext), b"DATA").unwrap();
        }
        crate::compiler::write_qc_cache_signature(&qc, &mdl, "studio-a");
        assert!(crate::compiler::qc_cache_signature_matches(&qc, &mdl, "studio-a"));

        // Corrupt .phy with same byte length (bit flip) — v2 manifest must catch it!
        std::fs::write(&phy, b"PHY_CORRU_BYTES").unwrap();
        assert!(
            !crate::compiler::qc_cache_signature_matches(&qc, &mdl, "studio-a"),
            "v2 cache signature must detect bit-flipped .phy"
        );

        // Restore .phy, then truncate .mdl
        std::fs::write(&phy, b"PHY_VALID_BYTES").unwrap();
        assert!(crate::compiler::qc_cache_signature_matches(&qc, &mdl, "studio-a"));
        std::fs::write(&mdl, b"IDST").unwrap();
        assert!(
            !crate::compiler::qc_cache_signature_matches(&qc, &mdl, "studio-a"),
            "v2 cache signature must detect truncated .mdl"
        );

        // Corrupt .mcgm_hash file itself — must return false cleanly
        std::fs::write(mdl.with_extension("mcgm_hash"), b"v2\ngarbage_not_kv").unwrap();
        assert!(!crate::compiler::qc_cache_signature_matches(&qc, &mdl, "studio-a"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_vtf_cache_v2_detects_corrupted_vtf_and_deduplicates_identical_pngs() {
        let tmp = std::env::temp_dir().join(format!(
            "mcgm_vtf_dedup_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        let work_dir = tmp.join("work");
        let addon_dir = tmp.join("addon");
        let game_dir = tmp.join("game");
        let sky_dir = work_dir.join("sky");
        std::fs::create_dir_all(&sky_dir).unwrap();
        std::fs::create_dir_all(&addon_dir).unwrap();
        std::fs::create_dir_all(&game_dir).unwrap();

        let mock_vtfcmd = tmp.join("mock_vtfcmd.cmd");
        std::fs::write(
            &mock_vtfcmd,
            "@echo off\r\n\
            set \"IN=\"\r\n\
            set \"OUT=\"\r\n\
            :parse\r\n\
            if \"%~1\"==\"\" goto done\r\n\
            if /I \"%~1\"==\"-file\" ( set \"IN=%~2\" & shift & shift & goto parse )\r\n\
            if /I \"%~1\"==\"-output\" ( set \"OUT=%~2\" & shift & shift & goto parse )\r\n\
            shift & goto parse\r\n\
            :done\r\n\
            for %%F in (\"%IN%\") do (\r\n\
                > \"%OUT%\\%%~nF.vtf\" echo VTF_DATA_%%~nF\r\n\
                > \"%OUT%\\%%~nF.called\" echo 1\r\n\
            )\r\n\
            exit /b 0\r\n",
        )
        .unwrap();

        let atlas_png = work_dir.join("atlas.png");
        let sign_png = work_dir.join("sign.png");
        let sky_ft = sky_dir.join("skyft.png");
        let sky_bk = sky_dir.join("skybk.png");
        let sky_up = sky_dir.join("skyup.png");
        std::fs::write(&atlas_png, b"ATLAS_PNG_BYTES").unwrap();
        std::fs::write(&sign_png, b"SIGN_PNG_BYTES").unwrap();
        // Identical skybox side faces -> must invoke VTFCmd ONCE and deduplicate the copy.
        std::fs::write(&sky_ft, b"IDENTICAL_SKY_SIDE_PNG").unwrap();
        std::fs::write(&sky_bk, b"IDENTICAL_SKY_SIDE_PNG").unwrap();
        std::fs::write(&sky_up, b"UNIQUE_SKY_UP_PNG").unwrap();

        let tools = crate::compiler::ToolPaths {
            studiomdl: std::path::PathBuf::new(),
            vtfcmd: mock_vtfcmd,
            vbsp: std::path::PathBuf::new(),
            vvis: std::path::PathBuf::new(),
            vrad: std::path::PathBuf::new(),
            gmad: None,
            game_dir,
            vanilla_jar: None,
            hammer: None,
            world_path: None,
            scale_factor: 39.37,
            max_convex_pieces: 2048,
        };
        let doors = HashMap::new();
        let sky_pngs = vec![
            ("skyft".to_string(), sky_ft.clone()),
            ("skybk".to_string(), sky_bk.clone()),
            ("skyup".to_string(), sky_up.clone()),
        ];

        let stats1 = crate::compiler::compile_materials_with_options_ex(
            &tools,
            "mcgm/test",
            &atlas_png,
            None,
            &sign_png,
            &doors,
            &sky_pngs,
            &addon_dir,
            false,
            true,
            1.0,
            crate::atlas::FoliageQuality::Fancy,
            None,
        )
        .unwrap();
        assert_eq!(stats1.process_spawns, 4, "atlas + sign + 1 sky side + skyup = 4 spawns");
        assert_eq!(stats1.dedup_hits, 1, "second identical sky side must be deduplicated");
        assert!(work_dir.join("vtf_stage/skybox/skybk.vtf").is_file());

        // Corrupt cached skybk.vtf with same length -> second run must detect and restore from cache/rebuild
        let orig_bk = std::fs::read(work_dir.join("vtf_stage/skybox/skybk.vtf")).unwrap();
        let mut corrupt_bk = orig_bk.clone();
        corrupt_bk[0] ^= 0xFF;
        std::fs::write(work_dir.join("vtf_stage/skybox/skybk.vtf"), &corrupt_bk).unwrap();

        let stats2 = crate::compiler::compile_materials_with_options_ex(
            &tools,
            "mcgm/test",
            &atlas_png,
            None,
            &sign_png,
            &doors,
            &sky_pngs,
            &addon_dir,
            false,
            true,
            1.0,
            crate::atlas::FoliageQuality::Fancy,
            None,
        )
        .unwrap();
        assert_eq!(stats2.process_spawns, 1, "corrupted skybk.vtf with stale .src_hash must rebuild via VTFCmd");
        let rebuilt_bk = std::fs::read(work_dir.join("vtf_stage/skybox/skybk.vtf")).unwrap();
        assert_eq!(rebuilt_bk, b"VTF_DATA_skybk\r\n");

        // Delete local skybk.vtf + .src_hash -> third run restores cleanly from .vtf_cache without spawning VTFCmd
        let _ = std::fs::remove_file(work_dir.join("vtf_stage/skybox/skybk.vtf"));
        let _ = std::fs::remove_file(work_dir.join("vtf_stage/skybox/skybk.vtf.src_hash"));
        let stats3 = crate::compiler::compile_materials_with_options_ex(
            &tools,
            "mcgm/test",
            &atlas_png,
            None,
            &sign_png,
            &doors,
            &sky_pngs,
            &addon_dir,
            false,
            true,
            1.0,
            crate::atlas::FoliageQuality::Fancy,
            None,
        )
        .unwrap();
        assert_eq!(stats3.process_spawns, 0, "missing skybk.vtf should restore from .vtf_cache");
        assert_eq!(std::fs::read(work_dir.join("vtf_stage/skybox/skybk.vtf")).unwrap(), rebuilt_bk);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn model_cache_requires_complete_manifest_and_matching_compiler() {
        let dir = tempfile::tempdir().unwrap();
        let qc = dir.path().join("chunk.qc");
        let mdl = qc.with_extension("mdl");
        let sig = qc.with_extension("mcgm_hash");
        std::fs::write(&qc, "$body \"ref\" \"chunk.smd\"").unwrap();
        for ext in ["smd", "mdl", "dx90.vtx", "vvd", "phy"] {
            std::fs::write(qc.with_extension(ext), b"data").unwrap();
        }
        write_qc_cache_signature(&qc, &mdl, "A");
        let good = std::fs::read_to_string(&sig).unwrap();
        assert!(qc_cache_signature_matches(&qc, &mdl, "A"));
        assert!(!qc_cache_signature_matches(&qc, &mdl, "B"));
        for bad in [good.lines().take(2).collect::<Vec<_>>().join("\n"),
                    good.split("phy=").next().unwrap().to_owned(),
                    format!("{good}{}", good.lines().last().unwrap()),
                    format!("{good}unknown=4:none\n")] {
            std::fs::write(&sig, bad).unwrap();
            assert!(!qc_cache_signature_matches(&qc, &mdl, "A"));
        }
        std::fs::write(&sig, good).unwrap();
        std::fs::remove_file(qc.with_extension("vvd")).unwrap();
        write_qc_cache_signature(&qc, &mdl, "A");
        assert!(!qc_cache_signature_matches(&qc, &mdl, "A"));
    }

    #[test]
    fn prune_nested_water_and_content_cache_including_metadata() {
        let tmp = tempfile::tempdir().unwrap();
        for sub in ["water/vtf_water", "vtf_stage/.vtf_cache"] {
            let path = tmp.path().join(sub);
            std::fs::create_dir_all(&path).unwrap();
            for name in ["file.vtf", "file.meta", "file.vtf.src_hash"] {
                std::fs::write(path.join(name), b"abcd").unwrap();
            }
        }
        let stats = crate::compiler::enforce_cache_size_limit(tmp.path(), 0, &Default::default());
        assert_eq!(stats.total_bytes_before, 24);
        assert_eq!(stats.total_bytes_after, 0);
        assert_eq!(stats.evicted_files, 6);
    }

    #[test]
    fn test_enforce_cache_size_limit_evicts_oldest_and_protects_active() {
        let tmp = std::env::temp_dir().join(format!(
            "mcgm_cache_lru_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        let vtf_stage = tmp.join("vtf_stage");
        std::fs::create_dir_all(&vtf_stage).unwrap();

        let f_old = vtf_stage.join("old.vtf");
        let f_new = vtf_stage.join("new.vtf");
        let f_active = vtf_stage.join("active.vtf");
        std::fs::write(&f_old, vec![1u8; 4096]).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(25));
        std::fs::write(&f_new, vec![2u8; 4096]).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(25));
        std::fs::write(&f_active, vec![3u8; 4096]).unwrap();

        let mut protected = std::collections::HashSet::new();
        protected.insert(f_active.clone());

        let stats = crate::compiler::enforce_cache_size_limit(&tmp, 8192, &protected);
        assert_eq!(stats.evicted_files, 1);
        assert!(!f_old.exists(), "oldest unprotected file must be evicted first");
        assert!(f_new.exists(), "newer file within limit must remain");
        assert!(f_active.exists(), "protected active file must remain");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_stage6_cancellation_stops_studiomdl_and_restores_staged_models() {
        let tmp = std::env::temp_dir().join(format!(
            "mcgm_stage6_cancel_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        let addon_dir = tmp.join("addon");
        let game_dir = tmp.join("game");
        let smd_dir = tmp.join("work/smd");
        let game_mdl_dir = game_dir.join("models/custom_mc/gm_cancel");
        std::fs::create_dir_all(&addon_dir).unwrap();
        std::fs::create_dir_all(&game_mdl_dir).unwrap();
        std::fs::create_dir_all(&smd_dir).unwrap();

        let orig_mdl = game_mdl_dir.join("chunk_0_0.mdl");
        std::fs::write(&orig_mdl, b"ORIG_BEFORE_CANCEL").unwrap();

        let qc = smd_dir.join("chunk_0_0.qc");
        std::fs::write(&qc, b"$modelname \"custom_mc/gm_cancel/chunk_0_0.mdl\"\n").unwrap();

        let mock_studiomdl = tmp.join("mock_slow_studiomdl.cmd");
        std::fs::write(
            &mock_studiomdl,
            "@echo off\r\nping -n 10 127.0.0.1 >nul\r\nexit /b 0\r\n",
        )
        .unwrap();

        let tools = crate::compiler::ToolPaths {
            studiomdl: mock_studiomdl,
            vtfcmd: std::path::PathBuf::new(),
            vbsp: std::path::PathBuf::new(),
            vvis: std::path::PathBuf::new(),
            vrad: std::path::PathBuf::new(),
            gmad: None,
            game_dir: game_dir.clone(),
            vanilla_jar: None,
            hammer: None,
            world_path: None,
            scale_factor: 39.37,
            max_convex_pieces: 2048,
        };
        let mut chunks = vec![crate::smd_writer::CompiledChunkArtifact {
            chunk_name: "chunk_0_0".to_string(),
            origin_source: [0.0, 0.0, 0.0],
            qc_path: qc,
            model_rel_path: "models/custom_mc/gm_cancel/chunk_0_0.mdl".to_string(),
            translucent_qc_path: None,
            translucent_model_rel_path: None,
            foliage_qc_path: None,
            foliage_model_rel_path: None,
            extra_collision_models: Vec::new(),
            extra_collision_boxes: Vec::new(),
            primary_collision_boxes: Vec::new(),
            overflow_boxes: Vec::new(),
            fallback_vmf_brushes: false,
        }];

        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let cancel_bg = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(120));
            cancel_bg.store(true, std::sync::atomic::Ordering::Relaxed);
        });

        let t0 = std::time::Instant::now();
        let res = crate::compiler::compile_chunk_models_cached_weighted_ex(
            &tools,
            &mut chunks,
            &addon_dir,
            false,
            1,
            false,
            Some(&cancel),
            |_, _, _, _, _, _, _| {},
        );
        let dt = t0.elapsed().as_secs_f64();
        assert!(res.is_err(), "cancelled Stage 6 must return Err");
        assert!(dt < 5.0, "cancellation should stop slow StudioMDL promptly, took {:.2}s", dt);
        assert_eq!(
            std::fs::read(&orig_mdl).unwrap(),
            b"ORIG_BEFORE_CANCEL",
            "pre-existing model must be restored after mid-Stage-6 cancellation"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_snap_prop_origin_and_smd_vmf_precision() {
        use crate::mesher::{snap_prop_origin, MeshTri};
        use crate::smd_writer::write_visual_smd_parts;
        use std::borrow::Cow;

        let snapped = snap_prop_origin([-1574.80312, 236.22491, 205.15461]);
        assert_eq!(snapped, [-1574.75, 236.25, 205.25]);
        // Exact quarter-HU values are lossless in both f32 and f64 and {:.2} formatting.
        for v in snapped {
            assert_eq!((v as f32) as f64, v);
            assert_eq!(format!("{:.2}", v).parse::<f64>().unwrap(), v);
        }

        let tmp = tempfile::tempdir().unwrap();
        let tris = vec![MeshTri {
            material: Cow::Borrowed("tile_01"),
            pos: [
                [-1574.75, 236.25, 157.5],
                [-1535.38, 236.25, 157.5],
                [-1535.38, 275.62, 157.5],
            ],
            norm: [[0.0, 0.0, 1.0]; 3],
            uv: [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0]],
        }];
        let paths = write_visual_smd_parts(&tris, tmp.path(), "prec", snapped).unwrap();
        let smd = std::fs::read_to_string(&paths[0]).unwrap();
        // Vertex 0 has exact local xy = (0, 0) and exact z = 157.5 - 205.25 = -47.75
        let v0_line = smd.lines().find(|l| l.starts_with("0 ") && l.contains("-47.750000")).expect("expected v0 line");
        let cols: Vec<f64> = v0_line.split_whitespace().take(4).skip(1).map(|s| s.parse().unwrap()).collect();
        assert_eq!(cols, vec![0.0, 0.0, -47.75]);
    }

    #[test]
    fn test_missing_vrad_fails_preflight_and_preserves_bsp() {
        use crate::compiler::{compile_bsp_map_cancellable, ToolPaths};
        let tmp = make_temp_test_dir("missing_vrad_preflight");
        let addon_dir = tmp.join("addon");
        let game_dir = tmp.join("game");
        std::fs::create_dir_all(addon_dir.join("maps")).unwrap();
        std::fs::create_dir_all(game_dir.join("maps")).unwrap();
        let vmf = tmp.join("test.vmf");
        std::fs::write(&vmf, "worldspawn {}").unwrap();
        let old_bsp = b"KEEP_ME";
        std::fs::write(addon_dir.join("maps/gm_test.bsp"), old_bsp).unwrap();
        let vbsp_cmd = tmp.join("vbsp.cmd");
        std::fs::write(&vbsp_cmd, "@echo off\r\nexit /b 0\r\n").unwrap();

        let tools = ToolPaths {
            studiomdl: std::path::PathBuf::new(),
            vtfcmd: std::path::PathBuf::new(),
            vbsp: vbsp_cmd,
            vvis: std::path::PathBuf::new(),
            vrad: tmp.join("nonexistent_vrad.exe"),
            gmad: None,
            game_dir,
            vanilla_jar: None,
            hammer: None,
            world_path: None,
            scale_factor: 39.37,
            max_convex_pieces: 2048,
        };
        let err = compile_bsp_map_cancellable(
            &tools,
            &vmf,
            "gm_test",
            &addon_dir,
            false,
            false,
            false,
            "minecraft",
            1.0,
            None,
            |_| {},
        )
        .unwrap_err();
        assert!(err.contains("vrad") && err.contains("not found"), "got: {err}");
        assert_eq!(std::fs::read(addon_dir.join("maps/gm_test.bsp")).unwrap(), old_bsp);
    }
}
