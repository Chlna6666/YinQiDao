use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::{Component, Path, PathBuf},
    sync::{Arc, OnceLock, RwLock},
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::plugins::{
    AccountState, AuthMethod, PLUGIN_ABI_VERSION, PluginAccount, PluginCapability, PluginManifest,
    PluginServiceRouter, ProviderDescriptor,
};

pub const PLUGIN_PACKAGE_SCHEMA_VERSION: u32 = 1;
pub(crate) const PLUGIN_PACKAGE_FILE: &str = "plugin.toml";
const PLUGIN_ACCOUNT_STORE_SCHEMA_VERSION: u32 = 1;
const PLUGIN_ACCOUNT_STORE_FILE: &str = "plugin-accounts.json";
const MAX_IDENTIFIER_BYTES: usize = 128;
const MAX_MANIFEST_NAME_BYTES: usize = 256;
const MAX_PACKAGE_LOCALES: usize = 16;
const MAX_MANIFEST_VERSION_BYTES: usize = 128;
const MAX_MANIFEST_DESCRIPTION_BYTES: usize = 8 * 1_024;
const MAX_MANIFEST_HOMEPAGE_BYTES: usize = 2 * 1_024;
const MAX_PROVIDERS_PER_PLUGIN: usize = 64;
const MAX_PROVIDER_DISPLAY_NAME_BYTES: usize = 256;
const MAX_NETWORK_DOMAINS_PER_PLUGIN: usize = 128;
const MAX_NETWORK_DOMAIN_BYTES: usize = 255;
const MAX_NETWORK_DOMAIN_LABEL_BYTES: usize = 63;
const MAX_PERSISTED_PLUGIN_ACCOUNTS: usize = 4_096;
const MAX_ACCOUNT_ID_BYTES: usize = 512;
const MAX_ACCOUNT_TEXT_BYTES: usize = 8 * 1_024;

static PLUGIN_HOST: OnceLock<Arc<RwLock<PluginHostState>>> = OnceLock::new();

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct PluginPackageFile {
    #[serde(default = "default_package_schema_version")]
    pub(crate) package_schema: u32,
    pub(crate) component: String,
    #[serde(flatten)]
    pub(crate) manifest: PluginManifest,
    #[serde(default)]
    pub(crate) localizations: PackageLocalizations,
}

/// Presentation-only translations. Routing, capability, and permission data live in the manifest.
pub(crate) type PackageLocalizations = BTreeMap<egpui::manifest::LocaleId, PackageTranslation>;

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct PackageTranslation {
    pub(crate) name: Option<String>,
    pub(crate) description: Option<String>,
    #[serde(default)]
    pub(crate) providers: BTreeMap<String, ProviderTranslation>,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProviderTranslation {
    pub(crate) display_name: Option<String>,
    #[serde(default)]
    quality_labels: BTreeMap<String, String>,
}

pub(crate) fn localized_value<'a>(
    translations: &'a PackageLocalizations,
    mut locale: &str,
    find: impl Fn(&'a PackageTranslation) -> Option<&'a str>,
) -> Option<&'a str> {
    loop {
        if let Ok(id) = egpui::manifest::LocaleId::new(locale)
            && let Some(label) = translations.get(&id).and_then(&find)
        {
            return Some(label);
        }
        (locale, _) = locale.rsplit_once('-')?;
    }
}


fn default_package_schema_version() -> u32 {
    PLUGIN_PACKAGE_SCHEMA_VERSION
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InstalledPlugin {
    pub package_dir: PathBuf,
    pub component_path: PathBuf,
    pub manifest: PluginManifest,
    pub(crate) localizations: PackageLocalizations,
}

impl InstalledPlugin {
    pub(crate) fn display_name(&self, locale: &str) -> &str {
        localized_value(&self.localizations, locale, |translation| translation.name.as_deref())
            .unwrap_or(&self.manifest.name)
    }

    pub(crate) fn provider_display_name<'a>(&'a self, provider: &'a ProviderDescriptor, locale: &str) -> &'a str {
        localized_value(&self.localizations, locale, |translation| {
            translation.providers.get(&provider.id)?.display_name.as_deref()
        }).unwrap_or(&provider.display_name)
    }

    pub(crate) fn quality_profiles(&self, provider: &ProviderDescriptor, locale: &str) -> Vec<crate::plugin::abi::StreamQualityProfile> {
        provider.quality_profiles.iter().cloned().map(|mut profile| {
            if let Some(label) = localized_value(&self.localizations, locale, |translation| {
                translation.providers.get(&provider.id)?.quality_labels.get(&profile.id).map(String::as_str)
            }) {
                profile.label = label.to_owned();
            }
            profile
        }).collect()
    }

    pub fn provider(&self, provider_id: &str) -> Option<&ProviderDescriptor> {
        self.manifest
            .providers
            .iter()
            .find(|provider| provider.id == provider_id)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PluginLoadFailure {
    pub path: PathBuf,
    pub error: String,
}

#[derive(Clone, Debug, Default)]
pub struct PluginCatalog {
    root: PathBuf,
    plugins: Vec<InstalledPlugin>,
    failures: Vec<PluginLoadFailure>,
}

impl PluginCatalog {
    pub fn discover(root: PathBuf) -> Self {
        let mut catalog = Self {
            root: root.clone(),
            plugins: Vec::new(),
            failures: Vec::new(),
        };

        if let Err(error) = fs::create_dir_all(&root) {
            catalog.failures.push(PluginLoadFailure {
                path: root,
                error: format!("创建插件目录失败: {error}"),
            });
            return catalog;
        }

        let mut entries = match fs::read_dir(&root) {
            Ok(entries) => entries.filter_map(|entry| entry.ok()).collect::<Vec<_>>(),
            Err(error) => {
                catalog.failures.push(PluginLoadFailure {
                    path: root,
                    error: format!("读取插件目录失败: {error}"),
                });
                return catalog;
            }
        };
        entries.sort_by_key(|entry| entry.file_name());

        let mut plugin_ids = HashSet::new();
        for entry in entries {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if !file_type.is_dir() {
                continue;
            }

            let package_dir = entry.path();
            let descriptor_path = package_dir.join(PLUGIN_PACKAGE_FILE);
            if !descriptor_path.is_file() {
                continue;
            }

            match load_plugin_package(&package_dir, &descriptor_path) {
                Ok(plugin) => {
                    if plugin_ids.insert(plugin.manifest.id.clone()) {
                        catalog.plugins.push(plugin);
                    } else {
                        catalog.failures.push(PluginLoadFailure {
                            path: descriptor_path,
                            error: "插件 id 与已加载插件重复".into(),
                        });
                    }
                }
                Err(error) => catalog.failures.push(PluginLoadFailure {
                    path: descriptor_path,
                    error: format!("{error:#}"),
                }),
            }
        }

        catalog
            .plugins
            .sort_by(|left, right| left.manifest.id.cmp(&right.manifest.id));
        catalog
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn plugins(&self) -> &[InstalledPlugin] {
        &self.plugins
    }

    pub fn failures(&self) -> &[PluginLoadFailure] {
        &self.failures
    }

    pub fn plugin(&self, plugin_id: &str) -> Option<&InstalledPlugin> {
        self.plugins
            .iter()
            .find(|plugin| plugin.manifest.id == plugin_id)
    }

    pub fn provider(&self, plugin_id: &str, provider_id: &str) -> Option<&ProviderDescriptor> {
        self.plugin(plugin_id)?.provider(provider_id)
    }
}

pub(super) fn load_plugin_package(package_dir: &Path, descriptor_path: &Path) -> Result<InstalledPlugin> {
    let content = fs::read_to_string(descriptor_path)
        .with_context(|| format!("读取插件清单失败: {}", descriptor_path.display()))?;
    let package: PluginPackageFile = toml::from_str(&content)
        .with_context(|| format!("解析插件清单失败: {}", descriptor_path.display()))?;

    if package.package_schema != PLUGIN_PACKAGE_SCHEMA_VERSION {
        bail!(
            "不支持的 plugin.toml schema v{}，当前仅支持 v{}",
            package.package_schema,
            PLUGIN_PACKAGE_SCHEMA_VERSION
        );
    }
    validate_manifest(&package.manifest)?;
    validate_localizations(&package.manifest, &package.localizations)?;

    let package_dir_name = package_dir
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    if package_dir_name != package.manifest.id {
        bail!(
            "插件目录名必须与 manifest id 一致: directory={package_dir_name:?}, id={:?}",
            package.manifest.id
        );
    }

    let component = Path::new(&package.component);
    if component.as_os_str().is_empty()
        || component.is_absolute()
        || component.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        bail!("component 必须是插件目录内的相对路径");
    }
    if component.extension().and_then(|ext| ext.to_str()) != Some("wasm") {
        bail!("component 必须使用 .wasm 扩展名");
    }

    let canonical_package_dir = fs::canonicalize(package_dir)
        .with_context(|| format!("规范化插件目录失败: {}", package_dir.display()))?;
    let component_path = package_dir.join(component);
    if !component_path.is_file() {
        bail!("找不到插件 component: {}", component_path.display());
    }
    let canonical_component = fs::canonicalize(&component_path)
        .with_context(|| format!("规范化 component 路径失败: {}", component_path.display()))?;
    if !canonical_component.starts_with(&canonical_package_dir) {
        bail!("component 通过软链接逃逸出插件目录，已拒绝加载");
    }

    Ok(InstalledPlugin {
        package_dir: canonical_package_dir,
        component_path: canonical_component,
        manifest: package.manifest,
        localizations: package.localizations,
    })
}

pub(crate) fn validate_localizations(manifest: &PluginManifest, locales: &PackageLocalizations) -> Result<()> {
    if locales.len() > MAX_PACKAGE_LOCALES {
        bail!("too many plugin locales (max {MAX_PACKAGE_LOCALES})");
    }
    let invalid = |text: &str, max| text.trim().is_empty() || text.len() > max || text.contains('\0');
    for (locale, data) in locales {
        if data.name.as_deref().is_some_and(|s| invalid(s, MAX_MANIFEST_NAME_BYTES))
            || data.description.as_deref().is_some_and(|s| invalid(s, MAX_MANIFEST_DESCRIPTION_BYTES))
        {
            bail!("invalid localized plugin name or description for {locale}");
        }
        for (provider_id, labels) in &data.providers {
            let Some(provider) = manifest.providers.iter().find(|provider| provider.id == *provider_id) else {
                bail!("unknown localized provider {provider_id} for {locale}");
            };
            if labels.display_name.as_deref().is_some_and(|s| invalid(s, MAX_PROVIDER_DISPLAY_NAME_BYTES)) {
                bail!("invalid localized provider name for {provider_id} ({locale})");
            }
            for (id, label) in &labels.quality_labels {
                if invalid(label, 80) || !provider.quality_profiles.iter().any(|profile| profile.id == *id) {
                    bail!("invalid localized quality label {id} for {provider_id} ({locale})");
                }
            }
        }
    }
    Ok(())
}

fn validate_manifest(manifest: &PluginManifest) -> Result<()> {
    if !manifest.supports_host_abi() {
        bail!(
            "插件 ABI v{} 与 Host ABI v{} 不兼容",
            manifest.abi_version,
            PLUGIN_ABI_VERSION
        );
    }
    if !valid_identifier(&manifest.id) {
        bail!("manifest id 非法: {:?}", manifest.id);
    }
    if manifest.name.trim().is_empty()
        || manifest.name.len() > MAX_MANIFEST_NAME_BYTES
        || manifest.name.contains('\0')
    {
        bail!("manifest name 为空或超过 Host 文本上限");
    }
    if manifest.version.trim().is_empty()
        || manifest.version.len() > MAX_MANIFEST_VERSION_BYTES
        || manifest.version.contains('\0')
    {
        bail!("manifest version 为空或超过 Host 文本上限");
    }
    if manifest.description.len() > MAX_MANIFEST_DESCRIPTION_BYTES
        || manifest.description.contains('\0')
    {
        bail!("manifest description 超过 Host 文本上限或包含 NUL");
    }
    if let Some(homepage) = manifest.homepage.as_deref()
        && (homepage.trim().is_empty()
            || homepage.len() > MAX_MANIFEST_HOMEPAGE_BYTES
            || homepage.contains('\0'))
    {
        bail!("manifest homepage 为空或超过 Host 文本上限");
    }
    if manifest.providers.is_empty() {
        bail!("插件必须声明至少一个 provider");
    }
    if manifest.providers.len() > MAX_PROVIDERS_PER_PLUGIN {
        bail!("插件 provider 数量超过 {MAX_PROVIDERS_PER_PLUGIN} Host 上限");
    }
    if manifest.network_domains.len() > MAX_NETWORK_DOMAINS_PER_PLUGIN {
        bail!("插件 network domain 数量超过 {MAX_NETWORK_DOMAINS_PER_PLUGIN} Host 上限");
    }

    let mut provider_ids = HashSet::new();
    for provider in &manifest.providers {
        if !valid_identifier(&provider.id) {
            bail!("provider id 非法: {:?}", provider.id);
        }
        if !provider_ids.insert(provider.id.as_str()) {
            bail!("provider id 重复: {}", provider.id);
        }
        if provider.display_name.trim().is_empty()
            || provider.display_name.len() > MAX_PROVIDER_DISPLAY_NAME_BYTES
            || provider.display_name.contains('\0')
        {
            bail!(
                "provider {} 的 display_name 为空或超过 Host 文本上限",
                provider.id
            );
        }
        if provider.capabilities.is_empty() {
            bail!("provider {} 未声明任何 capability", provider.id);
        }

        let mut capabilities = HashSet::new();
        for capability in &provider.capabilities {
            if !capabilities.insert(*capability) {
                bail!(
                    "provider {} 重复声明 capability {capability:?}",
                    provider.id
                );
            }
        }
        if provider.liked_tracks_readable
            && !provider.capabilities.iter().any(|capability| {
                matches!(
                    capability,
                    PluginCapability::LikeSync | PluginCapability::MediaCollections
                )
            })
        {
            bail!(
                "provider {} 的只读红心声明缺少 LikeSync/MediaCollections 能力",
                provider.id
            );
        }
        if provider.quality_profiles.len() > 16 {
            bail!("provider {} 超过 16 个音质选项", provider.id);
        }
        if !provider.quality_profiles.is_empty()
            && !provider.capabilities.contains(&PluginCapability::Streaming)
        {
            bail!("provider {} 音质选项需要 streaming capability", provider.id);
        }
        let mut quality_ids = HashSet::new();
        for profile in &provider.quality_profiles {
            if !valid_identifier(&profile.id)
                || profile.id.len() > 64
                || profile.label.trim().is_empty()
                || profile.label.len() > 80
                || profile.label.contains('\0')
            {
                bail!("provider {} 音质档位 id/label 非法", provider.id);
            }
            if !quality_ids.insert(&profile.id) {
                bail!("provider {} 重复音质档位 {}", provider.id, profile.id);
            }
        }
        let mut auth_methods = HashSet::new();
        for method in &provider.auth_methods {
            let key = auth_method_key(*method);
            if !auth_methods.insert(key) {
                bail!("provider {} 重复声明 auth method {method:?}", provider.id);
            }
        }
        if !provider.auth_methods.is_empty()
            && !provider
                .capabilities
                .contains(&PluginCapability::Authentication)
        {
            bail!(
                "provider {} 声明了登录方式但缺少 authentication capability",
                provider.id
            );
        }
    }

    let mut domains = HashSet::new();
    for domain in &manifest.network_domains {
        if !valid_network_domain(domain) {
            bail!("network domain 非法: {domain:?}");
        }
        if !domains.insert(domain.to_ascii_lowercase()) {
            bail!("network domain 重复: {domain}");
        }
    }
    Ok(())
}

fn auth_method_key(method: AuthMethod) -> u8 {
    match method {
        AuthMethod::QrCode => 0,
        AuthMethod::BrowserOAuth => 1,
        AuthMethod::DeviceCode => 2,
        AuthMethod::CookieImport => 3,
        AuthMethod::CustomForm => 4,
    }
}

pub(crate) fn valid_identifier(value: &str) -> bool {
    let value = value.trim();
    !value.is_empty()
        && value.len() <= MAX_IDENTIFIER_BYTES
        && !value.starts_with('.')
        && !value.ends_with('.')
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'-' | b'_')
        })
}

fn valid_network_domain(value: &str) -> bool {
    let value = value.trim();
    if value.is_empty()
        || value.len() > MAX_NETWORK_DOMAIN_BYTES
        || value.contains("://")
        || value.contains('/')
        || value.contains('\\')
        || value.contains(':')
        || value.chars().any(char::is_whitespace)
    {
        return false;
    }

    let host = value.strip_prefix("*.").unwrap_or(value);
    !host.is_empty()
        && !host.starts_with('.')
        && !host.ends_with('.')
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= MAX_NETWORK_DOMAIN_LABEL_BYTES
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

#[derive(Clone, Debug)]
pub struct PluginAccountStore {
    path: PathBuf,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct PluginAccountStoreFile {
    schema_version: u32,
    #[serde(default)]
    accounts: Vec<PluginAccount>,
}

impl PluginAccountStore {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load(&self) -> Result<Vec<PluginAccount>> {
        if !self.path.exists() {
            return Ok(Vec::new());
        }
        let content = fs::read_to_string(&self.path)
            .with_context(|| format!("读取插件账号索引失败: {}", self.path.display()))?;
        let mut store: PluginAccountStoreFile = serde_json::from_str(&content)
            .with_context(|| format!("解析插件账号索引失败: {}", self.path.display()))?;
        if store.schema_version != PLUGIN_ACCOUNT_STORE_SCHEMA_VERSION {
            bail!(
                "不支持的插件账号索引版本 v{}，当前仅支持 v{}",
                store.schema_version,
                PLUGIN_ACCOUNT_STORE_SCHEMA_VERSION
            );
        }
        validate_accounts(&store.accounts)?;
        normalize_provider_defaults(&mut store.accounts);
        Ok(store.accounts)
    }

    pub fn save(&self, accounts: &[PluginAccount]) -> Result<()> {
        validate_accounts(accounts)?;
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("创建插件账号目录失败: {}", parent.display()))?;
        }
        let payload = serde_json::to_vec_pretty(&PluginAccountStoreFile {
            schema_version: PLUGIN_ACCOUNT_STORE_SCHEMA_VERSION,
            accounts: accounts.to_vec(),
        })
        .context("序列化插件账号索引失败")?;
        fs::write(&self.path, payload)
            .with_context(|| format!("写入插件账号索引失败: {}", self.path.display()))
    }
}

fn validate_accounts(accounts: &[PluginAccount]) -> Result<()> {
    if accounts.len() > MAX_PERSISTED_PLUGIN_ACCOUNTS {
        bail!(
            "插件账号数量超过 {} Host 上限",
            MAX_PERSISTED_PLUGIN_ACCOUNTS
        );
    }

    let mut identities = HashSet::new();
    for account in accounts {
        validate_account_shape(account)?;
        let identity = (
            account.plugin_id.clone(),
            account.provider_id.clone(),
            account.account_id.clone(),
        );
        if !identities.insert(identity) {
            bail!(
                "插件账号重复: {}/{}/{}",
                account.plugin_id,
                account.provider_id,
                account.account_id
            );
        }
    }
    Ok(())
}

fn validate_account_shape(account: &PluginAccount) -> Result<()> {
    if !valid_identifier(&account.plugin_id)
        || !valid_identifier(&account.provider_id)
        || account.account_id.trim().is_empty()
        || account.account_id.len() > MAX_ACCOUNT_ID_BYTES
        || account.account_id.contains('\0')
    {
        bail!(
            "插件账号标识非法: {}/{}/{}",
            account.plugin_id,
            account.provider_id,
            account.account_id
        );
    }
    let text_bytes = account
        .display_name
        .len()
        .saturating_add(account.avatar_url.as_ref().map_or(0, String::len));
    if text_bytes > MAX_ACCOUNT_TEXT_BYTES
        || account.display_name.contains('\0')
        || account
            .avatar_url
            .as_ref()
            .is_some_and(|value| value.contains('\0'))
    {
        bail!(
            "插件账号展示信息超过 {} bytes Host 上限或包含 NUL",
            MAX_ACCOUNT_TEXT_BYTES
        );
    }
    let mut capabilities = HashSet::with_capacity(account.capabilities.len());
    for capability in &account.capabilities {
        if !capabilities.insert(*capability) {
            bail!(
                "插件账号重复声明 capability: {}/{}/{capability:?}",
                account.plugin_id,
                account.provider_id
            );
        }
    }
    Ok(())
}

fn normalize_provider_defaults(accounts: &mut [PluginAccount]) {
    let mut winners = HashMap::<(String, String), usize>::new();
    for (index, account) in accounts.iter().enumerate() {
        if !account.is_default {
            continue;
        }
        let key = (account.plugin_id.clone(), account.provider_id.clone());
        match winners.get(&key).copied() {
            None => {
                winners.insert(key, index);
            }
            Some(previous) => {
                let previous_account = &accounts[previous];
                let current_wins = account.priority > previous_account.priority
                    || (account.priority == previous_account.priority
                        && account.account_id < previous_account.account_id);
                if current_wins {
                    winners.insert(key, index);
                }
            }
        }
    }

    for (index, account) in accounts.iter_mut().enumerate() {
        if account.is_default {
            let key = (account.plugin_id.clone(), account.provider_id.clone());
            account.is_default = winners.get(&key).copied() == Some(index);
        }
    }
}

#[derive(Clone, Debug)]
pub struct PluginHostState {
    catalog: PluginCatalog,
    router: PluginServiceRouter,
    account_store: PluginAccountStore,
    startup_errors: Vec<String>,
}

impl PluginHostState {
    pub fn load(base_dir: &Path) -> Self {
        let catalog = PluginCatalog::discover(base_dir.join("plugins"));
        let account_store = PluginAccountStore::new(base_dir.join(PLUGIN_ACCOUNT_STORE_FILE));
        let mut startup_errors = catalog
            .failures()
            .iter()
            .map(|failure| format!("{}: {}", failure.path.display(), failure.error))
            .collect::<Vec<_>>();

        let mut accounts = match account_store.load() {
            Ok(accounts) => accounts,
            Err(error) => {
                startup_errors.push(format!("插件账号索引加载失败: {error:#}"));
                Vec::new()
            }
        };
        accounts.retain(
            |account| match validate_account_against_catalog(&catalog, account) {
                Ok(()) => true,
                Err(error) => {
                    startup_errors.push(format!(
                        "忽略与当前插件 catalog 不兼容的账号 {}/{}/{}: {error:#}",
                        account.plugin_id, account.provider_id, account.account_id
                    ));
                    false
                }
            },
        );
        normalize_provider_defaults(&mut accounts);

        let mut router = PluginServiceRouter::default();
        for account in accounts {
            router.upsert_account(account);
        }

        Self {
            catalog,
            router,
            account_store,
            startup_errors,
        }
    }

    pub fn catalog(&self) -> &PluginCatalog {
        &self.catalog
    }

    pub fn router(&self) -> &PluginServiceRouter {
        &self.router
    }

    pub fn startup_errors(&self) -> &[String] {
        &self.startup_errors
    }

    pub fn upsert_account(&mut self, account: PluginAccount) -> Result<()> {
        validate_account_against_catalog(&self.catalog, &account)?;

        let mut accounts = self.router.accounts().to_vec();
        if account.is_default {
            for existing in &mut accounts {
                if existing.plugin_id == account.plugin_id
                    && existing.provider_id == account.provider_id
                {
                    existing.is_default = false;
                }
            }
        }
        if let Some(existing) = accounts.iter_mut().find(|existing| {
            existing.plugin_id == account.plugin_id
                && existing.provider_id == account.provider_id
                && existing.account_id == account.account_id
        }) {
            *existing = account;
        } else {
            accounts.push(account);
        }
        normalize_provider_defaults(&mut accounts);
        self.account_store.save(&accounts)?;
        self.replace_router_accounts(accounts);
        Ok(())
    }

    pub fn set_default_account(
        &mut self,
        plugin_id: &str,
        provider_id: &str,
        account_id: &str,
    ) -> Result<bool> {
        let mut accounts = self.router.accounts().to_vec();
        let mut found = false;
        let mut changed = false;
        for account in &mut accounts {
            if account.plugin_id == plugin_id && account.provider_id == provider_id {
                if account.account_id == account_id {
                    found = true;
                    if account.state == AccountState::LoggedOut {
                        bail!("无法将已注销的账号设为当前默认账号");
                    }
                    if !account.is_default {
                        account.is_default = true;
                        changed = true;
                    }
                } else if account.is_default {
                    account.is_default = false;
                    changed = true;
                }
            }
        }
        if !found {
            bail!("未找到指定插件账号: {plugin_id}/{provider_id}/{account_id}");
        }
        if !changed {
            return Ok(false);
        }
        normalize_provider_defaults(&mut accounts);
        self.account_store.save(&accounts)?;
        self.replace_router_accounts(accounts);
        Ok(true)
    }

    pub fn remove_account(
        &mut self,
        plugin_id: &str,
        provider_id: &str,
        account_id: &str,
    ) -> Result<bool> {
        let mut accounts = self.router.accounts().to_vec();
        let old_len = accounts.len();
        let mut removed_was_default = false;
        accounts.retain(|account| {
            let matches = account.plugin_id == plugin_id
                && account.provider_id == provider_id
                && account.account_id == account_id;
            if matches && account.is_default {
                removed_was_default = true;
            }
            !matches
        });
        if accounts.len() == old_len {
            return Ok(false);
        }
        if removed_was_default {
            if let Some(replacement) = accounts
                .iter_mut()
                .filter(|account| {
                    account.plugin_id == plugin_id && account.provider_id == provider_id
                })
                .max_by(|a, b| {
                    (a.state == AccountState::Authenticated)
                        .cmp(&(b.state == AccountState::Authenticated))
                        .then_with(|| a.priority.cmp(&b.priority))
                        .then_with(|| b.account_id.cmp(&a.account_id))
                })
            {
                replacement.is_default = true;
            }
        }
        normalize_provider_defaults(&mut accounts);
        self.account_store.save(&accounts)?;
        self.replace_router_accounts(accounts);
        Ok(true)
    }

    pub fn mark_account_state(
        &mut self,
        plugin_id: &str,
        provider_id: &str,
        account_id: &str,
        state: AccountState,
    ) -> Result<bool> {
        let mut accounts = self.router.accounts().to_vec();
        let Some(account) = accounts.iter_mut().find(|account| {
            account.plugin_id == plugin_id
                && account.provider_id == provider_id
                && account.account_id == account_id
        }) else {
            return Ok(false);
        };
        account.state = state;
        if state == AccountState::LoggedOut && account.is_default {
            account.is_default = false;
            if let Some(replacement) = accounts
                .iter_mut()
                .filter(|other| {
                    other.plugin_id == plugin_id
                        && other.provider_id == provider_id
                        && other.account_id != account_id
                        && other.state != AccountState::LoggedOut
                })
                .max_by(|a, b| {
                    (a.state == AccountState::Authenticated)
                        .cmp(&(b.state == AccountState::Authenticated))
                        .then_with(|| a.priority.cmp(&b.priority))
                        .then_with(|| b.account_id.cmp(&a.account_id))
                })
            {
                replacement.is_default = true;
            }
        }
        normalize_provider_defaults(&mut accounts);
        self.account_store.save(&accounts)?;
        self.replace_router_accounts(accounts);
        Ok(true)
    }

    fn replace_router_accounts(&mut self, accounts: Vec<PluginAccount>) {
        let mut router = PluginServiceRouter::default();
        for account in accounts {
            router.upsert_account(account);
        }
        self.router = router;
    }
}

fn validate_account_against_catalog(
    catalog: &PluginCatalog,
    account: &PluginAccount,
) -> Result<()> {
    validate_account_shape(account)?;
    let provider = catalog
        .provider(&account.plugin_id, &account.provider_id)
        .with_context(|| {
            format!(
                "账号引用了未安装的 provider: {}/{}",
                account.plugin_id, account.provider_id
            )
        })?;
    for capability in &account.capabilities {
        if !provider.capabilities.contains(capability) {
            bail!(
                "账号声明了 provider 未提供的 capability: {}/{}/{capability:?}",
                account.plugin_id,
                account.provider_id
            );
        }
    }
    Ok(())
}

pub fn initialize(base_dir: &Path) -> Arc<RwLock<PluginHostState>> {
    PLUGIN_HOST
        .get_or_init(|| Arc::new(RwLock::new(PluginHostState::load(base_dir))))
        .clone()
}

pub fn global() -> Option<Arc<RwLock<PluginHostState>>> {
    PLUGIN_HOST.get().cloned()
}

#[cfg(test)]
mod tests {
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let suffix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        std::env::temp_dir().join(format!("yinqidao-plugin-{name}-{suffix}"))
    }

    fn write_plugin(root: &Path, id: &str, component: &str) -> PathBuf {
        let package_dir = root.join(id);
        fs::create_dir_all(&package_dir).expect("package dir");
        fs::write(package_dir.join("provider.wasm"), b"\0asm").expect("wasm");
        let manifest = format!(
            r#"package_schema = 1
component = "{component}"
id = "{id}"
name = "Test Provider"
version = "0.1.0"
abi_version = 1
network_domains = ["api.example.com"]

[[providers]]
id = "test"
display_name = "Test"
capabilities = ["authentication", "search", "lyrics"]
auth_methods = ["qr_code"]
"#
        );
        fs::write(package_dir.join("plugin.toml"), manifest).expect("manifest");
        package_dir
    }

    fn manifest() -> PluginManifest {
        PluginManifest {
            id: "plugin.test".into(),
            name: "Test Provider".into(),
            version: "0.1.0".into(),
            abi_version: PLUGIN_ABI_VERSION,
            description: "test".into(),
            homepage: Some("https://example.com".into()),
            providers: vec![ProviderDescriptor {
                id: "test".into(),
                display_name: "Test".into(),
                capabilities: vec![PluginCapability::Search],
                auth_methods: Vec::new(),
                quality_profiles: Vec::new(),
                liked_tracks_readable: false,
            }],
            network_domains: vec!["api.example.com".into()],
        }
    }

    fn account(account_id: &str, priority: i32, is_default: bool) -> PluginAccount {
        PluginAccount {
            plugin_id: "plugin.test".into(),
            provider_id: "test".into(),
            account_id: account_id.into(),
            display_name: account_id.into(),
            avatar_url: None,
            state: AccountState::Authenticated,
            capabilities: vec![PluginCapability::Search, PluginCapability::Lyrics],
            priority,
            is_default,
        }
    }

    #[test]
    fn catalog_discovers_valid_manifest_without_loading_component() {
        let root = temp_dir("catalog");
        write_plugin(&root, "plugin.test", "provider.wasm");

        let catalog = PluginCatalog::discover(root.clone());
        assert!(catalog.failures().is_empty());
        assert_eq!(catalog.plugins().len(), 1);
        assert_eq!(catalog.plugins()[0].manifest.id, "plugin.test");
        assert!(
            catalog.plugins()[0]
                .component_path
                .ends_with("provider.wasm")
        );

        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn catalog_rejects_component_path_escape() {
        let root = temp_dir("escape");
        write_plugin(&root, "plugin.test", "../provider.wasm");
        fs::write(root.join("provider.wasm"), b"\0asm").expect("outside wasm");

        let catalog = PluginCatalog::discover(root.clone());
        assert!(catalog.plugins().is_empty());
        assert_eq!(catalog.failures().len(), 1);
        assert!(catalog.failures()[0].error.contains("相对路径"));

        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn manifest_has_bounded_metadata_and_contribution_counts() {
        let mut oversized_name = manifest();
        oversized_name.name = "x".repeat(MAX_MANIFEST_NAME_BYTES + 1);
        assert!(validate_manifest(&oversized_name).is_err());

        let mut too_many_providers = manifest();
        too_many_providers.providers = (0..=MAX_PROVIDERS_PER_PLUGIN)
            .map(|index| ProviderDescriptor {
                id: format!("provider{index}"),
                display_name: format!("Provider {index}"),
                capabilities: vec![PluginCapability::Search],
                auth_methods: Vec::new(),
                quality_profiles: Vec::new(),
                liked_tracks_readable: false,
            })
            .collect();
        assert!(validate_manifest(&too_many_providers).is_err());

        let mut too_many_domains = manifest();
        too_many_domains.network_domains = (0..=MAX_NETWORK_DOMAINS_PER_PLUGIN)
            .map(|index| format!("api{index}.example.com"))
            .collect();
        assert!(validate_manifest(&too_many_domains).is_err());

        assert!(!valid_network_domain(&format!(
            "{}.example.com",
            "a".repeat(MAX_NETWORK_DOMAIN_LABEL_BYTES + 1)
        )));
    }

    #[test]
    fn account_store_keeps_multiple_platform_accounts_and_one_default_per_provider() {
        let root = temp_dir("accounts");
        fs::create_dir_all(&root).expect("root");
        let store = PluginAccountStore::new(root.join(PLUGIN_ACCOUNT_STORE_FILE));
        let accounts = vec![account("b", 1, true), account("a", 10, true)];
        store.save(&accounts).expect("save");

        let restored = store.load().expect("load");
        assert_eq!(restored.len(), 2);
        assert!(
            restored
                .iter()
                .any(|account| account.account_id == "a" && account.is_default)
        );
        assert!(
            restored
                .iter()
                .any(|account| account.account_id == "b" && !account.is_default)
        );

        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn account_store_rejects_oversized_identity_and_duplicate_capabilities() {
        let mut oversized = account(&"a".repeat(MAX_ACCOUNT_ID_BYTES + 1), 0, true);
        assert!(validate_accounts(std::slice::from_ref(&oversized)).is_err());

        oversized.account_id = "valid".into();
        oversized.capabilities = vec![PluginCapability::Search, PluginCapability::Search];
        assert!(validate_accounts(std::slice::from_ref(&oversized)).is_err());
    }

    #[test]
    fn account_store_rejects_nul_display_metadata() {
        let mut invalid = account("valid", 0, true);
        invalid.display_name = "bad\0name".into();
        assert!(validate_accounts(std::slice::from_ref(&invalid)).is_err());

        invalid.display_name = "valid".into();
        invalid.avatar_url = Some("https://example.com/bad\0avatar".into());
        assert!(validate_accounts(std::slice::from_ref(&invalid)).is_err());
    }

    #[test]
    fn identifiers_have_a_host_length_budget() {
        assert!(valid_identifier("plugin.valid"));
        assert!(!valid_identifier(&"a".repeat(MAX_IDENTIFIER_BYTES + 1)));
    }

    #[test]
    fn host_restore_drops_accounts_with_stale_catalog_capabilities() {
        let root = temp_dir("stale-account-capability");
        let plugin_root = root.join("plugins");
        write_plugin(&plugin_root, "plugin.test", "provider.wasm");
        let store = PluginAccountStore::new(root.join(PLUGIN_ACCOUNT_STORE_FILE));
        let mut stale = account("stale", 0, true);
        stale.capabilities.push(PluginCapability::Artwork);
        store.save(&[stale]).expect("save stale account");

        let host = PluginHostState::load(&root);
        assert!(host.router().accounts().is_empty());
        assert!(
            host.startup_errors()
                .iter()
                .any(|error| error.contains("不兼容"))
        );

        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn host_persists_fused_accounts_without_storing_secrets() {
        let root = temp_dir("host");
        let plugin_root = root.join("plugins");
        write_plugin(&plugin_root, "plugin.test", "provider.wasm");
        let mut host = PluginHostState::load(&root);

        host.upsert_account(account("primary", 10, true))
            .expect("upsert");
        host.upsert_account(account("secondary", 5, false))
            .expect("upsert");
        assert_eq!(host.router().accounts().len(), 2);

        let restored = PluginHostState::load(&root);
        assert_eq!(restored.router().accounts().len(), 2);
        assert!(root.join(PLUGIN_ACCOUNT_STORE_FILE).is_file());

        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn netease_plugin_package_is_valid_and_has_all_extended_capabilities() {
        let manifest_path = PathBuf::from("plugins/netease/plugin.toml");
        assert!(
            manifest_path.is_file(),
            "plugins/netease/plugin.toml 必须存在"
        );
        let content = fs::read_to_string(&manifest_path).expect("read netease plugin.toml");
        let package =
            toml::from_str::<PluginPackageFile>(&content).expect("parse netease plugin.toml");
        assert_eq!(package.manifest.id, "io.yinqidao.netease");
        let provider = package
            .manifest
            .providers
            .iter()
            .find(|p| p.id == "netease")
            .expect("netease provider");
        assert!(
            provider
                .capabilities
                .contains(&PluginCapability::MediaCollections)
        );
        assert!(
            provider
                .capabilities
                .contains(&PluginCapability::UserProfile)
        );
        assert!(
            provider
                .capabilities
                .contains(&PluginCapability::Recommendations)
        );
        assert!(provider.capabilities.contains(&PluginCapability::Playlists));
        assert!(provider.auth_methods.contains(&AuthMethod::QrCode));
        assert!(provider.auth_methods.contains(&AuthMethod::CustomForm));
        assert!(provider.auth_methods.contains(&AuthMethod::CookieImport));
    }

    #[test]
    fn netease_plugin_catalog_discovery_and_host_state() {
        let root = temp_dir("netease-discovery");
        let plugin_dir = root.join("plugins").join("io.yinqidao.netease");
        fs::create_dir_all(&plugin_dir).expect("create plugin dir");

        let source_manifest = PathBuf::from("plugins/netease/plugin.toml");
        assert!(source_manifest.is_file());
        fs::copy(&source_manifest, plugin_dir.join("plugin.toml")).expect("copy plugin.toml");

        let wasm_file = PathBuf::from(
            "plugins/netease/target/wasm32-wasip2/release/yinqidao_netease_plugin.wasm",
        );
        if wasm_file.is_file() {
            fs::copy(&wasm_file, plugin_dir.join("provider.wasm")).expect("copy wasm");
        } else {
            fs::write(plugin_dir.join("provider.wasm"), b"\0asm").expect("stub wasm");
        }

        let host = PluginHostState::load(&root);
        assert_eq!(host.startup_errors(), &[] as &[String]);
        let plugin = host
            .catalog()
            .plugin("io.yinqidao.netease")
            .expect("plugin found");
        assert_eq!(plugin.manifest.name, "网易云音乐");
        let provider = plugin.provider("netease").expect("provider found");
        assert_eq!(provider.display_name, "网易云音乐");
        assert!(
            provider
                .capabilities
                .contains(&PluginCapability::MediaCollections)
        );
        assert!(provider.capabilities.contains(&PluginCapability::Playlists));
        assert!(provider.auth_methods.contains(&AuthMethod::QrCode));
        assert!(provider.auth_methods.contains(&AuthMethod::CustomForm));

        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn plugin_package_localization_falls_back_per_field() {
        let package: PluginPackageFile = toml::from_str(include_str!("../../../plugins/netease/plugin.toml")).unwrap();
        validate_localizations(&package.manifest, &package.localizations).unwrap();
        let plugin = InstalledPlugin {
            package_dir: PathBuf::new(), component_path: PathBuf::new(),
            manifest: package.manifest, localizations: package.localizations,
        };
        let provider = plugin.provider("netease").unwrap();
        assert_eq!(plugin.display_name("en-GB"), "NetEase Music");
        assert_eq!(plugin.display_name("zh-CN"), "网易云音乐");
        assert_eq!(plugin.provider_display_name(provider, "en-US"), "NetEase Music");
        let english = plugin.quality_profiles(provider, "en");
        assert_eq!(english[0].id, "standard");
        assert_eq!(english[0].label, "Standard · 128 kbps");
        assert_eq!(english[4].label, provider.quality_profiles[4].label); // untranslated Hi-Res
    }

    #[test]
    fn plugin_package_localization_cannot_invent_provider_or_quality_ids() {
        let mut package: PluginPackageFile = toml::from_str(include_str!("../../../plugins/qqmusic/plugin.toml")).unwrap();
        let locale = egpui::manifest::LocaleId::new("en").unwrap();
        package.localizations.get_mut(&locale).unwrap().providers.get_mut("qqmusic").unwrap()
            .quality_labels.insert("nonexistent".to_owned(), "Invalid".to_owned());
        assert!(validate_localizations(&package.manifest, &package.localizations).is_err());
    }

    #[test]
    fn host_set_default_account_and_removal_promotion() {
        let root = temp_dir("host-defaults");
        let plugin_root = root.join("plugins");
        write_plugin(&plugin_root, "plugin.test", "provider.wasm");
        let mut host = PluginHostState::load(&root);

        host.upsert_account(account("user_1", 10, true))
            .expect("upsert user_1");
        host.upsert_account(account("user_2", 5, false))
            .expect("upsert user_2");

        let accs = host.router().accounts();
        assert!(
            accs.iter()
                .any(|a| a.account_id == "user_1" && a.is_default)
        );
        assert!(
            accs.iter()
                .any(|a| a.account_id == "user_2" && !a.is_default)
        );

        // Switch default to user_2
        let changed = host
            .set_default_account("plugin.test", "test", "user_2")
            .expect("switch default");
        assert!(changed);

        let accs = host.router().accounts();
        assert!(
            accs.iter()
                .any(|a| a.account_id == "user_1" && !a.is_default)
        );
        assert!(
            accs.iter()
                .any(|a| a.account_id == "user_2" && a.is_default)
        );

        // When default user_2 is removed, user_1 is promoted to default
        let removed = host
            .remove_account("plugin.test", "test", "user_2")
            .expect("remove user_2");
        assert!(removed);

        let accs = host.router().accounts();
        assert_eq!(accs.len(), 1);
        assert!(
            accs.iter()
                .any(|a| a.account_id == "user_1" && a.is_default)
        );

        fs::remove_dir_all(root).expect("cleanup");
    }
}
