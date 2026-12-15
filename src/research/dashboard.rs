//! Offline HTML5/SVG Research Dashboard, 6-Stage Contract Chain Pipeline,
//! Typed Lineage DAG, Paired Cluster Bootstrap CI Chart, and Transitive Revocation Viewer.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::research::analysis::{EstimandStats, ResearchConclusion, ReviewArtifact};
use crate::research::claims::{ClaimLedger, ClaimRecord, MetricCitation, RevocationAuditEntry};
use crate::research::contracts::{CONTRACT_CHAIN_NAMES, verify_contract_chain_dir};
use crate::research::protocol::FrozenStudyManifest;
use crate::research::reporting::ReproductionBundle;
use crate::research::{
    BASELINE_CONTEXT_TOKENS, ResearchError, ResearchErrorCode, read_json_value_strict, write_private_bytes_atomic,
};

/// Percentage-point divergence threshold triggering a Simpson's Paradox alert.
pub const SIMPSON_DIVERGENCE_THRESHOLD_PP: f64 = 5.0;

macro_rules! wf {
    ($out:expr; $fmt:literal) => {
        let _ = write!($out, $fmt);
    };
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContractStageStatus {
    pub stage: String,
    pub sha256: Option<String>,
    pub link_valid: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContractChainView {
    pub verified: bool,
    pub mode: String,
    pub decision: String,
    pub paired_delta: String,
    pub stages: Vec<ContractStageStatus>,
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum LineageNodeKind {
    Source = 0,
    Hypothesis = 1,
    FrozenStudy = 2,
    Review = 3,
    Reproduction = 4,
    Claim = 5,
    Revocation = 6,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineageNode {
    pub id: String,
    pub kind: LineageNodeKind,
    pub label: String,
    pub digest: String,
    pub status: Option<ResearchConclusion>,
    pub revoked: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineageEdge {
    pub from_id: String,
    pub to_id: String,
    pub relation: String,
    pub revoked_path: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClusterStatsView {
    pub project_equal_weight: EstimandStats,
    pub row_weighted: EstimandStats,
    pub simpson_divergence_pp: f64,
    pub simpson_alert: bool,
}

impl ClusterStatsView {
    #[must_use]
    pub fn from_estimands(pe: EstimandStats, rw: EstimandStats) -> Self {
        let div = (rw.point_estimate - pe.point_estimate) * 100.0;
        let simpson_alert = div > SIMPSON_DIVERGENCE_THRESHOLD_PP;
        Self {
            project_equal_weight: pe,
            row_weighted: rw,
            simpson_divergence_pp: div,
            simpson_alert,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DashboardClaimView {
    pub claim_id: String,
    pub claim_digest: String,
    pub status: ResearchConclusion,
    pub statement: String,
    pub citations: Vec<MetricCitation>,
    pub artifact_digests: Vec<String>,
    pub release_eligible: bool,
    pub revocation_trail: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ResearchDashboardData {
    pub report_id: String,
    pub report_digest: String,
    pub study_digest: String,
    pub review_digest: String,
    pub conclusion: ResearchConclusion,
    pub release_eligible: bool,
    pub reproduction_verified: bool,
    pub context_baseline_tokens: u64,
    pub contract_chain: Option<ContractChainView>,
    pub lineage_nodes: Vec<LineageNode>,
    pub lineage_edges: Vec<LineageEdge>,
    pub cluster_stats: Option<ClusterStatsView>,
    pub claims: Vec<DashboardClaimView>,
    pub revocations: Vec<RevocationAuditEntry>,
}

impl ResearchDashboardData {
    fn empty(report_id: impl Into<String>) -> Self {
        Self {
            report_id: report_id.into(),
            report_digest: String::new(),
            study_digest: String::new(),
            review_digest: String::new(),
            conclusion: ResearchConclusion::Inconclusive,
            release_eligible: false,
            reproduction_verified: false,
            context_baseline_tokens: BASELINE_CONTEXT_TOKENS,
            contract_chain: None,
            lineage_nodes: Vec::new(),
            lineage_edges: Vec::new(),
            cluster_stats: None,
            claims: Vec::new(),
            revocations: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResearchDashboardSummary {
    pub out_html: PathBuf,
    pub html_sha256: String,
    pub report_id: String,
    pub conclusion: ResearchConclusion,
    pub release_eligible: bool,
    pub context_baseline_tokens: u64,
    pub contract_chain_verified: Option<bool>,
    pub simpson_alert: bool,
}

#[derive(Deserialize)]
struct ReportFile {
    report_id: String,
    report_digest: String,
    study_digest: String,
    review_digest: String,
    status: ResearchConclusion,
    release_eligible: bool,
    reproduction_verified: bool,
    project_equal_weight: EstimandStats,
    row_weighted: EstimandStats,
}

/// Build [`ResearchDashboardData`] directly from in-memory report artifacts.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn build_dashboard_data_from_artifacts(
    report_id: impl Into<String>,
    report_digest: impl Into<String>,
    rv: &ReviewArtifact,
    repro: Option<&ReproductionBundle>,
    ledger: &ClaimLedger,
    conclusion: ResearchConclusion,
    release_eligible: bool,
    reproduction_verified: bool,
) -> ResearchDashboardData {
    let mut d = ResearchDashboardData::empty(report_id);
    (d.report_digest, d.study_digest, d.review_digest) =
        (report_digest.into(), rv.study_digest.clone(), rv.review_digest.clone());
    (d.conclusion, d.release_eligible, d.reproduction_verified) = (conclusion, release_eligible, reproduction_verified);
    let (pe, rw) = (rv.project_equal_weight.clone(), rv.row_weighted.clone());
    d.cluster_stats = Some(ClusterStatsView::from_estimands(pe, rw));
    d.revocations.clone_from(&ledger.revocation_audit);
    populate_lineage(&mut d, repro, ledger, None);
    d
}

/// Load research report artifacts, ledger, optional study, and optional 6-file contract chain.
///
/// # Errors
/// Returns an error if no recognized research artifacts exist in `dir` or JSON parsing fails.
pub fn load_dashboard_data_from_dir(dir: &Path, contracts_dir: Option<&Path>) -> Result<ResearchDashboardData> {
    let rep: Option<ReportFile> = find_json(dir, &["report.json"])?;
    let rev: Option<ReviewArtifact> = find_json(dir, &["recomputed_review.json", "review.json"])?;
    let ledger: ClaimLedger = find_json(dir, &["claims_ledger.json"])?.unwrap_or_else(ClaimLedger::new);
    let repro: Option<ReproductionBundle> =
        find_json::<Option<ReproductionBundle>>(dir, &["repro_manifest.json", "reproduction_index.json"])?.flatten();
    let study: Option<FrozenStudyManifest> = find_json(dir, &["frozen.json", "study.json"]).ok().flatten();
    let all_ctr = CONTRACT_CHAIN_NAMES
        .iter()
        .all(|n| dir.join(format!("{n}.json")).is_file());
    let chain = contracts_dir
        .or_else(|| all_ctr.then_some(dir))
        .map(load_contract_chain_view);
    if rep.is_none() && rev.is_none() && chain.is_none() && ledger.claims.is_empty() {
        let msg = format!("no research artifacts found in {}", dir.display());
        return Err(ResearchError::new(ResearchErrorCode::SchemaInvalid, msg).into());
    }
    let mut d = ResearchDashboardData::empty("research-dashboard");
    (d.contract_chain, d.revocations) = (chain, ledger.revocation_audit.clone());
    if let Some(c) = ledger.claims.values().next() {
        d.study_digest.clone_from(&c.study_digest);
    }
    if let Some(s) = &study {
        d.study_digest.clone_from(&s.study_digest);
        let ctx = s.draft.control.context_length.max(s.draft.candidate.context_length);
        d.context_baseline_tokens = pick(ctx > 0, ctx, BASELINE_CONTEXT_TOKENS);
    }
    if let Some(rp) = &repro {
        (d.review_digest, d.reproduction_verified) = (rp.original_review_digest.clone(), rp.matches_original);
    }
    let cs = |p: &EstimandStats, w: &EstimandStats| Some(ClusterStatsView::from_estimands(p.clone(), w.clone()));
    if let Some(rv) = &rev {
        (d.study_digest, d.review_digest) = (rv.study_digest.clone(), rv.review_digest.clone());
        (d.conclusion, d.cluster_stats) = (rv.conclusion, cs(&rv.project_equal_weight, &rv.row_weighted));
    }
    if let Some(r) = &rep {
        (d.report_id, d.report_digest) = (r.report_id.clone(), r.report_digest.clone());
        (d.study_digest, d.review_digest) = (r.study_digest.clone(), r.review_digest.clone());
        (d.conclusion, d.release_eligible) = (r.status, r.release_eligible);
        (d.reproduction_verified, d.cluster_stats) =
            (r.reproduction_verified, cs(&r.project_equal_weight, &r.row_weighted));
    }
    let any_rev = (!d.study_digest.is_empty() && ledger.revoked_targets.contains(&d.study_digest))
        || (!d.review_digest.is_empty() && ledger.revoked_targets.contains(&d.review_digest))
        || ledger.claims.values().any(|c| c.status == ResearchConclusion::Revoked);
    if any_rev {
        (d.conclusion, d.release_eligible) = (ResearchConclusion::Revoked, false);
    }
    populate_lineage(&mut d, repro.as_ref(), &ledger, study.as_ref());
    Ok(d)
}

/// Load research artifacts from `input_dir`, render HTML5/SVG dashboard, and write atomically.
///
/// # Errors
/// Returns an error if loading artifacts or writing `out_html` fails.
pub fn build_and_write_dashboard_from_dir(
    input_dir: &Path,
    out_html: &Path,
    contracts_dir: Option<&Path>,
) -> Result<ResearchDashboardSummary> {
    let data = load_dashboard_data_from_dir(input_dir, contracts_dir)?;
    let html_sha256 = write_private_bytes_atomic(out_html, render_research_dashboard_html(&data).as_bytes())?;
    Ok(ResearchDashboardSummary {
        out_html: out_html.to_path_buf(),
        html_sha256,
        report_id: data.report_id,
        conclusion: data.conclusion,
        release_eligible: data.release_eligible,
        context_baseline_tokens: data.context_baseline_tokens,
        contract_chain_verified: data.contract_chain.as_ref().map(|c| c.verified),
        simpson_alert: data.cluster_stats.as_ref().is_some_and(|c| c.simpson_alert),
    })
}

fn find_json<T: for<'de> Deserialize<'de>>(dir: &Path, names: &[&str]) -> Result<Option<T>> {
    for name in names {
        let p = dir.join(name);
        if p.is_file() {
            let v = read_json_value_strict(&p)?;
            return serde_json::from_value(v)
                .with_context(|| format!("failed parsing {}", p.display()))
                .map(Some);
        }
    }
    Ok(None)
}

fn load_contract_chain_view(dir: &Path) -> ContractChainView {
    let res = verify_contract_chain_dir(dir);
    let mut stages = Vec::with_capacity(6);
    for name in CONTRACT_CHAIN_NAMES {
        let sha256 = res.as_ref().ok().and_then(|s| s.digests.get(name).cloned());
        let link_valid = res.is_ok() && sha256.is_some();
        stages.push(ContractStageStatus {
            stage: name.to_owned(),
            sha256,
            link_valid,
        });
    }
    let mut v = ContractChainView {
        verified: false,
        mode: "unverified".to_owned(),
        decision: "FAILED".to_owned(),
        paired_delta: "0/0".to_owned(),
        stages,
        error: None,
    };
    match res {
        Ok(s) => {
            (v.verified, v.mode, v.decision) = (true, s.mode, s.decision);
            v.paired_delta = format!("{}/{}", s.paired_delta_numerator, s.paired_delta_denominator);
        }
        Err(err) => v.error = Some(err.to_string()),
    }
    v
}

struct DagCtx<'a> {
    d: &'a mut ResearchDashboardData,
    by_dig: BTreeMap<String, String>,
    revoked: &'a BTreeSet<String>,
}

impl DagCtx<'_> {
    fn add(&mut self, id: &str, kind: LineageNodeKind, lbl: &str, dig: &str, st: Option<ResearchConclusion>) -> bool {
        let rev = st == Some(ResearchConclusion::Revoked) || (!dig.is_empty() && self.revoked.contains(dig));
        let status = pick(rev && st.is_none(), Some(ResearchConclusion::Revoked), st);
        if !dig.is_empty() {
            self.by_dig.entry(dig.to_owned()).or_insert_with(|| id.to_owned());
        }
        let n = LineageNode {
            id: id.to_owned(),
            kind,
            label: lbl.to_owned(),
            digest: dig.to_owned(),
            status,
            revoked: rev,
        };
        self.d.lineage_nodes.push(n);
        rev
    }

    fn link(&mut self, from: &str, to: &str, rel: &str, revoked_path: bool) {
        let e = LineageEdge {
            from_id: from.to_owned(),
            to_id: to.to_owned(),
            relation: rel.to_owned(),
            revoked_path,
        };
        self.d.lineage_edges.push(e);
    }

    fn link_dig(&mut self, dig: &str, to: &str, rel: &str, rev: bool) {
        if let Some(src) = self.by_dig.get(dig).cloned().filter(|s| s != to) {
            self.link(&src, to, rel, rev || self.revoked.contains(dig));
        }
    }
    fn step(&mut self, tail: &mut Option<&'static str>, id: &'static str, rel: &str, r: bool) {
        if let Some(t) = *tail {
            self.link(t, id, rel, r);
        }
        *tail = Some(id);
    }
}

fn populate_lineage(
    d: &mut ResearchDashboardData,
    repro: Option<&ReproductionBundle>,
    ledger: &ClaimLedger,
    study: Option<&FrozenStudyManifest>,
) {
    use {LineageNodeKind as K, ResearchConclusion as C};
    let (s_dig, r_dig, concl) = (d.study_digest.clone(), d.review_digest.clone(), d.conclusion);
    let mut g = DagCtx {
        d,
        by_dig: BTreeMap::new(),
        revoked: &ledger.revoked_targets,
    };
    let mut srcs: BTreeSet<String> = study
        .map(|s| s.draft.source_digests.iter().cloned().collect())
        .unwrap_or_default();
    for c in ledger.claims.values() {
        srcs.extend(c.source_digests.iter().cloned());
    }
    for (i, sd) in srcs.iter().enumerate() {
        g.add(&format!("src-{i}"), K::Source, &format!("Source #{}", i + 1), sd, None);
    }
    let mut tail = study.map(|st| {
        let lbl = format!("Hypothesis ({})", st.draft.study_id);
        let r = g.add("hyp-0", K::Hypothesis, &lbl, &st.draft.hypothesis_digest, None);
        for sd in &st.draft.source_digests {
            g.link_dig(sd, "hyp-0", "grounds", r);
        }
        "hyp-0"
    });
    if !s_dig.is_empty() {
        let lbl = study.map_or_else(|| "Frozen Study".to_owned(), |s| format!("Study r{}", s.draft.revision));
        let r = g.add("study-0", K::FrozenStudy, &lbl, &s_dig, None);
        if tail.is_none() {
            for sd in &srcs {
                g.link_dig(sd, "study-0", "informs", r);
            }
        }
        g.step(&mut tail, "study-0", "freezes", r);
    }
    if !r_dig.is_empty() {
        let r = g.add("review-0", K::Review, "Independent Review", &r_dig, Some(concl));
        g.step(&mut tail, "review-0", "evaluates", r);
    }
    if let Some(rp) = repro {
        let st = Some(pick(rp.matches_original, C::Supported, C::Invalid));
        let lbl = format!("Replay ({})", rp.reproducer_id);
        let r = g.add("repro-0", K::Reproduction, &lbl, &rp.recomputed_review_digest, st);
        g.step(&mut tail, "repro-0", "reproduces", r);
    }
    let mut sorted: Vec<&ClaimRecord> = ledger.claims.values().collect();
    sorted.sort_by_key(|c| (&c.claim_id, &c.claim_digest));
    for (i, c) in sorted.iter().enumerate() {
        let cid = format!("claim-{i}");
        let r = g.add(&cid, K::Claim, &c.claim_id, &c.claim_digest, Some(c.status));
        if let Some(p) = tail {
            g.link(p, &cid, "backs", r);
        }
        g.d.claims.push(claim_view(c, ledger));
    }
    for (i, e) in ledger.revocation_audit.iter().enumerate() {
        let (rid, lbl) = (format!("rev-{i}"), format!("Revocation: {}", e.actor));
        g.add(&rid, K::Revocation, &lbl, &e.target_digest, Some(C::Revoked));
        g.link_dig(&e.target_digest, &rid, "revoked_by", true);
        for aff in &e.affected_claim_digests {
            g.link_dig(aff, &rid, "transitively_revoked", true);
        }
    }
}

fn claim_view(c: &ClaimRecord, ledger: &ClaimLedger) -> DashboardClaimView {
    let mut trail = Vec::new();
    for e in &ledger.revocation_audit {
        let hit = e.target_digest == c.claim_digest
            || e.target_digest == c.study_digest
            || c.review_digest.as_deref() == Some(e.target_digest.as_str())
            || c.source_digests.iter().any(|s| s == &e.target_digest)
            || e.affected_claim_digests.iter().any(|x| x == &c.claim_digest);
        if hit {
            let tg: String = e.target_digest.chars().take(12).collect();
            let (id, a, t, r) = (&e.revocation_id, &e.actor, &e.revoked_at, &e.reason);
            trail.push(format!("{id} by {a} ({t}): target={tg} reason={r}"));
        }
    }
    DashboardClaimView {
        claim_id: c.claim_id.clone(),
        claim_digest: c.claim_digest.clone(),
        status: c.status,
        statement: c.statement.clone(),
        citations: c.citations.clone(),
        artifact_digests: c.artifact_digests.clone(),
        release_eligible: c.release_eligible,
        revocation_trail: trail,
    }
}

/// Escape untrusted dynamic text for HTML text nodes and double-quoted attributes.
#[must_use]
pub fn html_escape(raw: &str) -> String {
    let s = raw.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    s.replace('"', "&quot;").replace('\'', "&#39;")
}

/// Render a self-contained offline HTML5 + dark-mode CSS + inline SVG research dashboard.
#[must_use]
pub fn render_research_dashboard_html(data: &ResearchDashboardData) -> String {
    let mut h = String::with_capacity(16_384);
    let title = html_escape(&data.report_id);
    let (st_cls, st_lbl) = (status_css(data.conclusion), data.conclusion.as_str());
    let (ch_txt, ch_cls) = match &data.contract_chain {
        Some(c) if c.verified => {
            let ok = c.stages.iter().filter(|s| s.sha256.is_some()).count();
            (format!("{ok}/{} VERIFIED", c.stages.len()), "badge-ok")
        }
        Some(_) => ("FAILED".to_owned(), "badge-err"),
        None => ("NOT ATTACHED".to_owned(), "badge-muted"),
    };
    let (rel_lbl, rel_cls) = pick(data.release_eligible, ("YES", "badge-ok"), ("NO", "badge-warn"));
    let repro = pick(data.reproduction_verified, "REPRODUCED", "UNVERIFIED");
    let rev_cls = pick(data.revocations.is_empty(), "kpi-val", "kpi-val text-err");
    let (s, r) = (short_esc(&data.study_digest), short_esc(&data.review_digest));
    let p = short_esc(&data.report_digest);
    let base = format_u64_commas(data.context_baseline_tokens);
    let (nc, nr) = (data.claims.len(), data.revocations.len());
    wf!(h; "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>PRX Research Dashboard — {title}</title><style>{DASHBOARD_CSS}</style></head><body><div class=\"wrap\"><header class=\"hero\"><div><div class=\"eyebrow\">OpenPRX Scientific Integrity &amp; Evidence Lineage</div><h1>{title}</h1><div class=\"meta\">Study <code>{s}</code> &middot; Review <code>{r}</code> &middot; Report <code>{p}</code></div></div><span class=\"badge {st_cls}\">{st_lbl}</span></header><section class=\"kpi-grid\"><div class=\"card\"><div class=\"kpi-lbl\">Conclusion</div><div class=\"kpi-val\"><span class=\"badge {st_cls}\">{st_lbl}</span></div><div class=\"kpi-sub\">Replay: {repro}</div></div><div class=\"card\"><div class=\"kpi-lbl\">Release Eligible</div><div class=\"kpi-val\"><span class=\"badge {rel_cls}\">{rel_lbl}</span></div><div class=\"kpi-sub\">Verified replay &amp; zero revocations</div></div><div class=\"card\"><div class=\"kpi-lbl\">Context Baseline</div><div class=\"kpi-val mono\">{base}</div><div class=\"kpi-sub\">1M token iron baseline</div></div><div class=\"card\"><div class=\"kpi-lbl\">Contract Chain</div><div class=\"kpi-val\"><span class=\"badge {ch_cls}\">{ch_txt}</span></div><div class=\"kpi-sub\">6-stage canonical JSON SHA-256</div></div><div class=\"card\"><div class=\"kpi-lbl\">Claims / Revocations</div><div class=\"{rev_cls}\">{nc} / {nr}</div><div class=\"kpi-sub\">Transitive lineage audit active</div></div></section>");
    render_contract_chain(&mut h, data.contract_chain.as_ref());
    render_cluster_chart(&mut h, data.cluster_stats.as_ref());
    render_lineage_dag(&mut h, &data.lineage_nodes, &data.lineage_edges);
    render_claims_table(&mut h, &data.claims, &data.revocations);
    wf!(h; "</div><script>{DASHBOARD_JS}</script></body></html>");
    h
}

fn render_contract_chain(out: &mut String, chain_opt: Option<&ContractChainView>) {
    out.push_str("<section class=\"panel\"><h2>6-Stage Contract Chain Pipeline</h2>");
    let Some(c) = chain_opt else {
        out.push_str("<p class=\"muted\">No 6-file contract chain attached. Pass <code>--contracts &lt;dir&gt;</code>.</p></section>");
        return;
    };
    if let Some(ref err) = c.error {
        let e = html_escape(err);
        wf!(out; "<div class=\"alert alert-err\"><strong>Contract Chain Failed:</strong> {e}</div>");
    } else {
        let (m, d) = (html_escape(&c.mode), html_escape(&c.decision));
        let pd = html_escape(&c.paired_delta);
        wf!(out; "<div class=\"meta\" style=\"margin-bottom:12px\">Mode: <code>{m}</code> &middot; Decision: <code>{d}</code> &middot; Paired Delta: <code>{pd}</code></div>");
    }
    out.push_str("<div class=\"pipeline\">");
    for (i, st) in c.stages.iter().enumerate() {
        let (cls, tag) = pick(
            st.sha256.is_some() && st.link_valid,
            ("ok", "VERIFIED"),
            ("err", "FAILED"),
        );
        if i > 0 {
            wf!(out; "<div class=\"pipe-arrow {cls}\">&#8594;</div>");
        }
        let full = html_escape(st.sha256.as_deref().unwrap_or("missing"));
        let sh = st.sha256.as_deref().map_or_else(|| "missing".to_owned(), short_esc);
        let nm = html_escape(&st.stage);
        wf!(out; "<div class=\"stage-box {cls}\" title=\"SHA-256: {full}\"><div class=\"stage-name\">{nm}</div><div class=\"stage-hash mono\">{sh}</div><div class=\"stage-stat\">{tag}</div></div>");
    }
    out.push_str("</div></section>");
}

fn render_cluster_chart(out: &mut String, stats_opt: Option<&ClusterStatsView>) {
    out.push_str("<section class=\"panel\"><h2>Paired Cluster Bootstrap CI Comparison (Same-Estimand 95% CI)</h2>");
    let Some(st) = stats_opt else {
        out.push_str("<p class=\"muted\">No paired cluster statistics available.</p></section>");
        return;
    };
    let (pe, rw) = (&st.project_equal_weight, &st.row_weighted);
    if st.simpson_alert {
        let (rw_p, pe_p) = (rw.point_estimate * 100.0, pe.point_estimate * 100.0);
        let div = st.simpson_divergence_pp;
        wf!(out; "<div class=\"alert alert-warn\" data-simpson-alert=\"true\"><strong>Simpson's Paradox Warning:</strong> Row-weighted delta ({rw_p:.2} pp) overstates project-equal-weight delta ({pe_p:.2} pp) by <strong>+{div:.2} pp</strong> (&gt; {SIMPSON_DIVERGENCE_THRESHOLD_PP:.1} pp threshold). Decisions MUST follow project-equal-weight inference.</div>");
    }
    let (mut min_v, mut max_v) = (-0.05_f64, 0.05_f64);
    for e in [pe, rw] {
        min_v = min_v.min(e.ci_95_low).min(e.point_estimate);
        max_v = max_v.max(e.ci_95_high).max(e.point_estimate);
    }
    let span = (max_v - min_v).max(0.1);
    let x_of = |v: f64| ((v - min_v) / span).mul_add(520.0, 210.0);
    let zx = x_of(0.0);
    wf!(out; "<svg viewBox=\"0 0 920 190\" class=\"svg-chart\" role=\"img\" aria-label=\"Paired Cluster Bootstrap CI Comparison\"><rect x=\"0\" y=\"0\" width=\"920\" height=\"190\" rx=\"10\" fill=\"#0f172a\"/><line x1=\"{zx:.1}\" y1=\"24\" x2=\"{zx:.1}\" y2=\"162\" stroke=\"#64748b\" stroke-dasharray=\"4 4\" stroke-width=\"1.5\"/><text x=\"{zx:.1}\" y=\"178\" text-anchor=\"middle\" fill=\"#94a3b8\" font-size=\"11\">0.0 pp</text>");
    let rw_col = pick(st.simpson_alert, "#f59e0b", "#38bdf8");
    let rows = [
        ("Project-Equal Weight", pe, 58.0, "#10b981"),
        ("Row-Weighted", rw, 122.0, rw_col),
    ];
    for (lbl, est, cy, col) in rows {
        let (px, lx, hx) = (x_of(est.point_estimate), x_of(est.ci_95_low), x_of(est.ci_95_high));
        let (bx, bw, ty, sy) = (zx.min(px), (px - zx).abs().max(2.0), cy - 2.0, cy + 14.0);
        let (by, ct, cb, n) = (cy - 12.0, cy - 7.0, cy + 7.0, est.denominator);
        let (pt, lo) = (est.point_estimate * 100.0, est.ci_95_low * 100.0);
        let hi = est.ci_95_high * 100.0;
        wf!(out; "<text x=\"196\" y=\"{ty:.1}\" text-anchor=\"end\" fill=\"#e2e8f0\" font-size=\"13\" font-weight=\"600\">{lbl}</text><text x=\"196\" y=\"{sy:.1}\" text-anchor=\"end\" fill=\"#94a3b8\" font-size=\"11\">n = {n}</text><rect x=\"{bx:.1}\" y=\"{by:.1}\" width=\"{bw:.1}\" height=\"24\" rx=\"4\" fill=\"{col}\" fill-opacity=\"0.8\"/><line x1=\"{lx:.1}\" y1=\"{cy:.1}\" x2=\"{hx:.1}\" y2=\"{cy:.1}\" stroke=\"#f8fafc\" stroke-width=\"2\"/><line x1=\"{lx:.1}\" y1=\"{ct:.1}\" x2=\"{lx:.1}\" y2=\"{cb:.1}\" stroke=\"#f8fafc\" stroke-width=\"2\"/><line x1=\"{hx:.1}\" y1=\"{ct:.1}\" x2=\"{hx:.1}\" y2=\"{cb:.1}\" stroke=\"#f8fafc\" stroke-width=\"2\"/><circle cx=\"{px:.1}\" cy=\"{cy:.1}\" r=\"4.5\" fill=\"#fff\" stroke=\"{col}\" stroke-width=\"2\"/><text x=\"745\" y=\"{ty:.1}\" fill=\"#f8fafc\" font-size=\"12\" font-family=\"monospace\">{pt:+.2} pp</text><text x=\"745\" y=\"{sy:.1}\" fill=\"#94a3b8\" font-size=\"11\" font-family=\"monospace\">[{lo:+.2}, {hi:+.2}] pp</text>");
    }
    out.push_str("</svg></section>");
}

fn render_lineage_dag(out: &mut String, nodes: &[LineageNode], edges: &[LineageEdge]) {
    out.push_str("<section class=\"panel\"><h2>Cryptographic Lineage DAG</h2>");
    if nodes.is_empty() {
        out.push_str("<p class=\"muted\">No lineage nodes recorded.</p></section>");
        return;
    }
    let mut cols: BTreeMap<usize, Vec<&LineageNode>> = BTreeMap::new();
    for n in nodes {
        cols.entry(n.kind as u8 as usize).or_default().push(n);
    }
    let (nw, nh, cg, rg) = (156.0_f64, 62.0_f64, 52.0_f64, 24.0_f64);
    let f = |n: usize| f64::from(u32::try_from(n).unwrap_or(u32::MAX));
    let max_r = cols.values().map(Vec::len).max().unwrap_or(1);
    let sw = f(cols.len().max(1)).mul_add(nw + cg, 48.0);
    let sh = f(max_r).mul_add(nh + rg, 48.0).max(140.0);
    let mut pos: BTreeMap<&str, (f64, f64)> = BTreeMap::new();
    for (ci, list) in cols.values().enumerate() {
        let x = f(ci).mul_add(nw + cg, 24.0);
        for (ri, n) in list.iter().enumerate() {
            pos.insert(n.id.as_str(), (x, f(ri).mul_add(nh + rg, 24.0)));
        }
    }
    wf!(out; "<div class=\"dag-scroll\"><svg viewBox=\"0 0 {sw:.1} {sh:.1}\" width=\"{sw:.0}\" height=\"{sh:.0}\" class=\"svg-dag\" role=\"img\" aria-label=\"Research Lineage DAG\"><defs><marker id=\"arrow\" viewBox=\"0 0 10 10\" refX=\"9\" refY=\"5\" markerWidth=\"6\" markerHeight=\"6\" orient=\"auto\"><path d=\"M 0 1 L 10 5 L 0 9 z\" fill=\"#64748b\"/></marker><marker id=\"arrow-rev\" viewBox=\"0 0 10 10\" refX=\"9\" refY=\"5\" markerWidth=\"6\" markerHeight=\"6\" orient=\"auto\"><path d=\"M 0 1 L 10 5 L 0 9 z\" fill=\"#ef4444\"/></marker></defs>");
    for e in edges {
        if let (Some(&(x1, y1)), Some(&(x2, y2))) = (pos.get(e.from_id.as_str()), pos.get(e.to_id.as_str())) {
            let (sx, sy, tx, ty) = (x1 + nw, nh.mul_add(0.5, y1), x2, nh.mul_add(0.5, y2));
            let (cx, rel, rv) = (f64::midpoint(sx, tx), html_escape(&e.relation), e.revoked_path);
            let (st, mk) = pick(rv, ("#ef4444", "url(#arrow-rev)"), ("#64748b", "url(#arrow)"));
            let cls = pick(rv, "edge-revoked", "edge-normal");
            wf!(out; "<path class=\"{cls}\" d=\"M {sx:.1} {sy:.1} C {cx:.1} {sy:.1}, {cx:.1} {ty:.1}, {tx:.1} {ty:.1}\" fill=\"none\" stroke=\"{st}\" stroke-width=\"2\" marker-end=\"{mk}\"><title>{rel}</title></path>");
        }
    }
    for n in nodes {
        if let Some(&(x, y)) = pos.get(n.id.as_str()) {
            use ResearchConclusion as C;
            let (fill, stroke, cls) = match (n.revoked, n.status) {
                (true, _) => ("#450a0a", "#ef4444", "dag-node node-revoked"),
                (false, Some(C::Supported)) => ("#064e3b", "#10b981", "dag-node node-ok"),
                (false, Some(C::Refuted | C::Invalid | C::Blocked)) => ("#451a03", "#f59e0b", "dag-node node-warn"),
                _ => ("#1e293b", "#38bdf8", "dag-node"),
            };
            let k = format!("{:?}", n.kind);
            let badge = n.status.map_or(k.as_str(), |s| s.as_str());
            let (id, lf, df) = (html_escape(&n.id), html_escape(&n.label), html_escape(&n.digest));
            let lb = html_escape(&n.label.chars().take(20).collect::<String>());
            let (dg, rev) = (short_esc(&n.digest), n.revoked);
            let (tx, y1, y2, y3) = (x + 10.0, y + 17.0, y + 36.0, y + 52.0);
            wf!(out; "<g class=\"{cls}\" data-node-id=\"{id}\" data-revoked=\"{rev}\"><title>{k}: {lf} ({df})</title><rect x=\"{x:.1}\" y=\"{y:.1}\" width=\"{nw:.1}\" height=\"{nh:.1}\" rx=\"8\" fill=\"{fill}\" stroke=\"{stroke}\" stroke-width=\"2\"/><text x=\"{tx:.1}\" y=\"{y1:.1}\" fill=\"#94a3b8\" font-size=\"10\" font-weight=\"700\">{k} &middot; {badge}</text><text x=\"{tx:.1}\" y=\"{y2:.1}\" fill=\"#f8fafc\" font-size=\"12\" font-weight=\"600\">{lb}</text><text x=\"{tx:.1}\" y=\"{y3:.1}\" fill=\"#cbd5e1\" font-size=\"10\" font-family=\"monospace\">{dg}</text></g>");
        }
    }
    out.push_str("</svg></div></section>");
}

fn render_claims_table(out: &mut String, claims: &[DashboardClaimView], revocations: &[RevocationAuditEntry]) {
    out.push_str("<section class=\"panel\"><div class=\"table-head\"><h2>Claims &amp; Transitive Revocation Audit</h2><div class=\"filters\"><input id=\"claim-search\" type=\"search\" placeholder=\"Filter claims, digests, reasons...\"><select id=\"claim-status-filter\"><option value=\"ALL\">All Statuses</option><option value=\"SUPPORTED\">SUPPORTED</option><option value=\"REFUTED\">REFUTED</option><option value=\"INCONCLUSIVE\">INCONCLUSIVE</option><option value=\"INVALID\">INVALID</option><option value=\"BLOCKED\">BLOCKED</option><option value=\"REVOKED\">REVOKED</option></select></div></div>");
    if claims.is_empty() {
        out.push_str("<p class=\"muted\">No claims recorded in ledger.</p>");
    } else {
        out.push_str("<div class=\"tbl-wrap\"><table><thead><tr><th>Claim</th><th>Status</th><th>Statement</th><th>Citations</th><th>Artifacts</th><th>Release</th><th>Revocation Trail</th></tr></thead><tbody>");
        for c in claims {
            let (st_str, is_rev) = (c.status.as_str(), c.status == ResearchConclusion::Revoked);
            let rcls = pick(is_rev, "claim-row row-revoked", "claim-row");
            let cits = join_m(c.citations.iter().map(fmt_cit).collect(), "none");
            let mut arts = String::new();
            for d in &c.artifact_digests {
                let (fd, sd) = (html_escape(d), short_esc(d));
                wf!(arts; "<code title=\"{fd}\">{sd}</code> ");
            }
            let arts = join_m(arts, "none");
            let mut trail = String::new();
            for t in &c.revocation_trail {
                let et = html_escape(t);
                wf!(trail; "<div class=\"rev-item\">{et}</div>");
            }
            let trail = join_m(trail, "clean");
            let (rc, rt) = pick(c.release_eligible, ("badge-ok", "YES"), ("badge-warn", "NO"));
            let (id, cd) = (html_escape(&c.claim_id), short_esc(&c.claim_digest));
            let (sc, stmt) = (status_css(c.status), html_escape(&c.statement));
            wf!(out; "<tr class=\"{rcls}\" data-status=\"{st_str}\"><td><strong>{id}</strong><div class=\"mono muted\">{cd}</div></td><td><span class=\"badge {sc}\">{st_str}</span></td><td>{stmt}</td><td>{cits}</td><td>{arts}</td><td><span class=\"badge {rc}\">{rt}</span></td><td>{trail}</td></tr>");
        }
        out.push_str("</tbody></table></div>");
    }
    if !revocations.is_empty() {
        out.push_str("<h3>Immutable Revocation Audit Log</h3><ul class=\"rev-log\">");
        for r in revocations {
            let (rid, act) = (html_escape(&r.revocation_id), html_escape(&r.actor));
            let (tgt, rsn) = (short_esc(&r.target_digest), html_escape(&r.reason));
            let (ac, ar) = (r.affected_claim_digests.len(), r.affected_report_digests.len());
            wf!(out; "<li><strong>{rid}</strong> &middot; actor=<code>{act}</code> &middot; target=<code>{tgt}</code> &middot; affected_claims={ac} &middot; affected_reports={ar} &middot; reason: {rsn}</li>");
        }
        out.push_str("</ul>");
    }
    out.push_str("</section>");
}

fn fmt_cit(ci: &MetricCitation) -> String {
    let (l, v, n) = (html_escape(&ci.label), ci.value, ci.denominator);
    let (lo, hi) = (ci.ci_95_low, ci.ci_95_high);
    format!("<div class=\"cit\">{l}: <code>{v:.4}</code> [{lo:.4}, {hi:.4}] n={n}</div>")
}

fn join_m(s: String, empty: &str) -> String {
    pick(s.is_empty(), format!("<span class=\"muted\">{empty}</span>"), s)
}

fn pick<T>(cond: bool, t: T, f: T) -> T {
    if cond { t } else { f }
}

const fn status_css(c: ResearchConclusion) -> &'static str {
    match c {
        ResearchConclusion::Supported => "badge-ok",
        ResearchConclusion::Refuted | ResearchConclusion::Revoked => "badge-err",
        ResearchConclusion::Inconclusive | ResearchConclusion::Invalid | ResearchConclusion::Blocked => "badge-warn",
    }
}

fn short_esc(s: &str) -> String {
    let sh: String = s.chars().take(12).collect();
    if sh.is_empty() {
        "-".to_owned()
    } else {
        html_escape(&sh)
    }
}

fn format_u64_commas(n: u64) -> String {
    let d = n.to_string();
    d.chars().enumerate().fold(String::new(), |mut o, (i, c)| {
        if i > 0 && (d.len() - i).is_multiple_of(3) {
            o.push(',');
        }
        o.push(c);
        o
    })
}

const DASHBOARD_CSS: &str = "*{box-sizing:border-box}body{margin:0;background:#0b1120;color:#e5e7eb;font-family:-apple-system,BlinkMacSystemFont,'Segoe UI',Roboto,sans-serif;line-height:1.45}.wrap{max-width:1280px;margin:0 auto;padding:24px}h1{margin:4px 0 6px;font-size:26px}h2{margin:0 0 14px;font-size:17px;color:#f8fafc}h3{margin:18px 0 8px;font-size:14px;color:#fca5a5}.hero{display:flex;justify-content:space-between;align-items:center;gap:16px;padding:20px 24px;background:#111827;border:1px solid #1f2937;border-radius:12px;margin-bottom:18px}.eyebrow{font-size:11px;text-transform:uppercase;letter-spacing:.08em;color:#38bdf8;font-weight:700}.meta{font-size:13px;color:#9ca3af}.mono{font-family:ui-monospace,SFMono-Regular,Menlo,monospace}.kpi-grid{display:grid;grid-template-columns:repeat(auto-fit,minmax(210px,1fr));gap:14px;margin-bottom:18px}.card,.panel{background:#111827;border:1px solid #1f2937;border-radius:12px;padding:16px 18px}.panel{margin-bottom:18px}.kpi-lbl{font-size:12px;color:#9ca3af;text-transform:uppercase;letter-spacing:.05em}.kpi-val{font-size:22px;font-weight:700;margin:6px 0}.kpi-sub{font-size:12px;color:#6b7280}.badge{display:inline-block;padding:3px 10px;border-radius:999px;font-size:12px;font-weight:700}.badge-ok{background:#064e3b;color:#6ee7b7}.badge-warn{background:#451a03;color:#fcd34d}.badge-err{background:#450a0a;color:#fca5a5}.badge-muted{background:#1f2937;color:#9ca3af}.text-err{color:#f87171}.muted{color:#9ca3af;font-size:13px}code{background:#1e293b;padding:2px 6px;border-radius:4px;font-size:12px}.pipeline{display:flex;flex-wrap:wrap;align-items:center;gap:8px}.stage-box{min-width:136px;padding:10px 12px;border-radius:8px;border:1px solid #334155;background:#0f172a}.stage-box.ok{border-color:#10b981}.stage-box.err{border-color:#ef4444;background:#2a0a0a}.stage-name{font-size:13px;font-weight:700;text-transform:capitalize}.stage-hash{font-size:12px;color:#93c5fd;margin:4px 0}.stage-stat{font-size:11px;color:#9ca3af}.pipe-arrow{font-size:18px;font-weight:700}.pipe-arrow.ok{color:#10b981}.pipe-arrow.err{color:#ef4444}.alert{padding:12px 14px;border-radius:8px;margin-bottom:14px;font-size:13px}.alert-warn{background:#451a03;border:1px solid #f59e0b;color:#fde68a}.alert-err{background:#450a0a;border:1px solid #ef4444;color:#fecaca}.svg-chart{width:100%;height:auto;display:block}.dag-scroll{overflow-x:auto;background:#0f172a;border-radius:10px;padding:6px}.svg-dag{display:block}.table-head{display:flex;flex-wrap:wrap;justify-content:space-between;align-items:center;gap:12px;margin-bottom:12px}.filters{display:flex;gap:8px}input,select{background:#0f172a;color:#f8fafc;border:1px solid #334155;border-radius:8px;padding:7px 10px;font-size:13px}.tbl-wrap{overflow-x:auto}table{width:100%;border-collapse:collapse;font-size:13px}th,td{text-align:left;padding:10px;border-bottom:1px solid #1f2937;vertical-align:top}th{color:#9ca3af;font-size:12px;text-transform:uppercase}.row-revoked{background:rgba(127,29,29,.32)}.cit{font-size:12px;margin-bottom:3px}.rev-item{font-size:12px;color:#fca5a5}.rev-log{margin:6px 0 0;padding-left:20px;font-size:13px;color:#fecaca}";
const DASHBOARD_JS: &str = "(function(){var q=document.getElementById('claim-search'),s=document.getElementById('claim-status-filter');if(!q||!s)return;function f(){var t=(q.value||'').toLowerCase(),st=s.value||'ALL';document.querySelectorAll('tr.claim-row').forEach(function(r){var okS=st==='ALL'||(r.getAttribute('data-status')||'')===st;var okT=!t||(r.textContent||'').toLowerCase().indexOf(t)!==-1;r.style.display=(okS&&okT)?'':'none';});}q.addEventListener('input',f);s.addEventListener('change',f);})();";

#[cfg(test)]
#[allow(clippy::expect_used, clippy::indexing_slicing, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::research::analysis::{ResearchReviewer, compute_paired_cluster_stats, tests::make_admitted_receipts};
    use crate::research::cli::{ResearchCommands, handle_command};
    use crate::research::protocol::{ModelStudyArm, tests::sample_study_draft};
    use crate::research::reporting::{citations_from_review, generate_research_report};
    use crate::research::{canonical_json_sha256, write_private_json_atomic};
    use serde_json::Value;

    fn write_sample_contract_chain(dir: &Path) {
        let tmpls = [
            r#"{"schema":"tv-prx-example/component/v1","purpose":"fixture_only","family":"toy_sparse_swiglu","e_original":8,"k":2,"new_to_old":[0,2,4,7],"old_to_new":[0,-1,1,-1,2,-1,-1,3],"protected":[2],"shared_preserved":true,"standalone":true,"parent_reads":0,"width_parent":4,"width_child":3,"channels":[[0,1,3],[0,1,3],[1,2,3],[0,2,3]],"layout_in":"f32_row","layout_out":"f32_row","tie_break":"original_id","payload_sha256":"873f4c64abdaeb9ec2e4aeb1dc91db3e29f6bb3d9c788127d985c4bffb51b114","tokenizer_sha256":"654a969c62ed645c366fd8f16e4f7be8721ec0a28a534519c49330cb19b03ab1"}"#,
            r#"{"schema":"tv-prx-example/handoff/v1","purpose":"fixture_only","evidence_kind":"fixture","status":"simulation_only","nonzero_hits":3,"mask_match":true,"revert_match":true,"access_granted":true,"data_roles":["train","calibration","dev"],"teacher_sha256":"f235241ec87873aed86eb48128f5acc5dfd904b82f7a2a0312a5c0ddeaa9a451","teacher_tokenizer_sha256":"654a969c62ed645c366fd8f16e4f7be8721ec0a28a534519c49330cb19b03ab1","unrecovered_sha256":"bc1c38d947cdf2b3e4a401196e4cf637756fdfcecd102c7fcd3ace288d726950","negative_case_sha256":"4a564fd0dbdae3802edb008809132609ec391bf2a1c648e08b2ee398a0e593e8","ablation_sha256":"3ade053180fa8f6f17f0227449f401d8cc4f47528440c0dd4323c2605f0b6b0e","split_policy_sha256":"7df5caa4d361dbb029b05151fa25504e26cd89291fdbc1a27f58efabc86113d8","previous_sha256":"{PREV}"}"#,
            r#"{"schema":"tv-prx-example/recipe/v1","purpose":"fixture_only","parameter_source_sha256":"873f4c64abdaeb9ec2e4aeb1dc91db3e29f6bb3d9c788127d985c4bffb51b114","teacher_sha256":"f235241ec87873aed86eb48128f5acc5dfd904b82f7a2a0312a5c0ddeaa9a451","train_tokenizer_sha256":"654a969c62ed645c366fd8f16e4f7be8721ec0a28a534519c49330cb19b03ab1","train_seeds":[41,42,43],"k":2,"max_ids":[0,2,4,7],"training_subnets":[[0,2,4,7],[0,2],[2,4,7]],"heldout_ids":[2,7],"trainable":["router","experts.down"],"frozen":["backbone","shared"],"uses_holdout_feedback":false,"stop_teacher_grad":true,"previous_sha256":"{PREV}"}"#,
            r#"{"schema":"tv-prx-example/study/v1","purpose":"fixture_only","seeds":[41,42,43],"split":"dev","paid_allowed":false,"candidate_sha256":"4ade8f61bdf38a17cdbce78447b4003a77107e1a05ab191b0b38af7efdc830a2","control_sha256":"8cb7aac3aa3fe9873f2c50478f1849a845ffd85aef4543ad4e45a2b5a57bd3fe","projects":["p01","p02"],"backend":"cpu","budget_millis":5000,"lease_epoch":1,"proposer":"planner","previous_sha256":"{PREV}"}"#,
            r#"{"schema":"tv-prx-example/receipt/v1","purpose":"fixture_only","candidate_sha256":"4ade8f61bdf38a17cdbce78447b4003a77107e1a05ab191b0b38af7efdc830a2","control_sha256":"8cb7aac3aa3fe9873f2c50478f1849a845ffd85aef4543ad4e45a2b5a57bd3fe","expected_epoch":1,"observed_epoch":1,"actual_backend":"cpu","executed_nodes":4,"spent_millis":100,"outstanding_millis":0,"runner":"worker-1","outcomes":[{"arm":"control","project":"p01","seed":41,"success":false},{"arm":"control","project":"p01","seed":42,"success":false},{"arm":"control","project":"p01","seed":43,"success":false},{"arm":"control","project":"p02","seed":41,"success":false},{"arm":"control","project":"p02","seed":42,"success":false},{"arm":"control","project":"p02","seed":43,"success":false},{"arm":"candidate","project":"p01","seed":41,"success":true},{"arm":"candidate","project":"p01","seed":42,"success":true},{"arm":"candidate","project":"p01","seed":43,"success":true},{"arm":"candidate","project":"p02","seed":41,"success":true},{"arm":"candidate","project":"p02","seed":42,"success":true},{"arm":"candidate","project":"p02","seed":43,"success":true}],"previous_sha256":"{PREV}"}"#,
            r#"{"schema":"tv-prx-example/verdict/v1","purpose":"fixture_only","reviewer":"ind-rev","decision":"SIMULATION_ONLY","release_allowed":false,"paired_delta_numerator":6,"paired_delta_denominator":6,"previous_sha256":"{PREV}"}"#,
        ];
        let mut prev = String::new();
        for (name, tmpl) in CONTRACT_CHAIN_NAMES.iter().zip(tmpls) {
            let val: Value = serde_json::from_str(&tmpl.replace("{PREV}", &prev)).expect("json");
            prev = canonical_json_sha256(&val).expect("sha");
            write_private_json_atomic(&dir.join(format!("{name}.json")), &val).expect("write");
        }
    }

    fn mk_claim(id: &str, sh: &str, rv: Option<&ReviewArtifact>, srcs: Vec<String>) -> ClaimRecord {
        let st = pick(rv.is_some(), ResearchConclusion::Supported, ResearchConclusion::Invalid);
        let cits = rv.map(citations_from_review).unwrap_or_default();
        let rd = rv.map(|r| r.review_digest.clone());
        let rev_id = rv.map_or("rev", |r| &r.reviewer_id);
        ClaimRecord::build(
            id,
            sh,
            rd,
            st,
            format!("Stmt {id}"),
            cits,
            srcs.clone(),
            srcs,
            vec![],
            vec![],
            rev_id,
            "2026-12-15T12:00:00Z",
        )
        .expect("c")
    }

    #[test]
    fn html_xss_escaping_blocks_script_injection_in_claims_and_reasons() {
        let xss = "<script>alert('xss')</script><img src=x onerror=alert(1)>";
        let (mut ledger, sh) = (ClaimLedger::new(), "1".repeat(64));
        let c = mk_claim(&format!("c-{xss}"), &sh, None, vec!["2".repeat(64)]);
        ledger.record_claim(c, None).expect("rec");
        let rsn = format!("reason {xss}");
        ledger.revoke(&sh, rsn, "auditor", "2026-12-15T12:05:00Z").expect("rev");
        let mut d = ResearchDashboardData::empty(format!("r-{xss}"));
        (d.study_digest, d.conclusion) = (sh, ResearchConclusion::Revoked);
        d.revocations.clone_from(&ledger.revocation_audit);
        populate_lineage(&mut d, None, &ledger, None);
        let html = render_research_dashboard_html(&d);
        assert!(!html.contains(xss) && html.contains("&lt;script&gt;alert(&#39;xss&#39;)&lt;/script&gt;"));
        assert!(!html.contains("http://") && !html.contains("https://"));
    }

    #[test]
    fn simpson_paradox_alert_triggers_on_b08_27_69pp_vs_3_50pp() {
        let mut cs: BTreeMap<String, Vec<(bool, bool)>> = (2..20)
            .map(|i| (format!("proj-{i:02}"), vec![(false, false); pick(i < 17, 4, 5)]))
            .collect();
        cs.insert("proj-00".to_owned(), (0..100).map(|i| (false, i < 50)).collect());
        cs.insert("proj-01".to_owned(), (0..20).map(|i| (false, i < 4)).collect());
        let (rw, pe, _, _) = compute_paired_cluster_stats(&cs, 2_000, 20_261_215, 0.95).expect("stats");
        let view = ClusterStatsView::from_estimands(pe, rw);
        assert!(view.simpson_alert && view.simpson_divergence_pp > 24.0);
        let mut d = ResearchDashboardData::empty("simpson");
        d.cluster_stats = Some(view);
        let html = render_research_dashboard_html(&d);
        assert!(html.contains("data-simpson-alert=\"true\"") && html.contains("Simpson's Paradox Warning"));
        assert!(html.contains("1,048,576"));
    }

    #[tokio::test]
    async fn e2e_report_emits_dashboard_and_cli_dashboard_renders_revocation_and_contracts() {
        let tmp = tempfile::tempdir().expect("tmp");
        let (rep_d, ctr_d) = (tmp.path().join("rep"), tmp.path().join("ctr"));
        let out = tmp.path().join("out.html");
        write_sample_contract_chain(&ctr_d);
        let draft = sample_study_draft();
        let m = draft.freeze("2026-12-15T12:00:00Z", None, None).expect("f");
        let rcpts = make_admitted_receipts(&m, "worker-dash", |t| t.arm == ModelStudyArm::Candidate);
        let rvw = ResearchReviewer::new("independent-reviewer", BTreeSet::new());
        let rv = rvw.review(&m, &rcpts, "2026-12-15T12:10:00Z").expect("rv");
        let (sd, rd) = (&m.study_digest, &rv.review_digest);
        let rj = format!(
            r#"{{"schema":"prx-research/reproduction/v1","study_digest":"{sd}","reproducer_id":"ind-repro","original_review_digest":"{rd}","recomputed_review_digest":"{rd}","input_file_digests":{{}},"matches_original":true,"mismatch_details":[],"reproduced_at":"2026-12-15T12:15:00Z"}}"#
        );
        let repro: ReproductionBundle = serde_json::from_str(&rj).expect("repro");
        let mut ledger = ClaimLedger::new();
        let c = mk_claim("claim-dash-1", sd, Some(&rv), m.draft.source_digests.clone());
        ledger.record_claim(c, Some(&rv)).expect("rec");
        let empty = BTreeSet::new();
        let b =
            generate_research_report("dash-rep-1", &rv, Some(&repro), &mut ledger, &[], &empty, &rep_d).expect("rep");
        let auto = std::fs::read_to_string(b.dashboard_path.expect("dp")).expect("r");
        assert!(auto.contains("dash-rep-1") && auto.contains("1,048,576") && auto.contains("REPRODUCED"));
        let s0 = &m.draft.source_digests[0];
        ledger
            .revoke(s0, "source errata found", "auditor-1", "2026-12-15T13:00:00Z")
            .expect("rev");
        write_private_json_atomic(&rep_d.join("claims_ledger.json"), &ledger).expect("w");
        write_private_json_atomic(&rep_d.join("study.json"), &m).expect("w");
        let cmd = ResearchCommands::Dashboard {
            dir: rep_d,
            out: out.clone(),
            contracts: Some(ctr_d),
        };
        let cli = handle_command(cmd, &Config::default()).await.expect("cli");
        assert!(cli.contains("\"REVOKED\"") && cli.contains("\"contract_chain_verified\": true"));
        let html = std::fs::read_to_string(&out).expect("r");
        assert!(html.contains("6/6 VERIFIED") && html.contains("node-revoked") && html.contains("row-revoked"));
        assert!(html.contains("source errata found"));
    }
}
