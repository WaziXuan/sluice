# Sluice

English | [简体中文](README.zh-CN.md)

A download manager for Windows, written in Rust. It downloads over several connections, picks up where it left off, and saves m3u8 video from web pages.

![Main window](docs/images/main-en.png)

- **Several connections.** HTTP, HTTPS and FTP, with up to 32 connections per download. Before resuming it checks that the file on the server is still the same. Unfinished files are only ever called `.part`, and existing files are never overwritten.
- **m3u8 video.** Choose the quality; the parts are joined into one file, and turned into MP4 if ffmpeg is installed. Plain AES-128 works. DRM does not.
- **Sound.** Joins a video with a separate audio file, or keeps only the sound. Needs ffmpeg.
- **Browser downloads.** Ask first, start right away, or leave them to the browser. Works with the Neat Download Manager extension for Chrome, and comes with an extension of its own.
- **Expired links.** Replace the link, or click the download in the browser again; what is already there is kept.
- **Many at once.** Pull a box over the list to select, or use Ctrl, Shift and Shift with the arrow keys, then pause, resume or remove them together.
- **Drag in and out.** Finished downloads can be dragged from the file icon, details bar or done window straight into chat apps, Explorer and other programs (copy only, never moved). You can also drop `.url` shortcuts, link lists, or settings and rule `.json` files straight into the main window.
- **When done.** Choose to sleep or shut down once all downloads finish for the current session. Full-screen games and films hold it back, and there are 60 seconds to cancel.
- **Proxy.** Off, the one set in Windows, or a manual one. When a proxy on this PC isn't running, Sluice can go direct or refuse to.
- **Speed limit.** Set it in Settings, or switch it on and off from the tray menu or by right-clicking the speed card in the sidebar.
- **Settings transfer.** Export and import settings and site rules under Settings → General (without proxy passwords), or with `sluicectl settings export/import`.
- **Out of the way.** Nothing pops up over a full-screen game or film; what finished in the meantime is told afterwards, in one notification.
- **Light.** The service and the window are separate programs, so a closed window uses no graphics memory.
- **Updates.** Sluice looks for a new version at every start. It can install updates by itself or leave that to you. Updates must carry the author's signature. If a new version doesn't start, the one before it comes back.

The interface is available in English and Simplified Chinese.

## Install

Requires 64-bit Windows 10 or 11.

1. Download `Sluice-<version>-windows-x64.zip` from the [latest release](https://github.com/WaziXuan/sluice/releases/latest) and extract all of it.
2. Open `Install.cmd` in the extracted folder.

It installs to `%LOCALAPPDATA%\Programs\Sluice`, needs no administrator rights and puts a shortcut in the Start menu. The first time, it also makes Sluice start when you sign in; installing again leaves that as it is. You can change it under Settings → General, or choose while installing: `.\Install.cmd -NoAutostart` or `.\Install.cmd -Autostart`. To uninstall, find Sluice under Installed apps in Windows settings.

**If Windows warns or refuses.** The programs aren't code-signed.
- SmartScreen may say "Windows protected your PC". Choose More info, then Run anyway, if you trust the download.
- Smart App Control, on some Windows 11 PCs, can block unsigned programs altogether, and it has no exception for a single app. Sluice then can't run while it is on. You find it in Windows Security under App & browser control.

**ffmpeg** is optional. Sluice needs it to turn m3u8 video into MP4 and to join or keep sound. To install it: `winget install Gyan.FFmpeg`. Settings shows when it is missing.

## Connect the browser

- **With the Neat Download Manager extension:** it works as it is, with nothing to set up. Neat Download Manager itself can't run at the same time, because both use the same port.
- **With Sluice's own extension:** open `chrome://extensions`, turn on Developer mode, click Load unpacked and choose `%LOCALAPPDATA%\Programs\Sluice\extension` (paste that into the address bar of the folder dialog). The installer puts the extension there, and always in the same place. One of the two extensions is enough.

When Sluice isn't running, a download you click in the browser starts it. After you quit Sluice yourself, downloads stay in the browser until you open it again; the extension has a button for that.

From 0.3.5 on, Sluice also puts the new extension into this folder after an update, and the extension reloads itself when you switch to another program. Pages that are already open need a reload. Extensions up to 0.3.4 can't do that yet: press the reload button in `chrome://extensions` the first time. If you loaded the extension from another folder before, remove it there and load it from this one.

## Plugins

Plugins → Add plugin installs a plugin in Gopeed's format from a GitHub repository or a folder. It shows the sites the plugin may reach before installing, and asks when the plugin wants another one. See [docs/PLUGINS.md](docs/PLUGINS.md) for what is supported and how to write one.

## Link rules and MCP

Open Plugins → Discover in the lower left. Choose View permissions on the Sluice card, review the URLs and approve installation. Paste `https://github.com/WaziXuan/sluice/blob/master/README.md` into New download and apply the suggested raw file link. The original URL is still probed as usual. Only single new downloads receive suggestions.

Each JSON rule contains id, from and to. Both prefixes must be HTTPS URLs ending in /. Path segments accept ASCII letters, digits, periods, underscores and hyphens. Escapes and relative segments are unsupported. The longest enabled prefix wins. Applying sends the remaining path to the target, dropping queries, fragments, sign-in and referrer. Replacements require approval and preserve disabled status.

Copy the configuration from Plugins → MCP or Settings → MCP into a client supporting mcpServers. It starts sluicectl mcp locally on demand. Use trusted clients only. They can read and manage tasks, including deleting files. They can save only in the download folder and the folders in it.

## Command line

`sluicectl.exe` is in `%LOCALAPPDATA%\Programs\Sluice`. That folder isn't on the PATH, so use the full path. In PowerShell:

```powershell
$sluicectl = "$env:LOCALAPPDATA\Programs\Sluice\sluicectl.exe"
& $sluicectl add <link>      # add a download
& $sluicectl list            # show downloads
& $sluicectl --help          # all commands
```

It speaks Chinese on a Chinese Windows and English everywhere else; set `SLUICE_LANG` to `en` or `zh` to choose. `sluicectl mcp` runs as an MCP server over stdio.

## Build from source

Requires the Rust MSVC toolchain, 1.94 or newer.

```powershell
cargo build --release
powershell -ExecutionPolicy Bypass -File .\scripts\install.ps1
```

The design and its rules are in [docs/DESIGN.md](docs/DESIGN.md) (in Chinese).

## License

[MIT](LICENSE). Third-party components are listed in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).

Neat Download Manager is a product of its author and is not connected to this project. Sluice contains none of its code or artwork.
