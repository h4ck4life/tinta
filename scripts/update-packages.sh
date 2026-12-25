#!/bin/sh
# Updates the Homebrew cask and Scoop manifest from a published Tinta release.
# Usage: scripts/update-packages.sh <version> <mac_sha256> <win64_sha256> <winarm64_sha256> <homebrew-tinta-dir> <scoop-tinta-dir>
set -eu

if [ "$#" -ne 6 ]; then
  echo "usage: scripts/update-packages.sh <version> <mac_sha256> <win64_sha256> <winarm64_sha256> <homebrew-tinta-dir> <scoop-tinta-dir>" >&2
  exit 2
fi

VERSION="${1#v}"
MAC_HASH="$2"
WIN64_HASH="$3"
WINARM_HASH="$4"
HOMEBREW_DIR="$5"
SCOOP_DIR="$6"

for hash in "$MAC_HASH" "$WIN64_HASH" "$WINARM_HASH"; do
  printf '%s' "$hash" | grep -Eq '^[0-9a-f]{64}$' || {
    echo "invalid sha256: $hash" >&2
    exit 1
  }
 done
printf '%s' "$VERSION" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+$' || {
  echo "invalid version: $VERSION" >&2
  exit 1
}

mkdir -p "$HOMEBREW_DIR/Casks" "$SCOOP_DIR/bucket"

cat > "$HOMEBREW_DIR/Casks/tinta.rb" <<RB
cask "tinta" do
  version "$VERSION"
  sha256 "$MAC_HASH"

  url "https://github.com/h4ck4life/tinta/releases/download/v#{version}/tinta-macos-universal.zip",
      verified: "github.com/h4ck4life/tinta/"
  name "Tinta"
  desc "Lean keyboard-first text editor with Git and Markdown/Mermaid preview"
  homepage "https://github.com/h4ck4life/tinta"

  livecheck do
    url :url
    strategy :github_latest
  end

  depends_on macos: :monterey

  app "Tinta.app"

  zap trash: [
    "~/Library/Application Support/tinta",
  ]
end
RB

# Publish under a non-colliding app name (Scoop Extras already has an unrelated `tinta` app).
rm -f "$SCOOP_DIR/bucket/tinta.json"
cat > "$SCOOP_DIR/bucket/tinta-editor.json" <<JSON
{
    "version": "$VERSION",
    "description": "Lean keyboard-first text editor with Git and Markdown/Mermaid preview",
    "homepage": "https://github.com/h4ck4life/tinta",
    "license": "MIT",
    "architecture": {
        "64bit": {
            "url": "https://github.com/h4ck4life/tinta/releases/download/v$VERSION/tinta-windows-x64.zip",
            "hash": "$WIN64_HASH"
        },
        "arm64": {
            "url": "https://github.com/h4ck4life/tinta/releases/download/v$VERSION/tinta-windows-arm64.zip",
            "hash": "$WINARM_HASH"
        }
    },
    "bin": "tinta.exe",
    "shortcuts": [
        [
            "tinta.exe",
            "Tinta"
        ]
    ],
    "checkver": {
        "github": "https://github.com/h4ck4life/tinta"
    },
    "autoupdate": {
        "architecture": {
            "64bit": {
                "url": "https://github.com/h4ck4life/tinta/releases/download/v\$version/tinta-windows-x64.zip"
            },
            "arm64": {
                "url": "https://github.com/h4ck4life/tinta/releases/download/v\$version/tinta-windows-arm64.zip"
            }
        }
    }
}
JSON

printf 'updated Tinta %s packaging\n' "$VERSION"
