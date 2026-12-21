# Merges the base branch into the run branch (lib/update.dot). Routing (output_schema="routing"):
#   up to date already, or merged cleanly: outcome succeeded (a clean merge is committed)
#   conflicts: the merge stays in progress with the conflict markers in the files, so the next
#     stage resolves them in place; outcome failed with preferred_next_label "conflicts" and the
#     files in context_updates.conflict_files
#   anything else (not a git repo, base missing, a merge already in progress): FAIL line, exit 1
base=$AGENT_FAB_BASE_BRANCH
if [ -z "$base" ]; then
  echo "FAIL: AGENT_FAB_BASE_BRANCH is not set"
  exit 1
fi
if ! git rev-parse --verify -q "$base^{commit}" >/dev/null; then
  echo "FAIL: base branch $base not found"
  exit 1
fi
if git rev-parse -q --verify MERGE_HEAD >/dev/null; then
  echo "FAIL: a merge is already in progress in the worktree; finish or abort it first"
  exit 1
fi
if git merge-base --is-ancestor "$base" HEAD; then
  echo "Already up to date with $base"
  echo '{"outcome":"succeeded"}'
  exit 0
fi
behind=$(git rev-list --count "HEAD..$base")
echo "Merging $behind commit(s) of $base into $(git rev-parse --abbrev-ref HEAD)"
git log --oneline "HEAD..$base" | head -20
if git -c user.name=agent-fab -c user.email=agent-fab@localhost merge --no-edit --no-stat -m "agent-fab: merge $base into the run" "$base" 2>&1; then
  echo "Merged $base without conflicts"
  echo '{"outcome":"succeeded"}'
  exit 0
fi
files=$(git diff --name-only --diff-filter=U)
if [ -z "$files" ]; then
  git merge --abort 2>/dev/null
  echo "FAIL: merging $base failed without conflicting files"
  exit 1
fi
echo "Conflicts while merging $base:"
printf '%s\n' "$files"
echo "FAIL: conflicts with $base in: $(printf '%s' "$files" | tr '\n' ' ')"
node -e 'console.log(JSON.stringify({ outcome: "failed", preferred_next_label: "conflicts", context_updates: { conflict_files: process.argv[1].split("\n").filter(Boolean).join(", ") } }))' "$files"
exit 1
