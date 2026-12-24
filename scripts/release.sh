#!/bin/sh
# Cuts and pushes a release tag. GitHub Actions (.github/workflows/release.yml) builds the
# macOS universal app and Windows x64/ARM64 zips, publishes the GitHub release, and updates the
# homebrew-tinta and scoop-tinta manifests via the PACKAGING_DEPLOY_KEY deploy key.
# Usage: scripts/release.sh <version e.g. 0.1.4>
set -eu

if [ "$#" -ne 1 ]; then
  echo "usage: scripts/release.sh <version e.g. 0.1.4>" >&2
  exit 2
fi
VERSION="${1#v}"
printf '%s' "$VERSION" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+$' || {
  echo "invalid version: $VERSION (expected X.Y.Z)" >&2
  exit 2
}
TAG="v$VERSION"

if [ -n "$(git status --porcelain)" ]; then
  echo "Working tree is not clean; commit or stash changes before releasing." >&2
  exit 1
fi
BRANCH="$(git rev-parse --abbrev-ref HEAD)"
if [ "$BRANCH" != "main" ]; then
  echo "Releases must be cut from main (currently on $BRANCH)." >&2
  exit 1
fi
if git rev-parse -q --verify "refs/tags/$TAG" >/dev/null 2>&1; then
  echo "Tag $TAG already exists locally." >&2
  exit 1
fi
if git ls-remote --tags origin "refs/tags/$TAG" | grep -q .; then
  echo "Tag $TAG already exists on origin." >&2
  exit 1
fi

if [ "${SKIP_CHECKS:-0}" != "1" ]; then
  echo "Running tests..."
  cargo test --quiet
  echo "Checking release build..."
  cargo check --release --quiet
fi

git tag -a "$TAG" -m "$TAG"
git push origin "$TAG"
echo "Pushed $TAG. GitHub Actions is building the release and updating Homebrew/Scoop."
if command -v gh >/dev/null 2>&1; then
  sleep 2
  gh run list --workflow release.yml --limit 1
fi
