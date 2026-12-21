# After an agent resolved the conflicts of merging the base (lib/update.dot): no conflict
# markers left, no file still unmerged, and the merge committed. Commits the merge if the agent
# resolved the files but did not commit. Red with a FAIL line otherwise; the resolve stage gets
# the output.
base=$AGENT_FAB_BASE_BRANCH
fail=0
unmerged=$(git diff --name-only --diff-filter=U)
if [ -n "$unmerged" ]; then
  echo "Still unmerged (resolve them, then git add):"
  printf '%s\n' "$unmerged"
  fail=1
fi
# markers in tracked files that the merge touched: <<<<<<<, ======= and >>>>>>> at line starts
touched=$(git diff --name-only "$base" 2>/dev/null; git diff --name-only --cached 2>/dev/null; git diff --name-only 2>/dev/null)
markers=$(printf '%s\n' "$touched" | sort -u | while read -r f; do
  [ -f "$f" ] || continue
  if grep -nE '^(<{7}|>{7})( |$)|^={7}$' "$f" >/dev/null 2>&1; then
    grep -nE '^(<{7}|>{7})( |$)|^={7}$' "$f" | head -3 | sed "s|^|$f:|"
  fi
done)
if [ -n "$markers" ]; then
  echo "Conflict markers left:"
  printf '%s\n' "$markers"
  fail=1
fi
if [ "$fail" -ne 0 ]; then
  echo "FAIL: the conflicts with $base are not resolved yet"
  exit 1
fi
if git rev-parse -q --verify MERGE_HEAD >/dev/null; then
  git add -A
  git -c user.name=agent-fab -c user.email=agent-fab@localhost commit -q --no-verify --no-edit 2>&1 || {
    echo "FAIL: could not commit the merge of $base"
    exit 1
  }
  echo "Committed the merge of $base"
fi
if ! git merge-base --is-ancestor "$base" HEAD; then
  echo "FAIL: $base is not merged into the run (the merge was aborted or reset?)"
  exit 1
fi
echo "Conflicts with $base resolved"
