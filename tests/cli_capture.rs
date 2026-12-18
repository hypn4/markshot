//! `markshot capture` validates arguments and destinations before it needs a desktop.

use std::fs;
use std::path::Path;

use assert_cmd::Command;
use assert_cmd::cargo::cargo_bin_cmd;

/// Keeps output and per-user repeat state inside this test's directory.
fn capture(profile: &Path) -> Command {
    let mut cmd = cargo_bin_cmd!("markshot");
    cmd.arg("capture")
        .current_dir(profile)
        .env("HOME", profile)
        .env("LOCALAPPDATA", profile)
        .env("XDG_STATE_HOME", profile);
    #[cfg(target_os = "linux")]
    cmd.env(
        "DBUS_SESSION_BUS_ADDRESS",
        format!("unix:path={}/absent-bus", profile.display()),
    );
    cmd
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires MARKSHOT_LIVE_ESCAPE=1 and authorized live macOS display 1; press Escape before clicking"]
fn escape_cancels_before_first_click() {
    assert_eq!(std::env::var("MARKSHOT_LIVE_ESCAPE").as_deref(), Ok("1"));
    let profile = tempfile::tempdir().unwrap();
    capture(profile.path())
        .args(["--interactive", "--display", "1", "-o", "shot.png"])
        .timeout(std::time::Duration::from_secs(30))
        .assert()
        .code(1)
        .stdout("")
        .stderr("error: capture: cancelled\n");
    assert!(!profile.path().join("shot.png").exists());
    assert!(
        !profile
            .path()
            .join("Library/Application Support/markshot/capture.json")
            .exists()
    );
}

#[test]
fn collision_before_consent() {
    let profile = tempfile::tempdir().unwrap();
    let out = profile.path().join("shot.png");
    fs::write(&out, b"original").unwrap();
    // Repeat has no saved state and Linux has no bus. The same output error
    // must win in every mode, not just any failure from a later stage.
    for args in [
        "--interactive",
        "--interactive --display 1",
        "--region 0,0,1,1 --display 1",
        "--repeat",
        #[cfg(target_os = "linux")]
        "--region 0,0,1,1 --allow-prompt",
    ] {
        let output = capture(profile.path())
            .args(args.split_whitespace())
            .arg("-o")
            .arg(&out)
            .output()
            .expect("markshot runs");
        assert_eq!(output.status.code(), Some(1), "{args}: {output:?}");
        assert!(output.stdout.is_empty(), "{args}: {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.starts_with("error: capture: "), "{args}: {stderr}");
        assert!(stderr.contains("shot.png"), "{args}: {stderr}");
        assert!(stderr.contains("already exists"), "{args}: {stderr}");
        assert_eq!(fs::read(&out).unwrap(), b"original");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn unattended_never_starts_portal() {
    let profile = tempfile::tempdir().unwrap();
    let out = profile.path().join("shot.png");
    capture(profile.path())
        .args(["--region", "0,0,1,1", "-o"])
        .arg(&out)
        .assert()
        .code(1)
        .stdout("")
        .stderr("error: capture: Linux --region requires --allow-prompt\n");
    assert!(!out.exists());
}

#[test]
fn malformed_requests_print_usage() {
    let profile = tempfile::tempdir().unwrap();
    // Even a missed validation must stop at preflight, before desktop access.
    fs::write(profile.path().join("shot.png"), b"original").unwrap();
    for args in [
        "",
        "-o shot.png",
        "-o shot.png --display 1",
        "-o shot.png --region",
        "-o shot.png --region 0,1,2",
        "-o shot.png --region 0,0,1,1,2",
        "-o shot.png --region 0,0,1.5,1",
        "-o shot.png --region 0,-1,1,1",
        "-o shot.png --region 0,0,0,1",
        "-o shot.png --region 0,0,1,0",
        "-o shot.png --region 4294967296,0,1,1",
        "-o shot.png --region 4294967295,0,1,1",
        "-o shot.png --region 0,1,1,4294967295",
        "-o shot.png --interactive --display 0",
        "-o shot.png --interactive --display 4294967296",
        "-o shot.png --repeat --display 1",
        "-o shot.png --repeat --region 0,0,1,1",
        "-o shot.png --interactive --region 0,0,1,1",
        "-o shot.png --interactive --repeat",
        "-o shot.png --allow-prompt",
        "-o shot.png --allow-prompt --interactive",
        "-o shot.png --allow-prompt --repeat",
        "-o shot.png --allow-prompt --region 0,0,1,1 --display 1",
        #[cfg(not(target_os = "linux"))]
        "-o shot.png --allow-prompt --region 0,0,1,1",
    ] {
        let output = capture(profile.path())
            .args(args.split_whitespace())
            .output()
            .expect("markshot runs");
        assert_eq!(output.status.code(), Some(1), "{args}: {output:?}");
        assert!(output.stdout.is_empty(), "{args}: {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.starts_with("error: "), "{args}: {stderr}");
        assert!(stderr.contains("Usage:"), "{args}: {stderr}");
    }
}

#[test]
fn help_requires_a_mode_and_only_offers_prompt_on_linux() {
    let profile = tempfile::tempdir().unwrap();
    let output = capture(profile.path())
        .arg("--help")
        .output()
        .expect("markshot runs");
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let help = String::from_utf8_lossy(&output.stdout);
    let usage = help
        .lines()
        .find(|line| line.starts_with("Usage:"))
        .unwrap();
    for mode in ["--region <X,Y,W,H>", "--repeat", "--interactive"] {
        assert!(usage.contains(mode), "{help}");
    }
    assert_eq!(help.contains("--allow-prompt"), cfg!(target_os = "linux"));
}
