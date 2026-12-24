//! The installed plugins: what was approved, their settings and what they remember.
//!
//! Two files for each plugin in `<data>/plugins`: the package with its approval, and its
//! settings and storage, which can hold sign-ins and are encrypted for this user.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use sluice_core::protocol::PluginChange;
use sluice_core::{Error, ErrorKind, PluginView, ProxySetting, Resolved, Result};
use tokio::sync::Semaphore;

use crate::manifest::{Manifest, Package, bad, hex};
use crate::{pattern, run, source};

/// Plugin processes at the same time.
const AT_ONCE: usize = 3;
const MAX_PLUGINS: usize = 100;

#[derive(Clone, Serialize, Deserialize)]
struct Saved {
    package: Package,
    source: String,
    enabled: bool,
    /// Sites approved after installing.
    more_sites: Vec<String>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Private {
    settings: BTreeMap<String, Value>,
    storage: BTreeMap<String, String>,
}

#[derive(Clone)]
struct Plugin {
    saved: Saved,
    private: Private,
    manifest: Arc<Manifest>,
}

impl Plugin {
    fn sites(&self) -> Vec<String> {
        let mut sites = self.manifest.sites();
        for site in &self.saved.more_sites {
            if !sites.contains(site) {
                sites.push(site.clone());
            }
        }
        sites
    }

    fn view(&self) -> PluginView {
        let m = &self.manifest;
        let links = m.resolves().flat_map(|s| s.links.urls.clone()).collect();
        PluginView {
            id: m.id(),
            title: if m.title.is_empty() {
                &m.name
            } else {
                &m.title
            }
            .clone(),
            author: m.author.clone(),
            description: m.description.clone(),
            version: m.version.clone(),
            source: self.saved.source.clone(),
            digest: self.saved.package.digest(),
            enabled: self.saved.enabled,
            links,
            sites: self.sites(),
            own_sites: m.sites(),
            installed: None,
            missing: self.saved.package.missing(m),
            settings: m.view_settings(&self.private.settings),
        }
    }
}

/// What came of a link.
pub enum Tried {
    Found(Option<Resolved>),
    NeedsSites {
        id: String,
        plugin: String,
        sites: Vec<String>,
    },
}

pub struct Registry {
    dir: PathBuf,
    /// Runs the plugin process with `CHILD_FLAG`.
    program: PathBuf,
    plugins: Mutex<BTreeMap<String, Plugin>>,
    /// Read, but not approved yet.
    looked_at: Mutex<HashMap<String, (String, Package)>>,
    running: Semaphore,
}

fn file_name(id: &str) -> String {
    hex(&Sha256::digest(id.to_lowercase())[..16])
}

fn write(path: &Path, data: &[u8]) -> Result<()> {
    let new = path.with_extension("new");
    std::fs::write(&new, data)?;
    std::fs::rename(&new, path)?;
    Ok(())
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn unknown() -> Error {
    Error::new(ErrorKind::NotFound, "没有这个插件")
}

impl Registry {
    /// Plugins that cannot be read are left out; `1` tells how many.
    pub fn open(dir: PathBuf, program: PathBuf) -> (Self, usize) {
        let mut plugins = BTreeMap::new();
        let mut broken = 0;
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|e| e != "json") {
                continue;
            }
            match Self::load(&path) {
                Some(plugin) => _ = plugins.insert(plugin.manifest.id().to_lowercase(), plugin),
                None => broken += 1,
            }
        }
        let registry = Self {
            dir,
            program,
            plugins: Mutex::new(plugins),
            looked_at: Mutex::default(),
            running: Semaphore::new(AT_ONCE),
        };
        (registry, broken)
    }

    fn load(path: &Path) -> Option<Plugin> {
        let saved: Saved = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
        let manifest = saved.package.parse().ok()?;
        // Lost settings are no reason to lose the plugin.
        let private = std::fs::read_to_string(path.with_extension("data"))
            .ok()
            .and_then(|sealed| sluice_store::unseal(&sealed).ok())
            .and_then(|plain| serde_json::from_slice(&plain).ok())
            .unwrap_or_default();
        Some(Plugin {
            saved,
            private,
            manifest: Arc::new(manifest),
        })
    }

    fn save(&self, plugin: &Plugin) -> Result<()> {
        let lost = |_| Error::new(ErrorKind::Internal, "无法保存插件");
        std::fs::create_dir_all(&self.dir)?;
        let path = self.dir.join(file_name(&plugin.manifest.id()));
        let plain = serde_json::to_vec(&plugin.private).map_err(lost)?;
        let sealed = sluice_store::seal(&plain)?;
        write(&path.with_extension("data"), sealed.as_bytes())?;
        write(
            &path.with_extension("json"),
            &serde_json::to_vec(&plugin.saved).map_err(lost)?,
        )
    }

    pub fn list(&self) -> Vec<PluginView> {
        lock(&self.plugins).values().map(Plugin::view).collect()
    }

    /// Reads a plugin so the user can decide about it.
    pub async fn inspect(&self, client: &Client, from: &str) -> Result<PluginView> {
        let package = source::read(client, from).await?;
        self.consider(from.trim(), package)
    }

    fn consider(&self, from: &str, package: Package) -> Result<PluginView> {
        let manifest = package.parse()?;
        let id = manifest.id().to_lowercase();
        let now = lock(&self.plugins).get(&id).cloned();
        let candidate = Plugin {
            saved: Saved {
                package: package.clone(),
                source: from.to_string(),
                enabled: true,
                more_sites: now.as_ref().map_or(vec![], |p| p.saved.more_sites.clone()),
            },
            private: now
                .as_ref()
                .map_or_else(Private::default, |p| p.private.clone()),
            manifest: Arc::new(manifest),
        };
        let mut view = candidate.view();
        view.installed = now.map(|p| p.manifest.version.clone());
        let mut looked_at = lock(&self.looked_at);
        if looked_at.len() >= 16 {
            looked_at.clear();
        }
        looked_at.insert(id, (from.to_string(), package));
        Ok(view)
    }

    /// `digest` is that of the view the user approved.
    pub fn install(&self, id: &str, digest: &str) -> Result<PluginView> {
        let id = id.to_lowercase();
        let (from, package) = lock(&self.looked_at)
            .get(&id)
            .filter(|(_, p)| p.digest() == digest)
            .cloned()
            .ok_or_else(|| bad("插件内容已变，请重新查看后再安装"))?;
        let manifest = Arc::new(package.parse()?);
        let mut plugins = lock(&self.plugins);
        let before = plugins.get(&id);
        if before.is_none() && plugins.len() >= MAX_PLUGINS {
            return Err(bad("插件数量已到上限"));
        }
        let mut private = before.map_or_else(Private::default, |p| p.private.clone());
        private
            .settings
            .retain(|name, value| manifest.check_setting(name, value).is_ok());
        let plugin = Plugin {
            saved: Saved {
                package,
                source: from,
                enabled: true,
                more_sites: before.map_or(vec![], |p| p.saved.more_sites.clone()),
            },
            private,
            manifest,
        };
        self.save(&plugin)?;
        let view = plugin.view();
        plugins.insert(id.clone(), plugin);
        lock(&self.looked_at).remove(&id);
        Ok(view)
    }

    pub fn remove(&self, id: &str) -> Result<()> {
        let mut plugins = lock(&self.plugins);
        let id = id.to_lowercase();
        let plugin = plugins.get(&id).ok_or_else(unknown)?;
        let path = self.dir.join(file_name(&plugin.manifest.id()));
        // The package last: without it the rest is not found any more.
        for ext in ["data", "json"] {
            match std::fs::remove_file(path.with_extension(ext)) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        }
        plugins.remove(&id);
        Ok(())
    }

    /// Changes a plugin in memory only if it could be saved.
    fn change_with(
        &self,
        id: &str,
        change: impl FnOnce(&mut Plugin) -> Result<()>,
    ) -> Result<PluginView> {
        let mut plugins = lock(&self.plugins);
        let slot = plugins.get_mut(&id.to_lowercase()).ok_or_else(unknown)?;
        let mut next = slot.clone();
        change(&mut next)?;
        self.save(&next)?;
        *slot = next;
        Ok(slot.view())
    }

    pub fn change(&self, id: &str, change: PluginChange) -> Result<PluginView> {
        self.change_with(id, |p| {
            match change {
                PluginChange::Enabled { on } => p.saved.enabled = on,
                PluginChange::Allow { sites } => {
                    for site in sites {
                        let site = site.to_ascii_lowercase();
                        // One site at a time: no wildcards after installing.
                        if site.contains('*') || !pattern::valid_site(&site) {
                            return Err(bad("无法允许：网站地址无效"));
                        }
                        if !p.sites().contains(&site) {
                            p.saved.more_sites.push(site);
                        }
                    }
                    if p.saved.more_sites.len() > 200 {
                        return Err(bad("无法允许：网站过多"));
                    }
                }
                PluginChange::Forbid { site } => p.saved.more_sites.retain(|s| *s != site),
                PluginChange::Setting { name, value } => {
                    p.manifest.check_setting(&name, &value)?;
                    p.private.settings.insert(name, value);
                }
            }
            Ok(())
        })
    }

    /// Runs the first enabled plugin that handles this link.
    pub async fn resolve(&self, proxy: &ProxySetting, fallback: bool, url: &str) -> Result<Tried> {
        // A sign-in typed into the address is not the plugin's business.
        let mut clean = url::Url::parse(url).map_err(|_| bad("链接无效"))?;
        let _ = clean.set_username("");
        let _ = clean.set_password(None);
        let url = clean.as_str();
        let pick = |plugins: &BTreeMap<String, Plugin>| {
            let fits = |p: &&Plugin| p.saved.enabled && p.manifest.handles(url);
            // One made for this site goes before one for every site.
            let everywhere = |p: &&Plugin| p.manifest.sites().iter().any(|s| s == "*");
            plugins
                .values()
                .filter(fits)
                .min_by_key(everywhere)
                .cloned()
        };
        let Some(plugin) = pick(&lock(&self.plugins)) else {
            return Ok(Tried::Found(None));
        };
        let sites = plugin.sites();
        // One for each run: an open connection to a site one plugin may reach must not
        // serve another.
        let client = sluice_http::build_page_client(proxy, fallback, &sites)?;
        let _turn = self.running.acquire().await;
        let run = run::resolve(run::Job {
            program: &self.program,
            client: &client,
            package: &plugin.saved.package,
            manifest: &plugin.manifest,
            sites: &sites,
            settings: plugin.private.settings.clone(),
            storage: plugin.private.storage.clone(),
            url,
        })
        .await;
        let id = plugin.manifest.id();
        if let Some(storage) = run.storage {
            // Removed or replaced meanwhile: what the old one remembers is of no use.
            let same = plugin.saved.package.digest();
            let _ = self.change_with(&id, |p| {
                if p.saved.package.digest() == same {
                    p.private.storage = storage;
                }
                Ok(())
            });
        }
        match run.result {
            Ok(Some(found)) => Ok(Tried::Found(Some(found))),
            Ok(None) | Err(_) if !run.refused.is_empty() => Ok(Tried::NeedsSites {
                id,
                plugin: plugin.view().title,
                sites: run.refused.into_iter().collect(),
            }),
            Ok(None) => Ok(Tried::Found(None)),
            Err(e) => Err(e),
        }
    }
}
