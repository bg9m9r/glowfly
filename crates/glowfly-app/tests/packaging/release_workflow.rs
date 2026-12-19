//! The Release workflow (.github/workflows/release.yml) and release-please's config, read line by
//! line: a release is created as a draft with its tag pushed at once, every job that uploads a
//! file runs before the one job that publishes it, the `release` environment's approval stays on
//! the prepare job and the checksums job (which needs its minisign key), and SHA256SUMS is signed
//! and its signature uploaded. With release immutability on, a published release's files can't
//! change, so nothing may upload after publishing (docs/RELEASING.md). And only the Installers
//! workflow's builds trust the committed minisign test key (installer-check).

use std::path::Path;

fn workspace_file(rel: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(rel);
    // A Windows checkout may have CRLF line endings.
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("reading {}: {e}", path.display())).replace("\r\n", "\n")
}

/// The workflow's jobs in order, as (name, the job's lines).
fn jobs(workflow: &str) -> Vec<(String, String)> {
    let body = workflow.split_once("\njobs:\n").map(|(_, b)| b).expect("a jobs: key");
    let mut out: Vec<(String, String)> = Vec::new();
    for line in body.lines() {
        let job = line.strip_prefix("  ").filter(|l| !l.starts_with(' ') && !l.starts_with('#'));
        match job.and_then(|l| l.strip_suffix(':')) {
            Some(name) => out.push((name.to_owned(), String::new())),
            None => {
                if let Some((_, text)) = out.last_mut() {
                    text.push_str(line);
                    text.push('\n');
                }
            }
        }
    }
    out
}

/// The job's `needs:` list.
fn needs(job: &str) -> Vec<String> {
    let line = job.lines().find_map(|l| l.trim().strip_prefix("needs: ")).unwrap_or("");
    line.trim_matches(|c| c == '[' || c == ']').split(',').map(|n| n.trim().to_owned()).filter(|n| !n.is_empty()).collect()
}

#[test]
fn release_please_creates_a_draft_and_pushes_its_tag() {
    let config = workspace_file("release-please-config.json");
    let lines: Vec<&str> = config.lines().map(str::trim).collect();
    assert!(lines.contains(&"\"draft\": true,"), "release-please creates the release as a draft");
    // Without the tag, the next release pull request can't find this release.
    assert!(lines.contains(&"\"force-tag-creation\": true,"), "the draft's tag is pushed at once");
    assert!(!config.contains("\"prerelease\""), "a 0.x version would make every release a pre-release");
}

#[test]
fn every_upload_comes_before_the_one_publish() {
    let workflow = workspace_file(".github/workflows/release.yml");
    let jobs = jobs(&workflow);
    let names: Vec<&str> = jobs.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["release-please", "prepare", "build", "flatpak", "checksums", "manifests", "publish"]);
    let (_, publish) = jobs.last().unwrap();
    assert_eq!(needs(publish), ["prepare", "build", "flatpak", "checksums", "manifests"]);
    for job in ["build", "flatpak", "checksums", "manifests"] {
        assert!(publish.contains(&format!("needs.{job}.result == 'success'")), "publish waits for {job} to succeed");
    }
    assert!(publish.contains("needs.prepare.outputs.draft == 'true'"), "a release published before the run is left as it is");
    assert!(publish.contains("bash scripts/release-publish.sh \"$TAG\" \"$RELEASE_ID\""));
    for (name, job) in &jobs {
        if job.contains("gh release upload") {
            assert!(needs(publish).contains(name), "{name} uploads, so publish must need it");
        }
        // Only the scripts publish or create releases, so nothing goes out before its files.
        for call in ["gh release create", "--draft=false", "draft=false"] {
            assert!(name == "publish" || !job.contains(call), "{name} has {call}");
        }
    }
}

#[test]
fn the_approval_stays_on_prepare_which_finds_the_draft() {
    let workflow = workspace_file(".github/workflows/release.yml");
    let jobs = jobs(&workflow);
    let gated: Vec<&str> = jobs.iter().filter(|(_, j)| j.contains("\n    environment:")).map(|(n, _)| n.as_str()).collect();
    // The approval before anything is built, and the checksums job, for the signing key.
    assert_eq!(gated, ["prepare", "checksums"], "only these jobs reach the release environment");
    let (_, prepare) = jobs.iter().find(|(n, _)| n == "prepare").unwrap();
    assert!(prepare.contains("      name: release\n"));
    let draft = prepare.find("bash scripts/release-draft.sh \"$TAG\"").expect("prepare finds or creates the draft");
    let header = prepare.find("bash scripts/release-notes-header.sh \"$TAG\"").expect("prepare puts the header on");
    assert!(draft < header, "the header goes on the draft");
    for out in ["tag:", "release-id:", "draft:"] {
        assert!(prepare.contains(&format!("      {out} ${{{{ steps.")), "prepare outputs {out}");
    }
    // Every job after prepare needs it and runs only when it succeeded, that is, was approved:
    // `!cancelled()` alone would also run a job after a rejected or failed prepare.
    for (name, job) in &jobs {
        if name != "release-please" && name != "prepare" {
            assert!(needs(job).first().map(String::as_str) == Some("prepare"), "{name} needs prepare");
            let cond = condition(job);
            assert!(cond.contains("needs.prepare.result == 'success'"), "{name}'s if: requires prepare's success: {cond}");
            assert!(cond.starts_with("${{ !cancelled() && "), "{name}'s if: {cond}");
            assert!(!cond.contains("||"), "{name}'s if: has an alternative that could skip the gate: {cond}");
        }
    }
}

/// The job's `if:` expression, joined from a `>-` block over several lines.
fn condition(job: &str) -> String {
    let mut lines = job.lines().skip_while(|l| !l.starts_with("    if: "));
    let first = lines.next().and_then(|l| l.strip_prefix("    if: ")).unwrap_or("");
    if first != ">-" {
        return first.to_owned();
    }
    let block: Vec<&str> = lines.take_while(|l| l.starts_with("      ")).map(str::trim).collect();
    block.join(" ")
}

#[test]
fn the_publish_script_marks_pre_releases_and_checks_the_files() {
    let script = workspace_file("scripts/release-publish.sh");
    assert!(script.contains(r#"if [[ "$tag" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]]; then prerelease=false; else prerelease=true; fi"#));
    assert!(script.contains("latest=\"$(make_latest \"$tag\" \"${newest:+v$newest}\")\"\n"), "an older version never becomes the latest");
    assert!(script.contains("-F draft=false -F prerelease=\"$prerelease\""));
    assert!(script.contains("-f make_latest=\"$latest\""));
    assert!(script.contains("check \"$tag\" \"$work/SHA256SUMS\" \"$work/assets\"\n"), "the files are checked before publishing");
    // scripts/release-publish-check-test.sh tests the check itself; Installers runs and lints it.
    let installers = workspace_file(".github/workflows/installers.yml");
    assert!(installers.contains("run: bash scripts/release-publish-check-test.sh\n"));
    for s in ["scripts/release-draft.sh", "scripts/release-publish.sh", "scripts/release-publish-check-test.sh"] {
        assert!(installers.contains(&format!(" {s}")), "Installers shellchecks {s}");
    }
    // The manifests use the same test for a pre-release.
    let manifests = workspace_file("scripts/fill-manifests.sh");
    assert!(manifests.contains(r#"if ! [[ "$tag" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]]; then"#));
}

#[test]
fn release_checks_windows_archives_before_signing() {
    let workflow = workspace_file(".github/workflows/release.yml");
    let jobs = jobs(&workflow);
    let (_, build) = jobs.iter().find(|(n, _)| n == "build").unwrap();
    let check = build.split_once("Check the licence files (Windows)").unwrap().1.split_once("- name:").unwrap().0;
    for required in ["Expand-Archive", "LICENSE-MIT", "LICENSE-APACHE", "THIRD-PARTY-NOTICES.md", "$packed.Hash -ne $source.Hash"] {
        assert!(check.contains(required), "missing {required}");
    }
    let (_, sums) = jobs.iter().find(|(n, _)| n == "checksums").unwrap();
    for job in ["build", "flatpak"] {
        assert!(condition(sums).contains(&format!("needs.{job}.result == 'success'")));
    }
}

#[test]
fn sha256sums_never_lists_itself() {
    let workflow = workspace_file(".github/workflows/release.yml");
    let jobs = jobs(&workflow);
    let (_, sums) = jobs.iter().find(|(n, _)| n == "checksums").unwrap();
    assert!(sums.contains("(cd dist && sha256sum -- *) | sort -k2 > \"$RUNNER_TEMP/SHA256SUMS\"\n"), "written outside dist");
    assert!(sums.contains("mv \"$RUNNER_TEMP/SHA256SUMS\" dist/SHA256SUMS\n"));
}

#[test]
fn sha256sums_is_signed_with_the_release_key_and_uploaded() {
    let workflow = workspace_file(".github/workflows/release.yml");
    let jobs = jobs(&workflow);
    let (_, sums) = jobs.iter().find(|(n, _)| n == "checksums").unwrap();
    assert!(sums.contains("\n    environment: release\n"), "the secret is the release environment's");
    let at = |needle: &str| sums.find(needle).unwrap_or_else(|| panic!("the checksums job has {needle:?}"));
    let written = at("mv \"$RUNNER_TEMP/SHA256SUMS\" dist/SHA256SUMS\n");
    let install = at("run: bash scripts/install-minisign.sh \"$RUNNER_TEMP/minisign\"\n");
    let signed = at("- name: Sign SHA256SUMS\n");
    let attest = at("uses: actions/attest-build-provenance@");
    let upload = at(
        "gh release upload \"$TAG\" dist/SHA256SUMS \"$RUNNER_TEMP/SHA256SUMS.minisig\" \"$RUNNER_TEMP/glowfly-$TAG.intoto.jsonl\" --clobber\n",
    );
    assert!(written < install && install < signed && signed < attest && attest < upload, "write, install, sign, attest, upload");
    // The signing step: the secret through env (never `${{ }}` in the script), into a file only
    // this user reads, removed after signing; the signature checked with the project's public key.
    let step = &sums[signed..attest];
    assert!(step.contains("        env:\n          MINISIGN_SECRET_KEY: ${{ secrets.MINISIGN_SECRET_KEY }}\n"));
    let script = step.split_once("        run: |\n").map(|(_, s)| s).expect("a run block");
    assert!(!script.contains("${{"), "nothing interpolated into the script");
    for line in [
        r#"key="$RUNNER_TEMP/minisign.key""#,
        r#"trap 'rm -f "$key"' EXIT"#,
        r#"(umask 077 && printf '%s\n' "$MINISIGN_SECRET_KEY" > "$key")"#,
        r#""$RUNNER_TEMP/minisign/minisign" -S -s "$key" -m dist/SHA256SUMS -x "$RUNNER_TEMP/SHA256SUMS.minisig" -t "Glowfly $TAG: SHA256SUMS""#,
        r#"rm -f "$key""#,
        r#""$RUNNER_TEMP/minisign/minisign" -V -p packaging/glowfly-minisign.pub -m dist/SHA256SUMS -x "$RUNNER_TEMP/SHA256SUMS.minisig""#,
    ] {
        assert!(script.lines().any(|l| l.trim() == line), "the signing step runs {line}");
    }
    assert!(!script.contains("echo \"$MINISIGN_SECRET_KEY") && !script.contains("cat \"$key"), "the key is never printed");
    // The signature is written outside dist, so the attestation over dist/* leaves it out.
    assert!(sums.contains("          subject-path: dist/*\n"));
    assert!(!sums.contains("dist/SHA256SUMS.minisig"));
    // minisign itself comes from its author's release, checked against a pinned digest.
    let install = workspace_file("scripts/install-minisign.sh");
    assert!(install.contains("echo \"$sha256  $tarball\" | sha256sum -c --quiet -\n"));
    assert!(install.lines().any(|l| l.strip_prefix("sha256=").is_some_and(|h| h.len() == 64)));
    let pwsh = workspace_file("scripts/install-minisign.ps1");
    assert!(pwsh.contains("if ($got -ne $sha256) { throw"));
    // And the publish job's check refuses a draft without it.
    assert!(workspace_file("scripts/release-publish.sh").contains(r#"if (!("SHA256SUMS.minisig" in digest))"#));
}

#[test]
fn only_the_installers_builds_trust_the_test_key() {
    let installers = workspace_file(".github/workflows/installers.yml");
    let builds: Vec<&str> = installers.lines().filter(|l| l.contains("cargo build")).collect();
    assert_eq!(builds.len(), 2, "the Windows and Linux builds: {builds:?}");
    for line in builds {
        assert!(line.contains("-p glowfly --features installer-check"), "the installer checks sign feeds with the test key: {line}");
    }
    // A release build trusts only the release keys.
    assert!(!workspace_file(".github/workflows/release.yml").contains("installer-check"), "release.yml");
    assert!(!workspace_file("packaging/flatpak/io.github.bg9m9r.glowfly.yml").contains("installer-check"), "the Flatpak manifest");
    let check = workspace_file("scripts/update-feed-check.ps1");
    assert!(check.contains("--features installer-check"), "update-feed-check.ps1 names the feature it needs");
    for case in ["Start-Case 'unsigned'", "Start-Case 'bad-signature'"] {
        assert!(check.contains(case), "update-feed-check.ps1 keeps {case}");
    }
}
