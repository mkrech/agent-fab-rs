# Checks the audit of an audit-ticket run: every point of the spec is there with a verdict and its proof,
# every gap has a ticket, and nothing else changed. Whether the verdicts are true is the review's part.
# The path comes from the ticket field (agent-fab quotes the value itself).
ticket={{ inputs.ticket }}
base=${AGENT_FAB_BASE_BRANCH:-main}
issues=$(dirname "$ticket")
dir=$issues
[ "$(basename "$dir")" = issues ] && dir=$(dirname "$dir")
spec="$dir/spec.md"
audit="$dir/audit.md"
bad=0
fail() {
  echo "FAIL: $*"
  bad=1
}
if [ ! -f "$audit" ]; then
  echo "FAIL: the audit is missing: $audit"
  exit 1
fi
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

# only the audit, the ticket, and new tickets next to it
start=$(git merge-base "$base" HEAD)
{
  git -c core.quotepath=off diff --no-renames --name-status "$start"
  git -c core.quotepath=off ls-files --others --exclude-standard | sed 's/^/A	/'
} | sort -u >"$tmp/changed"
: >"$tmp/new"
while IFS='	' read -r how file; do
  case "$file" in
    "$ticket" | "$audit") ;;
    "$issues"/[0-9]*.md)
      if [ "$how" = A ]; then echo "$file" >>"$tmp/new"; else fail "an audit does not change other tickets: restore $file"; fi
      ;;
    *) fail "an audit changes no code, only $audit, and adds tickets, not $file: restore it" ;;
  esac
done <"$tmp/changed"

# the audit's points as lines: number, verdict, quote, proof and reason there (1/0), tickets; and
# each point's quote as one line. A line may be a list item or bold, a ticket may have its title.
awk -v quotes="$tmp/quotes" '
  function flush() { if (n) { print n "\t" verdict "\t" (quote != "") "\t" proof "\t" reason "\t" tickets; print quote > quotes } }
  function rest(line) { sub(/^[^:]*:[*_]*[ \t]*/, "", line); return line }
  /^[ \t]*(```|~~~)/ { fence = !fence; next }
  fence { next }
  /^## / { flush(); n = 0; on = ($0 ~ /^## Points/); next }
  !on { next }
  /^###([ \t]|$)/ { flush(); n = ++count; verdict = tolower($2); gsub(/[^a-z]/, "", verdict); if (verdict == "") verdict = "missing"; proof = reason = 0; quote = tickets = ""; next }
  !n { next }
  /^[ \t]*>/ { line = $0; sub(/^[ \t]*>[ \t]*/, "", line); if (line != "") quote = quote " " line; next }
  /^[ \t*_-]*Proof[*_]*:/ { if ($0 ~ /`[^`]+`/) proof = 1 }
  /^[ \t*_-]*Reason[*_]*:/ { if (rest($0) != "") reason = 1 }
  /^[ \t*_-]*Tickets?[*_]*:/ {
    k = split(rest($0), part, /,|;|&| and /)
    for (i = 1; i <= k; i++) if (match(part[i], /[0-9]+/)) tickets = tickets " " substr(part[i], RSTART, RLENGTH)
  }
  END { flush() }' "$audit" >"$tmp/points"
touch "$tmp/quotes"
[ -s "$tmp/points" ] || fail "no point under \"## Points\" in $audit"

: >"$tmp/named"
# the file of a ticket number, 7 or 07
file_of() {
  for f in "$issues"/[0-9]*.md; do
    [ "$(basename "$f" | sed -E 's/^0*([0-9]+).*/\1/')" = "$(echo "$1" | sed -E 's/^0*([0-9])/\1/')" ] && echo "$f"
  done | head -1
}
# the status as the board reads it: the first word of the Status line, in lower case
status_of() {
  grep -iE '^[[:space:]>*_-]*\**status\**[[:space:]]*:' "$1" | head -1 | sed -E 's/^[^:]*:[[:space:]*_`]*//; s/[^[:alnum:]-].*//' | tr '[:upper:]' '[:lower:]'
}
while IFS='	' read -r n verdict quote proof reason tickets; do
  at="point $n ($verdict)"
  [ "$quote" = 1 ] || fail "$at does not quote the spec (> the point, word for word)"
  case "$verdict" in
    met | gap) [ "$proof" = 1 ] || fail "$at has no line \"Proof:\" with the command, test or file in backticks" ;;
    unchecked | none) [ "$reason" = 1 ] || fail "$at has no line \"Reason:\"" ;;
    open | declined) ;;
    *) fail "point $n has the verdict \"$verdict\", not met, gap, open, declined, unchecked or none" ;;
  esac
  case "$verdict" in
    gap | open | declined)
      [ -n "$(echo "$tickets" | tr -d ' ')" ] || fail "$at names no ticket (Ticket: 07)"
      for number in $tickets; do
        file=$(file_of "$number")
        if [ -z "$file" ]; then
          fail "$at names ticket $number, which is not in $issues"
        elif [ "$file" = "$ticket" ]; then
          fail "$at names the audit's own ticket"
        elif [ "$verdict" = gap ]; then
          grep -qxF "$file" "$tmp/new" || fail "$at names $file, which was there before: write a new ticket for the gap, or use the verdict open if that ticket is still open and covers it"
          echo "$file" >>"$tmp/named"
        elif [ "$verdict" = declined ]; then
          [ "$(status_of "$file")" = wontfix ] || fail "$at names $file, whose status is not wontfix: only a person declines a gap"
        else
          case "$(status_of "$file")" in
            resolved | done | closed | wontfix) fail "$at names $file, which is done: then the point is met or a gap" ;;
          esac
        fi
      done
      ;;
  esac
done <"$tmp/points"

# every list item of the spec is quoted word for word, with the lines it goes on in. Longer items take
# their place in the quotes first, so that a short one is not found inside of them.
flat() { tr -d '*`\r' | tr '\t' ' ' | tr -s ' ' | sed -E 's/^ //; s/ $//'; }
flat <"$tmp/quotes" >"$tmp/flat-quotes"
awk '
  function flush() { if (item != "") print item; item = "" }
  /^[ \t]*(```|~~~)/ { flush(); fence = !fence; next }
  fence { next }
  /^[ \t]*([-*+]|[0-9]+[.)])[ \t]+/ {
    flush()
    sub(/^[ \t]*([-*+]|[0-9]+[.)])[ \t]+/, ""); sub(/^\[[ xX]\][ \t]+/, "")
    item = $0
    next
  }
  /^[ \t\r]*$/ || /^#/ || /^[ \t]*\|/ { flush(); next }
  item != "" { item = item " " $0 }
  END { flush() }' "$spec" | flat | grep -v '^$' >"$tmp/items"
awk '
  NR == FNR { quotes = quotes "\n" $0; next }
  { item[++n] = $0 }
  END {
    for (round = 1; round <= n; round++) {
      best = 0
      for (i = 1; i <= n; i++) if (!(i in seen) && (!best || length(item[i]) > length(item[best]))) best = i
      seen[best] = 1
      at = index(quotes, item[best])
      if (at) quotes = substr(quotes, 1, at - 1) "\n" substr(quotes, at + length(item[best]))
      else missing[best] = 1
    }
    for (i = 1; i <= n; i++) if (i in missing) print item[i]
  }' "$tmp/flat-quotes" "$tmp/items" >"$tmp/missing"
while IFS= read -r item; do
  fail "this point of the spec has no block of its own in the audit that quotes it word for word: $item"
done <"$tmp/missing"

# the new tickets: named by a gap, and in the form the board reads
while IFS= read -r file; do
  grep -qxF "$file" "$tmp/named" || fail "$file belongs to no gap in the audit"
  number=$(basename "$file" | sed -E 's/^([0-9]+).*/\1/')
  for other in "$issues"/[0-9]*.md; do
    [ "$other" != "$file" ] && [ "$(basename "$other" | sed -E 's/^0*([0-9]+).*/\1/')" = "$(echo "$number" | sed -E 's/^0*([0-9])/\1/')" ] &&
      fail "$file: number $number is taken by $other, use the next free one"
  done
  grep -qE "^# $number: ." "$file" || fail "$file does not begin with \"# $number: <title>\""
  grep -qE '^\*\*Status:\*\* ready-for-agent[[:space:]]*$' "$file" || fail "$file has no line \"**Status:** ready-for-agent\""
  grep -qE '^\*\*Blocked by:\*\* .' "$file" || fail "$file has no line \"**Blocked by:** None\" (or the numbers)"
  grep -qE '^- \[ \] .' "$file" || fail "$file has no acceptance criterion (- [ ] …)"
done <"$tmp/new"

[ "$bad" = 0 ] || exit 1
[ -s "$tmp/items" ] || echo "The spec has no list: whether a point is left out is the review's part"
count() { cut -f2 "$tmp/points" | grep -cx "$1"; }
echo "$audit: $(wc -l <"$tmp/points" | tr -d ' ') points: $(count met) met, $(count gap) gap, $(count open) open, $(count declined) declined, $(count unchecked) unchecked, $(count none) none; $(wc -l <"$tmp/new" | tr -d ' ') new ticket(s)"
