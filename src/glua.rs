use crate::collision::PhysicsZone;
use crate::mesher::ParkourMarker;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as FmtWrite;
use std::path::Path;

#[cfg(test)]
pub const JUMP_POWER: f64 = 329.36;
#[cfg(test)]
pub const CROUCHED_WALK_SPEED: f64 = 1.30 / 4.317;
#[cfg(test)]
pub const STEP_SIZE: f64 = 0.60 * 39.37;

/// Escapes a string for safe embedding inside a double-quoted Lua string literal,
/// preventing Lua injection / syntax errors from arbitrary map names.
fn lua_escape_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\0' => out.push_str("\\0"),
            _ => out.push(c),
        }
    }
    out
}

/// Filesystem-safe stem for per-map Lua / .ain files. Blocks path separators,
/// Windows-illegal characters and leading-dot traversal prefixes ("..").
/// Exotic map names that change during sanitization will not auto-load their
/// physics config (GMod looks up `<lowercase map name>.lua`), which is the safe
/// failure mode; typical names like `gm_mc_export` pass through unchanged.
pub(crate) fn sanitize_map_stem(name: &str) -> String {
    let lower = name.to_lowercase();
    let mut out = String::with_capacity(lower.len());
    for c in lower.chars() {
        if c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == ' ' {
            out.push(c);
        } else {
            out.push('_');
        }
    }
    let trimmed = out.trim();
    if trimmed.is_empty() {
        return "mcgm_map".to_string();
    }
    let is_reserved_dos = matches!(
        trimmed.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    );
    if is_reserved_dos {
        format!("mc_{}", trimmed)
    } else {
        trimmed.to_string()
    }
}

pub fn generate_mcgm_physics_autorun() -> String {
    include_str!("../lua/autorun/mcgm_physics.lua").to_string()
}

pub fn generate_mcgm_smooth_fall_autorun() -> String {
    include_str!("../lua/autorun/mcgm_smooth_fall.lua").to_string()
}

pub fn generate_mcgm_parkour_autorun() -> String {
    include_str!("../lua/autorun/mcgm_parkour.lua").to_string()
}

pub fn generate_mcgm_clouds_autorun() -> String {
    include_str!("../lua/autorun/mcgm_clouds.lua").to_string()
}

pub fn generate_mcgm_atmosphere_autorun() -> String {
    include_str!("../lua/autorun/mcgm_atmosphere.lua").to_string()
}

pub struct SkyRoofGrid {
    pub origin_x: f64,
    pub origin_y: f64,
    pub cell_hu: f64,
    pub nx: usize,
    pub ny: usize,
    pub heights_z: Vec<i32>,
}

pub struct MapAtmosphereLuaConfig<'a> {
    pub map_name: &'a str,
    pub enabled: bool,
    pub fog_color: [u8; 3],
    pub fog_start: i32,
    pub fog_end: i32,
    pub fog_max_density: f32,
    pub farz: i32,
    pub lighting_style: &'a str,
    pub skyname: &'a str,
    pub sky_zenith: [u8; 3],
    pub sky_horizon: [u8; 3],
    pub view_distance_blocks: u32,
    pub cloud_fade_end: f64,
    pub foliage_fade_min: i32,
    pub foliage_fade_max: i32,
    pub sky_roof: Option<&'a SkyRoofGrid>,
}

pub fn generate_map_atmosphere_lua_full(cfg: &MapAtmosphereLuaConfig<'_>) -> String {
    let map_key = lua_escape_str(&cfg.map_name.to_lowercase());
    let style_esc = lua_escape_str(cfg.lighting_style);
    let sky_esc = lua_escape_str(cfg.skyname);
    let sky_roof_lua = if let Some(sr) = cfg.sky_roof {
        let mut s = format!(
            "  sky_roof = {{ ox = {:.1}, oy = {:.1}, cell = {:.1}, nx = {}, ny = {}, h = {{ ",
            sr.origin_x, sr.origin_y, sr.cell_hu, sr.nx, sr.ny
        );
        for (i, z) in sr.heights_z.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            let _ = write!(s, "{}", z);
        }
        s.push_str(" } },\n");
        s
    } else {
        String::new()
    };
    format!(
        "if SERVER then AddCSLuaFile() end\n\
         MCGM_ATMOSPHERE = MCGM_ATMOSPHERE or {{}}\n\
         MCGM_ATMOSPHERE.Maps = MCGM_ATMOSPHERE.Maps or {{}}\n\
         local atmoData = {{\n\
           enabled = {},\n\
           fog_color = {{ {}, {}, {} }},\n\
           fog_start = {},\n\
           fog_end = {},\n\
           fog_max_density = {:.2},\n\
           farz = {},\n\
           lighting_style = \"{}\",\n\
           skyname = \"{}\",\n\
           sky_zenith = {{ {}, {}, {} }},\n\
           sky_horizon = {{ {}, {}, {} }},\n\
           view_distance_blocks = {},\n\
           cloud_fade_end = {:.1},\n\
           foliage_fade_min = {},\n\
           foliage_fade_max = {},\n\
         {}}}\n\
         MCGM_ATMOSPHERE.Maps[\"{}\"] = atmoData\n\
         if _G.MCGM_RegisterAtmosphereMap then _G.MCGM_RegisterAtmosphereMap(\"{}\", atmoData) end\n",
        cfg.enabled,
        cfg.fog_color[0],
        cfg.fog_color[1],
        cfg.fog_color[2],
        cfg.fog_start,
        cfg.fog_end,
        cfg.fog_max_density,
        cfg.farz,
        style_esc,
        sky_esc,
        cfg.sky_zenith[0],
        cfg.sky_zenith[1],
        cfg.sky_zenith[2],
        cfg.sky_horizon[0],
        cfg.sky_horizon[1],
        cfg.sky_horizon[2],
        cfg.view_distance_blocks,
        cfg.cloud_fade_end,
        cfg.foliage_fade_min,
        cfg.foliage_fade_max,
        sky_roof_lua,
        map_key,
        map_key
    )
}

pub fn install_atmosphere_files_full(
    dest_lua_dirs: &[&Path],
    cfg: &MapAtmosphereLuaConfig<'_>,
) -> Result<(), String> {
    let autorun_src = generate_mcgm_atmosphere_autorun();
    let shim_v1 = "if SERVER then AddCSLuaFile() end\ninclude(\"autorun/mcgm_atmosphere_v3.lua\")\n";
    let shim_v2 = "if SERVER then AddCSLuaFile() end\ninclude(\"autorun/mcgm_atmosphere_v3.lua\")\n";
    let map_lua_src = generate_map_atmosphere_lua_full(cfg);
    let map_stem = sanitize_map_stem(cfg.map_name);
    let map_fname = format!("{}.lua", map_stem);

    for &lua_dir in dest_lua_dirs {
        let autorun_dir = lua_dir.join("autorun");
        let atmo_dir = lua_dir.join("mcgm_atmosphere");
        std::fs::create_dir_all(&autorun_dir)
            .map_err(|e| format!("Failed creating {}: {}", autorun_dir.display(), e))?;
        std::fs::create_dir_all(&atmo_dir)
            .map_err(|e| format!("Failed creating {}: {}", atmo_dir.display(), e))?;
        std::fs::write(autorun_dir.join("mcgm_atmosphere_v3.lua"), &autorun_src)
            .map_err(|e| e.to_string())?;
        std::fs::write(autorun_dir.join("mcgm_atmosphere_v2.lua"), shim_v2)
            .map_err(|e| e.to_string())?;
        std::fs::write(autorun_dir.join("mcgm_atmosphere_v1.lua"), shim_v1)
            .map_err(|e| e.to_string())?;
        std::fs::write(atmo_dir.join(&map_fname), &map_lua_src)
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Generates `lua/mcgm_clouds/<map>.lua` configuring volumetric 3D pixel clouds for this map.
#[cfg(test)]
pub fn generate_map_clouds_lua(
    map_name: &str,
    scale_factor: f64,
    cloud_z: f64,
    cloud_mode: &str,
    is_night: bool,
) -> String {
    let pal = crate::skybox::palette_for_style(if is_night { "night" } else { "minecraft" });
    generate_map_clouds_lua_with_atmosphere(
        map_name,
        scale_factor,
        cloud_z,
        cloud_mode,
        &pal,
        12000,
        9000.0,
        true,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn generate_map_clouds_lua_with_atmosphere(
    map_name: &str,
    scale_factor: f64,
    cloud_z: f64,
    cloud_mode: &str,
    palette: &crate::skybox::SkyPalette,
    farz: i32,
    cloud_fade_end: f64,
    smooth_fade: bool,
) -> String {
    let map_key = lua_escape_str(&map_name.to_lowercase());
    let clean_mode = match cloud_mode.trim().to_ascii_lowercase().as_str() {
        "off" | "none" => "off",
        "static" => "static",
        _ => "animated",
    };
    format!(
        "if SERVER then AddCSLuaFile() end\n\
         MCGM_CLOUDS = MCGM_CLOUDS or {{}}\n\
         MCGM_CLOUDS.Maps = MCGM_CLOUDS.Maps or {{}}\n\
         local cloudData = {{\n\
           scale = {:.2},\n\
           cloud_z = {:.1},\n\
           mode = \"{}\",\n\
           is_night = {},\n\
           farz = {},\n\
           cloud_fade_end = {:.1},\n\
           smooth_fade = {},\n\
           cloud_top = {{ {}, {}, {} }},\n\
           cloud_side_x = {{ {}, {}, {} }},\n\
           cloud_side_y = {{ {}, {}, {} }},\n\
           cloud_bot = {{ {}, {}, {} }},\n\
           cloud_alpha = {},\n\
         }}\n\
         MCGM_CLOUDS.Maps[\"{}\"] = cloudData\n\
         if _G.MCGM_RegisterCloudMap then _G.MCGM_RegisterCloudMap(\"{}\", cloudData) end\n",
        scale_factor,
        cloud_z,
        clean_mode,
        palette.is_night,
        farz,
        cloud_fade_end,
        smooth_fade,
        palette.cloud_top[0],
        palette.cloud_top[1],
        palette.cloud_top[2],
        palette.cloud_side_x[0],
        palette.cloud_side_x[1],
        palette.cloud_side_x[2],
        palette.cloud_side_y[0],
        palette.cloud_side_y[1],
        palette.cloud_side_y[2],
        palette.cloud_bottom[0],
        palette.cloud_bottom[1],
        palette.cloud_bottom[2],
        palette.cloud_alpha,
        map_key,
        map_key
    )
}

#[cfg(test)]
pub fn install_cloud_files(
    map_name: &str,
    dest_lua_dirs: &[&Path],
    scale_factor: f64,
    cloud_z: f64,
    cloud_mode: &str,
    is_night: bool,
) -> Result<(), String> {
    let pal = crate::skybox::palette_for_style(if is_night { "night" } else { "minecraft" });
    install_cloud_files_with_atmosphere(
        map_name,
        dest_lua_dirs,
        scale_factor,
        cloud_z,
        cloud_mode,
        &pal,
        12000,
        9000.0,
        true,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn install_cloud_files_with_atmosphere(
    map_name: &str,
    dest_lua_dirs: &[&Path],
    scale_factor: f64,
    cloud_z: f64,
    cloud_mode: &str,
    palette: &crate::skybox::SkyPalette,
    farz: i32,
    cloud_fade_end: f64,
    smooth_fade: bool,
) -> Result<(), String> {
    let autorun_src = generate_mcgm_clouds_autorun();
    let shim_to_v4 = "if SERVER then AddCSLuaFile() end\ninclude(\"autorun/mcgm_clouds_v4.lua\")\n";
    let map_lua_src = generate_map_clouds_lua_with_atmosphere(
        map_name,
        scale_factor,
        cloud_z,
        cloud_mode,
        palette,
        farz,
        cloud_fade_end,
        smooth_fade,
    );
    let map_stem = sanitize_map_stem(map_name);
    let map_fname = format!("{}.lua", map_stem);

    for &lua_dir in dest_lua_dirs {
        let autorun_dir = lua_dir.join("autorun");
        let clouds_dir = lua_dir.join("mcgm_clouds");
        std::fs::create_dir_all(&autorun_dir)
            .map_err(|e| format!("Failed creating {}: {}", autorun_dir.display(), e))?;
        std::fs::create_dir_all(&clouds_dir)
            .map_err(|e| format!("Failed creating {}: {}", clouds_dir.display(), e))?;
        std::fs::write(autorun_dir.join("mcgm_clouds_v4.lua"), &autorun_src)
            .map_err(|e| e.to_string())?;
        for legacy_shim in ["mcgm_clouds_v3.lua", "mcgm_clouds_v2.lua", "mcgm_clouds.lua"] {
            std::fs::write(autorun_dir.join(legacy_shim), shim_to_v4)
                .map_err(|e| e.to_string())?;
        }
        std::fs::write(clouds_dir.join(&map_fname), &map_lua_src)
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Generates `lua/mcgm_parkour/<map>.lua` containing checkpoint and finish marker zones
/// in Source coordinates (independent of Minecraft movement physics settings).
pub fn generate_map_parkour_lua(
    map_name: &str,
    scale_factor: f64,
    markers: &[ParkourMarker],
) -> String {
    let map_key = lua_escape_str(&map_name.to_lowercase());
    let mut out = String::with_capacity(markers.len() * 192 + 320);
    out.push_str("if not SERVER then return end\n");
    out.push_str("MCGM_PARKOUR = MCGM_PARKOUR or {}\n");
    out.push_str("MCGM_PARKOUR.Maps = MCGM_PARKOUR.Maps or {}\n");
    let _ = writeln!(out, "local mapData = {{\n  scale = {:.2},\n  markers = {{", scale_factor);

    for m in markers {
        let id_esc = lua_escape_str(&m.id);
        let name_esc = lua_escape_str(&m.name);
        let _ = writeln!(
            out,
            "    {{ id = \"{}\", kind = \"{}\", name = \"{}\", is_wall = {}, yaw = {:.2}, mc = {{ {}, {}, {} }}, min = {{ {:.2}, {:.2}, {:.2} }}, max = {{ {:.2}, {:.2}, {:.2} }}, anchor = {{ {:.2}, {:.2}, {:.2} }}, fwd = {{ {:.4}, {:.4} }} }},",
            id_esc,
            m.kind.as_str(),
            name_esc,
            m.is_wall,
            m.yaw,
            m.mc_pos[0],
            m.mc_pos[1],
            m.mc_pos[2],
            m.zone_min[0],
            m.zone_min[1],
            m.zone_min[2],
            m.zone_max[0],
            m.zone_max[1],
            m.zone_max[2],
            m.anchor_pos[0],
            m.anchor_pos[1],
            m.anchor_pos[2],
            m.forward_dir[0],
            m.forward_dir[1],
        );
    }

    out.push_str("  }\n}\n");
    let _ = writeln!(out, "MCGM_PARKOUR.Maps[\"{}\"] = mapData", map_key);
    let _ = writeln!(
        out,
        "if _G.MCGM_RegisterParkourMap then _G.MCGM_RegisterParkourMap(\"{}\", mapData) end",
        map_key
    );
    out
}

pub fn install_parkour_marker_files(
    map_name: &str,
    dest_lua_dirs: &[&Path],
    scale_factor: f64,
    markers: &[ParkourMarker],
) -> Result<(), String> {
    let autorun_src = generate_mcgm_parkour_autorun();
    let map_lua_src = generate_map_parkour_lua(map_name, scale_factor, markers);
    let map_stem = sanitize_map_stem(map_name);
    if map_stem != map_name.to_lowercase() {
        eprintln!(
            "[Glua] Warning: map name '{}' contains unsafe characters; using file stem '{}' \
             (exotic names will not auto-load their parkour config in GMod)",
            map_name, map_stem
        );
    }
    let map_fname = format!("{}.lua", map_stem);

    for &lua_dir in dest_lua_dirs {
        let autorun_dir = lua_dir.join("autorun");
        let parkour_dir = lua_dir.join("mcgm_parkour");
        std::fs::create_dir_all(&autorun_dir)
            .map_err(|e| format!("Failed creating {}: {}", autorun_dir.display(), e))?;
        std::fs::create_dir_all(&parkour_dir)
            .map_err(|e| format!("Failed creating {}: {}", parkour_dir.display(), e))?;

        std::fs::write(autorun_dir.join("mcgm_parkour.lua"), &autorun_src)
            .map_err(|e| e.to_string())?;
        std::fs::write(parkour_dir.join(&map_fname), &map_lua_src).map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub fn generate_map_physics_lua(
    map_name: &str,
    scale_factor: f64,
    default_mc_physics: bool,
    zones: &[PhysicsZone],
) -> String {
    // Escaped so arbitrary map names can never break out of the Lua string literal.
    let map_key = lua_escape_str(&map_name.to_lowercase());
    let cell_size = 512.0;

    // Spatial bucketing in XY grid cells, grouped by normalized zone kind (Format A).
    let mut buckets: BTreeMap<i32, BTreeMap<i32, BTreeMap<&str, Vec<&PhysicsZone>>>> =
        BTreeMap::new();
    let mut has_kinds: BTreeSet<&str> = BTreeSet::new();
    for z in zones {
        let eff_kind = if z.kind == "ladder" || z.kind == "vine" {
            "climb"
        } else {
            z.kind.as_str()
        };
        has_kinds.insert(eff_kind);
        let cx0 = (z.min[0].min(z.max[0]) / cell_size).floor() as i32;
        let cx1 = (z.min[0].max(z.max[0]) / cell_size).floor() as i32;
        let cy0 = (z.min[1].min(z.max[1]) / cell_size).floor() as i32;
        let cy1 = (z.min[1].max(z.max[1]) / cell_size).floor() as i32;
        for cx in cx0..=cx1 {
            for cy in cy0..=cy1 {
                buckets
                    .entry(cx)
                    .or_default()
                    .entry(cy)
                    .or_default()
                    .entry(eff_kind)
                    .or_default()
                    .push(z);
            }
        }
    }

    let mut out = String::with_capacity(zones.len() * 48 + 384);
    out.push_str("if SERVER then AddCSLuaFile() end\n");
    out.push_str("MCGM_PHYSICS = MCGM_PHYSICS or {}\n");
    out.push_str("MCGM_PHYSICS.Maps = MCGM_PHYSICS.Maps or {}\n");
    let has_runtime_water = has_kinds.contains("water");
    let _ = writeln!(
        out,
        "local mapData = {{\n  scale = {:.2},\n  enabled_by_default = {},\n  default_mc_physics = {},\n  has_runtime_water = {},\n  chunk_size = 512,",
        scale_factor, default_mc_physics, default_mc_physics, has_runtime_water
    );

    out.push_str("  has_kinds = { ");
    for k in &has_kinds {
        let _ = write!(out, "[\"{}\"] = true, ", k);
    }
    out.push_str("},\n  buckets = {\n");

    for (cx, y_map) in &buckets {
        let _ = writeln!(out, "    [{}] = {{", cx);
        for (cy, kind_map) in y_map {
            let _ = writeln!(out, "      [{}] = {{", cy);
            for (kind, list) in kind_map {
                let _ = write!(out, "        [\"{}\"] = {{ ", kind);
                if *kind == "water_flow" {
                    for z in list.iter() {
                        let _ = write!(
                            out,
                            "{:.1}, {:.1}, {:.1}, {:.1}, {:.1}, {:.1}, {:.3}, {:.3}, {:.3}, ",
                            z.min[0].min(z.max[0]),
                            z.min[1].min(z.max[1]),
                            z.min[2].min(z.max[2]),
                            z.min[0].max(z.max[0]),
                            z.min[1].max(z.max[1]),
                            z.min[2].max(z.max[2]),
                            z.flow[0],
                            z.flow[1],
                            z.flow[2],
                        );
                    }
                } else {
                    for z in list.iter() {
                        let _ = write!(
                            out,
                            "{:.1}, {:.1}, {:.1}, {:.1}, {:.1}, {:.1}, ",
                            z.min[0].min(z.max[0]),
                            z.min[1].min(z.max[1]),
                            z.min[2].min(z.max[2]),
                            z.min[0].max(z.max[0]),
                            z.min[1].max(z.max[1]),
                            z.min[2].max(z.max[2]),
                        );
                    }
                }
                out.push_str("},\n");
            }
            out.push_str("      },\n");
        }
        out.push_str("    },\n");
    }

    out.push_str("  }\n}\n");
    let _ = writeln!(out, "MCGM_PHYSICS.Maps[\"{}\"] = mapData", map_key);
    let _ = writeln!(
        out,
        "if _G.MCGM_RegisterMap then _G.MCGM_RegisterMap(\"{}\", mapData) end",
        map_key
    );
    out
}

pub fn generate_mcgm_physics_upgrade_shim() -> String {
    concat!(
        "-- Forward-upgrade loader for MCGM Physics v6\n",
        "-- Ensures maps run the latest physics runtime even if an older addon shadows mcgm_physics.lua.\n",
        "if SERVER then\n",
        "    AddCSLuaFile()\n",
        "    AddCSLuaFile(\"mcgm_runtime/physics_v6.lua\")\n",
        "end\n",
        "if not _G.MCGM_PHYSICS or (_G.MCGM_PHYSICS.Version or 0) < 6 or not _G.MCGM_PHYSICS._LoadedV6 then\n",
        "    include(\"mcgm_runtime/physics_v6.lua\")\n",
        "end\n"
    )
    .to_string()
}

pub fn install_mc_physics_files(
    map_name: &str,
    dest_lua_dirs: &[&Path],
    scale_factor: f64,
    default_mc_physics: bool,
    zones: &[PhysicsZone],
) -> Result<(), String> {
    let autorun_src = generate_mcgm_physics_autorun();
    let upgrade_shim = generate_mcgm_physics_upgrade_shim();
    let smooth_src = generate_mcgm_smooth_fall_autorun();
    let map_lua_src = generate_map_physics_lua(map_name, scale_factor, default_mc_physics, zones);

    for &lua_dir in dest_lua_dirs {
        let autorun_dir = lua_dir.join("autorun");
        let runtime_dir = lua_dir.join("mcgm_runtime");
        let maps_cfg_dir = lua_dir.join("mcgm_physics");
        let maps_alt_dir = lua_dir.join("mcgm_maps");
        std::fs::create_dir_all(&autorun_dir)
            .map_err(|e| format!("Failed creating {}: {}", autorun_dir.display(), e))?;
        std::fs::create_dir_all(&runtime_dir)
            .map_err(|e| format!("Failed creating {}: {}", runtime_dir.display(), e))?;
        std::fs::create_dir_all(&maps_cfg_dir)
            .map_err(|e| format!("Failed creating {}: {}", maps_cfg_dir.display(), e))?;
        std::fs::create_dir_all(&maps_alt_dir)
            .map_err(|e| format!("Failed creating {}: {}", maps_alt_dir.display(), e))?;

        std::fs::write(autorun_dir.join("mcgm_physics.lua"), &autorun_src)
            .map_err(|e| e.to_string())?;
        std::fs::write(runtime_dir.join("physics_v6.lua"), &autorun_src)
            .map_err(|e| e.to_string())?;
        std::fs::write(autorun_dir.join("zzz_mcgm_physics_v6.lua"), &upgrade_shim)
            .map_err(|e| e.to_string())?;
        std::fs::write(autorun_dir.join("mcgm_smooth_fall.lua"), &smooth_src)
            .map_err(|e| e.to_string())?;
        let map_stem = sanitize_map_stem(map_name);
        if map_stem != map_name.to_lowercase() {
            eprintln!(
                "[Glua] Warning: map name '{}' contains unsafe characters; using file stem '{}' \
                 (exotic names will not auto-load their physics config in GMod)",
                map_name, map_stem
            );
        }
        let map_fname = format!("{}.lua", map_stem);
        std::fs::write(maps_cfg_dir.join(&map_fname), &map_lua_src)
            .map_err(|e| e.to_string())?;
        std::fs::write(maps_alt_dir.join(&map_fname), &map_lua_src)
            .map_err(|e| e.to_string())?;

        // Remove any stale .ain node graph from earlier compiles of this map name
        if let Some(root_dir) = lua_dir.parent() {
            let graphs_dir = root_dir.join("maps").join("graphs");
            let stale_ain = graphs_dir.join(format!("{}.ain", map_stem));
            if stale_ain.is_file() {
                let _ = std::fs::remove_file(&stale_ain);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod v6_runtime_tests {
    use super::*;

    #[test]
    fn v6_autorun_and_upgrade_shim_support_coexistence_and_state_resets() {
        let autorun = generate_mcgm_physics_autorun();
        let shim = generate_mcgm_physics_upgrade_shim();
        assert!(autorun.contains("local VERSION = 6"));
        assert!(autorun.contains("_LoadedV6 = true"));
        assert!(autorun.contains("function MCGM.Unload()"));
        assert!(autorun.contains("CleanupPreviousRuntime"));
        assert!(autorun.contains("MCGM_RestoreDlight"));
        assert!(autorun.contains("_OwnedHooks"));
        assert!(autorun.contains("_OwnedCvarCallbacks"));
        assert!(autorun.contains("_OwnedTimers"));
        assert!(autorun.contains("_LoadHistory"));
        assert!(autorun.contains("_SavedRDynamic"));
        assert!(autorun.contains("_G.MCGM_PHYSICS_SAVED_RDYNAMIC"));
        assert!(autorun.contains("_RDynamicUserOverrode"));
        assert!(autorun.contains("MCGM_RDynamicWatch"));
        assert!(autorun.contains("ResetPlayerHazardState"));
        assert!(autorun.contains("PlayerEnteredVehicle"));
        assert!(autorun.contains("PlayerLeaveVehicle"));
        assert!(autorun.contains("PlayerDeath"));
        assert!(autorun.contains("DistToSqr(curPos)"));
        assert!(shim.contains("mcgm_runtime/physics_v6.lua"));
        assert!(shim.contains("(_G.MCGM_PHYSICS.Version or 0) < 6"));
        assert!(shim.contains("not _G.MCGM_PHYSICS._LoadedV6"));

        let tmp = tempfile::tempdir().unwrap();
        let lua_dir = tmp.path().join("lua");
        install_mc_physics_files("gm_test_test", &[lua_dir.as_path()], 39.37, true, &[]).unwrap();
        assert!(lua_dir.join("autorun/mcgm_physics.lua").is_file());
        assert!(lua_dir.join("mcgm_runtime/physics_v6.lua").is_file());
        assert!(lua_dir.join("autorun/zzz_mcgm_physics_v6.lua").is_file());
        assert!(lua_dir.join("mcgm_physics/gm_test_test.lua").is_file());
    }
}
