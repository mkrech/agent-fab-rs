Check how far the current version meets the ticket `{{ inputs.ticket }}`, and propose the next version.

- Go through the acceptance criteria one by one, and through "What to build" for anything they leave out. Keep the ticket's scope.
- Check each against the current state in the worktree: read files, run commands and tests, try the behaviour. A ticked box or a claim in an earlier answer is no proof. What is only indirectly or uncertainly proven counts as not met.
- Also look for bugs in what this branch changed (`git diff "$AGENT_FAB_BASE_BRANCH"...HEAD`): a criterion is not met while a bug gets in its way.
- Change nothing in the repo, not even for a moment; to try how the tests react to broken code, use a copy outside it, without its `.git`.

If something is missing, name the one missing part with the greatest benefit that fits into a version, as a verifiable result (e.g. "`calc --help` shows all commands").

End your response with exactly one JSON object as the last thing in the text.

Every criterion met and proven:
{
  "outcome": "succeeded",
  "preferred_next_label": "Ticket done",
  "context_updates": { "next_version": "" }
}

Otherwise:
{
  "outcome": "succeeded",
  "preferred_next_label": "Next version",
  "context_updates": { "next_version": "The next concrete improvement." }
}
