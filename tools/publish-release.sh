#!/usr/bin/env bash
# Publishes the packages in <dist> (tools/release-build.sh) as this fork's GitHub release
# v<RELEASE_VERSION>, which `ba update` installs from (crates/ba-cli/src/update/release.rs).
# It writes SHA256SUMS, its ed25519 signature SHA256SUMS.sig and the channel manifest stable.json
# into <dist>, uploads everything to a draft, then publishes the draft as the latest release, so an
# update never sees half a release. HEAD must be pushed: the release tag names it.
#
# usage: tools/publish-release.sh [--dry-run] <dist>      --dry-run stops before GitHub
# Environment: RELEASE_VERSION, BAKU_SIGNING_KEY (default ~/.config/baku-release/signing.key.pem,
#              the private half of .github/release/fork-signing.pub).
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
repo=zerodice0/baku
die() { echo "publish-release: $*" >&2; exit 1; }
sha256() { if command -v sha256sum >/dev/null; then sha256sum "$@"; else shasum -a 256 "$@"; fi; }

dry=""
[ "${1:-}" != --dry-run ] || { dry=1; shift; }
[ $# = 1 ] && [ -d "$1" ] || die "usage: RELEASE_VERSION=<version> tools/publish-release.sh [--dry-run] <dist>"
v=${RELEASE_VERSION:?set RELEASE_VERSION}
key=${BAKU_SIGNING_KEY:-$HOME/.config/baku-release/signing.key.pem}
[ -f "$key" ] || die "no signing key at $key"
cd "$1"

archives=("baku-$v-linux-x64.tar.zst" "baku-$v-darwin-arm64.tar.xz")
[ ! -f "baku-$v-windows-x64.zip" ] || archives+=("baku-$v-windows-x64.zip")
for file in "${archives[@]}"; do [ -s "$file" ] || die "no $file in $1"; done

sha256 "${archives[@]}" > SHA256SUMS
openssl pkeyutl -sign -rawin -inkey "$key" -in SHA256SUMS -out SHA256SUMS.sig
openssl pkeyutl -verify -rawin -pubin -inkey "$root/.github/release/fork-signing.pub" \
  -in SHA256SUMS -sigfile SHA256SUMS.sig >/dev/null || die "$key does not match fork-signing.pub"

target() { # <id> <file>
  jq -n --arg id "$1" --arg url "/$repo/releases/download/v$v/$2" \
    --arg sha "$(sha256 "$2" | cut -c1-64)" --argjson size "$(wc -c < "$2")" \
    '{($id): {url: $url, sha256: $sha, size: $size}}'
}
{
  target sha256sums SHA256SUMS
  target sha256sums-sig SHA256SUMS.sig
  for file in "${archives[@]}"; do
    id="${file#"baku-$v-"}"
    target "${id%%.*}" "$file"
  done
} | jq -s --arg v "$v" '{schema: 1, app: "baku", artifact: "cli", channel: "stable",
  release: {version: $v, targets: add}}' > stable.json
[ -z "$dry" ] || { cat stable.json; exit 0; }

commit="$(git -C "$root" rev-parse HEAD)"
gh api "repos/$repo/commits/$commit" --silent || die "$commit is not pushed to $repo"
gh release create "v$v" -R "$repo" --draft --target "$commit" --title "Baku $v" --generate-notes
gh release upload "v$v" -R "$repo" "${archives[@]}" SHA256SUMS SHA256SUMS.sig stable.json
gh release edit "v$v" -R "$repo" --draft=false --latest
