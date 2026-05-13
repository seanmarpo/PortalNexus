#!/usr/bin/env bash
# update-deps.sh — Update all dependencies within safe semver-compatible ranges
#
# This only updates lockfiles (Cargo.lock, package-lock.json) to the latest
# versions allowed by the existing version specs in Cargo.toml / package.json.
# It will NOT introduce breaking changes.
#
# Usage:
#   ./scripts/update-deps.sh            # update everything
#   ./scripts/update-deps.sh --cargo    # update Cargo dependencies only
#   ./scripts/update-deps.sh --npm      # update npm dependencies only

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"

# --- Helpers ---

die() { echo "error: $1" >&2; exit 1; }

header() { echo -e "\n\033[1;36m==> $1\033[0m"; }

info() { echo -e "\033[1;33mℹ  $1\033[0m"; }

# --- Parse args ---

DO_CARGO=true
DO_NPM=true

if [[ $# -ge 1 ]]; then
  case "$1" in
    --cargo) DO_NPM=false ;;
    --npm)   DO_CARGO=false ;;
    --help|-h)
      echo "Usage: $0 [--cargo|--npm]"
      echo "  --cargo   Update Rust/Cargo dependencies only"
      echo "  --npm     Update Node/npm dependencies only"
      echo "  (default) Update both"
      exit 0
      ;;
    *) die "Unknown option: $1 (use --help for usage)" ;;
  esac
fi

# --- Cargo dependencies ---

if $DO_CARGO; then
  header "Updating Cargo dependencies (within existing semver ranges)"

  echo "Running cargo update..."
  CARGO_OUTPUT=$(cd "$REPO_ROOT/src-tauri" && cargo update 2>&1)
  echo "$CARGO_OUTPUT"
  echo "✓ Cargo.lock updated"

  # Check if there are incompatible (breaking) upgrades available
  if command -v cargo-upgrade &>/dev/null; then
    INCOMPAT=$(cd "$REPO_ROOT/src-tauri" && cargo upgrade --dry-run --incompatible 2>&1 || true)
    if echo "$INCOMPAT" | grep -q "incompatible:"; then
      CRATES=$(echo "$INCOMPAT" | grep "incompatible:" | sed 's/.*incompatible: //')
      echo ""
      info "Breaking upgrades available for: $CRATES"
      info "Run 'cd src-tauri && cargo upgrade --incompatible --dry-run -vv' to see details."
      info "These require manual review as they may introduce API changes."
    fi
  fi
fi

# --- npm dependencies ---

if $DO_NPM; then
  header "Updating npm dependencies (within existing semver ranges)"

  echo "Running npm update..."
  (cd "$REPO_ROOT" && npm update)
  echo "✓ package-lock.json updated"

  # Check if there are major version bumps available beyond current ranges
  OUTDATED=$(cd "$REPO_ROOT" && npm outdated --json 2>/dev/null || true)
  if echo "$OUTDATED" | grep -q '"latest"'; then
    # Parse packages where latest != wanted (meaning a breaking upgrade exists)
    BREAKING=$(echo "$OUTDATED" | python3 -c "
import sys, json
try:
    data = json.load(sys.stdin)
    pkgs = [k for k, v in data.items() if v.get('wanted') != v.get('latest')]
    if pkgs:
        print(', '.join(pkgs))
except:
    pass
" 2>/dev/null || true)
    if [[ -n "$BREAKING" ]]; then
      echo ""
      info "Breaking upgrades available for: $BREAKING"
      info "Run 'npm outdated' to see details."
      info "These require manual review as they may introduce API changes."
    fi
  fi
fi

# --- Summary ---

header "Done"
echo "Review the changes, then test with:"
echo "  npm run dev"
echo ""
