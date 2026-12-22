#!/bin/sh
# Builds once, then runs every group of tests at the same time.
set -u
cd "$(dirname "$0")/.."
"${CARGO:-cargo}" test --locked --workspace --no-run -q || exit 1
pids=
for group in "--lib" "--test decode" "--test library"; do
    # $group is two words.
    "${CARGO:-cargo}" test --locked -q -p rustbeef-core $group &
    pids="$pids $!"
done
"${CARGO:-cargo}" test --locked -q -p rustbeef &
pids="$pids $!"
failed=0
for pid in $pids; do wait "$pid" || failed=1; done
exit $failed
