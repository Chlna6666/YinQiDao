//! One-click opt-in for authenticated build-time packages. No runtime path or URL is trusted.
use std::{fs, str};

use anyhow::{Context, Result, anyhow, ensure};

use super::{PluginImportSummary, StagedPluginDirectory, manager, runtime_ports};
use crate::plugin::host::{catalog::PluginPackageFile, package_manager::PluginPackageManager};

include!(concat!(env!("OUT_DIR"), "/builtin_plugins.rs"));

const NETEASE_MANIFEST: &[u8] = include_bytes!("../../../../plugins/netease/plugin.toml");
const QQMUSIC_MANIFEST: &[u8] = include_bytes!("../../../../plugins/qqmusic/plugin.toml");
const COMPONENT_HEADER: &[u8] = b"\0asm\x0d\0\x01\0";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BuiltinPlugin {
    Netease,
    QqMusic,
}

impl BuiltinPlugin {
    pub(crate) const fn plugin_id(self) -> &'static str {
        match self {
            Self::Netease => "io.yinqidao.netease",
            Self::QqMusic => "io.yinqidao.qqmusic",
        }
    }

    pub(crate) const fn provider_id(self) -> &'static str {
        match self {
            Self::Netease => "netease",
            Self::QqMusic => "qqmusic",
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Netease => crate::i18n::text("builtin-netease-name", "网易云音乐"),
            Self::QqMusic => crate::i18n::text("builtin-qqmusic-name", "QQ 音乐"),
        }
    }

    const fn manifest_bytes(self) -> &'static [u8] {
        match self {
            Self::Netease => NETEASE_MANIFEST,
            Self::QqMusic => QQMUSIC_MANIFEST,
        }
    }

    const fn component(self) -> Option<&'static [u8]> {
        match self {
            Self::Netease => NETEASE_WASM,
            Self::QqMusic => QQMUSIC_WASM,
        }
    }

    fn preflight(self) -> Result<(&'static [u8], PluginPackageFile)> {
        let component = self.component().ok_or_else(|| anyhow!("built-in package is not bundled in this build"))?;
        ensure!(component.starts_with(COMPONENT_HEADER), "built-in is not a WASM component");
        let package: PluginPackageFile = toml::from_str(str::from_utf8(self.manifest_bytes())?)?;
        ensure!(
            package.manifest.id == self.plugin_id()
                && package.component == "provider.wasm"
                && package.manifest.providers.len() == 1
                && package.manifest.providers[0].id == self.provider_id(),
            "incorrect embedded plugin identity"
        );
        Ok((component, package))
    }

    fn stage(self, component: &[u8]) -> Result<StagedPluginDirectory> {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "yinqidao-builtin-{}-{unique}", std::process::id()
        ));
        fs::create_dir(&root).context("creating the built-in bundle staging directory")?;
        let staged = StagedPluginDirectory { package_dir: root.join(self.plugin_id()), root };
        fs::create_dir(&staged.package_dir)?;
        fs::write(staged.package_dir.join("plugin.toml"), self.manifest_bytes())?;
        fs::write(staged.package_dir.join("provider.wasm"), component)?;
        Ok(staged)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum BuiltinPluginStatus {
    Available,
    Installed { version: String, enabled: bool },
    Unavailable,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum BuiltinInstallOutcome {
    Installed(PluginImportSummary),
    AlreadyInstalled { version: String, enabled: bool },
}

fn status(manager: &PluginPackageManager, choice: BuiltinPlugin) -> Result<BuiltinPluginStatus> {
    if let Some((version, enabled)) = manager.inspect_builtin_install(choice.plugin_id())? {
        return Ok(BuiltinPluginStatus::Installed { version, enabled });
    }
    if choice.component().is_none() {
        return Ok(BuiltinPluginStatus::Unavailable);
    }
    choice.preflight()?;
    Ok(BuiltinPluginStatus::Available)
}

/// Inspect local installation and build availability. Execute off the UI thread.
pub(crate) fn builtin_plugin_status(choice: BuiltinPlugin) -> Result<BuiltinPluginStatus> {
    status(manager()?.as_ref(), choice)
}

/// Install the immutable bundled package. Does not grant Host network permission, sign in or
/// replace an existing package even when an explicit UI install click raced another operation.
pub(crate) fn install_builtin_plugin(choice: BuiltinPlugin) -> Result<BuiltinInstallOutcome> {
    let manager = manager()?;
    if let Some((version, enabled)) = manager.inspect_builtin_install(choice.plugin_id())? {
        return Ok(BuiltinInstallOutcome::AlreadyInstalled { version, enabled });
    }
    // Validate before entering the runtime swap gate so missing/malformed build packages do not
    // invalidate working provider ports.
    let (component, _) = choice.preflight()?;
    let staged = choice.stage(component)?;
    let (installed, refresh) = runtime_ports::coordinate_plugin_change(
        || manager.import_builtin_new(&staged.package_dir, choice.plugin_id()),
        |result| result.as_ref().map(|installed| installed.plugin_id.clone()),
    )?;
    let Some(installed) = installed else {
        let (version, enabled) = manager.inspect_builtin_install(choice.plugin_id())?
            .ok_or_else(|| anyhow!("built-in disappeared during installation"))?;
        return Ok(BuiltinInstallOutcome::AlreadyInstalled { version, enabled });
    };
    Ok(BuiltinInstallOutcome::Installed(PluginImportSummary {
        plugin_id: installed.plugin_id,
        version: installed.version,
        updated_existing: installed.updated_existing,
        enabled: installed.enabled,
        provider_runtime_refresh_pending: refresh.provider_runtime_refresh_pending,
    }))
}

/// Domain list displayed before a separate permission confirmation. No writes or guest calls.
pub(crate) fn builtin_plugin_network_domains(choice: BuiltinPlugin) -> Result<Vec<String>> {
    let (_, package) = choice.preflight()?;
    Ok(package.manifest.network_domains)
}

/// Apply a previously confirmed domain list only to an unchanged, installed bundled package.
/// This never grants playback reporting; existing separately granted state is preserved.
pub(crate) fn authorize_builtin_plugin_network(choice: BuiltinPlugin, expected_domains: &[String]) -> Result<()> {
    let (component, package) = choice.preflight()?;
    ensure!(expected_domains == package.manifest.network_domains, "built-in network scope changed");
    manager()?.set_builtin_network_grant(
        choice.plugin_id(), choice.manifest_bytes(), component, expected_domains
    )
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin::host::{catalog::PluginCatalog, permissions::PluginPermissionState};

    #[test]
    fn builtin_install_is_idempotent_and_grants_nothing() {
        // Valid nascent Component Model binary; package validation does not invoke the guest.
        // The release stages separately require real WASI binaries.
        let choice = BuiltinPlugin::Netease;
        let staged = choice.stage(choice.component().unwrap_or(COMPONENT_HEADER)).unwrap();
        let profile = staged.root.join("profile");
        let manager = PluginPackageManager::load(&profile);
        assert!(manager.inspect_builtin_install(choice.plugin_id()).unwrap().is_none());

        let first = manager.import_builtin_new(&staged.package_dir, choice.plugin_id()).unwrap().unwrap();
        assert!(!first.updated_existing);
        assert!(first.enabled);
        let path = manager.plugin_root().join(choice.plugin_id()).join("provider.wasm");
        let original = fs::read(&path).unwrap();

        manager.set_enabled(choice.plugin_id(), false).unwrap();
        fs::write(staged.package_dir.join("provider.wasm"), b"do not install").unwrap();
        let second = manager.import_builtin_new(&staged.package_dir, choice.plugin_id()).unwrap();
        assert!(second.is_none());
        assert_eq!(fs::read(path).unwrap(), original);
        assert_eq!(manager.inspect_builtin_install(choice.plugin_id()).unwrap(), Some((first.version, false)));

        let catalog = PluginCatalog::discover(manager.plugin_root().to_path_buf());
        let mut permissions = PluginPermissionState::load(&profile, &catalog);
        permissions.reconcile_catalog(&catalog).unwrap();
        assert!(permissions.grant_for(choice.plugin_id()).is_none());
    }

    #[test]
    fn builtin_install_cannot_use_another_package_id() {
        let staged = BuiltinPlugin::QqMusic.stage(COMPONENT_HEADER).unwrap();
        let manager = PluginPackageManager::load(&staged.root.join("profile"));
        assert!(manager.import_builtin_new(&staged.package_dir, BuiltinPlugin::Netease.plugin_id()).is_err());
        assert!(manager.list_installed().unwrap().is_empty());
    }
}
