# Checks the document of a research-ticket run: it is where it belongs, has its sections, nothing else
# changed, and its sources exist. Whether they say what the document claims is the review's part.
# The path comes from the ticket field (agent-fab quotes the value itself).
ticket={{ inputs.ticket }}
base=${AGENT_FAB_BASE_BRANCH:-main}
name=$(basename "$ticket")
dir=$(dirname "$ticket")
[ "$(basename "$dir")" = issues ] && dir=$(dirname "$dir")
doc="docs/research/$(basename "$dir")/$name"
bad=0
fail() {
  echo "FAIL: $*"
  bad=1
}

if [ ! -f "$doc" ]; then
  echo "FAIL: the document is missing: $doc"
  exit 1
fi

# only the document (and files next to it) and the ticket
changed=$( { git -c core.quotepath=off diff --name-only "$base"...HEAD; git -c core.quotepath=off diff --name-only HEAD; git -c core.quotepath=off ls-files --others --exclude-standard; } | sort -u)
while IFS= read -r file; do
  case "$file" in
    "" | "$ticket" | docs/research/*) ;;
    *) fail "a research ticket changes only its document and the ticket, not $file: restore it" ;;
  esac
done <<LIST
$changed
LIST

# the text of a section, without fenced code
section() {
  awk -v want="## $1" '
    /^[ \t]*(```|~~~)/ { fence = !fence; next }
    fence { next }
    /^## / { on = ($0 == want || index($0, want " ") == 1); next }
    on { print }' "$doc"
}
for heading in "Short answer" "Answers" "Comparison" "Tried out" "Uncertain" "Sources"; do
  if ! grep -q "^## $heading" "$doc"; then
    fail "the section \"## $heading\" is missing"
  elif [ "$heading" != "Tried out" ] && [ -z "$(section "$heading" | tr -d '[:space:]')" ]; then
    fail "the section \"## $heading\" is empty"
  fi
done

# every item of the ticket is repeated word for word, so that its answer stands below it
flat() { tr -d '*`' | tr -s '[:space:]' ' '; }
answers=$(section Answers | flat)
while IFS= read -r item; do
  item=$(printf '%s' "$item" | flat | sed -E 's/^ //; s/ $//')
  [ -n "$item" ] || continue
  printf '%s' "$answers" | grep -qF -- "$item" || fail "\"## Answers\" does not repeat this item of the ticket word for word, with its answer below: $item"
done <<LIST
$(sed -nE 's/^[[:space:]]*[-*][[:space:]]+\[[ xX]\][[:space:]]+//p' "$ticket")
LIST

sources=$(section Sources | sed -E 's/^[[:space:]]*[-*][[:space:]]+//' | grep -E '^\[[0-9]+\]')
[ -n "$sources" ] || fail "no source under \"## Sources\": one line each, \"- [1] https://… – what it says\""
# the text before the sources, where [n] names one: without code, in which brackets are something
# else, and [1, 2] as [1][2]
text=$(awk '/^[ \t]*(```|~~~)/ { fence = !fence; next } fence { next } /^## Sources/ { exit } { print }' "$doc" |
  sed -E -e 's/`[^`]*`//g' -e ':a' -e 's/\[([0-9]+), *([0-9])/[\1][\2/' -e 'ta')
# every number used has a source
for n in $(printf '%s\n' "$text" | grep -oE '\[[0-9]+\]' | tr -d '[]' | sort -un); do
  printf '%s\n' "$sources" | grep -q "^\[$n\]" || fail "[$n] is used in the text but is not under \"## Sources\""
done

codes=$(mktemp)
while IFS= read -r line; do
  [ -n "$line" ] || continue
  n=$(printf '%s' "$line" | sed -E 's/^\[([0-9]+)\].*/\1/')
  rest=$(printf '%s' "$line" | sed -E 's/^\[[0-9]+\][[:space:]]*//')
  printf '%s\n' "$text" | grep -qF "[$n]" || fail "source [$n] is not used in the text"
  # [title](link) and <link> count as the link
  rest=$(printf '%s' "$rest" | sed -E 's/^\[[^]]*\]\((https?:[^ ]*)\)/\1/; s/^<(https?:[^>]*)>/\1/')
  case "$rest" in
    http://* | https://*)
      url=$(printf '%s' "$rest" | sed -E 's/[[:space:]].*//; s/[.,;:]+$//')
      code=$(curl -sL -o /dev/null -w '%{http_code}' --proto '=http,https' --max-time 25 -A 'Mozilla/5.0 (compatible; link check)' "$url")
      rc=$?
      case "$rc:$code" in
        *:2* | 0:3*) echo online >>"$codes" ;;
        0:404 | 0:410) echo online >>"$codes"; fail "source [$n] does not exist ($code): $url (write brackets in a link as %28 and %29)" ;;
        6:*) echo "nohost $n $url" >>"$codes" ;;
        *)
          [ "$code" = 000 ] || echo online >>"$codes"
          echo "not checkable (HTTP $code, curl $rc), left to the review: [$n] $url"
          ;;
      esac
      ;;
    "file "*)
      # up to the dash before the explanation, so that a name may have blanks
      ref=$(printf '%s' "$rest" | sed -E 's/^file[[:space:]]+//; s/^`([^`]*)`.*/\1/; s/[[:space:]]+(–|—|-)[[:space:]].*//; s/:[0-9][-0-9:, ]*$//')
      [ -e "$ref" ] || ref=$(printf '%s' "$ref" | sed -E 's/[[:space:]].*//; s/[:,;].*//')
      [ -e "$ref" ] || fail "source [$n] names a file that does not exist: $ref"
      ;;
    "command "*) ;;
    *) fail "source [$n] is none of: a link, \"file <path>:<line>\", \"command \`…\`\"" ;;
  esac
done <<LIST
$sources
LIST
# a host that does not resolve is an invented one, unless nothing resolves: then this machine is offline
if grep -q '^nohost' "$codes"; then
  if grep -q '^online' "$codes"; then
    while read -r _ n url; do fail "source [$n]: there is no such host: $url"; done <<LIST
$(grep '^nohost' "$codes")
LIST
  else
    echo "not checkable, no host could be found (offline?): $(grep -c '^nohost' "$codes") link(s), left to the review"
  fi
fi
rm -f "$codes"

[ "$bad" = 0 ] || exit 1
echo "$doc: sections, $(printf '%s\n' "$sources" | wc -l | tr -d ' ') source(s) and changed files are fine"
