//! Script plugins in the window: adding one, what it may reach, its settings, and what
//! one found for the link in the new-download dialog. The service runs them.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use eframe::egui::{Align, Layout, ScrollArea, Ui, vec2};
use serde_json::Value;
use sluice_core::protocol::{Command, PluginChange, Reply};
use sluice_core::{NewTask, PluginSetting, PluginView, Resolved};

use crate::app::FolderPick;
use crate::fmt;
use crate::i18n::Lang;
use crate::theme::*;
use crate::widgets::*;

/// A card with room around its content.
pub fn panel(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    card().inner_margin(16).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 8.0;
        add(ui);
    });
    ui.add_space(4.0);
}

/// Who it is on the left, whether it is on at the right. True when the switch was clicked.
pub fn head_row(ui: &mut Ui, on: bool, name: impl FnOnce(&mut Ui)) -> bool {
    let mut clicked = false;
    let room = vec2(ui.available_width(), 24.0);
    ui.allocate_ui_with_layout(room, Layout::right_to_left(Align::Center), |ui| {
        clicked = switch(ui, on).clicked();
        ui.with_layout(Layout::left_to_right(Align::Center), name);
    });
    clicked
}

/// Removing takes two clicks on two places, so that a double click does not do it.
pub fn remove_button(ui: &mut Ui, lang: Lang, id: &str, asked: &mut Option<String>) -> bool {
    if asked.as_deref() != Some(id) {
        if button(ui, lang.t("移除", "Remove")).clicked() {
            *asked = Some(id.into());
        }
        return false;
    }
    let keep = button(ui, lang.t("保留", "Keep")).clicked();
    let sure = danger_button(ui, lang.t("确定移除", "Remove for good")).clicked();
    if keep || sure {
        *asked = None;
    }
    sure
}

#[derive(Default)]
struct Adding {
    source: String,
    folder: FolderPick,
    busy: bool,
    error: Option<String>,
    /// Read, waiting for the user's decision.
    seen: Option<PluginView>,
}

#[derive(Default)]
pub struct Scripts {
    pub list: Vec<PluginView>,
    /// For the service; sent after each frame.
    pub ask: Vec<Command>,
    adding: Option<Adding>,
    /// The plugin whose settings are open, with what was typed. That stays until the service
    /// has taken it.
    open: Option<(String, BTreeMap<String, Value>)>,
    /// The setting on its way to the service: plugin, name and value.
    sent: Option<(String, String, Value)>,
    /// Asked once before removing.
    removing: Option<String>,
}

/// The sites in words.
fn sites(lang: Lang, sites: &[String]) -> String {
    if sites.iter().any(|s| s == "*") {
        lang.t(
            "所有网站（不含本机和局域网）",
            "All sites, except this computer and the home network",
        )
        .into()
    } else {
        sites.join("\n")
    }
}

impl Scripts {
    pub fn adding(&self) -> bool {
        self.adding.is_some()
    }

    pub fn start_adding(&mut self, source: &str) {
        self.adding = Some(Adding {
            source: source.into(),
            ..Default::default()
        });
        if !source.is_empty() {
            self.read();
        }
    }

    pub fn stop_adding(&mut self) {
        self.adding = None;
    }

    pub fn clear_removing(&mut self) -> bool {
        self.removing.take().is_some()
    }

    pub fn any_enabled(&self) -> bool {
        self.list.iter().any(|p| p.enabled)
    }

    fn read(&mut self) {
        if let Some(a) = &mut self.adding {
            (a.busy, a.error, a.seen) = (true, None, None);
            self.ask.push(Command::InspectPlugin {
                source: a.source.trim().into(),
            });
        }
    }

    /// Takes the folder the user picked.
    pub fn poll(&mut self) {
        let picked = self.adding.as_mut().and_then(|a| a.folder.poll());
        if let (Some(folder), Some(a)) = (picked, &mut self.adding) {
            a.source = folder.display().to_string();
            self.read();
        }
    }

    /// True when a plugin was installed.
    pub fn on_reply(&mut self, reply: Reply) -> bool {
        match reply {
            Reply::Plugins { plugins } => {
                self.list = plugins;
                false
            }
            Reply::Plugin { plugin } => {
                // An answer may be about a plugin that was looked at before this one.
                if let Some(a) = &mut self.adding {
                    let source = a.source.trim();
                    match &a.seen {
                        None if plugin.source == source => {
                            (a.busy, a.error) = (false, None);
                            a.seen = Some(*plugin);
                            return false;
                        }
                        Some(seen) if a.busy && seen.id == plugin.id => {
                            let same = seen.digest == plugin.digest;
                            if same {
                                self.adding = None;
                                self.ask.push(Command::Plugins);
                            }
                            return same;
                        }
                        _ => {}
                    }
                }
                if let Some((id, name, value)) = &self.sent
                    && plugin.id.eq_ignore_ascii_case(id)
                {
                    if let Some((open, typed)) = &mut self.open
                        && open == id
                        && typed.get(name) == Some(value)
                    {
                        typed.remove(name);
                    }
                    self.sent = None;
                    if let Some(p) = self.list.iter_mut().find(|p| p.id == plugin.id) {
                        *p = *plugin;
                    }
                }
                self.ask.push(Command::Plugins);
                false
            }
            _ => {
                self.ask.push(Command::Plugins);
                false
            }
        }
    }

    pub fn on_error(&mut self, reason: Option<String>) {
        if let Some(a) = &mut self.adding {
            a.busy = false;
            a.error = reason;
        }
    }

    /// The page for adding or updating.
    pub fn add_ui(&mut self, ui: &mut Ui, lang: Lang) {
        let (mut read, mut install, mut cancel) = (false, false, false);
        let Some(a) = &mut self.adding else {
            return;
        };
        panel(ui, |ui| {
            let hint = "https://github.com/owner/repo";
            let note = lang.t(
                "支持 Gopeed 格式的插件。填 GitHub 仓库地址，或选择本机上的插件文件夹。读取时不会运行它。",
                "Takes plugins in Gopeed's format. Enter a GitHub repository, or choose a plugin folder on this computer. Reading one does not run it.",
            );
            wrap_label(ui, note, 13.0, text2());
            ui.add_enabled_ui(!a.busy, |ui| {
                let typed = field(ui, line_edit(&mut a.source, "plugin-source", hint));
                if typed.changed() {
                    (a.seen, a.error) = (None, None);
                }
                read |= typed.lost_focus() && ui.input(|i| i.key_pressed(eframe::egui::Key::Enter));
                ui.horizontal(|ui| {
                    let ready = !a.source.trim().is_empty() && a.seen.is_none();
                    // Once it is read, installing is the thing to do.
                    if a.seen.is_some() {
                        read |= button(ui, lang.t("重新读取", "Read again")).clicked();
                    } else {
                        ui.add_enabled_ui(ready, |ui| {
                            read |= primary_button(ui, lang.t("读取", "Read")).clicked();
                        });
                    }
                    if button(ui, lang.t("选择文件夹", "Choose folder")).clicked() {
                        let title = lang.t("插件文件夹", "Plugin folder");
                        a.folder
                            .open(ui.ctx(), PathBuf::from(a.source.trim()), title);
                    }
                    if a.busy {
                        busy_mark(ui);
                        let words = if a.seen.is_some() {
                            lang.t("正在安装…", "Installing…")
                        } else {
                            lang.t("正在读取插件信息…", "Reading the plugin…")
                        };
                        ui.label(txt(words, 12.0, text3()));
                    }
                });
            });
            if let Some(e) = &a.error {
                say(ui, Tone::Red, e);
            }
        });
        if let Some(p) = &a.seen {
            panel(ui, |ui| {
                let heading = lang.t("安装前确认", "Before you install");
                ui.label(sbt(heading, 16.0, text()));
                name_line(ui, p);
                if !p.description.is_empty() {
                    wrap_label(ui, &p.description, 13.0, text2());
                }
                fact(ui, lang.t("来源", "Source"), &p.source);
                fact(
                    ui,
                    lang.t("处理这些链接", "Links it handles"),
                    &p.links.join("\n"),
                );
                let reach = lang.t("可以访问这些网站", "Sites it may reach");
                fact(ui, reach, &sites(lang, &p.sites));
                if p.sites.iter().any(|s| s == "*") {
                    let note = lang.t(
                        "这个插件能把它看到的链接和你填的登录信息发到任何网站。只装你信任的。",
                        "This plugin can send the links it sees, and sign-ins you enter, to any site. Install it only if you trust it.",
                    );
                    say(ui, Tone::Yellow, note);
                }
                let note = lang.t(
                    "脚本在单独的进程里运行，不能读写文件，也不能启动程序。要访问别的网站时会先问你。",
                    "Its scripts run in a process of their own and cannot use files or start programs. For any other site it has to ask you first.",
                );
                wrap_label(ui, note, 13.0, text2());
                missing_note(ui, lang, p);
                ui.horizontal(|ui| {
                    ui.add_enabled_ui(!a.busy, |ui| {
                        let label = match &p.installed {
                            Some(_) => lang.t("允许并更新", "Allow and update"),
                            None => lang.t("允许并安装", "Allow and install"),
                        };
                        install = primary_button(ui, label).clicked();
                        cancel = button(ui, lang.t("取消", "Cancel")).clicked();
                    });
                });
            });
        }
        if read && !a.busy && !a.source.trim().is_empty() {
            self.read();
        } else if install && let Some(p) = &a.seen {
            (a.busy, a.error) = (true, None);
            self.ask.push(Command::InstallPlugin {
                id: p.id.clone(),
                digest: p.digest.clone(),
            });
        } else if cancel {
            self.adding = None;
        }
    }

    /// The installed ones that fit the search. False when there is none.
    pub fn list_ui(&mut self, ui: &mut Ui, lang: Lang, query: &str) -> bool {
        let mut any = false;
        let mut change: Option<(String, PluginChange)> = None;
        let (mut update, mut remove) = (None, None);
        for p in &self.list {
            let fits = [&p.title, &p.id, &p.source]
                .into_iter()
                .chain(&p.sites)
                .any(|s| s.to_lowercase().contains(query));
            if !fits {
                continue;
            }
            any = true;
            panel(ui, |ui| {
                if head_row(ui, p.enabled, |ui| name_line(ui, p)) {
                    change = Some((p.id.clone(), PluginChange::Enabled { on: !p.enabled }));
                }
                if !p.description.is_empty() {
                    wrap_label(ui, &p.description, 13.0, text2());
                }
                let reach = lang.t("可以访问这些网站", "Sites it may reach");
                fact(ui, reach, &sites(lang, &p.own_sites));
                for site in p.sites.iter().filter(|s| !p.own_sites.contains(s)) {
                    ui.horizontal(|ui| {
                        ui.label(txt(site, 13.0, text()));
                        if button(ui, lang.t("收回", "Take back")).clicked() {
                            let site = site.clone();
                            change = Some((p.id.clone(), PluginChange::Forbid { site }));
                        }
                    });
                }
                missing_note(ui, lang, p);
                ui.horizontal_wrapped(|ui| {
                    let open = self.open.as_ref().is_some_and(|(id, _)| *id == p.id);
                    if !p.settings.is_empty() && button(ui, lang.t("设置", "Settings")).clicked()
                    {
                        self.open = (!open).then(|| (p.id.clone(), BTreeMap::new()));
                    }
                    if button(ui, lang.t("重新读取", "Read again")).clicked() {
                        update = Some(p.source.clone());
                    }
                    if remove_button(ui, lang, &p.id, &mut self.removing) {
                        remove = Some(p.id.clone());
                    }
                });
                if let Some((id, typed)) = &mut self.open
                    && *id == p.id
                {
                    menu_line(ui);
                    for s in &p.settings {
                        if let Some(value) = setting_ui(ui, lang, s, typed) {
                            let name = s.name.clone();
                            if let Some(typed) = typed.get(&name) {
                                self.sent = Some((p.id.clone(), name.clone(), typed.clone()));
                            }
                            change = Some((p.id.clone(), PluginChange::Setting { name, value }));
                        }
                    }
                }
            });
        }
        if let Some((id, change)) = change {
            self.ask.push(Command::ChangePlugin { id, change });
        }
        if let Some(source) = update {
            self.start_adding(&source);
        }
        if let Some(id) = remove {
            self.ask.push(Command::RemovePlugin { id });
        }
        any
    }
}

fn name_line(ui: &mut Ui, p: &PluginView) {
    ui.horizontal_wrapped(|ui| {
        ui.label(sbt(&p.title, 14.0, text()));
        let version = match &p.installed {
            Some(old) if *old != p.version => format!("{old} → {}", p.version),
            _ => p.version.clone(),
        };
        ui.label(txt(version, 12.0, text3()));
        ui.label(txt(&p.author, 12.0, text3()));
    });
}

fn fact(ui: &mut Ui, label: &str, value: &str) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        ui.label(txt(label, 12.0, text3()));
        wrap_label(ui, value, 13.0, text());
    });
}

fn missing_note(ui: &mut Ui, lang: Lang, p: &PluginView) {
    if p.missing.is_empty() {
        return;
    }
    let parts = p.missing.join(", ");
    let note = match lang {
        Lang::Zh => format!("它用到 Sluice 还没有的功能（{parts}），可能有一部分不能用。"),
        _ => {
            format!("It uses parts Sluice does not have yet ({parts}), so some of it may not work.")
        }
    };
    say(ui, Tone::Yellow, &note);
}

/// One setting of a plugin. Returns a value that is to be saved.
fn setting_ui(
    ui: &mut Ui,
    lang: Lang,
    s: &PluginSetting,
    typed: &mut BTreeMap<String, Value>,
) -> Option<Value> {
    let mut out = None;
    if s.kind == "boolean" {
        let on = s.value.as_bool().unwrap_or(false);
        if check(ui, &s.title, on).clicked() {
            out = Some(Value::Bool(!on));
        }
    } else if !s.options.is_empty() {
        ui.label(txt(&s.title, 13.0, text()));
        let now = s.options.iter().find(|o| o.value == s.value);
        choice_menu(ui, now.map_or("", |o| &o.label), "", |ui| {
            for o in &s.options {
                let tick = if o.value == s.value { I_CHECK } else { '\0' };
                if menu_item(ui, tick, &o.label).clicked() {
                    out = Some(o.value.clone());
                }
            }
        });
    } else {
        ui.label(txt(&s.title, 13.0, text()));
        let shown = match &s.value {
            Value::String(v) => v.clone(),
            Value::Null => String::new(),
            other => other.to_string(),
        };
        let before = typed.get(&s.name).and_then(Value::as_str).unwrap_or(&shown);
        let mut now = before.to_string();
        let hint = match (s.secret, s.filled) {
            (true, true) => lang.t("已填写，不显示", "Filled in, not shown"),
            _ => lang.t("未填写", "Empty"),
        };
        ui.horizontal(|ui| {
            let edit = line_edit(&mut now, &format!("plugin-set-{}", s.name), hint)
                .password(s.secret)
                .desired_width((ui.available_width() - 110.0).max(120.0));
            field(ui, edit);
            let value = if s.kind == "number" {
                now.trim()
                    .parse::<serde_json::Number>()
                    .ok()
                    .map(Value::Number)
            } else {
                Some(Value::String(now.clone()))
            };
            let wrong = value.is_none() && !now.trim().is_empty();
            let changed = typed.contains_key(&s.name);
            ui.add_enabled_ui(changed && value.is_some(), |ui| {
                if button(ui, lang.t("保存", "Save")).clicked() {
                    out = value;
                }
            });
            if wrong {
                ui.label(ico(I_FAILED, 16.0, danger()))
                    .on_hover_text(lang.t("需要一个数字", "This has to be a number"));
            }
        });
        if now != before {
            if !s.secret && now == shown {
                typed.remove(&s.name);
            } else {
                typed.insert(s.name.clone(), Value::String(now));
            }
        }
    }
    if !s.description.is_empty() {
        wrap_label(ui, &s.description, 12.0, text3());
    }
    out
}

/// What a plugin made of the link in the new-download dialog.
#[derive(Default)]
pub struct Found {
    pub found: Option<Resolved>,
    pub picked: Vec<bool>,
    /// Id, title and the sites it wants.
    pub needs: Option<(String, String, Vec<String>)>,
    /// Why the plugin gave up; the link itself is used then.
    pub error: Option<String>,
    /// Allow the sites and try again, or go on without the plugin.
    pub answer: Option<bool>,
    /// The link that is not for plugins, by the user's choice.
    pub skip: Option<String>,
}

impl Found {
    pub fn ui(&mut self, ui: &mut Ui, lang: Lang) {
        if let Some(e) = &self.error {
            let note = match lang {
                Lang::Zh => format!("插件没有解析成功：{e}。将直接下载这个链接。"),
                _ => format!("The plugin did not succeed: {e}. The link itself will be used."),
            };
            say(ui, Tone::Yellow, &note);
            ui.add_space(6.0);
        }
        if let Some((_, plugin, sites)) = &self.needs {
            let note = match lang {
                Lang::Zh => format!("“{plugin}”想访问这些网站，你还没有允许："),
                _ => format!("“{plugin}” wants to reach these sites, which you have not allowed:"),
            };
            wrap_label(ui, &note, 13.0, text2());
            wrap_label(ui, &sites.join("\n"), 13.0, text());
            ui.horizontal(|ui| {
                if button(ui, lang.t("允许并重试", "Allow and try again")).clicked() {
                    self.answer = Some(true);
                }
                if button(ui, lang.t("不用插件", "Go on without it")).clicked() {
                    self.answer = Some(false);
                }
            });
            ui.add_space(6.0);
        }
        let Some(found) = self.found.as_ref().filter(|f| f.files.len() > 1) else {
            return;
        };
        let n = found.files.len();
        let on = self.picked.iter().filter(|on| **on).count();
        let chosen = found.files.iter().zip(&self.picked).filter(|(_, on)| **on);
        let total: u64 = chosen.filter_map(|(f, _)| f.size).sum();
        ui.horizontal(|ui| {
            if check(ui, lang.t("全选", "All"), on == n).clicked() {
                self.picked.fill(on != n);
            }
            let mut sum = format!("{on} / {n}");
            if total > 0 {
                sum += &format!(" · {}", fmt::fmt_size(total));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(12.0);
                ui.label(txt(sum, 12.0, text3()));
            });
        });
        ui.spacing_mut().item_spacing.y = 0.0;
        let rows = ScrollArea::vertical().id_salt("found").max_height(154.0);
        rows.show_rows(ui, 28.0, n, |ui, range| {
            for i in range {
                let f = &found.files[i];
                let row = vec2(ui.available_width(), 28.0);
                let side = Layout::right_to_left(Align::Center);
                ui.allocate_ui_with_layout(row, side, |ui| {
                    ui.add_space(12.0);
                    let size = f.size.map(fmt::fmt_size).unwrap_or_default();
                    ui.label(txt(size, 12.0, text3()));
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        if check(ui, "", self.picked[i]).clicked() {
                            self.picked[i] = !self.picked[i];
                        }
                        let name = if f.path.is_empty() {
                            f.name.clone()
                        } else {
                            format!("{}/{}", f.path, f.name)
                        };
                        one_line(ui, &name, 13.0, text());
                    });
                });
            }
        });
        ui.spacing_mut().item_spacing.y = 6.0;
        ui.add_space(8.0);
    }

    /// Who found it, for the line below the link.
    pub fn note(&self, lang: Lang) -> Option<String> {
        let found = self.found.as_ref()?;
        Some(match (lang, found.files.len()) {
            (Lang::Zh, n) => format!("由“{}”解析 · {n} 个文件", found.plugin),
            (_, 1) => format!("Found by “{}” · 1 file", found.plugin),
            (_, n) => format!("Found by “{}” · {n} files", found.plugin),
        })
    }

    /// Tasks for the chosen files. Several go into a folder of their own.
    /// Each comes with the place of its file.
    pub fn tasks(
        &self,
        found: &Resolved,
        dir: Option<&Path>,
        usual: &Path,
    ) -> Vec<(usize, NewTask)> {
        let files = found.files.iter().zip(&self.picked).enumerate();
        let chosen = files.filter(|(_, (_, on))| **on);
        chosen
            .map(|(which, (f, _))| {
                let mut task = NewTask::new(f.request.clone());
                task.file_name = Some(f.name.clone());
                let mut below = PathBuf::new();
                if found.files.len() > 1 {
                    below.push(&found.name);
                }
                below.extend(f.path.split('/').filter(|p| !p.is_empty()));
                task.dir = if below.as_os_str().is_empty() {
                    dir.map(Path::to_path_buf)
                } else {
                    Some(dir.unwrap_or(usual).join(below))
                };
                (which, task)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sluice_core::{RequestSpec, ResolvedFile};

    fn found(files: &[(&str, &str)]) -> Found {
        let file = |(path, name): &(&str, &str)| ResolvedFile {
            name: name.to_string(),
            path: path.to_string(),
            size: Some(1),
            request: RequestSpec::new(format!("https://example.test/{name}")),
        };
        Found {
            picked: vec![true; files.len()],
            found: Some(Resolved {
                plugin: "Demo".into(),
                name: "set".into(),
                files: files.iter().map(file).collect(),
            }),
            ..Default::default()
        }
    }

    #[test]
    fn chosen_files_keep_their_folders() {
        let mut f = found(&[("", "a"), ("x/y", "b"), ("", "c")]);
        f.picked[2] = false;
        let usual = Path::new("D:/down");
        let tasks = f.tasks(f.found.as_ref().unwrap(), None, usual);
        let dirs: Vec<_> = tasks.iter().map(|(_, t)| t.dir.clone().unwrap()).collect();
        assert_eq!(
            dirs,
            [usual.join("set"), usual.join("set").join("x").join("y")]
        );
        assert_eq!((tasks[0].0, tasks[1].0), (0, 1));

        let f = found(&[("", "a")]);
        let one = f.tasks(f.found.as_ref().unwrap(), None, usual);
        assert_eq!(
            one[0].1.dir, None,
            "a single file goes where files always go"
        );
    }

    #[test]
    fn an_answer_about_another_plugin_is_not_taken_for_this_one() {
        let mut s = Scripts::default();
        s.start_adding("https://github.com/me/first");
        s.stop_adding();
        s.start_adding("https://github.com/me/demo");
        let other = PluginView {
            id: "me@first".into(),
            source: "https://github.com/me/first".into(),
            ..view("1")
        };
        let late = |p: PluginView| Reply::Plugin {
            plugin: Box::new(p),
        };
        assert!(!s.on_reply(late(other.clone())));
        assert!(s.adding.as_ref().unwrap().seen.is_none());
        assert!(!s.on_reply(late(view("d"))));
        assert_eq!(s.adding.as_ref().unwrap().seen, Some(view("d")));
        s.adding.as_mut().unwrap().busy = true;
        assert!(!s.on_reply(late(other)), "nothing was installed yet");
        assert!(s.adding());
        assert!(s.on_reply(late(view("d"))));
    }

    #[test]
    fn a_setting_stays_typed_until_the_service_has_it() {
        let typed = || BTreeMap::from([("cookie".to_string(), Value::from("abc"))]);
        let mut s = Scripts {
            list: vec![view("d")],
            open: Some(("me@demo".into(), typed())),
            sent: Some(("me@demo".into(), "cookie".into(), "abc".into())),
            ..Default::default()
        };
        // The list comes from before; it says nothing about this change.
        s.on_reply(Reply::Plugins {
            plugins: vec![view("d")],
        });
        assert_eq!(s.open.as_ref().unwrap().1, typed());
        s.on_reply(Reply::Plugin {
            plugin: Box::new(view("d")),
        });
        assert!(s.open.as_ref().unwrap().1.is_empty());
        // Typed further meanwhile: that is still to be saved.
        s.open = Some(("me@demo".into(), typed()));
        s.sent = Some(("me@demo".into(), "cookie".into(), "ab".into()));
        s.on_reply(Reply::Plugin {
            plugin: Box::new(view("d")),
        });
        assert_eq!(s.open.as_ref().unwrap().1, typed());
    }

    fn view(digest: &str) -> PluginView {
        PluginView {
            id: "me@demo".into(),
            title: "Demo".into(),
            author: "me".into(),
            description: String::new(),
            version: "1".into(),
            source: "https://github.com/me/demo".into(),
            digest: digest.into(),
            enabled: true,
            links: vec!["*://example.test/*".into()],
            sites: vec!["example.test".into()],
            own_sites: vec!["example.test".into()],
            installed: None,
            missing: vec![],
            settings: vec![],
        }
    }

    #[test]
    fn nothing_is_installed_without_the_second_step() {
        let mut s = Scripts::default();
        s.start_adding("https://github.com/me/demo");
        assert!(matches!(s.ask.as_slice(), [Command::InspectPlugin { .. }]));
        s.ask.clear();
        let seen = Reply::Plugin {
            plugin: Box::new(view("d")),
        };
        assert!(!s.on_reply(seen.clone()));
        assert!(s.adding() && s.ask.is_empty(), "it waits for the user");
        s.adding.as_mut().unwrap().busy = true;
        assert!(s.on_reply(seen));
        assert!(!s.adding());
    }
}
