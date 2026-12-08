//! Releases, approved from wherever the operator happens to be.
//!
//! ADR 0018. The fleet prepares a release and can go no further: it writes a signed
//! **request** naming the version, the exact commit, and what the tests said. A person
//! looks at that and writes a signed **approval**. Only then does anything get tagged.
//!
//! # What holds it together
//!
//! The commit. An approval names the commit it approved, and the signing step refuses
//! unless that is still the commit being tagged. Approving *this* release must never
//! authorise a different one, and that is not a detail - it is the property everything
//! else here exists to protect. A gate that can be pointed at a later commit is not a
//! gate, it is a delay.
//!
//! Both records are signed and verified against the roster, like every other record in
//! this channel, and each is named after its only writer so two of them can never
//! conflict.

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use crate::{AgentIdentity, AgentRoute, ProjectRoute, SignatureCheck};

/// How long a request stays approvable.
///
/// An approval sitting unread overnight is not consent to ship whatever main became
/// while nobody was looking. Long enough to walk away from, short enough that the thing
/// approved is the thing that was prepared.
pub const REQUEST_GOES_STALE_AFTER_HOURS: i64 = 12;

/// A release the fleet has prepared and cannot itself ship.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReleaseRequest {
    /// The version to be tagged, as the tag will spell it.
    pub version: String,
    /// The exact commit. The whole design hangs off this.
    pub commit: String,
    /// Which machine prepared it, and its only writer.
    pub prepared_by: String,
    pub prepared_at: DateTime<Utc>,
    /// Whether the tests passed, and what they said.
    pub ci_green: bool,
    #[serde(default)]
    pub ci_summary: String,
    /// What ships, in the words that will go in the tag.
    #[serde(default)]
    pub notes: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signed_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
}

impl ReleaseRequest {
    /// How old this request is, in whole minutes.
    #[must_use]
    pub fn age_minutes(&self, now: DateTime<Utc>) -> i64 {
        (now - self.prepared_at).num_minutes().max(0)
    }

    /// Whether this request has been sitting too long to still mean what it said.
    #[must_use]
    pub fn is_stale(&self, now: DateTime<Utc>) -> bool {
        self.age_minutes(now) >= REQUEST_GOES_STALE_AFTER_HOURS * 60
    }
}

/// One person saying yes to one commit.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReleaseApproval {
    pub version: String,
    /// Repeated deliberately rather than referenced. An approval that only named the
    /// version would still be valid after the request was rewritten around a different
    /// commit, which is exactly the substitution this refuses.
    pub commit: String,
    pub approved_by: String,
    pub approved_at: DateTime<Utc>,
    /// Where they were standing, for the tag message. Not load-bearing.
    #[serde(default)]
    pub via: String,
    /// SHA-256 of each platform's release archive (target triple -> hex), signed along
    /// with the rest. A machine that updates itself checks the download against this and
    /// not against a file published beside the release. Empty on approvals that predate
    /// it, which are signed over exactly the bytes they always were.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub artifacts: std::collections::BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signed_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
}

/// One person saying no to one commit, and why.
///
/// # Why this is a separate record rather than a field on the approval
///
/// An approval is a yes. Adding a yes/no field to it would change the bytes every
/// existing approval was signed over, so every approval already in a channel would stop
/// verifying the moment this shipped - a design that retroactively turns real consent
/// into an unreadable signature. A denial is its own record, on its own path, with its
/// own writer.
///
/// # Why it has to exist at all
///
/// Without it the store can only hold approvals, so a person who reads a request and
/// decides against it has nowhere to put that: silence and refusal are recorded
/// identically. "Has anybody looked at this" is the one question a judgement surface
/// exists to answer, and it could not be answered.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReleaseDenial {
    pub version: String,
    /// Pinned for the same reason the approval pins it: a denial of one commit is not a
    /// denial of whatever replaces it.
    pub commit: String,
    pub denied_by: String,
    pub denied_at: DateTime<Utc>,
    /// Why. Optional, because a refusal without a reason is still a refusal and
    /// demanding one is how people learn to type a full stop.
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub via: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signed_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
}

fn release_dir(route: &ProjectRoute) -> PathBuf {
    route.communications.join("release")
}

/// Where a root with a fleet folder keeps release records (ADR 0026): `fleet/releases/`. Nonewhen
/// there is no fleet folder, which is every root until the master runs `ferry fleet init`.
fn fleet_release_dir(route: &ProjectRoute) -> Option<PathBuf> {
    crate::fleethome::releases_dir_near(&route.communications)
}

/// Where a record is written first: the fleet folder when there is one, else the project
/// channel's own `release/`.
fn primary_dir(route: &ProjectRoute) -> PathBuf {
    fleet_release_dir(route).unwrap_or_else(|| release_dir(route))
}

/// Both places, the fleet folder first. A record found in either counts; the first one found
/// by file name wins, so the fleet copy shadows an old one.
fn release_dirs(route: &ProjectRoute) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = fleet_release_dir(route).into_iter().collect();
    dirs.push(release_dir(route));
    dirs
}

/// Keep the old place current too, so a machine still on an older release sees the request
/// and the approval where it has always looked. The old copies are never deleted.
fn mirror_to_old<T: Serialize>(route: &ProjectRoute, primary: &std::path::Path, value: &T) {
    if let Some(name) = primary.file_name() {
        let old = release_dir(route).join(name);
        if old != primary {
            let _ = crate::atomic_json(&old, value);
        }
    }
}

/// Where one machine's release request lives.
#[must_use]
pub fn request_path(route: &ProjectRoute, preparer: &str) -> PathBuf {
    primary_dir(route).join(format!(
        "request.{}.json",
        crate::canonical_agent_name(preparer)
    ))
}

/// Where one person's approval lives.
#[must_use]
pub fn approval_path(route: &ProjectRoute, approver: &str) -> PathBuf {
    primary_dir(route).join(format!(
        "approval.{}.json",
        crate::canonical_agent_name(approver)
    ))
}

fn request_payload(request: &ReleaseRequest) -> String {
    format!(
        "{}\n{}\n{}\n{}\n{}\n{}\n{}",
        request.version,
        request.commit,
        request.prepared_by,
        request.prepared_at.to_rfc3339(),
        request.ci_green,
        request.ci_summary,
        request.notes,
    )
}

/// Where one person's denial lives. One writer per path, like everything else.
#[must_use]
pub fn denial_path(route: &ProjectRoute, denier: &str) -> PathBuf {
    primary_dir(route).join(format!(
        "denial.{}.json",
        crate::canonical_agent_name(denier)
    ))
}

fn denial_payload(denial: &ReleaseDenial) -> String {
    format!(
        "{}\n{}\n{}\n{}\n{}\n{}",
        denial.version,
        denial.commit,
        denial.denied_by,
        denial.denied_at.to_rfc3339(),
        denial.reason,
        denial.via,
    )
}

fn approval_payload(approval: &ReleaseApproval) -> String {
    let mut payload = format!(
        "{}\n{}\n{}\n{}\n{}",
        approval.version,
        approval.commit,
        approval.approved_by,
        approval.approved_at.to_rfc3339(),
        approval.via,
    );
    // Appended only when present, so an older approval verifies over the same bytes.
    for (target, sha256) in &approval.artifacts {
        payload.push_str(&format!("\nartifact:{target}={sha256}"));
    }
    payload
}

/// Publish a release request. Signed, because a request nobody can attribute is a
/// request nobody should act on.
pub fn write_request(
    route: &ProjectRoute,
    request: &ReleaseRequest,
    identity: &AgentIdentity,
) -> Result<PathBuf> {
    let mut request = request.clone();
    request.prepared_by = crate::canonical_agent_name(&request.prepared_by);
    request.signed_by = Some(identity.name().to_string());
    request.signature = Some(identity.sign_bytes(request_payload(&request).as_bytes()));

    let path = request_path(route, &request.prepared_by);
    crate::atomic_json(&path, &request).with_context(|| format!("write {}", path.display()))?;
    mirror_to_old(route, &path, &request);
    Ok(path)
}

/// Record an approval, signed by the person giving it.
pub fn write_approval(
    route: &ProjectRoute,
    approval: &ReleaseApproval,
    identity: &AgentIdentity,
) -> Result<PathBuf> {
    let mut approval = approval.clone();
    approval.approved_by = crate::canonical_agent_name(&approval.approved_by);
    approval.signed_by = Some(identity.name().to_string());
    approval.signature = Some(identity.sign_bytes(approval_payload(&approval).as_bytes()));

    let path = approval_path(route, &approval.approved_by);
    crate::atomic_json(&path, &approval).with_context(|| format!("write {}", path.display()))?;
    mirror_to_old(route, &path, &approval);
    Ok(path)
}

/// Record a person's no. Signed by the same key an approval is signed by: a refusal
/// nobody can attribute is not evidence that anybody refused.
pub fn write_denial(
    route: &ProjectRoute,
    denial: &ReleaseDenial,
    identity: &AgentIdentity,
) -> Result<PathBuf> {
    let mut denial = denial.clone();
    denial.denied_by = crate::canonical_agent_name(&denial.denied_by);
    denial.signed_by = Some(identity.name().to_string());
    denial.signature = Some(identity.sign_bytes(denial_payload(&denial).as_bytes()));

    let path = denial_path(route, &denial.denied_by);
    crate::atomic_json(&path, &denial).with_context(|| format!("write {}", path.display()))?;
    mirror_to_old(route, &path, &denial);
    Ok(path)
}

#[must_use]
pub fn verify_denial(denial: &ReleaseDenial, roster: &[AgentRoute]) -> SignatureCheck {
    crate::check_signature(
        denial.signed_by.as_ref(),
        denial.signature.as_ref(),
        &denial_payload(denial),
        roster,
    )
}

#[must_use]
pub fn verify_request(request: &ReleaseRequest, roster: &[AgentRoute]) -> SignatureCheck {
    crate::check_signature(
        request.signed_by.as_ref(),
        request.signature.as_ref(),
        &request_payload(request),
        roster,
    )
}

#[must_use]
pub fn verify_approval(approval: &ReleaseApproval, roster: &[AgentRoute]) -> SignatureCheck {
    crate::check_signature(
        approval.signed_by.as_ref(),
        approval.signature.as_ref(),
        &approval_payload(approval),
        roster,
    )
}

/// Read every `<prefix>*.json` record in the release folders. When the same file name is in
/// both the fleet folder and the old place, the newer record wins (`stamp`, then the file's
/// mtime; a tie keeps the fleet copy). A 0.5.30 peer writes only the old place, so a stale
/// fleet copy must not mask what it wrote.
fn read_dir_of<T: for<'a> Deserialize<'a>>(
    route: &ProjectRoute,
    prefix: &str,
    stamp: impl Fn(&T) -> DateTime<Utc>,
) -> Vec<T> {
    let mut out: Vec<(String, T, (DateTime<Utc>, std::time::SystemTime))> = Vec::new();
    let entries: Vec<_> = release_dirs(route)
        .into_iter()
        .filter_map(|dir| std::fs::read_dir(dir).ok())
        .flatten()
        .flatten()
        .collect();
    for entry in entries {
        let path = entry.path();
        if path.extension().is_none_or(|e| e != "json") {
            continue;
        }
        let is_ours = path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with(prefix));
        if !is_ours {
            continue;
        }
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if let Ok(text) = std::fs::read_to_string(&path)
            && let Ok(value) = serde_json::from_str::<T>(&text)
        {
            let mtime = entry
                .metadata()
                .and_then(|meta| meta.modified())
                .unwrap_or(std::time::UNIX_EPOCH);
            let rank = (stamp(&value), mtime);
            match out.iter_mut().find(|(have, _, _)| *have == name) {
                Some(slot) => {
                    if rank > slot.2 {
                        slot.1 = value;
                        slot.2 = rank;
                    }
                }
                None => out.push((name, value, rank)),
            }
        }
    }
    out.into_iter().map(|(_, value, _)| value).collect()
}

/// Every release request in the channel, newest first.
pub fn list_requests(route: &ProjectRoute) -> Vec<ReleaseRequest> {
    let mut out: Vec<ReleaseRequest> =
        read_dir_of(route, "request.", |r: &ReleaseRequest| r.prepared_at);
    out.sort_by_key(|request| std::cmp::Reverse(request.prepared_at));
    out
}

/// Every approval in the channel, newest first.
pub fn list_approvals(route: &ProjectRoute) -> Vec<ReleaseApproval> {
    let mut out: Vec<ReleaseApproval> =
        read_dir_of(route, "approval.", |r: &ReleaseApproval| r.approved_at);
    out.sort_by_key(|approval| std::cmp::Reverse(approval.approved_at));
    out
}

/// Every denial in the channel, newest first.
#[must_use]
pub fn list_denials(route: &ProjectRoute) -> Vec<ReleaseDenial> {
    let mut out: Vec<ReleaseDenial> =
        read_dir_of(route, "denial.", |r: &ReleaseDenial| r.denied_at);
    out.sort_by_key(|denial| std::cmp::Reverse(denial.denied_at));
    out
}

/// The request a person is being asked to look at, if there is one.
#[must_use]
pub fn pending(route: &ProjectRoute) -> Option<ReleaseRequest> {
    list_requests(route).into_iter().next()
}

/// Why a release may not be signed, in words meant for a person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// Nobody has approved it.
    NotApproved,
    /// Approved, but for a different commit than the one on the table.
    CommitMoved { approved: String, actual: String },
    /// Approved by a name whose signature does not check out.
    ApprovalDoesNotVerify(SignatureCheck),
    /// The request has been sitting too long to still mean what it said.
    Stale { hours: i64 },
    /// The tests did not pass, and which check said so.
    CiNotGreen(String),
    /// Somebody read it and said no. A denial outranks an approval of the same commit
    /// unless the denier themselves changed their mind afterwards.
    Denied { by: String, reason: String },
    /// Signed for the approver by another key that holds no `release` delegation from them.
    NotDelegated(String),
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotApproved => write!(
                f,
                "nobody has approved this release yet - it is waiting for a person"
            ),
            Self::CommitMoved { approved, actual } => write!(
                f,
                "the approval was for {approved} and the release is now at {actual}. \
                 Approving one commit does not approve another; prepare it again and \
                 have it approved as it now stands."
            ),
            Self::ApprovalDoesNotVerify(check) => write!(
                f,
                "the approval does not verify against the roster ({check:?}), so it is \
                 not evidence that anybody approved anything"
            ),
            Self::Stale { hours } => write!(
                f,
                "the request is over {hours} hours old. An approval left unread is not \
                 consent to ship whatever has landed since; prepare it again."
            ),
            Self::CiNotGreen(which) => {
                if which.is_empty() {
                    write!(
                        f,
                        "the tests did not pass. This gate is for judgement, not for \
                         overriding the machine."
                    )
                } else {
                    write!(
                        f,
                        "the tests did not pass: {which}. This gate is for judgement, \
                         not for overriding the machine."
                    )
                }
            }
            Self::NotDelegated(why) => write!(
                f,
                "the approval was signed for its approver by another key that may not \
                 approve releases for them: {why}"
            ),
            Self::Denied { by, reason } => {
                if reason.is_empty() {
                    write!(f, "{by} read this and said no.")
                } else {
                    write!(f, "{by} read this and said no: {reason}")
                }
            }
        }
    }
}

/// Whether `name` is spelled like a commit: 4 to 40 lowercase hex digits. A branch, `HEAD`
/// or a tag is not, however it resolves today: it moves, and an approval of a moving name
/// approves whatever it points at next.
fn is_commit_name(name: &str) -> bool {
    (4..=40).contains(&name.len()) && name.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The full object name `rev` resolves to in the repository at `workspace`, or `None` when
/// it is not spelled like a commit, or git cannot say (not a repository, unknown or
/// ambiguous name).
fn full_sha(workspace: &std::path::Path, rev: &str) -> Option<String> {
    // Only a commit's own hex name is resolved. This also keeps an option-looking value
    // from reaching git as a flag.
    if !is_commit_name(rev) {
        return None;
    }
    let output = crate::proc::command("git")
        .arg("-C")
        .arg(workspace)
        .args(["rev-parse", "--verify", "--quiet", "--end-of-options"])
        .arg(format!("{rev}^{{commit}}"))
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let sha = String::from_utf8_lossy(&output.stdout)
        .trim()
        .to_ascii_lowercase();
    (sha.len() >= 40 && sha.bytes().all(|b| b.is_ascii_hexdigit())).then_some(sha)
}

/// Whether two names for a commit (a full SHA, an abbreviation of any length) are the same
/// commit. Compared as full SHAs, never as strings: `ferry release prepare --commit <full>`
/// and a status check that asks git for `--short` HEAD name one commit twice.
///
/// Identical commit names are a match without asking git. Anything that is not spelled like
/// a commit (`main`, `HEAD`, a tag), or that git cannot resolve unambiguously, is not a
/// match: a gate refuses on doubt.
fn same_commit(workspace: &std::path::Path, a: &str, b: &str) -> bool {
    if a == b {
        return is_commit_name(a);
    }
    match (full_sha(workspace, a), full_sha(workspace, b)) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

/// Whether this release may be signed, and if not, why not in a sentence.
///
/// Every check is a refusal rather than a warning. There is no `--force`: a release that
/// needs one is a release somebody should look at again.
pub fn may_sign(
    route: &ProjectRoute,
    request: &ReleaseRequest,
    at_commit: &str,
) -> std::result::Result<ReleaseApproval, Refusal> {
    if !request.ci_green {
        return Err(Refusal::CiNotGreen(request.ci_summary.clone()));
    }
    if request.is_stale(Utc::now()) {
        return Err(Refusal::Stale {
            hours: REQUEST_GOES_STALE_AFTER_HOURS,
        });
    }
    // Only the master's approval counts, once the project has one: any other roster key
    // could otherwise approve in its own name, and its newer file would hide the master's.
    // ponytail: a project with no declared master still takes any verified approver, as
    // before; refuse those too once every project has run `ferry master init`.
    let master = crate::master::read_master(route).ok().flatten();
    let approval = list_approvals(route)
        .into_iter()
        .find(|approval| {
            approval.version == request.version
                && master
                    .as_ref()
                    .is_none_or(|m| approval.approved_by.eq_ignore_ascii_case(&m.master))
        })
        .ok_or(Refusal::NotApproved)?;

    // A no outranks a yes, unless the person who said no said yes afterwards.
    //
    // Timestamps decide it rather than file order, because both records are signed over
    // their own instant and every machine must reach the same verdict from the same
    // files. An unverifiable denial is ignored here rather than honoured: a forged
    // refusal that blocks a release is a denial of service any peer could write into the
    // synced folder, and refusing to ship is not the safe direction when the block
    // itself is unattributable.
    if let Some(denial) = list_denials(route).into_iter().find(|denial| {
        denial.version == request.version
            && same_commit(&route.workspace, &denial.commit, at_commit)
            && denial.denied_at > approval.approved_at
            && verify_denial(denial, &route.agents) == SignatureCheck::Valid
    }) {
        return Err(Refusal::Denied {
            by: denial.denied_by,
            reason: denial.reason,
        });
    }

    if !same_commit(&route.workspace, &approval.commit, at_commit) {
        return Err(Refusal::CommitMoved {
            approved: approval.commit.clone(),
            actual: at_commit.to_string(),
        });
    }
    match verify_approval(&approval, &route.agents) {
        SignatureCheck::Valid => {}
        other => return Err(Refusal::ApprovalDoesNotVerify(other)),
    }
    // Signed by someone other than the approver: a phone key approving for the master
    // (ADR 0039). It counts only under an active `release` delegation from that person.
    let signer = approval.signed_by.clone().unwrap_or_default();
    if let crate::delegation::Authority::Refused(why) = crate::delegation::authority(
        &route.communications,
        &route.project_id,
        &approval.approved_by,
        &signer,
        crate::delegation::RELEASE,
        Utc::now(),
    ) {
        return Err(Refusal::NotDelegated(why));
    }
    Ok(approval)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route(dir: &std::path::Path) -> ProjectRoute {
        let workspace = dir.join("workspace");
        let attachment = workspace.join(".ferryman");
        let communications = attachment.join("ferryman");
        ProjectRoute {
            project_id: "ferryman".into(),
            workspace,
            attachment,
            communications,
            shared_remote: "ferryman-ferryman".into(),
            git_remote: String::new(),
            git_visibility: String::new(),
            agents: Vec::new(),
        }
    }

    fn signer(name: &str) -> (AgentIdentity, AgentRoute) {
        let mut seed = [0u8; 32];
        for (slot, byte) in seed.iter_mut().zip(name.bytes().cycle()) {
            *slot = byte;
        }
        let identity = AgentIdentity::from_seed(name, seed);
        let route = AgentRoute {
            name: name.to_string(),
            role: "operator".to_string(),
            capabilities: Vec::new(),
            public_key: Some(identity.public_key_hex()),
            encryption_key: None,
        };
        (identity, route)
    }

    fn request(version: &str, commit: &str) -> ReleaseRequest {
        ReleaseRequest {
            version: version.into(),
            commit: commit.into(),
            prepared_by: "beastly".into(),
            prepared_at: Utc::now(),
            ci_green: true,
            ci_summary: "23 suites, 0 failed".into(),
            notes: "what ships".into(),
            signed_by: None,
            signature: None,
        }
    }

    fn approval(version: &str, commit: &str) -> ReleaseApproval {
        ReleaseApproval {
            version: version.into(),
            commit: commit.into(),
            approved_by: "josh".into(),
            approved_at: Utc::now(),
            via: "dashboard".into(),
            artifacts: Default::default(),
            signed_by: None,
            signature: None,
        }
    }

    #[test]
    fn a_prepared_release_cannot_be_signed_until_a_person_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let route = route(dir.path());
        let (fleet, _) = signer("beastly");
        let request = request("v0.5.6", "9ed1185");
        write_request(&route, &request, &fleet).unwrap();

        // The fleet prepared it and can go no further. This is the whole point.
        assert_eq!(
            may_sign(&route, &request, "9ed1185").unwrap_err(),
            Refusal::NotApproved
        );
    }

    #[test]
    fn an_approval_verifies_and_lets_it_through() {
        let dir = tempfile::tempdir().unwrap();
        let (fleet, fleet_route) = signer("beastly");
        let (operator, operator_route) = signer("josh");
        let mut route = route(dir.path());
        route.agents = vec![fleet_route, operator_route];

        let request = request("v0.5.6", "9ed1185");
        write_request(&route, &request, &fleet).unwrap();
        write_approval(&route, &approval("v0.5.6", "9ed1185"), &operator).unwrap();

        let approved = may_sign(&route, &request, "9ed1185").unwrap();
        assert_eq!(approved.approved_by, "josh");
    }

    /// The attack the whole design turns on: approve one commit, ship another. If this
    /// test ever goes green with the pin relaxed, the gate is decorative.
    #[test]
    fn approving_one_commit_does_not_authorise_another() {
        let dir = tempfile::tempdir().unwrap();
        let (fleet, fleet_route) = signer("beastly");
        let (operator, operator_route) = signer("josh");
        let mut route = route(dir.path());
        route.agents = vec![fleet_route, operator_route];

        let request = request("v0.5.6", "9ed1185");
        write_request(&route, &request, &fleet).unwrap();
        write_approval(&route, &approval("v0.5.6", "9ed1185"), &operator).unwrap();

        // Something landed on main between the approval and the signing.
        let refusal = may_sign(&route, &request, "deadbee").unwrap_err();
        assert_eq!(
            refusal,
            Refusal::CommitMoved {
                approved: "9ed1185".into(),
                actual: "deadbee".into()
            }
        );
        // And it says so in words a person can act on.
        assert!(refusal.to_string().contains("does not approve another"));
    }

    /// A repository with two commits at `route.workspace`; returns (first, second) full SHAs.
    fn two_commits(route: &ProjectRoute) -> (String, String) {
        let git = |args: &[&str]| -> String {
            let out = crate::proc::command("git")
                .arg("-C")
                .arg(&route.workspace)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args(["-c", "commit.gpgsign=false"])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        std::fs::create_dir_all(&route.workspace).unwrap();
        git(&["init", "-q"]);
        std::fs::write(route.workspace.join("a"), "1").unwrap();
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "one"]);
        let first = git(&["rev-parse", "HEAD"]);
        std::fs::write(route.workspace.join("a"), "2").unwrap();
        git(&["commit", "-q", "-am", "two"]);
        let second = git(&["rev-parse", "HEAD"]);
        (first, second)
    }

    /// The observed failure: `release prepare --commit <full sha>` made a request that
    /// `release status` then refused against `rev-parse --short HEAD`.
    #[test]
    fn a_full_sha_and_its_abbreviation_are_the_same_commit() {
        let dir = tempfile::tempdir().unwrap();
        let (fleet, fleet_route) = signer("beastly");
        let (operator, operator_route) = signer("josh");
        let mut route = route(dir.path());
        route.agents = vec![fleet_route, operator_route];
        let (first, second) = two_commits(&route);

        // Prepared and approved at the full SHA of HEAD.
        let request = request("v0.5.6", &second);
        write_request(&route, &request, &fleet).unwrap();
        write_approval(&route, &approval("v0.5.6", &second), &operator).unwrap();

        // Asked about at the short form, and at an even shorter one.
        for at in [&second[..7], &second[..12], second.as_str()] {
            assert!(
                may_sign(&route, &request, at).is_ok(),
                "{at} is the approved commit"
            );
        }
        // And the other way round: approved at the short form, asked at the full one.
        write_approval(&route, &approval("v0.5.6", &second[..7]), &operator).unwrap();
        assert!(may_sign(&route, &request, &second).is_ok());

        // A different commit, in either spelling, is still refused; so is one git cannot
        // resolve at all.
        for at in [&first[..7], first.as_str(), "deadbee"] {
            assert!(
                matches!(
                    may_sign(&route, &request, at),
                    Err(Refusal::CommitMoved { .. })
                ),
                "{at} is not the approved commit"
            );
        }
    }

    /// A ref is not a commit: it moves. It matches nothing, not even itself.
    #[test]
    fn a_branch_a_tag_or_head_is_not_a_commit_name() {
        let dir = tempfile::tempdir().unwrap();
        let mut route = route(dir.path());
        let (_, second) = two_commits(&route);
        let git = |args: &[&str]| {
            let out = crate::proc::command("git")
                .arg("-C")
                .arg(&route.workspace)
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
        };
        // update-ref, not `git tag`: a developer's global signing config must not matter.
        git(&["update-ref", "refs/tags/v-moving", "HEAD"]);
        route.agents = Vec::new();
        for name in [
            "HEAD", "main", "master", "v-moving", "HEAD~0", "-x", "", "abc", "ABCDEF1",
        ] {
            assert!(
                !same_commit(&route.workspace, name, name),
                "{name:?} matched itself"
            );
            assert!(
                !same_commit(&route.workspace, name, &second),
                "{name:?} matched a commit"
            );
            assert!(
                !same_commit(&route.workspace, &second, name),
                "{name:?} matched a commit"
            );
        }
        // The real spellings still do.
        assert!(same_commit(&route.workspace, &second, &second[..7]));
        assert!(same_commit(&route.workspace, &second[..4], &second));
    }

    #[test]
    fn a_denial_of_a_commit_holds_in_any_spelling() {
        let dir = tempfile::tempdir().unwrap();
        let (fleet, fleet_route) = signer("beastly");
        let (operator, operator_route) = signer("josh");
        let mut route = route(dir.path());
        route.agents = vec![fleet_route, operator_route];
        let (_, second) = two_commits(&route);

        let request = request("v0.5.6", &second);
        write_request(&route, &request, &fleet).unwrap();
        write_approval(&route, &approval("v0.5.6", &second), &operator).unwrap();
        let mut no = denial("v0.5.6", &second[..9], "not yet");
        no.denied_at = Utc::now() + chrono::Duration::seconds(5);
        write_denial(&route, &no, &operator).unwrap();

        assert!(matches!(
            may_sign(&route, &request, &second),
            Err(Refusal::Denied { .. })
        ));
    }

    #[test]
    fn an_approval_that_does_not_verify_is_not_evidence_of_anything() {
        let dir = tempfile::tempdir().unwrap();
        let (fleet, fleet_route) = signer("beastly");
        let (operator, operator_route) = signer("josh");
        let mut route = route(dir.path());
        route.agents = vec![fleet_route, operator_route.clone()];

        let request = request("v0.5.6", "9ed1185");
        write_request(&route, &request, &fleet).unwrap();
        write_approval(&route, &approval("v0.5.6", "9ed1185"), &operator).unwrap();

        // Someone edits the approval on disk after it was signed.
        let path = approval_path(&route, "josh");
        let mut tampered: ReleaseApproval =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        tampered.approved_by = "somebody-else".into();
        crate::atomic_json(&path, &tampered).unwrap();

        assert!(matches!(
            may_sign(&route, &request, "9ed1185"),
            Err(Refusal::ApprovalDoesNotVerify(_))
        ));
    }

    #[test]
    fn an_approval_left_overnight_is_not_consent_to_ship_what_landed_since() {
        let dir = tempfile::tempdir().unwrap();
        let (fleet, fleet_route) = signer("beastly");
        let (operator, operator_route) = signer("josh");
        let mut route = route(dir.path());
        route.agents = vec![fleet_route, operator_route];

        let mut request = request("v0.5.6", "9ed1185");
        request.prepared_at =
            Utc::now() - chrono::Duration::hours(REQUEST_GOES_STALE_AFTER_HOURS + 1);
        write_request(&route, &request, &fleet).unwrap();
        write_approval(&route, &approval("v0.5.6", "9ed1185"), &operator).unwrap();

        assert!(matches!(
            may_sign(&route, &request, "9ed1185"),
            Err(Refusal::Stale { .. })
        ));
    }

    fn denial(version: &str, commit: &str, reason: &str) -> ReleaseDenial {
        ReleaseDenial {
            version: version.into(),
            commit: commit.into(),
            denied_by: "josh".into(),
            denied_at: Utc::now(),
            reason: reason.into(),
            via: "dashboard".into(),
            signed_by: None,
            signature: None,
        }
    }

    /// Before this existed the channel could only hold approvals, so a person who read a
    /// request and decided against it had nowhere to put that. Silence and refusal were
    /// stored identically, and "did anybody look at this" could not be answered.
    #[test]
    fn a_person_can_say_no_and_it_is_recorded_as_a_no() {
        let dir = tempfile::tempdir().unwrap();
        let (fleet, fleet_route) = signer("beastly");
        let (operator, operator_route) = signer("josh");
        let mut route = route(dir.path());
        route.agents = vec![fleet_route, operator_route];

        let request = request("v0.5.6", "9ed1185");
        write_request(&route, &request, &fleet).unwrap();
        write_approval(&route, &approval("v0.5.6", "9ed1185"), &operator).unwrap();
        assert!(may_sign(&route, &request, "9ed1185").is_ok());

        std::thread::sleep(std::time::Duration::from_millis(5));
        write_denial(
            &route,
            &denial("v0.5.6", "9ed1185", "the changelog is wrong"),
            &operator,
        )
        .unwrap();

        match may_sign(&route, &request, "9ed1185").unwrap_err() {
            Refusal::Denied { by, reason } => {
                assert_eq!(by, "josh");
                assert_eq!(reason, "the changelog is wrong");
            }
            other => panic!("a signed no must refuse the release, got {other:?}"),
        }
    }

    /// A refusal nobody can attribute is not evidence that anybody refused - and
    /// honouring one would let any peer with write access to the synced folder block
    /// every release by dropping a file in.
    #[test]
    fn an_unsigned_denial_does_not_block_a_release() {
        let dir = tempfile::tempdir().unwrap();
        let (fleet, fleet_route) = signer("beastly");
        let (operator, operator_route) = signer("josh");
        let mut route = route(dir.path());
        route.agents = vec![fleet_route, operator_route];

        let request = request("v0.5.6", "9ed1185");
        write_request(&route, &request, &fleet).unwrap();
        write_approval(&route, &approval("v0.5.6", "9ed1185"), &operator).unwrap();

        std::thread::sleep(std::time::Duration::from_millis(5));
        // Written straight to the path, bypassing write_denial, exactly as a hostile
        // peer would.
        let forged = denial("v0.5.6", "9ed1185", "no reason at all");
        crate::atomic_json(&denial_path(&route, "josh"), &forged).unwrap();

        assert!(
            may_sign(&route, &request, "9ed1185").is_ok(),
            "an unsigned denial must not be able to block a release"
        );
    }

    /// A no about one commit is not a no about whatever replaced it, for exactly the
    /// reason a yes about one commit is not a yes about another.
    #[test]
    fn denying_one_commit_does_not_deny_another() {
        let dir = tempfile::tempdir().unwrap();
        let (fleet, fleet_route) = signer("beastly");
        let (operator, operator_route) = signer("josh");
        let mut route = route(dir.path());
        route.agents = vec![fleet_route, operator_route];

        let request = request("v0.5.6", "40245c7");
        write_request(&route, &request, &fleet).unwrap();
        write_approval(&route, &approval("v0.5.6", "40245c7"), &operator).unwrap();

        std::thread::sleep(std::time::Duration::from_millis(5));
        write_denial(&route, &denial("v0.5.6", "9ed1185", "old one"), &operator).unwrap();

        assert!(
            may_sign(&route, &request, "40245c7").is_ok(),
            "a denial pinned to a different commit must not refuse this one"
        );
    }

    /// Changing your mind is allowed, and the later record is the one that counts.
    #[test]
    fn approving_after_declining_lets_it_through() {
        let dir = tempfile::tempdir().unwrap();
        let (fleet, fleet_route) = signer("beastly");
        let (operator, operator_route) = signer("josh");
        let mut route = route(dir.path());
        route.agents = vec![fleet_route, operator_route];

        let request = request("v0.5.6", "9ed1185");
        write_request(&route, &request, &fleet).unwrap();
        write_denial(&route, &denial("v0.5.6", "9ed1185", "hold on"), &operator).unwrap();

        std::thread::sleep(std::time::Duration::from_millis(5));
        write_approval(&route, &approval("v0.5.6", "9ed1185"), &operator).unwrap();

        assert!(
            may_sign(&route, &request, "9ed1185").is_ok(),
            "an approval written after a denial is the newer decision and wins"
        );
    }

    /// Adding a decision must not invalidate consent already given. An approval signed
    /// before any of this existed still has to verify, or shipping this would quietly
    /// turn every real approval in every channel into an unreadable signature.
    #[test]
    fn adding_denials_did_not_change_what_an_approval_signs_over() {
        let (operator, operator_route) = signer("josh");
        let mut approval = approval("v0.5.6", "9ed1185");
        approval.signed_by = Some("josh".into());
        approval.signature = Some(
            operator.sign_bytes(
                format!(
                    "{}\n{}\n{}\n{}\n{}",
                    approval.version,
                    approval.commit,
                    approval.approved_by,
                    approval.approved_at.to_rfc3339(),
                    approval.via,
                )
                .as_bytes(),
            ),
        );
        assert_eq!(
            verify_approval(&approval, &[operator_route]),
            SignatureCheck::Valid,
            "the approval payload is frozen; a denial is its own record for this reason"
        );
    }

    #[test]
    fn red_tests_are_not_a_judgement_call() {
        let dir = tempfile::tempdir().unwrap();
        let route = route(dir.path());
        let mut request = request("v0.5.6", "9ed1185");
        request.ci_green = false;
        assert!(matches!(
            may_sign(&route, &request, "9ed1185").unwrap_err(),
            Refusal::CiNotGreen(_)
        ));
    }

    #[test]
    fn requests_and_approvals_are_never_mistaken_for_one_another() {
        let dir = tempfile::tempdir().unwrap();
        let (fleet, _) = signer("beastly");
        let (operator, _) = signer("josh");
        let route = route(dir.path());

        write_request(&route, &request("v0.5.6", "9ed1185"), &fleet).unwrap();
        write_approval(&route, &approval("v0.5.6", "9ed1185"), &operator).unwrap();

        assert_eq!(list_requests(&route).len(), 1);
        assert_eq!(list_approvals(&route).len(), 1);
    }

    #[test]
    fn releases_go_to_the_fleet_folder_and_are_still_read_from_the_old_place() {
        crate::ferry::isolate_root_search_for_this_thread();
        let dir = tempfile::tempdir().unwrap();
        let root = crate::ferry::Root::create_with_layout(&dir.path().join("ferry"), 2).unwrap();
        let channel = root.comms_home("ferryman");
        std::fs::create_dir_all(&channel).unwrap();
        let mut route = route(dir.path());
        route.communications = channel.clone();
        let (josh, _) = signer("josh");
        let old = channel.join("release");

        // What a release before the fleet folder left behind.
        crate::atomic_json(&old.join("request.beastly.json"), &request("0.6.0", "aaa")).unwrap();
        crate::atomic_json(&old.join("approval.josh.json"), &approval("0.6.0", "aaa")).unwrap();
        assert_eq!(list_requests(&route).len(), 1);
        assert_eq!(list_approvals(&route).len(), 1);
        // No fleet folder yet: a new record goes where it always went.
        let path = write_request(&route, &request("0.6.1", "bbb"), &josh).unwrap();
        assert_eq!(path, old.join("request.beastly.json"));

        // With a fleet folder, records go there, and the old place is kept current as well.
        std::fs::create_dir_all(root.fleet_dir().join("releases")).unwrap();
        let path = write_request(&route, &request("0.6.2", "ccc"), &josh).unwrap();
        assert_eq!(
            path,
            root.fleet_dir()
                .join("releases")
                .join("request.beastly.json")
        );
        assert_eq!(list_requests(&route).len(), 1, "one request, not two");
        assert_eq!(
            list_requests(&route)[0].version,
            "0.6.2",
            "the fleet copy is the one that counts"
        );
        let mirrored: ReleaseRequest =
            serde_json::from_slice(&std::fs::read(old.join("request.beastly.json")).unwrap())
                .unwrap();
        assert_eq!(mirrored.version, "0.6.2", "an older release still sees it");

        // An older release writes only the old place: when that copy is the newer, it wins
        // over a stale fleet copy of the same file, for requests, approvals and denials.
        let stale = Utc::now() - chrono::Duration::hours(3);
        let mut old_request = request("0.6.3", "ddd");
        old_request.prepared_at = Utc::now();
        let mut stale_request = request("0.6.2", "ccc");
        stale_request.prepared_at = stale;
        let releases = root.fleet_dir().join("releases");
        crate::atomic_json(&releases.join("request.beastly.json"), &stale_request).unwrap();
        crate::atomic_json(&old.join("request.beastly.json"), &old_request).unwrap();
        assert_eq!(list_requests(&route)[0].version, "0.6.3");
        // And the other way round the fleet copy still wins.
        crate::atomic_json(
            &releases.join("request.beastly.json"),
            &request("0.6.4", "eee"),
        )
        .unwrap();
        assert_eq!(list_requests(&route)[0].version, "0.6.4");
        let mut stale_approval = approval("0.6.2", "ccc");
        stale_approval.approved_at = stale;
        crate::atomic_json(&releases.join("approval.josh.json"), &stale_approval).unwrap();
        let mut new_approval = approval("0.6.3", "ddd");
        new_approval.approved_at = Utc::now();
        crate::atomic_json(&old.join("approval.josh.json"), &new_approval).unwrap();
        assert_eq!(list_approvals(&route)[0].version, "0.6.3");
        let mut stale_denial = denial("0.6.2", "ccc", "x");
        stale_denial.denied_at = stale;
        crate::atomic_json(&releases.join("denial.josh.json"), &stale_denial).unwrap();
        let mut new_denial = denial("0.6.3", "ddd", "y");
        new_denial.denied_at = Utc::now();
        crate::atomic_json(&old.join("denial.josh.json"), &new_denial).unwrap();
        assert_eq!(list_denials(&route)[0].version, "0.6.3");
        std::fs::remove_file(old.join("denial.josh.json")).unwrap();
        std::fs::remove_file(releases.join("denial.josh.json")).unwrap();
        crate::atomic_json(&old.join("approval.josh.json"), &approval("0.6.0", "aaa")).unwrap();
        std::fs::remove_file(releases.join("approval.josh.json")).unwrap();

        // An approval only the old place has is still an approval.
        assert_eq!(list_approvals(&route).len(), 1);
        assert_eq!(list_approvals(&route)[0].version, "0.6.0");
        // Nothing was deleted by any of this.
        assert!(old.join("approval.josh.json").is_file());
        write_approval(&route, &approval("0.6.2", "ccc"), &josh).unwrap();
        assert_eq!(list_approvals(&route).len(), 1);
        assert_eq!(list_approvals(&route)[0].version, "0.6.2");
        assert!(
            root.fleet_dir()
                .join("releases")
                .join("approval.josh.json")
                .is_file()
        );
    }

    /// ADR 0039, Josh's question 257: the phone's own P-256 key approves a release for him,
    /// pinned to the commit, under a `release` delegation and nothing less.
    #[test]
    fn a_phone_with_the_release_scope_approves_one_commit_for_the_master() {
        use crate::delegation;
        use p256::ecdsa::signature::Signer as _;
        let dir = tempfile::tempdir().unwrap();
        let (fleet, fleet_route) = signer("beastly");
        let (josh, josh_route) = signer("josh");
        let mut route = route(dir.path());
        std::fs::create_dir_all(&route.communications).unwrap();
        let phone = p256::ecdsa::SigningKey::from_slice(&[7u8; 32]).unwrap();
        let phone_route = AgentRoute {
            name: "phone-josh".into(),
            role: crate::DELEGATE_ROLE.into(),
            capabilities: Vec::new(),
            public_key: Some(hex::encode(
                phone.verifying_key().to_encoded_point(true).as_bytes(),
            )),
            encryption_key: None,
        };
        for agent in [&fleet_route, &josh_route, &phone_route] {
            crate::register_agent(&route, agent).unwrap();
        }
        route.agents = vec![fleet_route, josh_route, phone_route];
        crate::master::initialize_master(&route, &josh, "josh").unwrap();
        let comms = route.communications.clone();
        let month = Some(Utc::now() + chrono::Duration::days(30));
        let grant = |scopes: &[&str], until| {
            let scopes: Vec<String> = scopes.iter().map(|s| (*s).to_string()).collect();
            delegation::grant(&comms, "ferryman", &josh, "phone-josh", &scopes, until).unwrap();
        };
        grant(&[delegation::RELEASE], month);

        let request = request("v0.7.0", "9ed1185");
        write_request(&route, &request, &fleet).unwrap();
        let phone_approves = |commit: &str| {
            let mut approval = approval("v0.7.0", commit);
            approval.via = "phone".into();
            approval.signed_by = Some("phone-josh".into());
            let signature: p256::ecdsa::Signature =
                phone.sign(approval_payload(&approval).as_bytes());
            let signature = signature.normalize_s().unwrap_or(signature);
            approval.signature = Some(hex::encode(signature.to_der().as_bytes()));
            crate::atomic_json(&approval_path(&route, "phone-josh"), &approval).unwrap();
        };

        phone_approves("9ed1185");
        let approved = may_sign(&route, &request, "9ed1185").unwrap();
        assert_eq!(approved.signed_by.as_deref(), Some("phone-josh"));
        // Approved for the named commit only.
        assert!(matches!(
            may_sign(&route, &request, "deadbee"),
            Err(Refusal::CommitMoved { .. })
        ));

        // A delegate without `release` is refused.
        grant(&[delegation::IMPROVE, delegation::REVIEW], month);
        assert!(matches!(
            may_sign(&route, &request, "9ed1185"),
            Err(Refusal::NotDelegated(_))
        ));
        // Expired.
        grant(
            &[delegation::RELEASE],
            Some(Utc::now() - chrono::Duration::minutes(1)),
        );
        assert!(matches!(
            may_sign(&route, &request, "9ed1185"),
            Err(Refusal::NotDelegated(_))
        ));
        // Revoked.
        grant(&[delegation::RELEASE], month);
        assert!(may_sign(&route, &request, "9ed1185").is_ok());
        delegation::revoke(&comms, "ferryman", &josh, "phone-josh", "phone lost").unwrap();
        assert!(matches!(
            may_sign(&route, &request, "9ed1185"),
            Err(Refusal::NotDelegated(_))
        ));
        // A stale request is refused whoever approved it.
        let mut old = request.clone();
        old.prepared_at = Utc::now() - chrono::Duration::days(30);
        assert!(matches!(
            may_sign(&route, &old, "9ed1185"),
            Err(Refusal::Stale { .. })
        ));

        // And `release` is never given to a machine's Ed25519 key.
        let scopes = vec![delegation::RELEASE.to_string()];
        assert!(delegation::grant(&comms, "ferryman", &josh, "beastly", &scopes, month).is_err());

        // A machine on the roster approving in its own name, signed with its own key, is not
        // the master's approval, and its newer file does not hide the master's.
        grant(&[delegation::RELEASE], month);
        let mut own = approval("v0.7.0", "9ed1185");
        own.approved_by = "beastly".into();
        own.approved_at = Utc::now() + chrono::Duration::minutes(1);
        write_approval(&route, &own, &fleet).unwrap();
        assert_eq!(
            may_sign(&route, &request, "9ed1185")
                .unwrap()
                .signed_by
                .as_deref(),
            Some("phone-josh")
        );
        std::fs::remove_file(approval_path(&route, "phone-josh")).unwrap();
        assert!(matches!(
            may_sign(&route, &request, "9ed1185"),
            Err(Refusal::NotApproved)
        ));
    }
}
