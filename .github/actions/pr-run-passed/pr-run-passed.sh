#!/usr/bin/env bash
# Writes passed=true to $GITHUB_OUTPUT when the merge queue group's file tree equals the tree of
# its PR's head commit and the newest run of $WORKFLOW on that commit passed.
#
# Tree equality means the PR branch already contains the group's base, so the PR run tested the
# same files the group would merge: a pull_request run tests the PR merged into main, which equals
# the head tree when the head contains main; a pull_request_target run tests the head itself.
# A pull_request_target run uses the workflow file from main rather than from the PR, so a group
# that changes this workflow file always runs it.
#
# Prints the reason and writes nothing when any condition fails, so the caller runs its jobs.
set -euo pipefail

pr_pattern='^refs/heads/gh-readonly-queue/.+/pr-([0-9]+)-[0-9a-f]{40}$'
if [[ ! "$GROUP_REF" =~ $pr_pattern ]]; then
  echo "Cannot read the PR number from the group ref '$GROUP_REF'; running the jobs."
  exit 0
fi
pr="${BASH_REMATCH[1]}"

head_sha=$(gh api "repos/$REPO/pulls/$pr" --jq .head.sha)
head_tree=$(gh api "repos/$REPO/git/commits/$head_sha" --jq .tree.sha)
if [[ "$head_tree" != "$GROUP_TREE" ]]; then
  echo "The group's tree differs from PR #$pr's head $head_sha: main has commits the PR"
  echo "branch lacks, or the group holds more than one PR. Running the jobs."
  exit 0
fi

workflow_path=".github/workflows/$WORKFLOW"
base_blob=$(gh api "repos/$REPO/contents/$workflow_path?ref=$BASE_SHA" --jq .sha)
group_blob=$(gh api "repos/$REPO/contents/$workflow_path?ref=$GROUP_SHA" --jq .sha)
if [[ "$base_blob" != "$group_blob" ]]; then
  echo "PR #$pr changes $workflow_path; running the jobs."
  exit 0
fi

# The API lists runs newest first; a rerun updates the conclusion of its own run.
conclusion=$(gh api \
  "repos/$REPO/actions/workflows/$WORKFLOW/runs?event=$PR_EVENT&head_sha=$head_sha&per_page=1" \
  --jq '.workflow_runs[0].conclusion // "none"')
if [[ "$conclusion" != "success" ]]; then
  echo "The newest $PR_EVENT run of $WORKFLOW on $head_sha has conclusion '$conclusion';"
  echo "running the jobs."
  exit 0
fi

echo "$WORKFLOW passed on PR #$pr's head $head_sha, whose tree this group merges unchanged."
echo "passed=true" >>"$GITHUB_OUTPUT"
