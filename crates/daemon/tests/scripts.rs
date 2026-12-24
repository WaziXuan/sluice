//! Checks the install and uninstall scripts without running them: PowerShell's
//! own parser must accept both files, and the required entries must be there.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn scripts_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .join("scripts")
}

fn powershell() -> Option<PathBuf> {
    for name in ["pwsh.exe", "powershell.exe"] {
        let output = Command::new("where").arg(name).output().ok();
        if let Some(output) = output
            && output.status.success()
        {
            let text = String::from_utf8_lossy(&output.stdout);
            if let Some(line) = text.lines().map(str::trim).find(|l| !l.is_empty()) {
                return Some(PathBuf::from(line));
            }
        }
    }
    None
}

/// Parses both scripts with the PowerShell language parser (no execution).
#[test]
fn scripts_parse_without_errors() {
    let dir = scripts_dir();
    let install = dir.join("install.ps1");
    let uninstall = dir.join("uninstall.ps1");
    assert!(install.is_file(), "missing {}", install.display());
    assert!(uninstall.is_file(), "missing {}", uninstall.display());

    let Some(shell) = powershell() else {
        // No PowerShell on this machine: the content checks below still run.
        return;
    };
    let checker = dir.join("check-syntax.ps1");
    assert!(checker.is_file(), "missing {}", checker.display());
    let output = Command::new(shell)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ])
        .arg(&checker)
        .current_dir(&dir)
        .output()
        .expect("run the PowerShell syntax checker");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "PowerShell parse failed:\n{stdout}\n{stderr}"
    );
    assert!(stdout.contains("install.ps1 : parse ok"), "{stdout}");
    assert!(stdout.contains("uninstall.ps1 : parse ok"), "{stdout}");
}

#[test]
fn install_script_writes_the_documented_entries() {
    let text = fs::read_to_string(scripts_dir().join("install.ps1")).expect("read install.ps1");
    // The header tells the user to run it from a real terminal.
    assert!(
        text.contains("真正的终端"),
        "install.ps1 must say where to run it"
    );
    assert!(text.contains("SupportsShouldProcess"), "-WhatIf support");
    for id in sluice_core::EXTENSION_IDS {
        assert!(text.contains(id), "{id}");
    }
    assert!(text.contains("com.wazixuan.sluice"), "native host name");
    assert!(
        text.contains("NativeMessagingHosts"),
        "HKCU registration path"
    );
    assert!(
        text.contains("Programs\\Sluice"),
        "install folder under LOCALAPPDATA"
    );
    assert!(text.contains("-NoAutostart"), "optional autostart switch");
    assert!(
        text.contains("--background"),
        "autostart runs the daemon in the background"
    );
    assert!(
        !text.contains("HKLM:"),
        "must not touch machine-wide registry"
    );
}

#[test]
fn uninstall_script_keeps_data_unless_purge() {
    let text = fs::read_to_string(scripts_dir().join("uninstall.ps1")).expect("read uninstall.ps1");
    assert!(text.contains("真正的终端"));
    assert!(text.contains("SupportsShouldProcess"), "-WhatIf support");
    assert!(text.contains("com.wazixuan.sluice"));
    assert!(text.contains("NativeMessagingHosts"));
    assert!(text.contains("[switch]$Purge"));
    assert!(text.contains("--background") || text.contains("RunValueName"));
    assert!(
        !text.contains("HKLM:"),
        "must not touch machine-wide registry"
    );
    // Data is removed only inside the `if ($Purge)` branch.
    let purge_at = text.find("if ($Purge)").expect("purge branch");
    let data_delete = text
        .find("Remove-Item -LiteralPath $DataDir")
        .expect("data delete");
    assert!(
        data_delete > purge_at,
        "data dir must only be deleted under -Purge"
    );
}

/// Windows PowerShell 5.1, which every PC has, reads a script without a byte order mark
/// in the local code page and turns its Chinese into garbage.
#[test]
fn scripts_carry_a_byte_order_mark() {
    for name in ["install.ps1", "uninstall.ps1"] {
        let text = fs::read(scripts_dir().join(name)).expect("read");
        assert!(text.starts_with(b"\xEF\xBB\xBF"), "{name}");
    }
}

/// The updater only touches a folder with this file and these programs.
#[test]
fn the_scripts_and_the_updater_agree_on_names() {
    let swap = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/swap.rs");
    let swap = fs::read_to_string(swap).expect("swap.rs");
    let read = |name: &str| fs::read_to_string(scripts_dir().join(name)).expect("read");
    let (install, uninstall) = (read("install.ps1"), read("uninstall.ps1"));
    for name in [
        "sluice.exe",
        "sluice-window.exe",
        "sluicectl.exe",
        "sluice-host.exe",
    ] {
        for text in [&swap, &install, &uninstall] {
            assert!(text.contains(name), "{name}");
        }
    }
    assert!(swap.contains("com.wazixuan.sluice.json"));
    assert!(install.contains("$HostName = 'com.wazixuan.sluice'"));
    for text in [&swap, &install, &uninstall] {
        assert!(text.contains("update.json") && text.contains(".old-"));
    }
}

/// Runs a script on a folder of its own. `-TestRoot` also leads it to a registry key that
/// does not exist, so there is nothing for it to find or change there.
fn run_script(name: &str, root: &Path, args: &[&str]) -> (bool, String) {
    let shell = Path::new(&std::env::var_os("SystemRoot").expect("SystemRoot"))
        .join("System32/WindowsPowerShell/v1.0/powershell.exe");
    let output = Command::new(shell)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ])
        .arg(scripts_dir().join(name))
        .arg("-TestRoot")
        .arg(root)
        .args(args)
        .env("SLUICE_LANG", "en")
        .env("TEMP", root)
        .env("TMP", root)
        // The one of PowerShell 7 does not suit Windows PowerShell.
        .env_remove("PSModulePath")
        .output()
        .expect("run the script");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    (output.status.success(), text)
}

/// An installed copy whose window is `fake-window`; the other programs are plain files.
fn installed(root: &Path) -> PathBuf {
    let folder = root.join("Programs").join("Sluice");
    fs::create_dir_all(folder.join("extension")).unwrap();
    fs::create_dir_all(root.join("Sluice")).unwrap();
    fs::write(folder.join("extension/manifest.json"), "{}").unwrap();
    for name in [
        "sluice.exe",
        "sluice.old-123.exe",
        "sluicectl.exe",
        "sluice-host.exe",
        "com.wazixuan.sluice.json",
        "uninstall.ps1",
    ] {
        fs::write(folder.join(name), "x").unwrap();
    }
    fs::copy(
        env!("CARGO_BIN_EXE_fake-window"),
        folder.join("sluice-window.exe"),
    )
    .unwrap();
    folder
}

#[test]
fn uninstalling_ends_its_own_programs_and_goes_on_past_a_locked_file() {
    use std::os::windows::fs::OpenOptionsExt;

    let root = tempfile::tempdir().unwrap();
    let folder = installed(root.path());
    let start = |path: PathBuf| {
        Command::new(path)
            .env("SLUICE_FAKE_WINDOW_LOG", root.path().join("log"))
            .env("SLUICE_FAKE_WINDOW_STAY_MS", "60000")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap()
    };
    let mut window = start(folder.join("sluice-window.exe"));
    // The same program somewhere else is nobody's business.
    let other = root.path().join("sluice-window.exe");
    fs::copy(folder.join("sluice-window.exe"), &other).unwrap();
    let mut other = start(other);
    // Another program reads this one and does not share it.
    let locked = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(folder.join("sluice-host.exe"))
        .unwrap();

    let (ok, said) = run_script("uninstall.ps1", root.path(), &[]);
    let left_running = other.try_wait().unwrap().is_none();
    let _ = other.kill();
    let _ = other.wait();
    let ended = window.try_wait().unwrap().is_some();
    let _ = window.kill();
    let _ = window.wait();
    assert!(ended && left_running, "{said}");
    assert!(!ok, "{said}");
    assert!(said.contains("sluice-host.exe"), "{said}");
    let mut left: Vec<String> = fs::read_dir(&folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    left.sort();
    // What is needed to try again stays.
    assert_eq!(left, ["sluice-host.exe", "uninstall.ps1"], "{said}");

    drop(locked);
    let (ok, said) = run_script("uninstall.ps1", root.path(), &[]);
    assert!(ok, "{said}");
    assert!(!folder.exists(), "{said}");
    assert!(root.path().join("Sluice").exists(), "the data stays");
}

/// The entry in Installed apps is the only way back for a user, so it goes last.
#[test]
fn the_entry_in_installed_apps_is_removed_last() {
    let text = fs::read_to_string(scripts_dir().join("uninstall.ps1")).expect("read");
    let entry = text
        .find("Remove-Item -LiteralPath $UninstallKey")
        .expect("entry");
    for earlier in ["Remove-Program $path", "$DataDir -Recurse", "$kept.Count"] {
        assert!(text.rfind(earlier).expect(earlier) < entry, "{earlier}");
    }
}

#[test]
fn installing_again_keeps_the_choice_about_starting_with_windows() {
    let programs = tempfile::tempdir().unwrap();
    for name in [
        "sluice.exe",
        "sluice-window.exe",
        "sluicectl.exe",
        "sluice-host.exe",
    ] {
        fs::write(programs.path().join(name), "x").unwrap();
    }
    let build = programs.path().to_str().unwrap();
    let says = |root: &Path, more: &[&str]| {
        let args = [&["-WhatIf", "-NoStart", "-BuildDir", build], more].concat();
        let (ok, said) = run_script("install.ps1", root, &args);
        assert!(ok, "{said}");
        assert!(said.contains("Put the browser extension there"), "{said}");
        said.contains("Start Sluice at sign-in")
    };
    let new = tempfile::tempdir().unwrap();
    assert!(says(new.path(), &[]));
    assert!(!says(new.path(), &["-NoAutostart"]));
    assert!(!new.path().join("Programs").exists(), "a trial run");

    // Installed, and not set to start.
    let root = tempfile::tempdir().unwrap();
    installed(root.path());
    assert!(!says(root.path(), &[]));
    assert!(says(root.path(), &["-Autostart"]));
}

#[test]
fn install_cmd_runs_the_script_beside_it_or_says_what_is_missing() {
    let text = fs::read(scripts_dir().join("Install.cmd")).expect("read");
    assert!(text.is_ascii(), "cmd reads it in the local code page");
    // A space and an ampersand in the path must not matter.
    let root = tempfile::tempdir().unwrap();
    let release = root.path().join("new & old");
    fs::create_dir_all(release.join("extension")).unwrap();
    fs::write(release.join("Install.cmd"), text).unwrap();
    let run = |lang: &str| {
        let output = Command::new(release.join("Install.cmd"))
            .args(["-WhatIf", "-NoStart", "-TestRoot"])
            .arg(root.path())
            .env("SLUICE_LANG", lang)
            .stdin(std::process::Stdio::null())
            .output()
            .expect("run Install.cmd");
        let said = String::from_utf8_lossy(&output.stdout).into_owned();
        (output.status.code(), said)
    };
    let (code, said) = run("en");
    assert_eq!(code, Some(1), "{said}");
    assert!(said.contains("Extract the whole zip first"), "{said}");
    assert!(!run("zh").1.contains("Extract"));

    for name in [
        "sluice.exe",
        "sluice-window.exe",
        "sluicectl.exe",
        "sluice-host.exe",
        "extension/manifest.json",
    ] {
        fs::write(release.join(name), "x").unwrap();
    }
    for name in ["install.ps1", "uninstall.ps1"] {
        fs::copy(scripts_dir().join(name), release.join(name)).unwrap();
    }
    let (code, said) = run("en");
    assert_eq!(code, Some(0), "{said}");
    assert!(said.contains("trial run"), "{said}");
    assert!(!root.path().join("Programs").exists());
}
