"""Build only the Chrome Web Store draft. Keep the local development ID intact."""
import json
from pathlib import Path
from zipfile import ZipFile, ZIP_DEFLATED

ROOT = Path(__file__).resolve().parents[1]
EXT = ROOT / "extension"
FILES = """
_locales/en/messages.json _locales/zh_CN/messages.json
background.js host.js content/content.js
icons/icon16.png icons/icon32.png icons/icon48.png icons/icon128.png
lib/capture.js lib/entries.js lib/format.js lib/m3u8.js lib/sniff.js
popup/popup.css popup/popup.html popup/popup.js
sw/consent.js sw/requests.js sw/tabstate.js
welcome/welcome.css welcome/welcome.html welcome/welcome.js
""".split()
PERMISSIONS = {"downloads", "cookies", "webRequest", "nativeMessaging", "storage", "contextMenus"}


def verify(path):
    with ZipFile(path) as package:
        if package.testzip() or set(package.namelist()) != {"manifest.json", *FILES}:
            raise ValueError("Unexpected or corrupt package contents")
        manifest = json.loads(package.read("manifest.json"))
        if manifest["manifest_version"] != 3 or "key" in manifest or set(manifest["permissions"]) != PERMISSIONS:
            raise ValueError("Review the store manifest and permission justifications")
        for name in FILES:
            if package.read(name) != (EXT / name).read_bytes():
                raise ValueError(name)


def build():
    manifest = json.loads((EXT / "manifest.json").read_text(encoding="utf-8"))
    manifest.pop("key", None)
    if any(b"chrome.scripting" in (EXT / name).read_bytes() for name in FILES if name.endswith(".js")):
        raise ValueError("Review scripting usage before removing this permission")
    manifest["permissions"] = [p for p in manifest["permissions"] if p != "scripting"]
    output = ROOT / "target" / ("sluice-chrome-store-" + manifest["version"] + ".zip")
    output.parent.mkdir(exist_ok=True)
    with ZipFile(output, "w", ZIP_DEFLATED) as package:
        package.writestr("manifest.json", json.dumps(manifest, indent=2))
        for name in FILES:
            package.write(EXT / name, name)
    verify(output)
    print(output)


if __name__ == "__main__":
    build()
