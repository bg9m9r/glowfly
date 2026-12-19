//! Finished jobs in the activity log: each is logged as a run (its label, a one-line summary
//! and how long it took), a loud failure opens its row and keeps its fix, which the panel's
//! button and the failure toast's share (`LogsMsg::Fix`; a fix that asks first is taken only when
//! its confirmation's button runs, `LogsMsg::RunFix`); the panel's rows fold open and closed
//! in update/logs_filter.rs. A run's text has git's line-ending warnings folded into one line
//! (glowfly_core::crlf_warnings). `stamp` times the active job from the end of the `update` that
//! started it.

use super::job_errors;
use crate::effect::{Effect, NoteKind};
use crate::logs::LogsMsg;
use crate::msg::{JobMsg, Msg};
use crate::state::activity_rows::is_routine_label;
use crate::state::auto_stash::StashRetry;
use crate::state::logs::EntryId;
use crate::state::trust::Created;
use crate::state::{AppState, RunningJob, ToastAction};
use glowfly_core::logs::{RunInfo, last_message};
use std::path::Path;
use std::time::Instant;

/// The repository a finished job's toast is named for (`AppState::toast_in`): the job's own;
/// none for a clone or an init, which makes a repository and belongs to no tab.
fn toast_repo(job: &RunningJob) -> Option<&Path> {
    let makes = matches!(job.then_open, Some((_, Created::Clone | Created::Init)));
    job.workdir.as_deref().filter(|_| !makes)
}

/// Remembers when the active job started: the first `update` that ends with it running. A job
/// held for the trust prompt isn't running, so it is timed from its release.
pub(super) fn stamp(st: &mut AppState, now: Instant) {
    st.logs.job_started = st.job.as_ref().map(|_| st.logs.job_started.unwrap_or(now));
}

/// Logs the job that just ended as a run and toasts it (`headline`; for a failure without one,
/// git's cause in plain words with its fix, update/job_errors.rs; else "<label> succeeded" /
/// "<label> failed: <reason>"). A quiet job (auto-fetch) is only logged.
#[allow(clippy::too_many_arguments)]
pub(super) fn job_ended(
    st: &mut AppState,
    job: &RunningJob,
    ok: bool,
    output: &str,
    headline: Option<String>,
    stash_retry: Option<StashRetry>,
    now: Instant,
    fx: &mut Vec<Effect>,
) -> EntryId {
    let took_ms = st.logs.job_started.take().map(|s| u64::try_from(now.saturating_duration_since(s).as_millis()).unwrap_or(u64::MAX));
    let status = if ok { "done" } else { "FAILED" };
    let t = st.settings.lang();
    // What the log shows; git's own words are classified as it wrote them.
    let shown = folded(t, output);
    let text = format!("{} {status}\n{shown}", job.label);
    let run = |summary| RunInfo { title: job.label.clone(), summary, took_ms, routine: is_routine_label(&job.label) };
    let repo = job.workdir.as_deref();
    let again = super::job_retry::take(st, job, output);
    if job.quiet {
        let explained = (!ok).then(|| job_errors::explain(st, job, stash_retry, None, output)).flatten();
        let summary = explained.map_or_else(|| last_message(&shown), |e| e.text);
        let id = st.log_run_in(repo, ok, text, run(summary), false);
        // A persistent auto-fetch lock can be cleared from Activity without a recurring toast.
        if !ok
            && let Some(retry) = again
            && super::lock_file::check_after(job, id, output, fx)
        {
            st.logs.keep_fix(id, super::job_retry::button(t, &retry));
        }
        return id;
    }
    // A commit shows in the graph: no toast for it.
    if ok && headline.is_none() && super::sync_voice::shown_in_graph(&job.label) {
        let summary = last_message(&shown);
        let id = st.log_run_in(repo, ok, text, run(summary), false);
        st.logs.recount = None;
        return id;
    }
    // A push or pull says what it did: a brief toast unless Confirm pushes and pulls is off.
    if headline.is_none()
        && let Some(said) = super::sync_voice::headline(st, job, ok, output)
    {
        // The desktop note has its own setting (Desktop notifications), so it stays either way.
        super::notify::desktop(st, NoteKind::Job, &said, repo, fx);
        if st.settings.confirm_push_pull {
            st.toast_brief(said.clone(), now);
        }
        let id = st.log_run_in(repo, ok, text, run(said), st.settings.confirm_push_pull);
        st.logs.recount = None;
        return id;
    }
    let explained = (!ok && headline.is_none()).then(|| job_errors::explain(st, job, stash_retry, again.as_ref(), output)).flatten();
    let summary = match (&headline, &explained) {
        (Some(h), _) => h.clone(),
        (None, Some(e)) => e.text.clone(),
        (None, None) => last_message(&shown),
    };
    let conflicts = explained.as_ref().and_then(|e| e.conflicts.clone());
    let tls = explained.as_ref().and_then(|e| e.tls);
    let (headline, fix, alt) = match (headline, explained) {
        (Some(h), _) => (h, (!ok).then(|| super::job_retry::after_headline(t, again.as_ref(), output)).flatten(), None),
        (None, Some(e)) => (e.text, e.fix, e.alt),
        (None, None) => (job_errors::default_headline(t, &job.label, ok, output), None, None),
    };
    super::notify::desktop(st, NoteKind::Job, &headline, repo, fx);
    // Pushed first, so a failure's announcement gives this toast its Details.
    st.toast_in(toast_repo(job), ok, headline, now);
    let id = st.log_run_in(repo, ok, text, run(summary), true);
    if !ok {
        st.logs.open.insert(id);
    }
    // A certificate or revocation failure's Details show the TLS settings git used.
    if let Some(f) = tls {
        super::tls_fix::read_after(job, id, output, f, fx);
    }
    // A conflicts toast before this one keeps the count it has.
    st.logs.recount = None;
    if let Some((named, unsure)) = conflicts {
        super::conflict_count::expect(st, job, id, named, unsure);
    }
    if let Some(f) = fix {
        let retrying = matches!(*f.msg, Msg::Job(JobMsg::Retry(_)));
        keep_fixes(st, id, f, alt);
        // A lock file in the way may be offered for deleting, once the runner has looked.
        if retrying {
            super::lock_file::check_after(job, id, output, fx);
        }
    }
    id
}

/// Keeps `fix` (and `alt` beside it) as run `id`'s fixes and gives the failure toast just
/// pushed their buttons.
fn keep_fixes(st: &mut AppState, id: EntryId, fix: ToastAction, alt: Option<ToastAction>) {
    let Some(alt) = alt else {
        let proxy = st.logs.keep_fix(id, fix);
        return st.set_last_toast_action(proxy);
    };
    // `offer_first` puts the fix before the one kept so far.
    st.logs.keep_fix(id, alt);
    if let Some((main, second)) = st.logs.offer_first(id, fix) {
        st.set_last_toast_action(main);
        if let Some(t) = st.newest_toast_mut() {
            t.alt = Some(second);
        }
    }
}

/// Logs the job the user cancelled as a run ("<label> cancelled", summary "Cancelled") with a
/// plain toast (`headline`): not a failure, so no desktop note and its row stays folded.
pub(super) fn job_cancelled(st: &mut AppState, job: &RunningJob, output: &str, headline: String, now: Instant) {
    let took_ms = st.logs.job_started.take().map(|s| u64::try_from(now.saturating_duration_since(s).as_millis()).unwrap_or(u64::MAX));
    let text = format!("{} cancelled\n{}", job.label, folded(st.settings.lang(), output));
    let run = RunInfo { title: job.label.clone(), summary: "Cancelled".to_owned(), took_ms, routine: is_routine_label(&job.label) };
    if !job.quiet {
        st.toast_in(toast_repo(job), true, headline, now);
        st.logs.recount = None;
    }
    st.log_run_in(job.workdir.as_deref(), true, text, run, false);
}

/// `output` with git's line-ending warnings folded into one line that says how many there were.
fn folded(t: glowfly_core::i18n::Lang, output: &str) -> String {
    glowfly_core::crlf_warnings::fold(output, |n| t.trn("logs.crlf_folded", n, &[])).into_owned()
}

/// Whether `action` is a toast button that runs one of run `id`'s fixes.
pub(super) fn is_proxy(action: Option<&ToastAction>, id: EntryId) -> bool {
    action.is_some_and(|a| matches!(*a.msg, Msg::Logs(LogsMsg::Fix(i) | LogsMsg::AltFix(i)) if i == id))
}

/// Run `id`'s fix, or with `alt` its second fix, while it is kept.
fn kept(st: &AppState, id: EntryId, alt: bool) -> Option<&ToastAction> {
    if alt { st.logs.alt_fix(id) } else { st.logs.fix(id) }
}

/// Whether a fix's message asks first: a confirmation whose button runs the fix's step.
fn asks_first(msg: &Msg) -> bool {
    matches!(msg, Msg::Confirm { .. } | Msg::ConfirmDanger { .. })
}

/// The confirmation `msg` asks, with `then` in place of its step (title, body, button and
/// acknowledgement as they are); None for a fix that runs at once.
fn asking(msg: &Msg, then: Msg) -> Option<Msg> {
    match msg {
        Msg::Confirm { title, body, button, .. } => {
            Some(Msg::Confirm { title: title.clone(), body: body.clone(), button: button.clone(), then: Box::new(then) })
        }
        Msg::ConfirmDanger { title, body, button, ack, .. } => Some(Msg::ConfirmDanger {
            title: title.clone(),
            body: body.clone(),
            button: button.clone(),
            ack: ack.clone(),
            then: Box::new(then),
        }),
        _ => None,
    }
}

/// Whether run `id`'s fix may run now (`notify::may_run`), checked on a stand-in so a refusal
/// leaves it kept.
fn may_run_fix(st: &mut AppState, id: EntryId, alt: bool, now: Instant) -> bool {
    let Some(f) = kept(st, id, alt) else { return false };
    let probe = ToastAction { label: f.label.clone(), msg: Box::new(Msg::Logs(LogsMsg::Fix(id))), workdir: f.workdir.clone() };
    super::notify::may_run(st, &probe, now)
}

/// Removes every toast offering one of run `id`'s fixes.
fn drop_toasts(st: &mut AppState, id: EntryId) {
    st.toasts.retain(|t| ![&t.action, &t.alt, &t.details].iter().any(|a| is_proxy(a.as_ref(), id)));
}

/// The run and fix behind toast button `action` when it is a fix proxy (`Fix` / `AltFix`) whose
/// kept fix asks first: its toast stays up while it asks (update/notify.rs).
pub(super) fn asking_proxy(st: &AppState, action: Option<&ToastAction>) -> Option<(EntryId, bool)> {
    let (id, alt) = match action.map(|a| &*a.msg) {
        Some(Msg::Logs(LogsMsg::Fix(i))) => (*i, false),
        Some(Msg::Logs(LogsMsg::AltFix(i))) => (*i, true),
        _ => return None,
    };
    kept(st, id, alt).is_some_and(|f| asks_first(&f.msg)).then_some((id, alt))
}

/// Runs run `id`'s fix (with `alt`, its second fix) once, while its repository is the active
/// tab (else a toast says to switch back and the fix is kept). The other fix and the failure
/// toast offering them go too. A fix that asks first only opens its confirmation, its button
/// wrapped in `LogsMsg::RunFix`: Cancel or Esc leaves both fixes and the toast.
pub(super) fn fix(st: &mut AppState, id: EntryId, alt: bool, now: Instant, fx: &mut Vec<Effect>) {
    if !may_run_fix(st, id, alt, now) {
        return;
    }
    let ask = kept(st, id, alt).and_then(|f| asking(&f.msg, Msg::Logs(LogsMsg::RunFix { id, alt })));
    if let Some(ask) = ask {
        return fx.extend(super::update_sealed(st, ask, now));
    }
    let Some(action) = st.logs.take_fix(id, alt) else { return };
    drop_toasts(st, id);
    super::notify::run_action(st, action, now, fx);
}

/// `LogsMsg::RunFix`: the confirmation of run `id`'s fix was accepted. Takes both fixes and
/// their toast, then runs the step its confirmation holds. Nothing runs once the fix is gone or
/// no longer asks first; outside its tab it is kept, as `fix` keeps it.
pub(super) fn confirmed(st: &mut AppState, id: EntryId, alt: bool, now: Instant, fx: &mut Vec<Effect>) {
    if !kept(st, id, alt).is_some_and(|f| asks_first(&f.msg)) || !may_run_fix(st, id, alt, now) {
        return;
    }
    let Some(ToastAction { label, msg, workdir }) = st.logs.take_fix(id, alt) else { return };
    drop_toasts(st, id);
    let (Msg::Confirm { then, .. } | Msg::ConfirmDanger { then, .. }) = *msg else { return };
    super::notify::run_action(st, ToastAction { label, msg: then, workdir }, now, fx);
}
