//! `manifest.json` of a plugin, in the format Gopeed extensions use.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use sluice_core::{Error, ErrorKind, PluginOption, PluginSetting, Result};

use crate::pattern;

pub const MAX_MANIFEST: usize = 256 * 1024;
/// All scripts of one plugin together.
pub const MAX_SCRIPTS: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub name: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub homepage: String,
    #[serde(default)]
    pub scripts: Vec<Script>,
    #[serde(default)]
    pub settings: Vec<Setting>,
    /// Not part of Gopeed's format: sites besides those of the links, for approval.
    #[serde(default)]
    pub permissions: Permissions,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Permissions {
    #[serde(default)]
    pub sites: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Script {
    pub event: String,
    #[serde(default, rename = "match")]
    pub links: Match,
    pub entry: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Match {
    #[serde(default)]
    pub urls: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Setting {
    pub name: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub value: Value,
    #[serde(default)]
    pub options: Option<Vec<Choice>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Choice {
    #[serde(default)]
    pub label: String,
    pub value: Value,
}

pub fn bad(message: &str) -> Error {
    Error::new(ErrorKind::InvalidInput, message)
}

/// A relative path that stays inside the plugin, with `/` between its parts.
fn clean_entry(entry: &str) -> Option<String> {
    let entry = entry.replace('\\', "/");
    let parts: Vec<&str> = entry
        .split('/')
        .filter(|p| !matches!(*p, "" | "."))
        .collect();
    let ok = !entry.starts_with('/')
        && !parts.is_empty()
        && parts
            .iter()
            .all(|p| *p != ".." && !p.contains([':', '?', '#', '%']));
    ok.then(|| parts.join("/"))
}

impl Manifest {
    pub fn parse(data: &[u8]) -> Result<Self> {
        if data.len() > MAX_MANIFEST {
            return Err(bad("无法读取插件：manifest.json 过大"));
        }
        let data = data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(data);
        let mut m: Self = serde_json::from_slice(data)
            .map_err(|_| bad("无法读取插件：manifest.json 的格式不对"))?;
        let plain = |s: &str| {
            !s.trim().is_empty() && s.chars().count() <= 80 && !s.chars().any(char::is_control)
        };
        if !plain(&m.name) || !(m.author.is_empty() || plain(&m.author)) {
            return Err(bad("无法读取插件：名称或作者无效"));
        }
        for script in &mut m.scripts {
            script.entry =
                clean_entry(&script.entry).ok_or_else(|| bad("无法读取插件：脚本路径无效"))?;
        }
        if !m.resolves().any(|s| !s.links.urls.is_empty()) {
            return Err(bad("无法使用这个插件：它不解析链接"));
        }
        let unclear = |p: &String| p.contains("://*") && pattern::site(p).is_none();
        if m.resolves().any(|s| s.links.urls.iter().any(unclear)) {
            return Err(bad("无法读取插件：链接规则无效"));
        }
        if m.permissions.sites.iter().any(|s| !pattern::valid_site(s)) {
            return Err(bad("无法读取插件：申请的网站无效"));
        }
        Ok(m)
    }

    /// The scripts Sluice runs.
    pub fn resolves(&self) -> impl Iterator<Item = &Script> + Clone {
        self.scripts.iter().filter(|s| s.event == "onResolve")
    }

    /// As Gopeed names a plugin.
    pub fn id(&self) -> String {
        if self.author.is_empty() {
            self.name.clone()
        } else {
            format!("{}@{}", self.author, self.name)
        }
    }

    /// The sites installing it approves: those of its links, and those it asks for.
    pub fn sites(&self) -> Vec<String> {
        let mut sites: Vec<String> = self
            .resolves()
            .flat_map(|s| &s.links.urls)
            .filter_map(|p| pattern::site(p))
            .chain(
                self.permissions
                    .sites
                    .iter()
                    .map(|s| s.to_ascii_lowercase()),
            )
            .collect();
        sites.sort();
        sites.dedup();
        sites
    }

    pub fn handles(&self, url: &str) -> bool {
        self.entries(url).next().is_some()
    }

    /// Scripts to load for this link.
    pub fn entries<'a>(&'a self, url: &'a str) -> impl Iterator<Item = &'a str> {
        self.resolves()
            .filter(move |s| s.links.urls.iter().any(|p| pattern::matches(p, url)))
            .map(|s| s.entry.as_str())
    }

    pub fn view_settings(&self, values: &BTreeMap<String, Value>) -> Vec<PluginSetting> {
        let one = |s: &Setting| {
            let value = values.get(&s.name).unwrap_or(&s.value);
            let secret = is_secret(&s.name);
            PluginSetting {
                name: s.name.clone(),
                title: if s.title.is_empty() {
                    &s.name
                } else {
                    &s.title
                }
                .clone(),
                description: s.description.clone(),
                kind: s.kind.clone(),
                filled: !matches!(value, Value::Null) && value != "",
                value: if secret { Value::Null } else { value.clone() },
                secret,
                options: s
                    .options
                    .iter()
                    .flatten()
                    .map(|o| PluginOption {
                        label: if o.label.is_empty() {
                            plain_text(&o.value)
                        } else {
                            o.label.clone()
                        },
                        value: o.value.clone(),
                    })
                    .collect(),
            }
        };
        self.settings.iter().map(one).collect()
    }

    /// A new value for a setting, if the manifest has it and the type fits.
    pub fn check_setting(&self, name: &str, value: &Value) -> Result<()> {
        let setting = self.settings.iter().find(|s| s.name == name);
        let fits = setting.is_some_and(|s| match s.kind.as_str() {
            "number" => value.is_number(),
            "boolean" => value.is_boolean(),
            _ => value.as_str().is_some_and(|v| v.len() <= 64 * 1024),
        });
        fits.then_some(())
            .ok_or_else(|| bad("无法保存：插件设置无效"))
    }
}

pub fn plain_text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Settings that hold a sign-in never leave the background process.
fn is_secret(name: &str) -> bool {
    let name = name.to_lowercase();
    [
        "cookie", "token", "password", "passwd", "pwd", "secret", "auth", "key", "header",
    ]
    .iter()
    .any(|word| name.contains(word))
}

/// A plugin as it was read: what is approved is exactly this.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Package {
    pub manifest: String,
    pub scripts: BTreeMap<String, String>,
}

impl Package {
    pub fn parse(&self) -> Result<Manifest> {
        let manifest = Manifest::parse(self.manifest.as_bytes())?;
        let complete = manifest
            .resolves()
            .all(|s| self.scripts.contains_key(&s.entry));
        if !complete || self.scripts.values().map(String::len).sum::<usize>() > MAX_SCRIPTS {
            return Err(bad("无法读取插件：脚本不完整或过大"));
        }
        Ok(manifest)
    }

    pub fn digest(&self) -> String {
        let mut hash = Sha256::new();
        for part in std::iter::once(&self.manifest)
            .chain(self.scripts.iter().flat_map(|(name, code)| [name, code]))
        {
            hash.update((part.len() as u64).to_le_bytes());
            hash.update(part);
        }
        hex(&hash.finalize())
    }

    /// What the plugin uses that Sluice does not have, as far as its text tells.
    pub fn missing(&self, manifest: &Manifest) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for event in ["onStart", "onError", "onDone"] {
            if manifest.scripts.iter().any(|s| s.event == event) {
                out.push(event.into());
            }
        }
        for part in ["webview", "ffmpeg"] {
            let name = format!("runtime.{part}");
            if self.scripts.values().any(|code| code.contains(&name)) {
                out.push(part.into());
            }
        }
        out
    }
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse(value: &Value) -> Result<Manifest> {
        Manifest::parse(value.to_string().as_bytes())
    }

    fn sample() -> Value {
        json!({"name":"demo","author":"me","version":"1.0.0",
            "scripts":[{"event":"onResolve","match":{"urls":["*://*.example.com/*"]},"entry":"./dist/index.js"},
                       {"event":"onStart","match":{"labels":["x"]},"entry":"dist/index.js"}],
            "settings":[{"name":"cookie","type":"string"},{"name":"quality","type":"number","value":80}],
            "permissions":{"sites":["api.example.org"]}})
    }

    #[test]
    fn a_gopeed_manifest_is_understood() {
        let m = parse(&sample()).unwrap();
        assert_eq!(m.id(), "me@demo");
        assert_eq!(m.sites(), ["*.example.com", "api.example.org"]);
        let link = "https://a.example.com/1";
        assert_eq!(m.entries(link).collect::<Vec<_>>(), ["dist/index.js"]);
        assert!(!m.handles("https://example.net/1"));
    }

    #[test]
    fn a_script_cannot_point_outside_the_plugin() {
        for entry in [
            "../x.js",
            "a/../../x.js",
            "/x.js",
            "C:/x.js",
            "\\\\pc\\x.js",
            "",
            "x.js?y",
            "%2e%2e/x.js",
        ] {
            let mut v = sample();
            v["scripts"][0]["entry"] = json!(entry);
            assert!(parse(&v).is_err(), "{entry}");
        }
    }

    #[test]
    fn unusable_manifests_are_refused() {
        for (path, value) in [
            ("/name", json!("")),
            ("/name", json!("a\nb")),
            ("/scripts", json!([])),
            ("/scripts/0/event", json!("onDone")),
            ("/permissions/sites", json!(["a.*.com"])),
        ] {
            let mut v = sample();
            *v.pointer_mut(path).unwrap() = value;
            assert!(parse(&v).is_err(), "{path}");
        }
        assert!(Manifest::parse(b"{").is_err());
    }

    #[test]
    fn sign_ins_stay_hidden_and_types_are_checked() {
        let m = parse(&sample()).unwrap();
        let values = BTreeMap::from([("cookie".to_string(), json!("SECRET"))]);
        let seen = m.view_settings(&values);
        assert!(seen[0].secret && seen[0].filled && seen[0].value.is_null());
        assert_eq!(seen[1].value, json!(80));
        assert!(m.check_setting("quality", &json!(64)).is_ok());
        assert!(m.check_setting("quality", &json!("64")).is_err());
        assert!(m.check_setting("other", &json!("x")).is_err());
    }

    #[test]
    fn the_digest_covers_every_part() {
        let p = Package {
            manifest: sample().to_string(),
            scripts: BTreeMap::from([(
                "dist/index.js".to_string(),
                "gopeed.runtime.ffmpeg".into(),
            )]),
        };
        let m = p.parse().unwrap();
        assert_eq!(p.missing(&m), ["onStart", "ffmpeg"]);
        let mut other = p.clone();
        other.scripts.insert("dist/index.js".into(), "x".into());
        assert_ne!(p.digest(), other.digest());
        other.scripts.clear();
        assert!(other.parse().is_err());
    }
}
