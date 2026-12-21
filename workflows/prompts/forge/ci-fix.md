The CI of the pull/merge request failed. The output of the ci stage in the context contains the
logs of the failed jobs (tail).

1. Find the cause in the logs. Reproduce it locally with `.board/check.sh`, `.board/build.sh` or
   `.board/lint.sh` if they cover it.
2. Fix the cause in the code, not the CI configuration, unless the configuration itself is wrong
   (e.g. a missing setup step). Do not disable or skip tests.
3. Run the local checks again until they are green.

Only change what the failure needs. agent-fab commits your changes; the next stage pushes them and
waits for CI again.
