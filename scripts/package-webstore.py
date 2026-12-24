"""Build only the Chrome Web Store edition. Keep the local development ID intact."""
import json
from pathlib import Path
from zipfile import ZipFile, ZIP_DEFLATED

ROOT = Path(__file__).resolve().parents[1]
EXT = ROOT / "extension"
FILES = """
_locales/en/messages.json _locales/zh_CN/messages.json
background.js host.js content/media.js content/content.js content/feedback.js
icons/icon16.png icons/icon32.png icons/icon48.png icons/icon128.png
lib/capture.js lib/connection.js lib/cookies.js lib/diag.js lib/edition.js lib/entries.js lib/format.js lib/groups.js lib/m3u8.js lib/sites.js lib/sniff.js lib/tracks.js lib/youtube.js
popup/connection.js popup/diag.js popup/popup.css popup/popup.html popup/popup.js popup/recovery.js popup/sites.js popup/tasks.js
sw/consent.js sw/diag.js sw/feedback.js sw/recovery.js sw/requests.js sw/sites.js sw/tabstate.js sw/tasks.js
welcome/welcome.css welcome/welcome.html welcome/welcome.js
""".split()
# These have another text in this edition.
INSTEAD = {"lib/edition.js": "store/edition.js"}
PERMISSIONS = {"downloads", "downloads.ui", "cookies", "webRequest", "nativeMessaging", "storage", "contextMenus"}


def source(name):
    return EXT / INSTEAD.get(name, name)


def verify(path):
    with ZipFile(path) as package:
        if package.testzip() or set(package.namelist()) != {"manifest.json", *FILES}:
            raise ValueError("Unexpected or corrupt package contents")
        manifest = json.loads(package.read("manifest.json"))
        if manifest["manifest_version"] != 3 or "key" in manifest or set(manifest["permissions"]) != PERMISSIONS:
            raise ValueError("Review the store manifest and permission justifications")
        for name in FILES:
            if package.read(name) != source(name).read_bytes():
                raise ValueError(name)


def build():
    manifest = json.loads((EXT / "manifest.json").read_text(encoding="utf-8"))
    manifest.pop("key", None)
    output = ROOT / "target" / ("sluice-chrome-store-" + manifest["version"] + ".zip")
    output.parent.mkdir(exist_ok=True)
    with ZipFile(output, "w", ZIP_DEFLATED) as package:
        package.writestr("manifest.json", json.dumps(manifest, indent=2))
        for name in FILES:
            package.write(source(name), name)
    verify(output)
    print(output)


if __name__ == "__main__":
    build()
