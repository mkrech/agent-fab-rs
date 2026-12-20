# First stage of audit-ticket: is there a spec to compare the feature with? Says which tickets are open
# and which a person declined (wontfix).
# The path comes from the ticket field (agent-fab quotes the value itself).
ticket={{ inputs.ticket }}
issues=$(dirname "$ticket")
dir=$issues
[ "$(basename "$dir")" = issues ] && dir=$(dirname "$dir")
if [ ! -s "$dir/spec.md" ]; then
  echo "FAIL: no spec: $dir/spec.md. An audit compares the finished feature with it; without one there is nothing to audit. Runs see only committed files"
  exit 1
fi
echo "Spec: $dir/spec.md"
echo "Audit: $dir/audit.md"
for file in "$issues"/[0-9]*.md; do
  [ "$file" = "$ticket" ] && continue
  [ -f "$file" ] || continue
  status=$(grep -iE '^[[:space:]>*_-]*\**status\**[[:space:]]*:' "$file" | head -1 |
    sed -E 's/^[^:]*:[[:space:]*_`]*//; s/[^[:alnum:]-].*//' | tr '[:upper:]' '[:lower:]')
  case "$status" in
    resolved | done | closed) ;;
    wontfix) echo "Declined ticket: $file" ;;
    *) echo "Open ticket: $file (${status:-no status})" ;;
  esac
done
