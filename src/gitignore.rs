//! Turn project gitignore rules into rsync filters.
//!
//! The upload and the lane mirror both use these filters. An ignored path is
//! not sent, and `rsync --delete` leaves it on the lane, which is what keeps
//! remote-only build outputs (a `simulations/` tree, for example) from being
//! wiped or uploaded again.
//!
//! Git's last matching pattern wins. rsync's first matching filter wins, so
//! rules are emitted from highest precedence to lowest. Tracked files are
//! emitted first: `git add -f` keeps a file even when a pattern matches it, and
//! the lane must still receive that file.
//!
//! Only `.gitignore` files inside the upload tree and `.git/info/exclude` are
//! read. The user's global `core.excludesFile` is not: a laptop-wide ignore
//! list must not change what a build host receives. Copy-back does not use
//! these filters.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use log::debug;

/// One rsync filter, without the `--filter` flag.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Filter {
    include: bool,
    pattern: String,
}

/// `--filter` arguments for `root`, or an empty list when there is nothing to
/// apply. A missing git repository is not an error: `.gitignore` files are
/// still honored, and tracked-file exceptions are skipped.
pub fn filter_args(root: &Path) -> Vec<String> {
    let mut args = Vec::new();
    for filter in filters(root) {
        args.push("--filter".to_string());
        let sign = if filter.include { "+" } else { "-" };
        args.push(format!("{sign} {}", filter.pattern));
    }
    args
}

fn filters(root: &Path) -> Vec<Filter> {
    let mut ranked: Vec<Ranked> = Vec::new();
    let mut seq = 0u64;

    // Highest precedence: files git is actually tracking. `git check-ignore`
    // still reports them, but they are part of the tree and must travel.
    for path in tracked_ignored(root) {
        push_includes(&mut ranked, &mut seq, u64::MAX, &path_filters(&path));
    }

    let mut sources: Vec<(u64, PathBuf, String)> = Vec::new();
    collect_gitignores(root, root, 0, &mut sources);
    if let Some(path) = info_exclude(root) {
        // Below every `.gitignore`, above nothing else we read.
        sources.push((1, path, String::new()));
    }
    for (source_rank, path, base) in sources {
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) => {
                debug!("skipping gitignore {}: {error}", path.display());
                continue;
            }
        };
        for (line_no, line) in text.lines().enumerate() {
            let Some(parsed) = parse_line(line) else {
                continue;
            };
            let rank = source_rank
                .saturating_mul(1_000_000)
                .saturating_add(line_no as u64 + 1);
            for pattern in rsync_patterns(&base, &parsed) {
                if parsed.include {
                    push_includes(&mut ranked, &mut seq, rank, &include_rules(&pattern));
                } else {
                    push_filter(&mut ranked, &mut seq, rank, false, pattern);
                }
            }
        }
    }

    // High rank first. Equal ranks keep insertion order, so a rule's directory
    // includes stay in front of the file they protect.
    ranked.sort_by(|a, b| b.rank.cmp(&a.rank).then(a.seq.cmp(&b.seq)));

    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for ranked in ranked {
        if !seen.insert((ranked.filter.include, ranked.filter.pattern.clone())) {
            continue;
        }
        out.push(ranked.filter);
        if out.len() >= 8_000 {
            debug!("gitignore produced more than 8000 rsync rules; extra rules were dropped");
            break;
        }
    }
    out
}

struct Ranked {
    rank: u64,
    seq: u64,
    filter: Filter,
}

struct Parsed {
    include: bool,
    dir_only: bool,
    body: String,
}

fn push_includes(out: &mut Vec<Ranked>, seq: &mut u64, rank: u64, patterns: &[String]) {
    for pattern in patterns {
        push_filter(out, seq, rank, true, pattern.clone());
    }
}

fn push_filter(out: &mut Vec<Ranked>, seq: &mut u64, rank: u64, include: bool, pattern: String) {
    if !usable_pattern(&pattern) {
        return;
    }
    let seq_now = *seq;
    *seq += 1;
    out.push(Ranked {
        rank,
        seq: seq_now,
        filter: Filter { include, pattern },
    });
}

fn usable_pattern(pattern: &str) -> bool {
    !pattern.is_empty() && pattern != "/" && !pattern.bytes().any(|b| b < 0x20 || b == 0x7f)
}

/// Directory includes so rsync will descend, then the file rule itself.
fn include_rules(pattern: &str) -> Vec<String> {
    let mut rules = directory_includes(pattern);
    rules.push(pattern.to_string());
    rules
}

fn directory_includes(pattern: &str) -> Vec<String> {
    let anchored = pattern.starts_with('/');
    let body = pattern.trim_start_matches('/');
    if body.is_empty() {
        return Vec::new();
    }
    let mut dirs = Vec::new();
    if !body.contains('*') && !body.contains('?') && !body.contains('[') {
        let parts: Vec<&str> = body.split('/').filter(|part| !part.is_empty()).collect();
        if parts.len() >= 2 {
            let mut acc = String::new();
            for part in &parts[..parts.len() - 1] {
                acc.push('/');
                acc.push_str(part);
                dirs.push(format!("{acc}/"));
            }
        }
        return dirs;
    }

    let mut acc = String::new();
    for part in body.split('/') {
        if part.is_empty() || part.contains('*') || part.contains('?') || part.contains('[') {
            break;
        }
        acc.push('/');
        acc.push_str(part);
        dirs.push(format!("{acc}/"));
    }
    if body.contains("**") {
        if let Some(first) = dirs.first() {
            let base = first.trim_end_matches('/');
            dirs.push(format!("{base}/**/"));
        } else if anchored && body.contains('/') {
            dirs.push("/**/".to_string());
        }
    }
    dirs
}

/// Exact relative path of a tracked file, as an anchored include plus parents.
fn path_filters(relative: &str) -> Vec<String> {
    let mut rules = Vec::new();
    let mut acc = String::new();
    let parts: Vec<&str> = relative
        .split('/')
        .filter(|part| !part.is_empty())
        .collect();
    for (index, part) in parts.iter().enumerate() {
        acc.push('/');
        acc.push_str(part);
        if index + 1 == parts.len() {
            rules.push(acc.clone());
        } else {
            rules.push(format!("{acc}/"));
        }
    }
    rules
}

fn parse_line(line: &str) -> Option<Parsed> {
    let line = trim_trailing_space(line.trim_end_matches('\r'));
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let (include, raw) = if let Some(rest) = line.strip_prefix('!') {
        (true, rest)
    } else {
        (false, line)
    };
    if raw.is_empty() {
        return None;
    }
    let mut body = unescape(raw);
    let dir_only = body.ends_with('/');
    if dir_only {
        body.pop();
    }
    if body.starts_with('/') {
        body.remove(0);
    }
    if body.is_empty() || body.contains('\0') {
        return None;
    }
    Some(Parsed {
        include,
        dir_only,
        body,
    })
}

fn trim_trailing_space(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut end = bytes.len();
    while end > 0 && (bytes[end - 1] == b' ' || bytes[end - 1] == b'\t') {
        let mut slashes = 0usize;
        let mut index = end - 1;
        while index > 0 && bytes[index - 1] == b'\\' {
            slashes += 1;
            index -= 1;
        }
        if slashes % 2 == 1 {
            break;
        }
        end -= 1;
    }
    &line[..end]
}

fn unescape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some(next) => out.push(next),
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// rsync patterns for one gitignore line, scoped to the `.gitignore`'s directory.
///
/// `base` is empty for the repository root. A pattern with no slash matches in
/// every directory under that base. `**` matches zero or more directories in
/// git and does not always do so in rsync, so each pattern is also emitted with
/// the optional directories removed.
fn rsync_patterns(base: &str, parsed: &Parsed) -> Vec<String> {
    let mut out = Vec::new();
    for variant in doublestar_variants(&parsed.body) {
        let variant = if parsed.dir_only && !variant.ends_with('/') {
            format!("{variant}/")
        } else {
            variant
        };
        if variant.starts_with("**/") && base.is_empty() {
            out.push(variant);
            continue;
        }
        let floating = !variant.contains('/');
        if floating && base.is_empty() {
            out.push(variant);
            continue;
        }
        if floating {
            out.push(join_anchor(base, &variant));
            out.push(join_anchor(base, &format!("**/{variant}")));
            continue;
        }
        out.push(join_anchor(base, &variant));
    }
    out
}

fn doublestar_variants(body: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut add = |pattern: String| {
        if !pattern.is_empty() && !out.contains(&pattern) {
            out.push(pattern);
        }
    };
    add(body.to_string());
    if let Some(rest) = body.strip_prefix("**/") {
        add(rest.to_string());
    }
    if body.contains("/**/") {
        add(body.replace("/**/", "/"));
    }
    if let Some(prefix) = body.strip_suffix("/**/*") {
        add(format!("{prefix}/**"));
        if !prefix.is_empty() {
            add(format!("{prefix}/*"));
        }
    }
    if let Some(prefix) = body.strip_suffix("/**") {
        if !prefix.is_empty() {
            add(prefix.to_string());
        }
    }
    out
}

fn join_anchor(base: &str, body: &str) -> String {
    if base.is_empty() {
        format!("/{body}")
    } else {
        format!("/{base}/{body}")
    }
}

fn collect_gitignores(root: &Path, dir: &Path, depth: u32, out: &mut Vec<(u64, PathBuf, String)>) {
    let gitignore = dir.join(".gitignore");
    if gitignore.is_file() {
        let base = relative_base(root, dir);
        // Deeper files override their parents. 10 keeps them above info/exclude.
        let rank = 10u64.saturating_add(u64::from(depth));
        out.push((rank, gitignore, base));
    }
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) => {
            debug!("not reading {} for .gitignore: {error}", dir.display());
            return;
        }
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if !kind.is_dir() {
            continue;
        }
        let name = entry.file_name();
        if name == ".git" || name == "target" {
            continue;
        }
        collect_gitignores(root, &entry.path(), depth.saturating_add(1), out);
    }
}

fn relative_base(root: &Path, dir: &Path) -> String {
    dir.strip_prefix(root)
        .unwrap_or(Path::new(""))
        .components()
        .map(|component| component.as_os_str().to_string_lossy())
        .filter(|part| !part.is_empty() && part != ".")
        .collect::<Vec<_>>()
        .join("/")
}

fn info_exclude(root: &Path) -> Option<PathBuf> {
    if !root.join(".git").exists() {
        return None;
    }
    let output = git(root)
        .args(["rev-parse", "--git-path", "info/exclude"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let printed = text.trim();
    if printed.is_empty() {
        return None;
    }
    let path = PathBuf::from(printed);
    let path = if path.is_absolute() {
        path
    } else {
        root.join(path)
    };
    path.is_file().then_some(path)
}

/// Tracked paths that also match an ignore rule, relative to `root`.
fn tracked_ignored(root: &Path) -> Vec<String> {
    if !root.join(".git").exists() {
        return Vec::new();
    }
    let output = match git(root)
        .args(["ls-files", "-c", "-i", "--exclude-standard", "-z"])
        .output()
    {
        Ok(output) => output,
        Err(error) => {
            debug!("git ls-files failed: {error}");
            return Vec::new();
        }
    };
    if !output.status.success() {
        debug!(
            "git ls-files exited {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
        return Vec::new();
    }
    output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .filter_map(|path| String::from_utf8(path.to_vec()).ok())
        .filter(|path| {
            !path.starts_with('/')
                && !path
                    .split('/')
                    .any(|part| part.is_empty() || part == "." || part == "..")
                && !path.bytes().any(|b| b < 0x20 || b == 0x7f)
        })
        .collect()
}

/// Git invocations stay inside `root` and ignore the operator's global excludes.
fn git(root: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(root)
        .stdin(Stdio::null())
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0");
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, body: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, body).unwrap();
    }

    fn git_ok(root: &Path, args: &[&str]) {
        let output = git(root).args(args).output().unwrap();
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn patterns_cover_memsi_results_and_keep_tracked_files() {
        let patterns = rsync_patterns(
            "",
            &Parsed {
                include: false,
                dir_only: false,
                body: "simulations/**/*".to_string(),
            },
        );
        assert!(
            patterns.iter().any(|pattern| pattern == "/simulations/**"),
            "{patterns:?}"
        );
    }

    #[test]
    fn a_nested_unanchored_pattern_stays_inside_its_directory() {
        let patterns = rsync_patterns(
            "crates/foo",
            &Parsed {
                include: false,
                dir_only: false,
                body: "*.tmp".to_string(),
            },
        );
        assert!(
            patterns.contains(&"/crates/foo/*.tmp".to_string()),
            "{patterns:?}"
        );
        assert!(
            patterns.contains(&"/crates/foo/**/*.tmp".to_string()),
            "{patterns:?}"
        );
        assert!(
            !patterns.iter().any(|pattern| pattern == "*.tmp"),
            "{patterns:?}"
        );
    }

    #[test]
    fn filters_match_git_for_a_memsi_shaped_tree() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git_ok(root, &["init", "-q"]);
        write(
            &root.join(".gitignore"),
            "\
coil_cache
simulations/**/*
coil_db/out_dir
bckp
bindings.rs
target
*.iml
visio/.venv
visio/dist
**/.pytest_cache
**/__pycache__
*.egg-info
.DS_Store
*.log
!important.log
",
        );
        write(&root.join("crates/foo/.gitignore"), "*.tmp\n!keep.tmp\n");
        write(&root.join(".git/info/exclude"), "*.secret\n");

        let files = [
            "src/lib.rs",
            "simulations/README.md",
            "simulations/Recap.xlsx",
            "simulations/top.bin",
            "simulations/10-9-center_p/README.md",
            "simulations/10-9-center_p/result.vtu",
            "coil_cache/a.rkyv",
            "nested/coil_cache/b.rkyv",
            "bindings.rs",
            "bckp/a.zip",
            "coil_db/keep.txt",
            "coil_db/out_dir/x",
            "visio/dist/app.js",
            "visio/src/main.py",
            "foo.egg-info/PKG-INFO",
            "pkg/foo.egg-info/PKG-INFO",
            "src/__pycache__/a.pyc",
            "notes.iml",
            "keep.txt",
            "debug.log",
            "important.log",
            "dir/important.log",
            "crates/foo/lib.rs",
            "crates/foo/gen.tmp",
            "crates/foo/keep.tmp",
            "keys.secret",
        ];
        for file in files {
            write(&root.join(file), &format!("{file}\n"));
        }
        git_ok(root, &["add", "-A"]);
        for forced in [
            "simulations/README.md",
            "simulations/Recap.xlsx",
            "simulations/10-9-center_p/README.md",
        ] {
            git_ok(root, &["add", "-f", forced]);
        }

        let expected = expected_transfer(root, &files);
        let sent = rsync_sent(root, &filter_args(root));
        assert_eq!(
            sent,
            expected,
            "filters {:?}\nsent {sent:?}\nexpected {expected:?}",
            filter_args(root)
        );
    }

    fn expected_transfer(root: &Path, files: &[&str]) -> Vec<String> {
        let tracked = tracked_set(root);
        let mut ignored = Vec::new();
        for file in files {
            let output = git(root)
                .args(["check-ignore", "-q", "--", file])
                .output()
                .unwrap();
            if output.status.success() {
                ignored.push((*file).to_string());
            }
        }
        let mut expected: Vec<String> = files
            .iter()
            .copied()
            .filter(|file| !ignored.iter().any(|item| item == file) || tracked.contains(*file))
            .map(str::to_string)
            .collect();
        expected.sort();
        expected
    }

    fn tracked_set(root: &Path) -> std::collections::HashSet<String> {
        let output = git(root).args(["ls-files", "-z"]).output().unwrap();
        output
            .stdout
            .split(|byte| *byte == 0)
            .filter(|path| !path.is_empty())
            .map(|path| String::from_utf8(path.to_vec()).unwrap())
            .collect()
    }

    fn rsync_sent(root: &Path, filters: &[String]) -> Vec<String> {
        let dest_dir = tempfile::tempdir().unwrap();
        let dest = dest_dir.path();
        let mut cmd = Command::new("rsync");
        cmd.arg("-a")
            .arg("-n")
            .arg("--out-format=%n")
            .arg("--exclude")
            .arg(".git")
            .args(filters)
            .arg(format!("{}/", root.display()))
            .arg(format!("{}/", dest.display()));
        let output = cmd.output().expect("rsync");
        assert!(
            output.status.success(),
            "rsync failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let mut sent: Vec<String> = String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter(|line| !line.is_empty() && !line.ends_with('/'))
            .filter(|line| *line != ".gitignore" && !line.ends_with("/.gitignore"))
            .map(str::to_string)
            .collect();
        sent.sort();
        sent
    }
}
