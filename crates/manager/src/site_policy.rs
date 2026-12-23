//! Pure site-rule policy (task 07, manager side).
//!
//! The extension owns the rule editor and the per-request decision; the manager
//! re-checks the final policy for a capture so a forged or stale site hint can
//! never raise what the global settings already refuse. No IO, no clock:
//! `now_ms` is passed in, so every branch is a pure function.
//!
//! Decision order (same as `extension/lib/sites.js`):
//! consent -> global off -> active pause -> site deny -> unknown origin ->
//! site/global mode (ask/direct overrides only when the backend can honor them).
//!
//! The hook into `capture.rs` is the integrator's; see the task 07 report.

use sluice_core::CaptureMode;

/// Length of the global "pause automatic takeover" window.
pub const PAUSE_DURATION_MS: u64 = 15 * 60 * 1000;
/// How far the wall clock may sit before `set_at` before a pause is distrusted.
pub const PAUSE_CLOCK_SKEW_MS: u64 = 5000;
/// Longest host name accepted; a DNS name is at most 253 bytes.
const MAX_HOST_LEN: usize = 253;

/// Rule stored for one exact host. `Follow` means "no rule".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SiteRule {
    #[default]
    Follow,
    Direct,
    Ask,
    Browser,
}

/// Where the effective mode came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleSource {
    Global,
    Site,
    TemporaryPause,
}

/// What the browser should do for one automatic capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectiveMode {
    Ask,
    Direct,
    /// Leave the download to Chrome.
    Browser,
    Off,
}

/// Why a rule or restriction decided the outcome; `None` when it is plain global mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BypassReason {
    NoConsent,
    GlobalOff,
    Pause,
    SiteBrowser,
    OriginUnknownRestricted,
    OverrideUnsupported,
}

/// The `SiteDecision` shared with the extension (contracts.md section 2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiteDecision {
    pub origin_site: Option<String>,
    pub rule_source: RuleSource,
    pub effective_mode: EffectiveMode,
    pub bypass_reason: Option<BypassReason>,
}

impl RuleSource {
    /// The string the extension and contracts use.
    pub fn as_str(self) -> &'static str {
        match self {
            RuleSource::Global => "global",
            RuleSource::Site => "site",
            RuleSource::TemporaryPause => "temporary-pause",
        }
    }
}

impl EffectiveMode {
    pub fn as_str(self) -> &'static str {
        match self {
            EffectiveMode::Ask => "ask",
            EffectiveMode::Direct => "direct",
            EffectiveMode::Browser => "browser",
            EffectiveMode::Off => "off",
        }
    }
}

impl BypassReason {
    pub fn as_str(self) -> &'static str {
        match self {
            BypassReason::NoConsent => "no-consent",
            BypassReason::GlobalOff => "global-off",
            BypassReason::Pause => "pause",
            BypassReason::SiteBrowser => "site-browser",
            BypassReason::OriginUnknownRestricted => "origin-unknown-restricted",
            BypassReason::OverrideUnsupported => "override-unsupported",
        }
    }
}

/// Absolute expiry of the temporary pause, as stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pause {
    pub until_ms: u64,
    pub set_at_ms: u64,
}

/// Everything the decision depends on, captured once.
#[derive(Debug, Clone)]
pub struct SitePolicyInput {
    /// Normalized initiating host, when known.
    pub origin_site: Option<String>,
    pub consent: bool,
    pub global_mode: CaptureMode,
    pub rule: SiteRule,
    pub origin_known: bool,
    /// True when any site has the `browser` rule (unknown origins then go to Chrome).
    pub has_site_deny: bool,
    pub pause: Option<Pause>,
    pub now_ms: u64,
    /// Whether the backend can honor a per-site `ask` / `direct` override.
    pub override_supported: bool,
}

/// Lowercases and validates an exact host name. The extension does IDNA
/// normalization; anything non-ASCII or otherwise odd is rejected, never guessed.
pub fn normalize_host(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if let Some(inner) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        return normalize_ipv6(inner);
    }
    if trimmed.matches(':').count() >= 2 {
        return normalize_ipv6(trimmed);
    }
    let trimmed = trimmed.strip_suffix('.').unwrap_or(trimmed);
    if trimmed.is_empty() || trimmed.len() > MAX_HOST_LEN {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if !lower
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
    {
        return None;
    }
    if lower.starts_with('.') || lower.contains("..") {
        return None;
    }
    let labels: Vec<&str> = lower.split('.').collect();
    if labels
        .iter()
        .any(|l| l.is_empty() || l.len() > 63 || l.starts_with('-') || l.ends_with('-'))
    {
        return None;
    }
    match url::Host::parse(&lower).ok()? {
        url::Host::Domain(host) => Some(host),
        url::Host::Ipv4(ip) => Some(ip.to_string()),
        url::Host::Ipv6(_) => None,
    }
}

fn normalize_ipv6(raw: &str) -> Option<String> {
    let ip: std::net::Ipv6Addr = raw.parse().ok()?;
    let bracketed = url::Host::<String>::Ipv6(ip).to_string();
    Some(bracketed[1..bracketed.len() - 1].to_owned())
}

/// True only when a pause is well-formed, not past its 15-minute span and `now_ms`
/// lies inside it. An expired, corrupt or far-rolled-back pause never applies.
pub fn pause_active(pause: Option<Pause>, now_ms: u64) -> bool {
    let Some(p) = pause else { return false };
    if p.until_ms == 0 || p.set_at_ms == 0 || p.until_ms <= p.set_at_ms {
        return false;
    }
    if p.until_ms - p.set_at_ms > PAUSE_DURATION_MS {
        return false;
    }
    if now_ms.saturating_add(PAUSE_CLOCK_SKEW_MS) < p.set_at_ms {
        return false;
    }
    now_ms < p.until_ms
}

fn mode_of(global: CaptureMode) -> EffectiveMode {
    match global {
        CaptureMode::Ask => EffectiveMode::Ask,
        CaptureMode::Direct => EffectiveMode::Direct,
        CaptureMode::Off => EffectiveMode::Off,
    }
}

/// Applies the decision order to one capture.
///
/// The order is the same as `buildSiteDecision` in `extension/lib/sites.js`:
/// consent -> global off -> temporary pause -> unknown origin -> site deny ->
/// site ask/direct (only with backend override support) -> global mode.
pub fn decide(input: &SitePolicyInput) -> SiteDecision {
    let origin_site = input.origin_site.clone();
    if !input.consent {
        return SiteDecision {
            origin_site,
            rule_source: RuleSource::Global,
            effective_mode: EffectiveMode::Off,
            bypass_reason: Some(BypassReason::NoConsent),
        };
    }
    if input.global_mode == CaptureMode::Off {
        return SiteDecision {
            origin_site,
            rule_source: RuleSource::Global,
            effective_mode: EffectiveMode::Off,
            bypass_reason: Some(BypassReason::GlobalOff),
        };
    }
    if pause_active(input.pause, input.now_ms) {
        return SiteDecision {
            origin_site,
            rule_source: RuleSource::TemporaryPause,
            effective_mode: EffectiveMode::Browser,
            bypass_reason: Some(BypassReason::Pause),
        };
    }
    if !input.origin_known {
        if input.has_site_deny {
            return SiteDecision {
                origin_site,
                rule_source: RuleSource::Global,
                effective_mode: EffectiveMode::Browser,
                bypass_reason: Some(BypassReason::OriginUnknownRestricted),
            };
        }
        return SiteDecision {
            origin_site,
            rule_source: RuleSource::Global,
            effective_mode: mode_of(input.global_mode),
            bypass_reason: None,
        };
    }
    match input.rule {
        SiteRule::Browser => SiteDecision {
            origin_site,
            rule_source: RuleSource::Site,
            effective_mode: EffectiveMode::Browser,
            bypass_reason: Some(BypassReason::SiteBrowser),
        },
        SiteRule::Ask | SiteRule::Direct if !input.override_supported => SiteDecision {
            origin_site,
            rule_source: RuleSource::Global,
            effective_mode: mode_of(input.global_mode),
            bypass_reason: Some(BypassReason::OverrideUnsupported),
        },
        SiteRule::Ask => SiteDecision {
            origin_site,
            rule_source: RuleSource::Site,
            effective_mode: EffectiveMode::Ask,
            bypass_reason: None,
        },
        SiteRule::Direct => SiteDecision {
            origin_site,
            rule_source: RuleSource::Site,
            effective_mode: EffectiveMode::Direct,
            bypass_reason: None,
        },
        SiteRule::Follow => SiteDecision {
            origin_site,
            rule_source: RuleSource::Global,
            effective_mode: mode_of(input.global_mode),
            bypass_reason: None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_000_000;

    #[test]
    fn shared_site_policy_contract() {
        use crate::capture::{CaptureFacts, filter};
        use serde_json::{Value, json};
        use sluice_core::Settings;

        let table: Value = serde_json::from_str(include_str!(
            "../../../extension/test/fixtures/site-policy-table.json"
        ))
        .unwrap();
        let rows = table["rows"].as_array().unwrap();
        assert!(rows.len() >= 30);
        for row in rows {
            let i = &row["input"];
            let known = i["originKnown"].as_bool().unwrap();
            let global_mode = match i["globalMode"].as_str().unwrap() {
                "ask" => CaptureMode::Ask,
                "direct" => CaptureMode::Direct,
                "off" => CaptureMode::Off,
                other => panic!("unknown global mode {other}"),
            };
            let rule = match i["rule"].as_str().unwrap() {
                "follow" => SiteRule::Follow,
                "ask" => SiteRule::Ask,
                "direct" => SiteRule::Direct,
                "browser" => SiteRule::Browser,
                other => panic!("unknown rule {other}"),
            };
            let input = SitePolicyInput {
                origin_site: known.then(|| "a.test".into()),
                consent: i["consent"].as_bool().unwrap(),
                global_mode,
                rule,
                origin_known: known,
                has_site_deny: i["hasSiteDeny"].as_bool().unwrap(),
                pause: i["pause"]["until"]
                    .as_u64()
                    .zip(i["pause"]["setAt"].as_u64())
                    .map(|(until_ms, set_at_ms)| Pause {
                        until_ms,
                        set_at_ms,
                    }),
                now_ms: i["now"].as_u64().unwrap(),
                override_supported: i["overrideSupported"].as_bool().unwrap(),
            };
            // The browser owns request provenance and Alt. These inputs model
            // the decisions taken before a capture reaches the manager.
            let download = &i["download"];
            let unsafe_request = download["method"].as_str().is_some_and(|m| m != "GET")
                || download["incognito"].as_bool() == Some(true)
                || download["byExtensionId"].as_str().is_some();
            let facts = CaptureFacts {
                size: i["size"].as_u64(),
                file_name: None,
                explicit: false,
            };
            let settings = Settings {
                capture_min_bytes: i["minBytes"].as_u64().unwrap_or_default(),
                ..Settings::default()
            };
            let decision = decide(&input);
            let mut mode = decision.effective_mode;
            let mut source = decision.rule_source;
            let mut reason = decision.bypass_reason.map(BypassReason::as_str);
            if input.consent && (unsafe_request || i["altHeld"].as_bool().unwrap()) {
                mode = EffectiveMode::Browser;
                source = RuleSource::Global;
                reason = Some(if unsafe_request { "safety" } else { "alt" });
            } else if takes(mode) && filter(&facts, &settings).is_some() {
                mode = EffectiveMode::Browser;
                source = RuleSource::Global;
                reason = Some("filter");
            }
            assert_eq!(
                json!({
                    "take": takes(mode),
                    "effectiveMode": mode.as_str(),
                    "ruleSource": source.as_str(),
                    "bypassReason": reason,
                }),
                row["expected"],
                "{}",
                row["name"]
            );
        }
    }

    #[test]
    fn shared_ascii_host_contract() {
        let table: serde_json::Value = serde_json::from_str(include_str!(
            "../../../extension/test/fixtures/site-host-table.json"
        ))
        .unwrap();
        for row in table["rows"].as_array().unwrap() {
            let raw = row["input"].as_str().unwrap();
            let expected = if raw.is_ascii() {
                row["host"].as_str()
            } else {
                None
            };
            assert_eq!(normalize_host(raw).as_deref(), expected, "{raw:?}");
        }
    }
    const PAUSED: Option<Pause> = Some(Pause {
        until_ms: NOW + PAUSE_DURATION_MS,
        set_at_ms: NOW,
    });

    fn input() -> SitePolicyInput {
        SitePolicyInput {
            origin_site: Some("a.test".into()),
            consent: true,
            global_mode: CaptureMode::Ask,
            rule: SiteRule::Follow,
            origin_known: true,
            has_site_deny: false,
            pause: None,
            now_ms: NOW,
            override_supported: true,
        }
    }

    fn takes(mode: EffectiveMode) -> bool {
        matches!(mode, EffectiveMode::Ask | EffectiveMode::Direct)
    }

    #[test]
    fn normalize_host_is_exact_and_rejects_junk() {
        assert_eq!(normalize_host("Site-A.Test."), Some("site-a.test".into()));
        assert_eq!(normalize_host("127.0.0.1"), Some("127.0.0.1".into()));
        let long = "a".repeat(300);
        for bad in [
            "",
            " ",
            "a b.test",
            "a/b",
            "https://a.test",
            "*.a.test",
            "bücher.test",
            "a..test",
            "-a.test",
            "a-.test",
            "a.test:443",
            long.as_str(),
        ] {
            assert_eq!(normalize_host(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn pause_is_bounded_validated_and_never_negative() {
        assert_eq!(PAUSE_DURATION_MS, 900_000);
        assert!(pause_active(PAUSED, NOW));
        assert!(pause_active(PAUSED, NOW + PAUSE_DURATION_MS - 1));
        assert!(!pause_active(PAUSED, NOW + PAUSE_DURATION_MS));
        assert!(!pause_active(PAUSED, u64::MAX));
        // Corrupt shapes.
        assert!(!pause_active(None, NOW));
        assert!(!pause_active(
            Some(Pause {
                until_ms: 0,
                set_at_ms: 0
            }),
            NOW
        ));
        assert!(!pause_active(
            Some(Pause {
                until_ms: NOW,
                set_at_ms: NOW
            }),
            NOW
        ));
        assert!(!pause_active(
            Some(Pause {
                until_ms: NOW,
                set_at_ms: NOW + 10
            }),
            NOW
        ));
        assert!(!pause_active(
            Some(Pause {
                until_ms: NOW + PAUSE_DURATION_MS + 1,
                set_at_ms: NOW
            }),
            NOW
        ));
        // Clock rolled back beyond the skew tolerance: distrust the pause.
        assert!(!pause_active(PAUSED, NOW - PAUSE_CLOCK_SKEW_MS - 1));
        assert!(pause_active(PAUSED, NOW - PAUSE_CLOCK_SKEW_MS));
        // `set_at` in the future by a few ms is still a live pause.
        assert!(pause_active(
            Some(Pause {
                until_ms: 9000,
                set_at_ms: 5000
            }),
            4990
        ));
        // A clock rolled back before the tolerance disables the pause.
        assert!(!pause_active(
            Some(Pause {
                until_ms: 1_009_000,
                set_at_ms: 1_000_000
            }),
            0
        ));
    }

    #[test]
    fn site_rule_browser_always_leaves_to_browser() {
        for global_mode in [CaptureMode::Ask, CaptureMode::Direct, CaptureMode::Off] {
            for override_supported in [true, false] {
                let d = decide(&SitePolicyInput {
                    rule: SiteRule::Browser,
                    global_mode,
                    override_supported,
                    ..input()
                });
                // Global off keeps its own reason; otherwise the site deny decides.
                if global_mode == CaptureMode::Off {
                    assert_eq!(d.effective_mode, EffectiveMode::Off);
                    assert_eq!(d.rule_source, RuleSource::Global);
                    assert_eq!(d.bypass_reason, Some(BypassReason::GlobalOff));
                } else {
                    assert_eq!(d.effective_mode, EffectiveMode::Browser, "{global_mode:?}");
                    assert_eq!(d.rule_source, RuleSource::Site);
                    assert_eq!(d.bypass_reason, Some(BypassReason::SiteBrowser));
                }
            }
        }
    }

    #[test]
    fn site_ask_and_direct_only_apply_with_backend_support() {
        // global direct + site ask
        let d = decide(&SitePolicyInput {
            global_mode: CaptureMode::Direct,
            rule: SiteRule::Ask,
            ..input()
        });
        assert_eq!(d.effective_mode, EffectiveMode::Ask);
        assert_eq!(d.rule_source, RuleSource::Site);
        assert_eq!(d.bypass_reason, None);
        let d = decide(&SitePolicyInput {
            global_mode: CaptureMode::Direct,
            rule: SiteRule::Ask,
            override_supported: false,
            ..input()
        });
        assert_eq!(d.effective_mode, EffectiveMode::Direct);
        assert_eq!(d.rule_source, RuleSource::Global);
        assert_eq!(d.bypass_reason, Some(BypassReason::OverrideUnsupported));
        // global ask + site direct
        let d = decide(&SitePolicyInput {
            global_mode: CaptureMode::Ask,
            rule: SiteRule::Direct,
            ..input()
        });
        assert_eq!(d.effective_mode, EffectiveMode::Direct);
        assert_eq!(d.rule_source, RuleSource::Site);
        let d = decide(&SitePolicyInput {
            global_mode: CaptureMode::Ask,
            rule: SiteRule::Direct,
            override_supported: false,
            ..input()
        });
        assert_eq!(d.effective_mode, EffectiveMode::Ask);
        assert_eq!(d.rule_source, RuleSource::Global);
        assert_eq!(d.bypass_reason, Some(BypassReason::OverrideUnsupported));
        // follow: plain global mode, nothing to explain.
        for global_mode in [CaptureMode::Ask, CaptureMode::Direct] {
            let d = decide(&SitePolicyInput {
                global_mode,
                rule: SiteRule::Follow,
                ..input()
            });
            assert_eq!(d.rule_source, RuleSource::Global);
            assert_eq!(d.bypass_reason, None);
        }
    }

    #[test]
    fn site_direct_and_ask_never_beat_global_off() {
        for rule in [
            SiteRule::Direct,
            SiteRule::Ask,
            SiteRule::Browser,
            SiteRule::Follow,
        ] {
            for override_supported in [true, false] {
                let d = decide(&SitePolicyInput {
                    global_mode: CaptureMode::Off,
                    rule,
                    override_supported,
                    ..input()
                });
                assert_eq!(d.effective_mode, EffectiveMode::Off, "{rule:?}");
                assert_eq!(d.rule_source, RuleSource::Global);
                assert_eq!(d.bypass_reason, Some(BypassReason::GlobalOff));
            }
        }
    }

    #[test]
    fn no_consent_disables_all_rules() {
        for rule in [SiteRule::Direct, SiteRule::Ask, SiteRule::Browser] {
            let d = decide(&SitePolicyInput {
                consent: false,
                rule,
                ..input()
            });
            assert_eq!(d.effective_mode, EffectiveMode::Off);
            assert_eq!(d.rule_source, RuleSource::Global);
            assert_eq!(d.bypass_reason, Some(BypassReason::NoConsent));
        }
    }

    #[test]
    fn active_pause_is_global_and_expiry_restores_rules() {
        let d = decide(&SitePolicyInput {
            rule: SiteRule::Direct,
            pause: PAUSED,
            now_ms: NOW + 1,
            ..input()
        });
        assert_eq!(d.effective_mode, EffectiveMode::Browser);
        assert_eq!(d.rule_source, RuleSource::TemporaryPause);
        assert_eq!(d.bypass_reason, Some(BypassReason::Pause));
        // Expired: the rule is back.
        let d = decide(&SitePolicyInput {
            rule: SiteRule::Direct,
            pause: PAUSED,
            now_ms: NOW + PAUSE_DURATION_MS,
            ..input()
        });
        assert_eq!(d.effective_mode, EffectiveMode::Direct);
        assert_eq!(d.rule_source, RuleSource::Site);
        assert_eq!(d.bypass_reason, None);
        // Corrupt long pause does nothing.
        let d = decide(&SitePolicyInput {
            rule: SiteRule::Direct,
            pause: Some(Pause {
                until_ms: NOW + 10 * PAUSE_DURATION_MS,
                set_at_ms: NOW,
            }),
            now_ms: NOW + 1,
            ..input()
        });
        assert_eq!(d.effective_mode, EffectiveMode::Direct);
        // A pause never changes global off.
        let d = decide(&SitePolicyInput {
            global_mode: CaptureMode::Off,
            rule: SiteRule::Direct,
            pause: PAUSED,
            now_ms: NOW + 1,
            ..input()
        });
        assert_eq!(d.effective_mode, EffectiveMode::Off);
        assert_eq!(d.rule_source, RuleSource::Global);
    }

    #[test]
    fn unknown_origin_follows_global_or_leaves_to_browser_when_restricted() {
        // Follow global.
        let d = decide(&SitePolicyInput {
            origin_known: false,
            ..input()
        });
        assert_eq!(d.effective_mode, EffectiveMode::Ask);
        assert_eq!(d.rule_source, RuleSource::Global);
        assert_eq!(d.bypass_reason, None);
        // An explicit site deny exists: leaving the unknown origin to Chrome.
        for global_mode in [CaptureMode::Ask, CaptureMode::Direct] {
            let d = decide(&SitePolicyInput {
                origin_known: false,
                has_site_deny: true,
                global_mode,
                ..input()
            });
            assert_eq!(d.effective_mode, EffectiveMode::Browser);
            assert_eq!(d.rule_source, RuleSource::Global);
            assert_eq!(d.bypass_reason, Some(BypassReason::OriginUnknownRestricted));
        }
        // A rule for some host is never consulted for an unknown origin.
        let d = decide(&SitePolicyInput {
            origin_known: false,
            rule: SiteRule::Direct,
            ..input()
        });
        assert_eq!(d.effective_mode, EffectiveMode::Ask);
        // Global off with an unknown origin stays off, not browser-deny.
        let d = decide(&SitePolicyInput {
            origin_known: false,
            has_site_deny: true,
            global_mode: CaptureMode::Off,
            ..input()
        });
        assert_eq!(d.effective_mode, EffectiveMode::Off);
        assert_eq!(d.bypass_reason, Some(BypassReason::GlobalOff));
    }

    #[test]
    fn site_policy_truth_table_is_monotone() {
        let rules = [
            SiteRule::Follow,
            SiteRule::Direct,
            SiteRule::Ask,
            SiteRule::Browser,
        ];
        let globals = [CaptureMode::Ask, CaptureMode::Direct, CaptureMode::Off];
        let pauses = [
            None,
            PAUSED,
            Some(Pause {
                until_ms: NOW - 1,
                set_at_ms: NOW - 1 - PAUSE_DURATION_MS,
            }),
        ];
        for global_mode in globals {
            for rule in rules {
                for consent in [true, false] {
                    for origin_known in [true, false] {
                        for has_site_deny in [false, true] {
                            for pause in pauses {
                                for override_supported in [true, false] {
                                    let d = decide(&SitePolicyInput {
                                        origin_site: if origin_known {
                                            Some("a.test".into())
                                        } else {
                                            None
                                        },
                                        consent,
                                        global_mode,
                                        rule,
                                        origin_known,
                                        has_site_deny,
                                        pause,
                                        now_ms: NOW + 1,
                                        override_supported,
                                    });
                                    let baseline = decide(&SitePolicyInput {
                                        origin_site: None,
                                        consent,
                                        global_mode,
                                        rule: SiteRule::Follow,
                                        origin_known,
                                        has_site_deny,
                                        pause,
                                        now_ms: NOW + 1,
                                        override_supported,
                                    });
                                    // Monotonicity: a site rule never turns a
                                    // "do not take over" baseline into a takeover.
                                    if !takes(baseline.effective_mode) {
                                        assert!(
                                            !takes(d.effective_mode),
                                            "{global_mode:?}/{rule:?}/{consent}/{origin_known}/{pause:?}"
                                        );
                                    }
                                    // Site browser only ever declines.
                                    if rule == SiteRule::Browser
                                        && origin_known
                                        && consent
                                        && global_mode != CaptureMode::Off
                                        && !pause_active(pause, NOW + 1)
                                    {
                                        assert_eq!(
                                            d.effective_mode,
                                            EffectiveMode::Browser,
                                            "{global_mode:?}"
                                        );
                                        assert_eq!(d.rule_source, RuleSource::Site);
                                    }
                                    // Site direct/ask never raise anything above the global mode
                                    // unless the backend honors overrides.
                                    if matches!(rule, SiteRule::Direct | SiteRule::Ask)
                                        && !override_supported
                                    {
                                        assert_eq!(
                                            d.effective_mode, baseline.effective_mode,
                                            "{global_mode:?}/{rule:?}"
                                        );
                                    }
                                    // Effective direct only from global direct or a supported site direct
                                    // with consent, known origin, no pause and global not off.
                                    if d.effective_mode == EffectiveMode::Direct {
                                        let allowed = consent
                                            && global_mode != CaptureMode::Off
                                            && !pause_active(pause, NOW + 1)
                                            && (global_mode == CaptureMode::Direct
                                                || (rule == SiteRule::Direct
                                                    && origin_known
                                                    && override_supported));
                                        assert!(
                                            allowed,
                                            "{global_mode:?}/{rule:?}/{consent}/{origin_known}/{override_supported}"
                                        );
                                    }
                                    // An expired pause never sets the source.
                                    if pause.is_none_or(|p| !pause_active(Some(p), NOW + 1)) {
                                        assert_ne!(d.rule_source, RuleSource::TemporaryPause);
                                    }
                                    if global_mode == CaptureMode::Off && consent {
                                        assert_eq!(d.effective_mode, EffectiveMode::Off);
                                        assert_eq!(d.bypass_reason, Some(BypassReason::GlobalOff));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn decision_wire_names_match_the_extension() {
        let d = decide(&SitePolicyInput {
            rule: SiteRule::Browser,
            ..input()
        });
        assert_eq!(d.rule_source.as_str(), "site");
        assert_eq!(d.effective_mode.as_str(), "browser");
        assert_eq!(
            d.bypass_reason.map(BypassReason::as_str),
            Some("site-browser")
        );
        let d = decide(&SitePolicyInput {
            rule: SiteRule::Direct,
            pause: PAUSED,
            now_ms: NOW + 1,
            ..input()
        });
        assert_eq!(d.rule_source.as_str(), "temporary-pause");
        assert_eq!(d.bypass_reason.map(BypassReason::as_str), Some("pause"));
        let d = decide(&SitePolicyInput {
            origin_known: false,
            has_site_deny: true,
            ..input()
        });
        assert_eq!(
            d.bypass_reason.map(BypassReason::as_str),
            Some("origin-unknown-restricted")
        );
        assert_eq!(d.effective_mode.as_str(), "browser");
        assert_eq!(
            decide(&SitePolicyInput {
                consent: false,
                ..input()
            })
            .bypass_reason
            .map(BypassReason::as_str),
            Some("no-consent")
        );
        assert_eq!(
            decide(&SitePolicyInput {
                global_mode: CaptureMode::Off,
                ..input()
            })
            .bypass_reason
            .map(BypassReason::as_str),
            Some("global-off")
        );
        assert_eq!(
            decide(&SitePolicyInput {
                rule: SiteRule::Direct,
                override_supported: false,
                ..input()
            })
            .bypass_reason
            .map(BypassReason::as_str),
            Some("override-unsupported")
        );
    }
}
