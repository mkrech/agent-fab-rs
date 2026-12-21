# Pushes the run branch to origin and opens a pull request (GitHub, gh) or merge request
# (GitLab, glab) against the base branch. An open request of the branch is reused, so the
# script can run again after CI fixes. The last line is routing JSON with pr_url
# (output_schema="routing"); the run then shows the link and merging with m is blocked.
#
# Forge: from the URL of origin (github / gitlab), or AGENT_FAB_FORGE=github|gitlab for
# self-hosted instances. Login: gh auth login / glab auth login; agent-fab handles no tokens.
# Title: PR_TITLE (environment of agent-fab), otherwise the run title (AGENT_FAB_TITLE);
# body: the plan.md of the run, or the file AGENT_FAB_PR_BODY (an autopilot pass: its tickets).
branch=$AGENT_FAB_BRANCH
base=$AGENT_FAB_BASE_BRANCH
title=${PR_TITLE:-${AGENT_FAB_TITLE:-"agent-fab: $branch"}}

# nothing to push: say so before gh/glab fail with "No commits between …"
if git rev-parse --verify --quiet "$base" >/dev/null && git diff --quiet "$base"...HEAD 2>/dev/null; then
  echo "FAIL: $branch has no changes against $base: nothing to create a pull/merge request for"
  exit 1
fi

url=$(git remote get-url origin 2>/dev/null)
forge=${AGENT_FAB_FORGE:-${PI_FAB_FORGE:-}}
if [ -z "$forge" ]; then
  case "$url" in
    *github*) forge=github ;;
    *gitlab*) forge=gitlab ;;
  esac
fi
case "$forge" in
  github) cli=gh ;;
  gitlab) cli=glab ;;
  *)
    echo "FAIL: origin (${url:-none}) is neither GitHub nor GitLab; set AGENT_FAB_FORGE=github or gitlab"
    exit 1
    ;;
esac
if ! command -v "$cli" >/dev/null 2>&1; then
  echo "FAIL: $cli is not installed (needed for $forge)"
  exit 1
fi

if ! "$cli" auth status >/dev/null 2>&1; then
  echo "FAIL: $cli is not logged in ($cli auth login)"
  exit 1
fi

if ! git push -u origin "HEAD:refs/heads/$branch" 2>&1; then
  echo "FAIL: push of $branch to origin failed"
  exit 1
fi

body=$(mktemp)
trap 'rm -f "$body"' EXIT
if [ -n "$AGENT_FAB_PR_BODY" ] && [ -f "$AGENT_FAB_PR_BODY" ]; then
  cat "$AGENT_FAB_PR_BODY" >"$body"
else
  printf 'Created by agent-fab (run %s, branch %s).\n' "$AGENT_FAB_RUN_ID" "$branch" >"$body"
  plan=$(git diff --name-only "$base"...HEAD | grep -E '(^|/)plan[.]md$' | head -n 1)
  if [ -n "$plan" ] && [ -f "$plan" ]; then
    printf '\n---\n\n' >>"$body"
    cat "$plan" >>"$body"
  fi
fi

# first value of a field from JSON on stdin (object or array of objects)
field() {
  node -e 'let s="";process.stdin.on("data",d=>s+=d).on("end",()=>{let j;try{j=JSON.parse(s||"null")}catch{j=null}const x=Array.isArray(j)?j[0]:j;process.stdout.write(x&&x[process.argv[1]]!=null?String(x[process.argv[1]]):"")})' "$1"
}

pr=""
if [ "$forge" = github ]; then
  pr=$(gh pr list --head "$branch" --state open --json url --limit 1 2>/dev/null | field url)
  if [ -z "$pr" ]; then
    out=$(gh pr create --base "$base" --head "$branch" --title "$title" --body-file "$body" 2>&1)
    echo "$out"
    pr=$(printf '%s\n' "$out" | grep -Eo 'https?://[^ ]+/pull/[0-9]+' | tail -n 1)
  fi
else
  # -f: glab puts the fields into the query and encodes them (the branch contains a slash)
  # --method GET is required: with fields glab defaults to POST (would try to create an MR)
  pr=$(glab api "projects/:id/merge_requests" --method GET -f state=opened -f source_branch="$branch" 2>/dev/null | field web_url)
  if [ -z "$pr" ]; then
    out=$(glab mr create --source-branch "$branch" --target-branch "$base" --title "$title" --description "$(cat "$body")" --yes 2>&1)
    echo "$out"
    pr=$(printf '%s\n' "$out" | grep -Eo 'https?://[^ ]+/merge_requests/[0-9]+' | tail -n 1)
  fi
fi

if [ -z "$pr" ]; then
  echo "FAIL: could not open the request with $cli (see output above)"
  exit 1
fi
echo "Request: $pr"
node -e 'console.log(JSON.stringify({ outcome: "succeeded", context_updates: { pr_url: process.argv[1] } }))' "$pr"
