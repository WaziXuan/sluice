//! Local, opt-in prefix mappings. No executable code or plugin network access.
use crate::scripts::{head_row, panel, remove_button};
use crate::{app::NewPanel, i18n::Lang, theme::*, widgets::*};
use eframe::egui::{self, Align, Layout, ScrollArea, TextEdit, Ui};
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
    fn matches_query(&self, q: &str) -> bool {
        [&self.id, &self.from, &self.to]
            .iter()
            .any(|s| s.to_lowercase().contains(q))
            || CATALOG.iter().any(|entry| {
                entry.matches(q)
                    && parse(entry.json)
                        .is_some_and(|r| r.id == self.id && r.from == self.from && r.to == self.to)
            })
    }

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
        for (label, value) in [
            (lang.t("匹配", "Match"), &self.from),
            (lang.t("改为", "Target"), &self.to),
        ] {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().interact_size.y = 18.0;
                let place = egui::vec2(48.0, 18.0);
                let left = Layout::left_to_right(Align::Center);
                ui.allocate_ui_with_layout(place, left, |ui| {
                    ui.set_min_width(48.0);
                    ui.label(txt(label, 12.0, text3()));
                });
                wrap_label(ui, value, 13.0, text2());
            });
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

struct Entry {
    title: &'static str,
    site: &'static str,
    icon: char,
    json: &'static str,
}
impl Entry {
    fn matches(&self, q: &str) -> bool {
        self.title.to_lowercase().contains(q)
            || self.site.to_lowercase().contains(q)
            || self.json.to_lowercase().contains(q)
    }
}
const CATALOG: [Entry; 4] = [
    Entry {
        title: "Sluice",
        icon: I_ACTIVE,
        site: "GitHub",
        json: EXAMPLE,
    },
    Entry {
        title: "Rust",
        icon: I_KIND_PROGRAM,
        site: "GitHub",
        json: r#"{"id":"rust-raw","from":"https://github.com/rust-lang/rust/blob/","to":"https://raw.githubusercontent.com/rust-lang/rust/"}"#,
    },
    Entry {
        title: "GitLab",
        icon: I_CONNECTIONS,
        site: "GitLab",
        json: r#"{"id":"gitlab-raw","from":"https://gitlab.com/gitlab-org/gitlab/-/blob/","to":"https://gitlab.com/gitlab-org/gitlab/-/raw/"}"#,
    },
    Entry {
        title: "GPT-2",
        icon: I_KIND_ARCHIVE,
        site: "Hugging Face",
        json: r#"{"id":"gpt2-files","from":"https://huggingface.co/openai-community/gpt2/blob/","to":"https://huggingface.co/openai-community/gpt2/resolve/"}"#,
    },
];
#[derive(Default, Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Tab {
    #[default]
    Discover,
    Installed,
    Mcp,
}

pub struct Plugins {
    tab: Tab,
    query: String,
    editing: bool,
    bundled: bool,
    path: Option<PathBuf>,
    rules: Vec<Rule>,
    draft: String,
    broken: bool,
    save_failed: bool,
    skipped: usize,
    /// The rule that is about to be removed; asked once.
    removing: Option<String>,
    typing: bool,
    pub scripts: crate::scripts::Scripts,
}

impl Plugins {
    pub fn open_rule_draft(&mut self, json: String) {
        self.scripts.stop_adding();
        self.bundled = false;
        self.editing = true;
        self.removing = None;
        self.draft = json;
    }

    /// Steps out of an active sub-flow or removal confirmation; `false` when at rest.
    pub fn cancel_subview(&mut self) -> bool {
        if self.scripts.adding() {
            self.scripts.stop_adding();
            true
        } else if self.editing {
            self.editing = false;
            true
        } else if self.removing.take().is_some() {
            true
        } else {
            self.scripts.clear_removing()
        }
    }

    pub(crate) fn focus_search(&self, ctx: &egui::Context) {
        if !self.editing && self.tab != Tab::Mcp {
            ctx.memory_mut(|m| m.request_focus(egui::Id::new("plugin-search")));
        }
    }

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
            tab: Tab::default(),
            query: String::new(),
            editing: false,
            bundled: false,
            save_failed: false,
            removing: None,
            typing: false,
            scripts: Default::default(),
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
            self.draft.clear();
            self.editing = false;
            self.query.clear();
            self.tab = Tab::Installed;
        }
    }
    /// Each part of the page, for the pictures.
    pub(crate) fn set_up_screen(&mut self, step: usize) {
        if step == 0 {
            self.approve(parse(EXAMPLE).expect("the example is valid"));
        }
        self.tab = [Tab::Discover, Tab::Installed, Tab::Mcp][step.min(2)];
        self.editing = step == 3;
        if step >= 4 {
            let source = if step == 5 {
                "https://github.com/example/share-links"
            } else {
                ""
            };
            self.scripts.start_adding(source);
        }
    }

    /// True when this completes an installation.
    pub fn on_reply(&mut self, reply: sluice_core::protocol::Reply) -> bool {
        let installed = self.scripts.on_reply(reply);
        if installed {
            self.query.clear();
            self.tab = Tab::Installed;
        }
        installed
    }
    pub fn ui(&mut self, ui: &mut Ui, lang: Lang) {
        let typing = ui.ctx().text_edit_focused();
        let left_field = std::mem::replace(&mut self.typing, typing) && !typing;
        let can_esc = !egui::Popup::is_any_open(ui.ctx()) && !typing && !left_field;
        if can_esc
            && ui.input(|i| i.modifiers.is_none() && i.key_pressed(egui::Key::Escape))
            && self.cancel_subview()
        {
            ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        }
        if self.scripts.adding() {
            page_header(ui, lang.t("添加插件", "Add a plugin"), "", |ui| {
                if button(ui, lang.t("返回", "Back")).clicked() {
                    self.scripts.stop_adding();
                }
            });
            ScrollArea::vertical()
                .id_salt("plugin-add")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.set_max_width(ui.available_width().min(crate::settings::PAGE_W));
                    self.scripts.add_ui(ui, lang);
                });
            return;
        }
        page_header(ui, lang.t("插件", "Plugins"), "", |ui| {
            if self.editing {
                if button(ui, lang.t("返回", "Back")).clicked() {
                    self.editing = false;
                }
            } else if self.tab != Tab::Mcp {
                if ico_button(ui, I_ADD, lang.t("添加插件", "Add plugin")).clicked() {
                    self.scripts.start_adding("");
                }
                if button(ui, lang.t("导入规则", "Import rule")).clicked() {
                    self.bundled = false;
                    self.editing = true;
                    self.draft.clear();
                }
                ui.add_space(4.);
                field(
                    ui,
                    line_edit(
                        &mut self.query,
                        "plugin-search",
                        lang.t("搜索名称或域名", "Search name or domain"),
                    )
                    .desired_width(ui.available_width().min(242.)),
                );
            }
        });
        if !self.editing {
            let all = [Tab::Discover, Tab::Installed, Tab::Mcp];
            let count = self.rules.len() + self.scripts.list.len();
            let installed = match count {
                0 => lang.t("已安装", "Installed").to_owned(),
                n => format!("{} {n}", lang.t("已安装", "Installed")),
            };
            let items = [
                (I_SEARCH, lang.t("发现", "Discover")),
                (I_LINK, installed.as_str()),
                (I_CONNECTIONS, "MCP"),
            ];
            let at = all.iter().position(|t| *t == self.tab).unwrap_or(0);
            if let Some(i) = tabs_icons(ui, "plugin-tabs", &items, at) {
                self.tab = all[i];
                self.query.clear();
                self.removing = None;
            }
            ui.add_space(10.);
        }
        ScrollArea::vertical()
            .id_salt(("plugin-body", self.tab, self.editing))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing = egui::vec2(12., 12.);
                ui.set_max_width(ui.available_width().min(crate::settings::PAGE_W));
                if !self.editing && self.tab == Tab::Mcp {
                    mcp_ui(ui, lang);
                    return;
                }
                self.body(ui, lang);
            });
    }

    fn discover(&mut self, ui: &mut Ui, lang: Lang) {
        let q = self.query.trim().to_lowercase();
        let entries: Vec<_> = CATALOG.iter().filter(|e| e.matches(&q)).collect();
        if entries.is_empty() {
            self.empty(ui, lang);
            return;
        }
        let note = lang.t(
            "内置链接规则，每条只用于一个仓库。安装前可以查看完整地址。",
            "Built-in link rules, each for one repository. You see the full addresses before installing.",
        );
        wrap_label(ui, note, 13.0, text2());
        crate::settings::group(ui, |ui| {
            for (i, entry) in entries.into_iter().enumerate() {
                if i > 0 {
                    divider(ui);
                }
                self.entry_row(ui, lang, entry);
            }
        });
    }

    fn entry_row(&mut self, ui: &mut Ui, lang: Lang, entry: &Entry) {
        let rule = parse(entry.json).expect("validated bundled rule");
        let same = |r: &Rule| r.id == rule.id && r.from == rule.from && r.to == rule.to;
        let installed = self.rules.iter().any(same);
        let repo: Vec<&str> = rule.from.split('/').skip(3).take(2).collect();
        let what = lang.t("文件直链", "Raw files");
        let note = format!("{} · {} · {what}", entry.site, repo.join("/"));
        setting_row(ui, entry.icon, entry.title, &note, Tone::Gray, |ui| {
            if installed {
                if button(ui, lang.t("管理", "Manage")).clicked() {
                    self.tab = Tab::Installed;
                    self.query = rule.id.clone();
                }
            } else if button(ui, lang.t("查看权限", "View permissions")).clicked() {
                self.bundled = true;
                let json: Value = serde_json::from_str(entry.json).unwrap();
                self.draft = format!("{json:#}");
                self.editing = true;
            }
            if copy_icon_button(
                ui,
                entry.json,
                lang.t("复制", "Copy"),
                lang.t("已复制", "Copied"),
            )
            .clicked()
            {
                ui.ctx().copy_text(entry.json.to_owned());
            }
        });
    }

    fn empty(&mut self, ui: &mut Ui, lang: Lang) {
        ui.add_space(36.);
        ui.vertical_centered(|ui| {
            ui.label(ico(I_EXTENSION, 26., text3()));
            if !self.query.is_empty() {
                ui.label(lang.t("没有符合条件的插件", "No matching plugins"));
                if button(ui, lang.t("清除搜索", "Clear search")).clicked() {
                    self.query.clear();
                }
            } else {
                ui.label(lang.t("还没有安装插件", "No plugins installed"));
                if button(ui, lang.t("浏览内置规则", "Browse built-in rules")).clicked() {
                    self.tab = Tab::Discover;
                }
            }
        });
    }
    fn body(&mut self, ui: &mut Ui, lang: Lang) {
        if self.broken {
            let words = lang.t(
                "无法读取 link-rules.json，规则已停用，文件不会被改动",
                "Couldn't read link-rules.json. Rules are off and the file is left as it is",
            );
            say(ui, Tone::Red, words);
            return;
        }
        if self.save_failed {
            let words = lang.t(
                "无法保存，规则没有变化",
                "Couldn't save. The rules are unchanged",
            );
            say(ui, Tone::Red, words);
        }
        if self.skipped > 0 {
            let words = lang.t(
                "有无效或重复的规则被跳过，下次更改规则时会从文件中去掉",
                "Invalid or duplicate rules were skipped. They leave the file at the next change",
            );
            say(ui, Tone::Yellow, words);
        }
        if !self.editing {
            if self.tab == Tab::Discover {
                self.discover(ui, lang);
                return;
            }
            let q = self.query.trim().to_lowercase();
            let mut found = self.scripts.list_ui(ui, lang, &q);
            let mut action = None;
            for (i, r) in self.rules.iter().enumerate() {
                if !r.matches_query(&q) {
                    continue;
                }
                found = true;
                panel(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 6.0;
                    if head_row(ui, r.enabled, |ui| {
                        ui.label(sbt(&r.id, 14.0, text()));
                        ui.label(txt(lang.t("链接规则", "Link rule"), 12.0, text3()));
                    }) {
                        action = Some((i, false));
                    }
                    r.scope(ui, lang);
                    ui.horizontal(|ui| {
                        if remove_button(ui, lang, &r.id, &mut self.removing) {
                            action = Some((i, true));
                        }
                    });
                });
            }
            if let Some((i, remove)) = action {
                self.change(i, remove)
            }
            if !found {
                self.empty(ui, lang)
            }
            return;
        }
        panel(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            if self.bundled {
                ui.label(sbt(lang.t("安装前确认", "Review permissions"), 16., text()));
                wrap_label(ui,lang.t("仅匹配下方地址前缀。规则本身无法联网、读取文件或运行脚本。","Only the source prefix below matches. Rules cannot access the network, read files or run scripts."),13.,text2());
                ui.separator();
            } else {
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
                        let edit = TextEdit::multiline(&mut self.draft)
                            .code_editor()
                            .desired_width(f32::INFINITY)
                            .desired_rows(5)
                            .char_limit(4096);
                        field(ui, edit);
                    });
            }
            if self.draft.trim().is_empty() {
                return;
            }
            let Some(r) = parse(&self.draft) else {
                let words = lang.t(
                    "无法识别：需要 id、from 和 to，两个地址以 https:// 开头、以 / 结尾，不能有通配符、端口或参数",
                    "Couldn't read it: it needs id, from and to. Both addresses start with https:// and end in /, without wildcard, port or query",
                );
                say(ui, Tone::Red, words);
                return;
            };
            ui.label(sbt(&r.id, 14.0, text()));
            r.scope(ui, lang);
            let replace = self.rules.iter().any(|old| old.id == r.id);
            if self
                .rules
                .iter()
                .any(|old| old.from == r.from && old.id != r.id)
                || (!replace && self.rules.len() >= LIMIT)
            {
                let words = lang.t(
                    "无法安装：已有规则匹配同样的地址，或者已经有 32 条规则",
                    "Couldn't install: another rule matches the same address, or there are 32 rules already",
                );
                say(ui, Tone::Red, words);
                return;
            }
            wrap_label(ui,lang.t("应用后，Sluice 会将剩余路径发送至目标站点，丢弃参数、片段、登录信息和来源页。请核对目标。","On Apply, Sluice sends the remaining path to the target, dropping queries, fragments, sign-in and referrer. Check the destination."),13.0,text2());
            ui.horizontal_wrapped(|ui| {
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
                if button(ui, lang.t("取消", "Cancel")).clicked() {
                    self.editing = false;
                }
            });
        });
    }

    pub fn suggest(&self, ui: &mut Ui, p: &mut NewPanel, lang: Lang) -> bool {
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
        let apply = response.clicked();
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
    p.link_changed();
}

fn mcp_config(path: &Path) -> String {
    format!(
        "{:#}",
        json!({"mcpServers":{"sluice":{"command":path.to_string_lossy(),"args":["mcp"]}}})
    )
}

pub fn mcp_ui(ui: &mut Ui, lang: Lang) {
    panel(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 8.0;
        ui.label(sbt(
            lang.t("连接 AI 客户端", "Connect an AI client"),
            15.0,
            text(),
        ));
        wrap_label(ui,lang.t("客户端按需启动本地 stdio 服务，无需打开监听端口。将以下配置合并到支持 mcpServers 的客户端。","The client starts the local stdio server on demand. No listening port is required. Merge this into a client supporting mcpServers."),13.0,text2());
        let Ok(exe) = std::env::current_exe() else {
            let words = lang.t("无法定位程序", "Couldn't find where Sluice is installed");
            return say(ui, Tone::Red, words);
        };
        let path = exe.with_file_name("sluicectl.exe");
        let config = mcp_config(&path);
        egui::Frame::new()
            .fill(raised())
            .corner_radius(6)
            .inner_margin(12)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let code = egui::RichText::new(&config).monospace().color(text());
                ui.add(egui::Label::new(code).wrap());
            });
        if path.is_file() {
            if copy_button(
                ui,
                "mcp-config",
                lang.t("复制配置", "Copy"),
                lang.t("已复制", "Copied"),
            )
            .clicked()
            {
                ui.ctx().copy_text(config.clone());
            }
        } else {
            let words = lang.t(
                "无法使用：Sluice 旁边没有 sluicectl.exe",
                "Couldn't set it up: sluicectl.exe is missing beside Sluice",
            );
            say(ui, Tone::Red, words);
        }
    });
    panel(ui, |ui| {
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
        let words = lang.t(
            "只连接你信任的客户端：它能查看和管理任务，移除任务时还能删除已下载的文件",
            "Connect only clients you trust: they can see and manage downloads, and delete files when removing one",
        );
        say(ui, Tone::Yellow, words);
    });
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn site_and_title_are_searchable_before_and_after_install() {
        for e in CATALOG {
            let r = parse(e.json).unwrap();
            for q in [e.site, e.title] {
                let q = q.to_lowercase();
                assert!(e.matches(&q));
                assert!(r.matches_query(&q));
            }
        }
    }

    #[test]
    fn find_shortcut_stays_in_plugins() {
        use eframe::egui;
        let ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let mut app = crate::app::App::new(
            &cc,
            crate::app::Options {
                shot: Some(".".into()),
                ..Default::default()
            },
        );
        app.open_plugins();
        let mut input = egui::RawInput::default();
        input.events.push(egui::Event::Key {
            key: egui::Key::F,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::COMMAND,
        });
        let _ = ctx.run_ui(input, |ui| {
            app.handle_keys(ui.ctx());
            app.main_ui(ui);
        });
        assert_eq!(app.view, crate::app::View::Plugins);
        assert!(ctx.memory(|m| m.has_focus(egui::Id::new("plugin-search"))));
    }
    #[test]
    fn catalog_rules_match_only_the_listed_repository() {
        for entry in CATALOG {
            let r = parse(entry.json).unwrap();
            assert!(r.resolve(&format!("{}main/file.txt", r.from)).is_some());
            assert!(r.resolve("https://example.org/other/file").is_none());
            assert!(entry.matches(&entry.title.to_lowercase()));
            assert!(!entry.matches("no-such-plugin"));
        }
    }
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
            "View permissions",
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
                        plugins.suggest(ui, &mut panel, Lang::En);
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

    #[test]
    fn escape_cancels_editing_adding_and_removing_in_plugins() {
        use eframe::egui;
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        let mut p = Plugins::load(None);
        p.approve(parse(EXAMPLE).unwrap());
        let esc = |p: &mut Plugins| {
            let input = egui::RawInput {
                events: vec![egui::Event::Key {
                    key: egui::Key::Escape,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }],
                ..Default::default()
            };
            let _ = ctx.run_ui(input, |ui| p.ui(ui, Lang::En));
        };
        p.scripts.start_adding("");
        assert!(p.scripts.adding());
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| p.ui(ui, Lang::En));
        ctx.memory_mut(|m| m.request_focus(egui::Id::new("plugin-source")));
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| p.ui(ui, Lang::En));
        assert!(ctx.text_edit_focused());
        // First Escape leaves the focused text field without discarding the sub-flow.
        esc(&mut p);
        assert!(!ctx.text_edit_focused());
        assert!(p.scripts.adding());
        // Second Escape returns to Plugins.
        esc(&mut p);
        assert!(!p.scripts.adding());

        p.open_rule_draft(EXAMPLE.into());
        assert!(p.editing);
        esc(&mut p);
        assert!(!p.editing);

        p.removing = Some(p.rules[0].id.clone());
        esc(&mut p);
        assert!(p.removing.is_none());
    }
}
