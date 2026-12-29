//! Every UI string in both languages, so all wording lives in one place and one test
//! checks the rules: buttons are verbs, errors start with 无法, no exclamation marks.

use crate::i18n::Lang;

macro_rules! texts {
    ($($name:ident: $zh:literal, $en:literal;)*) => {
        impl Lang {
            $(pub fn $name(self) -> &'static str { self.t($zh, $en) })*
        }
        #[cfg(test)]
        const ALL: &[(&str, &str, &str)] = &[$((stringify!($name), $zh, $en)),*];
    };
}

texts! {
    tagline: "下载管理器", "Download manager";
    // Pages and filters
    all: "全部", "All";
    active: "未完成", "Unfinished";
    done: "已完成", "Completed";
    failed: "失败", "Failed";
    kinds: "类型", "Types";
    video: "视频", "Video";
    audio: "音乐", "Audio";
    image: "图片", "Images";
    document: "文档", "Documents";
    archive: "压缩包", "Archives";
    program: "程序", "Programs";
    other: "其他", "Other";
    settings: "设置", "Settings";
    // Buttons and menus
    act_new: "新建下载", "New download";
    batch_add: "批量添加", "Batch add";
    batch_back: "返回", "Back";
    batch_paste: "粘贴链接，每行一条", "Paste one link per line";
    batch_split_input: "请把输入拆成较小的批次", "Split the input into smaller batches";
    batch_preview: "预览", "Preview";
    batch_edit_links: "修改链接", "Edit links";
    batch_name_template: "{name} 原文件名，{index} 序号，{ext} 扩展名", "{name} file name, {index} number, {ext} extension";
    batch_template_invalid: "无法应用此模板", "Couldn't apply this template";
    batch_scan: "正在检查已有名称", "Checking existing names";
    batch_scan_invalid: "无法读取目录中的已有名称", "Couldn't read existing names in this folder";
    batch_problems: "只看有问题的", "Problems only";
    batch_select_downloadable: "全选可下载", "Select downloadable";
    batch_clear_selection: "取消选择", "Clear selection";
    batch_summary: "已知至少 {size}，另有 {unknown} 项未知", "Known at least {size}, {unknown} unknown";
    batch_reset: "恢复", "Reset";
    batch_invalid_link: "无效链接", "Invalid link";
    batch_duplicate: "重复", "Duplicate";
    batch_needs_login: "需登录", "Sign-in required";
    batch_unknown_size: "大小未知", "Unknown size";
    batch_probe_failed: "无法探测", "Probe failed";
    batch_ready: "可下载", "Ready";
    batch_path_too_long: "目标路径过长", "Target path too long";
    no_problems: "没有问题", "No problems";
    ask_title: "确认下载", "New download";
    progress_title: "下载中", "Downloading";
    err_service_lost: "无法继续：和后台的连接断开了", "Couldn't go on: the connection to the service was lost";
    err_service_thread: "无法启动连接线程", "Couldn't start the connection thread";
    err_service_pipe: "无法读取管道名", "Couldn't read the pipe name";
    err_service_connect: "无法连接后台", "Couldn't connect to the service";
    err_service_load: "无法从后台获取列表", "Couldn't get the list from the service";
    act_view: "查看", "View";
    font_license: "Google Sans 字体许可", "Google Sans font license";
    act_download: "下载", "Download";
    act_later: "稍后下载", "Download later";
    act_cancel: "取消", "Cancel";
    act_close: "关闭", "Close";
    act_pause: "暂停", "Pause";
    act_deselect: "取消选择", "Clear selection";
    only_these: "只选择这些", "Select only these";
    act_resume: "继续", "Resume";
    act_retry: "重试", "Try again";
    act_retry_now: "立即重试", "Try now";
    act_again: "重新下载", "Download again";
    act_remove: "移除", "Remove";
    act_remove_file: "移除并删除文件…", "Remove and delete file…";
    act_delete_file: "删除文件", "Delete file";
    act_open: "打开", "Open";
    act_open_folder: "打开文件夹", "Show in folder";
    act_copy_link: "复制链接", "Copy link";
    act_copy_links: "复制链接", "Copy links";
    act_relink: "更换链接…", "Replace link…";
    act_replace: "更换", "Replace";
    act_start: "启动", "Start";
    act_reconnect: "重新连接", "Reconnect";
    act_undo: "撤销", "Undo";
    act_choose: "选择…", "Browse…";
    act_show_all: "查看全部", "Show all";
    act_pause_all: "全部暂停", "Pause all";
    act_resume_all: "全部继续", "Resume all";
    act_clear_done: "清除已完成", "Clear completed";
    act_from_browser: "从浏览器获取", "Get it from the browser";
    act_check_update: "检查更新", "Check now";
    act_update: "更新", "Update";
    act_open_releases: "打开下载页", "Open the download page";
    act_stop_waiting: "停止等待", "Stop waiting";
    more: "更多", "More";
    more_options: "更多选项", "More options";
    search: "搜索", "Search";
    sort_added: "最近添加", "Recently added";
    sort_name: "按名称", "Name";
    sort_size: "按大小", "Size";
    sort_status: "按状态", "Status";
    sort_tip: "排序方式", "Sort by";
    sort_reverse: "反向排列", "Reverse order";
    // List
    col_name: "名称", "Name";
    col_progress: "进度", "Progress";
    col_eta: "剩余时间", "Time left";
    col_size: "大小", "Size";
    empty_all: "没有下载任务", "No downloads yet";
    empty_all_body: "复制链接后按 Ctrl+V，或者新建下载。", "Copy a link and press Ctrl+V, or add one with New download.";
    empty_active: "没有未完成的任务", "Nothing unfinished";
    empty_active_body: "新的下载会出现在这里。", "New downloads appear here.";
    empty_done: "还没有完成的下载", "No completed downloads yet";
    empty_done_body: "下载完成的文件会出现在这里。", "Finished files appear here.";
    empty_failed: "没有失败的任务", "No failed downloads";
    empty_failed_body: "下载出错时，可以在这里查看原因并重试。", "If a download fails, you can see why and try again here.";
    empty_kind: "没有这类文件", "No files of this type";
    empty_kind_body: "下载的文件会按类型归到这里。", "Downloads are grouped here by type.";
    empty_search: "没有找到匹配的任务", "No matching downloads";
    empty_search_body: "换一个文件名或网址试试。", "Try another file name or address.";
    offline_title: "后台没有运行", "The background service isn't running";
    offline_body: "下载由后台完成，启动后即可继续。", "Downloads run in the background service. Start it to continue.";
    connecting: "正在连接后台…", "Connecting to the background service…";
    daemon_missing: "没有找到 sluice.exe，请重新安装 Sluice。", "sluice.exe is missing. Reinstall Sluice.";
    idle: "没有下载", "Nothing downloading";
    no_limit: "不限速", "No limit";
    // Details
    connections: "连接数", "Connections";
    speed_limit: "限速", "Speed limit";
    zero_no_limit: "0 表示不限速", "0 means no limit";
    resumable: "支持续传", "Can be resumed";
    not_resumable: "不支持续传", "Can't be resumed";
    segments: "片段", "Segments";
    link: "链接", "Link";
    saved_to: "保存位置", "Saved to";
    added_at: "添加时间", "Added";
    quality: "清晰度", "Quality";
    expand: "显示详细信息", "Show details";
    collapse: "隐藏详细信息", "Hide details";
    // New download
    link_hint: "粘贴一个或多个链接", "Paste one or more links";
    link_kinds: "支持 http、https、ftp 和 m3u8 视频。", "Works with http, https, ftp and m3u8 video.";
    act_add_scheme: "加上 https", "Add https";
    err_offline: "无法添加：后台没有运行", "Couldn't add: the background service isn't running";
    act_review_links: "逐个查看…", "Review each…";
    act_open_batch: "批量添加…", "Batch add…";
    link_invalid: "无法添加：链接需要以 http、https 或 ftp 开头", "Couldn't add: links must start with http, https or ftp";
    file_name: "文件名", "File name";
    auto_name: "自动", "Automatic";
    save_to: "保存到", "Save to";
    by_kind: "按类型自动选择", "Chosen by file type";
    probing: "正在获取文件信息…", "Getting file details…";
    best_quality: "最佳画质", "Best quality";
    user: "用户名", "User name";
    password: "密码", "Password";
    referer: "来源网页", "Web page";
    optional: "可不填", "Optional";
    sign_in_note: "只有网站要求登录时才需要填写。", "Only needed when the site asks you to sign in.";
    hls_video: "m3u8 视频", "m3u8 video";
    size_unknown: "大小未知", "Unknown size";
    // Confirm and done windows
    always_start: "以后直接开始下载", "Start right away from now on";
    gone: "这个任务已经不在了。", "This download is no longer there.";
    done_title: "下载完成", "Download complete";
    act_hide: "转到后台", "Hide";
    act_cancel_download: "取消下载", "Cancel download";
    act_cancel_sure: "确认取消", "Yes, cancel";
    act_keep: "保留", "Keep";
    stays_open: "保持打开", "Stays open";
    act_show_main: "打开主窗口", "Open Sluice";
    // Relink
    relink_title: "更换链接", "Replace link";
    relink_body: "已经下载的部分会保留，文件相同时接着下载。", "What's already downloaded is kept, and continues if it's the same file.";
    relink_browser: "在浏览器里重新点一次下载，新链接会自动用到这个任务上。", "Click the download in your browser again. Its new link goes to this task.";
    relink_waiting: "正在等待浏览器，请在网页上重新点击下载…", "Waiting for the browser. Click the download on the page again…";
    relink_checking: "正在检查新链接…", "Checking the new link…";
    recover_proxy: "代理设置", "Proxy settings";
    new_link: "新链接", "New link";
    // Delete
    delete_title: "删除文件？", "Delete the file?";
    // Notes
    added: "已添加下载", "Download added";
    added_later: "已添加，等你开始", "Added. Start it whenever you like";
    link_replaced: "已更换链接，继续下载", "Link replaced. Download continues";
    nothing_to_clear: "没有已完成的任务", "No completed downloads";
    // Errors of the window itself
    act_collapse: "收起", "Hide";
    saved_now: "已保存", "Saved";
    not_saved: "还没有保存", "Not saved";
    proxy_empty: "还没有生效：填写地址和端口后才使用，例如 127.0.0.1:2048", "Not in use yet. Enter an address and port, for example 127.0.0.1:2048";
    err_save: "无法保存设置", "Couldn't save the settings";
    err_open: "无法打开文件：文件已被移动或删除", "Couldn't open the file: it was moved or deleted";
    err_remove: "无法移除任务", "Couldn't remove the download";
    err_confirm: "无法开始下载", "Couldn't start the download";
    err_cancel: "无法取消下载", "Couldn't cancel the download";
    err_pause: "无法暂停", "Couldn't pause";
    err_resume: "无法继续", "Couldn't resume";
    err_show: "无法打开主窗口", "Couldn't open Sluice";
    err_relink: "无法更换链接", "Couldn't replace the link";
    err_add: "无法添加下载", "Couldn't add the download";
    err_add_unsure: "无法确认是否已添加：连接断开了，请先看一下列表", "Couldn't confirm that this was added: the connection was lost. Check the list first";
    adding: "正在添加…", "Adding…";
    err_refused: "无法获取文件信息：网站拒绝访问，可能需要登录", "Couldn't get the file details: the site refused. It may need a sign-in";
    err_startup: "无法更改开机启动", "Couldn't change the start with Windows";
    err_after: "无法更改下载完成后的动作", "Couldn't change what happens after downloads finish";
    err_tune: "无法更改任务", "Couldn't change the download";
    // Settings
    sec_downloads: "下载", "Downloads";
    sec_browser: "浏览器", "Browser";
    sec_network: "网络", "Network";
    pill_idle: "未连接", "Not connected";
    pill_busy: "端口被占用", "Port in use";
    sec_done: "下载完成后", "When done";
    sec_look: "常规", "General";
    sec_update: "更新", "Updates";
    set_startup: "开机时启动", "Start with Windows";
    set_startup_note: "登录 Windows 后在后台运行，不打开窗口", "Runs in the background after you sign in, without a window";
    set_startup_blocked: "已在任务管理器中禁用，打开这里的开关可重新启用", "Turned off in Task Manager. Turn it on here to start again";
    set_dir: "下载文件夹", "Download folder";
    set_kinds: "按类型分文件夹", "Sort into folders by type";
    set_kinds_note: "保存到下载文件夹里的“视频”“音乐”等子文件夹", "Saves into Video, Audio and other folders inside the download folder";
    set_date: "使用服务器上的文件日期", "Use the file date from the server";
    set_date_note: "关闭时，文件日期是下载完成的时间", "When off, files get the time the download finished";
    set_connections: "每个任务的连接数", "Connections per download";
    set_connections_note: "新任务使用，单个任务可以另外调整", "For new downloads. Each one can be changed separately";
    set_max_active: "同时下载的任务数", "Downloads at the same time";
    set_max_active_note: "其余任务排队等待", "The rest wait in line";
    set_limit: "总限速", "Overall speed limit";
    set_capture: "接管浏览器下载", "Browser downloads";
    capture_ask: "先询问", "Ask first";
    capture_direct: "直接下载", "Start right away";
    capture_off: "不接管", "Leave to the browser";
    capture_ask_note: "先确认文件名和保存位置", "Confirm the name and folder first";
    capture_direct_note: "点击后直接开始，保存到下载文件夹", "Starts at once and saves to the download folder";
    capture_off_note: "浏览器自己下载，仍可手动发送链接", "The browser downloads by itself. You can still send links";
    set_min: "最小文件大小", "Smallest file size";
    set_min_note: "更小的文件留给浏览器", "Smaller files stay in the browser";
    set_skip: "不接管的扩展名", "Extensions to leave alone";
    set_skip_note: "用逗号分隔，例如 exe, msi", "Separate with commas, for example exe, msi";
    set_extension: "Sluice 浏览器扩展", "Sluice browser extension";
    extension_seen: "已安装并连接过", "Installed and has connected";
    extension_unpack_note: "一键解压到本地文件夹，再在 chrome://extensions 加载已解压的扩展程序", "Unpack to a folder, then click Load unpacked at chrome://extensions";
    extension_unpacked_toast: "已解压扩展并复制路径，在 chrome://extensions 点“加载已解压的扩展程序”粘贴即可", "Extension unpacked and path copied. Paste it into Load unpacked at chrome://extensions";
    act_unpack_ext: "解压扩展", "Unpack";
    act_update_ext: "更新扩展", "Update";
    act_reunpack_ext: "重新解压", "Re-unpack";
    act_copy_path: "复制路径", "Copy path";
    act_open_dir: "打开文件夹", "Open folder";
    copied: "已复制", "Copied";
    err_unpack_ext: "无法解压浏览器扩展", "Couldn't unpack the browser extension";
    act_how_to_install: "查看安装方法", "How to install";
    act_get_extension: "安装浏览器扩展…", "Install the browser extension…";
    hint_extension: "浏览器里点的下载，也可以由 Sluice 接管", "Sluice can also take over downloads from your browser";
    set_ndm: "兼容 Neat Download Manager 扩展", "Also work with the Neat Download Manager extension";
    ndm_off: "已关闭", "Off";
    ndm_busy: "无法连接扩展：请先退出 Neat Download Manager", "Couldn't connect: exit Neat Download Manager first";
    ndm_ready: "已就绪，等待浏览器连接", "Ready for the browser to connect";
    set_panel: "在网页视频上显示下载按钮", "Show a download button on web videos";
    set_panel_note: "由 Neat Download Manager 扩展显示", "Shown by the Neat Download Manager extension";
    set_proxy: "代理", "Proxy";
    proxy_none: "不使用", "Off";
    proxy_system: "跟随系统", "Follow Windows";
    proxy_manual: "手动设置", "Manual";
    proxy_address: "代理地址", "Proxy address";
    proxy_hint: "例如 127.0.0.1:2048 或 socks5://127.0.0.1:1080", "For example 127.0.0.1:2048 or socks5://127.0.0.1:1080";
    proxy_fallback: "代理没开时直连", "Go direct when the proxy is off";
    proxy_fallback_on: "只对本机的代理有效，例如 Clash", "Only for a proxy on this PC, such as Clash";
    proxy_fallback_off: "代理没开时下载会失败；FTP 不经过代理，也不能下载", "Downloads fail while the proxy is off. FTP can't use a proxy, so it is off too";
    proxy_sign_in: "代理登录", "Proxy sign-in";
    proxy_invalid: "无法保存：请填写代理的地址和端口", "Couldn't save: enter the proxy's address and port";
    set_agent: "用户代理", "User agent";
    set_agent_note: "浏览器没有提供时使用，留空则使用默认值", "Used when the browser doesn't send one. Leave empty for the default";
    set_notify: "显示系统通知", "Show a notification";
    set_progress: "显示进度小窗", "Show a progress window";
    set_progress_note: "从浏览器下载时弹出，下载完后可以直接打开文件", "Opens for downloads from the browser and offers the file at the end";
    set_window: "显示完成窗口", "Show a window";
    set_window_note: "可以直接打开文件或文件夹", "Lets you open the file or its folder";
    set_after_all: "全部下载完成后", "After all downloads";
    set_after_all_note: "仅本次生效；触发前有 60 秒可取消", "Applies once; gives 60 seconds to cancel";
    after_none: "无", "None";
    after_sleep: "睡眠", "Sleep";
    after_shutdown: "关机", "Shut down";
    after_sleep_short: "下完后睡眠", "Sleep when done";
    after_shutdown_short: "下完后关机", "Shut down when done";
    after_sleep_title: "即将睡眠", "Going to sleep";
    after_shutdown_title: "即将关机", "Shutting down";
    act_sleep_now: "立即睡眠", "Sleep now";
    act_shutdown_now: "立即关机", "Shut down now";
    set_remux: "把 m3u8 视频转成 MP4", "Turn m3u8 video into MP4";
    set_remux_note: "播放器里可以正常拖动进度", "So players can jump to any point";
    remux_missing: "无法转换：未找到 ffmpeg，将保留 .ts 文件", "Couldn't convert: ffmpeg wasn't found, so .ts files are kept";
    act_copy_install: "复制安装命令", "Copy install command";
    install_copied: "已复制，在终端中运行即可", "Copied. Run it in Terminal";
    set_auto_update: "安装更新", "Install updates";
    update_auto: "自动", "Automatically";
    update_manual: "手动", "Manually";
    update_auto_note: "每次启动时检查，没有下载任务、也没有打开的窗口时自动安装", "Checked at every start. Installed when nothing downloads and no window is open";
    update_manual_note: "每次启动时检查，有新版本时通知你", "Checked at every start. You get a notification when there is one";
    update_ready: "有新版本", "Update available";
    update_checking: "正在检查…", "Checking…";
    update_preparing: "正在准备更新…", "Getting ready to update…";
    update_restarting: "正在更新，Sluice 会重新启动", "Updating. Sluice will restart";
    update_never: "还没有检查过更新", "Not checked yet";
    update_pauses: "更新时会暂停下载，之后自动继续", "Downloads pause during the update and go on afterwards";
    err_update_unreachable: "无法更新：连接不到 GitHub", "Couldn't update: GitHub can't be reached";
    err_update_proxy: "无法更新：代理没有启动，而设置不允许直连", "Couldn't update: the proxy is off, and the settings don't allow a direct connection";
    err_update_file: "无法更新：下载的文件没有通过校验，请重试", "Couldn't update: the downloaded file didn't pass its check. Try again";
    err_update_signature: "无法更新：这个版本没有作者的签名，没有安装", "Couldn't update: this version isn't signed by the author, so it was not installed";
    err_update_replace: "无法更新：程序文件替换不了，当前版本没有变化", "Couldn't update: the program files couldn't be replaced. Nothing was changed";
    err_update_start: "无法更新：新版本没有正常启动，已恢复到当前版本", "Couldn't update: the new version didn't start, so this one was restored";
    set_language: "语言", "Language";
    lang_system: "跟随系统", "Follow Windows";
    lang_zh: "中文", "中文";
    lang_en: "English", "English";
    set_backup: "备份与迁移", "Backup & transfer";
    set_backup_note: "导出设置与网站规则，方便换电脑时恢复", "Export settings and site rules to move to another PC";
    act_export: "导出…", "Export…";
    act_import: "导入…", "Import…";
    settings_exported: "已导出设置", "Settings exported";
    settings_exported_no_auth: "已导出设置，代理账号和密码未包含在内", "Settings exported without proxy sign-in details";
    settings_imported: "已导入设置", "Settings imported";
    settings_imported_reset: "已导入设置，原下载文件夹在本机不可用，已重置为默认目录", "Settings imported. The download folder wasn't found here and was reset";
    settings_imported_clamped: "已导入设置，部分数值已按范围调整", "Settings imported. Some values were adjusted to fit";
    settings_imported_reset_clamped: "已导入设置，下载文件夹已重置且部分数值已调整", "Settings imported. Folder reset and some values adjusted";
    err_export_settings: "无法导出设置", "Couldn't export the settings";
    err_import_settings: "无法导入设置", "Couldn't import the settings";
}

impl Lang {
    pub fn selected(self, n: usize) -> String {
        match self {
            Lang::Zh => format!("已选择 {n} 个任务"),
            Lang::En => format!("{n} downloads selected"),
        }
    }

    pub fn items(self, n: usize) -> String {
        match (self, n) {
            (Lang::Zh, n) => format!("{n} 个任务"),
            (Lang::En, 1) => "1 download".into(),
            (Lang::En, n) => format!("{n} downloads"),
        }
    }

    /// A button that only fits some of the selected tasks says how many.
    pub fn for_some(self, label: &str, fits: usize, all: usize) -> String {
        if fits == all {
            label.into()
        } else {
            format!("{label} ({fits})")
        }
    }

    pub fn removed(self, n: usize) -> String {
        match (self, n) {
            (Lang::Zh, 1) => "已移除任务".into(),
            (Lang::Zh, n) => format!("已移除 {n} 个任务"),
            (Lang::En, 1) => "Download removed".into(),
            (Lang::En, n) => format!("{n} downloads removed"),
        }
    }

    pub fn added_many(self, n: usize) -> String {
        match self {
            Lang::Zh => format!("已添加 {n} 个下载"),
            Lang::En => format!("{n} downloads added"),
        }
    }

    pub fn not_added(self, n: usize) -> String {
        match (self, n) {
            (Lang::Zh, n) => format!("有 {n} 个没有加上"),
            (Lang::En, 1) => "One download wasn't added".into(),
            (Lang::En, n) => format!("{n} downloads weren't added"),
        }
    }

    pub fn download_many(self, n: usize) -> String {
        match self {
            Lang::Zh => format!("下载 {n} 个文件"),
            Lang::En if n == 1 => "Download 1 file".into(),
            Lang::En => format!("Download {n} files"),
        }
    }

    pub fn lines(self, n: usize) -> String {
        match self {
            Lang::Zh => format!("{n} 行"),
            Lang::En if n == 1 => "1 line".into(),
            Lang::En => format!("{n} lines"),
        }
    }

    pub fn sizes_left(self, n: usize) -> String {
        match self {
            Lang::Zh => format!("正在获取大小，还有 {n} 个"),
            Lang::En => format!("Getting sizes, {n} left"),
        }
    }

    /// Stands for a line that is no link, so it can be found in what was pasted.
    pub fn nth_link(self, n: usize) -> String {
        match self {
            Lang::Zh => format!("第 {n} 个"),
            Lang::En => format!("No. {n}"),
        }
    }

    pub fn sizes_total(self, size: &str) -> String {
        match self {
            Lang::Zh => format!("共 {size}"),
            Lang::En => format!("{size} in all"),
        }
    }

    pub fn links_copied(self, n: usize) -> String {
        match (self, n) {
            (Lang::Zh, 1) => "已复制链接".into(),
            (Lang::En, 1) => "Link copied".into(),
            (Lang::Zh, n) => format!("已复制 {n} 个链接"),
            (Lang::En, n) => format!("{n} links copied"),
        }
    }

    /// What went wrong, then why.
    pub fn because(self, what: &str, why: &str) -> String {
        match self {
            Lang::Zh => format!("{what}：{why}"),
            Lang::En => format!("{what}: {why}"),
        }
    }

    /// When the window of a finished download closes by itself.
    pub fn closes_in(self, secs: u32) -> String {
        match self {
            Lang::Zh => format!("{secs} 秒后关闭"),
            Lang::En => format!("Closes in {secs} s"),
        }
    }

    pub fn after_countdown_short(
        self,
        action: sluice_core::protocol::AfterAction,
        secs: u8,
    ) -> String {
        use sluice_core::protocol::AfterAction;
        match (self, action) {
            (Lang::Zh, AfterAction::Sleep) => format!("{secs} 秒后睡眠"),
            (Lang::Zh, AfterAction::Shutdown) => format!("{secs} 秒后关机"),
            (Lang::En, AfterAction::Sleep) => format!("Sleep in {secs} s"),
            (Lang::En, AfterAction::Shutdown) => format!("Shut down in {secs} s"),
            _ => String::new(),
        }
    }

    pub fn after_countdown_body(
        self,
        action: sluice_core::protocol::AfterAction,
        secs: u8,
    ) -> String {
        use sluice_core::protocol::AfterAction;
        match (self, action) {
            (Lang::Zh, AfterAction::Sleep) => format!("所有下载已完成，将在 {secs} 秒后睡眠。"),
            (Lang::Zh, AfterAction::Shutdown) => format!("所有下载已完成，将在 {secs} 秒后关机。"),
            (Lang::En, AfterAction::Sleep) => {
                format!("All downloads finished. Sleeping in {secs} seconds.")
            }
            (Lang::En, AfterAction::Shutdown) => {
                format!("All downloads finished. Shutting down in {secs} seconds.")
            }
            _ => String::new(),
        }
    }

    /// What in the link field is not a link.
    pub fn bad_link(self, word: &str) -> String {
        let mut short: String = word.chars().take(48).collect();
        if short.len() < word.len() {
            short.push('…');
        }
        match self {
            Lang::Zh => format!("无法识别“{short}”：链接以 http://、https:// 或 ftp:// 开头"),
            Lang::En => {
                format!("Couldn't read “{short}”: links start with http://, https:// or ftp://")
            }
        }
    }

    pub fn many_links(self, n: usize) -> String {
        match self {
            Lang::Zh => format!("{n} 个链接，文件名自动获取。"),
            Lang::En => format!("{n} links. File names are found automatically."),
        }
    }

    pub fn update_offer(self, version: &str) -> String {
        match self {
            Lang::Zh => format!("有新版本 {version}"),
            Lang::En => format!("Version {version} is available"),
        }
    }

    pub fn update_from(self, version: &str) -> String {
        match self {
            Lang::Zh => format!("现在是 {version}"),
            Lang::En => format!("You have {version}"),
        }
    }

    pub fn update_waiting(self, version: &str) -> String {
        match self {
            Lang::Zh => format!("新版本 {version} 会在没有下载任务、关闭窗口后自动安装"),
            Lang::En => format!(
                "Version {version} installs by itself once nothing downloads and the window is closed"
            ),
        }
    }

    pub fn update_loading(self, percent: u64) -> String {
        match self {
            Lang::Zh => format!("正在下载新版本 {percent}%"),
            Lang::En => format!("Downloading the new version, {percent}%"),
        }
    }

    pub fn update_latest(self, unix: u64) -> String {
        let when = self.moment(unix);
        match self {
            Lang::Zh => format!("已是最新版本，上次检查：{when}"),
            Lang::En => format!("Up to date. Last checked: {when}"),
        }
    }

    pub fn update_news(self, version: &str) -> String {
        match self {
            Lang::Zh => format!("{version} 的更新内容"),
            Lang::En => format!("What's new in {version}"),
        }
    }

    pub fn updated(self, version: &str) -> String {
        match self {
            Lang::Zh => format!("已更新到 {version}"),
            Lang::En => format!("Updated to {version}"),
        }
    }

    pub fn running(self, n: usize) -> String {
        match (self, n) {
            (Lang::Zh, n) => format!("{n} 个任务正在下载"),
            (Lang::En, 1) => "1 download running".into(),
            (Lang::En, n) => format!("{n} downloads running"),
        }
    }

    pub fn capped(self, speed: &str) -> String {
        match self {
            Lang::Zh => format!("限速 {speed}"),
            Lang::En => format!("Limited to {speed}"),
        }
    }

    pub fn ndm_connected(self, n: u32) -> String {
        match (self, n) {
            (Lang::Zh, 1) => "NDM 扩展已连接".into(),
            (Lang::Zh, n) => format!("NDM 扩展已连接 {n} 个浏览器"),
            (Lang::En, 1) => "NDM connected".into(),
            (Lang::En, n) => format!("NDM connected in {n} browsers"),
        }
    }

    pub fn extension_ready(self, version: &str) -> String {
        match self {
            Lang::Zh => format!("已安装并连接过（v{version}）"),
            Lang::En => format!("Installed and connected (v{version})"),
        }
    }

    pub fn extension_unpacked_load(self, version: &str) -> String {
        match self {
            Lang::Zh => {
                format!("已解压（v{version}）· 在 chrome://extensions 开启开发者模式并加载此文件夹")
            }
            Lang::En => format!(
                "Unpacked (v{version}) · Turn on Developer mode at chrome://extensions and load this folder"
            ),
        }
    }

    pub fn extension_outdated(self, current: &str, target: &str) -> String {
        match self {
            Lang::Zh => format!("本地扩展为 v{current}，可一键更新到 v{target}"),
            Lang::En => format!("Local folder is v{current}. Update to v{target} in one click"),
        }
    }

    pub fn extension_updated(self, version: &str) -> String {
        match self {
            Lang::Zh => format!("浏览器扩展已更新到 v{version}"),
            Lang::En => format!("Browser extension updated to v{version}"),
        }
    }

    pub fn probe_failed(self, reason: &str) -> String {
        match self {
            Lang::Zh => format!("{reason}。仍然可以尝试下载。"),
            Lang::En => format!("{reason}. You can still try to download."),
        }
    }

    /// Advisory when the target volume has less free space than the download needs.
    pub fn low_disk(self, free: &str, need: &str) -> String {
        match self {
            Lang::Zh => format!("磁盘可用空间不足（剩余 {free}，需要 {need}）"),
            Lang::En => format!("Not enough disk space ({free} available, {need} needed)"),
        }
    }

    pub fn and_more(self, n: usize) -> String {
        match self {
            Lang::Zh => format!("以及另外 {n} 个文件"),
            Lang::En => format!("and {n} more"),
        }
    }

    pub fn delete_body(self, n: usize) -> String {
        match (self, n) {
            (Lang::Zh, 1) => "会移除这个任务，并删除已下载的文件。删除后无法恢复。".into(),
            (Lang::Zh, n) => format!("会移除 {n} 个任务，并删除已下载的文件。删除后无法恢复。"),
            (Lang::En, 1) => {
                "This removes the download and deletes its file. The file can't be recovered."
                    .into()
            }
            (Lang::En, n) => format!(
                "This removes {n} downloads and deletes their files. The files can't be recovered."
            ),
        }
    }

    /// A moment as people say it: today at 14:20, 12-18 09:05, 2025-01-02.
    pub fn moment(self, unix: u64) -> String {
        let (at, now) = (crate::win::local_time(unix), crate::win::now());
        let time = format!("{:02}:{:02}", at[3], at[4]);
        if at[..3] == now[..3] {
            format!("{} {time}", self.t("今天", "Today"))
        } else if at[0] == now[0] {
            format!("{:02}-{:02} {time}", at[1], at[2])
        } else {
            format!("{}-{:02}-{:02}", at[0], at[1], at[2])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_keys_have_chinese_and_english() {
        let required = [
            "add",
            "back",
            "paste",
            "split_input",
            "preview",
            "edit_links",
            "name_template",
            "template_invalid",
            "scan",
            "scan_invalid",
            "problems",
            "select_downloadable",
            "clear_selection",
            "summary",
            "reset",
            "invalid_link",
            "duplicate",
            "needs_login",
            "unknown_size",
            "probe_failed",
            "ready",
            "path_too_long",
        ];
        let entries: std::collections::HashMap<_, _> = ALL
            .iter()
            .filter_map(|(key, zh, en)| key.strip_prefix("batch_").map(|key| (key, (*zh, *en))))
            .collect();
        assert_eq!(entries.len(), required.len());
        for key in required {
            let (zh, en) = entries[key];
            assert!(!zh.is_ascii());
            assert!(en.is_ascii() && !en.is_empty());
        }
    }
    #[test]
    fn wording_rules() {
        for (name, zh, en) in ALL {
            assert!(
                !zh.contains(['！', '!']) && !en.contains('!'),
                "{name}: exclamation mark"
            );
            assert!(!zh.is_empty() && !en.is_empty(), "{name}: empty");
            let error = name.starts_with("err_") || name.ends_with("_invalid");
            if error {
                assert!(zh.starts_with("无法"), "{name}: {zh}");
                assert!(en.starts_with("Couldn't"), "{name}: {en}");
            }
            if name.starts_with("act_") || error {
                assert!(
                    !zh.ends_with('。') && !en.ends_with('.'),
                    "{name}: full stop"
                );
            }
            if name.starts_with("act_") {
                assert!(zh.chars().count() <= 8, "{name}: {zh}");
            }
        }
    }
}
