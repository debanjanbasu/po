#!/usr/bin/env bash
# CI-only: run the Android scenario catalog in two serial partitions.
#
# One emulator hosts the catalog: `smoke` runs alone as the fail-fast
# partition, and only its success unlocks the rest of the registry-derived
# catalog. The remaining partition runs every other scenario once and reports
# all of its failures together. One process per scenario keeps account, app,
# and Veilid state isolated just as it does in the web catalog.
#
# This is a script file rather than an inline block because
# `android-emulator-runner` splits its `script:` input into one `sh -c` call
# per LINE (its own `parseScript`), so a multi-line shell block there is
# shredded into fragments: a `|| {` on one line and its `}` on another become
# two independent commands, and the job dies with "Syntax error: end of file
# unexpected (expecting \"}\")" before it runs a single scenario. One line in
# the workflow, one script file, and the logic is testable on a laptop.
#
# POSIX shell, not bash: the action runs it with `/usr/bin/sh` (dash), where a
# bash herestring (`<<<`) is parsed as a here-document and swallows the rest of
# the script.
#
# Env: ANDROID_SERIAL is set by the action to the emulator it owns, so the
# harness targets that emulator rather than spawning one of its own.

set -uo pipefail

# Per-scenario wall-clock bound. The harness's own waits are already bounded
# (120 s per marker), but an `adb install` retry or a wedged transport can
# burn much longer, and one stuck scenario would otherwise consume the whole
# job budget (240 min) with no report of which scenario hung.
#
# 10 minutes is comfortably above the slowest observed scenario (the S18 LAN
# wait alone is 120 s) and far below the job budget, so a hang shows up as a
# named failure instead of a timeout with no diagnosis.
SCENARIO_TIMEOUT="${SCENARIO_TIMEOUT:-600}"

scenarios=$(node test/run.ts --list --names --surfaces android) || {
  echo "::error::the harness could not list the Android catalog"
  exit 1
}
if [ -z "$scenarios" ]; then
  echo "::error::the registry named no Android scenario"
  exit 1
fi
if ! printf '%s\n' "$scenarios" | grep -Fxq -- smoke; then
  echo "::error::the Android catalog has no smoke fail-fast scenario"
  exit 1
fi

echo "Android catalog: $scenarios"
echo "::group::fail-fast partition: smoke"
timeout "$SCENARIO_TIMEOUT" node test/run.ts --scenario smoke --surfaces android || exit 1
echo "::endgroup::"

failed=""
# A file, not a pipe: `printf … | while …` runs the loop in a subshell, and
# POSIX shells do not propagate a subshell's variable assignments back to the
# parent — the `failed` list would always read empty and the job would pass
# with failures in it.
catalog=$(mktemp)
printf '%s\n' "$scenarios" > "$catalog"
while read -r scenario; do
  [ "$scenario" != smoke ] || continue
  echo "::group::remaining partition: $scenario"
  timeout "$SCENARIO_TIMEOUT" node test/run.ts --scenario "$scenario" --surfaces android || failed="$failed $scenario"
  echo "::endgroup::"
done < "$catalog"
rm -f "$catalog"

if [ -n "$failed" ]; then
  echo "::error::remaining-partition scenarios that failed:$failed"
  exit 1
fi
