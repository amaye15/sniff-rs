//! `sniff-rs graph hook install|uninstall [DIR] [OUT] [--dry-run]`: a
//! marked block in the git hooks `post-commit`, `post-merge` and
//! `post-checkout` that builds the graph of DIR again, in the background,
//! after git changed the files.
//!
//! The block runs `sniff-rs` by name, so an upgrade of the program does
//! not break it. It never makes git fail and never makes git wait: the
//! build runs under `nohup` in the background, its output goes to
//! `OUT/hook.log`, and every command of the block ends in success.

use super::*;
use std::process::Command;

/// The first line of the block.
pub(crate) const BEGIN: &str = "# sniff-rs:begin";
/// The last line of the block.
pub(crate) const END: &str = "# sniff-rs:end";

/// The hooks that get the block: after a commit, a merge (`git pull`)
/// and a checkout of a branch.
pub(crate) const HOOKS: [&str; 3] = ["post-commit", "post-merge", "post-checkout"];

pub(crate) const GRAPH_HOOK_HELP_TEXT: &str = r#"sniff-rs graph hook - build the graph again after each commit, merge and checkout

USAGE:
    sniff-rs graph hook install [DIR] [OUT] [--dry-run]
    sniff-rs graph hook uninstall [DIR] [--dry-run]

    install adds a block to the git hooks post-commit, post-merge and
    post-checkout of the repository that holds DIR (default: the current
    folder). After git changes the files, the block runs

      sniff-rs graph DIR OUT

    in the background with nohup, so git does not wait for it. The run
    uses the cache, so it reads only the files that changed. Its output
    goes to OUT/hook.log (the last run only). post-checkout runs it only
    when a branch is checked out, not when files are. DIR and OUT are
    written into the block as absolute paths; OUT defaults to
    <DIR>.graph beside DIR, as for sniff-rs graph.

    The block runs sniff-rs by name, so it must be on the PATH of git.
    When it is not, the block writes one line to OUT/hook.log and does
    nothing else. The block never makes a git command fail.

    The hooks folder comes from git rev-parse --git-path hooks, so
    core.hooksPath and linked worktrees are respected. This needs git.
    A missing hook is made (#!/bin/sh). An existing hook gets the block at
    its end, and must be a shell script: its first line is a #! line that
    runs sh, bash or zsh. Otherwise nothing is changed. Each hook holds
    one block: a second install replaces it.

    uninstall removes the block. A hook that holds nothing else but its #!
    line is deleted. Both commands can run again with no harm.

    A folder named hook is graphed as sniff-rs graph ./hook.

ARGS:
    install | uninstall     What to do
    [DIR]                   The folder to graph (default: .)
    [OUT]                   Where the graph is written (default:
                            <DIR>.graph beside DIR)

OPTIONS:
        --dry-run               Print what would change, and change
                                nothing
    -h, --help                  Print this help
"#;

/// `sniff-rs graph hook ...`.
pub(crate) fn run(raw: &[String]) -> Result<()> {
    let mut dry_run = false;
    let mut positionals: Vec<&str> = Vec::new();
    for arg in raw {
        match arg.as_str() {
            "-h" | "--help" => {
                print!("{GRAPH_HOOK_HELP_TEXT}");
                std::process::exit(0);
            }
            "--dry-run" => dry_run = true,
            a if a.starts_with("--") => {
                bail!("unrecognized flag {a} (see sniff-rs graph hook --help)")
            }
            a => positionals.push(a),
        }
    }
    let Some((&action, rest)) = positionals.split_first() else {
        bail!("graph hook needs install or uninstall (see sniff-rs graph hook --help)");
    };
    let dir = PathBuf::from(rest.first().copied().unwrap_or("."));
    match action {
        "install" => {
            if rest.len() > 2 {
                bail!("expected graph hook install [DIR] [OUT]");
            }
            let out = rest.get(1).map(PathBuf::from);
            install(&dir, out.as_deref(), dry_run)
        }
        "uninstall" => {
            if rest.len() > 1 {
                bail!("expected graph hook uninstall [DIR]");
            }
            uninstall(&dir, dry_run)
        }
        other => bail!("unknown graph hook action {other:?} (expected install or uninstall)"),
    }
}

/// The text of `git -C dir ARGS`, without the line end.
fn git_text(dir: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .map_err(|e| anyhow!("graph hook needs git, and git did not run: {e}"))?;
    if !out.status.success() {
        bail!(
            "git {} in {dir:?} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let text = String::from_utf8(out.stdout)
        .map_err(|_| anyhow!("git {} gave a path that is not UTF-8", args.join(" ")))?;
    Ok(text.trim_end_matches(['\n', '\r']).to_string())
}

/// The hooks folder of the repository that holds `dir`, by
/// `git rev-parse --git-path hooks` (which follows `core.hooksPath` and
/// linked worktrees). git runs at the top of the work tree, where a
/// relative `core.hooksPath` starts and where git runs hooks.
pub(crate) fn hooks_dir(dir: &Path) -> Result<PathBuf> {
    if !dir.is_dir() {
        bail!("{dir:?} is not a folder");
    }
    let top = PathBuf::from(git_text(dir, &["rev-parse", "--show-toplevel"])?);
    let hooks = PathBuf::from(git_text(&top, &["rev-parse", "--git-path", "hooks"])?);
    Ok(if hooks.is_absolute() {
        hooks
    } else {
        top.join(hooks)
    })
}

/// `text` quoted for `sh`: in single quotes, with each `'` as `'\''`.
pub(crate) fn sh_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// A path as the block writes it: absolute, UTF-8, and with `/` on
/// Windows too (git for Windows runs hooks with its own `sh`).
fn block_path(path: &Path) -> Result<String> {
    let text = path
        .to_str()
        .ok_or_else(|| anyhow!("{path:?} is not a UTF-8 path, which a hook cannot hold"))?;
    // `fs::canonicalize` on Windows gives `\\?\C:\...`; sh wants `C:/...`.
    let text = if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else {
        text.strip_prefix(r"\\?\").unwrap_or(text).to_string()
    };
    Ok(if cfg!(windows) {
        text.replace('\\', "/")
    } else {
        text
    })
}

/// The block for one hook, which runs `sniff-rs graph DIR OUT`.
pub(crate) fn block(hook: &str, dir: &str, out: &str) -> String {
    let (d, o) = (sh_quote(dir), sh_quote(out));
    let log = sh_quote(&format!("{out}/hook.log"));
    let body = format!(
        "if command -v sniff-rs >/dev/null 2>&1; then\n  \
         ( unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE; mkdir -p {o} && nohup sniff-rs graph {d} {o} >{log} 2>&1 & ) || true\n\
         else\n  \
         ( mkdir -p {o} && echo \"sniff-rs was not found on PATH, so the graph was not built\" >>{log} ) 2>/dev/null || true\n\
         fi\n"
    );
    let mut s = String::new();
    s.push_str(BEGIN);
    s.push('\n');
    s.push_str(
        "# Builds the knowledge graph again in the background; the last run's\n\
         # output is in hook.log. \"sniff-rs graph hook uninstall\" removes this.\n",
    );
    if hook == "post-checkout" {
        s.push_str("# Only after a branch checkout (the third argument is 1).\n");
        s.push_str("if [ \"$3\" = 1 ]; then\n");
        for line in body.lines() {
            s.push_str("  ");
            s.push_str(line);
            s.push('\n');
        }
        s.push_str("fi\n");
    } else {
        s.push_str(&body);
    }
    s.push_str(END);
    s.push('\n');
    s
}

/// Whether the first line of a hook is a `#!` line that runs `sh`,
/// `bash` or `zsh` (directly, or through `env`).
pub(crate) fn is_shell_script(text: &str) -> bool {
    let first = text.lines().next().unwrap_or("").trim_end_matches('\r');
    let Some(rest) = first.strip_prefix("#!") else {
        return false;
    };
    let mut words = rest.split_whitespace();
    let Some(program) = words.next() else {
        return false;
    };
    let base = |p: &str| p.rsplit('/').next().unwrap_or(p).to_string();
    let mut name = base(program);
    if name == "env" {
        // `#!/usr/bin/env bash`, `#!/usr/bin/env -S bash -e`.
        match words.find(|w| !w.starts_with('-')) {
            Some(p) => name = base(p),
            None => return false,
        }
    }
    matches!(name.as_str(), "sh" | "bash" | "zsh")
}

/// Where the block is in `text`: the byte range of its lines, from the
/// start of the `BEGIN` line to the end of the `END` line. `Ok(None)`
/// when there is no block; an error when the markers are damaged (one is
/// missing, or there are two blocks).
pub(crate) fn find_block(text: &str) -> std::result::Result<Option<(usize, usize)>, String> {
    let mut begin: Option<usize> = None;
    let mut found: Option<(usize, usize)> = None;
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        let bare = line.trim_end_matches(['\n', '\r']).trim_end();
        if bare == BEGIN {
            if begin.is_some() || found.is_some() {
                return Err(format!("it holds two {BEGIN} lines"));
            }
            begin = Some(at);
        } else if bare == END {
            match begin.take() {
                Some(b) => found = Some((b, at + line.len())),
                None => return Err(format!("it holds {END} with no {BEGIN} before it")),
            }
        }
        at += line.len();
    }
    if begin.is_some() {
        return Err(format!("it holds {BEGIN} with no {END} after it"));
    }
    Ok(found)
}

/// What install or uninstall does to one hook.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Change {
    /// Write this text to the hook.
    Write(String),
    /// Delete the hook.
    Delete,
    /// Nothing to do.
    Keep,
}

/// The new text of a hook that holds `old` (`None`: there is no hook)
/// with `block` in it, and what that is in words.
pub(crate) fn plan_install(
    old: Option<&str>,
    block: &str,
) -> std::result::Result<(Change, &'static str), String> {
    let Some(old) = old else {
        return Ok((Change::Write(format!("#!/bin/sh\n{block}")), "create"));
    };
    if !is_shell_script(old) {
        return Err(
            "it is not a shell script (its first line is not a #! line that runs sh, bash or zsh)"
                .to_string(),
        );
    }
    match find_block(old)? {
        Some((a, b)) => {
            if &old[a..b] == block {
                Ok((Change::Keep, "keep (the block is there)"))
            } else {
                Ok((
                    Change::Write(format!("{}{block}{}", &old[..a], &old[b..])),
                    "replace the block in",
                ))
            }
        }
        None => {
            let mut text = old.to_string();
            if !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(block);
            Ok((Change::Write(text), "append the block to"))
        }
    }
}

/// The new text of a hook that holds `old` without the block.
pub(crate) fn plan_uninstall(old: &str) -> std::result::Result<(Change, &'static str), String> {
    let Some((a, b)) = find_block(old)? else {
        return Ok((Change::Keep, "keep (no block)"));
    };
    let rest = format!("{}{}", &old[..a], &old[b..]);
    // Only a #! line and blank lines left: the block was all it held.
    let only_shebang = rest
        .lines()
        .enumerate()
        .all(|(i, l)| l.trim().is_empty() || (i == 0 && l.starts_with("#!")));
    if only_shebang {
        Ok((Change::Delete, "delete"))
    } else {
        Ok((Change::Write(rest), "remove the block from"))
    }
}

/// The real file behind a hook that is a symbolic link (a hook manager
/// links hooks to its own scripts): the block goes into that file, and
/// the link stays.
fn hook_target(path: &Path) -> PathBuf {
    match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => fs::canonicalize(path).unwrap_or(path.to_path_buf()),
        _ => path.to_path_buf(),
    }
}

/// Reads a hook: `None` when there is none.
fn read_hook(path: &Path) -> Result<Option<String>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(String::from_utf8(bytes).map_err(|_| {
            anyhow!("{path:?} is not UTF-8 text, so it is not changed")
        })?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::from(e)).with_context(|| format!("failed to read {path:?}")),
    }
}

/// Writes a hook and makes it executable (it keeps the mode bits it had).
fn write_hook(path: &Path, text: &str) -> Result<()> {
    use std::io::Write;
    let before = fs::metadata(path).ok().map(|m| m.permissions());
    write_atomically(path, |out| out.write_all(text.as_bytes()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = before.map_or(0o755, |p| p.mode() & 0o7777) | 0o111;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
            .with_context(|| format!("failed to make {path:?} executable"))?;
    }
    #[cfg(not(unix))]
    let _ = before;
    Ok(())
}

fn install(dir: &Path, out: Option<&Path>, dry_run: bool) -> Result<()> {
    let hooks = hooks_dir(dir)?;
    let dir_abs = fs::canonicalize(dir).with_context(|| format!("failed to resolve {dir:?}"))?;
    let out_abs = match out {
        Some(o) => std::path::absolute(o).with_context(|| format!("failed to resolve {o:?}"))?,
        None => default_graph_dir(dir)?,
    };
    // As sniff-rs graph does it: a folder it did not write is refused.
    if out_abs.exists() {
        let marked = out_abs.join(knowledge_graph::MARKER_FILE).exists();
        let empty = out_abs.is_dir()
            && fs::read_dir(&out_abs)
                .with_context(|| format!("failed to read {out_abs:?}"))?
                .next()
                .is_none();
        if !marked && !empty {
            bail!(
                "{out_abs:?} already exists and wasn't written by sniff-rs graph - name a new or empty folder for OUT"
            );
        }
    }
    let (d, o) = (block_path(&dir_abs)?, block_path(&out_abs)?);
    // Every hook is checked before any is changed.
    let mut plans = Vec::new();
    for hook in HOOKS {
        let path = hook_target(&hooks.join(hook));
        let old = read_hook(&path)?;
        let (change, what) = plan_install(old.as_deref(), &block(hook, &d, &o))
            .map_err(|why| anyhow!("{path:?} is not changed: {why}"))?;
        plans.push((path, change, what));
    }
    for (path, change, what) in &plans {
        if dry_run {
            println!("would {what} {}", path.display());
            continue;
        }
        if let Change::Write(text) = change {
            fs::create_dir_all(&hooks).with_context(|| format!("failed to create {hooks:?}"))?;
            write_hook(path, text)?;
        }
        println!("{} {}", done_word(what), path.display());
    }
    let command = format!("sniff-rs graph {} {}", sh_quote(&d), sh_quote(&o));
    if dry_run {
        println!("the hooks would run: {command}");
    } else {
        println!("the hooks run: {command}");
    }
    Ok(())
}

fn uninstall(dir: &Path, dry_run: bool) -> Result<()> {
    let hooks = hooks_dir(dir)?;
    let mut plans = Vec::new();
    for hook in HOOKS {
        let path = hook_target(&hooks.join(hook));
        let Some(old) = read_hook(&path)? else {
            plans.push((path, Change::Keep, "keep (no hook)"));
            continue;
        };
        let (change, what) =
            plan_uninstall(&old).map_err(|why| anyhow!("{path:?} is not changed: {why}"))?;
        plans.push((path, change, what));
    }
    for (path, change, what) in &plans {
        if dry_run {
            println!("would {what} {}", path.display());
            continue;
        }
        match change {
            Change::Write(text) => write_hook(path, text)?,
            Change::Delete => {
                fs::remove_file(path).with_context(|| format!("failed to delete {path:?}"))?
            }
            Change::Keep => {}
        }
        println!("{} {}", done_word(what), path.display());
    }
    Ok(())
}

/// The past form of a planned change, for the line after it is done.
fn done_word(what: &str) -> String {
    match what {
        "create" => "created".to_string(),
        "delete" => "deleted".to_string(),
        "append the block to" => "appended the block to".to_string(),
        "replace the block in" => "replaced the block in".to_string(),
        "remove the block from" => "removed the block from".to_string(),
        other => other.replace("keep", "kept"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_is_quoted_for_sh() {
        assert_eq!(sh_quote("/a b/c"), "'/a b/c'");
        assert_eq!(sh_quote("it's"), r"'it'\''s'");
        assert_eq!(sh_quote("$HOME `x` \"q\""), "'$HOME `x` \"q\"'");
    }

    #[test]
    fn the_shebang_decides_what_is_a_shell_script() {
        for ok in [
            "#!/bin/sh\n",
            "#!/bin/bash -e\necho\n",
            "#! /bin/zsh\n",
            "#!/usr/bin/env bash\n",
            "#!/usr/bin/env -S sh -e\n",
            "#!/bin/sh\r\n",
        ] {
            assert!(is_shell_script(ok), "{ok:?}");
        }
        for bad in [
            "",
            "echo hi\n",
            "#!/usr/bin/env node\n",
            "#!/usr/bin/python3\n",
            "#!/usr/bin/env\n",
            "#!\n",
            "# not a shebang\n#!/bin/sh\n",
            "#!/bin/dash\n",
        ] {
            assert!(!is_shell_script(bad), "{bad:?}");
        }
    }

    #[test]
    fn install_creates_appends_replaces_and_keeps() {
        let b = block("post-commit", "/d", "/o");
        let (c, what) = plan_install(None, &b).unwrap();
        assert_eq!(what, "create");
        let Change::Write(created) = c else { panic!() };
        assert!(created.starts_with("#!/bin/sh\n# sniff-rs:begin\n"));
        assert!(created.ends_with("# sniff-rs:end\n"));
        // A second install of the same block changes nothing.
        assert_eq!(plan_install(Some(&created), &b).unwrap().0, Change::Keep);
        // A new block replaces the old one, in place.
        let b2 = block("post-commit", "/d2", "/o");
        let old = format!("#!/bin/bash\necho one\n{b}echo two\n");
        let (c, what) = plan_install(Some(&old), &b2).unwrap();
        assert_eq!(what, "replace the block in");
        assert_eq!(
            c,
            Change::Write(format!("#!/bin/bash\necho one\n{b2}echo two\n"))
        );
        // An existing hook with no final newline gets one before the block.
        let (c, what) = plan_install(Some("#!/bin/sh\necho mine"), &b).unwrap();
        assert_eq!(what, "append the block to");
        assert_eq!(c, Change::Write(format!("#!/bin/sh\necho mine\n{b}")));
        // Not a shell script, or a damaged block: refused.
        assert!(plan_install(Some("#!/usr/bin/env node\n"), &b).is_err());
        assert!(plan_install(Some("#!/bin/sh\n# sniff-rs:begin\necho\n"), &b).is_err());
        assert!(plan_install(Some(&format!("#!/bin/sh\n{b}{b}")), &b).is_err());
        assert!(plan_install(Some("#!/bin/sh\n# sniff-rs:end\n"), &b).is_err());
    }

    #[test]
    fn uninstall_removes_the_block_and_deletes_only_an_empty_hook() {
        let b = block("post-merge", "/d", "/o");
        assert_eq!(
            plan_uninstall(&format!("#!/bin/sh\n{b}")).unwrap().0,
            Change::Delete
        );
        assert_eq!(
            plan_uninstall(&format!("#!/bin/sh\n\n{b}\n")).unwrap().0,
            Change::Delete
        );
        let mine = "#!/bin/bash\necho mine\n";
        let (c, what) = plan_uninstall(&format!("{mine}{b}")).unwrap();
        assert_eq!(what, "remove the block from");
        assert_eq!(c, Change::Write(mine.to_string()));
        // Install then uninstall gives the hook back as it was.
        let Change::Write(with) = plan_install(Some(mine), &b).unwrap().0 else {
            panic!()
        };
        assert_eq!(
            plan_uninstall(&with).unwrap().0,
            Change::Write(mine.to_string())
        );
        assert_eq!(plan_uninstall(mine).unwrap().0, Change::Keep);
        assert!(plan_uninstall("#!/bin/sh\n# sniff-rs:begin\n").is_err());
    }

    #[test]
    fn the_block_quotes_its_paths_and_checks_the_branch_flag() {
        let b = block("post-checkout", "/data/it's", "/out dir");
        assert!(
            b.contains(r"sniff-rs graph '/data/it'\''s' '/out dir'"),
            "{b}"
        );
        assert!(b.contains(r#"if [ "$3" = 1 ]; then"#), "{b}");
        assert!(b.contains(">'/out dir/hook.log' 2>&1 &"), "{b}");
        assert!(b.contains("command -v sniff-rs"), "{b}");
        let c = block("post-commit", "/d", "/o");
        assert!(!c.contains("$3"), "{c}");
        // Every line between the markers ends in success.
        assert_eq!(c.matches("|| true").count(), 2, "{c}");
    }

    /// Runs `git ARGS` in `dir`; false when git is missing.
    fn git(dir: &Path, args: &[&str]) -> bool {
        Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .output()
            .is_ok_and(|o| o.status.success())
    }

    #[test]
    fn the_hooks_folder_follows_core_hookspath_and_worktrees() {
        let tmp = std::env::temp_dir().join(format!("sniff-rs-hookdir-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let repo = tmp.join("repo");
        fs::create_dir_all(repo.join("sub/deeper")).unwrap();
        if !git(&repo, &["init", "-q", "."]) {
            eprintln!("git is missing: skipped");
            let _ = fs::remove_dir_all(&tmp);
            return;
        }
        // `hooks_dir` reads the real git configuration: a global
        // core.hooksPath (some people set one) would move every hook.
        let global_hooks = Command::new("git")
            .args(["config", "--global", "core.hooksPath"])
            .output()
            .is_ok_and(|o| o.status.success());
        if global_hooks {
            eprintln!("a global core.hooksPath is set: skipped");
            let _ = fs::remove_dir_all(&tmp);
            return;
        }
        let top = fs::canonicalize(&repo).unwrap();
        let same = |a: &Path, b: &Path| {
            fs::create_dir_all(a).unwrap();
            fs::create_dir_all(b).unwrap();
            fs::canonicalize(a).unwrap() == fs::canonicalize(b).unwrap()
        };
        let plain = top.join(".git").join("hooks");
        assert!(same(&hooks_dir(&repo).unwrap(), &plain));
        assert!(same(&hooks_dir(&repo.join("sub/deeper")).unwrap(), &plain));
        // A relative core.hooksPath starts at the top of the work tree,
        // also when DIR is a subfolder.
        assert!(git(&repo, &["config", "core.hooksPath", "my-hooks"]));
        assert!(same(
            &hooks_dir(&repo.join("sub")).unwrap(),
            &top.join("my-hooks")
        ));
        let abs = tmp.join("shared-hooks");
        assert!(git(
            &repo,
            &["config", "core.hooksPath", abs.to_str().unwrap()]
        ));
        assert!(same(&hooks_dir(&repo.join("sub")).unwrap(), &abs));
        assert!(git(&repo, &["config", "--unset", "core.hooksPath"]));
        // A linked worktree shares the hooks of the main repository.
        assert!(git(
            &repo,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.com",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "init"
            ]
        ));
        let wt = tmp.join("wt");
        assert!(git(&repo, &["worktree", "add", "-q", wt.to_str().unwrap()]));
        assert!(same(&hooks_dir(&wt).unwrap(), &plain));
        // Not in a repository: an error that says so.
        let outside = tmp.join("outside");
        fs::create_dir_all(&outside).unwrap();
        let err = format!("{:?}", hooks_dir(&outside).unwrap_err());
        assert!(err.contains("rev-parse"), "{err}");
        let _ = fs::remove_dir_all(&tmp);
    }
}
