Deliver the next version of the ticket `{{ inputs.ticket }}`.

The ticket says what to build ("What to build") and how it is judged (the acceptance criteria, `- [ ]`). Read it and the feature's other files next to it, if they exist (`../spec.md`, the tickets it is blocked by). Build only this ticket.

How you work in versions:
- Every version is runnable, tested and usable on its own. After this stage the checks run; if they are green, the version is published.
- Deliver deliberately in steps, even if you could achieve more. Each version meets one or two of the acceptance criteria, or takes one of them a clear step further, complete with tests.
- If nothing of the ticket is built yet, v1 is only the core: the smallest part that can already be used sensibly.
- An earlier run may have built part of the ticket already (ticked criteria, code in the repo): check what is there and go on from it.
- If versions already exist, take the most important missing part. Use the suggestion of the last audit (above under "New since your last stage") and the user's feedback, which takes precedence.
- Plan a version so that it fits into the remaining time (see "Delivery status"). If little time is left, only a small, safe improvement.
- No versions that only document, clean up or restructure.
- Write or extend tests for the new behaviour and run the existing checks yourself before you finish.

In the ticket file, tick each acceptance criterion that is fully met now (`- [ ]` → `- [x]`). Change nothing else in the ticket: the workflow sets its Status at the end.

At the end in a few lines: what this version can do, what you checked, which criteria are still open.
