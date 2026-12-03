//! Host-owned, plugin-scoped disposable data cache.
//!
//! Guest code can address only its injected plugin identity plus a provider and
//! optional account. Keys are hashed and never become filesystem paths. This
//! namespace is separate from the application cache and from compiled Wasm
//! artifacts.

use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};
use md5::{Digest, Md5};

const MAX_CACHE_VALUE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_SEGMENT_BYTES: usize = 128;

static PLUGIN_DATA_CACHE: OnceLock<Arc<PluginDataCache>> = OnceLock::new();

pub(crate) struct PluginDataCache {
    root: PathBuf,
}

impl PluginDataCache {
    pub(crate) fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    pub(crate) fn get(
        &self,
        plugin_id: &str,
        provider_id: &str,
        account_id: Option<&str>,
        key: &str,
    ) -> Result<Option<Vec<u8>>> {
        let path = self.entry_path(plugin_id, provider_id, account_id, key)?;
        if fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
            return Ok(None);
        }
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).context("打开插件缓存失败"),
        };
        let metadata = file.metadata().context("读取插件缓存 metadata 失败")?;
        if !metadata.is_file() || metadata.len() > MAX_CACHE_VALUE_BYTES {
            return Ok(None);
        }
        let mut bytes = Vec::with_capacity(metadata.len() as usize);
        file.take(MAX_CACHE_VALUE_BYTES + 1)
            .read_to_end(&mut bytes)
            .context("读取插件缓存失败")?;
        if bytes.len() as u64 > MAX_CACHE_VALUE_BYTES {
            return Ok(None);
        }
        Ok(Some(bytes))
    }

    pub(crate) fn set(
        &self,
        plugin_id: &str,
        provider_id: &str,
        account_id: Option<&str>,
        key: &str,
        value: &[u8],
    ) -> Result<()> {
        if value.len() as u64 > MAX_CACHE_VALUE_BYTES {
            bail!("插件缓存值超过 {} bytes", MAX_CACHE_VALUE_BYTES);
        }
        let path = self.entry_path(plugin_id, provider_id, account_id, key)?;
        let parent = path.parent().context("插件缓存缺少父目录")?;
        ensure_safe_dir(&self.root, parent)?;
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let temp = parent.join(format!(".entry-{}-{nonce}.tmp", std::process::id()));
        let mut file = File::create(&temp).context("创建插件缓存临时文件失败")?;
        if let Err(error) = file.write_all(value).and_then(|_| file.sync_all()) {
            let _ = fs::remove_file(&temp);
            return Err(error).context("写入插件缓存失败");
        }
        drop(file);
        if let Err(error) = fs::rename(&temp, &path) {
            let _ = fs::remove_file(&temp);
            return Err(error).context("提交插件缓存失败");
        }
        Ok(())
    }

    pub(crate) fn delete(
        &self,
        plugin_id: &str,
        provider_id: &str,
        account_id: Option<&str>,
        key: &str,
    ) -> Result<bool> {
        let path = self.entry_path(plugin_id, provider_id, account_id, key)?;
        match fs::remove_file(&path) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error).context("删除插件缓存失败"),
        }
    }

    fn entry_path(
        &self,
        plugin_id: &str,
        provider_id: &str,
        account_id: Option<&str>,
        key: &str,
    ) -> Result<PathBuf> {
        let plugin = safe_segment(plugin_id, "plugin id")?;
        let provider = safe_segment(provider_id, "provider id")?;
        let account = match account_id {
            Some(account) => safe_segment(account, "account id")?,
            None => "_anonymous",
        };
        if key.is_empty() || key.len() > 4 * 1024 {
            bail!("插件缓存 key 长度无效");
        }
        let digest = Md5::digest(key.as_bytes());
        let name = format!("{}.bin", hex(&digest));
        Ok(self
            .root
            .join(plugin)
            .join("data")
            .join(provider)
            .join(account)
            .join(name))
    }
}

fn safe_segment<'a>(value: &'a str, label: &str) -> Result<&'a str> {
    if value.is_empty()
        || value.len() > MAX_SEGMENT_BYTES
        || value == "."
        || value == ".."
        || !value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_'))
    {
        bail!("插件缓存 {label} 包含非法路径字符");
    }
    Ok(value)
}

fn hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(HEX[(byte >> 4) as usize] as char);
        output.push(HEX[(byte & 0x0f) as usize] as char);
    }
    output
}

fn ensure_safe_dir(root: &Path, dir: &Path) -> Result<()> {
    fs::create_dir_all(root).context("创建插件缓存 root 失败")?;
    let canonical_root = fs::canonicalize(root).context("规范化插件缓存 root 失败")?;
    fs::create_dir_all(dir).context("创建插件缓存目录失败")?;
    if let Ok(metadata) = fs::symlink_metadata(dir)
        && metadata.file_type().is_symlink()
    {
        bail!("插件缓存目录不能是符号链接");
    }
    let canonical_dir = fs::canonicalize(dir).context("规范化插件缓存目录失败")?;
    if !canonical_dir.starts_with(&canonical_root) {
        bail!("插件缓存目录越出 root");
    }
    Ok(())
}

pub(crate) fn initialize(root: PathBuf) -> Arc<PluginDataCache> {
    PLUGIN_DATA_CACHE
        .get_or_init(|| Arc::new(PluginDataCache::new(root)))
        .clone()
}

pub(crate) fn global() -> Option<Arc<PluginDataCache>> {
    PLUGIN_DATA_CACHE.get().cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_cache_is_scoped_and_round_trips() {
        let root = std::env::temp_dir().join(format!(
            "yinqidao-plugin-data-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        let cache = PluginDataCache::new(root.clone());
        assert_eq!(
            cache
                .get("plugin", "provider", Some("account"), "k")
                .expect("get"),
            None
        );
        cache
            .set("plugin", "provider", Some("account"), "k", b"value")
            .expect("set");
        assert_eq!(
            cache
                .get("plugin", "provider", Some("account"), "k")
                .expect("get"),
            Some(b"value".to_vec())
        );
        assert_eq!(
            cache
                .get("other", "provider", Some("account"), "k")
                .expect("get"),
            None
        );
        assert!(
            cache
                .delete("plugin", "provider", Some("account"), "k")
                .expect("delete")
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn path_segments_cannot_escape_the_plugin_namespace() {
        let cache = PluginDataCache::new(std::env::temp_dir());
        assert!(cache.get("../plugin", "provider", None, "k").is_err());
        assert!(cache.get("plugin", "provider/../x", None, "k").is_err());
        assert!(cache.get("plugin", "provider", Some(".."), "k").is_err());
    }
}
