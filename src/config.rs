//! Configuration management for taws
//!
//! Stores user preferences in ~/.config/taws/config.yaml (XDG compliant)
//! Falls back to ~/.taws/config.yaml if XDG dirs not available

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use tracing::{debug, warn};

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// User configuration stored on disk
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Config {
    /// Last used AWS profile
    #[serde(default)]
    pub profile: Option<String>,

    /// Last used AWS region
    #[serde(default)]
    pub region: Option<String>,

    /// Last viewed resource type
    #[serde(default)]
    pub last_resource: Option<String>,

    /// Recently used regions (most recent first, max 6)
    #[serde(default)]
    pub recently_used_regions: Vec<String>,
}

impl Config {
    /// Load config from disk, or return default if not found
    pub fn load() -> Self {
        let path = Self::config_path();
        debug!("Loading config from {:?}", path);

        if path.exists() {
            match fs::read_to_string(&path) {
                Ok(contents) => match serde_yaml::from_str(&contents) {
                    Ok(config) => {
                        debug!("Config loaded successfully: {:?}", config);
                        return config;
                    }
                    Err(e) => {
                        warn!("Failed to parse config: {}", e);
                    }
                },
                Err(e) => {
                    warn!("Failed to read config: {}", e);
                }
            }
        } else {
            debug!("Config file does not exist, using defaults");
        }

        Self::default()
    }

    /// Save config to disk atomically
    pub fn save(&self) -> Result<()> {
        let path = Self::config_path();
        self.save_to(&path)
    }

    /// Save config to a specific path atomically via sibling temp file + fsync + rename
    fn save_to(&self, path: &Path) -> Result<()> {
        debug!("Saving config to {:?}", path);

        // Ensure parent directory exists
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        debug!("Creating parent directory: {:?}", parent);
        fs::create_dir_all(parent)?;

        let contents = serde_yaml::to_string(self)?;
        write_atomic(path, parent, contents.as_bytes())?;
        debug!("Config saved successfully: {:?}", self);

        Ok(())
    }

    /// Get the config file path
    /// Uses XDG config directory if available, otherwise ~/.taws/
    fn config_path() -> PathBuf {
        // Try XDG config dir first (e.g., ~/.config/taws/config.yaml)
        if let Some(config_dir) = dirs::config_dir() {
            return config_dir.join("taws").join("config.yaml");
        }

        // Fallback to home directory
        if let Some(home) = dirs::home_dir() {
            return home.join(".taws").join("config.yaml");
        }

        // Last resort: current directory
        PathBuf::from(".taws").join("config.yaml")
    }

    /// Update profile and save
    pub fn set_profile(&mut self, profile: &str) -> Result<()> {
        debug!("Setting profile to: {}", profile);
        self.profile = Some(profile.to_string());
        self.save()
    }

    /// Update region and save
    pub fn set_region(&mut self, region: &str) -> Result<()> {
        debug!("Setting region to: {}", region);
        self.region = Some(region.to_string());
        self.add_recent_region(region);
        self.save()
    }

    /// Add region to recently used list (most recent first, max 6)
    fn add_recent_region(&mut self, region: &str) {
        // Remove if already exists
        self.recently_used_regions.retain(|r| r != region);
        // Add to front
        self.recently_used_regions.insert(0, region.to_string());
        // Keep max 6
        self.recently_used_regions.truncate(6);
    }

    /// Get recently used regions for display (returns up to 6)
    pub fn get_recent_regions(&self) -> Vec<String> {
        self.recently_used_regions.clone()
    }

    /// Update last resource and save
    #[allow(dead_code)]
    pub fn set_last_resource(&mut self, resource: &str) -> Result<()> {
        self.last_resource = Some(resource.to_string());
        self.save()
    }

    /// Get effective profile (config -> env -> default)
    pub fn effective_profile(&self) -> String {
        // Priority: 1. Environment variable, 2. Config file, 3. Default
        std::env::var("AWS_PROFILE")
            .ok()
            .or_else(|| self.profile.clone())
            .unwrap_or_else(|| "default".to_string())
    }

    /// Get effective region (config -> env -> default)
    pub fn effective_region(&self) -> String {
        // Priority: 1. Environment variable, 2. Config file, 3. Default
        std::env::var("AWS_REGION")
            .ok()
            .or_else(|| std::env::var("AWS_DEFAULT_REGION").ok())
            .or_else(|| self.region.clone())
            .unwrap_or_else(|| "us-east-1".to_string())
    }
}

/// Write `bytes` to `path` atomically by writing to a unique sibling temp file,
/// syncing to disk, and renaming over `path`. Preserves existing file permissions
/// on Unix and removes the temp file on error.
fn write_atomic(path: &Path, parent: &Path, bytes: &[u8]) -> Result<()> {
    let existing_perms = fs::metadata(path).ok().map(|m| m.permissions());
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config.yaml");
    let pid = std::process::id();

    let (tmp_path, mut file) = loop {
        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".{file_name}.tmp.{pid}.{seq}"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(f) => break (candidate, f),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    };

    let write_res = (|| -> Result<()> {
        if let Some(perms) = existing_perms {
            file.set_permissions(perms)?;
        }
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();

    drop(file);

    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }

    if let Err(e) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(e.into());
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_config() {
        let config = Config::default();
        assert!(config.profile.is_none());
        assert!(config.region.is_none());
    }

    #[test]
    fn test_serialize_deserialize() {
        let config = Config {
            profile: Some("my-profile".to_string()),
            region: Some("eu-west-1".to_string()),
            last_resource: Some("ec2-instances".to_string()),
            recently_used_regions: vec!["eu-west-1".to_string(), "us-east-1".to_string()],
        };

        let yaml = serde_yaml::to_string(&config).unwrap();
        let parsed: Config = serde_yaml::from_str(&yaml).unwrap();

        assert_eq!(parsed.profile, config.profile);
        assert_eq!(parsed.region, config.region);
        assert_eq!(parsed.last_resource, config.last_resource);
        assert_eq!(parsed.recently_used_regions, config.recently_used_regions);
    }

    #[test]
    fn test_add_recent_region() {
        let mut config = Config::default();

        config.add_recent_region("us-east-1");
        assert_eq!(config.recently_used_regions, vec!["us-east-1"]);

        config.add_recent_region("eu-west-1");
        assert_eq!(config.recently_used_regions, vec!["eu-west-1", "us-east-1"]);

        // Adding existing region moves it to front
        config.add_recent_region("us-east-1");
        assert_eq!(config.recently_used_regions, vec!["us-east-1", "eu-west-1"]);

        // Max 6 regions
        config.add_recent_region("r1");
        config.add_recent_region("r2");
        config.add_recent_region("r3");
        config.add_recent_region("r4");
        config.add_recent_region("r5");
        assert_eq!(config.recently_used_regions.len(), 6);
        assert_eq!(config.recently_used_regions[0], "r5");
    }

    #[test]
    fn test_save_to_atomic_roundtrip_and_no_temp_leftovers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("config.yaml");

        let config = Config {
            profile: Some("prod".to_string()),
            region: Some("us-west-2".to_string()),
            last_resource: Some("s3-buckets".to_string()),
            recently_used_regions: vec!["us-west-2".to_string()],
        };
        config.save_to(&path).unwrap();

        let loaded: Config = serde_yaml::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(loaded.profile, config.profile);
        assert_eq!(loaded.region, config.region);

        let entries: Vec<_> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(entries, vec!["config.yaml"]);
    }

    #[cfg(unix)]
    #[test]
    fn test_save_to_preserves_existing_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");

        let mut config = Config {
            profile: Some("initial".to_string()),
            ..Config::default()
        };
        config.save_to(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

        config.profile = Some("updated".to_string());
        config.save_to(&path).unwrap();

        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let loaded: Config = serde_yaml::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(loaded.profile.as_deref(), Some("updated"));
    }
}
