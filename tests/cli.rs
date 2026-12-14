//! End-to-end tests.
//!
//! These run the real binary against a fake `rsync` and `ssh` placed first on
//! `PATH`. The fakes record their argv to a log file and exit successfully,
//! which lets the tests assert on exactly what would be transferred and run on
//! the remote without needing a build server.
//!
//! Unix only: the fakes are `/bin/sh` scripts, and what they stand in for is a
//! POSIX shell on the build host. The unit tests in `src/` still cover the
//! platform-independent logic on Windows.

#![cfg(unix)]

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::TempDir;

/// Set up a fake rsync/ssh pair and return the log file they append to.
struct Harness {
    _bin: TempDir,
    _project: TempDir,
    log: PathBuf,
}

impl Harness {
    fn new() -> Self {
        let bin = tempfile::tempdir().unwrap();
        let log = bin.path().join("commands.log");

        // Both fakes append one JSON-ish line per invocation. `cat` is a
        // dependency-free way to serialise concurrent appends on Linux.
        for (name, exit_code) in [("rsync", 0), ("ssh", 0)] {
            let script = format!(
                r#"#!/bin/sh
printf '%s' "{name}" >> "{log}"
for arg in "$@"; do
    printf ' %s' "$arg" >> "{log}"
done
printf '\n' >> "{log}"
case "$*" in
    *"test -d"*) exit 1 ;;
esac
exit {exit_code}
"#,
                log = log.display(),
            );
            let path = bin.path().join(name);
            std::fs::write(&path, script).unwrap();
            make_executable(&path);
        }

        let project = tempfile::tempdir().unwrap();
        write_crate(project.path());

        Harness {
            _bin: bin,
            _project: project,
            log,
        }
    }

    fn project_dir(&self) -> &Path {
        self._project.path()
    }

    /// Run cargo-remote-3000 with the fake transport on PATH.
    fn run(&self, args: &[&str]) -> std::process::Output {
        self.command(args)
            .output()
            .expect("failed to run cargo-remote-3000")
    }

    /// Stderr from a run with debug logging enabled.
    fn stderr(&self, args: &[&str]) -> String {
        let output = self
            .command(args)
            .env("RUST_LOG", "debug")
            .output()
            .expect("failed to run cargo-remote-3000");
        String::from_utf8_lossy(&output.stderr).into_owned()
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_cargo-remote-3000"));
        cmd.arg("remote-3000")
            .args(args)
            .current_dir(self.project_dir())
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    self._bin.path().display(),
                    std::env::var("PATH").unwrap_or_default()
                ),
            )
            // Keep a developer's real user config out of the test, whichever
            // platform's config lookup is in play.
            .env("XDG_CONFIG_HOME", self._bin.path())
            .env("HOME", self._bin.path())
            .env("APPDATA", self._bin.path());
        cmd
    }

    /// Every rsync/ssh invocation, one entry per line.
    fn commands(&self) -> Vec<String> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// The argument string of the first ssh invocation.
    fn ssh_command(&self) -> String {
        self.commands()
            .into_iter()
            .find(|line| line.starts_with("ssh "))
            .expect("expected an ssh invocation")
    }

    /// The argument string of the nth rsync invocation.
    fn rsync_command(&self, index: usize) -> String {
        self.commands()
            .into_iter()
            .filter(|line| line.starts_with("rsync "))
            .nth(index)
            .unwrap_or_else(|| panic!("expected at least {} rsync invocations", index + 1))
    }
}

fn make_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn write_crate(dir: &Path) {
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    std::fs::write(dir.join("src/lib.rs"), "pub fn demo() {}\n").unwrap();
}

/// The remote path an invocation refers to, with the `host:` prefix stripped.
fn remote_dir(invocation: &str) -> String {
    let path = invocation
        .split_whitespace()
        .find(|word| word.contains("/incoming/") || word.contains("/lanes/"))
        .unwrap_or_else(|| panic!("expected a remote path in {invocation}"));
    let path = path.rsplit(':').next().unwrap_or(path);
    path.trim_end_matches([';', '\'', '"']).to_string()
}

/// The directory the remote cargo invocation runs in.
///
/// A build script also touches remote paths for its lease and its mirror, so the
/// crate directory is the one after `cd`.
fn ssh_cd_dir(invocation: &str) -> String {
    let after_cd = invocation
        .split("cd ")
        .nth(1)
        .unwrap_or_else(|| panic!("expected a cd in {invocation}"));
    after_cd
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_string()
}

/// Same algorithm as `lane::project_hash`. An end-to-end test cannot call it.
fn project_hash(project_root: &Path) -> String {
    let mut hasher = DefaultHasher::new();
    project_root.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

fn install_fake_transport(bin: &Path) -> PathBuf {
    let log = bin.join("commands.log");
    for name in ["rsync", "ssh"] {
        let script = format!(
            r#"#!/bin/sh
printf '%s' "{name}" >> "{log}"
for arg in "$@"; do
    printf ' %s' "$arg" >> "{log}"
done
printf '\n' >> "{log}"
exit 0
"#,
            log = log.display(),
        );
        let path = bin.join(name);
        std::fs::write(&path, script).unwrap();
        make_executable(&path);
    }
    log
}

fn assert_success(output: &std::process::Output) {
    assert!(
        output.status.success(),
        "command failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn print_build_root_matches_the_build_path_and_does_not_contact_the_server() {
    let transport = tempfile::tempdir().unwrap();
    let log = install_fake_transport(transport.path());
    let parent = tempfile::tempdir().unwrap();
    let project = parent.path().join("my project");
    write_crate(&project);
    // Config names a different lane. `--lane default` must win, and the spaced
    // temp dir plus the tilde must be printed unchanged.
    std::fs::write(
        project.join(".cargo-remote.toml"),
        "[[remote]]\nhost = \"me@build\"\ntemp_dir = \"~/remote builds\"\nlane = \"other\"\n",
    )
    .unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_cargo-remote-3000"))
        .args(["remote-3000", "--lane", "default", "--print-build-root"])
        .current_dir(&project)
        .env(
            "PATH",
            format!(
                "{}:{}",
                transport.path().display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("XDG_CONFIG_HOME", transport.path())
        .env("HOME", transport.path())
        .env("APPDATA", transport.path())
        .env_remove("CARGO_REMOTE_3000_LANE")
        .output()
        .unwrap();
    assert_success(&output);
    assert!(!log.exists(), "print-build-root must not run ssh or rsync");

    // Cargo metadata canonicalizes the project root. Hash that path, not the
    // pre-canonical directory, or a symlink in the temp path would disagree
    // with the build.
    let canonical = project.canonicalize().unwrap();
    let expected = format!(
        "~/remote builds/lanes/default/{}\n",
        project_hash(&canonical)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(stdout, expected);
    assert!(
        output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn print_build_root_uses_the_config_lane_when_the_flag_is_absent() {
    let transport = tempfile::tempdir().unwrap();
    let log = install_fake_transport(transport.path());
    let project = tempfile::tempdir().unwrap();
    write_crate(project.path());
    std::fs::write(
        project.path().join(".cargo-remote.toml"),
        "[[remote]]\nhost = \"me@build\"\ntemp_dir = \"~/remote-builds\"\nlane = \"default\"\n",
    )
    .unwrap();

    let from_config = Command::new(env!("CARGO_BIN_EXE_cargo-remote-3000"))
        .args(["remote-3000", "--print-build-root"])
        .current_dir(project.path())
        .env(
            "PATH",
            format!(
                "{}:{}",
                transport.path().display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("XDG_CONFIG_HOME", transport.path())
        .env("HOME", transport.path())
        .env("APPDATA", transport.path())
        .env_remove("CARGO_REMOTE_3000_LANE")
        .output()
        .unwrap();
    assert_success(&from_config);

    let from_flag = Command::new(env!("CARGO_BIN_EXE_cargo-remote-3000"))
        .args(["remote-3000", "--lane", "default", "--print-build-root"])
        .current_dir(project.path())
        .env(
            "PATH",
            format!(
                "{}:{}",
                transport.path().display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("XDG_CONFIG_HOME", transport.path())
        .env("HOME", transport.path())
        .env("APPDATA", transport.path())
        .env_remove("CARGO_REMOTE_3000_LANE")
        .output()
        .unwrap();
    assert_success(&from_flag);
    assert_eq!(from_config.stdout, from_flag.stdout);
    let stdout = String::from_utf8(from_config.stdout).unwrap();
    let canonical = project.path().canonicalize().unwrap();
    assert_eq!(
        stdout,
        format!(
            "~/remote-builds/lanes/default/{}\n",
            project_hash(&canonical)
        )
    );
    assert!(!log.exists());
}

#[test]
fn print_build_root_explains_when_the_lane_is_not_explicit() {
    let transport = tempfile::tempdir().unwrap();
    let log = install_fake_transport(transport.path());
    let project = tempfile::tempdir().unwrap();
    write_crate(project.path());
    std::fs::write(
        project.path().join(".cargo-remote.toml"),
        "[[remote]]\nhost = \"me@build\"\n",
    )
    .unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_cargo-remote-3000"))
        .args(["remote-3000", "--print-build-root"])
        .current_dir(project.path())
        .env(
            "PATH",
            format!(
                "{}:{}",
                transport.path().display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("XDG_CONFIG_HOME", transport.path())
        .env("HOME", transport.path())
        .env("APPDATA", transport.path())
        .env_remove("CARGO_REMOTE_3000_LANE")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("default-2"), "{stderr}");
    assert!(stderr.contains("does not contact the server"), "{stderr}");
    assert!(!log.exists());
}

#[test]
fn print_build_root_rejects_an_invalid_lane_before_any_transfer() {
    let transport = tempfile::tempdir().unwrap();
    let log = install_fake_transport(transport.path());
    let project = tempfile::tempdir().unwrap();
    write_crate(project.path());

    let output = Command::new(env!("CARGO_BIN_EXE_cargo-remote-3000"))
        .args([
            "remote-3000",
            "-H",
            "me@build",
            "--lane",
            "bad lane",
            "--print-build-root",
        ])
        .current_dir(project.path())
        .env(
            "PATH",
            format!(
                "{}:{}",
                transport.path().display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("XDG_CONFIG_HOME", transport.path())
        .env("HOME", transport.path())
        .env("APPDATA", transport.path())
        .env_remove("CARGO_REMOTE_3000_LANE")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(!log.exists(), "an invalid lane must not start ssh or rsync");
}

#[test]
fn transfers_are_quiet_unless_verbose_is_requested() {
    let harness = Harness::new();
    assert_success(&harness.run(&["-H", "user@build-host", "-c", "build"]));
    for line in harness
        .commands()
        .iter()
        .filter(|line| line.starts_with("rsync "))
    {
        assert!(line.contains("--partial"), "{line}");
        assert!(!line.contains("--progress"), "{line}");
        assert!(!line.contains("-P"), "{line}");
    }
    let ssh = harness.ssh_command();
    assert!(ssh.contains("rsync -a --partial --delete"), "{ssh}");
    assert!(!ssh.contains("--progress"), "{ssh}");
    assert!(ssh.contains("\"$SHELL\" -ilc"), "{ssh}");

    let verbose = Harness::new();
    assert_success(&verbose.run(&["-H", "user@build-host", "-v", "-c", "build"]));
    assert!(verbose.rsync_command(0).contains("--progress"));
    assert!(verbose.rsync_command(1).contains("--progress"));
    assert!(verbose.ssh_command().contains("--progress"));
}

#[test]
fn no_shell_env_skips_the_login_path_probe() {
    let harness = Harness::new();
    assert_success(&harness.run(&["-H", "user@build-host", "--no-shell-env", "build"]));
    let ssh = harness.ssh_command();
    assert!(!ssh.contains("-ilc"), "{ssh}");
    assert!(
        ssh.contains("[ -f ~/.cargo/env ] && . ~/.cargo/env"),
        "{ssh}"
    );
}

#[test]
fn builds_with_a_host_on_the_command_line() {
    let harness = Harness::new();
    let output = harness.run(&["-H", "user@build-host", "build"]);
    assert_success(&output);

    let ssh = harness.ssh_command();
    assert!(ssh.contains(" cargo build"), "{ssh}");
    // Issue #26: the environment script is sourced with POSIX `.`, not `source`.
    assert!(
        ssh.contains("[ -f ~/.cargo/env ] && . ~/.cargo/env"),
        "{ssh}"
    );
}

#[test]
fn remote_flags_after_the_command_are_passed_through() {
    // Issue #19: no `--` separator required.
    let harness = Harness::new();
    assert_success(&harness.run(&[
        "-H",
        "user@build-host",
        "build",
        "--message-format",
        "human",
    ]));
    assert!(harness
        .ssh_command()
        .contains("cargo build --message-format human"));
}

#[test]
fn a_double_dash_separator_still_works() {
    let harness = Harness::new();
    assert_success(&harness.run(&["-H", "user@build-host", "build", "--", "--release"]));
    let ssh = harness.ssh_command();
    assert!(ssh.contains("cargo build --release"), "{ssh}");
    assert!(!ssh.contains("-- --release"), "{ssh}");
}

#[test]
fn the_ssh_port_and_identity_file_reach_both_transports() {
    // Issue #15 and #22.
    let harness = Harness::new();
    assert_success(&harness.run(&[
        "-H",
        "user@build-host",
        "-p",
        "2222",
        "-i",
        "/keys/build_ed25519",
        "build",
    ]));

    let ssh = harness.ssh_command();
    assert!(ssh.contains(" -p 2222 -i /keys/build_ed25519 "), "{ssh}");

    // rsync shells out to ssh, so it has to get the same options.
    let rsync = harness.rsync_command(0);
    assert!(
        rsync.contains("ssh -p 2222 -i /keys/build_ed25519"),
        "{rsync}"
    );
}

#[test]
fn sources_are_uploaded_with_the_expected_excludes() {
    let harness = Harness::new();
    assert_success(&harness.run(&["-H", "user@build-host", "-x", "assets/", "build"]));

    let rsync = harness.rsync_command(0);
    assert!(rsync.contains("--exclude target"), "{rsync}");
    // Hidden files are skipped unless asked for (issue #4 related).
    assert!(rsync.contains("--exclude .*"), "{rsync}");
    // Issue #4: user supplied exclude patterns are forwarded.
    assert!(rsync.contains("--exclude assets/"), "{rsync}");
    // The stage is empty, so unchanged files are hard-linked from a warm lane
    // on the build host instead of being sent again.
    assert!(rsync.contains("link-dest"), "{rsync}");
    assert!(rsync.contains("mkdir -p"), "{rsync}");
}

#[test]
fn gitignore_filters_the_upload_and_the_lane_mirror_but_not_copy_back() {
    let harness = Harness::new();
    std::fs::write(
        harness.project_dir().join(".gitignore"),
        "simulations/**/*\n",
    )
    .unwrap();
    assert_success(&harness.run(&["-H", "user@build-host", "-c", "build"]));

    let upload = harness.rsync_command(0);
    assert!(upload.contains("link-dest"), "{upload}");
    assert!(
        upload.contains("--filter") && upload.contains("simulations"),
        "{upload}"
    );
    let copy_back = harness.rsync_command(1);
    assert!(
        !copy_back.contains("simulations"),
        "copy-back is not a gitignore transfer: {copy_back}"
    );
    let ssh = harness.ssh_command();
    assert!(ssh.contains("--filter="), "{ssh}");
    assert!(ssh.contains("simulations"), "{ssh}");

    let off = Harness::new();
    std::fs::write(off.project_dir().join(".gitignore"), "simulations/**/*\n").unwrap();
    assert_success(&off.run(&["-H", "user@build-host", "--no-gitignore", "build"]));
    let upload = off.rsync_command(0);
    assert!(upload.contains("link-dest"), "{upload}");
    assert!(
        !upload.contains("--filter"),
        "--no-gitignore keeps the old transfer set: {upload}"
    );
    assert!(
        !off.ssh_command().contains("--filter="),
        "{}",
        off.ssh_command()
    );
}

#[test]
fn exclude_patterns_protect_the_lane_mirror_and_copy_back() {
    let harness = Harness::new();
    assert_success(&harness.run(&[
        "-H",
        "user@build-host",
        "-x",
        "coil_cache/",
        "-x",
        "my cache/",
        "-c",
        "build",
    ]));

    let upload = harness.rsync_command(0);
    assert!(upload.contains("--exclude coil_cache/"), "{upload}");
    assert!(upload.contains("--exclude my cache/"), "{upload}");

    let copy_back = harness.rsync_command(1);
    assert!(copy_back.contains("--exclude coil_cache/"), "{copy_back}");
    assert!(copy_back.contains("--exclude my cache/"), "{copy_back}");
    assert!(copy_back.contains("--exclude deps/"), "{copy_back}");

    let ssh = harness.ssh_command();
    assert!(ssh.contains("--exclude='coil_cache/'"), "{ssh}");
    assert!(ssh.contains("--exclude='my cache/'"), "{ssh}");
    assert!(
        ssh.contains("--exclude='target'"),
        "the built-in target exclude must stay on the mirror: {ssh}"
    );
}

#[test]
fn config_exclude_is_used_when_the_cli_does_not_replace_it() {
    let harness = Harness::new();
    std::fs::write(
        harness.project_dir().join(".cargo-remote.toml"),
        "[[remote]]\nhost = \"me@legacy\"\nexclude = [\"coil_cache/\"]\n",
    )
    .unwrap();

    assert_success(&harness.run(&["build"]));
    let upload = harness.rsync_command(0);
    assert!(upload.contains("--exclude coil_cache/"), "{upload}");
    let ssh = harness.ssh_command();
    assert!(ssh.contains("--exclude='coil_cache/'"), "{ssh}");
    assert!(ssh.contains("me@legacy"), "{ssh}");
}

#[test]
fn a_cli_exclude_replaces_the_config_list_everywhere() {
    let harness = Harness::new();
    std::fs::write(
        harness.project_dir().join(".cargo-remote-3000.toml"),
        "[[remote]]\nhost = \"me@host\"\nexclude = [\"from-config/\"]\n",
    )
    .unwrap();

    assert_success(&harness.run(&["-x", "from-cli/", "build"]));
    let upload = harness.rsync_command(0);
    assert!(upload.contains("--exclude from-cli/"), "{upload}");
    assert!(
        !upload.contains("from-config"),
        "CLI -x replaces the config list: {upload}"
    );
    let ssh = harness.ssh_command();
    assert!(ssh.contains("--exclude='from-cli/'"), "{ssh}");
    assert!(!ssh.contains("from-config"), "{ssh}");
}

#[test]
fn a_control_character_exclude_is_rejected_before_any_transfer() {
    let harness = Harness::new();
    let output = harness.run(&["-H", "user@build-host", "-x", "bad\npattern", "build"]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("control character"), "{stderr}");
    assert!(
        harness.commands().is_empty(),
        "a rejected pattern must not start rsync or ssh"
    );
}

#[test]
fn transfer_hidden_opts_in_to_dot_files() {
    let harness = Harness::new();
    assert_success(&harness.run(&["-H", "user@build-host", "--transfer-hidden", "build"]));
    let rsync = harness.rsync_command(0);
    assert!(!rsync.contains("--exclude .*"), "{rsync}");
}

#[test]
fn no_transfer_git_keeps_git_home_when_hidden_files_are_sent() {
    // Behaviour merged from PR #25.
    let harness = Harness::new();
    assert_success(&harness.run(&[
        "-H",
        "user@build-host",
        "--transfer-hidden",
        "--no-transfer-git",
        "build",
    ]));
    let rsync = harness.rsync_command(0);
    assert!(rsync.contains("--exclude .git"), "{rsync}");
    assert!(!rsync.contains("--exclude .*"), "{rsync}");
}

#[test]
fn copy_back_skips_the_intermediate_directories() {
    // Behaviour merged from PR #24.
    let harness = Harness::new();
    assert_success(&harness.run(&["-H", "user@build-host", "-c", "build"]));

    let rsync = harness.rsync_command(1);
    assert!(rsync.contains("--exclude deps/"), "{rsync}");
    assert!(rsync.contains("--exclude build/"), "{rsync}");
    assert!(rsync.contains("/target/"), "{rsync}");
}

#[test]
fn repeated_copy_back_normalizes_a_parent_path() {
    let harness = Harness::new();
    assert_success(&harness.run(&[
        "-H",
        "user@build-host",
        "--copy-back=cli_db/",
        "--copy-back=../simulations",
        "build",
    ]));

    let rsyncs: Vec<String> = harness
        .commands()
        .into_iter()
        .filter(|line| line.starts_with("rsync "))
        .collect();
    // Upload, each copy-back, then Cargo.lock.
    assert_eq!(rsyncs.len(), 4, "{rsyncs:#?}");

    let cli_db = rsyncs
        .iter()
        .find(|line| line.contains("cli_db"))
        .expect("cli_db copy-back");
    assert!(cli_db.contains("--delete"), "{cli_db}");
    assert!(cli_db.contains("/target/cli_db"), "{cli_db}");

    let simulations = rsyncs
        .iter()
        .find(|line| line.contains("simulations"))
        .expect("simulations copy-back");
    assert!(simulations.contains("--delete"), "{simulations}");
    assert!(
        !simulations.contains(".."),
        "rsync must see the resolved directory, not a `..` component: {simulations}"
    );
    for word in simulations.split_whitespace() {
        if word.contains("simulations") {
            assert!(
                !word.contains("/target"),
                "simulations is a sibling of target/, not inside it: {word}"
            );
            assert!(
                word.ends_with("/simulations") || word.ends_with("/simulations/"),
                "{word}"
            );
        }
    }
}

#[test]
fn copy_back_can_select_a_single_artifact() {
    let harness = Harness::new();
    assert_success(&harness.run(&[
        "-H",
        "user@build-host",
        "-c=release/demo",
        "build",
        "--release",
    ]));
    let rsync = harness.rsync_command(1);
    assert!(rsync.contains("/target/release/demo"), "{rsync}");
    // A single artifact is a file, so the source must not carry a trailing
    // slash: that asserts a directory and fails the transfer with ENOTDIR.
    let source = rsync
        .split_whitespace()
        .find(|w| w.contains("/target/release/demo"))
        .unwrap();
    assert!(!source.ends_with('/'), "{rsync}");
}

#[test]
fn no_copy_lock_suppresses_the_lock_file_transfer() {
    let harness = Harness::new();
    assert_success(&harness.run(&["-H", "user@build-host", "--no-copy-lock", "build"]));

    let commands = harness.commands();
    assert_eq!(
        commands
            .iter()
            .filter(|line| line.starts_with("rsync "))
            .count(),
        1,
        "expected only the upload, got: {commands:#?}"
    );
}

#[test]
fn the_lock_file_is_fetched_by_default() {
    let harness = Harness::new();
    assert_success(&harness.run(&["-H", "user@build-host", "build"]));

    let rsync = harness.rsync_command(1);
    assert!(rsync.contains("Cargo.lock"), "{rsync}");
    assert!(rsync.contains("--ignore-missing-args"), "{rsync}");
}

#[test]
fn the_toolchain_and_build_environment_are_applied_remotely() {
    let harness = Harness::new();
    assert_success(&harness.run(&[
        "-H",
        "user@build-host",
        "-d",
        "nightly",
        "-b",
        "RUST_BACKTRACE=full",
        "build",
    ]));

    let ssh = harness.ssh_command();
    // Selected for this build only. Writing the server's global default is what
    // used to let one build re-point every other build's compiler.
    assert!(ssh.contains("RUSTUP_TOOLCHAIN=nightly"), "{ssh}");
    assert!(!ssh.contains("rustup default"), "{ssh}");
    assert!(ssh.contains("RUST_BACKTRACE=full cargo build"), "{ssh}");
}

#[test]
fn multiple_env_scripts_are_sourced_in_order() {
    let harness = Harness::new();
    assert_success(&harness.run(&[
        "-H",
        "user@build-host",
        "-e",
        "/etc/profile",
        "-e",
        "~/.cargo/env",
        "build",
    ]));

    let ssh = harness.ssh_command();
    let profile = ssh.find("/etc/profile").expect("profile should be sourced");
    let cargo_env = ssh
        .find("~/.cargo/env")
        .expect("cargo env should be sourced");
    assert!(profile < cargo_env, "{ssh}");
}

#[test]
fn a_configured_remote_is_used_without_a_host_flag() {
    let harness = Harness::new();
    std::fs::write(
        harness.project_dir().join(".cargo-remote-3000.toml"),
        "[[remote]]\nname = \"rack\"\nhost = \"me@rack\"\nssh_port = 2200\n",
    )
    .unwrap();

    assert_success(&harness.run(&["-r", "rack", "build"]));
    assert!(harness.ssh_command().contains("me@rack"));
    assert!(harness.ssh_command().contains(" -p 2200 "));
}

#[test]
fn a_single_configured_remote_needs_no_name() {
    let harness = Harness::new();
    std::fs::write(
        harness.project_dir().join(".cargo-remote-3000.toml"),
        "[[remote]]\nhost = \"me@solo\"\n",
    )
    .unwrap();

    assert_success(&harness.run(&["build"]));
    assert!(harness.ssh_command().contains("me@solo"));
}

#[test]
fn the_legacy_config_file_name_still_works() {
    let harness = Harness::new();
    std::fs::write(
        harness.project_dir().join(".cargo-remote.toml"),
        "[[remote]]\nhost = \"me@legacy\"\n",
    )
    .unwrap();

    assert_success(&harness.run(&["build"]));
    assert!(harness.ssh_command().contains("me@legacy"));
}

#[test]
fn a_missing_remote_is_reported_with_guidance() {
    let harness = Harness::new();
    let output = harness.run(&["build"]);

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("no remote build server configured"),
        "{stderr}"
    );
    assert!(stderr.contains(".cargo-remote-3000.toml"), "{stderr}");
}

#[test]
fn an_unknown_remote_name_is_rejected() {
    let harness = Harness::new();
    std::fs::write(
        harness.project_dir().join(".cargo-remote-3000.toml"),
        "[[remote]]\nname = \"rack\"\nhost = \"me@rack\"\n",
    )
    .unwrap();

    let output = harness.run(&["-r", "nope", "build"]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("no remote named `nope`"), "{stderr}");
    assert!(stderr.contains("rack"), "{stderr}");
}

#[test]
fn shell_metacharacters_in_build_env_are_rejected() {
    // These values land in a remote shell script, so they must not be able to
    // smuggle in a command.
    let harness = Harness::new();
    let output = harness.run(&["-H", "user@build-host", "-b", "RUST_LOG=$(id)", "build"]);

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("unsupported value"), "{stderr}");
}

#[test]
fn the_remote_build_exit_code_is_propagated() {
    let bin = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    write_crate(project.path());

    // An ssh that fails the way a failing cargo build would.
    let log = bin.path().join("commands.log");
    let script = format!(
        r#"#!/bin/sh
printf 'ssh\n' >> "{log}"
exit 101
"#,
        log = log.display()
    );
    let ssh = bin.path().join("ssh");
    std::fs::write(&ssh, script).unwrap();
    make_executable(&ssh);
    let rsync = bin.path().join("rsync");
    std::fs::write(
        &rsync,
        format!(
            "#!/bin/sh\nprintf 'rsync\\n' >> \"{log}\"\nexit 0\n",
            log = log.display()
        ),
    )
    .unwrap();
    make_executable(&rsync);

    let output = Command::new(env!("CARGO_BIN_EXE_cargo-remote-3000"))
        .args(["remote-3000", "-H", "user@build-host", "build"])
        .current_dir(project.path())
        .env(
            "PATH",
            format!(
                "{}:{}",
                bin.path().display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("XDG_CONFIG_HOME", bin.path())
        .env("HOME", bin.path())
        .env("APPDATA", bin.path())
        .output()
        .unwrap();

    assert_eq!(
        output.status.code(),
        Some(101),
        "remote exit code should reach the caller"
    );
}

#[test]
fn the_configured_target_directory_is_honoured() {
    let harness = Harness::new();
    std::fs::create_dir_all(harness.project_dir().join(".cargo")).unwrap();
    std::fs::write(
        harness.project_dir().join(".cargo/config.toml"),
        "[build]\ntarget-dir = \"build/out\"\n",
    )
    .unwrap();

    assert_success(&harness.run(&["-H", "user@build-host", "-c", "build"]));
    // cargo puts target in build/out, so that is where artifacts must be
    // fetched from and written to (issue #14).
    let rsync = harness.rsync_command(1);
    assert!(remote_dir(&rsync).ends_with("/build/out/"), "{rsync}");
}

#[test]
fn a_workspace_build_targets_the_workspace_root_target_directory() {
    // Issue #14: `target/` lives at the workspace root, not beside the crate.
    let harness = Harness::new();
    let workspace = harness.project_dir().join("nested/workspace");
    std::fs::create_dir_all(workspace.join("crates/app/src")).unwrap();
    std::fs::write(
        workspace.join("Cargo.toml"),
        "[workspace]\nresolver = \"2\"\nmembers = [\"crates/app\"]\n",
    )
    .unwrap();
    std::fs::write(
        workspace.join("crates/app/Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    std::fs::write(workspace.join("crates/app/src/lib.rs"), "pub fn app() {}\n").unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_cargo-remote-3000"))
        .args([
            "remote-3000",
            "-H",
            "user@build-host",
            "--manifest-path",
            "nested/workspace/crates/app/Cargo.toml",
            "build",
        ])
        .current_dir(harness.project_dir())
        .env(
            "PATH",
            format!(
                "{}:{}",
                harness._bin.path().display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("XDG_CONFIG_HOME", harness._bin.path())
        .env("HOME", harness._bin.path())
        .env("APPDATA", harness._bin.path())
        .output()
        .unwrap();
    assert_success(&output);

    let commands = harness.commands();
    let ssh = commands.iter().find(|l| l.starts_with("ssh ")).unwrap();

    // Only the workspace root is uploaded, so the crate directory mirrors to
    // `<build dir>/crates/app` rather than keeping the local `nested/` prefix.
    // Only the workspace root is uploaded, so the crate directory mirrors to
    // `<build dir>/crates/app` rather than keeping the local `nested/` prefix.
    let dir = ssh_cd_dir(ssh);
    assert!(
        dir.ends_with("/crates/app"),
        "cargo should run in the crate dir, got {dir}"
    );

    let rsync = commands
        .iter()
        .filter(|l| l.starts_with("rsync "))
        .nth(1)
        .expect("a copy-back rsync");
    // The lock file comes from the workspace root, not the crate directory.
    let lock_source = remote_dir(rsync);
    assert!(lock_source.ends_with("/Cargo.lock"), "{rsync}");
}

#[test]
fn watch_mode_refuses_to_mix_with_copy_back() {
    let harness = Harness::new();
    let output = harness.run(&["-H", "user@build-host", "-c", "--watch", "build"]);

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--copy-back is not supported"), "{stderr}");
}

#[test]
fn a_working_directory_outside_the_workspace_is_rejected() {
    let harness = Harness::new();
    std::fs::create_dir_all(harness.project_dir().join("nested")).unwrap();
    let output = harness.run(&["-H", "user@build-host", "-w", "nested", "build"]);

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("must be an ancestor"), "{stderr}");
}

#[test]
fn verbose_logs_the_commands_it_runs() {
    let harness = Harness::new();
    let args = ["-H", "user@build-host", "-v", "build"];
    let stderr = harness.stderr(&args);

    assert!(stderr.contains("running:"), "{stderr}");
    assert!(stderr.contains("rsync"), "{stderr}");
}

#[test]
fn a_build_stages_outside_the_lane_and_takes_a_lease() {
    let harness = Harness::new();
    assert_success(&harness.run(&["-H", "user@build-host", "--no-copy-lock", "build"]));

    // Sources land in a per-run staging directory, never in the shared lane, so
    // two uploads cannot rewrite each other.
    let upload = harness.rsync_command(0);
    assert!(remote_dir(&upload).contains("/incoming/"), "{upload}");

    // The lane itself is mutated only under an exclusive lease.
    let ssh = harness.ssh_command();
    assert!(ssh.contains("exec 9>"), "{ssh}");
    assert!(ssh.contains("flock -n 9"), "{ssh}");
    assert!(ssh.contains(".lock.owner"), "{ssh}");

    // An automatically chosen lane is never waited for: contention means moving
    // to another lane, not queueing behind this one.
    assert!(!ssh.contains("flock -w"), "{ssh}");
}

#[test]
fn the_default_lane_is_used_without_any_flag() {
    let harness = Harness::new();
    assert_success(&harness.run(&["-H", "user@build-host", "build"]));
    assert!(
        ssh_cd_dir(&harness.ssh_command()).contains("/lanes/default/"),
        "{}",
        harness.ssh_command()
    );
}

#[test]
fn a_named_lane_gets_its_own_tree_and_waits_for_it() {
    let harness = Harness::new();
    assert_success(&harness.run(&["-H", "user@build-host", "-l", "alice", "build"]));

    let ssh = harness.ssh_command();
    assert!(ssh_cd_dir(&ssh).contains("/lanes/alice/"), "{ssh}");
    // A lane the caller named is a statement about which tree is wanted, so it
    // is waited for instead of silently relocating.
    assert!(ssh.contains("flock -w 3600 9"), "{ssh}");
}

#[test]
fn a_named_lane_can_fail_fast_instead_of_waiting() {
    let harness = Harness::new();
    assert_success(&harness.run(&[
        "-H",
        "user@build-host",
        "-l",
        "alice",
        "--lock-timeout",
        "0",
        "build",
    ]));

    let ssh = harness.ssh_command();
    assert!(!ssh.contains("flock -w"), "{ssh}");
    assert!(ssh.contains("exit 75"), "{ssh}");
}

#[test]
fn the_lane_can_come_from_the_environment() {
    let harness = Harness::new();
    let output = harness
        .command(&["-H", "user@build-host", "build"])
        .env("CARGO_REMOTE_3000_LANE", "agent7")
        .output()
        .unwrap();
    assert_success(&output);

    let ssh = harness.ssh_command();
    assert!(ssh_cd_dir(&ssh).contains("/lanes/agent7/"), "{ssh}");
    // A lane from the environment is still a named lane.
    assert!(ssh.contains("flock -w 3600 9"), "{ssh}");
}

#[test]
fn a_busy_lane_is_replaced_rather_than_waited_for() {
    // The core promise: a build that loses its lane moves to another one, with
    // no second upload and no wait.
    let bin = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    write_crate(project.path());

    let log = bin.path().join("commands.log");
    let counter = bin.path().join("count");
    let ssh = bin.path().join("ssh");
    std::fs::write(
        &ssh,
        format!(
            r#"#!/bin/sh
n=$(cat "{counter}" 2>/dev/null || echo 0)
n=$((n + 1))
printf '%s' "$n" > "{counter}"
printf 'ssh' >> "{log}"
for arg in "$@"; do printf ' %s' "$arg" >> "{log}"; done
printf '\n' >> "{log}"
case "$n" in
  1) exit 75 ;;
  2) printf 'LANE=default-2\n' ;;
  *) exit 0 ;;
esac
"#,
            counter = counter.display(),
            log = log.display(),
        ),
    )
    .unwrap();
    make_executable(&ssh);
    let rsync = bin.path().join("rsync");
    std::fs::write(
        &rsync,
        format!(
            "#!/bin/sh\nprintf 'rsync' >> \"{log}\"\nfor arg in \"$@\"; do printf ' %s' \"$arg\" >> \"{log}\"; done\nprintf '\\n' >> \"{log}\"\nexit 0\n",
            log = log.display()
        ),
    )
    .unwrap();
    make_executable(&rsync);

    let output = Command::new(env!("CARGO_BIN_EXE_cargo-remote-3000"))
        .args([
            "remote-3000",
            "-H",
            "user@build-host",
            "--no-copy-lock",
            "build",
        ])
        .current_dir(project.path())
        .env(
            "PATH",
            format!(
                "{}:{}",
                bin.path().display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("XDG_CONFIG_HOME", bin.path())
        .env("HOME", bin.path())
        .env("APPDATA", bin.path())
        .output()
        .unwrap();
    assert_success(&output);

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("moving to lane default-2"), "{stderr}");

    let commands: Vec<String> = std::fs::read_to_string(&log)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect();
    let ssh_calls: Vec<&String> = commands.iter().filter(|l| l.starts_with("ssh ")).collect();
    assert_eq!(ssh_calls.len(), 3, "{commands:#?}");
    // The retry runs in the new lane.
    assert!(
        ssh_calls[2].contains("/lanes/default-2/"),
        "{}",
        ssh_calls[2]
    );
    // The stage is lane independent, so the retry reuses the upload.
    let rsync_calls = commands.iter().filter(|l| l.starts_with("rsync ")).count();
    assert_eq!(rsync_calls, 1, "{commands:#?}");
}

#[test]
fn every_lane_being_busy_is_reported_with_knobs() {
    // The fake ssh always reports the lane busy, so allocation finds nothing.
    let bin = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    write_crate(project.path());

    let ssh = bin.path().join("ssh");
    std::fs::write(
        &ssh,
        "#!/bin/sh\ncase \"$*\" in *LANE=*) printf 'LANE=\\n' ;; *) exit 75 ;; esac\n",
    )
    .unwrap();
    make_executable(&ssh);
    let rsync = bin.path().join("rsync");
    std::fs::write(&rsync, "#!/bin/sh\nexit 0\n").unwrap();
    make_executable(&rsync);

    let output = Command::new(env!("CARGO_BIN_EXE_cargo-remote-3000"))
        .args([
            "remote-3000",
            "-H",
            "user@build-host",
            "--max-lanes",
            "2",
            "--no-copy-lock",
            "build",
        ])
        .current_dir(project.path())
        .env(
            "PATH",
            format!(
                "{}:{}",
                bin.path().display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("XDG_CONFIG_HOME", bin.path())
        .env("HOME", bin.path())
        .env("APPDATA", bin.path())
        .output()
        .unwrap();

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("lanes of this project are in use"),
        "{stderr}"
    );
    assert!(stderr.contains("--lane"), "{stderr}");
}

#[test]
fn copy_back_of_a_directory_uses_the_trailing_slash_form() {
    // The counterpart to the single-artifact case: a directory path must be
    // copied as its *contents*, so a repeated `-c=debug` cannot nest.
    let bin = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    write_crate(project.path());

    let log = bin.path().join("commands.log");
    let ssh = bin.path().join("ssh");
    std::fs::write(
        &ssh,
        format!(
            r#"#!/bin/sh
printf 'ssh' >> "{log}"
for arg in "$@"; do printf ' %s' "$arg" >> "{log}"; done
printf '\n' >> "{log}"
case "$*" in
    *"test -d"*) exit 0 ;;
esac
exit 0
"#,
            log = log.display()
        ),
    )
    .unwrap();
    make_executable(&ssh);
    let rsync = bin.path().join("rsync");
    std::fs::write(
        &rsync,
        format!(
            "#!/bin/sh\nprintf 'rsync' >> \"{log}\"\nfor arg in \"$@\"; do printf ' %s' \"$arg\" >> \"{log}\"; done\nprintf '\\n' >> \"{log}\"\nexit 0\n",
            log = log.display()
        ),
    )
    .unwrap();
    make_executable(&rsync);

    let output = Command::new(env!("CARGO_BIN_EXE_cargo-remote-3000"))
        .args(["remote-3000", "-H", "user@build-host", "-c=debug", "build"])
        .current_dir(project.path())
        .env(
            "PATH",
            format!(
                "{}:{}",
                bin.path().display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("XDG_CONFIG_HOME", bin.path())
        .env("HOME", bin.path())
        .env("APPDATA", bin.path())
        .output()
        .unwrap();
    assert_success(&output);

    let copy_back = std::fs::read_to_string(&log)
        .unwrap_or_default()
        .lines()
        .filter(|l| l.starts_with("rsync "))
        .nth(1)
        .expect("a copy-back rsync")
        .to_string();
    let source = copy_back
        .split_whitespace()
        .find(|w| w.contains("/target/debug/"))
        .expect("a remote source path");
    assert!(
        source.ends_with('/'),
        "a directory copy needs a trailing slash: {copy_back}"
    );
    assert!(
        copy_back.trim_end().ends_with("/debug/"),
        "the local destination must end with a slash too: {copy_back}"
    );
}
