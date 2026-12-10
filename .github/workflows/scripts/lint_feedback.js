// Synchronize an actionable PR comment summarizing fast lint or documentation gate failures.
// Invoked from `.github/workflows/ci-run.yml` (`lint-feedback`) via `actions/github-script`.

const COMMENT_SIGNATURE = "<!-- ci-lint-feedback -->";
const PASSING_STATES = new Set(["success", "skipped"]);

module.exports = async function syncLintFeedbackComment({ github, context, core }) {
  const prNumber = context.payload.pull_request && context.payload.pull_request.number;
  if (!prNumber) {
    return; // non-PR event
  } // end PR guard

  const repoCoords = { owner: context.repo.owner, repo: context.repo.repo };
  const hasRustDiff = process.env.RUST_CHANGED === "true";
  const hasDocsDiff = process.env.DOCS_CHANGED === "true";

  const brokenGates = [];
  if (hasRustDiff && !PASSING_STATES.has(process.env.LINT_RESULT || "skipped")) {
    brokenGates.push("* `Lint Gate (Format + Clippy + Strict Delta)` reported a failure.");
  } // end default-features lint check
  if (hasRustDiff && !PASSING_STATES.has(process.env.LINT_DELTA_RESULT || "skipped")) {
    brokenGates.push("* `Lint Gate (Clippy, all features)` reported a failure.");
  } // end all-features lint check
  if (hasDocsDiff && !PASSING_STATES.has(process.env.DOCS_RESULT || "skipped")) {
    brokenGates.push("* `Docs Quality` reported a failure.");
  } // end docs quality check

  const issuesApi = github.rest.issues;
  const allComments = await github.paginate(issuesApi.listComments, {
    ...repoCoords, issue_number: prNumber, per_page: 100, // full page fetch
  });
  const priorNote = allComments.find(
    (entry) => typeof entry.body === "string" && entry.body.includes(COMMENT_SIGNATURE),
  );

  if (brokenGates.length === 0) {
    if (priorNote) {
      await issuesApi.deleteComment({ ...repoCoords, comment_id: priorNote.id });
    } // end stale comment removal
    core.info("All applicable lint and documentation gates succeeded.");
    return; // clean exit
  } // end zero-failure branch

  const workflowRunLink = `${context.serverUrl}/${repoCoords.owner}/${repoCoords.repo}/actions/runs/${context.runId}`;
  const bulletSection = brokenGates.join("\n");
  const markdownReport = `${COMMENT_SIGNATURE}
### OpenPRX CI Lint & Documentation Summary

Fast verification reported one or more gate failures on this pull request:
${bulletSection}

Full workflow logs: ${workflowRunLink}

Local verification commands:
* \`bash scripts/ci/rust_quality_gate.sh\`
* \`bash scripts/ci/rust_strict_delta_gate.sh\`
* \`bash scripts/ci/docs_quality_gate.sh\`
* \`python3 scripts/ci/docs_cjk_gate.py\``;

  if (priorNote) {
    await issuesApi.updateComment({ ...repoCoords, comment_id: priorNote.id, body: markdownReport });
  } else { // create fresh comment
    await issuesApi.createComment({ ...repoCoords, issue_number: prNumber, body: markdownReport });
  } // end comment upsert
};
