//! Branches read straight off HEAD, and worktrees from git.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;

static BRANCH_CACHE: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);

/// Forget every branch [`branch_for_cwd`] has memoised. A picker lives for a
/// keypress; a shell that links this lives for weeks, and has to expire them.
pub fn clear_branch_cache() {
    *BRANCH_CACHE.lock().unwrap() = None;
}

/// agents.py's `git_branch`: the branch of the repo `cwd` is anywhere inside,
/// found by walking up to the nearest `.git`. `""` when there is none.
/// A detached HEAD gives its first seven characters. Memoised per `cwd`.
pub fn branch_for_cwd(cwd: &str) -> String {
    if cwd.is_empty() {
        return String::new();
    }
    if let Some(cached) = BRANCH_CACHE
        .lock()
        .unwrap()
        .as_ref()
        .and_then(|cache| cache.get(cwd))
    {
        return cached.clone();
    }

    let branch = find_branch(Path::new(cwd));
    BRANCH_CACHE
        .lock()
        .unwrap()
        .get_or_insert_with(HashMap::new)
        .insert(cwd.to_string(), branch.clone());
    branch
}

/// The git directory of the repo `path` is anywhere inside: the nearest
/// `.git` up the tree, followed through a worktree's (or submodule's)
/// `gitdir:` file. A `.git` file that isn't one is skipped, and an unreadable
/// one ends the search, as agents.py has it. Its `HEAD` is the file to watch
/// for branch switches: see [`head_for`].
pub fn git_dir_for(path: &Path) -> Option<PathBuf> {
    for candidate in path.ancestors() {
        let dotgit = candidate.join(".git");
        if dotgit.is_dir() {
            return Some(dotgit);
        }
        if dotgit.is_file() {
            let spec = std::fs::read_to_string(&dotgit).ok()?;
            let spec = spec.trim();
            let (prefix, value) = spec.split_once(':').unwrap_or((spec, ""));
            let value = value.trim();
            if prefix == "gitdir" && !value.is_empty() {
                let dir = PathBuf::from(value);
                return Some(if dir.is_absolute() { dir } else { candidate.join(dir) });
            }
        }
    }
    None
}

/// The `HEAD` that says which branch `path` is on.
pub fn head_for(path: &Path) -> Option<PathBuf> {
    git_dir_for(path).map(|dir| dir.join("HEAD"))
}

fn find_branch(path: &Path) -> String {
    head_for(path)
        .and_then(|head| std::fs::read_to_string(head).ok())
        .map(|head| branch_from_head(&head))
        .unwrap_or_default()
}

/// The branch a `HEAD` file names: the branch, or a detached HEAD's first
/// seven characters; `""` for an empty one.
pub fn branch_from_head(head: &str) -> String {
    let head = head.trim();
    match head.strip_prefix("ref: refs/heads/") {
        Some(branch) => branch.to_string(),
        None => head.chars().take(7).collect(),
    }
}

/// The session picker's `git_branch`: only `<path>/.git` itself is looked at,
/// with no walk up the parents. None when there is no repo there or HEAD is
/// empty. Not memoised.
pub fn branch_at(path: Option<&str>) -> Option<String> {
    let path = path.filter(|p| !p.is_empty())?;
    let root = expand_user(path);
    let mut git_dir = root.join(".git");

    if git_dir.is_file() {
        let pointer = std::fs::read_to_string(&git_dir).ok()?;
        let resolved = pointer.trim().strip_prefix("gitdir:")?.trim();
        let dir = PathBuf::from(resolved);
        git_dir = if dir.is_absolute() {
            dir
        } else {
            let joined = root.join(dir);
            std::fs::canonicalize(&joined).unwrap_or(joined)
        };
    }

    let head = std::fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let head = head.trim();
    if let Some(branch) = head.strip_prefix("ref: refs/heads/") {
        return Some(branch.to_string());
    }
    (!head.is_empty()).then(|| head.chars().take(7).collect())
}

/// `Path.expanduser()` for the `~` and `~/…` forms.
pub fn expand_user(path: &str) -> PathBuf {
    if path == "~" {
        return home();
    }
    match path.strip_prefix("~/") {
        Some(rest) => home().join(rest),
        None => PathBuf::from(path),
    }
}

pub fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// Lines of a command's output, or nothing if it can't be run, fails, or
/// takes longer than five seconds.
pub fn read_lines(program: &str, args: &[&str]) -> Vec<String> {
    let Ok(mut child) = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return Vec::new();
    };

    // A five-second ceiling, as subprocess.run(timeout=5) gives. The output is
    // read on a thread so a chatty child can't block on a full pipe while we
    // wait on it.
    let mut stdout = child.stdout.take();
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(out) = stdout.as_mut() {
            let _ = std::io::Read::read_to_end(out, &mut buf);
        }
        buf
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let output = reader.join().unwrap_or_default();
    match status {
        Some(status) if status.success() => crate::py::splitlines(&String::from_utf8_lossy(&output))
            .into_iter()
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

/// `(path, branch)` for every worktree of the repo at `directory`, the main
/// one first. Empty when it isn't a repo.
pub fn worktrees(directory: &str) -> Vec<(String, String)> {
    let mut entries = Vec::new();
    let mut path = String::new();
    let mut branch = String::new();
    for line in read_lines(
        "git",
        &["-C", directory, "worktree", "list", "--porcelain"],
    ) {
        if let Some(rest) = line.strip_prefix("worktree ") {
            path = rest.to_string();
            branch.clear();
        } else if let Some(rest) = line.strip_prefix("branch ") {
            branch = rest.strip_prefix("refs/heads/").unwrap_or(rest).to_string();
        } else if line.starts_with("detached") {
            branch = "detached".into();
        } else if line.is_empty() && !path.is_empty() {
            entries.push((std::mem::take(&mut path), branch.clone()));
        }
    }
    if !path.is_empty() {
        entries.push((path, branch));
    }
    entries
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn head_parsing() {
        assert_eq!(branch_from_head("ref: refs/heads/feat/x"), "feat/x");
        assert_eq!(branch_from_head("0123456789abcdef"), "0123456");
    }
}
