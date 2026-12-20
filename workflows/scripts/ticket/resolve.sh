# Marks the run's ticket as done (last stage of the ticket workflows): sets its "Status:" line to resolved (kept bold
# if it was), or adds one below the title. The run commits it; the merge brings it into the base
# branch, and the board then counts the ticket as done, which frees the tickets it blocked.
# The path comes from the ticket field (agent-fab quotes the value itself).
set -e
file={{ inputs.ticket }}
if [ -z "$file" ] || [ ! -f "$file" ]; then
  echo "FAIL: ticket not found: $file"
  exit 1
fi
# the place is given, as with an isolation only TMPDIR can be written to
tmp=$(mktemp "${TMPDIR:-/tmp}/fab.XXXXXX")
# the first Status line, plain or bold (**Status:** x, **Status**: x, Status: x)
if grep -qiE '^[[:space:]>*_-]*\**status\**[[:space:]]*:' "$file"; then
  awk 'BEGIN { done = 0 }
    !done && tolower($0) ~ /^[ \t>*_-]*\**status\**[ \t]*:/ {
      match($0, /^[ \t>*_-]*\**[Ss][Tt][Aa][Tt][Uu][Ss]\**[ \t]*:\**/)
      print substr($0, 1, RLENGTH) " resolved"
      done = 1
      next
    }
    { print }' "$file" >"$tmp"
else
  # no Status line: add one after the first heading (or at the top)
  awk 'BEGIN { done = 0 }
    { print }
    !done && /^#[ \t]/ { print ""; print "**Status:** resolved"; done = 1 }
    END { if (!done) { print ""; print "**Status:** resolved" } }' "$file" >"$tmp"
fi
cat "$tmp" >"$file"
rm -f "$tmp"
echo "Ticket $file: Status resolved"
grep -iE '^[[:space:]>*_-]*\**status\**[[:space:]]*:' "$file" | head -1
