use anyhow::Context;
use cleanserve_core::{
    find_dev_php, prepare_project_php_ini, resolve_dev_php, CleanServeConfig, DevPhp,
    FrameworkInfo, PhpDownloader, PhpManager,
};
use std::path::{Path, PathBuf};

use super::init::html_pages;

/// PHP version used when neither `--php` nor `cleanserve.json` says otherwise.
pub const DEFAULT_PHP: &str = "8.4";

/// The project's PHP for `version`, downloading it first when nothing matching is installed.
pub async fn ensure_dev_php(version: &str) -> anyhow::Result<DevPhp> {
    let manager = PhpManager::new().context("Failed to init PHP manager")?;
    if let Some(php) = find_dev_php(&manager, version) {
        return Ok(php);
    }

    println!("📦 PHP {} not found locally. Downloading...", version);
    let path = PhpDownloader::global()
        .context("Failed to initialize PHP downloader")?
        .ensure(version)
        .await
        .with_context(|| {
            format!(
                "PHP {version} is not available. Run 'cleanserve update --php {version}' first."
            )
        })?;
    Ok(resolve_dev_php(&path, version))
}

/// Resolve `server.root` under the project and create a default `public/` tree when missing.
pub fn ensure_document_root(
    project_root: &Path,
    root: &str,
    project_name: &str,
    php_version: &str,
) -> anyhow::Result<PathBuf> {
    let rel = root.trim_start_matches("./");
    let php_root = project_root.join(rel);

    if php_root.is_dir() {
        return php_root
            .canonicalize()
            .or_else(|_| Ok(php_root));
    }

    let stem = rel.trim_end_matches('/').trim_end_matches('\\');
    if stem == "public" {
        std::fs::create_dir_all(&php_root).context("Failed to create public/ document root")?;
        let pages_dir = project_root.join(".cleanserve/pages");
        if !pages_dir.join("index.html").exists() {
            std::fs::create_dir_all(&pages_dir).context("Failed to create .cleanserve/pages")?;
            html_pages::write_default_pages(&pages_dir, project_name, php_version)?;
        }
        println!("✓ Created missing public/ document root");
        return php_root.canonicalize().or_else(|_| Ok(php_root));
    }

    anyhow::bail!(
        "Document root \"{root}\" does not exist at {path}.\n\
         Create the directory, update server.root in cleanserve.json, or run `cleanserve up` from your PHP app directory.",
        root = root,
        path = php_root.display()
    );
}

/// Regenerate `.cleanserve/php.ini` when `cleanserve.json` exists.
pub fn project_php_ini(php_binary: &Path, php_version: &str) -> Option<PathBuf> {
    let config_path = Path::new("cleanserve.json");
    if !config_path.exists() {
        return None;
    }

    let config = CleanServeConfig::load(config_path).ok()?;
    let project_root = std::env::current_dir().ok()?;
    let framework = FrameworkInfo::detect(&project_root);
    prepare_project_php_ini(
        &project_root,
        php_binary,
        php_version,
        &config.engine,
        &framework,
    )
    .ok()
    .map(|runtime| runtime.ini_path)
}
