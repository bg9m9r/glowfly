//! A failed fetch may have raced another fetch, or two remote branches may share one
//! lock on a case-insensitive volume. Check the advertised heads only after a ref lock.
use super::{BACKGROUND, GitOutput, Stop, args, raw_with, subcommand};
use crate::git_errors::fetch::{CASE_BRANCHES, tracking_lock};
use std::path::Path;
use std::time::Duration;

/// Retry only the fetch itself, once. Keep the last attempt's result so a successful
/// retry leaves no failure and a different failure gets its own explanation.
pub(super) fn run(cwd: &Path, cmd: &[String], stop: Option<&Stop>, mut attempt: impl FnMut() -> GitOutput) -> GitOutput {
    let mut out = attempt();
    if out.ok || out.stopped || out.timed_out || subcommand(cmd) != Some("fetch") {
        return out;
    }
    let Some((reference, _)) = tracking_lock(&out.stderr) else { return out };
    out.fetch_contended = true;
    // A multi-remote fetch can also have a rejected sign-in. Do not repeat that attempt.
    if crate::auth_failure::need(&out.stderr).is_some() || crate::auth_failure::host_key_changed(&out.stderr) {
        return out;
    }
    let stop = stop.cloned().unwrap_or_default();
    if let Some((remote, branch)) = source(cwd, cmd, reference)
        && let Some(other) = collision(cwd, &remote, &branch, &stop)
    {
        out.stderr.push_str(&format!("\n{CASE_BRANCHES}{remote}\t{branch}\t{other}\n"));
        return out;
    }
    if !stop.requested() {
        std::thread::sleep(Duration::from_millis(250));
    }
    if stop.requested() {
        out.stopped = true;
        return out;
    }
    let mut retry = attempt();
    retry.fetch_contended = true;
    retry
}

/// Map the destination back through a configured fetch refspec. Never use a string
/// from stderr as a URL, or query a different remote just because it has similar refs.
fn source(cwd: &Path, cmd: &[String], reference: &str) -> Option<(String, String)> {
    let repo = git2::Repository::open(cwd).ok()?;
    let remotes = repo.remotes().ok()?;
    let rest = &cmd[cmd.iter().position(|a| a == "fetch")? + 1..];
    let all = rest.iter().any(|a| a == "--all");
    let multiple = rest.iter().any(|a| a == "--multiple");
    let names = rest.iter().filter(|a| !a.starts_with('-'));
    let mut matches = remotes.iter().flatten().filter_map(|name| {
        if !all && !multiple && names.clone().next().is_some_and(|n| n != name) {
            return None;
        }
        if multiple && !names.clone().any(|n| n == name) {
            return None;
        }
        let remote = repo.find_remote(name).ok()?;
        let spec = remote.refspecs().find(|s| s.direction() == git2::Direction::Fetch && s.dst_matches(reference))?;
        let src = spec.rtransform(reference).ok()?;
        Some((name.to_owned(), src.as_str()?.strip_prefix("refs/heads/")?.to_owned()))
    });
    let found = matches.next()?;
    matches.next().is_none().then_some(found)
}

fn collision(cwd: &Path, remote: &str, branch: &str, stop: &Stop) -> Option<String> {
    let cmd = args(&["ls-remote", "--heads", "--", remote]);
    let (out, bytes) =
        raw_with(&crate::git_program::program(), cwd, &cmd, "", BACKGROUND, Some(Duration::from_secs(15)), Some((stop, &mut |_| {})));
    if !out.ok {
        return None;
    }
    let folded = branch.to_lowercase();
    let mut exact = false;
    let mut other = None;
    for line in bytes.split(|&b| b == b'\n') {
        let Some((_, name)) = std::str::from_utf8(line).ok().and_then(|s| s.split_once("\trefs/heads/")) else { continue };
        if name == branch {
            exact = true;
        } else if name.to_lowercase() == folded {
            other = Some(name.to_owned());
        }
    }
    other.filter(|_| exact)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git_errors::{Cause, classify};
    use crate::testutil::with_origin;
    use std::fs;

    const LOCK: &str = "error: cannot lock ref 'refs/remotes/origin/feature/x': Unable to create 'C:/o'neil/.git/refs/remotes/origin/feature/x.lock': File exists.";

    #[test]
    fn only_a_local_tracking_lock_retries_once() {
        let failed = |line: &str| GitOutput { stderr: line.into(), ..GitOutput::default() };
        let cwd = Path::new(".");
        for (cmd, line) in [
            ("push", LOCK.to_owned()),
            ("fetch", format!("{LOCK}\nfatal: Authentication failed for 'https://example.com/'")),
            ("fetch", format!("remote: {LOCK}")),
            ("fetch", LOCK.replace("refs/remotes/", "refs/heads/")),
            ("fetch", "fatal: Unable to create '/tmp/r/.git/index.lock': File exists.".into()),
        ] {
            let mut calls = 0;
            run(cwd, &args(&[cmd]), None, || {
                calls += 1;
                failed(&line)
            });
            assert_eq!(calls, 1);
        }
        let (work, bare) = with_origin("fetch-retry");
        let cmd = args(&["fetch", "--all"]);
        let mut calls = 0;
        let out = run(&work, &cmd, None, || {
            calls += 1;
            failed(LOCK)
        });
        assert_eq!(calls, 2);
        assert_eq!(classify(&out.stderr), Some(Cause::RefLocked { path: "C:/o'neil/.git/refs/remotes/origin/feature/x.lock".into() }));
        let mut results = [failed(LOCK), GitOutput { ok: true, ..GitOutput::default() }].into_iter();
        assert!(run(&work, &cmd, None, || results.next().unwrap()).ok);
        let stop = Stop::new();
        stop.stop();
        let cancelled = run(&work, &cmd, Some(&stop), || failed(LOCK));
        assert!(cancelled.stopped && cancelled.fetch_contended);
        let mut results = [failed(LOCK), GitOutput { stopped: true, ..GitOutput::default() }].into_iter();
        let retry = run(&work, &cmd, None, || results.next().unwrap());
        assert!(retry.stopped && retry.fetch_contended);
        let _ = fs::remove_dir_all(work);
        let _ = fs::remove_dir_all(bare);
    }

    #[test]
    fn remote_advertises_both_spellings_even_on_a_case_insensitive_disk() {
        let (work, bare) = with_origin("fetch-case");
        let id = git2::Repository::open_bare(&bare).unwrap().refname_to_id("refs/heads/main").unwrap();
        // Packed refs can represent both names on every platform.
        fs::write(bare.join("packed-refs"), format!("{id} refs/heads/Feature/x\n{id} refs/heads/feature/x\n")).unwrap();
        let mut calls = 0;
        let out = run(&work, &args(&["fetch", "--all", "--prune"]), None, || {
            calls += 1;
            GitOutput { stderr: LOCK.into(), ..GitOutput::default() }
        });
        assert_eq!(calls, 1, "{out:?}");
        assert_eq!(
            classify(&out.stderr),
            Some(Cause::BranchCase { remote: "origin".into(), first: "feature/x".into(), second: "Feature/x".into() })
        );
        // Hold a real lock so git itself emits the error on case-sensitive volumes too.
        let lock = work.join(".git/refs/remotes/origin/feature/x.lock");
        fs::create_dir_all(lock.parent().unwrap()).unwrap();
        fs::write(&lock, "").unwrap();
        let out = super::super::output_until(&work, &args(&["fetch", "--all"]), "", BACKGROUND, &Stop::new());
        assert!(!out.ok && matches!(classify(&out.stderr), Some(Cause::BranchCase { .. })), "{out:?}");
        assert!(lock.exists());
        let _ = fs::remove_dir_all(work);
        let _ = fs::remove_dir_all(bare);
    }
}
