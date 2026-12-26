use std::io;
use std::path::Path;
use std::process::{Command, Stdio};

/// Only supply defaults to the children which map packs or compress new
/// history. An explicit config (including a smaller user budget) wins.
/// Never persist tuning in the source, target or global configuration.
#[derive(Clone, Copy, Default)]
pub(crate) struct PackDefaults {
    windows: bool,
    delta_bases: bool,
    threads: bool,
    delta_window: bool,
}

impl PackDefaults {
    pub fn read(repo: &Path) -> Self {
        let Ok(output) = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args([
                "config",
                "--name-only",
                "--get-regexp",
                r"^(core\.(packedgitlimit|packedgitwindowsize|deltabasecachelimit)|pack\.(threads|windowmemory))$",
            ])
            .output()
        else {
            return Self::default();
        };
        if !output.stderr.is_empty() || !matches!(output.status.code(), Some(0 | 1)) {
            return Self::default();
        }
        let keys = String::from_utf8_lossy(&output.stdout);
        let has = |key: &str| keys.lines().any(|line| line.eq_ignore_ascii_case(key));
        Self {
            windows: !has("core.packedgitlimit") && !has("core.packedgitwindowsize"),
            delta_bases: !has("core.deltabasecachelimit"),
            threads: !has("pack.threads"),
            delta_window: !has("pack.windowmemory"),
        }
    }

    pub fn apply_read_limits(self, cmd: &mut Command, limit_delta_bases: bool) {
        if self.windows {
            cmd.args([
                "-c",
                "core.packedGitWindowSize=32m",
                "-c",
                "core.packedGitLimit=192m",
            ]);
            // ID-only streams and GC can keep several pack readers alive at once.
            // Let Git size its own cache when it must reconstruct blob contents.
            if limit_delta_bases && self.delta_bases {
                cmd.args(["-c", "core.deltaBaseCacheLimit=32m"]);
            }
        }
    }

    pub fn apply_gc_limits(self, cmd: &mut Command) {
        self.apply_read_limits(cmd, true);
        if self.threads {
            let n = std::thread::available_parallelism().map_or(1, |n| n.get().min(4));
            cmd.arg("-c").arg(format!("pack.threads={n}"));
        }
        if self.delta_window {
            cmd.args(["-c", "pack.windowMemory=32m"]);
        }
    }
}

/// Git configuration settings relevant to sanity checks
///
/// This struct holds Git configuration values that affect how sanity checks
/// are performed, particularly for filesystem-specific validations and
/// remote repository information.
#[derive(Debug, Clone)]
pub struct GitConfig {
    /// Whether the filesystem is case-insensitive (core.ignorecase)
    ///
    /// When true, reference name conflict detection will check for
    /// case-insensitive conflicts that could cause issues on this filesystem.
    pub ignore_case: bool,

    /// Whether Unicode precomposition is enabled (core.precomposeunicode)
    ///
    /// When true, reference name conflict detection will check for
    /// Unicode normalization conflicts that could cause issues.
    pub precompose_unicode: bool,

    /// Origin remote URL (remote.origin.url)
    ///
    /// Contains the URL of the origin remote if configured. This can be used
    /// for additional validations or informational purposes in error messages.
    /// Currently stored for future use and completeness of Git configuration.
    #[allow(dead_code)] // Reserved for future validation features
    pub origin_url: Option<String>,
}

impl GitConfig {
    /// Read Git configuration from a repository
    ///
    /// Reads relevant Git configuration values that affect sanity check behavior.
    /// Uses defaults for missing keys and propagates read failures.
    ///
    /// # Arguments
    ///
    /// * `repo_path` - Path to the Git repository
    ///
    /// # Returns
    ///
    /// Returns a `GitConfig` struct with configuration values, using defaults
    /// for missing keys.
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use std::path::Path;
    /// use filter_repo_rs::git_config::GitConfig;
    ///
    /// let config = GitConfig::read_from_repo(Path::new(".")).unwrap();
    /// if config.ignore_case {
    ///     println!("Case-insensitive filesystem detected");
    /// }
    /// ```
    pub fn read_from_repo(repo_path: &Path) -> io::Result<Self> {
        let ignore_case = Self::get_bool_config(repo_path, "core.ignorecase")?.unwrap_or(false);

        let precompose_unicode =
            Self::get_bool_config(repo_path, "core.precomposeunicode")?.unwrap_or(false);

        let origin_url = Self::get_string_config(repo_path, "remote.origin.url")?;

        Ok(GitConfig {
            ignore_case,
            precompose_unicode,
            origin_url,
        })
    }

    /// Get a boolean configuration value from Git
    ///
    /// Retrieves a boolean configuration value using `git config --bool`.
    /// Returns `None` if the configuration key doesn't exist.
    ///
    /// # Arguments
    ///
    /// * `repo_path` - Path to the Git repository
    /// * `key` - Git configuration key (e.g., "core.ignorecase")
    ///
    /// # Returns
    ///
    /// * `Ok(Some(true))` - Configuration is set to true
    /// * `Ok(Some(false))` - Configuration is set to false  
    /// * `Ok(None)` - Configuration key doesn't exist
    /// * `Err(_)` - IO error occurred
    pub fn get_bool_config(repo_path: &Path, key: &str) -> io::Result<Option<bool>> {
        let output = Command::new("git")
            .arg("-C")
            .arg(repo_path)
            .arg("config")
            .arg("--get")
            .arg("--bool")
            .arg(key)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()?;

        if !output.status.success() {
            if output.status.code() == Some(1) && output.stderr.is_empty() {
                // A missing key has no diagnostic.
                return Ok(None);
            }

            let stderr_message = String::from_utf8_lossy(&output.stderr);
            let stderr_trimmed = stderr_message.trim();
            let message = if stderr_trimmed.is_empty() {
                format!(
                    "failed to read git config '{}': git exited with status {}",
                    key, output.status
                )
            } else {
                format!("failed to read git config '{}': {}", key, stderr_trimmed)
            };

            return Err(io::Error::other(message));
        }

        let value = String::from_utf8_lossy(&output.stdout)
            .trim()
            .to_lowercase();
        match value.as_str() {
            "true" => Ok(Some(true)),
            "false" => Ok(Some(false)),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Invalid git config boolean for {key}"),
            )),
        }
    }

    /// Get a string configuration value from Git
    ///
    /// Retrieves a string configuration value using `git config`.
    /// Returns `None` if the configuration key doesn't exist or is empty.
    ///
    /// # Arguments
    ///
    /// * `repo_path` - Path to the Git repository
    /// * `key` - Git configuration key (e.g., "remote.origin.url")
    ///
    /// # Returns
    ///
    /// * `Ok(Some(value))` - Configuration contains a non-empty value
    /// * `Ok(None)` - Configuration key doesn't exist or is empty
    /// * `Err(_)` - IO error occurred
    pub fn get_string_config(repo_path: &Path, key: &str) -> io::Result<Option<String>> {
        let output = Command::new("git")
            .arg("-C")
            .arg(repo_path)
            .arg("config")
            .arg("--get")
            .arg(key)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()?;

        if !output.status.success() {
            if output.status.code() == Some(1) && output.stderr.is_empty() {
                // A missing key has no diagnostic.
                return Ok(None);
            }

            let stderr_message = String::from_utf8_lossy(&output.stderr);
            let stderr_trimmed = stderr_message.trim();
            let message = if stderr_trimmed.is_empty() {
                format!(
                    "failed to read git config '{}': git exited with status {}",
                    key, output.status
                )
            } else {
                format!("failed to read git config '{}': {}", key, stderr_trimmed)
            };

            return Err(io::Error::other(message));
        }

        let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if value.is_empty() {
            Ok(None)
        } else {
            Ok(Some(value))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use tempfile::TempDir;

    fn create_test_repo() -> io::Result<TempDir> {
        let temp_dir = TempDir::new()?;

        // Initialize git repository
        let output = Command::new("git")
            .arg("init")
            .current_dir(temp_dir.path())
            .output()?;

        if !output.status.success() {
            return Err(io::Error::other("Failed to initialize test git repository"));
        }

        Ok(temp_dir)
    }

    fn set_git_config(repo_path: &Path, key: &str, value: &str) -> io::Result<()> {
        let output = Command::new("git")
            .arg("-C")
            .arg(repo_path)
            .arg("config")
            .arg(key)
            .arg(value)
            .output()?;

        if !output.status.success() {
            return Err(io::Error::other(format!(
                "Failed to set git config {}={}",
                key, value
            )));
        }

        Ok(())
    }

    #[test]
    fn test_get_bool_config_true() -> io::Result<()> {
        let temp_repo = create_test_repo()?;
        set_git_config(temp_repo.path(), "core.ignorecase", "true")?;

        let result = GitConfig::get_bool_config(temp_repo.path(), "core.ignorecase")?;
        assert_eq!(result, Some(true));

        Ok(())
    }

    #[test]
    fn test_get_bool_config_false() -> io::Result<()> {
        let temp_repo = create_test_repo()?;
        set_git_config(temp_repo.path(), "core.ignorecase", "false")?;

        let result = GitConfig::get_bool_config(temp_repo.path(), "core.ignorecase")?;
        assert_eq!(result, Some(false));

        Ok(())
    }

    #[test]
    fn test_get_bool_config_missing() -> io::Result<()> {
        let temp_repo = create_test_repo()?;

        let result = GitConfig::get_bool_config(temp_repo.path(), "nonexistent.key")?;
        assert_eq!(result, None);

        Ok(())
    }

    #[test]
    fn test_get_string_config_exists() -> io::Result<()> {
        let temp_repo = create_test_repo()?;
        set_git_config(
            temp_repo.path(),
            "remote.origin.url",
            "https://github.com/example/repo.git",
        )?;

        let result = GitConfig::get_string_config(temp_repo.path(), "remote.origin.url")?;
        assert_eq!(
            result,
            Some("https://github.com/example/repo.git".to_string())
        );

        Ok(())
    }

    #[test]
    fn test_get_string_config_missing() -> io::Result<()> {
        let temp_repo = create_test_repo()?;

        let result = GitConfig::get_string_config(temp_repo.path(), "remote.origin.url")?;
        assert_eq!(result, None);

        Ok(())
    }

    #[test]
    fn test_read_from_repo_with_all_configs() -> io::Result<()> {
        let temp_repo = create_test_repo()?;
        set_git_config(temp_repo.path(), "core.ignorecase", "true")?;
        set_git_config(temp_repo.path(), "core.precomposeunicode", "false")?;
        set_git_config(
            temp_repo.path(),
            "remote.origin.url",
            "https://github.com/example/repo.git",
        )?;

        let config = GitConfig::read_from_repo(temp_repo.path())?;

        assert!(config.ignore_case);
        assert!(!config.precompose_unicode);
        assert_eq!(
            config.origin_url,
            Some("https://github.com/example/repo.git".to_string())
        );

        Ok(())
    }

    #[test]
    fn test_read_from_repo_with_defaults() -> io::Result<()> {
        let temp_repo = create_test_repo()?;

        let config = GitConfig::read_from_repo(temp_repo.path())?;

        // Note: core.ignorecase and core.precomposeunicode may be automatically
        // configured by Git depending on the filesystem. We just verify that we
        // can read the config without error and that missing configs fall back
        // to the same value we would obtain directly from git-config. We also
        // ensure that unspecified string configs return None.
        let expected_precompose =
            GitConfig::get_bool_config(temp_repo.path(), "core.precomposeunicode")?
                .unwrap_or(false);
        assert_eq!(config.precompose_unicode, expected_precompose);
        assert_eq!(config.origin_url, None);

        Ok(())
    }

    #[test]
    fn test_read_from_repo_partial_configs() -> io::Result<()> {
        let temp_repo = create_test_repo()?;
        set_git_config(temp_repo.path(), "core.ignorecase", "true")?;
        // Don't set precomposeunicode or origin.url

        let config = GitConfig::read_from_repo(temp_repo.path())?;

        let expected_precompose =
            GitConfig::get_bool_config(temp_repo.path(), "core.precomposeunicode")?
                .unwrap_or(false);

        assert!(config.ignore_case);
        assert_eq!(config.precompose_unicode, expected_precompose);
        assert_eq!(config.origin_url, None); // default

        Ok(())
    }

    #[test]
    fn process_defaults_never_override_an_explicit_pack_budget() {
        let repo = create_test_repo().unwrap();
        set_git_config(repo.path(), "core.packedGitLimit", "16m").unwrap();
        set_git_config(repo.path(), "pack.threads", "1").unwrap();
        set_git_config(repo.path(), "pack.windowMemory", "2m").unwrap();
        let mut cmd = Command::new("git");
        PackDefaults::read(repo.path()).apply_gc_limits(&mut cmd);
        assert_eq!(cmd.get_args().count(), 0);
    }
}
