use image::{ImageBuffer, Rgba, RgbaImage};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy)]
pub struct SkyPalette {
    pub zenith: [u8; 3],
    pub horizon: [u8; 3],
    pub fog: [u8; 3],
    pub cloud_top: [u8; 3],
    pub cloud_side_x: [u8; 3],
    pub cloud_side_y: [u8; 3],
    pub cloud_bottom: [u8; 3],
    pub cloud_alpha: u8,
    pub is_night: bool,
}

// Authentic Minecraft Color Palettes (fog == horizon for seamless sky-horizon blending)
const DAY_ZENITH: [u8; 3] = [120, 167, 255]; // #78A7FF
const DAY_HORIZON: [u8; 3] = [188, 214, 255]; // #BCD6FF
const DAY_FOG: [u8; 3] = DAY_HORIZON;

const REALISTIC_ZENITH: [u8; 3] = [112, 152, 208];
const REALISTIC_HORIZON: [u8; 3] = [174, 194, 214];
const REALISTIC_FOG: [u8; 3] = REALISTIC_HORIZON;

const BRIGHT_ZENITH: [u8; 3] = [132, 178, 255];
const BRIGHT_HORIZON: [u8; 3] = [200, 224, 255];
const BRIGHT_FOG: [u8; 3] = BRIGHT_HORIZON;

const NIGHT_ZENITH: [u8; 3] = [5, 7, 18]; // #050712
const NIGHT_HORIZON: [u8; 3] = [13, 21, 44]; // #0D152C
const NIGHT_FOG: [u8; 3] = NIGHT_HORIZON;

const NETHER_ZENITH: [u8; 3] = [42, 8, 8]; // #2A0808
const NETHER_HORIZON: [u8; 3] = [72, 16, 12]; // #48100C
const NETHER_FOG: [u8; 3] = NETHER_HORIZON;

const END_ZENITH: [u8; 3] = [8, 4, 16]; // #080410
const END_HORIZON: [u8; 3] = [20, 10, 34]; // #140A22
const END_FOG: [u8; 3] = END_HORIZON;

// Sun colors (Minecraft authentic square pixel sun)
const SUN_CORE: Rgba<u8> = Rgba([255, 255, 255, 255]);
const SUN_INNER: Rgba<u8> = Rgba([255, 253, 238, 255]);
const SUN_OUTER: Rgba<u8> = Rgba([255, 244, 208, 255]);

// Moon colors (Minecraft authentic square pixel moon)
const MOON_BODY: Rgba<u8> = Rgba([240, 244, 252, 255]);
const MOON_CORE: Rgba<u8> = Rgba([255, 255, 255, 255]);
const MOON_RIM: Rgba<u8> = Rgba([150, 165, 185, 255]);
const MOON_CRATER_LIGHT: Rgba<u8> = Rgba([170, 182, 200, 255]);
const MOON_CRATER_DARK: Rgba<u8> = Rgba([135, 148, 168, 255]);

pub fn palette_for_style(style: &str) -> SkyPalette {
    match style.trim().to_lowercase().as_str() {
        "night" => SkyPalette {
            zenith: NIGHT_ZENITH,
            horizon: NIGHT_HORIZON,
            fog: NIGHT_FOG,
            cloud_top: [78, 92, 128],
            cloud_side_x: [64, 76, 108],
            cloud_side_y: [58, 70, 100],
            cloud_bottom: [46, 56, 82],
            cloud_alpha: 185,
            is_night: true,
        },
        "nether" => SkyPalette {
            zenith: NETHER_ZENITH,
            horizon: NETHER_HORIZON,
            fog: NETHER_FOG,
            cloud_top: [92, 28, 24],
            cloud_side_x: [78, 22, 18],
            cloud_side_y: [70, 18, 16],
            cloud_bottom: [58, 14, 12],
            cloud_alpha: 0,
            is_night: false,
        },
        "end" => SkyPalette {
            zenith: END_ZENITH,
            horizon: END_HORIZON,
            fog: END_FOG,
            cloud_top: [44, 28, 68],
            cloud_side_x: [36, 22, 56],
            cloud_side_y: [32, 18, 50],
            cloud_bottom: [26, 14, 42],
            cloud_alpha: 0,
            is_night: true,
        },
        "bright" => SkyPalette {
            zenith: BRIGHT_ZENITH,
            horizon: BRIGHT_HORIZON,
            fog: BRIGHT_FOG,
            cloud_top: [255, 255, 255],
            cloud_side_x: [232, 240, 250],
            cloud_side_y: [222, 232, 246],
            cloud_bottom: [204, 216, 234],
            cloud_alpha: 220,
            is_night: false,
        },
        "gmod" => SkyPalette {
            zenith: REALISTIC_ZENITH,
            horizon: REALISTIC_HORIZON,
            fog: REALISTIC_FOG,
            cloud_top: [246, 249, 254],
            cloud_side_x: [220, 228, 240],
            cloud_side_y: [210, 220, 234],
            cloud_bottom: [190, 202, 218],
            cloud_alpha: 210,
            is_night: false,
        },
        _ => SkyPalette {
            zenith: DAY_ZENITH,
            horizon: DAY_HORIZON,
            fog: DAY_FOG,
            cloud_top: [255, 255, 255],
            cloud_side_x: [228, 236, 246],
            cloud_side_y: [216, 226, 240],
            cloud_bottom: [194, 206, 224],
            cloud_alpha: 218,
            is_night: false,
        },
    }
}

/// Generates a 128x128 radial smoothstep alpha mask (RGB = 255,255,255) for
/// zero-rebuild continuous cloud fading via `$basetexturetransform`.
pub fn generate_cloud_fade_mask(out_path: &Path) -> Result<PathBuf, String> {
    if let Some(parent) = out_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|e| format!("Failed creating cloud mask dir: {}", e))?;
    }
    const N: u32 = 128;
    let mut img: RgbaImage = ImageBuffer::new(N, N);
    let half = (N as f32 - 1.0) * 0.5;
    for y in 0..N {
        for x in 0..N {
            let border = x == 0 || x == N - 1 || y == 0 || y == N - 1;
            let a = if border {
                0u8
            } else {
                let nx = (x as f32 - half) / half;
                let ny = (y as f32 - half) / half;
                let r = (nx * nx + ny * ny).sqrt();
                let t = ((r - 0.42) / (0.94 - 0.42)).clamp(0.0, 1.0);
                let opacity = 1.0 - t * t * (3.0 - 2.0 * t);
                (opacity * 255.0).round().clamp(0.0, 255.0) as u8
            };
            img.put_pixel(x, y, Rgba([255, 255, 255, a]));
        }
    }
    crate::atlas::save_png_fast(&img, out_path)
        .map_err(|e| format!("Failed saving cloud fade mask {}: {}", out_path.display(), e))?;
    Ok(out_path.to_path_buf())
}

fn lerp_rgb(a: [u8; 3], b: [u8; 3], t: f32) -> Rgba<u8> {
    let tc = t.clamp(0.0, 1.0);
    Rgba([
        (a[0] as f32 * (1.0 - tc) + b[0] as f32 * tc).round() as u8,
        (a[1] as f32 * (1.0 - tc) + b[1] as f32 * tc).round() as u8,
        (a[2] as f32 * (1.0 - tc) + b[2] as f32 * tc).round() as u8,
        255,
    ])
}

pub fn skybox_name_for_map(map_name: &str, style: &str) -> String {
    let style_tag = match style.trim().to_ascii_lowercase().as_str() {
        "night" => "nt",
        "gmod" => "gm",
        "bright" => "br",
        "nether" => "ne",
        "end" => "en",
        _ => "mc",
    };
    let lower = map_name.trim().to_ascii_lowercase();
    let mut hash: u32 = 0x811c_9dc5;
    for b in lower.as_bytes() {
        hash ^= *b as u32;
        hash = hash.wrapping_mul(0x0100_0193);
    }
    let short_map: String = lower
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(8)
        .collect();
    let short_map = if short_map.is_empty() {
        "map".to_string()
    } else {
        short_map
    };
    format!("mcgm_{}_{:04x}_{}_v4", short_map, hash & 0xFFFF, style_tag)
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn generate_minecraft_skybox(style: &str, out_dir: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    generate_minecraft_skybox_with_options(style, out_dir, 512, "mc_sky3_")
}

pub fn generate_minecraft_skybox_named(
    style: &str,
    out_dir: &Path,
    sky_name: &str,
) -> Result<Vec<(String, PathBuf)>, String> {
    generate_minecraft_skybox_with_name(style, out_dir, 512, sky_name)
}

#[cfg_attr(not(test), allow(dead_code))]
fn generate_minecraft_skybox_with_options(
    style: &str,
    out_dir: &Path,
    size: u32,
    prefix: &str,
) -> Result<Vec<(String, PathBuf)>, String> {
    let clean_style = match style.trim().to_lowercase().as_str() {
        "night" => "night",
        "gmod" => "gmod",
        "bright" => "bright",
        "nether" => "nether",
        "end" => "end",
        _ => "minecraft",
    };
    let sky_prefix = format!("{}{}", prefix, clean_style);
    generate_minecraft_skybox_with_name(style, out_dir, size, &sky_prefix)
}

fn generate_minecraft_skybox_with_name(
    style: &str,
    out_dir: &Path,
    size: u32,
    sky_prefix: &str,
) -> Result<Vec<(String, PathBuf)>, String> {
    std::fs::create_dir_all(out_dir).map_err(|e| format!("Failed creating skybox dir: {}", e))?;
    let size = size.clamp(64, 4096);
    let pal = palette_for_style(style);
    let clean_style = match style.trim().to_lowercase().as_str() {
        "night" => "night",
        "gmod" => "gmod",
        "bright" => "bright",
        "nether" => "nether",
        "end" => "end",
        _ => "minecraft",
    };

    // 1. Render the sun, moon and stars on the top face
    let mut up_img: RgbaImage = ImageBuffer::from_pixel(
        size,
        size,
        Rgba([pal.zenith[0], pal.zenith[1], pal.zenith[2], 255]),
    );
    if clean_style == "nether" {
        // Nether sky is a dark crimson lava-haze void with no sun, moon, or stars
    } else if clean_style == "end" {
        let pad_y = ((10.0 * size as f32) / 512.0).round().max(2.0) as u32;
        draw_end_stars(
            &mut up_img,
            90,
            3001,
            pad_y,
            size.saturating_sub(pad_y).max(pad_y + 1),
        );
    } else if pal.is_night {
        let avoid_r = ((90.0 * size as f32) / 512.0).round() as i32;
        let pad_y = ((10.0 * size as f32) / 512.0).round().max(2.0) as u32;
        draw_pixel_stars(
            &mut up_img,
            60,
            1001,
            pad_y,
            size.saturating_sub(pad_y).max(pad_y + 1),
            avoid_r,
        );
        draw_pixel_moon(&mut up_img, size);
    } else {
        draw_pixel_sun(&mut up_img, size, clean_style);
    }

    // 2. DN Face (Nadir / Fog)
    let dn_img: RgbaImage =
        ImageBuffer::from_pixel(size, size, Rgba([pal.fog[0], pal.fog[1], pal.fog[2], 255]));

    // 3. Side Faces: ft, rt, bk, lf (360-degree panoramic horizon)
    // Source Engine skybox side faces span +45 deg (y=0) to -45 deg (y=pano_h-1),
    // so the 0 deg eye-level horizon is at y = pano_h / 2. Smoothstep from zenith
    // at y=0 to exact pal.horizon (== pal.fog) at y=pano_h/2, and keep the lower
    // hemisphere solid pal.horizon so fogged distant silhouettes vanish seamlessly.
    let pano_w = size.checked_mul(4).unwrap_or(4096 * 4);
    let pano_h = size;
    let mut pano: RgbaImage = ImageBuffer::new(pano_w, pano_h);
    let horizon_row = pano_h / 2;
    let horizon_denom = horizon_row.max(1) as f32;
    let horizon_px = Rgba([pal.horizon[0], pal.horizon[1], pal.horizon[2], 255]);
    for y in 0..pano_h {
        let col = if y <= horizon_row {
            let raw = (y as f32 / horizon_denom).clamp(0.0, 1.0);
            let t = raw * raw * (3.0 - 2.0 * raw);
            lerp_rgb(pal.zenith, pal.horizon, t)
        } else {
            horizon_px
        };
        for x in 0..pano_w {
            pano.put_pixel(x, y, col);
        }
    }

    if clean_style == "nether" {
        // Keep uniform crimson-to-lava-haze gradient on Nether horizon faces
    } else if clean_style == "end" {
        let min_y = ((10.0 * size as f32) / 512.0).round().max(1.0) as u32;
        let max_y = ((236.0 * size as f32) / 512.0)
            .round()
            .min((size / 2).saturating_sub(2).max(min_y + 1) as f32) as u32;
        for face_idx in 0..4u32 {
            let sub_seed = 4000u64 + (face_idx as u64) * 29;
            let x_off = face_idx * size;
            let mut slice = image::imageops::crop_imm(&pano, x_off, 0, size, size).to_image();
            draw_end_stars(&mut slice, 55, sub_seed, min_y, max_y);
            image::imageops::replace(&mut pano, &slice, x_off as i64, 0);
        }
    } else if pal.is_night {
        let min_y = ((12.0 * size as f32) / 512.0).round().max(1.0) as u32;
        let max_y = ((220.0 * size as f32) / 512.0)
            .round()
            .min((size / 2).saturating_sub(4).max(min_y + 1) as f32) as u32;
        for face_idx in 0..4u32 {
            let sub_seed = 2000u64 + (face_idx as u64) * 17;
            let x_off = face_idx * size;
            let mut slice = image::imageops::crop_imm(&pano, x_off, 0, size, size).to_image();
            draw_pixel_stars(&mut slice, 35, sub_seed, min_y, max_y, 0);
            image::imageops::replace(&mut pano, &slice, x_off as i64, 0);
        }
    }

    let faces: [(&str, RgbaImage); 6] = [
        ("up", up_img),
        ("dn", dn_img),
        ("lf", image::imageops::crop_imm(&pano, size * 3, 0, size, size).to_image()),
        ("rt", image::imageops::crop_imm(&pano, size, 0, size, size).to_image()),
        ("ft", image::imageops::crop_imm(&pano, 0, 0, size, size).to_image()),
        ("bk", image::imageops::crop_imm(&pano, size * 2, 0, size, size).to_image()),
    ];

    let mut written = Vec::with_capacity(6);
    for (suffix, img) in faces {
        let p = out_dir.join(format!("{}{}.png", sky_prefix, suffix));
        crate::atlas::save_png_fast(&img, &p)
            .map_err(|e| format!("Failed saving skybox face {}: {}", p.display(), e))?;
        written.push((format!("{}{}", sky_prefix, suffix), p));
    }

    Ok(written)
}

fn fill_rect(img: &mut RgbaImage, x1: i32, y1: i32, x2: i32, y2: i32, col: Rgba<u8>) {
    let w = img.width() as i32;
    let h = img.height() as i32;
    let sx = x1.max(0);
    let sy = y1.max(0);
    let ex = x2.min(w - 1);
    let ey = y2.min(h - 1);
    if sx > ex || sy > ey {
        return;
    }
    for y in sy..=ey {
        for x in sx..=ex {
            img.put_pixel(x as u32, y as u32, col);
        }
    }
}

fn draw_pixel_sun(img: &mut RgbaImage, size: u32, style: &str) {
    let cx = (size / 2) as i32;
    let cy = (size / 2) as i32;
    let scale = size as f32 / 512.0;

    let (outer_base, inner_base, core_base) = if style == "bright" {
        (32.0f32, 24.0f32, 18.0f32)
    } else {
        (24.0f32, 20.0f32, 16.0f32)
    };
    let outer_half = (outer_base * scale).round().max(3.0) as i32;
    let inner_half = (inner_base * scale).round().max(2.0) as i32;
    let core_half = (core_base * scale).round().max(1.0) as i32;

    fill_rect(img, cx - outer_half, cy - outer_half, cx + outer_half - 1, cy + outer_half - 1, SUN_OUTER);
    fill_rect(img, cx - inner_half, cy - inner_half, cx + inner_half - 1, cy + inner_half - 1, SUN_INNER);
    fill_rect(img, cx - core_half, cy - core_half, cx + core_half - 1, cy + core_half - 1, SUN_CORE);
}

fn draw_pixel_moon(img: &mut RgbaImage, size: u32) {
    let cx = (size / 2) as i32;
    let cy = (size / 2) as i32;
    let scale = size as f32 / 512.0;
    let half = (48.0 * scale).round().max(6.0) as i32;
    let rim = (4.0 * scale).round().max(1.0) as i32;
    let block = (8.0 * scale).round().max(1.0) as i32;

    let x1 = cx - half;
    let y1 = cy - half;
    let x2 = cx + half - 1;
    let y2 = cy + half - 1;

    fill_rect(img, x1, y1, x2, y2, MOON_RIM);
    fill_rect(img, x1 + rim, y1 + rim, x2 - rim, y2 - rim, MOON_BODY);

    let craters: [(i32, i32, i32, i32, bool); 8] = [
        (2, 2, 3, 2, true),
        (2, 4, 2, 2, false),
        (6, 3, 2, 3, true),
        (7, 2, 2, 2, false),
        (3, 7, 3, 2, false),
        (4, 8, 2, 2, true),
        (7, 7, 3, 3, true),
        (8, 6, 2, 2, false),
    ];

    for (gx, gy, gw, gh, is_dark) in craters {
        let col = if is_dark { MOON_CRATER_DARK } else { MOON_CRATER_LIGHT };
        let px = x1 + rim + gx * block;
        let py = y1 + rim + gy * block;
        fill_rect(img, px, py, px + gw * block - 1, py + gh * block - 1, col);
    }

    let hl_lo = (8.0 * scale).round().max(1.0) as i32;
    let hl_hi = ((24.0 * scale).round() as i32).max(hl_lo + 1);
    fill_rect(img, x1 + hl_lo, y1 + hl_lo, x1 + hl_hi, y1 + hl_hi, MOON_CORE);
}

fn draw_pixel_stars(
    img: &mut RgbaImage,
    count: usize,
    seed: u64,
    min_y: u32,
    max_y: u32,
    avoid_center_radius: i32,
) {
    let size = img.width() as i32;
    let cx = size / 2;
    let cy = size / 2;

    const STAR_COLORS: [Rgba<u8>; 4] = [
        Rgba([255, 255, 255, 255]), // Pure white
        Rgba([220, 235, 255, 255]), // Cool diamond white
        Rgba([255, 250, 215, 255]), // Warm star
        Rgba([190, 210, 240, 255]), // Dim bluish star
    ];

    let mut rng = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut next_u64 = || -> u64 {
        rng = rng
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        rng
    };

    let x_lo = 4i32;
    let x_hi = (size - 5).max(x_lo);
    let x_span = (x_hi - x_lo + 1) as u64;
    let y_lo = (min_y as i32).min(size - 2);
    let y_hi = (max_y as i32).max(y_lo).min(size - 2);
    let y_span = (y_hi - y_lo + 1) as u64;

    let mut placed = 0usize;
    let mut attempts = 0usize;
    while placed < count && attempts < count * 10 {
        attempts += 1;
        let x = x_lo + ((next_u64() >> 16) % x_span) as i32;
        let y = y_lo + ((next_u64() >> 16) % y_span) as i32;

        if avoid_center_radius > 0 {
            let dx = x - cx;
            let dy = y - cy;
            if dx * dx + dy * dy < avoid_center_radius * avoid_center_radius {
                continue;
            }
        }

        let col = STAR_COLORS[((next_u64() >> 24) % 4) as usize];
        let star_roll = ((next_u64() >> 20) % 100) as u32;
        if star_roll < 65 {
            img.put_pixel(x as u32, y as u32, col);
        } else if star_roll < 90 {
            fill_rect(img, x, y, x + 1, y + 1, col);
        } else {
            img.put_pixel(x as u32, y as u32, col);
            img.put_pixel((x - 1).max(0) as u32, y as u32, col);
            img.put_pixel((x + 1).min(size - 1) as u32, y as u32, col);
            img.put_pixel(x as u32, (y - 1).max(0) as u32, col);
            img.put_pixel(x as u32, (y + 1).min(size - 1) as u32, col);
        }

        placed += 1;
    }
}

fn draw_end_stars(
    img: &mut RgbaImage,
    count: usize,
    seed: u64,
    min_y: u32,
    max_y: u32,
) {
    let size = img.width() as i32;
    const END_STAR_COLORS: [Rgba<u8>; 4] = [
        Rgba([195, 155, 255, 255]), // Pale violet
        Rgba([145, 95, 210, 255]),  // Deep purple
        Rgba([225, 200, 255, 255]), // Bright lavender
        Rgba([105, 70, 165, 255]),  // Dim void purple
    ];

    let mut rng = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut next_u64 = || -> u64 {
        rng = rng
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        rng
    };

    let x_lo = 4i32;
    let x_hi = (size - 5).max(x_lo);
    let x_span = (x_hi - x_lo + 1) as u64;
    let y_lo = (min_y as i32).min(size - 2);
    let y_hi = (max_y as i32).max(y_lo).min(size - 2);
    let y_span = (y_hi - y_lo + 1) as u64;

    for _ in 0..count {
        let x = x_lo + ((next_u64() >> 16) % x_span) as i32;
        let y = y_lo + ((next_u64() >> 16) % y_span) as i32;
        let col = END_STAR_COLORS[((next_u64() >> 24) % 4) as usize];
        let roll = ((next_u64() >> 20) % 100) as u32;
        if roll < 70 {
            img.put_pixel(x as u32, y as u32, col);
        } else {
            fill_rect(img, x, y, x + 1, y + 1, col);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn daylight_sky_contains_only_gradient_and_pale_sun() {
        let dir = tempfile::tempdir().unwrap();
        for size in [64, 512] {
            let faces = generate_minecraft_skybox_with_options("minecraft", dir.path(), size, "qa_").unwrap();
            for (name, path) in faces {
                let img = image::open(path).unwrap().into_rgba8();
                if name.ends_with("up") {
                    assert_eq!(*img.get_pixel(size / 2, size / 2), SUN_CORE);
                    assert!(img.pixels().all(|p| *p == *img.get_pixel(0, 0)
                        || [SUN_CORE, SUN_INNER, SUN_OUTER].contains(p)));
                    assert!(SUN_OUTER[0] - SUN_OUTER[2] <= 50);
                    let width = img.rows().nth(size as usize / 2).unwrap()
                        .filter(|p| [SUN_CORE, SUN_INNER, SUN_OUTER].contains(p)).count();
                    assert!(width > 0 && width <= size as usize / 8);
                } else if !name.ends_with("dn") {
                    for (y, row) in img.rows().enumerate() {
                        assert!(row.into_iter().all(|p| p == img.get_pixel(0, y as u32)));
                    }
                }
            }
        }
    }
}
