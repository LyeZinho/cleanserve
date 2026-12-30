use crate::commands::project_env::{ensure_dev_php, project_php_ini, DEFAULT_PHP};
use anyhow::Context;
use cleanserve_core::php_runtime::runtime_version;
use cleanserve_core::{cleanserve_home, ComposerTool};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub async fn run(args: Vec<String>, php_override: Option<String>) -> anyhow::Result<()> {
    let config_path = Path::new("cleanserve.json");
    let config = if config_path.exists() {
        Some(
            cleanserve_core::CleanServeConfig::load(config_path)
                .context("Failed to load cleanserve.json")?,
        )
    } else {
        None
    };

    // No cleanserve.json is fine: Composer runs with the default PHP, and
    // create-project initializes the new project automatically afterwards.
    let php_version = php_override
        .or_else(|| config.as_ref().map(|c| c.engine.php.clone()))
        .unwrap_or_else(|| DEFAULT_PHP.to_string());

    let runtime = ensure_dev_php(&php_version).await?;
    let project_root = std::env::current_dir().context("Failed to get current directory")?;

    let Some(composer_php) = resolve_php_for_composer(&runtime.path) else {
        // No PHP here can run Composer: try a Composer that brings its own PHP.
        let Some(backend) = ComposerTool::detect_external_backend() else {
            anyhow::bail!("{}", no_composer_php_message(&runtime.path, &php_version));
        };
        println!("🎼 Running Composer via {}", backend.describe());
        println!("📦 Command: composer {}\n", args.join(" "));
        let code = ComposerTool::run_external(&backend, &project_root, &args)
            .map_err(|e| anyhow::anyhow!(e))?;
        return finish(code, &args, &php_version).await;
    };
    let (php_path, version) = match composer_php {
        ComposerPhp::Project => (runtime.path, runtime.version),
        ComposerPhp::Other { path, source } => {
            println!(
                "⚠️  CleanServe PHP ({}) is missing Composer extensions: {}.",
                runtime.path.display(),
                missing_composer_extensions(&runtime.path).join(", ")
            );
            println!("   Using {} {} for this command.", source, path.display());
            println!(
                "   After php-runtimes releases new binaries: cleanserve update --php {}",
                php_version
            );
            let version = runtime_version(&path).unwrap_or_else(|| php_version.clone());
            (path, version)
        }
    };
    let composer_path = ensure_composer().await?;

    println!("🎼 Running Composer with PHP {}", version);
    println!("📦 Command: composer {}\n", args.join(" "));

    let php_bin_dir = php_path.parent().unwrap_or(Path::new("."));
    let path_env = prepend_path(php_bin_dir);

    let composer_home = cleanserve_home()
        .context("Failed to resolve CleanServe home")?
        .join("composer");
    std::fs::create_dir_all(&composer_home).ok();

    let mut cmd = Command::new(&php_path);
    if let Some(ini) = project_php_ini(&php_path, &version) {
        cmd.arg("-c").arg(ini);
    }
    let status = cmd
        .arg(&composer_path)
        .args(&args)
        .env("PATH", path_env)
        .env("PHP_BINARY", &php_path)
        .env("COMPOSER_HOME", &composer_home)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .context("Failed to execute composer")?;

    finish(status.code().unwrap_or(1), &args, &php_version).await
}

/// Propagate Composer's exit code (it already printed its own diagnostics) and, after a
/// successful `create-project`, set up CleanServe in the new directory.
async fn finish(code: i32, args: &[String], php_version: &str) -> anyhow::Result<()> {
    if code != 0 {
        std::process::exit(code);
    }

    if let Some(target) = create_project_target(args) {
        maybe_init_created_project(&target, php_version).await?;
    }

    Ok(())
}

async fn ensure_composer() -> anyhow::Result<PathBuf> {
    if let Some(existing) = find_composer() {
        return Ok(existing);
    }

    println!("📦 Composer not found. Downloading composer.phar (SHA-256 verified)...");
    let phar = ComposerTool::ensure_phar()
        .await
        .map_err(|e| anyhow::anyhow!(e))?;
    println!("✅ Composer ready at {}", phar.display());
    Ok(phar)
}

fn find_composer() -> Option<PathBuf> {
    let mut candidates = vec![PathBuf::from("composer.phar")];

    if let Ok(home) = cleanserve_home() {
        candidates.push(home.join("tools").join("composer.phar"));
    }

    if let Some(home) = dirs::home_dir() {
        candidates.push(home.join(".composer").join("composer.phar"));
        candidates.push(
            home.join(".composer")
                .join("vendor")
                .join("bin")
                .join("composer"),
        );
        candidates.push(home.join(".config").join("composer").join("composer.phar"));
    }

    for path in candidates {
        if path.is_file() {
            return Some(path);
        }
    }

    which("composer")
}

fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
        #[cfg(windows)]
        {
            let bat = dir.join(format!("{}.bat", name));
            if bat.is_file() {
                return Some(bat);
            }
            let exe = dir.join(format!("{}.exe", name));
            if exe.is_file() {
                return Some(exe);
            }
        }
    }
    None
}

/// Composer needs these even for `--version`. php-runtimes currently builds
/// with `--disable-all` and omits several of them.
const COMPOSER_REQUIRED_EXTS: &[&str] = &[
    "json",
    "phar",
    "hash",
    "filter",
    "mbstring",
    "openssl",
    "tokenizer",
    "ctype",
];

/// The PHP that runs `composer.phar`.
pub(crate) enum ComposerPhp {
    /// The project's own PHP (the one `php` and `up` use).
    Project,
    /// A stand-in, only when the project PHP cannot run Composer.
    Other { path: PathBuf, source: &'static str },
}

/// The project PHP when it has everything Composer needs, else `CLEANSERVE_COMPOSER_PHP`, else
/// the system PHP. `None` when none qualifies. Shared with `doctor` so both report the same.
pub(crate) fn resolve_php_for_composer(project_php: &Path) -> Option<ComposerPhp> {
    if php_has_composer_extensions(project_php) {
        return Some(ComposerPhp::Project);
    }

    let override_path = std::env::var_os("CLEANSERVE_COMPOSER_PHP").map(PathBuf::from);
    [
        (override_path, "CLEANSERVE_COMPOSER_PHP"),
        (which("php"), "system PHP"),
    ]
    .into_iter()
    .find_map(|(path, source)| {
        path.filter(|p| php_has_composer_extensions(p))
            .map(|path| ComposerPhp::Other { path, source })
    })
}

fn no_composer_php_message(managed: &Path, php_version: &str) -> String {
    format!(
        "This PHP build is missing extensions Composer needs: {}.\n\
         Install system PHP (e.g. pacman -S php), set CLEANSERVE_COMPOSER_PHP=/usr/bin/php, \
         install Composer (https://getcomposer.org/download/) or Docker (`cleanserve setup docker`).\n\
         Long-term: rebuild php-runtimes with phar enabled, then: cleanserve update --php {}",
        missing_composer_extensions(managed).join(", "),
        php_version
    )
}

fn php_has_composer_extensions(php_path: &Path) -> bool {
    missing_composer_extensions(php_path).is_empty()
}

fn missing_composer_extensions(php_path: &Path) -> Vec<&'static str> {
    let output = Command::new(php_path).arg("-m").output();
    let modules = match output {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).to_ascii_lowercase(),
        _ => return COMPOSER_REQUIRED_EXTS.to_vec(),
    };
    COMPOSER_REQUIRED_EXTS
        .iter()
        .copied()
        .filter(|ext| !modules.lines().any(|line| line.trim() == *ext))
        .collect()
}

fn prepend_path(dir: &Path) -> std::ffi::OsString {
    let mut dirs = vec![dir.to_path_buf()];
    if let Some(existing) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&existing));
    }
    std::env::join_paths(dirs).unwrap_or_else(|_| dir.as_os_str().to_os_string())
}

fn is_create_project(args: &[String]) -> bool {
    args.first().map(|s| s.as_str()) == Some("create-project")
}

fn create_project_target(args: &[String]) -> Option<PathBuf> {
    if !is_create_project(args) {
        return None;
    }

    let positionals = positional_after_command(args);
    if positionals.len() >= 2 {
        return Some(PathBuf::from(&positionals[1]));
    }
    if positionals.len() == 1 {
        let package = &positionals[0];
        let dir = package.rsplit('/').next().unwrap_or(package);
        return Some(PathBuf::from(dir));
    }
    None
}

fn positional_after_command(args: &[String]) -> Vec<String> {
    let mut positionals = Vec::new();
    let mut i = 1;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--" {
            positionals.extend(args[i + 1..].iter().cloned());
            break;
        }
        if arg.starts_with('-') {
            if arg.contains('=') || is_composer_flag_without_value(arg) {
                i += 1;
                continue;
            }
            i += 2;
            continue;
        }
        positionals.push(arg.clone());
        i += 1;
    }
    positionals
}

fn is_composer_flag_without_value(arg: &str) -> bool {
    matches!(
        arg,
        "--prefer-dist"
            | "--prefer-source"
            | "--prefer-install"
            | "--no-dev"
            | "--dev"
            | "--no-install"
            | "--no-security-blocking"
            | "--no-plugins"
            | "--no-scripts"
            | "--no-progress"
            | "--no-interaction"
            | "-n"
            | "--quiet"
            | "-q"
            | "-v"
            | "-vv"
            | "-vvv"
            | "--ansi"
            | "--no-ansi"
            | "--ignore-platform-reqs"
            | "--secure-http"
            | "--no-secure-http"
            | "--keep-vcs"
            | "--remove-vcs"
            | "--add-repository"
    )
}

async fn maybe_init_created_project(target: &Path, php_version: &str) -> anyhow::Result<()> {
    if !target.is_dir() {
        return Ok(());
    }
    if target.join("cleanserve.json").exists() {
        return Ok(());
    }

    let original = std::env::current_dir().context("Failed to get current directory")?;
    std::env::set_current_dir(target).with_context(|| {
        format!("Failed to enter created project {}", target.display())
    })?;
    let result = crate::commands::init::run(None, Some(php_version.to_string()), false).await;
    let _ = std::env::set_current_dir(original);
    result.context("Project created, but failed to run 'cleanserve init' in the new directory")?;

    println!(
        "\n✓ Initialized CleanServe in {}. Run:\n  cd {} && cleanserve up",
        target.display(),
        target.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dev_baseline_covers_what_composer_needs() {
        // Otherwise a runtime could be picked for `up`/`php` that `composer` then rejects.
        for ext in COMPOSER_REQUIRED_EXTS {
            assert!(
                cleanserve_core::php_runtime::DEV_BASELINE_MODULES.contains(ext),
                "{ext} missing from DEV_BASELINE_MODULES"
            );
        }
    }

    #[test]
    fn parses_create_project_directory() {
        let args = vec![
            "create-project".into(),
            "yiisoft/app".into(),
            "your_project".into(),
        ];
        assert_eq!(
            create_project_target(&args),
            Some(PathBuf::from("your_project"))
        );
    }

    #[test]
    fn parses_create_project_package_as_directory() {
        let args = vec!["create-project".into(), "yiisoft/app".into()];
        assert_eq!(
            create_project_target(&args),
            Some(PathBuf::from("app"))
        );
    }

    #[test]
    fn skips_composer_flags() {
        let args = vec![
            "create-project".into(),
            "--prefer-dist".into(),
            "-s".into(),
            "stable".into(),
            "yiisoft/app".into(),
            "blog".into(),
        ];
        assert_eq!(create_project_target(&args), Some(PathBuf::from("blog")));
    }
}
