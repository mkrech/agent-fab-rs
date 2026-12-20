# Implement a ticket

Ticket: `{{ inputs.ticket }}` (a Markdown file in this repo, written by /to-tickets)

1. Read the ticket. "What to build" is the behaviour to deliver; the `- [ ]` items are the acceptance criteria, all of them must hold when you are done.
2. Read the feature's other files next to it for context, if they exist: the spec (`../spec.md`), a `plan.md`, and the tickets it is blocked by (already done). Read `GLOSSARY.md` and ADRs under `docs/adr/` if they exist, and use their terms.
3. Read the code the ticket touches. Make the change easy first if needed (a small prefactor), then make the change.
4. Build exactly this ticket: a complete vertical slice through every layer it needs, nothing from other tickets. If the ticket conflicts with the code, decide sensibly and say so in your answer.
5. Write or extend tests for every acceptance criterion and run them.
6. In the ticket file, tick each acceptance criterion you met (`- [ ]` → `- [x]`). Change nothing else in the ticket: the workflow sets its Status at the end.

If a review above asked for changes, the ticket is built already: fix everything the reviews list, with a test where one was missing, and leave the rest as it is.

At the end, list the acceptance criteria with how each is met (test or change), and anything you could not meet.
