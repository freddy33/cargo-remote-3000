# cargo-remote-3000

**Run `cargo` on a remote build server over SSH, then bring the artifacts home.**

Compiling a large Rust project on a laptop is slow, and the build machine in the
closet usually has far more CPU and RAM than the one on your desk.
`cargo-remote-3000` rsyncs your sources to a build host, runs the cargo command
there, and optionally copies the resulting `target` directory back.

```console
$ cargo remote-3000 -c build --release
```

Local sources are never modified by the remote build, and a failed remote build
fails your local command with the build server's own exit code.

---

## Contents

- [Why](#why)
- [Install](#install)
- [Requirements](#requirements)
- [Quick start](#quick-start)
- [Usage](#usage)
- [Concurrent builds](#concurrent-builds)
- [Configuration](#configuration)
- [Watch mode](#watch-mode)
- [Workspaces and path dependencies](#workspaces-and-path-dependencies)
- [How it works](#how-it-works)
- [Troubleshooting](#troubleshooting)
- [Exit codes](#exit-codes)
- [What changed from cargo-remote](#what-changed-from-cargo-remote)
- [Development](#development)
- [License](#license)

## Why

Rebuilding the same dependency tree every time you switch machines is the tax
that makes Rust painful on underpowered hardware. Remote offloading keeps a
single warm `target/` cache on a capable machine, so the second build is fast no
matter which laptop you are on.

This is a maintained fork of
[cargo-remote](https://github.com/sgeisler/cargo-remote), which had been
unmaintained since 2020. All three upstream pull requests are merged and every
open upstream issue is addressed — see
[What changed](#what-changed-from-cargo-remote).

## Install

```bash
cargo install cargo-remote-3000
```

Or from source:

```bash
git clone https://github.com/Apothic-AI/cargo-remote-3000
cd cargo-remote-3000
cargo install --path .
```

Installing puts `cargo-remote-3000` on your `PATH`. Cargo turns any
`cargo-<something>` binary into `cargo <something>`, so the subcommand is
`cargo remote-3000`. `cargo remote` works as an alias, so muscle memory from the
original tool carries over.

## Requirements

**Locally:** `ssh` and `rsync`.

**On the build server:** ssh access, [rustup] with a toolchain matching or close
to your local one, a C toolchain for linking, and `flock` (util-linux), which is
what serialises concurrent builds of one lane. Without `flock` the tool warns
once and builds without a lease — fine on a quiet server, unsafe under load.

Both machines need the same target architecture and an ABI-compatible libc,
since artifacts are copied back to run locally. If the remote build fails with
`cannot find Scrt1.o`, the server is missing its libc headers — see
[Troubleshooting](#troubleshooting).

## Quick start

You need a machine you can reach over ssh, with [rustup] installed.

```bash
# 1. Confirm plain ssh works, and that cargo is on the remote PATH
ssh build-host 'cargo --version'

# 2. Build remotely
cargo remote-3000 -H user@build-host build

# 3. Build remotely and keep the artifacts locally
cargo remote-3000 -H user@build-host -c build --release
```

Then, once it stops feeling repetitive, put the remote in a config file:

```toml
# .cargo-remote-3000.toml
[[remote]]
name = "workstation"
host = "user@build-host"
```

```bash
cargo remote-3000 build            # single remote, no name needed
cargo remote-3000 -r workstation build
```

[rustup]: https://rustup.rs

## Usage

```
cargo remote-3000 [OPTIONS] <COMMAND> [ARGS]...
```

`<COMMAND>` is the cargo subcommand to run remotely — `build`, `check`, `test`,
`clippy`, `bench`, and so on. Everything after it is passed straight through to
the remote cargo invocation, so **no `--` separator is needed**:

```bash
cargo remote-3000 build --release
cargo remote-3000 test -- --nocapture
cargo remote-3000 build --message-format human
```

Options belonging to cargo-remote-3000 itself go **before** the command:

```bash
cargo remote-3000 -r workstation -c build --release
#             ^^^^^^^^^^^^^^^^^^ remote-3000    ^^^^^^^ cargo
```

### Common invocations

```bash
# Build remotely, keep everything on the build server
cargo remote-3000 build

# Release build, copy artifacts back into ./target
cargo remote-3000 -c build --release

# Copy back a single binary instead of the whole target dir
cargo remote-3000 -c=release/my-app build --release

# Named remote from the config file
cargo remote-3000 -r workstation build

# One-off host with a non-standard port and a specific key
cargo remote-3000 -H user@build-host -p 2222 -i ~/.ssh/build_ed25519 check

# Reach the build server through a bastion host
cargo remote-3000 -H build-host --ssh-option ProxyJump=bastion build

# Keep large binary assets off the wire
cargo remote-3000 -x assets/ -x '*.png' build

# Use a nightly toolchain on the build host
cargo remote-3000 -d nightly build

# Rebuild on every source change, like cargo watch
cargo remote-3000 --watch build
```

`-c` takes its value attached with `=` (`-c=release/my-app`) so a following
command name is never mistaken for the copy-back path.

### Options

#### Choosing the remote

| Option | Default | Description |
| --- | --- | --- |
| `-r, --name <NAME>` | first configured remote | Remote defined in the config file |
| `-H, --host <HOST>` | — | `user@host`, or the name of an ssh config entry |
| `-p, --ssh-port <PORT>` | `22` | ssh port |
| `-i, --identity-file <FILE>` | ssh default | Identity file, passed to `ssh -i` |
| `--ssh-option <OPTION>` | — | Extra `ssh -o` option. Repeatable |

#### Controlling the build

| Option | Default | Description |
| --- | --- | --- |
| `-d, --rustup-default, --toolchain <TOOLCHAIN>` | host default | Toolchain for this build only; see [Toolchains](#toolchains) |
| `-b, --build-env <VARS>` | `RUST_BACKTRACE=1` | Remote environment variables. Repeatable |
| `-e, --env <SCRIPT>` | `~/.cargo/env` | Extra script sourced after the login-shell `PATH` import. Repeatable. Replaces the config list |
| `--no-shell-env` | shell env on | Do not import `PATH` from the remote user's login shell |
| `--manifest-path <PATH>` | `Cargo.toml` | Manifest to build |
| `-w, --working-directory <DIR>` | workspace root | Directory to upload; must contain the workspace |

#### Transferring

| Option | Default | Description |
| --- | --- | --- |
| `-t, --temp-dir <DIR>` | `~/remote-builds` | Remote directory holding per-project build dirs |
| `-x, --exclude <PATTERN>` | config `exclude` | rsync exclude for the upload, the lane mirror, and copy-back. Repeatable. `-x` replaces the config list |
| `--no-gitignore` | gitignore on | Upload gitignored files, and let the lane mirror delete them. `gitignore = false` in the config does the same |
| `--transfer-hidden` | off | Upload dotfiles, including `.git` |
| `--no-transfer-git` | off | Never upload `.git`, even with `--transfer-hidden` |

#### Concurrency

| Option | Default | Description |
| --- | --- | --- |
| `-l, --lane <NAME>` | any free lane | Independent build lane on the server |
| `--print-build-root` | — | Print that lane's remote directory and exit. No ssh or rsync. Requires an explicit lane |
| `--max-lanes <N>` | `8` | How many lanes one project may fan out to |
| `--lock-timeout <SECS>` | `3600` | Wait for a named lane this long; `0` fails fast |

#### Getting results back

| Option | Default | Description |
| --- | --- | --- |
| `-c, --copy-back[=<PATH>]` | off | Copy the target dir, or one path within it, back |
| `--no-copy-lock` | off | Do not copy `Cargo.lock` back |

#### Everything else

| Option | Description |
| --- | --- |
| `-W, --watch` | Rebuild on source changes until interrupted |
| `-v, --verbose` | Show rsync progress and log every rsync and ssh invocation |
| `-h, --help` | Show help |
| `-V, --version` | Show version |

`RUST_LOG=debug` gives the same detail as `-v`; `RUST_LOG=warn` quiets the rsync
progress output down to just warnings.

## Concurrent builds

Several builds can run on one build server at the same time, and none of them
waits for another. The unit of concurrency is a **lane**: one source tree plus its
own `target/` on the server.

| What you pass | What happens |
| --- | --- |
| nothing | a free lane is taken: `default`, then `default-2`, `default-3`, ... |
| `-l alice` or `CARGO_REMOTE_3000_LANE=alice` | the `alice` lane is claimed, and waited for if busy |
| `--max-lanes N` | how many lanes one project may fan out to (default 8) |
| `--lock-timeout S` | seconds to wait for a named lane (default 3600); `0` fails fast |

A lane rather than a lock, because two builds of one mutable source tree cannot
both be correct: the upload is `rsync --delete` and cargo takes an exclusive lock
on `target/`, so a second build would either compile the first one's files or sit
in an invisible wait. Distinct trees remove the question instead of arbitrating
it.

What a build does with its tree, in order:

1. **Allocate.** With no lane named, the server is asked which lane is free. The
   answer is a hint, not a reservation: if another build wins that lane in the
   same moment, the build exits `75` without starting and the tool allocates
   again. No upload is repeated, because staging is lane independent.
2. **Upload** into `<temp_dir>/incoming/<hash>/<run-id>/`. Nothing is locked here,
   because nothing here is shared.
3. **Lease and compile.** One ssh session takes an exclusive `flock` on
   `<lane>/<hash>.lock`, mirrors the stage into the lane, and runs cargo. A killed
   client releases the lease by dying with the remote shell, so there is no lease
   to clean up by hand.
4. **Share the CPU.** Before compiling, the build counts the lanes already leased
   and exports `CARGO_BUILD_JOBS = cores / (others + 1)`, so four concurrent
   builds get four cores between them instead of sixteen threads. An explicit
   `-b CARGO_BUILD_JOBS=N` always wins.

Layout on the server:

| Path | Contents |
| --- | --- |
| `<temp_dir>/lanes/<lane>/<hash>/` | one tree per lane, with its own `target/` |
| `<temp_dir>/lanes/<lane>/<hash>.lock` | that lane's lease |
| `<temp_dir>/incoming/<hash>/<run-id>/` | per-run staging; stale ones are pruned after a day |

Name a lane only when you want one particular warm tree — a long watch session, a
benchmark that must compare like with like, or CI that should not silently change
trees between runs. Otherwise pass nothing and let the tool pick.

### Toolchains

One server can hold as many Rust toolchains as you like. rustup installs them into
a shared `RUSTUP_HOME` and each build selects one with `RUSTUP_TOOLCHAIN`, so there
is no global default to keep in sync and one build cannot re-point another's
compiler.

| Where the pin lives | Scope |
| --- | --- |
| `-d 1.95.0` / `--toolchain` | this invocation |
| `toolchain = "1.95.0"` in the config file | this project, or every project using that remote |
| `rust-toolchain.toml` in the repository | the repository — travels with the code |

A toolchain the server does not have is installed on demand, announced on stderr,
and does **not** become anyone's default; the first build after a new version is
slower than the rest. With no toolchain requested, the server's own default
applies and a `rust-toolchain.toml` in the repository takes precedence over it.

If the server installs Rust through something else (mise, nix, a distro package),
pass no `-d`: the tool only needs a working `cargo` on the server's `PATH`. Do not
configure two selectors for one build — an explicit toolchain is the only one the
tool can reason about.

An agent-facing summary of this contract ships with the repository in
[`cargo-remote-build-skill/SKILL.md`](cargo-remote-build-skill/SKILL.md).

## Configuration

Two files are read, the second overriding the first:

1. **User config** — `~/.config/cargo-remote-3000/cargo-remote-3000.toml`
   (on macOS and Windows, the platform config directory)
2. **Project config** — `.cargo-remote-3000.toml`, next to the project's
   `Cargo.toml`

The legacy name `.cargo-remote.toml` is still read, so an existing setup keeps
working after upgrading. New files should use the `cargo-remote-3000` names.

```toml
# .cargo-remote-3000.toml
[[remote]]
name = "workstation"           # omit for a single remote
host = "me@laptop.example"     # or an ssh config Host entry
ssh_port = 22
temp_dir = "~/remote-builds"
env = "~/.cargo/env"
exclude = ["assets/", "*.png", "coil_cache/"]
toolchain = "1.95.0"           # optional pin; omit to use the server default
lane = "alice"                # optional: always build in this lane
max_lanes = 8                  # optional: how far automatic lanes may fan out
lock_timeout = 3600            # optional: seconds to wait for a named lane

[[remote]]
name = "rack"
host = "me@rack.example"
ssh_port = 2222
identity_file = "~/.ssh/build_ed25519"
ssh_options = ["ProxyJump=bastion"]
temp_dir = "/var/tmp/rust"
```

Only `host` is required. Anything omitted falls back to a default, and every
field can be overridden on the command line. An unknown key is ignored rather
than rejected, so a misspelled pin reads like a guarantee and pins nothing —
check with `-v` when a setting seems to have no effect.

### Excluding a path, including from `--delete`

`-x` and the config `exclude` list are ordinary rsync patterns. They are applied
to all three transfers:

- the upload into the per-run staging directory
- the mirror from that stage onto the persistent lane (`rsync --delete`)
- copy-back, whether that is the whole `target/` or one path such as `cli_db/`

`--delete` still removes a file that is not excluded and is absent from the
source. That is how deleted source files and test data disappear from the lane
and from a copied-back directory. An excluded path is left as it already is on
the destination: it is not uploaded, not downloaded, and not deleted.

Passing `-x` one or more times replaces the config list. With no `-x`, the
merged config list is used. A project `exclude` replaces the user-level list
for that remote when it is non-empty. Patterns are quoted for the remote shell
and rejected when they contain control characters. An empty pattern is rejected.

### Gitignored outputs

`.gitignore` files in the uploaded tree, and `.git/info/exclude` when the
project is a git checkout, are rsync filters on the upload and on the lane
mirror. A matching path is not uploaded. `--delete` does not remove it from the
lane, so a result that exists only on the build host (a new file under
`simulations/`, for example) survives until something pulls it home. A file git
is tracking is still transferred when it matches a pattern, which is how a
force-added `simulations/README.md` keeps updating.

Copy-back does not use these rules. `--copy-back=../simulations` still syncs
that directory. Hidden files stay excluded unless `--transfer-hidden` is set,
even if a gitignore negation would have included them. The global
`core.excludesFile` is not read.

`--no-gitignore`, or `gitignore = false` on the remote, restores the previous
transfer set: everything except `target/`, hidden files, and `-x` / `exclude`.
Unchanged files are still not sent again; that part does not depend on
gitignore.

`coil_cache/` is not special to the tool. It is the pattern to use when a
directory of that name must be left alone wherever it sits, including a
project-root `coil_cache/` and `target/coil_cache/`. The trailing slash limits
the match to directories. `/coil_cache/` is anchored to the root of *that
transfer*. Upload and the lane mirror are rooted at the project tree, so the
anchored form matches only the project-root cache there. Copy-back is rooted at
`target/` (or at the subdirectory named by `--copy-back`), so the same anchored
pattern matches a different path. Prefer the unanchored `coil_cache/` when both
locations must be skipped on every transfer.

```bash
cargo remote-3000 --lane default --copy-back=cli_db/ \
  --build-env RUST_LOG=info --build-env RUST_BACKTRACE=full \
  -- build --release
```

`--copy-back` takes its path with `=`. `--copy-back=cli_db/` syncs only that
subdirectory of `target/`, so a sibling `target/coil_cache/` and a project-root
`coil_cache/` are outside the transfer. `--build-env` is repeatable, one
`KEY=value` per flag. The lane that holds the cache is
`<temp_dir>/lanes/<lane>/<16-digit-hex>/` (`~/remote-builds` and `default` unless
you change them). The hex is a hash of the local project path and is not stable
across Rust releases. It is not the decimal directory cargo-remote 0.2.0 used
directly under `temp_dir`. A new run does not delete that old directory and does
not reuse it. Set `lane = "default"` or pass `--lane default` so a later build
does not move to `default-2` and miss the cache. `-v` prints the remote paths.

To obtain the directory without a build:

```bash
cargo remote-3000 --lane default --print-build-root
```

```text
~/remote-builds/lanes/default/0123456789abcdef
```

Stdout is that one path and nothing else. `~` is not expanded locally. The lane
has to be explicit (`--lane`, `$CARGO_REMOTE_3000_LANE`, or `lane` in the
config). With no lane, a build asks the server which of `default`, `default-2`,
... is free. `--print-build-root` does not contact the server, so it exits with
an error instead of guessing. It reads the local manifest to find the same
project root a build would hash, and it does not run ssh, rsync, or a remote
cargo command.

> `-r` selects a remote **by name**; `-H` is the **host** itself. This matches
> the original tool, though some older bug reports used `-r` as though it took
> a host.

Remotes merge **by name**, so a project config can override a single field of a
user-level remote without repeating the rest:

```toml
# .cargo-remote-3000.toml — reuse the personal `workstation` remote, but with
# more disk space for this particular project
[[remote]]
name = "workstation"
temp_dir = "/mnt/big/rust"
```

With exactly one configured remote the name can be omitted entirely. Passing
`-r` with an unknown name lists the names that do exist.

### Environment setup on the build server

`ssh host command` does not start a login shell, so the `PATH` you see in an
interactive session (CUDA's `nvcc`, for example) is missing. Before the build,
cargo-remote-3000 asks the remote user's own `$SHELL` to start a login
interactive shell and print `PATH`. That runs `/etc/profile` and the shell's
user startup (`.profile`, `.bash_profile`, `.bashrc`, `.zshrc`, whichever that
shell actually reads). The script is not sourced with `sh`, and the shell is
not assumed to be bash. fish and csh are left alone. Chatter from that startup
is kept off the build's stdout; stderr from a failed probe is shown.

`~/.cargo/env` is then sourced when it exists, which is what puts `cargo` on
`PATH` when the profile does not. `-e` replaces that file list and still runs
after the `PATH` import. It does not turn the import off. `--no-shell-env`, or
`shell_env = false` in the config, skips the import and sources only the `env`
files. A leading `~` in those paths is expanded by the remote shell.

```sh
[ -f ~/.cargo/env ] && . ~/.cargo/env
```

The `.` is POSIX. `source` is not, and on a `dash` host it used to skip the
rest of the environment. Add more scripts by repeating `-e`:

```bash
cargo remote-3000 -e /etc/profile -e ~/.profile -e ~/.cargo/env build
```

Paths starting with `~` are expanded by the remote shell, not locally — the
build host's home directory has nothing to do with yours.

## Watch mode

```bash
cargo remote-3000 --watch build
```

The initial build runs immediately. After that, changes to the watched source
tree trigger a re-sync and a rebuild, using the platform's native filesystem
notification API, so it reacts in milliseconds rather than polling.

Changes under `target/` and `.git/` are ignored, since neither can affect a
build. A failing rebuild is logged and the session keeps running — fix the code
and it picks up from there.

`--watch` cannot be combined with `-c`. Artifacts are meant to stay on the build
server during a watch session; re-fetching them on every keystroke would defeat
the point.

## Workspaces and path dependencies

The project layout is read from `cargo metadata`, so workspaces behave as
you'd expect. Cargo runs in the crate's directory, while the shared `target/`
and `Cargo.lock` are read from the workspace root — which is where Cargo
actually puts them.

Path dependencies pointing **outside** the workspace are not uploaded, because
the workspace root is the upload root. Use `-w` to widen the upload:

```
my-project/
├── dep/          # path dependency, a sibling of the workspace
└── my-project/   # the workspace
```

```bash
cd my-project
cargo remote-3000 -w .. build
```

`-w` takes any directory that contains the workspace root. The same trick
covers git submodules checked out next to the crate. A custom
`build.target-dir` or `CARGO_TARGET_DIR` is honoured too, so artifacts are
fetched from wherever Cargo would actually have put them.

## How it works

For each project and lane, cargo-remote-3000 derives a stable directory on the
build server:

```
<temp_dir>/lanes/<lane>/<hash-of-local-project-path>
```

The hash comes from the local path, so two checkouts of the same project on
different machines resolve to the *same* remote directory and share one warm
`target/` per lane.

Each run then does four things:

1. **Allocate a lane** — none named: ask the server which candidate is free (see
   [Concurrent builds](#concurrent-builds)). A lost race is answered with another
   lane, never with a wait.
2. **Upload** — `rsync --delete` the project tree into
   `<temp_dir>/incoming/<hash>/<run-id>/`, skipping `target/`, hidden files
   (unless `--transfer-hidden`), gitignored files, and any exclude patterns.
   The stage directory is new every run. When a lane of this project already
   exists, the remote rsync hard-links unchanged files from that lane into the
   stage (`--link-dest`), so those bytes stay on the build host. A changed file
   is still sent. The lane is not written during the upload; it is only read.
   The first build of a project, with no lane yet, sends the tree. Excluded
   paths already on a destination are not deleted. rsync shells out to ssh with
   the same port, identity file and options you passed. The stage is outside
   every lane, so concurrent uploads cannot overwrite each other and a build
   that changes lanes keeps its upload.
3. **Build** — one ssh invocation running a small POSIX shell script that takes an
   exclusive `flock` on the lane, mirrors the stage into it with `rsync
   --delete` (skipping `target/`, the same exclude patterns, and the same
   gitignore rules, so a remote cache or a not-yet-pulled output is not
   removed), sources the `env` scripts, selects the toolchain for that process
   only, `cd`s into the crate and runs `cargo <command> <args>`. Arguments and
   exclude patterns are shell-quoted, and the build's exit status is propagated
   back to your shell.
4. **Copy back** — optionally `rsync --delete` the target directory (or one path
   in it) home, skipping `deps/`, `build/`, `.fingerprint/`, `incremental/`, and
   the same exclude patterns. A pattern such as `coil_cache/` therefore does not
   come home and is not deleted locally. `Cargo.lock` comes back too unless you
   pass `--no-copy-lock`.

Everything the tool needs from the build server is ssh, `rsync`, `flock` and
`cargo`. There is no daemon, no agent, and no state beyond the directories under
`temp_dir`.

## Troubleshooting

**`cannot find Scrt1.o` or `cannot find crti.o` on the build server**

The server is missing its libc headers, so `cc` cannot link:

| Platform | Package |
| --- | --- |
| Debian, Ubuntu, Mint | `sudo apt install build-essential` (or `libc6-dev`) |
| Fedora, RHEL | `sudo dnf install glibc-devel` |
| Arch | `sudo pacman -S base-devel` |
| Alpine | `sudo apk add build-base musl-dev` |

**`cargo: command not found` on the build server**

The environment script was not found or not sourced. Check that
`~/.cargo/env` exists on the server, or point `-e` at the right path. Running
`cargo remote-3000 -v build` prints the exact ssh invocation if you want to see
what was tried.

**`failed to load source for a dependency` pointing outside the workspace**

A path dependency lives above the workspace root. Upload more than the
workspace with `-w`, for example `-w ..`.

**`error: Found argument '--message-format' which wasn't expected`**

Options that belong to cargo-remote-3000 must come *before* the cargo command.
Anything after it is forwarded to the remote cargo, including flags like
`--message-format`.

**Builds are slow and rsync transfers huge amounts of data**

Unchanged files are hard-linked from the warm lane on the build host, so a
rerun with no edits sends the file list and not the tree. Gitignored outputs
are not uploaded and are not deleted on the lane. Hidden files and `target`
are skipped as well. Use `-x` for large binary assets that are not gitignored,
`--no-transfer-git` with `--transfer-hidden` to keep `.git` local, and
`-c=path/to/one/artifact` instead of `-c` to avoid pulling the whole target
directory back. The first build of a project still uploads the sources.

**macOS rsync errors on an unknown option**

Fixed here — the old `--info=progress2` flag does not exist in the BSD rsync
that ships with macOS. If you hit an rsync option error anyway, installing a
current rsync with `brew install rsync` and putting it first on `PATH` resolves
it.

**Two projects colliding, or a build directory you cannot find**

Each project gets its own hashed directory. Run with `-v` to print the exact
path, or set `-t` to a directory you control.

## Exit codes

| Code | Meaning |
| --- | --- |
| `0` | Success |
| `2` | Usage error, for example `--watch` together with `-c` |
| `3` | Setup error: no remote configured, unreadable config, bad manifest |
| `4` | Transfer error: ssh or rsync failed |
| other | The remote build's own exit status |

A failing remote build therefore reports its own code, which is what makes this
usable as a CI drop-in.

## What changed from cargo-remote

Everything below was an open issue or pull request on
[cargo-remote](https://github.com/sgeisler/cargo-remote).

**Merged pull requests**

- [#21 — `--working-directory`](https://github.com/sgeisler/cargo-remote/pull/21)
  for path dependencies outside the workspace.
- [#24 — copy-back skips `target/{deps,build}`](https://github.com/sgeisler/cargo-remote/pull/24),
  which dominated copy-back time. `.fingerprint/` and `incremental/` are skipped
  too.
- [#25 — `--no-transfer-git`](https://github.com/sgeisler/cargo-remote/pull/25)
  so a large `.git` can stay local even with `--transfer-hidden`.

**Fixed issues**

| Issue | Resolution |
| --- | --- |
| [#2 — compile with watch](https://github.com/sgeisler/cargo-remote/issues/2) | `--watch` mode. The rsync progress flag that BSD rsync rejects is gone too |
| [#4 — exclude folders](https://github.com/sgeisler/cargo-remote/issues/4) | `-x` on the command line, `exclude` in the config |
| [#12 — local path dependencies](https://github.com/sgeisler/cargo-remote/issues/12) | `-w`, plus a clear error when a dependency really is missing |
| [#14 — workspace support](https://github.com/sgeisler/cargo-remote/issues/14) | Target directory comes from `cargo metadata`, so workspace `target/` and a custom `build.target-dir` both work |
| [#15 — specify the port](https://github.com/sgeisler/cargo-remote/issues/15) | `-p`, propagated to both ssh and the ssh rsync spawns |
| [#16](https://github.com/sgeisler/cargo-remote/issues/16), [#26 — environment profile](https://github.com/sgeisler/cargo-remote/issues/26) | Sourced with POSIX `.` and only when the file exists; default is `~/.cargo/env`, not `/etc/profile` |
| [#19 — remote options rejected](https://github.com/sgeisler/cargo-remote/issues/19) | Everything after the cargo command is forwarded, so `cargo remote-3000 build --message-format human` works |
| [#22 — identity file](https://github.com/sgeisler/cargo-remote/issues/22) | `-i` on the command line, `identity_file` in the config |
| [#23 — missing libc headers](https://github.com/sgeisler/cargo-remote/issues/23) | Documented in [Requirements](#requirements) and [Troubleshooting](#troubleshooting) |

**Other repairs**

- The remote build's exit status is propagated, so a failed build fails your
  local command. `ssh -t` previously masked it, which made the tool unusable in
  CI.
- `--build-env` values are validated as `NAME=value`. They were interpolated
  unquoted into a remote shell script, so a value could execute arbitrary
  commands on the build host.
- Paths and arguments reaching the remote shell are quoted.
- A `~` in `temp_dir` is expanded by the remote shell. It was expanded against
  your *local* `$HOME`, sending artifacts to the wrong machine.
- Errors name the failing step instead of panicking in an `unwrap()`.
- Copy-back no longer emits a doubled path separator for the whole target
  directory.
- Rebuilt on clap 4, `cargo_metadata` 0.23, edition 2021, `anyhow` and `dirs`.
  The abandoned `structopt`, `config` 0.11 and `xdg` 2 dependencies are gone.
- Config files merge per remote by name, so a project can override one field.
- 80 unit and end-to-end tests, and CI across Linux, macOS and Windows.
- `cargo remote` works as an alias for `cargo remote-3000`.

Upstream authorship is preserved: this began as Sebastian Geisler's
[cargo-remote](https://github.com/sgeisler/cargo-remote), and the original MIT
license and copyright remain.

## Development

```bash
cargo test              # unit + end-to-end tests
cargo clippy --all-targets --all-features -- -D warnings
cargo fmt --check
cargo build --release
```

The end-to-end tests in `tests/cli.rs` run the real binary against a fake `rsync`
and `ssh` on `PATH` that record their arguments, so they assert on exactly what
would be transferred and run without needing a build server. The lane allocator,
the lane race and the retry path are covered there, because those are the
behaviours that only show up under concurrency.

An agent-facing description of the runtime contract ships as a skill in
[`cargo-remote-build-skill/SKILL.md`](cargo-remote-build-skill/SKILL.md). Install
it by copying that directory into your agent's skills root; it contains no
hosting-provider specifics.

Minimum supported Rust version: **1.86** (edition 2021), which is what
`cargo_metadata` 0.23 requires and what CI pins.

## License

MIT — see [LICENSE](LICENSE).

[cargo-remote]: https://github.com/sgeisler/cargo-remote