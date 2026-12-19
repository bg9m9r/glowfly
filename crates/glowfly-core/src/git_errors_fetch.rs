//! Local remote-tracking ref locks and the case collision found by gitcli/fetch_lock.

use super::{Cause, from_remote, lock_path, meaningful};

/// Job output carries the verified remote and both names (tabs cannot occur in refs).
pub(crate) const CASE_BRANCHES: &str = "Glowfly: case collision\t";

pub(crate) fn tracking_lock(output: &str) -> Option<(&str, String)> {
    meaningful(output).filter(|l| !from_remote(l)).find_map(|line| {
        let (_, rest) = line.split_once("cannot lock ref '")?;
        let (name, _) = rest.split_once("': Unable to create '")?;
        name.starts_with("refs/remotes/").then_some((name, lock_path(line)?))
    })
}

pub(super) fn cause(output: &str) -> Option<Cause> {
    let (_, path) = tracking_lock(output)?;
    if let Some(names) = output.lines().find_map(|l| l.strip_prefix(CASE_BRANCHES))
        && let [remote, first, second] = names.split('\t').collect::<Vec<_>>().as_slice()
    {
        return Some(Cause::BranchCase { remote: remote.to_string(), first: first.to_string(), second: second.to_string() });
    }
    Some(Cause::RefLocked { path })
}
