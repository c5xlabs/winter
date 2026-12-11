#!/usr/bin/env bash
# Proves the generated winter.rb in a throwaway local Homebrew tap, using this workflow run's own archives: install a
# fixture 0.0.1, upgrade to the release under test, run it, uninstall it. Runs once per target as the release-formula
# publish job. Stops at the first failing step; exit 1 naming it.
# Usage: release-formula.sh <winter.rb> <archive-dir> <tag>
# Refuses to run unless CI=true, so it never touches a developer's Homebrew. Needs brew on PATH (the workflow installs it
# on Linux). The runner is ephemeral, so nothing is cleaned up after a failure.
set -euo pipefail

fail() {
	echo "release-formula: $1: $2"
	exit 1
}

[[ "${CI:-}" == true ]] || fail refused "CI is not true; this script changes the Homebrew installation it runs under"
[[ $# -eq 3 ]] || fail usage "release-formula.sh <winter.rb> <archive-dir> <tag>"
formula="$1"
archive_dir="$2"
tag="$3"

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
fixture="$repo/scripts/release-formula-fixture"
[[ -f "$formula" ]] || fail usage "no formula at $formula"
[[ -d "$archive_dir" ]] || fail usage "no archive directory at $archive_dir"
archive_dir="$(cd "$archive_dir" && pwd)"
[[ "$formula" = /* ]] || formula="$(pwd)/$formula"
[[ "$tag" =~ ^v[0-9]+\.[0-9]+\.[0-9]+(-rc\.[0-9]+)?$ ]] || fail usage "'$tag' is not vX.Y.Z or vX.Y.Z-rc.N"
version="${tag#v}"

command -v brew >/dev/null 2>&1 || fail homebrew "brew is not on PATH"

work="$(mktemp -d "${TMPDIR:-/tmp}/release-formula.XXXXXX")"
export HOMEBREW_NO_AUTO_UPDATE=1
# Set, it makes brew clone all of homebrew/core, which the Linux runners refuse.
unset HOMEBREW_NO_INSTALL_FROM_API
export HOMEBREW_CACHE="$work/homebrew-cache"
export XDG_CACHE_HOME="$work/xdg-cache"
mkdir -p "$HOMEBREW_CACHE" "$XDG_CACHE_HOME"

tap=local/throwaway
name="$tap/winter"

# Formula $1 with every https url replaced by a file:// url under directory $2 and every other line unchanged.
rewrite() {
	local escaped="${2//\\/\\\\}"
	escaped="${escaped//&/\\&}"
	escaped="${escaped//|/\\|}"
	sed "s|^\([[:space:]]*url \)\"https://[^\"]*/\([^\"/]*\)\"|\1\"file://$escaped/\2\"|" "$1"
}

# Rewrites formula $1 into the tap, failing step formula when it could install unverified or from the network.
place() {
	local urls sums
	urls="$(grep -c '^[[:space:]]*url "' "$1" || true)"
	sums="$(grep -c '^[[:space:]]*sha256 "' "$1" || true)"
	[[ "$urls" -gt 0 ]] || fail formula "$1 has no url"
	rewrite "$1" "$2" >"$tap_dir/Formula/winter.rb"
	local local_urls
	local_urls="$(grep -c '^[[:space:]]*url "file://' "$tap_dir/Formula/winter.rb" || true)"
	[[ "$local_urls" -eq "$urls" ]] || fail formula "$1 keeps a url that is not a file:// url after the rewrite"
	[[ "$urls" -eq "$sums" ]] || fail formula "$1 has $urls urls and $sums sha256 lines"
}

# The output of the installed winter run with arguments $@, by absolute path.
installed() {
	"$prefix/bin/winter" "$@"
}

brew tap-new --no-git "$tap" >/dev/null || fail tap "brew tap-new $tap failed"
tap_dir="$(brew --repository "$tap")"
[[ -n "$tap_dir" ]] || fail tap "brew --repository $tap printed nothing"
mkdir -p "$tap_dir/Formula"
prefix="$(brew --prefix)"
[[ -n "$prefix" ]] || fail homebrew "brew --prefix printed nothing"

place "$fixture/winter.rb" "$fixture"
brew install "$name" >/dev/null || fail fixture "brew install $name (fixture 0.0.1) failed"
got="$(installed --version 2>&1)" || fail fixture "the installed fixture failed to run --version"
[[ "$got" == "winter 0.0.1" ]] || fail fixture "--version printed '$got', expected 'winter 0.0.1'"

place "$formula" "$archive_dir"
brew upgrade "$name" >/dev/null || fail upgrade "brew upgrade $name failed"
got="$(installed --version 2>&1)" || fail upgrade "the upgraded winter failed to run --version"
[[ "$got" == "winter $version" ]] || fail upgrade "--version printed '$got', expected 'winter $version'"

help_text="$(installed --help 2>&1)" || fail help "winter --help exited non-zero"
if grep -q 'sample' <<<"$help_text"; then
	fail help "winter --help names a sample command"
fi

# A decoy winter-dev-sample first on PATH and named by WINTER_DEV_SAMPLE_PATH: a production winter must never run it.
decoy="$work/decoy"
mkdir -p "$decoy"
printf '#!/bin/sh\ntouch "%s/ran"\n' "$decoy" >"$decoy/winter-dev-sample"
chmod 755 "$decoy/winter-dev-sample"
code=0
PATH="$decoy:$PATH" WINTER_DEV_SAMPLE_PATH="$decoy/winter-dev-sample" installed sample >/dev/null 2>&1 || code=$?
[[ "$code" -eq 2 ]] || fail no-sample "winter sample exited $code, expected 2"
[[ ! -e "$decoy/ran" ]] || fail no-sample "winter sample ran the decoy winter-dev-sample"

marker="$XDG_CACHE_HOME/winter/versions/marker"
mkdir -p "$(dirname "$marker")"
: >"$marker"
# --force removes every version: runners set HOMEBREW_NO_INSTALL_CLEANUP, so the upgrade can leave the fixture behind.
brew uninstall --force "$name" >/dev/null || fail uninstall "brew uninstall $name failed"
if [[ -e "$prefix/bin/winter" || -L "$prefix/bin/winter" ]]; then
	fail uninstall "$prefix/bin/winter remains after uninstall"
fi
[[ -e "$marker" ]] || fail uninstall "uninstall removed the version marker under $XDG_CACHE_HOME/winter/versions/"

brew untap "$tap" >/dev/null || fail untap "brew untap $tap failed"
