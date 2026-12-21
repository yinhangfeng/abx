//! session 注册表的文件读写（`~/.cache/abx/sessions.json`）。

use std::fs;
use std::path::{Path, PathBuf};

use abx_core::registry::Registry;
use anyhow::{Context, Result};

use crate::sync::{unix_now, write_atomic};

/// 注册表文件存储：原子写、损坏容错。
#[derive(Debug, Clone)]
pub struct RegistryStore {
    path: PathBuf,
}

impl RegistryStore {
    /// 绑定到指定路径。
    #[must_use]
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    /// 注册表文件路径。
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 读取注册表：文件不存在返回空表；JSON 损坏时备份为 `*.bak.<ts>` 并返回空表。
    ///
    /// # Errors
    ///
    /// 读取文件或备份失败时返回错误。
    pub fn load(&self) -> Result<Registry> {
        let text = match fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Registry::new()),
            Err(err) => {
                return Err(err)
                    .with_context(|| format!("读取注册表失败: {}", self.path.display()));
            }
        };
        match Registry::parse(&text) {
            Ok(registry) => Ok(registry),
            Err(err) => {
                let backup = self.backup_path();
                let backup_note = match fs::rename(&self.path, &backup) {
                    Ok(()) => format!("已备份到 {}", backup.display()),
                    Err(rename_err) => format!("备份失败: {rename_err}"),
                };
                eprintln!(
                    "abx: 注册表 {} 损坏（{err}），{backup_note}；按空注册表继续",
                    self.path.display()
                );
                Ok(Registry::new())
            }
        }
    }

    /// 在进程间锁保护下原子保存注册表（文件 0600、目录 0700）。
    ///
    /// # Errors
    ///
    /// 获取锁、序列化或写入失败时返回错误。
    pub fn save(&self, registry: &Registry) -> Result<()> {
        let _guard = crate::lock::acquire_lock(&self.path, "session 注册表")?;
        self.save_unlocked(registry)
    }

    /// 在进程间锁保护下读取、修改并原子写回注册表。
    ///
    /// 适用于所有读改写场景，避免多个 `abw`/`abx watch`/`abx inject` 进程丢更新。
    ///
    /// # Errors
    ///
    /// 获取锁、读取、修改回调返回错误或写入失败时返回错误。
    pub fn update<T>(&self, update: impl FnOnce(&mut Registry) -> Result<T>) -> Result<T> {
        let _guard = crate::lock::acquire_lock(&self.path, "session 注册表")?;
        let mut registry = self.load()?;
        let out = update(&mut registry)?;
        self.save_unlocked(&registry)?;
        Ok(out)
    }

    fn save_unlocked(&self, registry: &Registry) -> Result<()> {
        let json = registry.to_json().map_err(|e| anyhow::anyhow!("{e}"))?;
        write_atomic(&self.path, &json)
    }

    fn backup_path(&self) -> PathBuf {
        let name = self.path.file_name().and_then(|n| n.to_str()).unwrap_or("sessions.json");
        let backup_name = format!("{name}.bak.{}", unix_now());
        self.path.parent().map_or_else(|| PathBuf::from(&backup_name), |dir| dir.join(&backup_name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use abx_core::registry::SessionKind;

    #[test]
    fn missing_file_loads_empty_registry() {
        let dir = tempfile::tempdir().unwrap();
        let store = RegistryStore::new(dir.path().join("cache/sessions.json"));
        let registry = store.load().unwrap();
        assert!(registry.is_empty());
    }

    #[test]
    fn save_then_load_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let store = RegistryStore::new(dir.path().join("cache/sessions.json"));
        let mut registry = Registry::new();
        registry.set("s1", SessionKind::Managed, true, 42);
        store.save(&registry).unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded, registry);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(store.path()).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn corrupted_file_is_backed_up_and_treated_as_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.json");
        fs::write(&path, "{ not valid json").unwrap();
        let store = RegistryStore::new(path.clone());
        let registry = store.load().unwrap();
        assert!(registry.is_empty());
        assert!(!path.exists());
        let backups: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains(".bak."))
            .collect();
        assert_eq!(backups.len(), 1);
    }

    #[test]
    fn concurrent_registry_updates_preserve_all_entries() {
        let dir = tempfile::tempdir().unwrap();
        let store = RegistryStore::new(dir.path().join("sessions.json"));
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let mut handles = Vec::new();
        for i in 0..8 {
            let store = store.clone();
            let barrier = std::sync::Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                store
                    .update(|registry| {
                        registry.set(&format!("s{i}"), SessionKind::Managed, true, 1);
                        Ok(())
                    })
                    .unwrap();
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }
        let registry = store.load().unwrap();
        for i in 0..8 {
            assert!(registry.get(&format!("s{i}")).is_some(), "缺少并发写入的 s{i}");
        }
    }
}
