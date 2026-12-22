//! Credential storage: GNOME Keyring (Secret Service via `oo7`) with `0600` TOML fallback
//! in `~/.config/couch/secrets.toml`.

use anyhow::{Context, Result};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

const SERVICE_APP: &str = "io.github.couch_iptv.Couch";

pub struct SecretStore {
    fallback_path: PathBuf,
}

impl Default for SecretStore {
    fn default() -> Self {
        let base = dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("/tmp"))
            .join("couch");
        Self {
            fallback_path: base.join("secrets.toml"),
        }
    }
}

impl SecretStore {
    pub fn with_fallback_path(path: PathBuf) -> Self {
        Self {
            fallback_path: path,
        }
    }

    /// Store a secret in GNOME Keyring, falling back to `0600` TOML if Secret Service is unavailable.
    pub async fn set_secret(&self, key: &str, value: &str) -> Result<()> {
        if let Ok(keyring) = oo7::Keyring::new().await {
            let attrs: &[(&str, &str)] = &[("app", SERVICE_APP), ("key", key)];
            if keyring
                .create_item(&format!("Couch: {}", key), &attrs, value.as_bytes(), true)
                .await
                .is_ok()
            {
                return Ok(());
            }
        }
        self.set_fallback(key, value)
    }

    /// Retrieve a secret from GNOME Keyring or fallback file.
    pub async fn get_secret(&self, key: &str) -> Result<Option<String>> {
        if let Ok(keyring) = oo7::Keyring::new().await {
            let attrs: &[(&str, &str)] = &[("app", SERVICE_APP), ("key", key)];
            if let Ok(items) = keyring.search_items(&attrs).await {
                if let Some(item) = items.first() {
                    if let Ok(secret) = item.secret().await {
                        if let Ok(s) = String::from_utf8(secret.as_bytes().to_vec()) {
                            return Ok(Some(s));
                        }
                    }
                }
            }
        }
        self.get_fallback(key)
    }

    /// Delete a secret from both GNOME Keyring and fallback file.
    pub async fn delete_secret(&self, key: &str) -> Result<()> {
        if let Ok(keyring) = oo7::Keyring::new().await {
            let attrs: &[(&str, &str)] = &[("app", SERVICE_APP), ("key", key)];
            let _ = keyring.delete(&attrs).await;
        }
        self.delete_fallback(key)
    }

    pub fn set_fallback(&self, key: &str, value: &str) -> Result<()> {
        if let Some(parent) = self.fallback_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut map = self.load_fallback_map()?;
        map.insert(key.to_string(), value.to_string());
        self.save_fallback_map(&map)
    }

    pub fn get_fallback(&self, key: &str) -> Result<Option<String>> {
        let map = self.load_fallback_map()?;
        Ok(map.get(key).cloned())
    }

    pub fn delete_fallback(&self, key: &str) -> Result<()> {
        let mut map = self.load_fallback_map()?;
        map.remove(key);
        if self.fallback_path.exists() {
            self.save_fallback_map(&map)?;
        }
        Ok(())
    }

    fn load_fallback_map(&self) -> Result<BTreeMap<String, String>> {
        if !self.fallback_path.exists() {
            return Ok(BTreeMap::new());
        }
        let text = fs::read_to_string(&self.fallback_path)?;
        let map: BTreeMap<String, String> = toml::from_str(&text).unwrap_or_default();
        Ok(map)
    }

    fn save_fallback_map(&self, map: &BTreeMap<String, String>) -> Result<()> {
        let content = toml::to_string_pretty(map)?;
        fs::write(&self.fallback_path, content)
            .with_context(|| format!("writing fallback secrets to {:?}", self.fallback_path))?;
        let perms = fs::Permissions::from_mode(0o600);
        fs::set_permissions(&self.fallback_path, perms)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_file_uses_0600_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secrets.toml");
        let store = SecretStore::with_fallback_path(path.clone());
        store.set_fallback("xtream_1", "super_secret_pw").unwrap();
        assert_eq!(
            store.get_fallback("xtream_1").unwrap().as_deref(),
            Some("super_secret_pw")
        );
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        store.delete_fallback("xtream_1").unwrap();
        assert_eq!(store.get_fallback("xtream_1").unwrap(), None);
    }
}
