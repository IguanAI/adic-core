#!/usr/bin/env bash
set -euo pipefail

# Simple scan for risky keywords in production source files.
# This is intended as a human-audit aid and should be wired in CI as a warning job.

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"

echo "Scanning crates/**/src for potential placeholders and simplifications..." >&2

rg --no-heading --line-number \
  -e "\\bplaceholder\\b|\\bsimplified\\b|TODO|FIXME|unimplemented!|todo!|panic!\\(" \
  --glob 'crates/**/src/**/*.rs' \
  "${ROOT_DIR}" || true

echo
echo "Scan complete. Review any occurrences above. Consider gating under #[cfg(any(test, feature=\"dev\"))] or replacing with full implementations before mainnet." >&2

