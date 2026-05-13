#!/usr/bin/env bash
# bump-version.sh — Bump the version across package.json, Cargo.toml, and tauri.conf.json
#
# Usage:
#   ./scripts/bump-version.sh patch        # 0.1.0 → 0.1.1
#   ./scripts/bump-version.sh minor        # 0.1.0 → 0.2.0
#   ./scripts/bump-version.sh major        # 0.1.0 → 1.0.0
#   ./scripts/bump-version.sh 1.2.3        # set explicit version

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"

PACKAGE_JSON="$REPO_ROOT/package.json"
CARGO_TOML="$REPO_ROOT/src-tauri/Cargo.toml"
TAURI_CONF="$REPO_ROOT/src-tauri/tauri.conf.json"

# --- Helpers ---

die() { echo "error: $1" >&2; exit 1; }

# Portable in-place sed (macOS vs Linux)
sedi() {
  if [[ "$OSTYPE" == darwin* ]]; then
    sed -i '' "$@"
  else
    sed -i "$@"
  fi
}

get_current_version() {
  grep -m1 '"version"' "$PACKAGE_JSON" | sed 's/.*"version": *"\([^"]*\)".*/\1/'
}

validate_semver() {
  if ! echo "$1" | grep -qE '^[0-9]+\.[0-9]+\.[0-9]+$'; then
    die "'$1' is not a valid semver (expected X.Y.Z)"
  fi
}

compute_new_version() {
  local current="$1" bump="$2"
  local major minor patch
  IFS='.' read -r major minor patch <<< "$current"

  case "$bump" in
    major) echo "$((major + 1)).0.0" ;;
    minor) echo "$major.$((minor + 1)).0" ;;
    patch) echo "$major.$minor.$((patch + 1))" ;;
    *)
      # Treat as explicit version
      validate_semver "$bump"
      echo "$bump"
      ;;
  esac
}

# --- Main ---

if [[ $# -ne 1 ]] || [[ "$1" == "--help" ]] || [[ "$1" == "-h" ]]; then
  echo "Usage: $0 <major|minor|patch|X.Y.Z>"
  echo ""
  echo "  major    Bump major version (0.1.0 → 1.0.0)"
  echo "  minor    Bump minor version (0.1.0 → 0.2.0)"
  echo "  patch    Bump patch version (0.1.0 → 0.1.1)"
  echo "  X.Y.Z    Set an explicit version"
  exit 0
fi

BUMP="$1"
CURRENT="$(get_current_version)"
validate_semver "$CURRENT"

NEW="$(compute_new_version "$CURRENT" "$BUMP")"

if [[ "$CURRENT" == "$NEW" ]]; then
  echo "Version is already $CURRENT — nothing to do."
  exit 0
fi

echo "Bumping version: $CURRENT → $NEW"

# 1. package.json — update the top-level "version" field
sedi "s/\"version\": *\"$CURRENT\"/\"version\": \"$NEW\"/" "$PACKAGE_JSON"
echo "  ✓ package.json"

# 2. Cargo.toml — update the version under [package] (first occurrence only)
#    Using perl for portable first-occurrence-only replacement (works on macOS + Linux)
perl -i -pe "if (!\$done && s/^version = \"$CURRENT\"/version = \"$NEW\"/) { \$done = 1 }" "$CARGO_TOML"
echo "  ✓ src-tauri/Cargo.toml"

# 3. tauri.conf.json — update the top-level "version" field
sedi "s/\"version\": *\"$CURRENT\"/\"version\": \"$NEW\"/" "$TAURI_CONF"
echo "  ✓ src-tauri/tauri.conf.json"

# 4. Update Cargo.lock to reflect the new version
(cd "$REPO_ROOT/src-tauri" && cargo generate-lockfile --quiet 2>/dev/null) || true
echo "  ✓ src-tauri/Cargo.lock"

echo ""
echo "Done. Don't forget to commit and tag:"
echo "  git add -A && git commit -m \"chore: bump version to $NEW\""
echo "  git tag v$NEW"
