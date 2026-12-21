# Resolve merge conflicts

This run's branch is being brought up to date with `{{ inputs.base }}`: `git merge {{ inputs.base }}` is in progress in this worktree and stopped with conflicts.

Run task: {{ inputs.task }}

1. Look at what is in conflict: `git status` lists the unmerged files, `git diff` shows the `<<<<<<<` markers.
2. Understand both sides before editing:
   - **this run's change:** `git log --oneline {{ inputs.base }}..HEAD` and `git diff {{ inputs.base }}...HEAD`, and its task above (a ticket under `.scratch/` if it names one)
   - **what landed on {{ inputs.base }} meanwhile:** `git log --oneline HEAD..{{ inputs.base }}` and `git diff HEAD...{{ inputs.base }}`; if those commits are merged board runs, their tickets under `.scratch/*/issues/` say what they were for
3. Resolve every conflict so that **both** keep working: keep the base branch's behaviour and add this run's on top. Do not drop either side to make the conflict go away. Usually that means combining both edits (e.g. both new entries in a table, both new tests), not choosing one.
4. Remove every conflict marker, `git add` the files, and commit the merge (`git commit --no-edit`). Do not abort the merge, do not rebase, do not reset.
5. Run the tests if you can.

In a ticket file, keep the base's version of everything except this run's own ticket.

At the end, list each conflict and how you resolved it.
