//! Launcher management subcommands:
//! `import`, `versions`, `download`, `instances`/`list`, `instance`, `update-check`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::instances;
use crate::versions;

const DATA_DIR_HELP: &str = "--data-dir <dir>     Launcher data dir (default: XDG ~/.local/share/mcpelauncher)";

const VALUE_FLAGS: &[&str] = &[
    "--data-dir",
    "-dd",
    "--cache-dir",
    "-dc",
    "--arch",
    "--pages",
    "--instance",
    "-i",
    "--name",
    "--from",
    "--game-dir",
    "--version",
    "--extracted-dir",
    "--apk-dir",
    "--runtime-dir",
];

pub fn is_subcommand(arg: &str) -> bool {
    matches!(
        arg,
        "import" | "versions" | "download" | "instances" | "list" | "instance" | "update-check" | "help"
    )
}

pub fn print_commands() {
    println!();
    println!("Commands:");
    println!("  import <apk>... [--name <dir>] [--instance <name>] [--force]");
    println!("      Parse AndroidManifest, extract APK(s) into the extracted versions dir");
    println!("  versions [--refresh] [--pages <n>] [--json]");
    println!("      List available Minecraft Bedrock versions from the version catalog");
    println!("  download <version|latest> [--arch <abi>] [--instance <name>] [--force] [--refresh]");
    println!("      Download an APK, extract it, and optionally create/update an instance");
    println!("  instances | list [--json]");
    println!("      List instances and installed extracted versions");
    println!("  instance create <name> --from <dir|version> [--version <label>] [--force]");
    println!("  instance remove <name>");
    println!("  instance show <name> [--json]");
    println!("      Manage instances (per-instance data/cache dirs sharing extracted games)");
    println!("  update-check [--refresh] [--json]");
    println!("      Check whether the latest catalog version is installed");
    println!();
    println!("Common subcommand options: {DATA_DIR_HELP}");
    println!("  --arch <abi>         Runtime ABI (default: host ABI, e.g. x86_64, arm64-v8a)");
    println!("  --extracted-dir <d>  Extracted versions dir (default: ~/.local/MinecraftLauncher/extracted)");
    println!("  --apk-dir <d>        APK cache dir (default: ~/.local/MinecraftLauncher/apks)");
    println!("  Env overrides: MCPELAUNCHER_EXTRACTED_DIR, MCPELAUNCHER_APK_DIR");
}

struct SubArgs {
    positional: Vec<String>,
    flags: HashSet<String>,
    values: HashMap<String, String>,
}

impl SubArgs {
    fn flag(&self, name: &str) -> bool {
        self.flags.contains(name)
    }
    fn value(&self, name: &str) -> Option<&str> {
        self.values.get(name).map(|s| s.as_str())
    }
}

fn normalize_flag(flag: &str) -> String {
    match flag {
        "-dd" => "--data-dir".to_string(),
        "-dc" => "--cache-dir".to_string(),
        "-i" => "--instance".to_string(),
        "-f" => "--force".to_string(),
        other => other.to_string(),
    }
}

fn parse_sub(args: &[String]) -> Result<SubArgs, String> {
    let mut out = SubArgs {
        positional: Vec::new(),
        flags: HashSet::new(),
        values: HashMap::new(),
    };
    let mut i = 0;
    while i < args.len() {
        let raw = &args[i];
        if raw == "-h" || raw == "--help" {
            out.flags.insert("--help".to_string());
            i += 1;
            continue;
        }
        if let Some(rest) = raw.strip_prefix("--") {
            let (name, inline_val) = match rest.split_once('=') {
                Some((k, v)) => (format!("--{k}"), Some(v.to_string())),
                None => (raw.clone(), None),
            };
            let name = normalize_flag(&name);
            if VALUE_FLAGS.contains(&name.as_str()) {
                let val = if let Some(v) = inline_val {
                    v
                } else {
                    let Some(v) = args.get(i + 1) else {
                        return Err(format!("{name} requires a value"));
                    };
                    i += 1;
                    v.clone()
                };
                out.values.insert(name, val);
            } else {
                out.flags.insert(name);
            }
        } else if let Some(short) = raw.strip_prefix('-') {
            if short.is_empty() {
                out.positional.push(raw.clone());
            } else if raw == "-dd" || raw == "-dc" || raw == "-i" || raw == "-f" {
                let name = normalize_flag(raw);
                if VALUE_FLAGS.contains(&name.as_str()) {
                    let Some(v) = args.get(i + 1) else {
                        return Err(format!("{raw} requires a value"));
                    };
                    i += 1;
                    out.values.insert(name, v.clone());
                } else {
                    out.flags.insert(name);
                }
            } else {
                return Err(format!("unknown option '{raw}' (try --help)"));
            }
        } else {
            out.positional.push(raw.clone());
        }
        i += 1;
    }
    Ok(out)
}

fn data_dir(sub: &SubArgs) -> PathBuf {
    match sub.value("--data-dir") {
        Some(d) if !d.is_empty() => PathBuf::from(d),
        _ => PathBuf::from(crate::path_helper::get_primary_data_directory()),
    }
}

fn extracted_root(sub: &SubArgs) -> PathBuf {
    match sub.value("--extracted-dir") {
        Some(d) if !d.is_empty() => PathBuf::from(d),
        _ => versions::default_extracted_root(),
    }
}

fn apk_dir(sub: &SubArgs) -> PathBuf {
    match sub.value("--apk-dir") {
        Some(d) if !d.is_empty() => PathBuf::from(d),
        _ => versions::default_apk_dir(),
    }
}

fn arch(sub: &SubArgs) -> String {
    sub.value("--arch")
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| versions::host_abi().to_string())
}

fn pages(sub: &SubArgs) -> Result<usize, String> {
    match sub.value("--pages") {
        Some(v) => v
            .parse::<usize>()
            .map_err(|_| format!("invalid --pages '{v}'")),
        None => Ok(versions::DEFAULT_MAX_CATALOG_PAGES),
    }
}

fn db_path(data_dir: &Path) -> PathBuf {
    data_dir.join("versions.json")
}

fn print_help() {
    println!("MinecraftRust launcher commands");
    print_commands();
}

fn cmd_versions(args: &[String]) -> Result<i32, String> {
    let sub = parse_sub(args)?;
    if sub.flag("--help") {
        println!("Usage: client versions [--refresh] [--pages <n>] [--json]");
        return Ok(0);
    }
    let data_dir = data_dir(&sub);
    let db_file = db_path(&data_dir);
    let max_pages = pages(&sub)?;
    let client = versions::http_client()?;
    let (db, fetched) = versions::load_or_refresh_db(
        &client,
        &db_file,
        max_pages,
        sub.flag("--refresh"),
    )?;
    if sub.flag("--json") {
        let value = serde_json::json!({
            "updated_at": db.updated_at,
            "fetched": fetched,
            "releases": db.releases,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&value).map_err(|e| e.to_string())?
        );
        return Ok(0);
    }
    println!(
        "Available versions ({} from catalog, {})",
        db.releases.len(),
        if fetched { "just refreshed" } else { "cached" }
    );
    if !db.updated_at.is_empty() {
        println!("Catalog updated: {}", db.updated_at);
    }
    println!("{:<14} {:<10} {:<14} {:<10} {}", "VERSION", "TYPE", "ARCH", "SIZE", "RESOLVED");
    for rel in &db.releases {
        let resolved = if rel.is_resolved() { "yes" } else { "" };
        println!(
            "{:<14} {:<10} {:<14} {:<10} {}",
            rel.version,
            rel.release_type,
            if rel.arch.is_empty() { "-" } else { rel.arch.as_str() },
            versions::format_size(rel.size),
            resolved
        );
    }
    Ok(0)
}

fn cmd_download(args: &[String]) -> Result<i32, String> {
    let sub = parse_sub(args)?;
    if sub.flag("--help") {
        println!(
            "Usage: client download <version|latest> [--arch <abi>] [--instance <name>] [--force] [--refresh] [--data-dir <dir>] [--extracted-dir <dir>] [--apk-dir <dir>]"
        );
        return Ok(0);
    }
    let version = sub
        .positional
        .first()
        .cloned()
        .unwrap_or_else(|| "latest".to_string());
    let arch = arch(&sub);
    let data_dir = data_dir(&sub);
    let db_file = db_path(&data_dir);
    let max_pages = pages(&sub)?;
    let client = versions::http_client()?;
    let force = sub.flag("--force");

    let (mut db, fetched) = versions::load_or_refresh_db(
        &client,
        &db_file,
        max_pages,
        sub.flag("--refresh"),
    )?;
    if version != "latest" && db.find(&version).is_none() && !fetched {
        // Maybe the local cache predates this version: force a catalog refresh.
        let (fresh_db, _) = versions::load_or_refresh_db(&client, &db_file, max_pages, true)?;
        db = fresh_db;
    }
    println!(
        "Resolving {} for {}...",
        if version == "latest" {
            db.latest()
                .map(|r| r.version.as_str())
                .unwrap_or("latest")
        } else {
            version.as_str()
        },
        arch
    );
    let installed = versions::download_and_install(
        &client,
        &mut db,
        &db_file,
        &version,
        &arch,
        &apk_dir(&sub),
        &extracted_root(&sub),
        force,
    )?;
    // Persist any lazily-resolved release info.
    let _ = db.save(&db_file);
    println!(
        "Installed {} ({}) -> {}",
        installed.release.version,
        installed.manifest.version_name,
        installed.dir.display()
    );
    if let Some(name) = sub.value("--instance") {
        instances::validate_name(name)?;
        let inst_force = instances::exists(&data_dir, name) || force;
        let inst = instances::create_from_game_dir(
            &data_dir,
            name,
            &installed.dir,
            Some(&installed.release.version),
            inst_force,
        )?;
        println!(
            "Instance '{}' ready (version {}), data: {}, cache: {}",
            inst.name,
            inst.version,
            instances::data_dir_for(&data_dir, &inst).display(),
            instances::cache_dir_for(&data_dir, &inst).display()
        );
        println!("Launch with: client -i {}", inst.name);
    }
    Ok(0)
}

fn cmd_import(args: &[String]) -> Result<i32, String> {
    let sub = parse_sub(args)?;
    if sub.flag("--help") {
        println!(
            "Usage: client import <apk>... [--name <dir>] [--instance <name>] [--force] [--data-dir <dir>] [--extracted-dir <dir>]"
        );
        println!("  --name <dir>  Extracted directory name (default: manifest versionName)");
        println!("  Multiple APKs (base + split configs) are extracted into the same directory.");
        return Ok(0);
    }
    if sub.positional.is_empty() {
        return Err("import requires at least one APK path".to_string());
    }
    let apks: Vec<PathBuf> = sub.positional.iter().map(PathBuf::from).collect();
    for apk in &apks {
        if !apk.is_file() {
            return Err(format!("APK not found: {}", apk.display()));
        }
    }
    let extracted = extracted_root(&sub);
    let force = sub.flag("--force");
    let imported = versions::import_apks(&apks, &extracted, sub.value("--name"), force)?;
    println!(
        "Imported {} ({}, version code {}, package {}) -> {}",
        imported.version,
        imported.manifest.version_name,
        imported.manifest.version_code,
        imported.manifest.package,
        imported.dir.display()
    );
    let data_dir = data_dir(&sub);
    if let Some(name) = sub.value("--instance") {
        instances::validate_name(name)?;
        let inst_force = instances::exists(&data_dir, name) || force;
        let inst = instances::create_from_game_dir(
            &data_dir,
            name,
            &imported.dir,
            None,
            inst_force,
        )?;
        println!(
            "Instance '{}' ready (version {}), data: {}, cache: {}",
            inst.name,
            inst.version,
            instances::data_dir_for(&data_dir, &inst).display(),
            instances::cache_dir_for(&data_dir, &inst).display()
        );
        println!("Launch with: client -i {}", inst.name);
    } else {
        println!("Launch with: client -dg {}", imported.dir.display());
    }
    Ok(0)
}

fn cmd_instances(args: &[String]) -> Result<i32, String> {
    let sub = parse_sub(args)?;
    if sub.flag("--help") {
        println!("Usage: client instances [--json] [--data-dir <dir>] [--extracted-dir <dir>]");
        return Ok(0);
    }
    let data_dir = data_dir(&sub);
    let extracted = extracted_root(&sub);
    let list = instances::list(&data_dir);
    let installed = versions::scan_installed(&extracted);
    if sub.flag("--json") {
        let inst_json: Vec<_> = list
            .iter()
            .map(|inst| {
                serde_json::json!({
                    "name": inst.name,
                    "version": inst.version,
                    "manifest_version": inst.manifest_version,
                    "version_code": inst.version_code,
                    "package": inst.package,
                    "abi": inst.abi,
                    "game_dir": inst.game_dir,
                    "data_dir": instances::data_dir_for(&data_dir, inst).to_string_lossy(),
                    "cache_dir": instances::cache_dir_for(&data_dir, inst).to_string_lossy(),
                    "runtime_dir": inst.runtime_dir,
                    "created_at": inst.created_at,
                    "last_played": inst.last_played,
                })
            })
            .collect();
        let installed_json: Vec<_> = installed
            .iter()
            .map(|iv| {
                serde_json::json!({
                    "name": iv.name,
                    "dir": iv.dir.to_string_lossy(),
                    "manifest_version": iv.manifest.as_ref().map(|m| m.version_name.clone()),
                    "version_code": iv.manifest.as_ref().map(|m| m.version_code),
                })
            })
            .collect();
        let value = serde_json::json!({
            "data_dir": data_dir.to_string_lossy(),
            "instances_root": instances::instances_root(&data_dir).to_string_lossy(),
            "instances": inst_json,
            "extracted_root": extracted.to_string_lossy(),
            "installed": installed_json,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&value).map_err(|e| e.to_string())?
        );
        return Ok(0);
    }
    println!("Instances ({}):", instances::instances_root(&data_dir).display());
    if list.is_empty() {
        println!("  (none - create one with `client instance create <name> --from <dir|version>`)");
    } else {
        println!(
            "  {:<16} {:<14} {:<14} {:<12} {}",
            "NAME", "VERSION", "MANIFEST", "ABI", "GAME DIR"
        );
        for inst in &list {
            let manifest = if inst.manifest_version.is_empty() {
                "-"
            } else {
                inst.manifest_version.as_str()
            };
            println!(
                "  {:<16} {:<14} {:<14} {:<12} {}",
                inst.name, inst.version, manifest, inst.abi, inst.game_dir
            );
        }
    }
    println!();
    println!("Installed versions ({}):", extracted.display());
    if installed.is_empty() {
        println!("  (none - import an APK or `client download latest`)");
    } else {
        println!("  {:<16} {:<14} {:<12} {}", "DIR", "MANIFEST", "ABI", "PATH");
        for iv in &installed {
            let manifest = iv
                .manifest
                .as_ref()
                .map(|m| m.version_name.as_str())
                .unwrap_or("-");
            let abi = versions::detect_game_abi(&iv.dir).unwrap_or_else(|| "-".to_string());
            println!(
                "  {:<16} {:<14} {:<12} {}",
                iv.name,
                manifest,
                abi,
                iv.dir.display()
            );
        }
    }
    Ok(0)
}

fn resolve_source(sub: &SubArgs, extracted: &Path) -> Result<PathBuf, String> {
    let source = sub
        .value("--from")
        .or_else(|| sub.value("--game-dir"))
        .ok_or_else(|| "missing --from <dir|version> (or --game-dir <dir>)".to_string())?;
    let direct = PathBuf::from(source);
    if direct.is_dir() {
        return Ok(direct);
    }
    let under_extracted = extracted.join(source);
    if under_extracted.is_dir() {
        return Ok(under_extracted);
    }
    // Also allow the default extracted root when a custom one was passed.
    let default_under = versions::default_extracted_root().join(source);
    if default_under.is_dir() {
        return Ok(default_under);
    }
    Err(format!(
        "'{source}' is neither a directory nor an installed version under {} / {}",
        extracted.display(),
        versions::default_extracted_root().display()
    ))
}

fn cmd_instance(args: &[String]) -> Result<i32, String> {
    let Some(action) = args.first() else {
        return Err("usage: client instance <create|remove|show> ...".to_string());
    };
    if action == "-h" || action == "--help" || action == "help" {
        println!("Usage: client instance <action> ...");
        println!("  create <name> --from <dir|version> [--version <label>] [--runtime-dir <dir>] [--force]");
        println!("  show <name> [--json]");
        println!("  remove <name>");
        println!("Common options: --data-dir <dir>, --extracted-dir <dir>");
        return Ok(0);
    }
    let rest = &args[1..];
    match action.as_str() {
        "create" | "add" => {
            let sub = parse_sub(rest)?;
            if sub.flag("--help") {
                println!(
                    "Usage: client instance create <name> --from <dir|version> [--version <label>] [--runtime-dir <dir>] [--force] [--data-dir <dir>] [--extracted-dir <dir>]"
                );
                return Ok(0);
            }
            if sub.positional.is_empty() {
                return Err("instance create requires a name".to_string());
            }
            let name = &sub.positional[0];
            let data_dir = data_dir(&sub);
            let source = resolve_source(&sub, &extracted_root(&sub))?;
            let inst = instances::create_from_game_dir(
                &data_dir,
                name,
                &source,
                sub.value("--version"),
                sub.flag("--force"),
            )?;
            let mut inst = inst;
            if let Some(rt) = sub.value("--runtime-dir") {
                inst.runtime_dir = Some(rt.to_string());
                instances::save(&data_dir, &inst)?;
            }
            println!(
                "Created instance '{}' (version {}, manifest {}, abi {})",
                inst.name, inst.version, inst.manifest_version, inst.abi
            );
            println!("  game dir:  {}", inst.game_dir);
            println!(
                "  data dir:  {}",
                instances::data_dir_for(&data_dir, &inst).display()
            );
            println!(
                "  cache dir: {}",
                instances::cache_dir_for(&data_dir, &inst).display()
            );
            if let Some(rt) = &inst.runtime_dir {
                println!("  runtime:   {rt}");
            }
            println!("Launch with: client -i {}", inst.name);
            Ok(0)
        }
        "remove" | "rm" | "delete" => {
            let sub = parse_sub(rest)?;
            let Some(name) = sub.positional.first() else {
                return Err("instance remove requires a name".to_string());
            };
            let data_dir = data_dir(&sub);
            let removed = instances::remove(&data_dir, name)?;
            println!("Removed instance '{}' ({})", name, removed.display());
            println!("Shared extracted game files were left untouched.");
            Ok(0)
        }
        "show" | "info" => {
            let sub = parse_sub(rest)?;
            let Some(name) = sub.positional.first() else {
                return Err("instance show requires a name".to_string());
            };
            let data_dir = data_dir(&sub);
            let inst = instances::load(&data_dir, name)?;
            let game_dir = instances::resolve_game_dir(&inst, None);
            let data_path = instances::data_dir_for(&data_dir, &inst);
            let cache_path = instances::cache_dir_for(&data_dir, &inst);
            if sub.flag("--json") {
                let value = serde_json::json!({
                    "name": inst.name,
                    "version": inst.version,
                    "manifest_version": inst.manifest_version,
                    "version_code": inst.version_code,
                    "package": inst.package,
                    "abi": inst.abi,
                    "game_dir": game_dir.to_string_lossy(),
                    "game_dir_exists": game_dir.is_dir(),
                    "data_dir": data_path.to_string_lossy(),
                    "cache_dir": cache_path.to_string_lossy(),
                    "runtime_dir": inst.runtime_dir,
                    "created_at": inst.created_at,
                    "last_played": inst.last_played,
                });
                println!(
                    "{}",
                    serde_json::to_string_pretty(&value).map_err(|e| e.to_string())?
                );
            } else {
                println!("Instance: {}", inst.name);
                println!("  version:      {} ({})", inst.version, inst.manifest_version);
                println!("  version code: {}", inst.version_code);
                println!("  package:      {}", inst.package);
                println!("  abi:          {}", inst.abi);
                println!(
                    "  game dir:     {} ({})",
                    game_dir.display(),
                    if game_dir.is_dir() { "exists" } else { "missing" }
                );
                println!("  data dir:     {}", data_path.display());
                println!("  cache dir:    {}", cache_path.display());
                if let Some(rt) = &inst.runtime_dir {
                    println!("  runtime dir:  {rt}");
                }
                println!("  created:      {}", inst.created_at);
                println!(
                    "  last played:  {}",
                    inst.last_played.as_deref().unwrap_or("-")
                );
            }
            Ok(0)
        }
        other => Err(format!(
            "unknown instance action '{other}' (expected create, remove, show)"
        )),
    }
}

fn cmd_update_check(args: &[String]) -> Result<i32, String> {
    let sub = parse_sub(args)?;
    if sub.flag("--help") {
        println!("Usage: client update-check [--refresh] [--pages <n>] [--json] [--data-dir <dir>] [--extracted-dir <dir>]");
        return Ok(0);
    }
    let data_dir = data_dir(&sub);
    let db_file = db_path(&data_dir);
    let extracted = extracted_root(&sub);
    let client = versions::http_client()?;
    let (db, fetched) = versions::load_or_refresh_db(
        &client,
        &db_file,
        pages(&sub)?,
        sub.flag("--refresh"),
    )?;
    let status = versions::check_update(&db, &extracted);
    let up_to_date = status.latest_installed;
    if sub.flag("--json") {
        let value = serde_json::json!({
            "fetched": fetched,
            "latest": status.latest.as_ref().map(|r| serde_json::json!({
                "version": r.version,
                "type": r.release_type,
                "size": r.size,
            })),
            "installed": status.installed_names,
            "up_to_date": up_to_date,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&value).map_err(|e| e.to_string())?
        );
    } else {
        match &status.latest {
            Some(latest) => {
                println!("Latest version: {} ({})", latest.version, latest.release_type);
                if status.installed_names.is_empty() {
                    println!("No extracted versions installed.");
                } else {
                    println!("Installed: {}", status.installed_names.join(", "));
                }
                if up_to_date {
                    println!("Status: up to date");
                } else {
                    println!(
                        "Status: update available - run `client download {}`",
                        latest.version
                    );
                }
            }
            None => println!("No version information available."),
        }
    }
    Ok(0)
}

/// Run a management subcommand (`args[0]` is the command name). Returns the
/// process exit code.
pub fn run(args: &[String]) -> i32 {
    let Some(cmd) = args.first() else {
        print_help();
        return 1;
    };
    let rest = &args[1..];
    let result = match cmd.as_str() {
        "versions" => cmd_versions(rest),
        "download" => cmd_download(rest),
        "import" => cmd_import(rest),
        "instances" | "list" => cmd_instances(rest),
        "instance" => cmd_instance(rest),
        "update-check" => cmd_update_check(rest),
        "help" => {
            print_help();
            Ok(0)
        }
        other => Err(format!("unknown command '{other}'")),
    };
    match result {
        Ok(code) => code,
        Err(e) => {
            eprintln!("Error: {e}");
            1
        }
    }
}
