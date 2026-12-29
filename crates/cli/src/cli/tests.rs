use std::ffi::OsString;
use std::path::PathBuf;

use sluice_core::{RequestSpec, Sound};

use crate::cli::parse::{
    AddOptions, Cli, ClientCommand, Parsed, is_download_url, parse_args, parse_limit,
};

fn parse(args: &[&str]) -> Result<Parsed, String> {
    parse_args(args.iter().map(OsString::from))
}

#[test]
fn parses_add_with_all_options() {
    let parsed = parse(&[
        "add",
        "https://example.test/a.bin?x=1",
        "-d",
        "C:/dl",
        "-n",
        "名字.bin",
        "-c",
        "8",
        "--wait",
        "--json",
    ])
    .unwrap();
    assert!(parsed.json);
    assert_eq!(
        parsed.cli,
        Cli::Client(ClientCommand::Add(AddOptions {
            url: "https://example.test/a.bin?x=1".into(),
            sound: None,
            dir: Some(PathBuf::from("C:/dl")),
            name: Some("名字.bin".into()),
            connections: Some(8),
            speed_limit: None,
            paused: false,
            wait: true,
        }))
    );
}

#[test]
fn parses_long_add_options_and_json_before_subcommand() {
    let parsed = parse(&[
        "--json",
        "add",
        "--dir",
        "D:/dl",
        "--name",
        "x.mp4",
        "--connections",
        "3",
        "http://example.test/x.mp4",
    ])
    .unwrap();
    assert!(parsed.json);
    match parsed.cli {
        Cli::Client(ClientCommand::Add(opts)) => {
            assert_eq!(opts.dir, Some(PathBuf::from("D:/dl")));
            assert_eq!(opts.name.as_deref(), Some("x.mp4"));
            assert_eq!(opts.connections, Some(3));
            assert!(!opts.wait);
            assert_eq!(opts.url, "http://example.test/x.mp4");
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn parses_simple_commands() {
    assert_eq!(
        parse(&["list"]).unwrap().cli,
        Cli::Client(ClientCommand::List)
    );
    assert_eq!(
        parse(&["show", "12"]).unwrap().cli,
        Cli::Client(ClientCommand::Show(12))
    );
    assert_eq!(
        parse(&["pause", "12"]).unwrap().cli,
        Cli::Client(ClientCommand::Pause(12))
    );
    assert_eq!(
        parse(&["resume", "12", "--json"]).unwrap().cli,
        Cli::Client(ClientCommand::Resume(12))
    );
    assert_eq!(
        parse(&["rm", "7"]).unwrap().cli,
        Cli::Client(ClientCommand::Remove {
            id: 7,
            delete_file: false
        })
    );
    assert_eq!(
        parse(&["rm", "--delete-file", "7"]).unwrap().cli,
        Cli::Client(ClientCommand::Remove {
            id: 7,
            delete_file: true
        })
    );
    assert_eq!(
        parse(&["limit", "off"]).unwrap().cli,
        Cli::Client(ClientCommand::Limit(0))
    );
    assert_eq!(
        parse(&["limit", "2M"]).unwrap().cli,
        Cli::Client(ClientCommand::Limit(2 * 1024 * 1024))
    );
    assert_eq!(
        parse(&["quit"]).unwrap().cli,
        Cli::Client(ClientCommand::Quit)
    );
    assert_eq!(parse(&["mcp"]).unwrap().cli, Cli::Mcp);
    assert_eq!(
        parse(&["pause", "all"]).unwrap().cli,
        Cli::Client(ClientCommand::PauseAll)
    );
    assert_eq!(
        parse(&["resume", "all"]).unwrap().cli,
        Cli::Client(ClientCommand::ResumeAll)
    );
    assert_eq!(
        parse(&["probe", "https://example.test/a"]).unwrap().cli,
        Cli::Client(ClientCommand::Probe("https://example.test/a".into()))
    );
    assert_eq!(
        parse(&["relink", "3", "https://example.test/a"])
            .unwrap()
            .cli,
        Cli::Client(ClientCommand::Relink {
            id: 3,
            url: "https://example.test/a".into()
        })
    );
}

#[test]
fn help_is_recognised_everywhere() {
    assert_eq!(parse(&["--help"]).unwrap().cli, Cli::Help);
    assert_eq!(parse(&["-h"]).unwrap().cli, Cli::Help);
    assert_eq!(parse(&["add", "--help"]).unwrap().cli, Cli::Help);
    assert_eq!(parse(&["list", "-h"]).unwrap().cli, Cli::Help);
    assert_eq!(parse(&["rm", "-h"]).unwrap().cli, Cli::Help);
    assert_eq!(parse(&["mcp", "--help"]).unwrap().cli, Cli::Help);
}

#[test]
fn rejects_bad_arguments() {
    let cases: &[&[&str]] = &[
        &[],
        &["frobnicate"],
        &["--bogus", "list"],
        &["list", "extra"],
        &["list", "--delete-file"],
        &["mcp", "x"],
        &["add"],
        &["add", "gopher://example.test/a"],
        &["add", "https://example.test/a", "--wait", "--paused"],
        &["tune"],
        &["tune", "3"],
        &["tune", "3", "-c", "0"],
        &["tune", "3", "--limit", "fast"],
        &["add", "example.test/a"],
        &["add", "http:///a"],
        &["add", "https://example.test/a b"],
        &["add", "https://example.test/a", "-c", "0"],
        &["add", "https://example.test/a", "-c", "33"],
        &["add", "https://example.test/a", "-c", "abc"],
        &["add", "https://example.test/a", "-n", ""],
        &["add", "https://example.test/a", "--audio"],
        &["add", "https://example.test/a", "--audio", "file:///c:/a"],
        &[
            "add",
            "https://example.test/a",
            "--audio-only",
            "--audio",
            "https://example.test/b",
        ],
        &["add", "https://example.test/a", "-d", ""],
        &["add", "https://example.test/a", "https://example.test/b"],
        &["add", "https://example.test/a", "--unknown"],
        &["show"],
        &["show", "abc"],
        &["show", "1", "2"],
        &["pause", "-1"],
        &["rm"],
        &["rm", "1", "--all"],
        &["limit"],
        &["limit", "fast"],
        &["limit", "1024x"],
        &["quit", "now"],
        &["show", "all"],
        &["pause", "all", "3"],
        &["probe"],
        &["probe", "file:///c:/a"],
        &["relink", "3"],
        &["relink", "https://example.test/a", "3"],
        &["relink", "3", "file:///c:/a"],
        &["settings"],
        &["settings", "export"],
        &["settings", "import"],
        &["settings", "reset", "a.json"],
        &["settings", "export", "a.json", "extra.json"],
        &["settings", "export", ""],
        &["settings", "import", "--bogus", "a.json"],
        &["extension", "install"],
        &["extension", "unpack", "extra"],
    ];
    for case in cases {
        assert!(parse(case).is_err(), "should reject {case:?}");
    }
}

#[test]
fn limit_suffixes() {
    assert_eq!(parse_limit("off").unwrap(), 0);
    assert_eq!(parse_limit("OFF").unwrap(), 0);
    assert_eq!(parse_limit("0").unwrap(), 0);
    assert_eq!(parse_limit("1024").unwrap(), 1024);
    assert_eq!(parse_limit("500k").unwrap(), 512_000);
    assert_eq!(parse_limit("10kb/s").unwrap(), 10_240);
    assert_eq!(parse_limit("2M").unwrap(), 2 * 1024 * 1024);
    assert_eq!(parse_limit("1.5M").unwrap(), 1_572_864);
    assert_eq!(parse_limit("1gb").unwrap(), 1024 * 1024 * 1024);
    for bad in ["", "abc", "-1", "1x", "M", "1..2M", "99999999999999999999G"] {
        assert!(parse_limit(bad).is_err(), "should reject {bad:?}");
    }
}

#[test]
fn http_url_validation() {
    assert!(is_download_url("https://example.test/a.bin?token=1"));
    assert!(is_download_url("HTTP://example.test"));
    assert!(is_download_url("http://127.0.0.1:8080/x"));
    assert!(is_download_url("ftp://example.test/a"));
    assert!(!is_download_url("gopher://example.test/a"));
    assert!(!is_download_url("https://"));
    assert!(!is_download_url("https:///path"));
    assert!(!is_download_url("https://example.test/a b"));
    assert!(!is_download_url("https://example.test/\n"));
    assert!(!is_download_url("example.test/a"));
}

#[test]
fn tune_and_add_take_a_limit_of_their_own() {
    let parse = |args: &[&str]| parse_args(args.iter().map(OsString::from)).unwrap().cli;
    assert_eq!(
        parse(&["tune", "3", "--limit", "500k", "-c", "8"]),
        Cli::Client(ClientCommand::Tune {
            id: 3,
            speed_limit: Some(500 * 1024),
            connections: Some(8),
        })
    );
    let Cli::Client(ClientCommand::Add(options)) =
        parse(&["add", "ftp://example.test/a", "-l", "off", "--paused"])
    else {
        panic!("not an add");
    };
    assert_eq!(options.speed_limit, Some(0));
    assert!(options.paused);

    let sound = |args: &[&str]| match parse(args) {
        Cli::Client(ClientCommand::Add(options)) => options.sound,
        _ => panic!("not an add"),
    };
    let video = "https://example.test/v";
    assert_eq!(sound(&["add", video, "--audio-only"]), Some(Sound::Only));
    assert_eq!(
        sound(&["add", video, "--audio", "https://example.test/a"]),
        Some(Sound::From(Box::new(RequestSpec::new(
            "https://example.test/a"
        ))))
    );
}

#[test]
fn parses_settings_export_and_import() {
    let exported = parse(&["settings", "export", "backup.json"]).unwrap();
    assert!(!exported.json);
    assert_eq!(
        exported.cli,
        Cli::Client(ClientCommand::SettingsExport(PathBuf::from("backup.json")))
    );

    let imported = parse(&["settings", "import", "backup.json", "--json"]).unwrap();
    assert!(imported.json);
    assert_eq!(
        imported.cli,
        Cli::Client(ClientCommand::SettingsImport(PathBuf::from("backup.json")))
    );

    assert_eq!(parse(&["settings", "--help"]).unwrap().cli, Cli::Help);
    assert_eq!(
        parse(&["extension"]).unwrap().cli,
        Cli::Client(ClientCommand::ExtensionStatus)
    );
    let unpack = parse(&["extension", "unpack", "--json"]).unwrap();
    assert!(unpack.json);
    assert_eq!(unpack.cli, Cli::Client(ClientCommand::ExtensionUnpack));
    assert_eq!(parse(&["extension", "--help"]).unwrap().cli, Cli::Help);
}
