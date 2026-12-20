//! Local, opt-in prefix mappings. No executable code or plugin network access.
use crate::{app::NewPanel, i18n::Lang, settings::group, theme::*, widgets::*};
use eframe::egui::{ScrollArea, TextEdit, Ui};
use serde_json::{Value, json};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

const EXAMPLE: &str = include_str!("../example-rule.json");
const LIMIT: usize = 32;

#[derive(Clone)]
struct Rule {
    id: String,
    from: String,
    to: String,
    enabled: bool,
}

fn slug(s: &str) -> bool {
    !matches!(s, "" | "." | "..")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn prefix(s: &str) -> Option<String> {
    let u = url::Url::parse(s).ok()?;
    let url::Host::Domain(domain) = u.host()? else {
        return None;
    };
    let path = u.path().strip_prefix('/')?;
    (s.len() <= 512
        && domain.contains('.')
        && domain.split('.').all(|part| {
            !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
        && !domain.ends_with(".localhost")
        && s == format!("https://{domain}{}", u.path())
        && (path.is_empty() || path.strip_suffix('/')?.split('/').all(slug)))
    .then(|| s.to_owned())
}

fn parse(input: &str) -> Option<Rule> {
    if input.len() > 4096 {
        return None;
    }
    let v: Value = serde_json::from_str(input).ok()?;
    let id = v["id"].as_str()?;
    let from = prefix(v["from"].as_str()?)?;
    let to = prefix(v["to"].as_str()?)?;
    (v.as_object()?.len() == 3 && slug(id) && id.len() <= 48 && from != to).then(|| Rule {
        id: id.into(),
        from,
        to,
        enabled: true,
    })
}

impl Rule {
    fn resolve(&self, link: &str) -> Option<String> {
        if !self.enabled || link.len() > 4096 || link.chars().any(char::is_whitespace) {
            return None;
        }
        let tail = link.strip_prefix(&self.from)?.split(['?', '#']).next()?;
        tail.split('/')
            .all(slug)
            .then(|| format!("{}{tail}", self.to))
    }
    fn scope(&self, ui: &mut Ui, lang: Lang) {
        ui.label(sbt(&self.id, 14.0, text()));
        for (label, value) in [
            (lang.t("匹配", "Match"), &self.from),
            (lang.t("改为", "Target"), &self.to),
        ] {
            wrap_label(ui, &format!("{label}  {value}"), 13.0, text2());
        }
    }
}

fn read_rules(path: &Path) -> Option<(Vec<Rule>, usize)> {
    let file = match fs::File::open(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some((vec![], 0)),
        f => f.ok()?,
    };
    let mut buf = Vec::new();
    file.take(65537).read_to_end(&mut buf).ok()?;
    if buf.len() > 65536 {
        return None;
    }
    let items: Vec<Value> = serde_json::from_slice(&buf).ok()?;
    if items.len() > LIMIT {
        return None;
    }
    let total = items.len();
    let mut rules = Vec::new();
    for item in items {
        let (Some(mut r), Some(enabled)) =
            (parse(&item["rule"].to_string()), item["enabled"].as_bool())
        else {
            continue;
        };
        r.enabled = enabled;
        if rules
            .iter()
            .any(|old: &Rule| old.id == r.id || old.from == r.from)
        {
            continue;
        }
        rules.push(r);
    }
    let skipped = total - rules.len();
    Some((rules, skipped))
}

pub struct Plugins {
    path: Option<PathBuf>,
    rules: Vec<Rule>,
    draft: String,
    broken: bool,
    save_failed: bool,
    skipped: usize,
}

impl Plugins {
    pub fn new(ephemeral: bool) -> Self {
        if ephemeral {
            return Self::load(None);
        }
        let env = |k: &str| {
            std::env::var_os(k)
                .filter(|v| !v.to_string_lossy().trim().is_empty())
                .map(PathBuf::from)
        };
        let home = env("SLUICE_HOME")
            .or_else(|| env("LOCALAPPDATA").map(|d| d.join("Sluice")))
            .or_else(|| env("USERPROFILE").map(|d| d.join("AppData/Local/Sluice")));
        let mut state = Self::load(home.map(|d| d.join("link-rules.json")));
        state.broken |= state.path.is_none();
        state
    }
    fn load(path: Option<PathBuf>) -> Self {
        let data = path.as_deref().map_or(Some((vec![], 0)), read_rules);
        let broken = data.is_none();
        let (rules, skipped) = data.unwrap_or_default();
        Self {
            path,
            broken,
            skipped,
            rules,
            draft: String::new(),
            save_failed: false,
        }
    }
    fn save(&mut self, next: Vec<Rule>) -> bool {
        if self.broken {
            return false;
        }
        if let Some(path) = &self.path {
            let data: Vec<_> = next
                .iter()
                .map(|r| json!({"enabled":r.enabled,"rule":{"id":r.id,"from":r.from,"to":r.to}}))
                .collect();
            let temp = path.with_extension(format!("{}.tmp", std::process::id()));
            if fs::create_dir_all(path.parent().unwrap())
                .and_then(|_| fs::write(&temp, json!(data).to_string()))
                .and_then(|_| fs::rename(&temp, path))
                .is_err()
            {
                self.save_failed = true;
                return false;
            }
        }
        self.save_failed = false;
        self.skipped = 0;
        self.rules = next;
        true
    }
    fn change(&mut self, i: usize, remove: bool) {
        let mut next = self.rules.clone();
        if remove {
            next.remove(i);
        } else {
            next[i].enabled = !next[i].enabled;
        }
        self.save(next);
    }
    fn approve(&mut self, mut r: Rule) {
        if let Some(old) = self.rules.iter().find(|old| old.id == r.id) {
            r.enabled = old.enabled;
        }
        let mut next = self.rules.clone();
        next.retain(|old| old.id != r.id);
        if next.len() >= LIMIT || next.iter().any(|old| old.from == r.from) {
            return;
        }
        next.push(r);
        if self.save(next) {
            self.draft.clear()
        }
    }
    pub fn ui(&mut self, ui: &mut Ui, lang: Lang) {
        if self.broken {
            wrap_label(
                ui,
                lang.t(
                    "无法读取 link-rules.json，已停止加载和写入。",
                    "Cannot read link-rules.json. Rules and edits are disabled.",
                ),
                13.0,
                danger(),
            );
            return;
        }
        if self.save_failed {
            ui.colored_label(
                danger(),
                lang.t("保存失败，未改变规则。", "Save failed. Rules unchanged."),
            );
        }
        if self.skipped > 0 {
            wrap_label(ui,lang.t("已跳过无效或重复的规则，保存更改时将移除这些条目。","Invalid or duplicate rules skipped. Saving changes will discard those entries."),13.0,warning());
        }
        let mut action = None;
        for (i, r) in self.rules.iter().enumerate() {
            group(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 6.0;
                r.scope(ui, lang);
                ui.horizontal_wrapped(|ui| {
                    let label = if r.enabled {
                        lang.t("停用", "Disable")
                    } else {
                        lang.t("启用", "Enable")
                    };
                    if button(ui, label).clicked() {
                        action = Some((i, false))
                    }
                    if danger_button(ui, lang.t("移除", "Remove")).clicked() {
                        action = Some((i, true))
                    }
                });
            });
        }
        if let Some((i, remove)) = action {
            self.change(i, remove)
        }
        group(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            ui.label(sbt(
                lang.t("添加链接解析规则", "Add a link rule"),
                15.0,
                text(),
            ));
            wrap_label(ui,lang.t("粘贴 JSON。新建单个下载时，匹配最具体的前缀，点击应用才替换。规则不能运行脚本、联网或读取文件。","Paste JSON. The longest matching prefix suggests a replacement for a single new download. Apply it manually. Rules cannot run code, access files or make requests."),13.0,text2());
            if button(ui, lang.t("载入 GitHub 示例", "Load GitHub example")).clicked() {
                self.draft = EXAMPLE.into()
            }
            ScrollArea::vertical()
                .id_salt("rule-editor")
                .max_height(150.0)
                .show(ui, |ui| {
                    ui.add(
                        TextEdit::multiline(&mut self.draft)
                            .code_editor()
                            .desired_width(f32::INFINITY)
                            .desired_rows(5)
                            .char_limit(4096),
                    );
                });
            if self.draft.trim().is_empty() {
                return;
            }
            let Some(r) = parse(&self.draft) else {
                wrap_label(ui,lang.t("需要 id、from 和 to。两个 HTTPS 前缀必须以 / 结尾，不支持通配符、端口或参数。","Use id, from and to. HTTPS prefixes must end in / with no wildcard, port or query."),13.0,warning());
                return;
            };
            r.scope(ui, lang);
            let replace = self.rules.iter().any(|old| old.id == r.id);
            if self
                .rules
                .iter()
                .any(|old| old.from == r.from && old.id != r.id)
                || (!replace && self.rules.len() >= LIMIT)
            {
                ui.label(lang.t(
                    "来源前缀重复或已达 32 条上限。",
                    "Duplicate source prefix or 32-rule limit reached.",
                ));
                return;
            }
            wrap_label(ui,lang.t("应用后，Sluice 会将剩余路径发送至目标站点，丢弃参数、片段、登录信息和来源页。请核对目标。","On Apply, Sluice sends the remaining path to the target, dropping queries, fragments, sign-in and referrer. Check the destination."),13.0,text2());
            if primary_button(
                ui,
                if replace {
                    lang.t("授权并替换同名规则", "Approve and replace")
                } else {
                    lang.t("授权并安装", "Approve and install")
                },
            )
            .clicked()
            {
                self.approve(r)
            }
        });
    }

    pub fn suggest(&self, ui: &mut Ui, p: &mut NewPanel, lang: Lang, enter: bool) -> bool {
        let link = p.links.trim();
        let Some((r, url)) = self
            .rules
            .iter()
            .filter_map(|r| Some((r, r.resolve(link)?)))
            .max_by_key(|(r, _)| r.from.len())
        else {
            return false;
        };
        ScrollArea::vertical()
            .id_salt("rule-preview")
            .max_height(64.0)
            .show(ui, |ui| {
                wrap_label(ui, &format!("{} → {url}", r.id), 12.0, text2())
            });
        let response = button(
            ui,
            lang.t(
                "应用并清除登录信息和来源页",
                "Apply and clear sign-in and referrer",
            ),
        );
        let apply = response.clicked() || (enter && response.has_focus());
        if apply {
            apply_url(p, url)
        }
        ui.add_space(6.0);
        apply
    }
}

fn apply_url(p: &mut NewPanel, url: String) {
    p.links = url;
    p.user.clear();
    p.password.clear();
    p.referer.clear();
    p.probe_seq = None;
    p.probe = None;
    p.probe_error = None;
    p.probed.clear();
    p.variant = None;
    if !p.name_edited {
        p.file_name.clear()
    }
}

fn mcp_config(path: &Path) -> String {
    format!(
        "{:#}",
        json!({"mcpServers":{"sluice":{"command":path.to_string_lossy(),"args":["mcp"]}}})
    )
}

pub fn mcp_ui(ui: &mut Ui, lang: Lang) {
    group(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 8.0;
        ui.label(sbt(
            lang.t("连接 AI 客户端", "Connect an AI client"),
            15.0,
            text(),
        ));
        wrap_label(ui,lang.t("客户端按需启动本地 stdio 服务，无需打开监听端口。将以下配置合并到支持 mcpServers 的客户端。","The client starts the local stdio server on demand. No listening port is required. Merge this into a client supporting mcpServers."),13.0,text2());
        let Ok(exe) = std::env::current_exe() else {
            ui.label(lang.t("无法定位程序", "Cannot locate executable"));
            return;
        };
        let path = exe.with_file_name("sluicectl.exe");
        let config = mcp_config(&path);
        wrap_label(ui, &config, 13.0, text());
        if path.is_file() {
            if button(ui, lang.t("复制 MCP 配置", "Copy MCP config")).clicked() {
                ui.ctx().copy_text(config)
            }
        } else {
            ui.colored_label(
                warning(),
                lang.t(
                    "未找到同目录的 sluicectl.exe",
                    "Missing sluicectl.exe beside the app",
                ),
            );
        }
    });
    group(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 8.0;
        ui.label(sbt(
            lang.t("7 个下载工具", "7 download tools"),
            15.0,
            text(),
        ));
        wrap_label(
            ui,
            "add_download · list_downloads · get_download · pause_download · resume_download · tune_download · remove_download",
            13.0,
            text2(),
        );
        wrap_label(ui,lang.t("只连接可信客户端。它可以查看和管理任务，移除时还能删除下载的文件。","Use trusted clients only. They can inspect and manage tasks, including deleting downloaded files."),13.0,warning());
    });
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn disabled_rule_stays_disabled_after_approval() {
        let mut p = Plugins::load(None);
        p.approve(parse(EXAMPLE).unwrap());
        p.change(0, false);
        p.approve(parse(&EXAMPLE.replace("raw.githubusercontent.com", "example.org")).unwrap());
        assert!(!p.rules[0].enabled);
    }

    #[test]
    fn invalid_entry_does_not_disable_other_rules() {
        let ok: Value = serde_json::from_str(EXAMPLE).unwrap();
        let path = std::env::temp_dir().join(format!("sluice-mixed-{}.json", std::process::id()));
        fs::write(
            &path,
            json!([{"rule":ok,"enabled":true},{"rule":{},"enabled":true}]).to_string(),
        )
        .unwrap();
        let p = Plugins::load(Some(path.clone()));
        fs::remove_file(path).unwrap();
        assert_eq!(p.rules.len(), 1);
        assert!(p.rules[0].enabled);
    }

    #[test]
    fn click_install_then_apply_in_egui() {
        use eframe::egui;
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        crate::theme::apply_style(&ctx, Some(false));
        let mut plugins = Plugins::load(None);
        let mut panel = NewPanel {
            links: "https://github.com/WaziXuan/sluice/blob/master/README.md".into(),
            ..Default::default()
        };
        for label in [
            "Load GitHub example",
            "Approve and install",
            "Apply and clear sign-in and referrer",
        ] {
            let dialog = label.starts_with("Apply");
            let mut pos = egui::Pos2::ZERO;
            for phase in 0..5 {
                let mut input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(520., 820.),
                    )),
                    ..Default::default()
                };
                input.events.push(egui::Event::PointerMoved(pos));
                if phase >= 3 {
                    input.events.push(egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: phase == 3,
                        modifiers: Default::default(),
                    });
                }
                let out = ctx.run_ui(input, |ui| {
                    if dialog {
                        plugins.suggest(ui, &mut panel, Lang::En, false);
                    } else {
                        plugins.ui(ui, Lang::En);
                    }
                });
                if phase == 1 {
                    pos = out
                        .shapes
                        .iter()
                        .find_map(|s| match &s.shape {
                            egui::Shape::Text(t) if t.galley.text() == label => {
                                Some(t.visual_bounding_rect().center())
                            }
                            _ => None,
                        })
                        .unwrap_or_else(|| panic!("Missing {label}"));
                }
            }
        }
        assert_eq!(
            panel.links,
            "https://raw.githubusercontent.com/WaziXuan/sluice/master/README.md"
        );
    }
    #[test]
    fn apply_drops_credentials_and_stale_metadata() {
        let mut p = NewPanel {
            user: "user".into(),
            password: "pass".into(),
            referer: "https://example.org/".into(),
            probe_seq: Some(10),
            file_name: "old.html".into(),
            variant: Some("old".into()),
            ..Default::default()
        };
        apply_url(&mut p, "https://example.com/file".into());
        let req = p.request(&p.links);
        assert_eq!(req.url, "https://example.com/file");
        assert!(req.headers.is_empty() && p.user.is_empty() && p.password.is_empty());
        assert!(p.probe_seq.is_none() && p.variant.is_none() && p.file_name.is_empty());
    }

    #[test]
    fn replacement_requires_approval_and_bad_storage_is_preserved() {
        let mut p = Plugins::load(None);
        p.approve(parse(EXAMPLE).unwrap());
        p.draft = EXAMPLE.replace("raw.githubusercontent.com", "example.org");
        assert_eq!(p.rules[0].to, parse(EXAMPLE).unwrap().to);
        p.approve(parse(&p.draft).unwrap());
        assert_eq!(p.rules.len(), 1);
        assert!(p.rules[0].to.starts_with("https://example.org/"));
        let path = std::env::temp_dir().join(format!("sluice-bad-{}.json", std::process::id()));
        fs::write(&path, "broken").unwrap();
        let mut p = Plugins::load(Some(path.clone()));
        p.approve(parse(EXAMPLE).unwrap());
        assert!(p.broken && p.rules.is_empty());
        assert_eq!(fs::read_to_string(&path).unwrap(), "broken");
        fs::remove_file(path).unwrap();
    }
    #[test]
    fn rule_matches_only_the_approved_scope() {
        let rule = parse(EXAMPLE).unwrap();
        let link = "https://github.com/WaziXuan/sluice/blob/master/README.md?secret=1#x";
        assert_eq!(
            rule.resolve(link).as_deref(),
            Some("https://raw.githubusercontent.com/WaziXuan/sluice/master/README.md")
        );
        for input in [
            link.replace("github.com", "github.com.evil.com"),
            link.replace("https:", "http:"),
            link.replace("github.com", "x@github.com"),
            link.replace("github.com", "github.com:444"),
            link.replace("blob/", "blob2/"),
            link.replace("master/", "%2e%2e/"),
            link.replace("master/", "%2f/"),
        ] {
            assert_eq!(rule.resolve(&input), None);
        }
    }

    #[test]
    fn rejects_scripts_and_broad_permissions() {
        for bad in [
            EXAMPLE.replace("github.com", "*.github.com"),
            EXAMPLE.replace("github.com", "127.0.0.1"),
            EXAMPLE.replace("github.com", "localhost"),
            EXAMPLE.replace("https://", "file://"),
            EXAMPLE.replace('}', ",\"cookies\":true}"),
            EXAMPLE.replace('}', ",\"script\":\"run\"}"),
            EXAMPLE.replace("blob/", "blob/?id=1"),
        ] {
            assert!(parse(&bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn approving_disabling_and_removing_survive_reopen() {
        let path = std::env::temp_dir().join(format!(
            "sluice-plugins-{}-{}.json",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut p = Plugins::load(Some(path.clone()));
        p.draft = EXAMPLE.into();
        assert!(p.rules.is_empty());
        p.approve(parse(&p.draft).unwrap());
        let mut p = Plugins::load(Some(path.clone()));
        assert!(p.rules[0].enabled);
        p.change(0, false);
        let mut p = Plugins::load(Some(path.clone()));
        assert!(!p.rules[0].enabled);
        p.change(0, true);
        assert!(Plugins::load(Some(path.clone())).rules.is_empty());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn mcp_runs_cli_over_stdio() {
        let config = mcp_config(std::path::Path::new(r"C:\My Tools\sluicectl.exe"));
        let v: serde_json::Value = serde_json::from_str(&config).unwrap();
        assert_eq!(
            v["mcpServers"]["sluice"]["command"],
            r"C:\My Tools\sluicectl.exe"
        );
        assert_eq!(
            v["mcpServers"]["sluice"]["args"],
            serde_json::json!(["mcp"])
        );
    }
}
