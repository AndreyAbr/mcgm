use std::path::{Path, PathBuf};

/// None follows the instance. An explicit empty list disables all packs.
pub type Selection = Option<Vec<PathBuf>>;

pub fn gui_value(paths: &[PathBuf]) -> String {
    if paths.is_empty() {
        return "-".into();
    }
    paths
        .iter()
        .map(|p| p.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" | ")
}

pub fn parse_gui(value: &str) -> Result<Selection, String> {
    match value.trim() {
        "" => Ok(None),
        "-" => Ok(Some(Vec::new())),
        text => text
            .split('|')
            .map(|s| {
                let item = s.trim().trim_matches('"');
                if item.is_empty() {
                    Err("Empty resource pack path".to_owned())
                } else {
                    Ok(PathBuf::from(item))
                }
            })
            .collect::<Result<Vec<_>, _>>()
            .map(Some),
    }
}

fn instance(world: &Path) -> Option<&Path> {
    world
        .ancestors()
        .skip(1)
        .take(3)
        .find(|dir| dir.join("options.txt").is_file() || dir.join("resourcepacks").is_dir())
}

pub fn browse_root(world: &Path) -> Option<PathBuf> {
    instance(world)
        .map(|p| p.join("resourcepacks"))
        .filter(|p| p.is_dir())
}

fn configured(root: &Path) -> Result<Option<Vec<PathBuf>>, String> {
    let path = root.join("options.txt");
    if !path.is_file() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let Some(value) = text
        .lines()
        .find_map(|s| s.trim().strip_prefix("resourcePacks:"))
    else {
        return Ok(None);
    };
    let names: Vec<String> = serde_json::from_str(value)
        .map_err(|e| format!("{} resourcePacks: {e}", path.display()))?;
    let mut paths = Vec::new();
    for name in names {
        // Ignore built-in packs provided by vanilla or mods.
        let Some(file) = name.strip_prefix("file/") else {
            continue;
        };
        if file.contains(['/', '\\', ':']) || matches!(file, "" | "." | "..") {
            return Err(format!("Invalid resource pack name in options.txt: {file}"));
        }
        let pack = root.join("resourcepacks").join(file);
        if pack.exists() {
            paths.push(pack);
        } else {
            eprintln!("[Assets] Missing resource pack: {}", pack.display());
        }
    }
    Ok(Some(paths))
}

pub fn resolve(world: Option<&Path>, selection: &Selection) -> Result<Vec<PathBuf>, String> {
    if let Some(paths) = selection {
        return Ok(paths.clone());
    }
    let Some(world) = world else {
        return Ok(Vec::new());
    };
    let mut packs = Vec::new();
    if let Some(root) = instance(world) {
        if let Some(active) = configured(root)? {
            packs = active;
        } else {
            // Preserve legacy discovery for instances without resourcePacks.
            let mut folders = Vec::new();
            if let Ok(files) = std::fs::read_dir(root.join("resourcepacks")) {
                for file in files.flatten() {
                    let p = file.path();
                    if p.is_dir() && p.join("assets").is_dir() {
                        folders.push(p);
                    } else if p.is_file()
                        && p.extension()
                            .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
                    {
                        packs.push(p);
                    }
                }
            }
            packs.sort();
            folders.sort();
            packs.extend(folders);
        }
    }
    let world_pack = world.join("resources.zip");
    if world_pack.is_file() {
        packs.push(world_pack);
    }
    Ok(packs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assets::AssetIndex;
    use crate::atlas::{compute_atlas_cache_hash, TexRequestKey};
    use crate::cli::CliArgs;
    use clap::Parser;
    use std::{
        fs,
        io::{Cursor, Write},
    };

    #[test]
    fn cli_and_gui_preserve_pack_priority() {
        let paths = vec![PathBuf::from("Папка 1"), PathBuf::from("B.zip")];
        let cli = CliArgs::try_parse_from([
            "mcgm",
            "--resource-pack",
            "Папка 1",
            "--resource-pack",
            "B.zip",
        ])
        .unwrap();
        assert_eq!(cli.pack_selection(), Some(paths.clone()));
        assert_eq!(parse_gui(&gui_value(&paths)).unwrap(), cli.pack_selection());
        assert_eq!(parse_gui("").unwrap(), None);
        assert!(parse_gui("a || b").is_err());
        let off = CliArgs::try_parse_from(["mcgm", "--no-resource-packs"]).unwrap();
        assert_eq!(off.pack_selection(), parse_gui("-").unwrap());
        assert!(
            CliArgs::try_parse_from(["mcgm", "--resource-pack", "A", "--no-resource-packs"])
                .is_err()
        );
    }

    #[test]
    fn automatic_selection_respects_options_and_world_override() {
        let tmp = tempfile::tempdir().unwrap();
        let world = tmp.path().join("saves/Test");
        fs::create_dir_all(&world).unwrap();
        let rp = tmp.path().join("resourcepacks");
        fs::create_dir_all(rp.join("Z/assets")).unwrap();
        let a = rp.join("a.zip");
        let z = rp.join("Z");
        let local = world.join("resources.zip");
        for file in [&a, &local, &rp.join("unused.zip")] {
            fs::write(file, b"").unwrap();
        }
        let options = tmp.path().join("options.txt");
        fs::write(
            &options,
            "lang:ru_ru\nresourcePacks:[\"vanilla\",\"file/Z\",\"file/a.zip\"]\n",
        )
        .unwrap();
        assert_eq!(
            resolve(Some(&world), &None).unwrap(),
            vec![z.clone(), a, local.clone()]
        );
        assert_eq!(
            resolve(Some(&world), &Some(vec![z.clone()])).unwrap(),
            vec![z]
        );
        fs::write(&options, "resourcePacks:[]").unwrap();
        assert_eq!(resolve(Some(&world), &None).unwrap(), vec![local]);
        assert!(resolve(Some(&world), &Some(vec![])).unwrap().is_empty());
        fs::write(&options, r#"resourcePacks:["file/../outside.zip"]"#).unwrap();
        assert!(resolve(Some(&world), &None).is_err());
    }

    fn png(red: u8) -> Vec<u8> {
        let mut buf = Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(16, 16, image::Rgba([red, 10, 20, 255]))
            .write_to(&mut buf, image::ImageFormat::Png)
            .unwrap();
        buf.into_inner()
    }

    #[test]
    fn folder_zip_overrides_and_same_name_cache_invalidation() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("Тест");
        let zip = tmp.path().join("example.zip");
        let entry = "assets/test/textures/block/tile.png";
        let file = dir.join(entry);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, png(100)).unwrap();
        let mut writer = zip::ZipWriter::new(fs::File::create(&zip).unwrap());
        for (path, bytes) in [
            (entry, png(200)),
            ("assets/test/textures/block/other.png", png(50)),
            (
                "assets/test/textures/block/tile.png.mcmeta",
                br#"{"animation":{}}"#.to_vec(),
            ),
        ] {
            writer
                .start_file(path, zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(&bytes).unwrap();
        }
        writer.finish().unwrap();
        let hash = |paths: &[PathBuf], red| {
            let index = AssetIndex::discover_and_load(None, None, &[], paths, true).unwrap();
            let tile = "test:block/tile";
            assert_eq!(
                index.load_texture_image(tile).unwrap().get_pixel(0, 0)[0],
                red
            );
            assert_eq!(
                index
                    .load_texture_image("test:block/other")
                    .unwrap()
                    .get_pixel(0, 0)[0],
                50
            );
            assert_eq!(
                index.has_asset("assets/test/textures/block/tile.png.mcmeta"),
                red == 200
            );
            let keys = [TexRequestKey {
                tex_ref: tile.into(),
                tint_rgb: None,
            }]
            .into_iter()
            .collect();
            compute_atlas_cache_hash(&index, &keys, 39.37, "minecraft", 8)
        };
        let order = [zip.clone(), dir.clone()];
        let first = hash(&order, 100);
        assert_eq!(first, hash(&order, 100));
        assert_ne!(first, hash(&[dir, zip], 200));
        fs::write(file, png(101)).unwrap();
        assert_ne!(first, hash(&order, 101));
    }

    #[test]
    fn corrupt_explicit_pack_reports_path() {
        let tmp = tempfile::tempdir().unwrap();
        let pack = tmp.path().join("broken.zip");
        fs::write(&pack, b"invalid").unwrap();
        let result = AssetIndex::discover_and_load(None, None, &[], &[pack], true);
        assert!(matches!(result,Err(e) if e.contains("broken.zip")));
    }
}
