#!/usr/bin/env bash
# release.sh — Bump version, commit, tag, and push
#
# Usage:
#   ./scripts/release.sh patch        # 0.1.0 → 0.1.1
#   ./scripts/release.sh minor        # 0.1.0 → 0.2.0
#   ./scripts/release.sh major        # 0.1.0 → 1.0.0

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"

# --- Helpers ---

die() { echo "error: $1" >&2; exit 1; }

header() { echo -e "\n\033[1;36m==> $1\033[0m"; }

# --- Parse args ---

if [[ $# -ne 1 ]] || [[ "$1" == "--help" ]] || [[ "$1" == "-h" ]]; then
  echo "Usage: $0 <major|minor|patch>"
  echo ""
  echo "  major    Bump major version (0.1.0 → 1.0.0)"
  echo "  minor    Bump minor version (0.1.0 → 0.2.0)"
  echo "  patch    Bump patch version (0.1.0 → 0.1.1)"
  echo ""
  echo "This script will:"
  echo "  1. Bump the version in package.json, Cargo.toml, and tauri.conf.json"
  echo "  2. Run cargo check as a sanity check"
  echo "  3. Commit, tag (v<version>), and push"
  exit 0
fi

BUMP="$1"

case "$BUMP" in
  major|minor|patch) ;;
  *) die "Invalid bump type '$BUMP' — must be one of: major, minor, patch" ;;
esac

# --- 1. Bump version ---

header "Bumping version ($BUMP)"
"$REPO_ROOT/scripts/bump-version.sh" "$BUMP"

# --- 2. Sanity check ---

header "Running cargo check"
(cd "$REPO_ROOT/src-tauri" && cargo check)
echo "✓ cargo check passed"

# --- 3. Stage, commit, tag, push ---

header "Staging changes"
(cd "$REPO_ROOT" && git add -A)
echo "✓ All changes staged"

VERSION=$(grep -m1 '"version"' "$REPO_ROOT/package.json" | sed 's/.*"version": *"\([^"]*\)".*/\1/')
TAG="v$VERSION"

header "Committing and tagging"
(cd "$REPO_ROOT" && git commit -m "chore: release $TAG")
echo "✓ Committed: chore: release $TAG"

(cd "$REPO_ROOT" && git tag "$TAG")
echo "✓ Tagged: $TAG"

header "Pushing to remote"
(cd "$REPO_ROOT" && git push && git push --tags)
echo "✓ Pushed commit and tag"

# --- Done ---

header "Release $TAG complete 🚀"
echo "Tag $TAG has been pushed — CI will pick it up."
