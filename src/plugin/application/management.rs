use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, anyhow, bail};

use super::{
    abi::{AuthMethod, PluginCapability},
    component::gc,
    host::package_manager::PluginPackageManager,
    runtime_ports,
};

#[path = "management/builtin.rs"]
mod builtin;
pub(crate) use builtin::{
    BuiltinPlugin, BuiltinPluginStatus, authorize_builtin_plugin_network,
    builtin_plugin_network_domains, builtin_plugin_status, install_builtin_plugin,
};

#[path = "management/zip_import.rs"]
mod zip_import;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PluginSummary {
    pub plugin_id: String,
    pub name: String,
    pub version: String,
    pub enabled: bool,
    pub provider_count: usize,
    pub network_domain_count: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PluginImportSummary {
    pub plugin_id: String,
    pub version: String,
    pub updated_existing: bool,
    pub enabled: bool,
    pub provider_runtime_refresh_pending: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PluginCandidateProvider {
    pub id: String,
    pub display_name: String,
    pub capabilities: Vec<String>,
    pub auth_methods: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PluginInstallStatus {
    NewInstall,
    Upgrade { current_version: String },
    SameVersion { current_version: String },
    Downgrade { current_version: String },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PluginImportCandidate {
    pub source_path: PathBuf,
    pub package_dir: PathBuf,
    manifest_name: String,
    pub plugin_id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub homepage: Option<String>,
    pub component_file: String,
    pub component_bytes: u64,
    pub providers: Vec<PluginCandidateProvider>,
    pub network_domains: Vec<String>,
    pub install_status: PluginInstallStatus,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PluginGcOverview {
    pub sweep_seconds: u64,
    pub warm_instance_idle_seconds: u64,
    pub compiled_component_idle_seconds: u64,
    pub max_warm_instances_per_route: usize,
    pub max_warm_instances_total: usize,
    pub max_compiled_components: usize,
    pub max_disk_cache_bytes: u64,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PluginGcCollectionSummary {
    pub released_memory_resources: usize,
    pub removed_disk_buckets: usize,
    pub disk_bytes_before: u64,
    pub disk_bytes_after: u64,
}

fn manager() -> Result<std::sync::Arc<PluginPackageManager>> {
    super::host::package_manager::global().ok_or_else(|| anyhow!("插件包管理器尚未初始化"))
}

/// 按 Host 包变更 generation 缓存的来源显示名映射；列表/行渲染可每帧调用而不重复克隆目录。
pub fn provider_display_labels() -> std::collections::BTreeMap<String, String> {
    use std::sync::Mutex;
    type ProviderLabelCache = ((u64, &'static str), std::collections::BTreeMap<String, String>);
    static CACHE: std::sync::OnceLock<Mutex<Option<ProviderLabelCache>>> =
        std::sync::OnceLock::new();
    let revision = (runtime_ports::package_mutation_generation(), crate::i18n::locale_tag());
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = cache.lock()
        && let Some((cached_revision, labels)) = guard.as_ref()
        && *cached_revision == revision
    {
        return labels.clone();
    }
    let labels = provider_display_names().unwrap_or_default();
    if let Ok(mut guard) = cache.lock() {
        *guard = Some((revision, labels.clone()));
    }
    labels
}

/// Stream quality options are declared by the installed provider package,
/// not inferred from hardcoded names in UI or guessed from the current codec.
/// This uses the already-loaded Host catalog; no filesystem access on UI frames.
pub fn quality_profiles_for(
    plugin_id: &str,
    provider_id: &str,
) -> Vec<super::abi::StreamQualityProfile> {
    super::host::catalog::global()
        .and_then(|host| {
            host.read().ok().and_then(|host| {
                let plugin = host.catalog().plugin(plugin_id)?;
                Some(plugin.quality_profiles(plugin.provider(provider_id)?, crate::i18n::locale_tag()))
            })
        })
        .unwrap_or_default()
}

pub fn supports_like_sync(plugin_id: &str, provider_id: &str) -> bool {
    super::host::catalog::global().is_some_and(|host| {
        host.read().is_ok_and(|host| {
            host.catalog()
                .provider(plugin_id, provider_id)
                .is_some_and(|provider| {
                    provider
                        .capabilities
                        .contains(&super::abi::PluginCapability::LikeSync)
                })
        })
    })
}

/// 多来源 UI：provider_id → 来源显示名（来自已安装插件目录）。
/// 未安装/未知的 provider_id 由调用方回退为原始 id 显示。
pub fn provider_display_names() -> Result<std::collections::BTreeMap<String, String>> {
    let Some(runtime) = super::host::runtime::global() else {
        return Ok(std::collections::BTreeMap::new());
    };
    let catalog = runtime.catalog_snapshot()?;
    let mut names = std::collections::BTreeMap::new();
    for plugin in catalog.plugins() {
        for descriptor in &plugin.manifest.providers {
            names
                .entry(descriptor.id.clone())
                .or_insert_with(|| plugin.provider_display_name(descriptor, crate::i18n::locale_tag()).to_owned());
        }
    }
    Ok(names)
}

/// Resolve cached plugin rows against the current locale at paint time.
pub(crate) fn localized_plugin_name(plugin_id: &str, fallback: &str) -> String {
    super::host::catalog::global()
        .and_then(|host| {
            let host = host.read().ok()?;
            let plugin = host.catalog().plugin(plugin_id)?;
            Some(plugin.display_name(crate::i18n::locale_tag()).to_owned())
        })
        .unwrap_or_else(|| fallback.to_owned())
}

/// Resolve a provider label without modifying provider ids or provider-owned metadata.
pub(crate) fn localized_provider_name(plugin_id: &str, provider_id: &str, fallback: &str) -> String {
    super::host::catalog::global()
        .and_then(|host| {
            let host = host.read().ok()?;
            let plugin = host.catalog().plugin(plugin_id)?;
            Some(plugin.provider_display_name(plugin.provider(provider_id)?, crate::i18n::locale_tag()).to_owned())
        })
        .unwrap_or_else(|| fallback.to_owned())
}

pub fn list_installed() -> Result<Vec<PluginSummary>> {
    Ok(manager()?
        .list_installed()?
        .into_iter()
        .map(|plugin| PluginSummary {
            plugin_id: plugin.plugin_id,
            name: plugin.name,
            version: plugin.version,
            enabled: plugin.enabled,
            provider_count: plugin.provider_count,
            network_domain_count: plugin.network_domain_count,
        })
        .collect())
}

pub fn import_directory(path: &Path) -> Result<PluginImportSummary> {
    let manager = manager()?;
    let (result, refresh) = runtime_ports::coordinate_plugin_change(
        || manager.import_directory(path),
        |result| Some(result.plugin_id.clone()),
    )?;
    Ok(PluginImportSummary {
        plugin_id: result.plugin_id,
        version: result.version,
        updated_existing: result.updated_existing,
        enabled: result.enabled,
        provider_runtime_refresh_pending: refresh.provider_runtime_refresh_pending,
    })
}

/// Import exactly the WASM chosen during preflight. Cargo's output name does not
/// need to match the installed filename declared by plugin.toml.
pub fn import_candidate(candidate: &PluginImportCandidate) -> Result<PluginImportSummary> {
    // The source could change while the confirmation dialog is open.
    let current = inspect_plugin_file(&candidate.source_path)?;
    if current.plugin_id != candidate.plugin_id
        || current.manifest_name != candidate.manifest_name
        || current.version != candidate.version
        || current.component_file != candidate.component_file
        || current.component_bytes != candidate.component_bytes
    {
        bail!("插件文件在确认期间已更改，请重新选择并检查插件信息");
    }

    if current
        .source_path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
    {
        // Never import the preflight copy: the archive is extracted and verified
        // again after user confirmation, with a fresh bounded temporary directory.
        let extracted = zip_import::extract(&current.source_path)?;
        return import_directory(&extracted.package_dir);
    }
    if !current
        .source_path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("wasm"))
    {
        return import_directory(&current.package_dir);
    }

    // Do not copy the Cargo workspace, which may include an enormous target tree.
    let staged = stage_selected_wasm(&current)?;
    import_directory(&staged.package_dir)
}

/// Normalize the selected compiled WASM and its manifest without modifying build outputs.
fn stage_selected_wasm(candidate: &PluginImportCandidate) -> Result<StagedPluginDirectory> {
    if !super::host::catalog::valid_identifier(&candidate.plugin_id) {
        bail!("插件清单中的 id 非法");
    }
    let relative_component = Path::new(&candidate.component_file);
    if relative_component.is_absolute()
        || relative_component.as_os_str().is_empty()
        || relative_component.components().any(|c| {
            matches!(
                c,
                std::path::Component::ParentDir
                    | std::path::Component::RootDir
                    | std::path::Component::Prefix(_)
            )
        })
        || relative_component.extension().and_then(|ext| ext.to_str()) != Some("wasm")
    {
        bail!("插件清单中的 component 路径无效");
    }

    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "yinqidao-plugin-import-{}-{unique}",
        std::process::id()
    ));
    fs::create_dir(&root).with_context(|| format!("创建临时插件目录失败: {}", root.display()))?;
    let package_dir = root.join(&candidate.plugin_id);
    let staged = StagedPluginDirectory { root, package_dir };
    let component_destination = staged.package_dir.join(relative_component);
    if let Some(parent) = component_destination.parent() {
        fs::create_dir_all(parent).context("创建临时组件目录失败")?;
    }
    fs::copy(
        candidate
            .package_dir
            .join(super::host::catalog::PLUGIN_PACKAGE_FILE),
        staged
            .package_dir
            .join(super::host::catalog::PLUGIN_PACKAGE_FILE),
    )
    .context("复制插件清单失败")?;
    fs::copy(&candidate.source_path, component_destination).context("复制所选 WASM 组件失败")?;
    Ok(staged)
}

struct StagedPluginDirectory {
    root: PathBuf,
    package_dir: PathBuf,
}

impl Drop for StagedPluginDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

pub fn import_file(file_path: &Path) -> Result<PluginImportSummary> {
    let candidate = inspect_plugin_file(file_path)?;
    import_candidate(&candidate)
}

fn compare_versions(v1: &str, v2: &str) -> std::cmp::Ordering {
    let parse = |v: &str| -> Vec<u64> {
        v.trim_start_matches(['v', 'V'])
            .split('.')
            .filter_map(|part| part.split(['-', '+']).next().and_then(|p| p.parse().ok()))
            .collect()
    };
    let p1 = parse(v1);
    let p2 = parse(v2);
    if !p1.is_empty() && !p2.is_empty() {
        p1.cmp(&p2)
    } else {
        v1.cmp(v2)
    }
}

fn capability_display_name(cap: &PluginCapability) -> &'static str {
    match cap {
        PluginCapability::Authentication => "账号认证",
        PluginCapability::Search => "搜索",
        PluginCapability::Metadata => "元数据",
        PluginCapability::Lyrics => "歌词",
        PluginCapability::Artwork => "封面",
        PluginCapability::Streaming => "在线播放",
        PluginCapability::Playlists => "歌单管理",
        PluginCapability::MediaCollections => "合辑/专辑",
        PluginCapability::CloudLibrary => "云音乐库",
        PluginCapability::LikeSync => "红心同步",
        PluginCapability::Recommendations => "每日推荐",
        PluginCapability::PlaybackEvents => "播放上报",
        PluginCapability::UserProfile => "用户画像",
        PluginCapability::Recognition => "听歌识曲",
    }
}

fn auth_method_display_name(method: &AuthMethod) -> &'static str {
    match method {
        AuthMethod::QrCode => "二维码扫码",
        AuthMethod::CustomForm => "手机号/密码登录",
        AuthMethod::CookieImport => "Cookie 导入",
        AuthMethod::BrowserOAuth => "网页授权 (OAuth)",
        AuthMethod::DeviceCode => "设备码授权",
    }
}

pub fn inspect_plugin_file(file_path: &Path) -> Result<PluginImportCandidate> {
    let canonical = fs::canonicalize(file_path)
        .with_context(|| format!("读取插件文件路径失败: {}", file_path.display()))?;
    if canonical
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
    {
        // Extract only into a transient private directory, then use exactly the
        // existing manifest/component validation path, including the UI preview.
        let extracted = zip_import::extract(&canonical)?;
        let mut candidate = inspect_plugin_file(&extracted.package_dir)?;
        candidate.source_path = canonical.clone();
        candidate.package_dir = canonical;
        return Ok(candidate);
    }

    let (package_dir, manifest_path, chosen_component_path) = if canonical.is_dir() {
        let manifest = canonical.join(super::host::catalog::PLUGIN_PACKAGE_FILE);
        (canonical.clone(), manifest, None)
    } else {
        let parent = canonical
            .parent()
            .ok_or_else(|| anyhow!("无法解析插件文件所在目录"))?
            .to_path_buf();
        let extension = canonical
            .extension()
            .and_then(|ext| ext.to_str())
            .map(|ext| ext.to_ascii_lowercase())
            .unwrap_or_default();

        if extension == "toml" {
            (parent, canonical.clone(), None)
        } else if extension == "wasm" {
            let direct = parent.join(super::host::catalog::PLUGIN_PACKAGE_FILE);
            if direct.is_file() {
                (parent, direct, Some(canonical.clone()))
            } else {
                let mut current = parent.as_path();
                let mut found = None;
                for _ in 0..4 {
                    if let Some(p) = current.parent() {
                        let candidate = p.join(super::host::catalog::PLUGIN_PACKAGE_FILE);
                        if candidate.is_file() {
                            found = Some((p.to_path_buf(), candidate));
                            break;
                        }
                        current = p;
                    }
                }
                let (pkg_dir, manifest) = found.ok_or_else(|| {
                    anyhow!(
                        "未在所选 .wasm 文件同级或上级目录中找到 {} 清单文件。请确保插件包含清单文件与 WASM 组件。",
                        super::host::catalog::PLUGIN_PACKAGE_FILE
                    )
                })?;
                (pkg_dir, manifest, Some(canonical.clone()))
            }
        } else {
            bail!("不支持的文件类型（.{extension}）。请选择 .wasm 插件文件或 plugin.toml 清单");
        }
    };

    if !manifest_path.is_file() {
        bail!(
            "未找到插件清单 {}（查找路径: {}）",
            super::host::catalog::PLUGIN_PACKAGE_FILE,
            manifest_path.display()
        );
    }

    let manifest_content = fs::read_to_string(&manifest_path)
        .with_context(|| format!("读取插件清单失败: {}", manifest_path.display()))?;
    let package: super::host::catalog::PluginPackageFile = toml::from_str(&manifest_content)
        .with_context(|| format!("解析插件清单失败: {}", manifest_path.display()))?;

    use super::host::catalog::{localized_value, validate_localizations};
    validate_localizations(&package.manifest, &package.localizations)?;
    let locale = crate::i18n::locale_tag();
    let display_name = localized_value(&package.localizations, locale, |t| t.name.as_deref())
        .unwrap_or(&package.manifest.name)
        .to_owned();
    let description = localized_value(&package.localizations, locale, |t| t.description.as_deref())
        .unwrap_or(&package.manifest.description)
        .to_owned();

    if package.manifest.name.trim().is_empty() {
        bail!("插件清单中的 name 不能为空");
    }
    if package.manifest.version.trim().is_empty() {
        bail!("插件清单中的 version 不能为空");
    }

    // Validate component wasm file
    let component_path = package_dir.join(&package.component);
    // The explicitly selected compiled WASM wins over any stale provider.wasm.
    let resolved_component = if let Some(chosen) = chosen_component_path {
        chosen
    } else if component_path.is_file() {
        component_path
    } else {
        bail!(
            "找不到清单声明的插件组件: {}（查找路径: {}）",
            package.component,
            component_path.display()
        );
    };

    let comp_meta = fs::metadata(&resolved_component)
        .with_context(|| format!("读取插件组件失败: {}", resolved_component.display()))?;
    if comp_meta.len() < 4 {
        bail!("插件组件文件过小或已损坏: {}", resolved_component.display());
    }
    let mut header = [0u8; 4];
    let mut f = fs::File::open(&resolved_component)
        .with_context(|| format!("打开插件组件失败: {}", resolved_component.display()))?;
    f.read_exact(&mut header)
        .with_context(|| "读取插件组件魔数失败")?;
    if &header != b"\0asm" {
        bail!("所选文件不是有效的 WebAssembly 组件二进制（缺少 WASM 魔数）");
    }

    let installed = list_installed().unwrap_or_default();
    let existing = installed
        .iter()
        .find(|p| p.plugin_id == package.manifest.id);
    let install_status = match existing {
        None => PluginInstallStatus::NewInstall,
        Some(installed_plugin) => {
            match compare_versions(&package.manifest.version, &installed_plugin.version) {
                std::cmp::Ordering::Equal => PluginInstallStatus::SameVersion {
                    current_version: installed_plugin.version.clone(),
                },
                std::cmp::Ordering::Greater => PluginInstallStatus::Upgrade {
                    current_version: installed_plugin.version.clone(),
                },
                std::cmp::Ordering::Less => PluginInstallStatus::Downgrade {
                    current_version: installed_plugin.version.clone(),
                },
            }
        }
    };

    let providers = package
        .manifest
        .providers
        .iter()
        .map(|p| PluginCandidateProvider {
            id: p.id.clone(),
            display_name: localized_value(&package.localizations, locale, |t| {
                t.providers.get(&p.id)?.display_name.as_deref()
            }).unwrap_or(&p.display_name).to_owned(),
            capabilities: p
                .capabilities
                .iter()
                .map(capability_display_name)
                .map(String::from)
                .collect(),
            auth_methods: p
                .auth_methods
                .iter()
                .map(auth_method_display_name)
                .map(String::from)
                .collect(),
        })
        .collect();

    Ok(PluginImportCandidate {
        source_path: canonical,
        package_dir,
        plugin_id: package.manifest.id,
        manifest_name: package.manifest.name,
        name: display_name,
        version: package.manifest.version,
        description,
        homepage: package.manifest.homepage,
        component_file: package.component,
        component_bytes: comp_meta.len(),
        providers,
        network_domains: package.manifest.network_domains,
        install_status,
    })
}

pub fn set_enabled(plugin_id: &str, enabled: bool) -> Result<bool> {
    let manager = manager()?;
    let refresh_id = plugin_id.to_owned();
    let (changed, _refresh) = runtime_ports::coordinate_plugin_change(
        || manager.set_enabled(plugin_id, enabled),
        move |changed| changed.then_some(refresh_id),
    )?;
    Ok(changed)
}

pub fn uninstall(plugin_id: &str) -> Result<bool> {
    let manager = manager()?;
    let refresh_id = plugin_id.to_owned();
    let (removed, _refresh) = runtime_ports::coordinate_plugin_change(
        || manager.uninstall(plugin_id),
        move |removed| removed.then_some(refresh_id),
    )?;
    Ok(removed)
}

pub fn gc_overview() -> Option<PluginGcOverview> {
    let gc = gc::global()?;
    let policy = gc.policy();
    Some(PluginGcOverview {
        sweep_seconds: policy.sweep_interval.as_secs(),
        warm_instance_idle_seconds: policy.warm_instance_idle_ttl.as_secs(),
        compiled_component_idle_seconds: policy.compiled_component_idle_ttl.as_secs(),
        max_warm_instances_per_route: policy.max_warm_instances_per_route,
        max_warm_instances_total: policy.max_warm_instances_total,
        max_compiled_components: policy.max_compiled_components,
        max_disk_cache_bytes: policy.max_disk_cache_bytes,
    })
}

/// Manual Host maintenance hook for the settings diagnostics surface. This never invokes guest
/// code; it only collects Host-owned idle pools and compiled-cache buckets.
pub fn collect_host_resources_now() -> Result<PluginGcCollectionSummary> {
    let stats = gc::global()
        .ok_or_else(|| anyhow!("插件 Host GC 尚未初始化"))?
        .sweep_once()?;
    Ok(PluginGcCollectionSummary {
        released_memory_resources: stats.released_memory_resources,
        removed_disk_buckets: stats.removed_disk_buckets,
        disk_bytes_before: stats.disk_bytes_before,
        disk_bytes_after: stats.disk_bytes_after,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn import_file_rejects_unsupported_extension() {
        let temp = std::env::temp_dir().join(format!("yinqidao-test-file-{}", std::process::id()));
        fs::create_dir_all(&temp).expect("create temp");
        let txt = temp.join("test.txt");
        fs::write(&txt, "hello").expect("write txt");

        let err = import_file(&txt).expect_err("should reject txt");
        assert!(err.to_string().contains("不支持的文件类型"));

        let _ = fs::remove_dir_all(temp);
    }

    #[test]
    fn inspect_plugin_file_from_wasm_and_toml() {
        let temp =
            std::env::temp_dir().join(format!("yinqidao-test-inspect-{}", std::process::id()));
        fs::create_dir_all(&temp).expect("create temp");

        let toml_content = r#"
package_schema = 1
component = "provider.wasm"

id = "test-plugin"
name = "测试插件"
version = "1.0.0"
abi_version = 1
description = "这是一个测试插件"
network_domains = ["api.example.com"]

[[providers]]
id = "test-provider"
display_name = "测试服务"
capabilities = ["search", "lyrics"]
auth_methods = ["qr_code"]
"#;
        let toml_path = temp.join("plugin.toml");
        fs::write(&toml_path, toml_content).expect("write toml");

        let wasm_bytes = b"\0asm\x01\0\0\0";
        let wasm_path = temp.join("provider.wasm");
        fs::write(&wasm_path, wasm_bytes).expect("write wasm");

        // Inspect via wasm path
        let candidate_from_wasm = inspect_plugin_file(&wasm_path).expect("inspect wasm");
        assert_eq!(candidate_from_wasm.plugin_id, "test-plugin");
        assert_eq!(candidate_from_wasm.name, "测试插件");
        assert_eq!(candidate_from_wasm.version, "1.0.0");
        assert_eq!(candidate_from_wasm.description, "这是一个测试插件");
        assert_eq!(candidate_from_wasm.component_file, "provider.wasm");
        assert_eq!(candidate_from_wasm.component_bytes, 8);
        assert_eq!(candidate_from_wasm.network_domains, vec!["api.example.com"]);
        assert_eq!(candidate_from_wasm.providers.len(), 1);
        assert_eq!(candidate_from_wasm.providers[0].id, "test-provider");
        assert_eq!(candidate_from_wasm.providers[0].display_name, "测试服务");
        assert_eq!(
            candidate_from_wasm.providers[0].capabilities,
            vec!["搜索", "歌词"]
        );
        assert_eq!(
            candidate_from_wasm.providers[0].auth_methods,
            vec!["二维码扫码"]
        );

        // Inspect via toml path
        let candidate_from_toml = inspect_plugin_file(&toml_path).expect("inspect toml");
        assert_eq!(candidate_from_toml.plugin_id, "test-plugin");
        assert_eq!(candidate_from_toml.component_bytes, 8);

        // Cargo's filename is different from the installed component name.
        // The selected output must win even when a stale provider.wasm exists.
        let cargo_output = temp.join("target/wasm32-wasip2/release");
        fs::create_dir_all(&cargo_output).expect("create cargo output");
        let cargo_wasm = cargo_output.join("yinqidao_qqmusic_plugin.wasm");
        let newer_wasm = b"\0asm\x01\0\0\0extra";
        fs::write(&cargo_wasm, newer_wasm).expect("write cargo wasm");
        let renamed = inspect_plugin_file(&cargo_wasm).expect("accept compiled filename");
        assert_eq!(renamed.component_file, "provider.wasm");
        assert_eq!(renamed.component_bytes, newer_wasm.len() as u64);
        // Windows CI may return an 8.3 short temp path, whereas plugin inspection
        // canonicalizes it into an extended-length long path (\\\\?\\ prefix).
        assert_eq!(
            renamed.package_dir,
            fs::canonicalize(&temp).expect("canonical test package directory")
        );
        let staged = stage_selected_wasm(&renamed).expect("stage selected WASM");
        assert_eq!(
            fs::read(staged.package_dir.join("provider.wasm")).expect("staged component"),
            newer_wasm.to_vec()
        );
        assert!(staged.package_dir.join("plugin.toml").is_file());
        let stage_root = staged.root.clone();
        drop(staged);
        assert!(!stage_root.exists(), "temporary import must be cleaned up");

        // Corrupted wasm error check in isolated directory
        let bad_temp =
            std::env::temp_dir().join(format!("yinqidao-test-inspect-bad-{}", std::process::id()));
        fs::create_dir_all(&bad_temp).expect("create bad temp");
        let toml_corrupt = toml_content.replace("provider.wasm", "corrupt.wasm");
        fs::write(bad_temp.join("plugin.toml"), toml_corrupt).expect("write corrupt toml");
        let bad_wasm_path = bad_temp.join("corrupt.wasm");
        fs::write(&bad_wasm_path, b"not_wasm_binary").expect("write corrupt wasm");

        let err = inspect_plugin_file(&bad_wasm_path).expect_err("should reject bad wasm header");
        assert!(
            err.to_string()
                .contains("不是有效的 WebAssembly 组件二进制")
        );

        let _ = fs::remove_dir_all(temp);
        let _ = fs::remove_dir_all(bad_temp);
    }
}
