//! Staging, committing, git commands (push, pull, branch…), and auto-fetch; reverts are in update/revert.rs. Jobs start in
//! update/jobs.rs, re-exported here.

use crate::effect::FilesEffect;
use crate::effect::{Effect, LocalOp, SeenLines, UndoResult};
use crate::msg::{JobMsg, StageMsg};
use crate::state::branches::force_dest::ForceDest;
use crate::state::branches::plain_push;
use crate::state::trust::Created;
use crate::state::{AppState, CommitDraft};
use glowfly_core::gitcli::args;
use glowfly_core::repo::{DiffTarget, HunkOp, Snapshot};
use std::time::{Duration, Instant};

pub(super) use super::jobs::{JobSpec, Started, begin_job, busy, start_job};

pub(super) fn stage(st: &mut AppState, msg: StageMsg, now: Instant, fx: &mut Vec<Effect>) {
    match msg {
        StageMsg::StageFile(p) => {
            // Staging a conflicted file marks it resolved: checked for markers first.
            if st.snap.as_ref().is_some_and(|s| s.unstaged.iter().any(|f| f.status == '!' && f.path == p)) {
                super::conflict_files::mark_resolved(st, vec![p], fx);
                return;
            }
            // Marking a file resolved while the merge tool has it open stages the markers.
            if !super::conflict::in_tool(st, &p) {
                let paths = vec![p.clone()];
                if local(st, LocalOp::StageFile(p), fx) == Started::Now {
                    super::wip_list::stage_sent(st, false, &paths);
                }
            }
        }
        StageMsg::UnstageFile(p) => {
            let paths = vec![p];
            super::wip_list::stage_sent(st, true, &paths);
            let _ = local(st, LocalOp::UnstagePaths(paths), fx);
        }
        StageMsg::StagePaths(paths) => super::stage_folder::stage_paths(st, paths, fx),
        StageMsg::UnstagePaths(paths) => super::stage_folder::unstage_paths(st, paths, now, fx),
        StageMsg::StageAll => {
            // Staging a conflicted file marks it resolved, markers and all, so that is done
            // file by file in the conflict view. A toast, not the log: Ctrl+Shift+S sends this.
            if st.snap.as_ref().is_some_and(|s| s.unstaged.iter().any(|f| f.status == '!')) {
                st.toast(false, "Resolve the conflicted files in the conflict view before staging everything.", now);
                return;
            }
            let _ = local(st, LocalOp::StageAll, fx);
        }
        StageMsg::UnstageAll => super::stage_folder::unstage_all(st, now, fx),
        StageMsg::StageFolder(p) => super::stage_folder::stage(st, p, now, fx),
        StageMsg::UnstageFolder(p) => super::stage_folder::unstage(st, p, now, fx),
        StageMsg::DiscardFile(path) => {
            // `git restore` writes the file, so filters and attributes apply.
            if super::git_env::allows(st, glowfly_core::git_version::Feature::Restore, now) {
                let _ = local(st, LocalOp::DiscardFile(path), fx);
            }
        }
        StageMsg::Hunk { op, path, index, generation } => {
            // The index counts hunks in the diff the user saw. If that diff has been reloaded,
            // replaced, or a reload is still on its way, the index may name a different hunk.
            if st.hunk_ops_gen() != Some(generation) {
                st.log(false, "The diff changed before the hunk operation ran, so nothing was changed. Try again on the updated diff.");
                return;
            }
            // Core refuses the operation unless git still produces this hunk at `index`.
            let Some(expected) = st.session.diff.view.as_ref().and_then(|(_, d)| d.hunks.get(index)).cloned() else { return };
            // Its hunks are stale from now until the reload that follows the operation lands.
            st.session.diff.generation += 1;
            // Toggling the whitespace filter reloads the diff, so `generation` matched this one.
            let ignore_whitespace = st.settings.diff_ignore_whitespace;
            let _ = local(st, LocalOp::Hunk { op, path, index, expected, ignore_whitespace }, fx);
        }
        StageMsg::ApplyLines(op) => apply_lines(st, op, fx),
        StageMsg::RevertHunk { index, generation } => super::revert::hunk(st, index, generation, fx),
        StageMsg::RevertLines => super::revert::lines(st, fx),
        StageMsg::RevertFile(target) => super::revert::file(st, target, fx),
        StageMsg::Reverted { path, what, result, undo } => super::revert::done(st, path, what, result, undo, now, fx),
        StageMsg::LocalOpFailed { error, undo } => super::local_done::failed(st, error, undo, now, fx),
        StageMsg::LocalOpDone(result) => super::local_done::done(st, result, now, fx),
    }
}

pub(super) fn job(st: &mut AppState, msg: JobMsg, now: Instant, fx: &mut Vec<Effect>) {
    match msg {
        JobMsg::Git { label, cmds } => super::git_job::run(st, label, cmds, None, None, fx),
        JobMsg::Journaled { label, cmd, op, expect } => super::git_job::run(st, label, vec![cmd], Some(op), expect, fx),
        JobMsg::Abort { label, args, keep } => super::op_progress::abort(st, label, args, keep, now, fx),
        JobMsg::Push { force } => push(st, force, fx),
        JobMsg::Deepen(how) => super::shallow::deepen(st, how, fx),
        JobMsg::DeepenNow(how) => super::shallow::deepen_now(st, how, fx),
        JobMsg::Retry(r) => super::job_retry::run(st, *r, now, fx),
        JobMsg::Cancel => super::job_stop::cancel(st, fx),
        JobMsg::Stopped { output, undo } => super::job_stop::stopped(st, output, undo, now, fx),
        m @ (JobMsg::Step(_) | JobMsg::Progress(_)) => super::job_stop::live(st, m),
        JobMsg::Undo => super::undo::run(st, false, now, fx),
        JobMsg::Redo => super::undo::run(st, true, now, fx),
        JobMsg::UndoWith { redo, action, opts } => super::undo::run_with(st, redo, *action, opts, fx),
        JobMsg::PickDone { ok, output, undo, result } => super::pick_done::finished(st, ok, output, undo, result, now, fx),
        JobMsg::FailCheckPassed { output, undo } => {
            super::patch::already_applied(st);
            job(st, JobMsg::JobDone { ok: false, output, undo }, now, fx);
        }
        JobMsg::JobDone { ok, output, undo } => {
            // A download started from a waiting pane reads its view again.
            super::partial_content::job_done(st, ok, &output, fx);
            let flow = super::gitflow_finish::headline(st, ok, &output);
            // Always called so a stale pending tag job or patch apply is cleared.
            let tag = super::tags::headline(st, ok, &output);
            let patch = super::patch::headline(st, ok, &output);
            let stash = super::stash_push::headline(st, ok, &output);
            let unstaged = super::stash::headline(st, ok, &output);
            let cleanup = super::pull_request::cleanup::headline(st, ok, &output);
            let (checkout, warn) = super::tag_checkout::headline(st, ok).map_or((None, None), |(t, w)| (Some(t), w));
            let rename = super::branch_sync::headline(st, ok, &output);
            let kept = super::undo::stash_headline(st, &undo);
            let remote_back = super::undo_offers::headline(st, &undo).or_else(|| super::ref_renames::headline(st, &undo));
            let inside = super::submodule_inside::headline(st, ok);
            let headline =
                kept.or(remote_back).or(flow).or(tag).or(patch).or(stash).or(unstaged).or(checkout).or(cleanup).or(rename).or(inside);
            let refused = (!ok).then(|| super::op_progress::refused(&output)).flatten();
            let back = super::branch_checkout_back::ended(st, ok, &output);
            finish_job(st, ok, output, headline.clone(), undo, now, fx);
            if let Some(reason) = refused {
                super::op_progress::offer_plain(st, &reason);
            }
            if let Some(p) = warn {
                super::tag_checkout::warned(st, p, fx);
            }
            // Toasts fade after a few seconds; the log keeps what a stopped Finish left to do.
            if let (false, Some(h)) = (ok, headline) {
                st.log(false, h);
            }
            super::branch_checkout_back::then(st, back, now, fx);
        }
    }
}

/// Stages, unstages or discards the selected diff lines, when the selection belongs to the
/// diff on screen and `op` fits it (stage or discard unstaged lines, unstage staged ones).
/// Discarding every line of an untracked file discards the file, as its Discard does.
fn apply_lines(st: &mut AppState, op: HunkOp, fx: &mut Vec<Effect>) {
    let Some((target, diff)) = &st.session.diff.view else { return };
    let sel = &st.cues.diff_lines;
    let fits =
        matches!((target, op), (DiffTarget::Unstaged(_), HunkOp::Stage | HunkOp::Discard) | (DiffTarget::Staged(_), HunkOp::Unstage));
    if sel.is_empty() || sel.target.as_ref() != Some(target) || !fits {
        return;
    }
    if let Some(why) = st.line_ops_blocked() {
        st.log(false, why);
        return;
    }
    // Like hunk operations: line indexes are only good for the diff on screen.
    if st.hunk_ops_gen().is_none() {
        st.log(false, "The diff changed before the line operation ran, so nothing was changed. Try again on the updated diff.");
        return;
    }
    let Some(expected) = diff.hunks.get(st.cues.diff_lines.hunk).cloned() else { return };
    let path = target.path().to_owned();
    let whole = op == HunkOp::Discard
        && diff.hunks.len() == 1
        && super::work_files_delete::every_line_untracked(st, &path, &expected, &st.cues.diff_lines.lines);
    let sel = std::mem::take(&mut st.cues.diff_lines);
    // Its hunks are stale from now until the reload that follows the operation lands.
    st.session.diff.generation += 1;
    let lines = sel.lines.into_iter().collect();
    let ignore_whitespace = st.settings.diff_ignore_whitespace;
    if whole {
        // Every line of an untracked file: it goes the way Discard of the file goes, trash and undo.
        let raw = st.session.diff.raw.unwrap_or_else(git2::Oid::zero);
        let seen = Some(Box::new(SeenLines { expected, lines, raw, ignore_whitespace }));
        return super::work_files_delete::discard_seen(st, path, seen, fx);
    }
    let _ = local(st, LocalOp::Lines { op, path, hunk: sel.hunk, expected, lines, ignore_whitespace }, fx);
}

/// Sends the local op `op` for the active repository through the trust gate
/// (update/file_trust.rs): one that starts git waits for the trust prompt while git is held
/// there (`Started::Held`), so only `Started::Now` means it is on its way.
pub(super) fn local(st: &mut AppState, op: LocalOp, fx: &mut Vec<Effect>) -> Started {
    let Some(workdir) = st.workdir() else { return Started::No };
    super::file_trust::push(st, FilesEffect::LocalOp { workdir, op }, fx)
}

/// The remote to push a new branch to: origin if present, else the first remote.
pub(super) fn default_remote(snap: &Snapshot) -> Option<String> {
    crate::state::branches::default_remote(snap)
}

/// The toolbar's Push: Publish (`push -u` to the default remote) without an upstream, else a
/// plain `git push`, which git sends where its config says (`plain_push`). Nothing runs when
/// git would refuse it; a configured push remote that is missing is passed over for an
/// explicit push to the upstream's remote.
pub(super) fn push(st: &mut AppState, force: bool, fx: &mut Vec<Effect>) {
    let Some(snap) = &st.snap else { return };
    let Some(branch) = snap.head_branch.clone() else {
        st.log(false, "Push is not available in detached HEAD.");
        return;
    };
    let has_upstream = snap.head_info().is_some_and(|b| b.upstream.is_some());
    if force {
        return super::branch_push::force_head(st, fx);
    }
    let mut cmd = args(&["push"]);
    if !has_upstream {
        let Some(remote) = default_remote(snap) else {
            // Nowhere to push yet: offer to create the repository on GitHub.
            super::publish::open(st, fx);
            return;
        };
        cmd.extend(["-u".to_owned(), "--".to_owned(), remote, branch]);
    } else if let Some(b) = snap.head_info().filter(|b| plain_push::resolved(b).is_some()) {
        if let Some(why) = plain_push::refused(st.settings.lang(), b) {
            st.log(false, why);
            return;
        }
        if let Some(explicit) = plain_push::resolved(b).filter(|p| p.missing.is_some()).and_then(|p| p.explicit_cmd(&branch)) {
            cmd = explicit;
        }
    }
    start_job(st, JobSpec::new("Push".into(), vec![cmd]), fx);
}

/// A force push of `branch` to `d` (`state/branches/force_dest.rs`) that only replaces that
/// ref if it still is where the snapshot last saw it (or still doesn't exist): bare
/// `--force-with-lease` compares against the remote-tracking ref, which background fetches keep
/// moving, so it would overwrite commits the user never saw. With `if_includes` (git 2.30 or
/// newer), `--force-if-includes` also requires that tip to be in `branch`'s reflog.
pub(super) fn force_push_cmd(branch: &str, d: &ForceDest, if_includes: bool) -> Vec<String> {
    let expect = d.seen.map(|o| o.to_string()).unwrap_or_default();
    let mut cmd = args(&["push", &format!("--force-with-lease={}:{expect}", d.dest_ref)]);
    if if_includes {
        cmd.push("--force-if-includes".into());
    }
    if d.set_upstream {
        cmd.push("-u".into());
    }
    cmd.extend(["--".to_owned(), d.remote.clone(), format!("refs/heads/{branch}:{}", d.dest_ref)]);
    cmd
}

/// The active job ended: logs it as a run and toasts it (update/logs_runs.rs), closes the credential prompts it left, updates the undo history of the
/// tab it ran in, and refreshes that tab if it is still active.
pub fn finish_job(
    st: &mut AppState,
    ok: bool,
    output: String,
    headline: Option<String>,
    undo: Option<UndoResult>,
    now: Instant,
    fx: &mut Vec<Effect>,
) {
    let Some(mut job) = st.job.take() else { return };
    // Cancelled from the status bar, and the runner stopped it (update/job_stop.rs).
    let cancelled = st.job_stop.take().is_some_and(|s| s.stopped);
    super::prefs_job_save::job_ended(st, &job, ok, cancelled, &output);
    let stash_retry = super::auto_stash::take_retry(st, &job);
    // Trust passed on to what the job made opens `then_open` itself, once it is recorded.
    let took_open = super::trust_inherit::job_ended(st, &job.label, ok, job.then_open.as_ref().map(|(p, _)| p.as_path()), fx);
    let fetch = st.sign_in.fetching.take();
    if let Some(run) = &fetch {
        super::sign_in::job_finished(st, run, job.workdir.as_deref(), ok, &output);
    }
    let then_pr = job.then_pr.take();
    // A clone's sign-ins are for a remote no open repository has yet: saved with the global and
    // system git config (outside any repository), not the active tab's.
    let sign_in_cwd = if matches!(job.then_open, Some((_, Created::Clone))) { None } else { job.workdir.as_deref() };
    // A cancelled or timed-out credential prompt explains a failure better than git's output.
    let headline = super::askpass::job_finished(st, ok, cancelled, &job.label, sign_in_cwd, &output, fx).or(headline);
    match headline {
        Some(h) if cancelled => super::logs_runs::job_cancelled(st, &job, &output, h, now),
        headline => {
            let entry = super::logs_runs::job_ended(st, &job, ok, &output, headline, stash_retry, now, fx);
            // Git may report only one error for several remotes. Keep the warning
            // until each covered remote has refreshed, even if the user changed tabs.
            if !ok
                && !cancelled
                && let Some(run) = fetch.filter(|r| r.auto)
                && let Some(i) = st.tab_showing(&run.workdir)
                && job.workdir.as_deref().is_some_and(|w| st.tabs[i].is(w))
            {
                for (name, _) in run.remotes {
                    st.tabs[i].fetch_failures.insert(name, entry);
                }
            }
        }
    }
    // The user may have switched tabs while the job ran.
    let here = match (job.workdir.as_deref(), st.workdir()) {
        (Some(a), Some(b)) => glowfly_core::paths::same_spelling(a, &b),
        (a, b) => a.is_none() && b.is_none(),
    };
    // Pull's tooltip says when the repository last fetched; other tabs read FETCH_HEAD on load.
    let fetched = st.cues.now;
    if ok
        && job.fetches
        && here
        && let Some(snap) = st.snap.as_mut()
    {
        snap.fetched_at = Some(fetched);
    }
    let reopen = super::conflict::after_undo(&undo, ok);
    super::stack::job_finished(st, ok && !job.quiet, here, &undo, now);
    super::ref_renames::job_finished(st, &job, ok, here, &undo, fx);
    super::undo::finished(st, &job, ok, undo, here);
    super::auto_stash::job_finished(st, &job, fx);
    if here && let Some((p, open_closed)) = reopen {
        super::conflict::reopen_after_undo(st, p, open_closed, fx);
    }
    super::submodule_inside::job_finished(st, &job.label, ok, fx);
    super::submodule_batch::job_finished(st, &job.label, job.workdir.as_deref(), ok, here, fx);
    if job.then_link {
        super::deep_link_open::fetched(st, ok, here, fx);
    }
    if ok {
        if job.clear_commit {
            if here {
                st.session.draft = CommitDraft::default();
            } else if let Some(parked) =
                job.workdir.as_deref().and_then(|w| st.tabs.iter_mut().find(|t| t.is(w))).and_then(|t| t.parked.as_mut())
            {
                parked.session.draft = CommitDraft::default();
            }
        }
        if let Some((p, how)) = job.then_open {
            super::trust::created(st, &p, how, &output);
            if !took_open {
                super::tabs::open(st, p, fx);
            }
            return;
        }
    }
    if !here {
        if ok && job.then_push {
            st.log(true, "Push after committing was skipped: that repository's tab is no longer active.");
        }
        if ok && job.then_continue {
            let text = st.settings.lang().tr("commit.continue_skipped.log");
            st.log(true, text);
        }
        super::push_pr::job_finished(st, then_pr, ok, false, fx);
        return; // that tab refreshes when it is selected again
    }
    super::notify::fetched(st, &job.label, job.quiet, ok);
    super::refs_check::after_job(st, &job, now, fx);
    super::lfs::job_finished(st, &job.label, ok, job.quiet, fx);
    // Pushes and branch changes affect pull requests; auto-fetch uses the normal interval.
    if !job.quiet {
        super::forge::refresh(st, true, false, now, fx);
    }
    super::push_pr::job_finished(st, then_pr, ok, true, fx);
    // Push after committing, from the snapshot before the commit: the upstream is unchanged.
    if ok && job.then_push {
        push(st, false, fx);
    }
    // Amend (or Commit) and continue, at a rebase stopped to edit.
    if ok && job.then_continue {
        let resume = crate::msg::Msg::Rebase(crate::msg::RebaseMsg::Resume(glowfly_core::rebase::Resume::Continue));
        fx.extend(super::update_sealed(st, resume, now));
    }
}

/// The last line of a job's output that isn't a command echo.
pub(super) fn last_line(output: &str) -> &str {
    output.lines().rfind(|l| !l.starts_with("$ ")).unwrap_or("")
}

/// Background fetch on the interval from Preferences > General.
pub(super) fn auto_fetch(st: &mut AppState, now: Instant, fx: &mut Vec<Effect>) {
    let minutes = st.settings.auto_fetch_minutes;
    // Held until the user trusts a repository whose config or hooks run programs.
    if minutes == 0 || st.snap.as_ref().is_none_or(|s| s.remotes.is_empty()) || st.job.is_some() || !st.runs_git_unasked() {
        return;
    }
    if now.duration_since(st.last_fetch) < Duration::from_secs(minutes as u64 * 60) {
        return;
    }
    st.last_fetch = now;
    // Remotes that need a sign-in are skipped (update/sign_in.rs).
    let Some((cmd, _)) = super::sign_in::auto_fetch_cmd(st) else { return };
    start_job(st, JobSpec { quiet: true, ..JobSpec::new(super::notify::AUTO_FETCH.into(), vec![cmd]) }, fx);
}
