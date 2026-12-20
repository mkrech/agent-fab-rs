Review this branch's changes against the ticket `{{ inputs.ticket }}`. They are shown by `git diff "$AGENT_FAB_BASE_BRANCH"...HEAD`; a plain `git diff` is empty, as agent-fab commits after every stage.

Your part is whether the ticket is done. Another review after you looks for bugs, security and design in the code; leave those to it, unless one keeps a criterion from being met.

1. Read the ticket and the feature's other files next to it, if they exist (`../spec.md`, the tickets it is blocked by).
2. Go through the acceptance criteria one by one. For each, find the code that meets it and the test that proves it, and run what you need to see it work. A ticked box or a claim in an earlier answer is no proof. Without proof the criterion is not met.
3. Check the tests: would they fail if the behaviour broke? To try it, break the code in a copy in a temporary folder, never in the repo itself, and leave `.git` out of the copy: it would still belong to this run. Is a case missing that a criterion names or implies?
4. Check that only this ticket was built, and that what the ticket says beside the criteria holds, too.

If the stages above show an earlier criteria review (`review`) with Approve, this is a later round: look at what changed since (`git log --oneline` has a commit for each stage that changed files), run the tests, and check again only the criteria that touches.

Change nothing in the repo, not even for a moment, and remove what your own runs left in the repo (`git status --short`). Name everything at once, do not stop at the first criterion that fails: the agent gets your findings together with those of the other review.

Choose the label Approve only if every criterion is met and proven and you found nothing that must change. Otherwise choose Changes and list all required changes in context_updates.review_notes, each with its file and what is wrong.
