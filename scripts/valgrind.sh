#!/bin/sh
# Leak check under valgrind (Linux). Slow: expect a long start-up.
# Usage: scripts/valgrind.sh [folderfox args...]   -> report in valgrind.log
set -e
cd "$(dirname "$0")/.."
command -v valgrind >/dev/null || { echo "valgrind is not installed" >&2; exit 1; }
cargo build
exec valgrind --leak-check=full --show-leak-kinds=definite --track-origins=yes \
    --suppressions=scripts/valgrind.supp --log-file=valgrind.log \
    target/debug/folderfox "$@"
