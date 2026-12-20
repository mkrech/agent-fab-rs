# After an audit that found something missing: the ticket for the next audit, blocked by the tickets
# that cover it (verdicts gap and open).
# The path comes from the ticket field (agent-fab quotes the value itself).
set -e
ticket={{ inputs.ticket }}
issues=$(dirname "$ticket")
dir=$issues
[ "$(basename "$dir")" = issues ] && dir=$(dirname "$dir")
audit="$dir/audit.md"
todo=$(awk '
  /^[ \t]*(```|~~~)/ { fence = !fence; next }
  fence { next }
  /^## / { on = ($0 ~ /^## Points/); gap = 0; next }
  on && /^### / { gap = (tolower($2) ~ /^(gap|open)[^a-z]*$/); next }
  on && gap && /^[ \t*_-]*Tickets?[*_]*:/ {
    sub(/^[^:]*:/, "")
    k = split($0, part, /,|;|&| and /)
    for (i = 1; i <= k; i++) if (match(part[i], /[0-9]+/)) print substr(part[i], RSTART, RLENGTH)
  }' "$audit" | grep -E '^[0-9]+$' | sort -un | paste -sd, - | sed 's/,/, /g') || true
if [ -z "$todo" ]; then
  echo "No gap: the feature does what its spec promises, as far as the audit could check"
  exit 0
fi
for file in "$issues"/[0-9]*.md; do
  [ "$file" != "$ticket" ] || continue
  if grep -qE '^\*\*Workflow:\*\* audit-ticket' "$file" && ! grep -qiE '^[[:space:]>*_-]*\**status\**[[:space:]]*:[[:space:]*]*(resolved|done|closed|wontfix)' "$file"; then
    echo "The next audit is there already: $file"
    exit 0
  fi
done
last=$(for file in "$issues"/[0-9]*.md; do basename "$file" | sed -E 's/^0*([0-9]+).*/\1/'; done | sort -n | tail -1)
number=$(printf '%02d' $((last + 1)))
feature=$(basename "$dir")
file="$issues/$number-audit-$feature-again.md"
cat >"$file" <<TICKET
# $number: Audit $feature again

**What to build:** Nothing. Check whether the feature now does what \`$dir/spec.md\` promises, after the gaps of the last audit (\`$audit\`) were closed.

**Blocked by:** $todo

**Status:** ready-for-agent

**Workflow:** audit-ticket

- [ ] Every point of the spec has a verdict with its proof
- [ ] Every gap has a ticket
TICKET
echo "Still to do: ticket(s) $todo. Next audit: $file"
