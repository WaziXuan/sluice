# Sluice Download Helper · Chrome Web Store 上架草稿

## 首次上架

1. 使用长期维护的 Google 账号[注册开发者](https://developer.chrome.com/docs/webstore/register)，支付一次性注册费，验证联系邮箱，开启两步验证。
2. 在项目根目录运行 python scripts/package-webstore.py。将 target/sluice-chrome-store-<版本>.zip 传到[开发者后台](https://chrome.google.com/webstore/devconsole)的新项目，先保存草稿。包内只放运行文件，移除了开发 key。
3. 商店 ID 为 mjgnbhdfpodkooapecjkbahcgipidmpf，本地加载的 ID 仍为 lbccoeajhedfilhindjbnkmnjecnhfhl。两个都写在 crates/core/src/lib.rs 的 EXTENSION_IDS 和 scripts/install.ps1，其他来源一律拒绝。已安装的 Sluice 更新后会自己把新 ID 补进本机的清单。
4. 重新构建和分发 Windows 配套程序。用含商店公钥的本地测试副本对照 ID，验证安装、接管、拒绝、离线回退和卸载。确认旧版用户也能更新本机注册的原生消息清单。
5. 发布核实过的 [隐私政策](PRIVACY.md)，把公开可访问的网址填入后台。核对浏览器授权前的告知与同意，特别是登录 Cookie、自动接管、网页观察和播放列表请求。要点应在用户决定前可见。核实所有敏感数据处理符合[用户数据政策](https://developer.chrome.com/docs/webstore/program-policies/user-data-faq)，包括 HTTP 下载的处理。此草稿不代表已合规。
6. 填写下列表单，先选择不公开列出（知道链接的人仍能安装），验证后再考虑公开。按[发布流程](https://developer.chrome.com/docs/webstore/publish)送审，建议关闭审核通过后自动发布。

## Store listing

**Sluice 下载助手**

将 Chrome 下载和网页中的媒体交给 Windows 版 Sluice。需要另外安装 Sluice 桌面端。可通过右键菜单发送链接，或打开扩展查看当前页面识别到的音视频。按住 Alt 点击链接可跳过自动接管。对于登录后才能访问的下载，扩展可能将匹配的 Cookie 和来源页随下载地址交给本机 Sluice。仅下载你有权保存的内容。

**Sluice Download Helper**

Send Chrome downloads and media links to Sluice for Windows. Requires the separately installed Sluice desktop app. Use the link context menu or open the popup to inspect detected media. Alt-click a link to bypass automatic capture. Eligible downloads may include matching cookies and the referring page when passed to the local app. Only download content you have permission to save.

## Graphics

Use icons/icon128.png. Prepare a genuine 1280 × 800 screenshot of the popup and a second showing the Windows handoff, with no personal data. Prepare a 440 × 280 small promotional tile. Check [image requirements](https://developer.chrome.com/docs/webstore/images) before submission.

## Single purpose and permissions

Hand eligible browser downloads and selected media to the local Sluice download manager.

| Permission | Justification |
| --- | --- |
| downloads | Observe downloads, hold the final file name for up to 8 seconds until the app has answered, cancel after acceptance, remove only that canceled entry and start fallback downloads. |
| downloads.ui | Briefly suppress profile-wide download notifications during a detected attachment handoff, with a 1.2 second recovery timer. |
| cookies | Retrieve cookies matching a download URL so the local app can request signed-in resources. |
| webRequest | Observe request metadata and response types to identify media and avoid replaying unsupported requests. |
| nativeMessaging | Pass download details to com.wazixuan.sluice on the user's Windows device and check availability. |
| storage | Cache per-tab media and request details in session storage and remember site button preferences locally. |
| contextMenus | Let the user send a link to Sluice from Chrome's context menu. |
| <all_urls> | Download links, embedded players and media hosts can occur on different sites. Observe them, inspect playlists and display page controls on supported pages. |

## Privacy and policy

Review authentication information, web history, user activity and website content in the dashboard against PRIVACY.md. Cookies and signed URLs can be sensitive. No remotely hosted executable code. Playlist text is parsed as data. Verify the final package, disclosures and limited-use certifications before submitting.

## Distribution and developer information

Proposed free, unlisted initial release, Windows companion required. Confirm publisher name, support email, supported territories, policy URL, public installer link and applicable trader status before submitting. Do not post personal credentials or download URLs in support issues.

## Review notes

Provide a tested Windows installer link matching the store ID. Install the companion and enable browser integration. Right-click a public file link and send it to Sluice. Confirm a task appears. Open the popup on a page with an authorized public video. Verify Alt-click keeps a regular link in Chrome. No website login should be needed for this demonstration.

## Version history

0.1.0 · Initial draft. No upload or approval recorded here. Increase the extension manifest version for subsequent package updates.

0.3.5 · No downloads are offered on YouTube.

0.3.3 · A calmer popup with three tabs, and a button on videos that keeps clear of the player's own controls. File links open in Chrome first, so sites that check where a click came from work and one-time links are not used up. Many files at once all go to Sluice, and small ones no longer arrive twice. A file Sluice cannot get stays in Chrome. The media list stays when a page changes its own address, and a playlist is no longer pushed out by its pieces. The popup marks the video that is playing and says when Sluice is not running. The download button also finds players built as web components. Cookies kept separately for an embedded player are passed on. The extension no longer runs in incognito windows and no longer asks for the scripting permission.

0.3.0 · Add a separate sound to a video, save only the sound, and the download button for players embedded in a page.

0.2.1 · Per-site "Start directly" and "Ask first", and a choice of how a new download is announced.

0.2.0 · Tasks and connection status in the popup, grouped videos with quality choice, per-site rules, and resuming expired links.
0.1.5 · Anchor the optional download button to the visible video player as the page scrolls or resizes.

0.1.4 · Clear stale media on same-address reloads, isolate playlist inspections by page and show the loaded version in the popup.

0.1.3 · Choose available HLS qualities in the popup or page panel. The floating download button is opt-in at setup and can be toggled in the popup.

0.1.2 · Hand off common file links before Chrome starts downloading and fall back to Chrome if the app declines or is unavailable.

0.1.1 · Asks for agreement on a welcome page before anything is observed, read or handed over, and can be turned off there.
