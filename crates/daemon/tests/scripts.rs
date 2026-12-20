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
    assert!(
        text.contains("lbccoeajhedfilhindjbnkmnjecnhfhl"),
        "extension id from extension/README.md"
    );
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
