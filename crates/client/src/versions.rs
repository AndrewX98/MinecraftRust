//! Version database, mcpelife.com catalog scraping, APK download/import and
//! extraction, plus AndroidManifest version detection.
//!
//! The version database lives at `<data dir>/versions.json` (same JSON shape
//! as MinecraftInstaller's cache: `{version, type, file_name, download_url,
//! sha256, size}`, with optional `slug`/`arch` fields). The catalog refresh is
//! cheap (a handful of HTML pages); per-version file URLs are resolved lazily
//! when downloading.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::{Duration, SystemTime};

use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const CATALOG_BASE: &str = "https://mcpelife.com/download/";
pub const SITE_BASE: &str = "https://mcpelife.com/";
pub const DEFAULT_MAX_CATALOG_PAGES: usize = 3;
pub const DB_FRESH_SECONDS: u64 = 24 * 60 * 60;

// ---------------------------------------------------------------------------
// AndroidManifest version detection
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApkManifest {
    pub version_name: String,
    pub version_code: i32,
    pub package: String,
    pub split: String,
}

impl From<apkinfo::ApkInfo> for ApkManifest {
    fn from(info: apkinfo::ApkInfo) -> Self {
        ApkManifest {
            version_name: info.version_name,
            version_code: info.version_code,
            package: info.package,
            split: info.split,
        }
    }
}

/// Parse a binary AndroidManifest.xml buffer.
pub fn parse_manifest_bytes(bytes: &[u8]) -> Result<ApkManifest, String> {
    let file = axml_parser::AXMLFile::new(bytes).map_err(|e| format!("bad AXML: {e}"))?;
    let mut parser = file.parser();
    Ok(apkinfo::ApkInfo::from_xml(&mut parser).into())
}

/// Read `<dir>/AndroidManifest.xml` of an extracted game directory.
pub fn read_manifest_from_dir(dir: &Path) -> Result<ApkManifest, String> {
    let path = dir.join("AndroidManifest.xml");
    let bytes = fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    parse_manifest_bytes(&bytes)
}

/// Read `AndroidManifest.xml` straight from an APK zip.
pub fn read_manifest_from_apk(apk_path: &Path) -> Result<ApkManifest, String> {
    let file = File::open(apk_path).map_err(|e| format!("{}: {e}", apk_path.display()))?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|e| format!("{}: not a zip: {e}", apk_path.display()))?;
    let mut entry = archive
        .by_name("AndroidManifest.xml")
        .map_err(|e| format!("{}: missing AndroidManifest.xml: {e}", apk_path.display()))?;
    let mut bytes = Vec::new();
    entry
        .read_to_end(&mut bytes)
        .map_err(|e| format!("read AndroidManifest.xml: {e}"))?;
    parse_manifest_bytes(&bytes)
}

/// Best-effort manifest read for an extracted game directory (None if absent
/// or unparsable).
pub fn detect_installed_version(dir: &Path) -> Option<ApkManifest> {
    if !dir.is_dir() {
        return None;
    }
    read_manifest_from_dir(dir).ok()
}

/// True when `dir` looks like an extracted Minecraft Bedrock install.
pub fn is_extracted_game_dir(dir: &Path) -> bool {
    dir.is_dir()
        && (dir.join("AndroidManifest.xml").exists()
            || dir.join("lib").join(abi_dir()).join("libminecraftpe.so").exists())
}

pub fn sanitize_dir_name(name: &str) -> String {
    let cleaned: String = name
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let cleaned = cleaned.trim_matches('.').to_string();
    if cleaned.is_empty() {
        "unknown".to_string()
    } else {
        cleaned
    }
}

// ---------------------------------------------------------------------------
// Default paths
// ---------------------------------------------------------------------------

pub fn host_abi() -> &'static str {
    if cfg!(target_arch = "x86_64") {
        "x86_64"
    } else if cfg!(target_arch = "x86") {
        "x86"
    } else if cfg!(target_arch = "aarch64") {
        "arm64-v8a"
    } else if cfg!(target_arch = "arm") {
        "armeabi-v7a"
    } else {
        "unsupported"
    }
}

fn abi_dir() -> &'static str {
    host_abi()
}

fn home_dir() -> PathBuf {
    std::env::var("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/tmp"))
}

/// Root containing extracted game versions. Reuses the existing
/// `~/.local/MinecraftLauncher/extracted` layout by default; override with
/// `MCPELAUNCHER_EXTRACTED_DIR`.
pub fn default_extracted_root() -> PathBuf {
    if let Ok(p) = std::env::var("MCPELAUNCHER_EXTRACTED_DIR") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    home_dir().join(".local").join("MinecraftLauncher").join("extracted")
}

/// Cache directory for downloaded APKs. Reuses
/// `~/.local/MinecraftLauncher/apks`; override with `MCPELAUNCHER_APK_DIR`.
pub fn default_apk_dir() -> PathBuf {
    if let Ok(p) = std::env::var("MCPELAUNCHER_APK_DIR") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    home_dir().join(".local").join("MinecraftLauncher").join("apks")
}

pub fn now_iso8601() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

// ---------------------------------------------------------------------------
// Version database
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Release {
    pub version: String,
    #[serde(rename = "type", default)]
    pub release_type: String,
    #[serde(default)]
    pub file_name: String,
    #[serde(default)]
    pub download_url: String,
    #[serde(default)]
    pub sha256: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub slug: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub arch: String,
}

impl Release {
    pub fn is_resolved(&self) -> bool {
        !self.download_url.is_empty()
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct VersionDb {
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub releases: Vec<Release>,
    #[serde(default)]
    pub skipped: BTreeMap<String, String>,
}

impl VersionDb {
    pub fn load(path: &Path) -> VersionDb {
        match fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
                log::warn!("versions: ignoring unreadable {}: {e}", path.display());
                VersionDb::default()
            }),
            Err(_) => VersionDb::default(),
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("create {}: {e}", parent.display()))?;
        }
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, json).map_err(|e| format!("write {}: {e}", tmp.display()))?;
        fs::rename(&tmp, path).map_err(|e| format!("rename {}: {e}", path.display()))
    }

    pub fn find(&self, version: &str) -> Option<&Release> {
        self.releases.iter().find(|r| r.version == version)
    }

    pub fn find_mut(&mut self, version: &str) -> Option<&mut Release> {
        self.releases.iter_mut().find(|r| r.version == version)
    }

    pub fn latest(&self) -> Option<&Release> {
        self.releases.first()
    }

    pub fn upsert(&mut self, release: Release) {
        if let Some(existing) = self.find_mut(&release.version) {
            *existing = release;
        } else {
            self.releases.push(release);
        }
    }

    pub fn newest_installed(&self, installed: &[String]) -> Option<String> {
        for release in &self.releases {
            if installed.iter().any(|v| v == &release.version) {
                return Some(release.version.clone());
            }
        }
        None
    }
}

/// True if the cached db file exists and is younger than `max_age_secs`.
pub fn db_is_fresh(path: &Path, max_age_secs: u64) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    let Ok(modified) = meta.modified() else {
        return false;
    };
    match SystemTime::now().duration_since(modified) {
        Ok(age) => age.as_secs() < max_age_secs,
        Err(_) => false,
    }
}

// ---------------------------------------------------------------------------
// Catalog parsing (mcpelife.com/download/)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogEntry {
    pub slug: String,
    pub version: String,
    #[serde(rename = "type")]
    pub release_type: String,
}

fn html_unescape(s: &str) -> String {
    let mut out = s.to_string();
    for (from, to) in [
        ("&quot;", "\""),
        ("&#039;", "'"),
        ("&#39;", "'"),
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&amp;", "&"),
    ] {
        out = out.replace(from, to);
    }
    out
}

/// Derive a version key from a post slug (`minecraft-pe-26-71` -> `26.71`).
pub fn version_from_slug(slug: &str) -> Option<String> {
    let rest = slug
        .strip_prefix("minecraft-pe-")
        .or_else(|| slug.strip_prefix("minecraft-"))?;
    if rest.is_empty()
        || !rest
            .chars()
            .all(|c| c.is_ascii_digit() || c == '-' || c == '.')
    {
        return None;
    }
    Some(rest.replace('-', "."))
}

/// Derive a version key from a post title (`Minecraft 26.71` -> `26.71`).
pub fn version_from_title(title: &str) -> Option<String> {
    static VER_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\d{1,3}\.\d{1,3}(?:\.\d{1,4}){0,2}").unwrap());
    let title = title.trim();
    if let Some(found) = VER_RE.find(title) {
        return Some(found.as_str().to_string());
    }
    title
        .strip_prefix("Minecraft")
        .map(|s| s.trim().trim_start_matches('-').trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Parse one catalog page of `article.newmc-history-item` cards.
pub fn parse_catalog_page(html: &str) -> Vec<CatalogEntry> {
    static ITEM_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?s)<article class="newmc-history-item">(.*?)</article>"#).unwrap());
    static LINK_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"href="https://mcpelife\.com/([^"/?#]+)/""#).unwrap());
    static TITLE_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?s)<h3[^>]*>(.*?)</h3>"#).unwrap());
    static BADGE_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"newmc-build-badge[^>]*>\s*([A-Za-z]+)\s*<"#).unwrap());

    let mut out = Vec::new();
    for item in ITEM_RE.captures_iter(html) {
        let block = &item[1];
        let Some(slug) = LINK_RE.captures(block).map(|m| m[1].to_string()) else {
            continue;
        };
        let version = version_from_slug(&slug)
            .or_else(|| {
                TITLE_RE
                    .captures(block)
                    .and_then(|m| version_from_title(&html_unescape(&m[1])))
            })
            .unwrap_or_default();
        if version.is_empty() {
            continue;
        }
        let release_type = BADGE_RE
            .captures(block)
            .map(|m| match m[1].to_ascii_lowercase().as_str() {
                "beta" => "Beta",
                "snapshot" => "Snapshot",
                _ => "Release",
            })
            .unwrap_or("Release")
            .to_string();
        out.push(CatalogEntry {
            slug,
            version,
            release_type,
        });
    }
    out
}

/// Highest page number referenced from the catalog page (at least `current`).
pub fn discover_catalog_pages(html: &str, current: usize) -> usize {
    static PAGE_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"mcpelife\.com/download/page/(\d+)/").unwrap());
    let mut max_page = current.max(1);
    for cap in PAGE_RE.captures_iter(html) {
        if let Ok(n) = cap[1].parse::<usize>() {
            max_page = max_page.max(n);
        }
    }
    max_page
}

pub fn catalog_page_url(page: usize) -> String {
    if page <= 1 {
        CATALOG_BASE.to_string()
    } else {
        format!("{CATALOG_BASE}page/{page}/")
    }
}

// ---------------------------------------------------------------------------
// Release page parsing/selection
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileEntry {
    pub index: String,
    pub label: String,
    pub abis: String,
    pub block: String,
}

pub fn parse_file_entries(html: &str) -> Vec<FileEntry> {
    static ID_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"id="newmc-file-(\d+)""#).unwrap());
    static LABEL_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"aria-label="Download ([^"]*)""#).unwrap());
    static ABIS_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"data-newmc-file-platform="([^"]*)""#).unwrap());

    let starts: Vec<(usize, String)> = ID_RE
        .captures_iter(html)
        .map(|c| {
            let m = c.get(0).unwrap();
            (m.start(), c[1].to_string())
        })
        .collect();

    let mut entries = Vec::new();
    for (i, (start, index)) in starts.iter().enumerate() {
        let end = starts.get(i + 1).map(|(s, _)| *s).unwrap_or(html.len());
        let block = &html[*start..end];
        let label = LABEL_RE
            .captures(block)
            .map(|m| html_unescape(&m[1]))
            .unwrap_or_default();
        let abis = ABIS_RE
            .captures(block)
            .map(|m| html_unescape(&m[1]))
            .unwrap_or_default();
        entries.push(FileEntry {
            index: index.clone(),
            label,
            abis,
            block: block.to_string(),
        });
    }
    entries
}

fn arch_matches(haystack_lower: &str, arch: &str) -> bool {
    let arch = arch.to_ascii_lowercase();
    match arch.as_str() {
        "x86_64" | "x86-64" | "x64" => {
            haystack_lower.contains("x86_64") || haystack_lower.contains("x86-64")
        }
        "x86" => haystack_lower.contains("x86"),
        "arm64-v8a" | "arm64" | "aarch64" => {
            haystack_lower.contains("arm64-v8a")
                || haystack_lower.contains("arm64")
                || haystack_lower.contains("aarch64")
        }
        "armeabi-v7a" | "armeabi" | "arm" => {
            haystack_lower.contains("armeabi-v7a") || haystack_lower.contains("armeabi")
        }
        other => haystack_lower.contains(other),
    }
}

/// Pick the best file entry for the requested ABI, preferring normal builds
/// over "Without music" / "Clone" variants.
pub fn pick_file_entry<'a>(entries: &'a [FileEntry], arch: &str) -> Option<&'a FileEntry> {
    let mut best: Option<(&FileEntry, i32)> = None;
    for entry in entries {
        let label = entry.label.to_ascii_lowercase();
        let abis = entry.abis.to_ascii_lowercase();
        let in_label = arch_matches(&label, arch);
        let in_abis = arch_matches(&abis, arch);
        if !in_label && !in_abis {
            continue;
        }
        let mut score = if in_label { 100 } else { 50 };
        if in_abis {
            score += 20;
        }
        if label.contains("without music") {
            score -= 25;
        }
        if label.contains("clone") {
            score -= 15;
        }
        if score > best.map(|(_, s)| s).unwrap_or(-1) {
            best = Some((entry, score));
        }
    }
    best.map(|(entry, _)| entry)
}

/// Extract the primary APK download link from a `/download/<N>/` page.
pub fn extract_apk_url(html: &str) -> Option<String> {
    static PRIMARY_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?is)<a[^>]*class="[^"]*newmc-download-primary[^"]*"[^>]*href="([^"]+)""#)
            .unwrap()
    });
    static ANY_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?is)href="(https?://[^"]+\.apk(?:\?[^"]*)?)""#).unwrap());
    if let Some(cap) = PRIMARY_RE.captures(html) {
        let url = html_unescape(&cap[1]);
        if url.to_ascii_lowercase().contains(".apk") {
            return Some(url);
        }
    }
    ANY_RE
        .captures(html)
        .map(|cap| html_unescape(&cap[1]))
}

/// Parse a displayed file size ("File size ... 1016.35 MB" / "1.02 GB") to bytes.
pub fn parse_file_size(html: &str) -> u64 {
    static SIZE_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?is)File size\s*:?\s*(?:</dt>\s*<dd>)?\s*([\d.]+)\s*(MB|GB)",
        )
        .unwrap()
    });
    static META_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?is)newmc-file-meta">\s*<span>\s*([\d.]+)\s*(MB|GB)"#).unwrap()
    });
    let caps = SIZE_RE.captures(html).or_else(|| META_RE.captures(html));
    let Some(caps) = caps else {
        return 0;
    };
    let value: f64 = caps[1].parse().unwrap_or(0.0);
    let mult = if caps[2].eq_ignore_ascii_case("gb") {
        1024.0 * 1024.0 * 1024.0
    } else {
        1024.0 * 1024.0
    };
    (value * mult) as u64
}

// ---------------------------------------------------------------------------
// HTTP
// ---------------------------------------------------------------------------

pub fn http_client() -> Result<reqwest::blocking::Client, String> {
    reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(60))
        .connect_timeout(Duration::from_secs(15))
        .user_agent(concat!("MinecraftRust/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| format!("http client: {e}"))
}

pub fn fetch_text(client: &reqwest::blocking::Client, url: &str) -> Result<String, String> {
    let mut last_err = String::new();
    for attempt in 0..3 {
        match client.get(url).send() {
            Ok(resp) => {
                if resp.status().is_success() {
                    match resp.text() {
                        Ok(text) if !text.is_empty() => return Ok(text),
                        Ok(_) => last_err = format!("{url}: empty response"),
                        Err(e) => last_err = format!("{url}: {e}"),
                    }
                } else {
                    last_err = format!("{url}: HTTP {}", resp.status());
                }
            }
            Err(e) => last_err = format!("{url}: {e}"),
        }
        if attempt < 2 {
            std::thread::sleep(Duration::from_millis(300 * (attempt + 1) as u64));
        }
    }
    Err(last_err)
}

/// Fetch the catalog across up to `max_pages` pages (newest first).
pub fn fetch_catalog(
    client: &reqwest::blocking::Client,
    max_pages: usize,
) -> Result<Vec<CatalogEntry>, String> {
    let max_pages = max_pages.max(1);
    let first_html = fetch_text(client, &catalog_page_url(1))?;
    let total_pages = discover_catalog_pages(&first_html, 1).min(max_pages);
    let mut entries = parse_catalog_page(&first_html);
    for page in 2..=total_pages {
        match fetch_text(client, &catalog_page_url(page)) {
            Ok(html) => entries.extend(parse_catalog_page(&html)),
            Err(e) => {
                log::warn!("versions: catalog page {page} failed: {e}");
                break;
            }
        }
    }
    Ok(entries)
}

/// Merge catalog entries into the db, keeping already-resolved URLs and
/// preserving older entries not present in the fetched catalog.
pub fn merge_catalog(db: &mut VersionDb, catalog: &[CatalogEntry]) {
    let mut merged: Vec<Release> = Vec::with_capacity(catalog.len() + db.releases.len());
    let mut seen = std::collections::HashSet::new();
    for entry in catalog {
        if !seen.insert(entry.version.clone()) {
            continue;
        }
        let mut release = db
            .find(&entry.version)
            .cloned()
            .unwrap_or_else(|| Release {
                version: entry.version.clone(),
                release_type: entry.release_type.clone(),
                file_name: String::new(),
                download_url: String::new(),
                sha256: String::new(),
                size: 0,
                slug: entry.slug.clone(),
                arch: String::new(),
            });
        release.release_type = entry.release_type.clone();
        release.slug = entry.slug.clone();
        merged.push(release);
    }
    for old in &db.releases {
        if !seen.contains(&old.version) {
            merged.push(old.clone());
        }
    }
    db.releases = merged;
}

/// Load the cached version db, refreshing from the network when stale or
/// `force` is set. Returns `(db, fetched_from_network)`.
pub fn load_or_refresh_db(
    client: &reqwest::blocking::Client,
    db_path: &Path,
    max_pages: usize,
    force: bool,
) -> Result<(VersionDb, bool), String> {
    let mut db = VersionDb::load(db_path);
    let have_cache = !db.releases.is_empty();
    if have_cache && !force && db_is_fresh(db_path, DB_FRESH_SECONDS) {
        return Ok((db, false));
    }
    match fetch_catalog(client, max_pages) {
        Ok(catalog) if !catalog.is_empty() => {
            // Keep the metadata we already had but drop stale entries when
            // doing a forced refresh? MinecraftInstaller keeps old entries at
            // the end; we mirror that.
            merge_catalog(&mut db, &catalog);
            db.updated_at = now_iso8601();
            db.save(db_path)?;
            Ok((db, true))
        }
        Ok(_) => {
            if have_cache {
                Ok((db, false))
            } else {
                Err("catalog is empty".to_string())
            }
        }
        Err(e) => {
            if have_cache {
                log::warn!("versions: network unavailable ({e}); using cached versions.json");
                Ok((db, false))
            } else {
                Err(e)
            }
        }
    }
}

/// Resolve a specific release's download URL/size from its post + download page.
pub fn resolve_release(
    client: &reqwest::blocking::Client,
    db: &mut VersionDb,
    version: &str,
    arch: &str,
) -> Result<Release, String> {
    let requested = if version == "latest" {
        db.latest()
            .map(|r| r.version.clone())
            .ok_or_else(|| "version database is empty".to_string())?
    } else {
        version.to_string()
    };
    let existing = db
        .find(&requested)
        .cloned()
        .ok_or_else(|| format!("unknown version '{requested}' (run `client versions` first)"))?;
    if existing.is_resolved() && existing.arch == arch {
        return Ok(existing);
    }

    // Slug: stored catalog slug, or derive from version.
    let mut slug = existing.slug.clone();
    let mut post_html = None;
    let mut candidates: Vec<String> = Vec::new();
    if !slug.is_empty() {
        candidates.push(slug.clone());
    }
    let dotted = requested.replace('.', "-");
    candidates.push(format!("minecraft-pe-{dotted}"));
    candidates.push(format!("minecraft-{dotted}"));
    candidates.dedup();
    for cand in &candidates {
        let url = format!("{SITE_BASE}{cand}/");
        match fetch_text(client, &url) {
            Ok(html) if html.contains("newmc-file-") || html.contains("newmc-download-primary") => {
                slug = cand.clone();
                post_html = Some(html);
                break;
            }
            _ => {}
        }
    }
    let post_html = post_html.ok_or_else(|| format!("no download page found for {requested}"))?;
    let entries = parse_file_entries(&post_html);
    if entries.is_empty() {
        return Err(format!("no downloadable files listed for {requested}"));
    }
    let pick = pick_file_entry(&entries, arch).ok_or_else(|| {
        format!(
            "no {arch} build offered for {requested} (available: {})",
            entries
                .iter()
                .map(|e| e.label.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )
    })?;
    let download_page = format!("{SITE_BASE}{slug}/download/{}/", pick.index);
    let dl_html = fetch_text(client, &download_page)?;
    let url = extract_apk_url(&dl_html)
        .ok_or_else(|| format!("download link not found on {download_page}"))?;
    let mut size = parse_file_size(&dl_html);
    if size == 0 {
        size = parse_file_size(&pick.block);
    }
    let file_name = apk_file_name(&requested, arch);
    let mut release = existing;
    release.slug = slug;
    release.arch = arch.to_string();
    release.download_url = url;
    release.size = size;
    release.file_name = file_name;
    db.upsert(release.clone());
    Ok(release)
}

pub fn apk_file_name(version: &str, arch: &str) -> String {
    let v = version.trim().trim_start_matches('v').replace(['/', '\\', ' '], "_");
    format!("minecraft-{v}-{arch}.apk")
}

// ---------------------------------------------------------------------------
// Download
// ---------------------------------------------------------------------------

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 256 * 1024];
    loop {
        let n = file.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// State of a cached APK file.
pub fn apk_is_usable(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    // A truncated/sparse APK fails here because the central directory or the
    // manifest entry cannot be read.
    read_manifest_from_apk(path).is_ok()
}

/// Download `release` into `apk_dir` (skipping when a usable APK is already
/// cached), returning the APK path.
pub fn download_release(
    client: &reqwest::blocking::Client,
    release: &Release,
    apk_dir: &Path,
    force: bool,
    mut progress: impl FnMut(u64, Option<u64>),
) -> Result<PathBuf, String> {
    if release.download_url.is_empty() {
        return Err(format!("release {} has no download URL", release.version));
    }
    fs::create_dir_all(apk_dir).map_err(|e| format!("create {}: {e}", apk_dir.display()))?;
    let file_name = if release.file_name.is_empty() {
        apk_file_name(&release.version, &release.arch)
    } else {
        release.file_name.clone()
    };
    let apk_path = apk_dir.join(&file_name);
    if !force && apk_is_usable(&apk_path) {
        if release.size == 0 {
            return Ok(apk_path);
        }
        if let Ok(meta) = fs::metadata(&apk_path) {
            let diff = meta.len().abs_diff(release.size);
            if (diff as f64) / (release.size.max(1) as f64) < 0.01 {
                return Ok(apk_path);
            }
        }
    }

    let part_path = apk_path.with_extension("apk.part");
    let mut resp = client
        .get(&release.download_url)
        .send()
        .map_err(|e| format!("download {}: {e}", release.download_url))?;
    if !resp.status().is_success() {
        return Err(format!("download {}: HTTP {}", release.download_url, resp.status()));
    }
    let total = resp.content_length().or(if release.size > 0 {
        Some(release.size)
    } else {
        None
    });
    let mut file =
        File::create(&part_path).map_err(|e| format!("create {}: {e}", part_path.display()))?;
    let mut buf = [0u8; 256 * 1024];
    let mut done = 0u64;
    let mut last_report = 0u64;
    loop {
        let n = resp
            .read(&mut buf)
            .map_err(|e| format!("download {}: {e}", release.download_url))?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])
            .map_err(|e| format!("write {}: {e}", part_path.display()))?;
        done += n as u64;
        if done - last_report >= 32 * 1024 * 1024 || total == Some(done) {
            last_report = done;
            progress(done, total);
        }
    }
    file.flush().map_err(|e| e.to_string())?;
    drop(file);
    progress(done, total);

    if let Some(expected) = total {
        if expected > 0 && done.abs_diff(expected) as f64 / expected as f64 >= 0.01 {
            let _ = fs::remove_file(&part_path);
            return Err(format!(
                "download truncated: got {done} of {expected} bytes"
            ));
        }
    }
    if !release.sha256.is_empty() {
        let got = sha256_file(&part_path)?;
        if !got.eq_ignore_ascii_case(&release.sha256) {
            let _ = fs::remove_file(&part_path);
            return Err(format!(
                "sha256 mismatch for {}: expected {}, got {}",
                file_name, release.sha256, got
            ));
        }
    }
    fs::rename(&part_path, &apk_path)
        .map_err(|e| format!("rename {} -> {}: {e}", part_path.display(), apk_path.display()))?;
    if !apk_is_usable(&apk_path) {
        return Err(format!("downloaded file is not a valid APK: {}", apk_path.display()));
    }
    Ok(apk_path)
}

// ---------------------------------------------------------------------------
// APK extraction / import
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExtractStats {
    pub files: usize,
    pub bytes: u64,
}

/// Extract all entries of `apk` into `dest`, replacing any existing contents.
/// Zip-slip paths are rejected via `enclosed_name()`.
pub fn extract_apk(
    apk: &Path,
    dest: &Path,
    progress: impl FnMut(usize, usize),
) -> Result<ExtractStats, String> {
    let stats = extract_zip(apk, dest, true, false, progress)?;
    if !dest.join("AndroidManifest.xml").exists() {
        return Err(format!(
            "{}: no AndroidManifest.xml after extraction",
            apk.display()
        ));
    }
    Ok(stats)
}

/// Shared extraction core. `clear` wipes `dest` first (single APK install);
/// `skip_manifest` keeps the base APK's manifest when merging split APKs.
fn extract_zip(
    apk: &Path,
    dest: &Path,
    clear: bool,
    skip_manifest: bool,
    mut progress: impl FnMut(usize, usize),
) -> Result<ExtractStats, String> {
    if clear {
        if let Ok(meta) = fs::symlink_metadata(dest) {
            if meta.is_dir() {
                fs::remove_dir_all(dest)
                    .map_err(|e| format!("clear {}: {e}", dest.display()))?;
            } else {
                fs::remove_file(dest).map_err(|e| format!("clear {}: {e}", dest.display()))?;
            }
        }
    }
    fs::create_dir_all(dest).map_err(|e| format!("create {}: {e}", dest.display()))?;

    let file = File::open(apk).map_err(|e| format!("{}: {e}", apk.display()))?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|e| format!("{}: not a zip: {e}", apk.display()))?;
    let total = archive.len();
    let mut stats = ExtractStats::default();
    let mut buf = [0u8; 256 * 1024];
    for i in 0..total {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| format!("zip entry {i}: {e}"))?;
        let Some(rel) = entry.enclosed_name() else {
            log::warn!("import: skipping unsafe zip path {:?}", entry.name());
            continue;
        };
        if skip_manifest && rel == Path::new("AndroidManifest.xml") {
            progress(i + 1, total);
            continue;
        }
        let out_path = dest.join(&rel);
        if entry.is_dir() {
            fs::create_dir_all(&out_path)
                .map_err(|e| format!("mkdir {}: {e}", out_path.display()))?;
            continue;
        }
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
        }
        let mut out = File::create(&out_path)
            .map_err(|e| format!("create {}: {e}", out_path.display()))?;
        loop {
            let entry_name = entry
                .name()
                .map(|n| n.into_owned())
                .unwrap_or_else(|_| rel.display().to_string());
            let n = entry.read(&mut buf).map_err(|e| {
                format!("read {} in {}: {e}", entry_name, apk.display())
            })?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n])
                .map_err(|e| format!("write {}: {e}", out_path.display()))?;
            stats.bytes += n as u64;
        }
        // Preserve the executable bit for native libs where the zip carries it.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Some(mode) = entry.unix_mode() {
                if mode & 0o111 != 0 {
                    let _ = fs::set_permissions(&out_path, fs::Permissions::from_mode(0o755));
                }
            }
        }
        stats.files += 1;
        progress(i + 1, total);
    }
    if stats.files == 0 && !skip_manifest {
        return Err(format!("{}: archive is empty", apk.display()));
    }
    Ok(stats)
}

#[derive(Clone, Debug)]
pub struct ImportedApk {
    pub version: String,
    pub dir: PathBuf,
    pub manifest: ApkManifest,
}

/// Import one or more APKs (base + config splits) into
/// `<extracted_root>/<name>`. The extracted directory name defaults to the
/// manifest's `versionName`.
pub fn import_apks(
    apks: &[PathBuf],
    extracted_root: &Path,
    name_override: Option<&str>,
    force: bool,
) -> Result<ImportedApk, String> {
    let first = apks.first().ok_or_else(|| "no APK given".to_string())?;
    let manifest = read_manifest_from_apk(first)?;
    if manifest.package != "com.mojang.minecraftpe" {
        log::warn!(
            "import: package is '{}' (expected com.mojang.minecraftpe)",
            manifest.package
        );
    }
    if !manifest.split.is_empty() {
        log::info!("import: APK is split '{}'", manifest.split);
    }
    let raw_name = name_override
        .map(str::to_string)
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            if !manifest.version_name.is_empty() {
                Some(manifest.version_name.clone())
            } else {
                None
            }
        })
        .or_else(|| {
            first
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
        })
        .ok_or_else(|| "could not determine version name (use --name)".to_string())?;
    let name = sanitize_dir_name(&raw_name);
    let dest = extracted_root.join(&name);
    if dest.exists() {
        let existing = read_manifest_from_dir(&dest).ok();
        let same = existing
            .as_ref()
            .map(|m| m.version_code == manifest.version_code && m.version_name == manifest.version_name)
            .unwrap_or(false);
        if !force && !same {
            return Err(format!(
                "{} already exists (use --force to overwrite)",
                dest.display()
            ));
        }
        if !force && same {
            // Same release already extracted: reuse it.
            return Ok(ImportedApk {
                version: name,
                dir: dest,
                manifest: existing.unwrap(),
            });
        }
        fs::remove_dir_all(&dest)
            .map_err(|e| format!("clear {}: {e}", dest.display()))?;
    }
    fs::create_dir_all(extracted_root)
        .map_err(|e| format!("create {}: {e}", extracted_root.display()))?;
    for (idx, apk) in apks.iter().enumerate() {
        log::info!("import: extracting {} -> {}", apk.display(), dest.display());
        let label = apk
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut last_pct = 0usize;
        extract_zip(apk, &dest, false, idx > 0, |i, total| {
            let pct = if total == 0 { 100 } else { i * 100 / total };
            if pct >= last_pct + 10 || i == total {
                last_pct = pct;
                println!("  [{}/{}] {} files ({}%)", idx + 1, apks.len(), label, pct);
            }
        })?;
    }
    let extracted_manifest = read_manifest_from_dir(&dest)?;
    Ok(ImportedApk {
        version: name,
        dir: dest,
        manifest: extracted_manifest,
    })
}

#[derive(Clone, Debug)]
pub struct InstalledRelease {
    pub release: Release,
    pub dir: PathBuf,
    pub manifest: ApkManifest,
}

/// Resolve, download and extract a release (e.g. `26.71` or `latest`).
pub fn download_and_install(
    client: &reqwest::blocking::Client,
    db: &mut VersionDb,
    db_path: &Path,
    version: &str,
    arch: &str,
    apk_dir: &Path,
    extracted_root: &Path,
    force: bool,
) -> Result<InstalledRelease, String> {
    let release = resolve_release(client, db, version, arch)?;
    let _ = db.save(db_path);
    let apk = download_release(client, &release, apk_dir, force, |done, total| {
        let pct = total
            .filter(|t| *t > 0)
            .map(|t| format!("{:.1}%", done as f64 * 100.0 / t as f64))
            .unwrap_or_else(|| "?".to_string());
        println!("  downloading {} ({pct})", release.file_name);
    })?;
    let dir = extracted_root.join(&release.version);
    if !force {
        if let Ok(existing) = read_manifest_from_dir(&dir) {
            if let Ok(apk_manifest) = read_manifest_from_apk(&apk) {
                if existing.version_code == apk_manifest.version_code
                    && existing.version_name == apk_manifest.version_name
                {
                    return Ok(InstalledRelease {
                        release,
                        dir,
                        manifest: existing,
                    });
                }
            }
        }
    }
    let manifest = read_manifest_from_apk(&apk)?;
    let stats = extract_apk(&apk, &dir, |_, _| {})?;
    log::info!(
        "download: extracted {} files ({} bytes) to {}",
        stats.files,
        stats.bytes,
        dir.display()
    );
    Ok(InstalledRelease {
        release,
        dir,
        manifest,
    })
}

// ---------------------------------------------------------------------------
// Installed version scan
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct InstalledVersion {
    pub name: String,
    pub dir: PathBuf,
    pub manifest: Option<ApkManifest>,
}

/// Scan the extracted root for game directories.
pub fn scan_installed(extracted_root: &Path) -> Vec<InstalledVersion> {
    let mut out = Vec::new();
    let Ok(read_dir) = fs::read_dir(extracted_root) else {
        return out;
    };
    for entry in read_dir.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let manifest = detect_installed_version(&path);
        if manifest.is_some() || path.join("lib").is_dir() {
            out.push(InstalledVersion {
                name,
                dir: path,
                manifest,
            });
        }
    }
    out.sort_by(|a, b| b.name.cmp(&a.name));
    out
}

/// Result of comparing the latest catalog release against installed versions.
#[derive(Clone, Debug)]
pub struct UpdateStatus {
    pub latest: Option<Release>,
    pub installed_names: Vec<String>,
    pub latest_installed: bool,
}

pub fn check_update(db: &VersionDb, extracted_root: &Path) -> UpdateStatus {
    let installed = scan_installed(extracted_root);
    let installed_names: Vec<String> = installed
        .iter()
        .map(|iv| iv.name.clone())
        .chain(
            installed
                .iter()
                .filter_map(|iv| iv.manifest.as_ref().map(|m| m.version_name.clone())),
        )
        .collect();
    let latest = db.latest().cloned();
    let latest_installed = latest
        .as_ref()
        .map(|rel| {
            installed_names.iter().any(|name| {
                name == &rel.version
                    || name == &format!("1.{}", rel.version)
                    || name.contains(&rel.version)
            })
        })
        .unwrap_or(false);
    UpdateStatus {
        latest,
        installed_names,
        latest_installed,
    }
}

// ---------------------------------------------------------------------------
// Runtime library selection helpers (version/arch aware)
// ---------------------------------------------------------------------------

/// Pick the runtime root matching `game_version` and `arch` from candidate
/// roots. For each root, `<root>/<version>` is tried before `<root>`.
/// A candidate is valid when `<root>/lib/<arch>` exists.
pub fn select_runtime_root(
    candidates: &[(String, PathBuf)],
    game_version: &str,
    arch: &str,
) -> Option<(PathBuf, String)> {
    let mut probed = Vec::new();
    for (label, base) in candidates {
        let mut roots: Vec<(String, PathBuf)> = Vec::new();
        if !game_version.is_empty() {
            roots.push((
                format!("{label}/{game_version}"),
                base.join(game_version),
            ));
        }
        roots.push((label.clone(), base.clone()));
        for (desc, root) in roots {
            if probed.contains(&root) {
                continue;
            }
            probed.push(root.clone());
            let lib_dir = root.join("lib").join(arch);
            if lib_dir.is_dir() {
                return Some((root, desc));
            }
        }
    }
    None
}

/// Detect which ABI directory an extracted game provides (prefers host ABI).
pub fn detect_game_abi(game_dir: &Path) -> Option<String> {
    let lib_dir = game_dir.join("lib");
    let host = host_abi();
    if lib_dir.join(host).is_dir() {
        return Some(host.to_string());
    }
    let mut found = None;
    if let Ok(read_dir) = fs::read_dir(&lib_dir) {
        for entry in read_dir.flatten() {
            if entry.path().join("libminecraftpe.so").exists() {
                found = Some(entry.file_name().to_string_lossy().into_owned());
                break;
            }
        }
    }
    found
}

/// Short display label for a release type / size.
pub fn format_size(bytes: u64) -> String {
    if bytes == 0 {
        return "-".to_string();
    }
    let mb = bytes as f64 / (1024.0 * 1024.0);
    if mb >= 1024.0 {
        format!("{:.2} GB", mb / 1024.0)
    } else {
        format!("{:.0} MB", mb)
    }
}

// io helper used by callers that want to write a string to a file.
pub fn write_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_from_real_extracted_manifest() {
        let fixture =
            include_bytes!("../../axml-parser/tests/fixtures/android_manifest_1_26_20.xml");
        let info = parse_manifest_bytes(fixture).expect("parse fixture manifest");
        assert_eq!(info.package, "com.mojang.minecraftpe");
        assert_eq!(info.version_code, 982602004);
        assert_eq!(info.version_name, "1.26.20.4");
    }

    #[test]
    fn scan_installed_reads_manifest_from_directory() {
        let base = std::env::temp_dir().join(format!("mr-scan-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let game = base.join("26.71");
        fs::create_dir_all(game.join("lib").join(host_abi())).unwrap();
        fs::write(
            game.join("AndroidManifest.xml"),
            include_bytes!("../../axml-parser/tests/fixtures/android_manifest_1_26_20.xml"),
        )
        .unwrap();
        let installed = scan_installed(&base);
        assert_eq!(installed.len(), 1);
        assert_eq!(installed[0].name, "26.71");
        let m = installed[0].manifest.as_ref().expect("manifest");
        assert_eq!(m.version_name, "1.26.20.4");
        assert_eq!(m.version_code, 982602004);
        let _ = fs::remove_dir_all(&base);
    }

    const CATALOG_HTML: &str = r#"
<article class="newmc-history-item">
  <a href="https://mcpelife.com/minecraft-pe-26-71/"><h3>Minecraft 26.71</h3>
  <span class="newmc-build-badge">Release</span></a>
</article>
<article class="newmc-history-item">
  <a href="https://mcpelife.com/minecraft-27-0-22/"><h3>Minecraft 27.0.22</h3>
  <span class="newmc-build-badge">Beta</span></a>
</article>
<a href="https://mcpelife.com/download/page/37/">last</a>
"#;

    #[test]
    fn catalog_parse() {
        let entries = parse_catalog_page(CATALOG_HTML);
        assert_eq!(
            entries,
            vec![
                CatalogEntry {
                    slug: "minecraft-pe-26-71".into(),
                    version: "26.71".into(),
                    release_type: "Release".into()
                },
                CatalogEntry {
                    slug: "minecraft-27-0-22".into(),
                    version: "27.0.22".into(),
                    release_type: "Beta".into()
                },
            ]
        );
        assert_eq!(discover_catalog_pages(CATALOG_HTML, 1), 37);
    }

    #[test]
    fn slug_and_title_version_detection() {
        assert_eq!(version_from_slug("minecraft-pe-26-71").as_deref(), Some("26.71"));
        assert_eq!(version_from_slug("minecraft-27-0-22").as_deref(), Some("27.0.22"));
        assert_eq!(version_from_slug("minecraft-pe-1-14-and-1-14-60"), None);
        assert_eq!(version_from_title("Minecraft 1.26.71.1").as_deref(), Some("1.26.71.1"));
        assert_eq!(version_from_title("Minecraft 26.71").as_deref(), Some("26.71"));
    }

    const POST_HTML: &str = r#"
<div id="newmc-file-1"><span class="newmc-file-meta"><span>1.02 GB</span></span>
  <a aria-label="Download Arm64-v8a" data-newmc-file-platform="{&quot;platform&quot;:&quot;android&quot;,&quot;abis&quot;:[&quot;arm64-v8a&quot;]}">x</a></div>
<div id="newmc-file-2"><a aria-label="Download Arm64-v8a - Without music" data-newmc-file-platform="{&quot;abis&quot;:[&quot;arm64-v8a&quot;]}">x</a></div>
<div id="newmc-file-9"><a aria-label="Download x86_64" data-newmc-file-platform="{&quot;platform&quot;:&quot;android&quot;,&quot;abis&quot;:[&quot;x86_64&quot;]}">x</a></div>
<div id="newmc-file-10"><a aria-label="Download x86_64 - Without music" data-newmc-file-platform="{&quot;abis&quot;:[&quot;x86_64&quot;]}">x</a></div>
"#;

    #[test]
    fn pick_x86_entry_prefers_normal_build() {
        let entries = parse_file_entries(POST_HTML);
        assert_eq!(entries.len(), 4);
        let pick = pick_file_entry(&entries, "x86_64").expect("x86_64 entry");
        assert_eq!(pick.index, "9");
        assert_eq!(pick.label, "x86_64");
        let pick_arm = pick_file_entry(&entries, "arm64-v8a").expect("arm64 entry");
        assert_eq!(pick_arm.index, "1");
        assert!(pick_file_entry(&entries, "armeabi-v7a").is_none());
    }

    const DL_HTML: &str = r#"
<dt>File size</dt><dd>1016.35 MB</dd>
<a class="btn newmc-download-primary" href="https://dl.minecraftandroid.net/files/minecraft-26-71-x86_64.apk">Download</a>
"#;

    #[test]
    fn download_page_parse() {
        let html = html_unescape(DL_HTML);
        assert_eq!(
            extract_apk_url(&html).as_deref(),
            Some("https://dl.minecraftandroid.net/files/minecraft-26-71-x86_64.apk")
        );
        assert_eq!(parse_file_size(&html), (1016.35 * 1024.0 * 1024.0) as u64);
    }

    #[test]
    fn db_roundtrip_and_merge_preserves_resolved() {
        let dir = std::env::temp_dir().join(format!("mr-versions-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("versions.json");

        let mut db = VersionDb::default();
        let catalog = parse_catalog_page(CATALOG_HTML);
        merge_catalog(&mut db, &catalog);
        let mut rel = db.find("26.71").cloned().unwrap();
        rel.download_url = "https://example/x.apk".into();
        rel.file_name = "minecraft-26.71-x86_64.apk".into();
        rel.size = 10;
        rel.arch = "x86_64".into();
        db.upsert(rel);
        db.updated_at = now_iso8601();
        db.save(&path).unwrap();

        // Adding a new catalog entry keeps the resolved fields of 26.71.
        let mut reloaded = VersionDb::load(&path);
        let mut more = catalog.clone();
        more.insert(
            0,
            CatalogEntry {
                slug: "minecraft-pe-27-51".into(),
                version: "27.51".into(),
                release_type: "Release".into(),
            },
        );
        merge_catalog(&mut reloaded, &more);
        assert_eq!(reloaded.releases[0].version, "27.51");
        assert_eq!(reloaded.releases[0].slug, "minecraft-pe-27-51");
        let kept = reloaded.find("26.71").unwrap();
        assert_eq!(kept.download_url, "https://example/x.apk");
        assert_eq!(kept.file_name, "minecraft-26.71-x86_64.apk");
        assert_eq!(reloaded.find("27.0.22").unwrap().release_type, "Beta");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn import_and_extract_zip_roundtrip() {
        // Build a tiny APK zip containing only AndroidManifest.xml + one lib.
        let manifest =
            include_bytes!("../../axml-parser/tests/fixtures/android_manifest_1_26_20.xml");
        let dir = std::env::temp_dir().join(format!("mr-import-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let apk_path = dir.join("test.apk");
        {
            let file = File::create(&apk_path).unwrap();
            let mut zw = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            zw.start_file("AndroidManifest.xml", opts).unwrap();
            zw.write_all(manifest).unwrap();
            zw.start_file("lib/x86_64/libminecraftpe.so", opts).unwrap();
            zw.write_all(b"fake").unwrap();
            // Unsafe path entry must be skipped.
            zw.start_file("../escape.txt", opts).unwrap();
            zw.write_all(b"nope").unwrap();
            zw.finish().unwrap();
        }
        let info = read_manifest_from_apk(&apk_path).unwrap();
        assert_eq!(info.version_name, "1.26.20.4");

        let extracted = dir.join("extracted");
        let imported = import_apks(&[apk_path.clone()], &extracted, Some("test-ver"), false).unwrap();
        assert_eq!(imported.version, "test-ver");
        assert!(imported.dir.join("AndroidManifest.xml").is_file());
        assert!(imported.dir.join("lib/x86_64/libminecraftpe.so").is_file());
        assert!(!dir.join("escape.txt").exists());
        assert_eq!(imported.manifest.version_name, "1.26.20.4");

        // Second import without force reuses the same release.
        let again = import_apks(&[apk_path.clone()], &extracted, Some("test-ver"), false).unwrap();
        assert_eq!(again.dir, imported.dir);

        // Different override name that collides with a different manifest requires force.
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn import_merges_split_apks_and_keeps_base_manifest() {
        let manifest =
            include_bytes!("../../axml-parser/tests/fixtures/android_manifest_1_26_20.xml");
        let dir = std::env::temp_dir().join(format!("mr-split-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let write_zip = |path: &Path, entries: &[(&str, &[u8])]| {
            let file = File::create(path).unwrap();
            let mut zw = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            for (name, bytes) in entries {
                zw.start_file(*name, opts).unwrap();
                zw.write_all(bytes).unwrap();
            }
            zw.finish().unwrap();
        };
        let base = dir.join("base.apk");
        let config = dir.join("config.apk");
        write_zip(&base, &[("AndroidManifest.xml", manifest), ("lib/x86_64/libminecraftpe.so", b"base")]);
        // Config split carries a bogus manifest that must NOT overwrite the base one.
        write_zip(&config, &[("AndroidManifest.xml", b"not-axml"), ("assets/split.txt", b"split")]);

        let extracted = dir.join("extracted");
        let merged = import_apks(&[base, config], &extracted, Some("merged"), false).unwrap();
        assert_eq!(merged.manifest.version_name, "1.26.20.4");
        assert_eq!(
            fs::read(merged.dir.join("AndroidManifest.xml")).unwrap(),
            manifest,
            "base AndroidManifest.xml must survive split extraction"
        );
        assert_eq!(fs::read(merged.dir.join("lib/x86_64/libminecraftpe.so")).unwrap(), b"base");
        assert_eq!(fs::read(merged.dir.join("assets/split.txt")).unwrap(), b"split");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn runtime_selection_prefers_version_then_generic_and_matches_arch() {
        let base = std::env::temp_dir().join(format!("mr-runtime-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let runtime = base.join("runtime");
        fs::create_dir_all(runtime.join("lib").join("x86_64")).unwrap();
        fs::create_dir_all(runtime.join("26.71").join("lib").join("x86_64")).unwrap();
        fs::create_dir_all(runtime.join("26.71").join("lib").join("arm64-v8a")).unwrap();

        let cands = vec![("data/runtime".to_string(), runtime.clone())];
        let (root, desc) = select_runtime_root(&cands, "26.71", "x86_64").unwrap();
        assert_eq!(root, runtime.join("26.71"));
        assert_eq!(desc, "data/runtime/26.71");

        let (root2, desc2) = select_runtime_root(&cands, "26.70", "x86_64").unwrap();
        assert_eq!(root2, runtime);
        assert_eq!(desc2, "data/runtime");

        // Version dir exists with an arm64 build -> version root wins.
        let (root3, _) = select_runtime_root(&cands, "26.71", "arm64-v8a").unwrap();
        assert_eq!(root3, runtime.join("26.71"));

        // Requested arch missing everywhere -> no selection.
        assert!(select_runtime_root(&cands, "27.0", "arm64-v8a").is_none());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn detect_abi_prefers_host() {
        let base = std::env::temp_dir().join(format!("mr-abi-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("lib").join(host_abi())).unwrap();
        assert_eq!(detect_game_abi(&base).as_deref(), Some(host_abi()));
        let _ = fs::remove_dir_all(&base);
    }
}
