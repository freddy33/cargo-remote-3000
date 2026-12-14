//! Command line interface definition.
//!
//! The binary is a Cargo subcommand, so it is invoked as `cargo remote-3000 ...`.
//! The single `Remote` subcommand holds every option; remote Cargo arguments are
//! collected verbatim into a trailing vector.

use std::path::PathBuf;

use clap::{ArgAction, Args, Parser, Subcommand};

/// Cargo subcommand to build Rust projects on a remote build server over SSH.
#[derive(Debug, Parser)]
#[command(
    name = "cargo-remote-3000",
    // Cargo invokes this binary as `cargo <subcommand>`.
    bin_name = "cargo",
    version,
    about,
    // So that `cargo remote-3000 --version` works, not just `cargo-remote-3000 --version`.
    propagate_version = true,
    long_about = "Transfers a Rust project to a remote build server over SSH, runs cargo there,\n\
                  and optionally copies the resulting artifacts back.\n\n\
                  Configure the remote in `.cargo-remote-3000.toml` (see the README) or pass the\n\
                  connection details directly with --host and friends."
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Transfer the project, run cargo on the remote, and copy artifacts back
    #[command(
        name = "remote-3000",
        // Without this, clap would render the propagated version as
        // `cargo-remote-3000-remote-3000`.
        display_name = "cargo-remote-3000",
        // `cargo remote` keeps working for anyone who used the original tool.
        visible_alias = "remote",
        after_help = "EXAMPLES:\n  \
            cargo remote-3000 build\n  \
            cargo remote-3000 -c build --release\n  \
            cargo remote-3000 -r workstation build --message-format human\n  \
            cargo remote-3000 -H user@build-host -p 2222 check\n  \
            cargo remote-3000 -c=release/my-app build --release\n  \
            cargo remote-3000 --copy-back=cli_db/ --copy-back=../simulations build\n  \
            cargo remote-3000 -w .. build   # path dependencies outside the workspace\n  \
            cargo remote-3000 --watch build\n\n\
            Anything after the cargo command is passed to the remote cargo, so a\n\
            `--` separator is not needed."
    )]
    Remote(Remote),
}

/// Options describing how to reach and use a remote build server.
#[derive(Debug, Args, Clone, Default)]
pub struct RemoteOpts {
    /// Name of the remote defined in the config file
    #[arg(short = 'r', long, value_name = "NAME")]
    pub name: Option<String>,

    /// Remote ssh build server as `user@host`, or the name of an ssh config entry
    #[arg(short = 'H', long, value_name = "HOST")]
    pub host: Option<String>,

    /// Port used to talk to the build server over ssh
    #[arg(short = 'p', long, value_name = "PORT")]
    pub ssh_port: Option<u16>,

    /// Identity file passed to `ssh -i`
    #[arg(short = 'i', long, value_name = "FILE")]
    pub identity_file: Option<PathBuf>,

    /// Extra option forwarded verbatim to `ssh`, e.g. `--ssh-option ProxyJump=bastion`
    #[arg(long, value_name = "OPTION")]
    pub ssh_option: Vec<String>,

    /// Directory on the remote host that holds the per-project build directories
    #[arg(short = 't', long, value_name = "DIR")]
    pub temp_dir: Option<String>,

    /// Script sourced before the remote build, e.g. `~/.cargo/env`. Repeatable.
    ///
    /// Replaces the config `env` list. These files are sourced after the remote
    /// user's login shell `PATH` has been imported. They do not replace that
    /// import; `--no-shell-env` does.
    #[arg(short, long, value_name = "SCRIPT")]
    pub env: Vec<String>,

    /// Do not import PATH from the remote user's login shell
    ///
    /// By default the build asks `$SHELL -ilc` for `PATH` (the same startup an
    /// interactive login would use) and then sources `env`. This flag keeps only
    /// the `env` scripts, which default to `~/.cargo/env`.
    #[arg(long, action = ArgAction::SetTrue)]
    pub no_shell_env: bool,

    /// Upload gitignored files, and let the lane mirror delete them.
    ///
    /// By default `.gitignore` and `.git/info/exclude` are rsync filters on the
    /// upload and on the copy from the staging directory onto the lane. Ignored
    /// files are not transferred, and `--delete` leaves them on the lane, so a
    /// remote-only build output is not wiped and not sent again. Files that git
    /// is tracking are still transferred. Copy-back is unchanged. Set
    /// `gitignore = false` on the remote to make this the default.
    #[arg(long, action = ArgAction::SetTrue)]
    pub no_gitignore: bool,

    /// rsync exclude pattern for the upload, the lane mirror, and copy-back.
    ///
    /// Repeatable. A matched path is not transferred, and `--delete` leaves it
    /// in place on the destination. With no `-x`, the config file's `exclude`
    /// list is used; passing `-x` replaces that list. `coil_cache/` matches a
    /// directory of that name anywhere, including a project-root cache and
    /// `target/coil_cache`.
    #[arg(short = 'x', long, value_name = "PATTERN")]
    pub exclude: Vec<String>,

    /// Independent build lane on the build server
    ///
    /// Each lane has its own source tree and its own `target/`, so builds in
    /// different lanes never disturb each other and run in parallel. Two
    /// invocations in the same lane are serialised instead of corrupting each
    /// other. Defaults to `$CARGO_REMOTE_3000_LANE`, or to the shared default
    /// lane when that is unset.
    #[arg(short = 'l', long, value_name = "NAME")]
    pub lane: Option<String>,

    /// Rustup toolchain used on the remote host, e.g. stable, beta or nightly
    ///
    /// Selected per invocation with `RUSTUP_TOOLCHAIN`. The remote host's
    /// global default is never changed, so one build can no longer re-point the
    /// compiler under another. When neither this flag nor a `toolchain` config
    /// key is set, the build server's own default (or the project's
    /// `rust-toolchain.toml`) applies.
    #[arg(
        short = 'd',
        long = "rustup-default",
        visible_alias = "toolchain",
        value_name = "TOOLCHAIN"
    )]
    pub toolchain: Option<String>,

    /// How many lanes one project may fan out to before a build has to wait
    ///
    /// A build with no lane of its own takes `default`, then `default-2`, and so
    /// on, so concurrent builds never queue for a tree. Only when every lane is
    /// in use does a build wait — or fail with `--lock-timeout 0`.
    #[arg(long, value_name = "N")]
    pub max_lanes: Option<usize>,

    /// Seconds to wait for a lane that is already leased
    ///
    /// Only reached when a lane was named explicitly, or when every automatic
    /// lane is in use. 0 fails immediately instead of queueing, which is what a
    /// CI job that should never wait wants.
    #[arg(long, value_name = "SECS")]
    pub lock_timeout: Option<u64>,
}

#[derive(Debug, Args)]
pub struct Remote {
    #[command(flatten)]
    pub remote: RemoteOpts,

    /// Remote environment variables, e.g. `RUST_BACKTRACE=1 CC=clang`
    #[arg(
        short,
        long,
        value_name = "VARS",
        default_value = "RUST_BACKTRACE=1",
        allow_hyphen_values = true
    )]
    pub build_env: Vec<String>,

    /// Copy the remote target directory back, or paths within it. Repeatable.
    ///
    /// `-c` copies everything. Each value is attached with `=`, as in
    /// `-c=release/my-binary` or `--copy-back=cli_db/`, so a following cargo
    /// command name is never mistaken for the path. A path is relative to the
    /// remote `target/` directory; `../simulations` copies the lane's
    /// `simulations/` directory and must stay inside the build lane.
    #[arg(
        short,
        long,
        value_name = "PATH",
        action = ArgAction::Append,
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = ""
    )]
    pub copy_back: Vec<String>,

    /// Do not copy Cargo.lock back to the local machine
    #[arg(long, action = ArgAction::SetTrue)]
    pub no_copy_lock: bool,

    /// Path to the Cargo.toml to build
    #[arg(long, value_name = "PATH", default_value = "Cargo.toml")]
    pub manifest_path: PathBuf,

    /// Local directory to transfer. Must be an ancestor of the workspace root.
    /// Use this when path dependencies or submodules live outside the workspace.
    #[arg(short, long, value_name = "DIR")]
    pub working_directory: Option<PathBuf>,

    /// Transfer hidden files and directories, including `.git`
    #[arg(long, action = ArgAction::SetTrue)]
    pub transfer_hidden: bool,

    /// Transfer `.git` even when hidden files are skipped
    #[arg(long = "no-transfer-git", action = ArgAction::SetTrue)]
    pub no_transfer_git: bool,

    /// Re-run the remote build whenever a watched source file changes
    #[arg(short = 'W', long, action = ArgAction::SetTrue)]
    pub watch: bool,

    /// Show rsync progress and log every rsync and ssh invocation
    #[arg(short, long, action = ArgAction::Count)]
    pub verbose: u8,

    /// Print the persistent lane directory and exit
    ///
    /// Local only: no ssh, rsync, or remote cargo. Uses the same project path,
    /// `temp_dir`, and lane as a build. An explicit lane is required (`--lane`,
    /// `$CARGO_REMOTE_3000_LANE`, or `lane` in the config). Without one, a build
    /// may move from `default` to `default-2` when the server lane is busy, and
    /// this command cannot know which. A leading `~` in `temp_dir` is left for
    /// the remote shell.
    #[arg(long, action = ArgAction::SetTrue)]
    pub print_build_root: bool,

    /// The cargo subcommand executed on the remote host, e.g. `build` or `test`.
    /// Not used with `--print-build-root`.
    #[arg(value_name = "COMMAND", required_unless_present = "print_build_root")]
    pub command: Option<String>,

    /// Arguments appended to the remote cargo invocation. Everything after the
    /// cargo command is passed through, so `--` is not required.
    #[arg(
        value_name = "ARGS",
        allow_hyphen_values = true,
        trailing_var_arg = true
    )]
    pub args: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    fn parse(args: &[&str]) -> Remote {
        let cli = Cli::try_parse_from(args).expect("args should parse");
        let Command::Remote(remote) = cli.command;
        remote
    }

    #[test]
    fn verify_command() {
        Cli::command().debug_assert();
    }

    #[test]
    fn cargo_subcommand_name_is_used() {
        let cli = Cli::try_parse_from(["cargo", "remote-3000", "build"]).unwrap();
        assert!(matches!(cli.command, Command::Remote(_)));
    }

    #[test]
    fn the_old_subcommand_name_still_works() {
        // Anyone who used the original tool typed `cargo remote`.
        let cli = Cli::try_parse_from(["cargo", "remote", "build"]).unwrap();
        assert!(matches!(cli.command, Command::Remote(_)));
    }

    #[test]
    fn version_works_on_the_subcommand_too() {
        let mut cmd = Cli::command();
        cmd.build();
        let err = cmd
            .try_get_matches_from(["cargo", "remote-3000", "--version"])
            .unwrap_err();
        assert_eq!(err.kind(), clap::error::ErrorKind::DisplayVersion);
        assert_eq!(
            err.to_string().trim(),
            format!("cargo-remote-3000 {}", env!("CARGO_PKG_VERSION"))
        );
    }

    #[test]
    fn bare_build_works() {
        let remote = parse(&["cargo", "remote-3000", "build"]);
        assert_eq!(remote.command.as_deref(), Some("build"));
        assert!(remote.args.is_empty());
    }

    #[test]
    fn remote_flags_do_not_need_a_double_dash_separator() {
        // Issue #19: this used to require `cargo remote -- build --message-format human`.
        let remote = parse(&[
            "cargo",
            "remote-3000",
            "build",
            "--message-format",
            "human",
            "--release",
        ]);
        assert_eq!(remote.command.as_deref(), Some("build"));
        assert_eq!(remote.args, ["--message-format", "human", "--release"]);
    }

    #[test]
    fn remote_flags_after_a_double_dash_still_work() {
        let remote = parse(&["cargo", "remote-3000", "build", "--", "--release"]);
        assert_eq!(remote.args, ["--release"]);
    }

    #[test]
    fn double_dash_is_not_duplicated_into_args() {
        let remote = parse(&["cargo", "remote-3000", "test", "--", "--release"]);
        assert_eq!(remote.command.as_deref(), Some("test"));
        assert_eq!(remote.args, ["--release"]);
    }

    #[test]
    fn options_before_the_command_are_still_local() {
        let remote = parse(&[
            "cargo",
            "remote-3000",
            "-H",
            "user@host",
            "-p",
            "2222",
            "-c",
            "--no-transfer-git",
            "build",
            "--release",
        ]);
        assert_eq!(remote.remote.host.as_deref(), Some("user@host"));
        assert_eq!(remote.remote.ssh_port, Some(2222));
        assert_eq!(remote.copy_back, vec![String::new()]);
        assert!(remote.no_transfer_git);
        assert_eq!(remote.command.as_deref(), Some("build"));
        assert_eq!(remote.args, ["--release"]);
    }

    #[test]
    fn remote_name_and_identity_file_parse() {
        let remote = parse(&[
            "cargo",
            "remote-3000",
            "-r",
            "workstation",
            "-i",
            "/home/me/.ssh/id_ed25519_build",
            "build",
        ]);
        assert_eq!(remote.remote.name.as_deref(), Some("workstation"));
        assert_eq!(
            remote.remote.identity_file.as_deref(),
            Some(std::path::Path::new("/home/me/.ssh/id_ed25519_build"))
        );
    }

    #[test]
    fn copy_back_accepts_an_optional_path() {
        let without = parse(&["cargo", "remote-3000", "-c", "build"]);
        assert_eq!(without.copy_back, vec![String::new()]);

        let with = parse(&["cargo", "remote-3000", "-c=release/app", "build"]);
        assert_eq!(with.copy_back, vec!["release/app".to_string()]);

        // A bare long flag is the whole target directory, same as `-c`.
        let bare = parse(&["cargo", "remote-3000", "--copy-back", "build"]);
        assert_eq!(bare.copy_back, vec![String::new()]);
    }

    #[test]
    fn copy_back_repeats() {
        let remote = parse(&[
            "cargo",
            "remote-3000",
            "--copy-back=cli_db/",
            "--copy-back=../simulations",
            "build",
        ]);
        assert_eq!(
            remote.copy_back,
            vec!["cli_db/".to_string(), "../simulations".to_string()]
        );
    }

    #[test]
    fn build_env_is_collected_per_occurrence() {
        let remote = parse(&[
            "cargo",
            "remote-3000",
            "-b",
            "RUST_BACKTRACE=full",
            "-b",
            "CC=clang",
            "build",
        ]);
        assert_eq!(remote.build_env, ["RUST_BACKTRACE=full", "CC=clang"]);
    }

    #[test]
    fn working_directory_parses() {
        let remote = parse(&["cargo", "remote-3000", "-w", "..", "build"]);
        assert_eq!(
            remote.working_directory.as_deref(),
            Some(std::path::Path::new(".."))
        );
    }

    #[test]
    fn cargo_command_is_required() {
        assert!(Cli::try_parse_from(["cargo", "remote-3000"]).is_err());
    }

    #[test]
    fn print_build_root_does_not_need_a_cargo_command() {
        let remote = parse(&[
            "cargo",
            "remote-3000",
            "--lane",
            "default",
            "--print-build-root",
        ]);
        assert!(remote.print_build_root);
        assert_eq!(remote.remote.lane.as_deref(), Some("default"));
        assert_eq!(remote.command, None);
    }

    #[test]
    fn excludes_repeat() {
        let remote = parse(&[
            "cargo",
            "remote-3000",
            "-x",
            "assets/",
            "-x",
            "*.png",
            "build",
        ]);
        assert_eq!(remote.remote.exclude, ["assets/", "*.png"]);
    }
}
