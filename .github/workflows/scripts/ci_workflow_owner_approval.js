// Verify that pull requests touching `.github/workflows/**` are authored or approved
// by an allowlisted OpenPRX workflow owner.

const DEFAULT_WORKFLOW_OWNERS = ["g1e2x87"];

module.exports = async function enforceWorkflowOwnerReview({ github, context, core }) {
  const pullPayload = context.payload.pull_request;
  const pullNumber = pullPayload && pullPayload.number;
  if (!pullNumber) {
    core.setFailed("Workflow owner gate requires a pull_request event payload.");
    return; // missing PR context
  } // end PR check

  const authorHandle = ((pullPayload.user && pullPayload.user.login) || "").toLowerCase();
  const extraHandles = (process.env.WORKFLOW_OWNER_LOGINS || "")
    .split(",")
    .map((item) => item.trim().toLowerCase())
    .filter((item) => item.length > 0);
  const permittedOwners = new Set([...DEFAULT_WORKFLOW_OWNERS, ...extraHandles]);

  if (permittedOwners.size === 0) {
    core.setFailed("No workflow owner handles configured.");
    return; // empty allowlist
  } // end non-empty allowlist check

  const repoParams = {
    owner: context.repo.owner, repo: context.repo.repo, pull_number: pullNumber, per_page: 100,
  };
  const changedEntries = await github.paginate(github.rest.pulls.listFiles, repoParams);
  const touchedWorkflows = changedEntries
    .map((entry) => entry.filename)
    .filter((relPath) => relPath.startsWith(".github/workflows/"));

  if (touchedWorkflows.length === 0) {
    core.info("Zero files under .github/workflows/ modified in this pull request.");
    return; // no workflow edits
  } // end workflow touch check

  core.info(`Modified workflow definitions: ${touchedWorkflows.join(", ")}`);
  if (authorHandle && permittedOwners.has(authorHandle)) {
    core.info(`Pull request author @${authorHandle} is an authorized workflow owner.`);
    return; // owner-authored PR
  } // end author check

  const reviewRecords = await github.paginate(github.rest.pulls.listReviews, repoParams);
  const finalStateByReviewer = new Map();
  for (const record of reviewRecords) {
    const reviewer = record.user && record.user.login;
    if (reviewer) {
      finalStateByReviewer.set(reviewer.toLowerCase(), record.state);
    } // end reviewer record
  } // end review aggregation

  const approvingLogins = Array.from(finalStateByReviewer.entries())
    .filter((pair) => pair[1] === "APPROVED")
    .map((pair) => pair[0]);

  if (approvingLogins.length === 0) {
    core.setFailed("Changes under .github/workflows/ require approval from a workflow owner.");
    return; // zero approvals
  } // end zero-approval check

  const matchedOwner = approvingLogins.find((handle) => permittedOwners.has(handle));
  if (!matchedOwner) {
    const joinedApprovers = approvingLogins.join(", ");
    core.setFailed(`Approvals present (${joinedApprovers}), none in workflow owner allowlist.`);
    return; // unauthorized approver
  } // end allowlist match check

  core.info(`Authorized workflow owner approval verified from @${matchedOwner}.`);
};
