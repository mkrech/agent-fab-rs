Review the audit of this branch. The ticket `{{ inputs.ticket }}` asks whether a feature does what its spec promises; the answer is `audit.md` next to the spec, with a ticket for each gap. `git diff "$AGENT_FAB_BASE_BRANCH"...HEAD` shows it. A script has checked that no list item of the spec is left out and that every verdict has a proof. Whether the verdicts are true is your part.

The audit was written by a model that likes to find things done. Do not judge how it reads; try the program yourself.

1. Try to prove each `met` wrong. Take the point apart: every thing it names, every "all", "always" and "each". Look for the one input, order or second call for which it does not hold, and run it. The proof in the audit shows the easy case; take another one.
2. Run the proof of each `gap` as it stands: does it happen, and does the spec really ask for it? Then look for its siblings: the same mistake in another command, with another option, with the value missing. Would the ticket close all of it, and can its criteria be checked by someone who has not read the audit?
3. Is an `unchecked` or `none` an excuse? Try what can be tried. Does the ticket of an `open` or `declined` really cover the whole gap?
4. Read the text of the spec between the lists: is there a promise the audit left out?
5. Use the program across its tickets: what one part writes, the other reads.

Work in a temporary folder outside the repo where a trial writes files. Change nothing in the repo.

Each round costs another audit and review, so name everything at once:

- A required change is: a verdict that is wrong, also if only a part of the point does not hold; a promise of the spec that is missing in the audit; a gap that is none; a ticket that would not close its gap or names only some of the cases that fail; a proof that does something else than the audit says when it is run as it stands. It is required however unlikely or small it seems to you: whether a gap is worth closing is decided by the person who reads the audit, and they can only decide about what is in it. There is no list of observations beside the required changes.
- None is: style, wishes the spec does not mention, another proof beside one that works.

If the stages above show an earlier review (`review`) with Approve or Changes, this is a later round: check what it asked for, and try the verdicts that changed since.

Choose the label Approve if every verdict holds. Otherwise choose Changes and list all required changes in context_updates.review_notes, each with the point, the command you ran and what came out. The required changes come first, as long notes are cut at the end. After them, with either label, one short line per `met`: what you tried against it.
