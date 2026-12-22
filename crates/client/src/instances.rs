//! Instance (profile) registry.
//!
//! Each instance lives in `<launcher data dir>/instances/<name>/` with an
//! `instance.json` metadata file, plus default `data/` and `cache/` dirs.
//! The extracted game files are referenced via `game_dir` (typically a shared
//! version under `~/.local/MinecraftLauncher/extracted/<version>`), so several
//! instances can share one extracted version while retaining separate game
//! data, settings and caches.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Instance {
    pub name: String,
    /// Release/catalog identifier (or the extracted directory name).
    pub version: String,
    /// `versionName` parsed from AndroidManifest.xml, when known.
    #[serde(default)]
    pub manifest_version: String,
    #[serde(default)]
    pub version_code: i32,
    #[serde(default)]
    pub package: String,
    #[serde(default)]
    pub abi: String,
    /// Extracted game directory (absolute path, or relative to the instance dir).
    pub game_dir: String,
    /// Per-instance data dir; default `<instance dir>/data`.
    #[serde(default)]
    pub data_dir: Option<String>,
    /// Per-instance cache dir; default `<instance dir>/cache`.
    #[serde(default)]
    pub cache_dir: Option<String>,
    /// Optional per-instance runtime lib root.
    #[serde(default)]
    pub runtime_dir: Option<String>,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub last_played: Option<String>,
}

pub fn validate_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("instance name must not be empty".to_string());
    }
    if name.len() > 64 {
        return Err("instance name is too long (max 64 chars)".to_string());
    }
    if name == "." || name == ".." {
        return Err("invalid instance name".to_string());
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
    {
        return Err(format!(
            "invalid instance name '{name}': use letters, digits, '.', '-' or '_'"
        ));
    }
    Ok(())
}

pub fn instances_root(data_dir: &Path) -> PathBuf {
    data_dir.join("instances")
}

pub fn instance_dir(data_dir: &Path, name: &str) -> Result<PathBuf, String> {
    validate_name(name)?;
    Ok(instances_root(data_dir).join(name))
}

pub fn metadata_path(data_dir: &Path, name: &str) -> Result<PathBuf, String> {
    Ok(instance_dir(data_dir, name)?.join("instance.json"))
}

pub fn exists(data_dir: &Path, name: &str) -> bool {
    metadata_path(data_dir, name)
        .map(|p| p.is_file())
        .unwrap_or(false)
}

pub fn load(data_dir: &Path, name: &str) -> Result<Instance, String> {
    let path = metadata_path(data_dir, name)?;
    let bytes = fs::read(&path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            format!("instance '{name}' not found (looked for {})", path.display())
        } else {
            format!("read {}: {e}", path.display())
        }
    })?;
    let mut inst: Instance =
        serde_json::from_slice(&bytes).map_err(|e| format!("parse {}: {e}", path.display()))?;
    if inst.name.is_empty() {
        inst.name = name.to_string();
    }
    Ok(inst)
}

pub fn save(data_dir: &Path, inst: &Instance) -> Result<(), String> {
    let dir = instance_dir(data_dir, &inst.name)?;
    fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let path = dir.join("instance.json");
    let json = serde_json::to_string_pretty(inst).map_err(|e| e.to_string())?;
    let tmp = dir.join("instance.json.tmp");
    fs::write(&tmp, json).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    fs::rename(&tmp, &path).map_err(|e| format!("rename {}: {e}", path.display()))?;
    Ok(())
}

/// Load all valid instances, sorted by name.
pub fn list(data_dir: &Path) -> Vec<Instance> {
    let root = instances_root(data_dir);
    let mut out = Vec::new();
    let Ok(read_dir) = fs::read_dir(&root) else {
        return out;
    };
    for entry in read_dir.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(|s| s.to_string()) else {
            continue;
        };
        match load(data_dir, &name) {
            Ok(inst) => out.push(inst),
            Err(e) => {
                if path.join("instance.json").exists() {
                    log::warn!("instances: {e}");
                }
            }
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Remove an instance directory (metadata + its private data/cache). The
/// shared extracted game directory is never touched.
pub fn remove(data_dir: &Path, name: &str) -> Result<PathBuf, String> {
    let dir = instance_dir(data_dir, name)?;
    if !dir.exists() {
        return Err(format!("instance '{name}' not found"));
    }
    fs::remove_dir_all(&dir).map_err(|e| format!("remove {}: {e}", dir.display()))?;
    Ok(dir)
}

/// Resolve a stored path relative to the instance dir, or the default child.
pub fn resolve_instance_path(data_dir: &Path, inst: &Instance, stored: &Option<String>, default_child: &str) -> PathBuf {
    let dir = instance_dir(data_dir, &inst.name).unwrap_or_else(|_| PathBuf::new());
    match stored.as_deref().filter(|s| !s.is_empty()) {
        Some(p) => {
            let path = Path::new(p);
            if path.is_absolute() {
                path.to_path_buf()
            } else {
                dir.join(path)
            }
        }
        None => dir.join(default_child),
    }
}

pub fn data_dir_for(data_dir: &Path, inst: &Instance) -> PathBuf {
    resolve_instance_path(data_dir, inst, &inst.data_dir, "data")
}

pub fn cache_dir_for(data_dir: &Path, inst: &Instance) -> PathBuf {
    resolve_instance_path(data_dir, inst, &inst.cache_dir, "cache")
}

fn absolutize(path: &Path) -> Result<PathBuf, String> {
    if let Ok(canon) = fs::canonicalize(path) {
        return Ok(canon);
    }
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("current dir: {e}"))?
            .join(path)
    };
    Ok(abs)
}

/// Create (or replace with `force`) an instance pointing at an extracted game
/// directory. Version metadata is read from `AndroidManifest.xml` when present.
pub fn create_from_game_dir(
    data_dir: &Path,
    name: &str,
    game_dir: &Path,
    version_override: Option<&str>,
    force: bool,
) -> Result<Instance, String> {
    validate_name(name)?;
    if !game_dir.is_dir() {
        return Err(format!(
            "game directory '{}' does not exist or is not a directory",
            game_dir.display()
        ));
    }
    let game_dir = absolutize(game_dir)?;
    if exists(data_dir, name) && !force {
        return Err(format!(
            "instance '{name}' already exists (use --force to update it)"
        ));
    }
    let manifest = crate::versions::detect_installed_version(&game_dir);
    let abi = crate::versions::detect_game_abi(&game_dir)
        .unwrap_or_else(|| crate::versions::host_abi().to_string());
    let version = version_override
        .map(str::to_string)
        .filter(|s| !s.is_empty())
        .or_else(|| manifest.as_ref().map(|m| m.version_name.clone()))
        .or_else(|| {
            game_dir
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| name.to_string());

    let previous = load(data_dir, name).ok();
    let inst = Instance {
        name: name.to_string(),
        version,
        manifest_version: manifest
            .as_ref()
            .map(|m| m.version_name.clone())
            .unwrap_or_default(),
        version_code: manifest.as_ref().map(|m| m.version_code).unwrap_or(0),
        package: manifest
            .as_ref()
            .map(|m| m.package.clone())
            .unwrap_or_default(),
        abi,
        game_dir: game_dir.to_string_lossy().into_owned(),
        data_dir: previous.as_ref().and_then(|p| p.data_dir.clone()),
        cache_dir: previous.as_ref().and_then(|p| p.cache_dir.clone()),
        runtime_dir: previous.as_ref().and_then(|p| p.runtime_dir.clone()),
        created_at: previous
            .as_ref()
            .map(|p| p.created_at.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(crate::versions::now_iso8601),
        last_played: previous.as_ref().and_then(|p| p.last_played.clone()),
    };
    save(data_dir, &inst)?;
    // Ensure default directories exist up front.
    let _ = fs::create_dir_all(data_dir_for(data_dir, &inst));
    let _ = fs::create_dir_all(cache_dir_for(data_dir, &inst));
    Ok(inst)
}

/// Update `last_played` and persist the instance.
pub fn touch_last_played(data_dir: &Path, inst: &mut Instance) -> Result<(), String> {
    inst.last_played = Some(crate::versions::now_iso8601());
    save(data_dir, inst)
}

/// Resolve the game directory string: returns the explicit override when
/// provided, otherwise the instance's stored game directory.
pub fn resolve_game_dir(inst: &Instance, explicit: Option<&str>) -> PathBuf {
    if let Some(explicit) = explicit.filter(|s| !s.is_empty()) {
        return PathBuf::from(explicit);
    }
    let stored = Path::new(&inst.game_dir);
    if stored.is_absolute() {
        stored.to_path_buf()
    } else {
        // Relative game_dir values are relative to the launcher data dir;
        // create_from_game_dir always stores absolute paths.
        stored.to_path_buf()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "mr-instances-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_game_dir(base: &Path) -> PathBuf {
        let game = base.join("extracted").join("26.71");
        fs::create_dir_all(game.join("lib").join(crate::versions::host_abi())).unwrap();
        fs::write(
            game.join("AndroidManifest.xml"),
            include_bytes!("../../axml-parser/tests/fixtures/android_manifest_1_26_20.xml"),
        )
        .unwrap();
        game
    }

    #[test]
    fn name_validation() {
        assert!(validate_name("survival").is_ok());
        assert!(validate_name("modded-1.2_x").is_ok());
        assert!(validate_name("").is_err());
        assert!(validate_name("..").is_err());
        assert!(validate_name("a/b").is_err());
        assert!(validate_name("spaces here").is_err());
    }

    #[test]
    fn create_list_load_save_remove_roundtrip() {
        let base = tmp_dir("roundtrip");
        let data_dir = base.join("data");
        let game = make_game_dir(&base);

        let inst = create_from_game_dir(&data_dir, "survival", &game, None, false).unwrap();
        assert_eq!(inst.name, "survival");
        assert_eq!(inst.manifest_version, "1.26.20.4");
        assert_eq!(inst.version_code, 982602004);
        assert_eq!(inst.package, "com.mojang.minecraftpe");
        assert_eq!(inst.abi, crate::versions::host_abi());
        assert_eq!(
            PathBuf::from(&inst.game_dir),
            fs::canonicalize(&game).unwrap()
        );
        assert_eq!(
            data_dir_for(&data_dir, &inst),
            data_dir.join("instances/survival/data")
        );
        assert_eq!(
            cache_dir_for(&data_dir, &inst),
            data_dir.join("instances/survival/cache")
        );
        assert!(data_dir.join("instances/survival/data").is_dir());
        assert!(data_dir.join("instances/survival/cache").is_dir());

        // Duplicate without force fails; with force updates.
        assert!(create_from_game_dir(&data_dir, "survival", &game, None, false).is_err());
        let mut updated = create_from_game_dir(
            &data_dir,
            "survival",
            &game,
            Some("custom-ver"),
            true,
        )
        .unwrap();
        assert_eq!(updated.version, "custom-ver");
        assert_eq!(updated.created_at, inst.created_at);

        touch_last_played(&data_dir, &mut updated).unwrap();
        let loaded = load(&data_dir, "survival").unwrap();
        assert_eq!(loaded.version, "custom-ver");
        assert!(loaded.last_played.is_some());

        // Custom relative data dir resolves under the instance directory.
        let mut custom = loaded.clone();
        custom.data_dir = Some("profile-data".into());
        save(&data_dir, &custom).unwrap();
        let loaded = load(&data_dir, "survival").unwrap();
        assert_eq!(
            data_dir_for(&data_dir, &loaded),
            data_dir.join("instances/survival/profile-data")
        );

        let loaded_list = list(&data_dir);
        assert_eq!(loaded_list.len(), 1);
        assert_eq!(loaded_list[0].name, "survival");

        let removed = remove(&data_dir, "survival").unwrap();
        assert!(removed.ends_with("survival"));
        assert!(!exists(&data_dir, "survival"));
        assert!(list(&data_dir).is_empty());
        // Shared extracted game dir must survive instance removal.
        assert!(game.is_dir());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn create_rejects_missing_game_dir() {
        let base = tmp_dir("missing");
        let data_dir = base.join("data");
        assert!(create_from_game_dir(
            &data_dir,
            "bad",
            &base.join("nope"),
            None,
            false
        )
        .is_err());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn list_skips_non_instances_and_broken_json() {
        let base = tmp_dir("broken");
        let data_dir = base.join("data");
        fs::create_dir_all(data_dir.join("instances/not-an-instance")).unwrap();
        fs::create_dir_all(data_dir.join("instances/broken")).unwrap();
        fs::write(data_dir.join("instances/broken/instance.json"), b"{not json").unwrap();
        assert!(list(&data_dir).is_empty());

        let game = make_game_dir(&base);
        create_from_game_dir(&data_dir, "playable", &game, None, false).unwrap();
        let loaded = list(&data_dir);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].name, "playable");
        let _ = fs::remove_dir_all(&base);
    }
}
