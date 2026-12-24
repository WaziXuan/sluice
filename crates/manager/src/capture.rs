//! Pure per-task capture decisions for `Command::Capture`.
//! Untrusted input: the extension and size come from the browser.

use sluice_core::{CaptureMode, Error, ErrorKind, ProbeInfo, RequestSpec, Settings};

use crate::name::extension_of;

pub(crate) const SCHEMES: [&str; 3] = ["http", "https", "ftp"];

/// One captured link, reduced to what the rules need.
pub(crate) struct CaptureFacts<'a> {
    pub size: Option<u64>,
    pub file_name: Option<&'a str>,
    pub explicit: bool,
}

pub(crate) enum Decision {
    /// Browser should keep the download.
    Decline,
    /// Make an `AwaitingConfirm` task, probe in the background.
    Ask,
    /// Queue at once.
    Direct,
}

/// Validates the URL scheme and host; only `http`, `https` and `ftp` are accepted.
pub(crate) fn checked_url(request: &RequestSpec) -> Result<(), Error> {
    let parsed = url::Url::parse(request.url.trim()).map_err(|_| {
        Error::new(
            ErrorKind::InvalidInput,
            "无法使用这个链接：地址格式不正确（可能包含多余字符）",
        )
    })?;
    if !SCHEMES.contains(&parsed.scheme()) {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            format!(
                "无法使用这个链接：只支持 http、https 和 ftp，当前是 {}",
                parsed.scheme()
            ),
        ));
    }
    if parsed.host_str().is_none_or(str::is_empty) {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "无法使用这个链接：缺少主机名",
        ));
    }
    match request.sound_link() {
        Some(link) if link.sound.is_some() => Err(Error::new(
            ErrorKind::InvalidInput,
            "无法使用这个链接：音频链接不能再带一个音频链接",
        )),
        Some(link) => checked_url(link),
        None => Ok(()),
    }
}

/// The extension from the supplied file name, lower case without dot.
fn ext_of(file_name: Option<&str>) -> Option<String> {
    file_name.and_then(extension_of)
}

/// True when the extension is in the skip list (case-insensitive, dot optional).
pub(crate) fn ext_is_skipped(ext: &str, skip: &[String]) -> bool {
    skip.iter()
        .any(|s| s.trim_start_matches('.').trim().eq_ignore_ascii_case(ext))
}

/// Checks the settings-level filters. `None` means "not filtered out".
pub(crate) fn filter(facts: &CaptureFacts<'_>, settings: &Settings) -> Option<&'static str> {
    if facts.explicit {
        return None;
    }
    match facts.size {
        Some(size) if size < settings.capture_min_bytes => return Some("文件小于接管大小下限"),
        _ => {}
    }
    match ext_of(facts.file_name) {
        Some(ext) if ext_is_skipped(&ext, &settings.capture_skip_ext) => {
            return Some("文件类型在跳过列表中");
        }
        _ => {}
    }
    None
}

/// Applies the capture mode and filters to one link.
pub(crate) fn decide(facts: &CaptureFacts<'_>, settings: &Settings) -> Decision {
    match settings.capture {
        CaptureMode::Off if !facts.explicit => Decision::Decline,
        // Off but explicit still asks the user instead of starting silently.
        CaptureMode::Off | CaptureMode::Ask => match filter(facts, settings) {
            Some(_) => Decision::Decline,
            None => Decision::Ask,
        },
        CaptureMode::Direct => match filter(facts, settings) {
            Some(_) => Decision::Decline,
            None => Decision::Direct,
        },
    }
}

pub(crate) fn decide_request(
    capture: &sluice_core::protocol::Capture,
    settings: &Settings,
) -> (Decision, sluice_core::protocol::CaptureReason) {
    use crate::site_policy::{SitePolicyInput, SiteRule, normalize_host};
    use sluice_core::{SiteCaptureRule, protocol::CaptureReason};

    let facts = CaptureFacts {
        size: capture.size,
        file_name: capture.file_name.as_deref(),
        explicit: capture.explicit,
    };
    let host = capture.site.as_deref().and_then(normalize_host);
    if capture.site.is_some() && host.is_none() {
        return (Decision::Decline, CaptureReason::InvalidSite);
    }
    let rules = settings.capture_site_rules.as_ref();
    let rule = match rules
        .zip(host.as_ref())
        .and_then(|(rules, host)| lookup_site_rule(rules, host))
        .or(capture.site_mode.filter(|_| host.is_some()))
    {
        Some(SiteCaptureRule::Browser) => SiteRule::Browser,
        Some(SiteCaptureRule::Ask) => SiteRule::Ask,
        Some(SiteCaptureRule::Direct) => SiteRule::Direct,
        None => SiteRule::Follow,
    };
    let input = SitePolicyInput {
        origin_known: host.is_some(),
        origin_site: host,
        consent: true,
        global_mode: settings.capture,
        rule,
        has_site_deny: rules
            .is_some_and(|rules| rules.values().any(|mode| *mode == SiteCaptureRule::Browser)),
        pause: None,
        now_ms: 0,
        override_supported: true,
    };
    evaluate_site(&facts, settings, &input, capture.site.is_some(), true)
}

fn lookup_site_rule(
    rules: &std::collections::BTreeMap<String, sluice_core::SiteCaptureRule>,
    host: &str,
) -> Option<sluice_core::SiteCaptureRule> {
    use crate::site_policy::normalize_host;
    use sluice_core::SiteCaptureRule;

    let rank = |mode: SiteCaptureRule| match mode {
        SiteCaptureRule::Browser => 3,
        SiteCaptureRule::Ask => 2,
        SiteCaptureRule::Direct => 1,
    };
    let mut found: Option<SiteCaptureRule> = None;
    for (key, mode) in rules {
        if key == host || normalize_host(key).as_deref() == Some(host) {
            found = match found {
                Some(prev) if rank(prev) >= rank(*mode) => Some(prev),
                _ => Some(*mode),
            };
        }
    }
    found
}

fn evaluate_site(
    facts: &CaptureFacts<'_>,
    settings: &Settings,
    input: &crate::site_policy::SitePolicyInput,
    filter_unknown_size: bool,
    owner_override: bool,
) -> (Decision, sluice_core::protocol::CaptureReason) {
    use crate::site_policy::{BypassReason, EffectiveMode, RuleSource};
    use sluice_core::protocol::CaptureReason;

    if !input.consent {
        return (Decision::Decline, CaptureReason::NoConsent);
    }
    if facts.explicit {
        return (decide(facts, settings), CaptureReason::Explicit);
    }
    let site = crate::site_policy::decide(input);
    match site.bypass_reason {
        Some(BypassReason::GlobalOff) => return (Decision::Decline, CaptureReason::GlobalOff),
        Some(BypassReason::SiteBrowser) => return (Decision::Decline, CaptureReason::SiteBrowser),
        Some(BypassReason::OriginUnknownRestricted) => {
            return (Decision::Decline, CaptureReason::OriginUnknownRestricted);
        }
        Some(BypassReason::Pause) => return (Decision::Decline, CaptureReason::Pause),
        _ => {}
    }
    if facts
        .size
        .is_some_and(|size| size < settings.capture_min_bytes)
        || (filter_unknown_size && facts.size.is_none() && settings.capture_min_bytes > 0)
    {
        return (Decision::Decline, CaptureReason::SizeFilter);
    }
    if ext_of(facts.file_name).is_some_and(|ext| ext_is_skipped(&ext, &settings.capture_skip_ext)) {
        return (Decision::Decline, CaptureReason::TypeFilter);
    }
    match (site.effective_mode, site.rule_source) {
        (EffectiveMode::Ask, RuleSource::Site) => (Decision::Ask, CaptureReason::SiteAsk),
        (EffectiveMode::Direct, RuleSource::Site) if owner_override => {
            (Decision::Direct, CaptureReason::SiteDirect)
        }
        (EffectiveMode::Direct, RuleSource::Site) if settings.capture == CaptureMode::Ask => {
            (Decision::Ask, CaptureReason::GlobalAsk)
        }
        (EffectiveMode::Ask, _) => (Decision::Ask, CaptureReason::GlobalAsk),
        (EffectiveMode::Direct, _) => (Decision::Direct, CaptureReason::GlobalDirect),
        (EffectiveMode::Browser | EffectiveMode::Off, _) => {
            (Decision::Decline, CaptureReason::GlobalOff)
        }
    }
}

/// True when the server sent a web page, such as a sign-in form, for something that the
/// browser saves as another kind of file.
pub(crate) fn unexpected_page(file_name: Option<&str>, info: &ProbeInfo) -> bool {
    let kind = info.content_type.as_deref().unwrap_or_default();
    let kind = kind.split(';').next().unwrap_or_default().trim();
    let page = ["text/html", "application/xhtml+xml"]
        .iter()
        .any(|page| kind.eq_ignore_ascii_case(page));
    let wanted = ext_of(file_name)
        .is_some_and(|ext| matches!(ext.as_str(), "html" | "htm" | "xhtml" | "shtml"));
    page && !wanted
}

/// Key for merging duplicate captures: same link within the time window.
/// The query is part of the key because signed links differ by it.
pub(crate) fn dedupe_key(request: &RequestSpec) -> &str {
    request.url.trim()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts<'a>(size: Option<u64>, name: Option<&'a str>, explicit: bool) -> CaptureFacts<'a> {
        CaptureFacts {
            size,
            file_name: name,
            explicit,
        }
    }

    fn settings_with(capture: CaptureMode, min: u64, skip: &[&str]) -> Settings {
        Settings {
            capture,
            capture_min_bytes: min,
            capture_skip_ext: skip.iter().map(|s| s.to_string()).collect(),
            ..Settings::default()
        }
    }

    fn decision_name(d: &Decision) -> &'static str {
        match d {
            Decision::Decline => "decline",
            Decision::Ask => "ask",
            Decision::Direct => "direct",
        }
    }

    #[test]
    fn capture_mode_table() {
        let big = 5 * 1024 * 1024;
        let small = 100;
        let table = [
            // mode, size, ext, explicit, expected
            (CaptureMode::Off, Some(big), Some("mp4"), false, "decline"),
            (CaptureMode::Off, Some(big), Some("mp4"), true, "ask"),
            (CaptureMode::Off, Some(small), Some("mp4"), true, "ask"),
            (CaptureMode::Ask, Some(big), Some("mp4"), false, "ask"),
            (CaptureMode::Ask, Some(small), Some("mp4"), false, "decline"),
            (CaptureMode::Ask, Some(big), Some("html"), false, "decline"),
            (CaptureMode::Ask, Some(small), Some("html"), true, "ask"),
            (CaptureMode::Ask, None, Some("exe"), true, "ask"),
            (CaptureMode::Ask, None, Some("mp4"), false, "ask"),
            (CaptureMode::Direct, Some(big), Some("mp4"), false, "direct"),
            (
                CaptureMode::Direct,
                Some(small),
                Some("mp4"),
                false,
                "decline",
            ),
            (
                CaptureMode::Direct,
                Some(big),
                Some("HTML"),
                false,
                "decline",
            ),
            (
                CaptureMode::Direct,
                Some(small),
                Some("html"),
                true,
                "direct",
            ),
            (CaptureMode::Direct, None, None, false, "direct"),
        ];
        let settings = settings_with(CaptureMode::Ask, 1024, &["html", "htm"]);
        for (mode, size, ext, explicit, want) in table {
            let mut s = settings.clone();
            s.capture = mode;
            let name = ext.map(|e| format!("file.{e}"));
            let facts = facts(size, name.as_deref(), explicit);
            let got = decision_name(&decide(&facts, &s));
            assert_eq!(
                got, want,
                "mode {mode:?} size {size:?} ext {ext:?} explicit {explicit}"
            );
        }
    }

    #[test]
    fn a_choice_made_in_the_extension_counts_for_its_site_only() {
        use sluice_core::SiteCaptureRule as Rule;
        use sluice_core::protocol::CaptureReason as Why;
        let capture = |site: Option<&str>, mode: &str, size: u64| {
            serde_json::from_value::<sluice_core::protocol::Capture>(serde_json::json!({
                "request": RequestSpec::new("http://127.0.0.1/a.zip"),
                "file_name": "a.zip", "size": size, "site": site, "site_mode": mode,
            }))
            .unwrap()
        };
        let mut settings = settings_with(CaptureMode::Ask, 1024, &[]);
        let check = |s: &Settings, c: sluice_core::protocol::Capture| {
            let (decision, why) = decide_request(&c, s);
            (decision_name(&decision), why)
        };
        let site = Some("a.test");
        assert_eq!(
            check(&settings, capture(site, "direct", 4096)),
            ("direct", Why::SiteDirect)
        );
        // Size and type filters stay in force.
        assert_eq!(
            check(&settings, capture(site, "direct", 1)),
            ("decline", Why::SizeFilter)
        );
        // Without a site there is nothing the choice could be about.
        assert_eq!(
            check(&settings, capture(None, "direct", 4096)),
            ("ask", Why::GlobalAsk)
        );
        // A rule in the app itself comes first.
        settings.capture_site_rules = Some([("a.test".to_string(), Rule::Browser)].into());
        assert_eq!(
            check(&settings, capture(site, "direct", 4096)),
            ("decline", Why::SiteBrowser)
        );
        settings.capture_site_rules = None;
        settings.capture = CaptureMode::Direct;
        assert_eq!(
            check(&settings, capture(site, "ask", 4096)),
            ("ask", Why::SiteAsk)
        );
        settings.capture = CaptureMode::Off;
        assert_eq!(
            check(&settings, capture(site, "direct", 4096)),
            ("decline", Why::GlobalOff)
        );
    }

    #[test]
    fn skip_list_matches_case_and_leading_dot() {
        let skip = vec!["HTML".to_string(), ".jpg".to_string()];
        assert!(ext_is_skipped("html", &skip));
        assert!(ext_is_skipped("jpg", &skip));
        assert!(!ext_is_skipped("mp4", &skip));
        assert!(!ext_is_skipped("", &skip));
    }

    #[test]
    fn url_scheme_table() {
        assert!(checked_url(&RequestSpec::new("http://127.0.0.1/a")).is_ok());
        assert!(checked_url(&RequestSpec::new("https://example.test/a?x=1")).is_ok());
        assert!(checked_url(&RequestSpec::new("ftp://example.test/a")).is_ok());
        for bad in [
            "file:///C:/a",
            "javascript:alert(1)",
            "magnet:?xt=urn",
            "ed2k://|file|a|",
            "data:text/plain,hi",
            "not a url",
            "",
            "http://",
        ] {
            let err = checked_url(&RequestSpec::new(bad)).unwrap_err();
            assert_eq!(err.kind, ErrorKind::InvalidInput, "{bad:?}");
            assert!(err.message.starts_with("无法"), "{}", err.message);
        }
    }

    #[test]
    fn dedupe_key_ignores_outer_whitespace() {
        let a = RequestSpec::new(" https://x.test/f?sig=1 ");
        let b = RequestSpec::new("https://x.test/f?sig=1");
        assert_eq!(dedupe_key(&a), dedupe_key(&b));
        let c = RequestSpec::new("https://x.test/f?sig=2");
        assert_ne!(dedupe_key(&a), dedupe_key(&c));
    }
}

#[cfg(test)]
#[test]
fn site_capture_never_lowers_protection_or_bypasses_filters() {
    use crate::site_policy::{SitePolicyInput, SiteRule};

    let mut settings = Settings {
        capture: CaptureMode::Ask,
        capture_min_bytes: 1024,
        ..Settings::default()
    };
    let mut input = SitePolicyInput {
        origin_site: Some("127.0.0.1".into()),
        consent: true,
        global_mode: CaptureMode::Direct,
        rule: SiteRule::Direct,
        origin_known: true,
        has_site_deny: false,
        pause: None,
        now_ms: 0,
        override_supported: true,
    };
    let decide_for_site =
        |facts: &CaptureFacts<'_>, settings: &Settings, site: &SitePolicyInput| {
            let mut site = site.clone();
            site.global_mode = settings.capture;
            evaluate_site(facts, settings, &site, true, false).0
        };
    let facts = CaptureFacts {
        size: Some(4096),
        file_name: Some("file.zip"),
        explicit: false,
    };
    assert!(matches!(
        decide_for_site(&facts, &settings, &input),
        Decision::Ask
    ));
    settings.capture = CaptureMode::Off;
    assert!(matches!(
        decide_for_site(&facts, &settings, &input),
        Decision::Decline
    ));
    settings.capture = CaptureMode::Direct;
    input.rule = SiteRule::Ask;
    assert!(matches!(
        decide_for_site(&facts, &settings, &input),
        Decision::Ask
    ));
    let small = CaptureFacts {
        size: Some(1),
        ..facts
    };
    assert!(matches!(
        decide_for_site(&small, &settings, &input),
        Decision::Decline
    ));
    let unknown = CaptureFacts {
        size: None,
        ..facts
    };
    assert!(matches!(
        decide_for_site(&unknown, &settings, &input),
        Decision::Decline
    ));
    input.rule = SiteRule::Browser;
    assert!(matches!(
        decide_for_site(&facts, &settings, &input),
        Decision::Decline
    ));
    let manual = CaptureFacts {
        explicit: true,
        ..facts
    };
    assert!(matches!(
        decide_for_site(&manual, &settings, &input),
        Decision::Direct
    ));
    input.consent = false;
    assert!(matches!(
        decide_for_site(&manual, &settings, &input),
        Decision::Decline
    ));
}
