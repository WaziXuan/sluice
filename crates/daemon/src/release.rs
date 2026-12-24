//! Reads `latest.json` of a release and fetches its files.
//!
//! `latest.json` holds the checksums of the programs and is itself signed. The key for that
//! is not on GitHub, so whoever gets into the account still cannot send out an update.

use std::io::Read;

use flate2::read::GzDecoder;
use ring::signature::{ED25519, UnparsedPublicKey};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use sluice_core::protocol::UpdateProblem;
use sluice_core::{ProxySetting, Settings};
use sluice_http::LocalProxy;

use crate::extension::BUNDLE;
use crate::swap::PROGRAMS;

const MAX_LIST: u64 = 256 * 1024;
/// Ed25519; the other half stays with the author. See `scripts/release.ps1`.
const KEY: &str = "f1db878baec770d7fe3886435f74fef1a0db69ec7333396f55b1c62b924e8986";
const MAX_PROGRAM: u64 = 100 * 1024 * 1024;
const MAX_EXTENSION: u64 = 16 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Release {
    pub version: String,
    #[serde(default)]
    pub notes: Notes,
    files: Vec<File>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Notes {
    pub zh: String,
    pub en: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct File {
    pub name: String,
    pub size: u64,
    sha256: String,
    /// Size of `<name>.gz` beside it. Releases up to 0.3.1 have none.
    #[serde(default)]
    packed: Option<u64>,
}

impl Release {
    /// `None` when it is not a complete release this version can deal with.
    fn read(text: &[u8]) -> Option<Self> {
        let release: Release = serde_json::from_slice(text).ok()?;
        number(&release.version)?;
        let fits = |f: &File| {
            (1..=MAX_PROGRAM).contains(&f.size)
                && f.sha256.len() == 64
                && f.sha256.bytes().all(|b| b.is_ascii_hexdigit())
        };
        let whole = PROGRAMS
            .iter()
            .all(|name| release.file(name).is_some_and(fits));
        whole.then_some(release)
    }

    fn file(&self, name: &str) -> Option<&File> {
        self.files.iter().find(|f| f.name == name)
    }

    /// Only the names this version knows; anything else in the list is ignored.
    pub fn programs(&self) -> impl Iterator<Item = &File> {
        PROGRAMS.iter().filter_map(|name| self.file(name))
    }

    /// The browser extension; releases up to 0.3.4 do not list it.
    pub fn extension(&self) -> Option<&File> {
        self.file(BUNDLE)
            .filter(|f| (1..=MAX_EXTENSION).contains(&f.size))
    }
}

impl File {
    /// Size of the compressed file, where there is one that saves something.
    pub fn packed(&self) -> Option<u64> {
        self.packed.filter(|size| (1..self.size).contains(size))
    }

    /// The program out of its compressed file. Never unpacks more than its size.
    pub fn unpack(&self, packed: &[u8]) -> Option<Vec<u8>> {
        let mut data = Vec::new();
        GzDecoder::new(packed)
            .take(self.size + 1)
            .read_to_end(&mut data)
            .ok()?;
        self.matches(&data).then_some(data)
    }

    pub fn matches(&self, data: &[u8]) -> bool {
        let sum: String = Sha256::digest(data)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        data.len() as u64 == self.size && sum.eq_ignore_ascii_case(&self.sha256)
    }
}

/// Plain `1.2.3` only, which also makes it safe in a path and an address.
fn number(version: &str) -> Option<[u32; 3]> {
    if !version.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return None;
    }
    let parts: Option<Vec<u32>> = version.split('.').map(|n| n.parse().ok()).collect();
    parts?.try_into().ok()
}

pub fn newer(version: &str, than: &str) -> bool {
    matches!((number(version), number(than)), (Some(a), Some(b)) if a > b)
}

fn signed(text: &[u8], signature: &[u8], key: &str) -> bool {
    let key: Option<Vec<u8>> = (key.len() == 64 && key.is_ascii())
        .then(|| {
            (0..64)
                .step_by(2)
                .map(|at| u8::from_str_radix(&key[at..at + 2], 16).ok())
        })
        .and_then(Iterator::collect);
    key.is_some_and(|key| {
        let key = UnparsedPublicKey::new(&ED25519, key);
        key.verify(text, signature).is_ok()
    })
}

/// The newest release when it is newer than `own` and really comes from the author.
/// `key` is only for tests, which have a source of their own.
pub async fn latest(
    source: &str,
    settings: &Settings,
    own: &str,
    key: Option<&str>,
) -> Result<Option<Release>, UpdateProblem> {
    let url = format!("{source}latest/download/latest.json");
    let Some(text) = fetch(&url, settings, MAX_LIST, |_| {}).await? else {
        return Ok(None);
    };
    let release = Release::read(&text).ok_or(UpdateProblem::Unreachable)?;
    if !newer(&release.version, own) {
        return Ok(None);
    }
    let url = format!("{source}download/v{}/latest.json.sig", release.version);
    let signature = fetch(&url, settings, 64, |_| {}).await?.unwrap_or_default();
    if !signed(&text, &signature, key.unwrap_or(KEY)) {
        return Err(UpdateProblem::NotSigned);
    }
    Ok(Some(release))
}

/// The release `version` itself, for what else belongs to it. `None` when there is none.
pub async fn release_of(
    source: &str,
    settings: &Settings,
    version: &str,
    key: Option<&str>,
) -> Result<Option<Release>, UpdateProblem> {
    let url = format!("{source}download/v{version}/latest.json");
    let Some(text) = fetch(&url, settings, MAX_LIST, |_| {}).await? else {
        return Ok(None);
    };
    let signature = fetch(&format!("{url}.sig"), settings, 64, |_| {}).await?;
    if !signed(&text, &signature.unwrap_or_default(), key.unwrap_or(KEY)) {
        return Err(UpdateProblem::NotSigned);
    }
    Ok(Release::read(&text).filter(|r| r.version == version))
}

/// At most `most` bytes; `None` when there is no such file.
pub async fn fetch(
    url: &str,
    settings: &Settings,
    most: u64,
    report: impl Fn(u64),
) -> Result<Option<Vec<u8>>, UpdateProblem> {
    let failed = || match &settings.proxy {
        ProxySetting::Manual { url }
            if !settings.proxy_fallback && LocalProxy::new(url).is_some_and(|p| !p.is_up()) =>
        {
            UpdateProblem::ProxyDown
        }
        _ => UpdateProblem::Unreachable,
    };
    let client = sluice_http::build_client(&settings.proxy, settings.proxy_fallback)
        .map_err(|_| UpdateProblem::Unreachable)?;
    let mut answer = client
        .get(url)
        .header("user-agent", "Sluice")
        .send()
        .await
        .map_err(|_| failed())?;
    match answer.status().as_u16() {
        200 => {}
        404 => return Ok(None),
        _ => return Err(UpdateProblem::Unreachable),
    }
    let mut data = Vec::new();
    while let Some(part) = answer.chunk().await.map_err(|_| failed())? {
        if (data.len() + part.len()) as u64 > most {
            return Err(UpdateProblem::BadFile);
        }
        data.extend_from_slice(&part);
        report(data.len() as u64);
    }
    Ok(Some(data))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(version: &str, names: &[&str], size: u64, sum: &str) -> String {
        let files: Vec<String> = names
            .iter()
            .map(|n| format!(r#"{{"name":"{n}","size":{size},"sha256":"{sum}"}}"#))
            .collect();
        format!(r#"{{"version":"{version}","files":[{}]}}"#, files.join(","))
    }

    #[test]
    fn only_a_whole_release_counts() {
        let sum = "a".repeat(64);
        let read = |text: String| Release::read(text.as_bytes());
        assert!(read(list("1.2.3", &PROGRAMS, 9, &sum)).is_some());
        assert!(read(list("1.2.3", &PROGRAMS[1..], 9, &sum)).is_none());
        assert!(read(list("1.2.3", &PROGRAMS, 0, &sum)).is_none());
        assert!(read(list("1.2.3", &PROGRAMS, MAX_PROGRAM + 1, &sum)).is_none());
        assert!(read(list("1.2.3", &PROGRAMS, 9, "abc")).is_none());
        for version in ["1.2", "1.2.3-beta", "../1.2.3", "v1.2.3", "+1.2.3", ""] {
            assert!(
                read(list(version, &PROGRAMS, 9, &sum)).is_none(),
                "{version}"
            );
        }
        assert!(read("<html>".into()).is_none());
    }

    #[test]
    fn unknown_files_are_never_fetched() {
        let sum = "a".repeat(64);
        let mut names = PROGRAMS.to_vec();
        names.push("../evil.exe");
        let release = Release::read(list("1.2.3", &names, 9, &sum).as_bytes()).expect("read");
        let fetched: Vec<&str> = release.programs().map(|f| f.name.as_str()).collect();
        assert_eq!(fetched, PROGRAMS);
    }

    #[test]
    fn versions_compare_by_number() {
        assert!(newer("0.10.0", "0.9.9"));
        assert!(newer("1.0.0", "0.99.99"));
        assert!(!newer("0.9.9", "0.10.0"));
        assert!(!newer("1.0.0", "1.0.0"));
        assert!(!newer("2.0.0-rc1", "1.0.0"));
    }

    /// Made with `openssl pkeyutl -sign -rawin`, the way the release script does it.
    #[test]
    fn only_the_own_signature_counts() {
        let own = include_bytes!("../tests/data/signed.sig");
        let key = include_str!("../tests/data/signed.public.txt").trim();
        let text = include_bytes!("../tests/data/signed.txt");
        assert!(signed(text, own, key));
        assert!(!signed(b"other", own, key));
        assert!(!signed(text, &own[..63], key));
        assert!(!signed(text, b"", key));
        assert!(!signed(text, own, KEY));
        assert!(!signed(text, own, ""));
        assert_eq!(KEY.len(), 64);
    }

    #[test]
    fn unpacking_stops_at_the_size_in_the_list() {
        let pack = |data: &[u8]| {
            use std::io::Write;
            let mut out = flate2::write::GzEncoder::new(Vec::new(), Default::default());
            out.write_all(data).unwrap();
            out.finish().unwrap()
        };
        let mut file = File {
            name: "sluice.exe".into(),
            size: 3,
            sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into(),
            packed: Some(2),
        };
        let good = pack(b"abc");
        assert_eq!(file.unpack(&good).as_deref(), Some(&b"abc"[..]));
        assert_eq!(file.unpack(&pack(b"abd")), None);
        assert_eq!(file.unpack(&pack(&vec![0; 50_000_000])), None);
        assert_eq!(file.unpack(&good[..good.len() - 9]), None);
        assert_eq!(file.unpack(b"abc"), None);
        assert_eq!(file.packed(), Some(2));
        // Nothing to gain, or nonsense.
        for size in [0, 3, u64::MAX] {
            file.packed = Some(size);
            assert_eq!(file.packed(), None);
        }
    }

    #[test]
    fn checksum_and_size_both_count() {
        let mut file = File {
            name: "sluice.exe".into(),
            size: 3,
            sha256: "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD".into(),
            packed: None,
        };
        assert!(file.matches(b"abc"));
        assert!(!file.matches(b"abd"));
        file.size = 4;
        assert!(!file.matches(b"abc"));
    }
}
