# Waits for the CI of the run branch: GitHub checks of the pull request (gh pr checks --watch)
# or the latest GitLab pipeline of the branch. Green: exit 0. Red: the logs of the failed
# jobs (tail) and a FAIL line, exit 1; the next stage reads them from the context.
# Routing (output_schema="routing"): the last line is routing JSON. Green: outcome succeeded.
# Red CI: preferred_next_label "ci_red", so a workflow can send only real CI failures to a fix
# stage (condition="preferred_label=ci_red"); every other failure (gh/glab missing or logged
# out, API error, timeout of the node) has no label and ends the run with its FAIL line.
# Without CI (no checks or pipeline within about a minute) the step counts as green; a missing or
# logged-out gh/glab fails with a FAIL line instead, and so do API errors once their retries are used up. GitLab pipelines that are
# skipped or wait for a manual job count as done.
# A read error of the forge API (e.g. "GraphQL: Something went wrong") is retried a few times in a
# row before the step fails, so a short hiccup of GitHub or GitLab does not end the run; a
# successful read starts the count again, so hiccups spread over a long CI wait do not add up.
# Limit the wait with timeout on the node, e.g. timeout="60m". AGENT_FAB_CI_POLL: seconds between
# polls (default 15), AGENT_FAB_CI_APPEAR: polls of 5 s to wait for CI to show up (default 12),
# AGENT_FAB_CI_RETRIES: retries after read errors (default 3), AGENT_FAB_CI_RETRY_WAIT: seconds
# between them (default 10).
branch=$AGENT_FAB_BRANCH
poll=${AGENT_FAB_CI_POLL:-${PI_FAB_CI_POLL:-15}}
appear=${AGENT_FAB_CI_APPEAR:-${PI_FAB_CI_APPEAR:-12}}
retries=${AGENT_FAB_CI_RETRIES:-${PI_FAB_CI_RETRIES:-3}}
retry_wait=${AGENT_FAB_CI_RETRY_WAIT:-${PI_FAB_CI_RETRY_WAIT:-10}}
# not a whole number: the default, instead of a broken comparison (and endless retries) later
number() { case $1 in '' | *[!0-9]*) echo "$2" ;; *) echo "$1" ;; esac; }
poll=$(number "$poll" 15)
appear=$(number "$appear" 12)
retries=$(number "$retries" 3)
retry_wait=$(number "$retry_wait" 10)

url=$(git remote get-url origin 2>/dev/null)
forge=${AGENT_FAB_FORGE:-${PI_FAB_FORGE:-}}
if [ -z "$forge" ]; then
  case "$url" in
    *github*) forge=github ;;
    *gitlab*) forge=gitlab ;;
  esac
fi

field() {
  node -e 'let s="";process.stdin.on("data",d=>s+=d).on("end",()=>{let j;try{j=JSON.parse(s||"null")}catch{j=null}const x=Array.isArray(j)?j[0]:j;process.stdout.write(x&&x[process.argv[1]]!=null?String(x[process.argv[1]]):"")})' "$1"
}

# routing JSON as the last line of the output (see header)
green() {
  echo '{"outcome":"succeeded"}'
  exit 0
}
red() {
  echo "FAIL: $1"
  echo '{"outcome":"failed","preferred_next_label":"ci_red"}'
  exit 1
}
# a read error of the forge API: wait and let the caller try again; after $retries in a row fail
# without a label, so the run ends with the reason. Callers reset errors after a good read.
errors=0
read_error() {
  errors=$((errors + 1))
  if [ "$errors" -gt "$retries" ]; then
    echo "$1"
    if [ "$retries" = 1 ]; then echo "FAIL: $2 (after 1 retry)"; else echo "FAIL: $2 (after $retries retries)"; fi
    exit 1
  fi
  echo "Read error, retry $errors of $retries in ${retry_wait}s: $(printf '%s\n' "$1" | head -n 1)"
  sleep "$retry_wait"
}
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

if [ "$forge" = github ]; then
  # checks need a moment after the push to show up
  i=0
  while :; do
    out=$(gh pr checks "$branch" --json name 2>&1)
    code=$?
    if [ -n "$(printf '%s' "$out" | field name)" ]; then break; fi
    if [ "$code" -ne 0 ] && ! printf '%s' "$out" | grep -qi 'no checks reported'; then
      read_error "$out" "could not read the checks of $branch"
      continue
    fi
    errors=0
    i=$((i + 1))
    if [ "$i" -gt "$appear" ]; then
      echo "No CI checks reported for $branch, nothing to wait for"
      green
    fi
    sleep 5
  done
  # --watch also fails on errors of gh itself (login expired, network, API). Only checks in the
  # bucket fail or cancel count as a red CI (canceled as on GitLab). Checks still running or
  # unreadable are a read error: watch again, and after the retries end the run without the
  # ci_red label, so it does not reach the fix stage. The count starts afresh here; within this
  # loop it adds up, since checks that keep running after each failed watch would retry forever.
  errors=0
  while :; do
    if gh pr checks "$branch" --watch --interval "$poll" 2>&1; then
      echo "CI green"
      green
    fi
    checks=$(gh pr checks "$branch" --json name,bucket 2>&1)
    verdict=$(printf '%s' "$checks" | node -e 'let s="";process.stdin.on("data",d=>s+=d).on("end",()=>{let j;try{j=JSON.parse(s)}catch{j=null}if(!Array.isArray(j)){console.log("error");return}const b=j.map(c=>c&&c.bucket);console.log(b.some(x=>x==="fail"||x==="cancel")?"red":b.some(x=>x==="pending")?"pending":"green")})')
    case "$verdict" in
      red) break ;;
      green)
        echo "CI green (all checks passed after gh pr checks --watch failed)"
        green
        ;;
      pending) read_error "gh pr checks --watch stopped, checks still running" "gh pr checks --watch failed while checks of $branch are still running (see gh output above)" ;;
      error) read_error "$checks" "gh pr checks --watch failed and the checks of $branch could not be read" ;;
    esac
  done
  run=$(gh run list --branch "$branch" --status failure --limit 1 --json databaseId 2>/dev/null | field databaseId)
  if [ -n "$run" ]; then
    echo "--- failed jobs of run $run (tail) ---"
    gh run view "$run" --log-failed 2>&1 | tail -n 150
  fi
  red "CI checks of $branch failed"
else
  i=0
  while :; do
    # -f: glab puts the fields into the query and encodes them (the branch contains a slash)
    # --method GET is required: with fields glab defaults to POST, which would start a pipeline
    if ! json=$(glab api "projects/:id/pipelines" --method GET -f ref="$branch" -f per_page=1 2>&1); then
      read_error "$json" "could not read the pipelines of $branch"
      continue
    fi
    errors=0
    status=$(printf '%s' "$json" | field status)
    case "$status" in
      success | skipped)
        echo "CI done: $status (pipeline $(printf '%s' "$json" | field web_url))"
        green
        ;;
      manual)
        echo "Pipeline waits for a manual job, not waiting for it ($(printf '%s' "$json" | field web_url))"
        green
        ;;
      failed | canceled)
        pipeline=$(printf '%s' "$json" | field id)
        echo "Pipeline $pipeline: $status"
        jobs=$(glab api "projects/:id/pipelines/$pipeline/jobs" --method GET -f "scope[]=failed" 2>/dev/null)
        for job in $(printf '%s' "$jobs" | node -e 'let s="";process.stdin.on("data",d=>s+=d).on("end",()=>{for(const j of JSON.parse(s||"[]"))console.log(String(j.id))})'); do
          echo "--- job $job (tail) ---"
          glab api "projects/:id/jobs/$job/trace" 2>&1 | tail -n 100
        done
        red "CI pipeline of $branch $status"
        ;;
      "")
        i=$((i + 1))
        if [ "$i" -gt "$appear" ]; then
          echo "No pipeline for $branch, nothing to wait for"
          green
        fi
        sleep 5
        ;;
      *)
        echo "Pipeline: $status"
        sleep "$poll"
        ;;
    esac
  done
fi
