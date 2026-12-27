use anyhow::Context;
use cleanserve_core::{find_dev_php, PhpDownloader, PhpManager};
use std::path::Path;

pub async fn run(version: String) -> anyhow::Result<()> {
    let manager = PhpManager::new().context("Failed to init PHP manager")?;

    if !manager.is_installed(&version) {
        println!("PHP {} is not installed. Downloading...", version);
        let downloader =
            PhpDownloader::global().context("Failed to initialize PHP downloader")?;
        downloader
            .download(&version)
            .await
            .with_context(|| format!("Failed to download PHP {}", version))?;
    }

    let config_path = Path::new("cleanserve.json");
    if !config_path.exists() {
        anyhow::bail!("No cleanserve.json found. Run 'cleanserve init' first.");
    }

    let mut config = cleanserve_core::CleanServeConfig::load(config_path)
        .context("Failed to load cleanserve.json")?;

    config.engine.php = version.clone();
    config
        .save(config_path)
        .context("Failed to save cleanserve.json")?;

    let resolved = PhpManager::new()
        .ok()
        .and_then(|m| find_dev_php(&m, &version))
        .map(|php| php.version)
        .unwrap_or_else(|| version.clone());

    if resolved != version {
        println!("✓ Switched to PHP {} ({})", version, resolved);
    } else {
        println!("✓ Switched to PHP {}", version);
    }

    Ok(())
}
