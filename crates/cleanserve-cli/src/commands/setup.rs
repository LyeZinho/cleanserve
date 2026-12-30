use crate::commands::composer::{resolve_php_for_composer, ComposerPhp};
use crate::commands::project_env::DEFAULT_PHP;
use anyhow::Context;
use cleanserve_core::{docker_available, find_dev_php, CleanServeConfig, ComposerTool, PhpManager};
use std::process::Command;

/// Embedded at compile time: a released binary has no `scripts/` directory next to it.
const INSTALL_DOCKER_SH: &str = include_str!("../../../../scripts/install-docker.sh");

/// Report on the setup. Only things CleanServe truly needs are errors; Docker is optional.
pub fn run() -> anyhow::Result<()> {
    println!("CleanServe doctor\n");
    println!("✓ cleanserve {}", env!("CARGO_PKG_VERSION"));

    let manager = PhpManager::new().context("Failed to init PHP manager")?;
    // The version the other commands would ask for here.
    let query = CleanServeConfig::load("cleanserve.json")
        .ok()
        .map(|c| c.engine.php)
        .or_else(|| {
            manager
                .is_installed(DEFAULT_PHP)
                .then(|| DEFAULT_PHP.to_string())
        })
        .or_else(|| manager.list_installed().pop());
    let php = query.as_deref().and_then(|q| find_dev_php(&manager, q));
    match (&php, &query) {
        (Some(php), _) if php.missing_modules.is_empty() => {
            println!("✓ PHP {} ({})", php.version, php.path.display());
        }
        (Some(php), _) => {
            println!(
                "✗ PHP {} is a minimal build: missing {}",
                php.version,
                php.missing_modules.join(", ")
            );
            println!(
                "  Place a full runtime in ~/.cleanserve/bin/php-{}/ (or rebuild the runtime with these extensions).",
                php.version.split('.').take(2).collect::<Vec<_>>().join(".")
            );
        }
        (None, Some(q)) => println!(
            "• PHP {} is not installed (downloaded on `cleanserve up`, or run `cleanserve update --php {}`)",
            q, q
        ),
        (None, None) => println!("• PHP: none installed yet (downloaded automatically on `cleanserve up`, or run `cleanserve update --php 8.4`)"),
    }

    match &php {
        None => println!("• Composer: checked once PHP is installed"),
        Some(php) => match resolve_php_for_composer(&php.path) {
            Some(ComposerPhp::Project) => println!("✓ Composer: composer.phar with the project PHP"),
            Some(ComposerPhp::Other { path, source }) => println!(
                "• Composer: composer.phar with {} {} (not the project PHP)",
                source,
                path.display()
            ),
            None => match ComposerTool::detect_external_backend() {
                Some(backend) => println!(
                    "• Composer: {} (not the project PHP)",
                    backend.describe()
                ),
                None => println!(
                    "✗ Composer unavailable (PHP lacks its extensions, no `composer` on PATH, Docker not running)"
                ),
            },
        },
    }

    if docker_available() {
        println!("✓ Docker is running (optional: stack services and Composer fallback)");
    } else {
        println!("• Docker not available (optional: only needed for `cleanserve stack` and as a Composer fallback)");
        println!("  Install it with: cleanserve setup docker");
    }

    Ok(())
}

pub fn run_setup_docker() -> anyhow::Result<()> {
    if docker_available() {
        println!("✓ Docker is already installed and running");
        return Ok(());
    }

    println!("Running Docker installer (may ask for your sudo password)...");
    // Run from a file, not via stdin: the installer's own commands may read stdin (prompts).
    let dir = tempfile::tempdir().context("Cannot create temporary directory")?;
    let script = dir.path().join("install-docker.sh");
    std::fs::write(&script, INSTALL_DOCKER_SH).context("Cannot write installer script")?;
    let status = Command::new("sh")
        .arg(&script)
        .status()
        .context("Failed to run the Docker installer")?;

    if !status.success() {
        anyhow::bail!(
            "Docker installation script failed. Install Docker manually: https://docs.docker.com/engine/install/"
        );
    }

    if docker_available() {
        println!("✓ Docker is ready");
    } else {
        println!("Docker was installed but the daemon is not reachable.");
        println!("Log out/in (docker group) or start the service, then run: cleanserve doctor");
    }

    Ok(())
}
