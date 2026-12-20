# Checks of a run (runs in the worktree). Convention for .board/check.sh: docs/workflows.md, section "Checks".
# Without .board/check.sh only npm test when package.json exists, otherwise red: no run goes green without anything being checked.
if [ -f .board/check.sh ]; then
  sh .board/check.sh
  exit $?
fi
if [ -f package.json ]; then
  npm test
  exit $?
fi
echo 'FAIL: No check configured, create .board/check.sh (template: agent-fab init)'
exit 1
