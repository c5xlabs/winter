#!/usr/bin/env bash
# Judges a release tag before anything is built or published. Runs as the release workflow's plan job and again as a
# publish job, once per tag. Every check runs and reports; exit 1 when any fails.
# Usage: release-check.sh <tag>
# Needs git, cargo, and gh (GH_TOKEN and GH_REPO set in CI). Reads only the checkout; writes nothing.
set -euo pipefail

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo"

[[ $# -eq 1 ]] || {
	echo "usage: release-check.sh <tag>" >&2
	exit 2
}
tag="$1"
failed=0

fail() {
	echo "release-check: $1: $2"
	failed=1
}

tag_re='^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-rc\.[1-9][0-9]*)?$'
stable_re='^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$'

# [workspace.package] version of a Cargo.toml read from stdin.
workspace_version() {
	awk '
		/^\[/ { in_section = ($0 == "[workspace.package]"); next }
		in_section && /^version[[:space:]]*=/ {
			value = $0
			sub(/^version[[:space:]]*=[[:space:]]*"/, "", value)
			sub(/".*$/, "", value)
			print value
			exit
		}'
}

# Package winter's version, without resolving any dependency.
package_version() {
	cargo metadata --no-deps --offline --format-version 1 |
		grep -o '"name":"winter","version":"[^"]*"' | head -n1 |
		sed 's/.*"version":"\([^"]*\)"/\1/'
}

# Cargo.toml with the [workspace.package] version replaced by $1.
normalize_manifest() {
	awk -v version="$1" '
		/^\[/ { in_section = ($0 == "[workspace.package]") }
		in_section && !done && /^version[[:space:]]*=/ { print "version = \"" version "\""; done = 1; next }
		{ print }'
}

# Cargo.lock with the version of every package that has no source (the workspace packages) replaced by $1.
normalize_lock() {
	awk -v version="$1" '
		function flush(   i, local) {
			if (!in_package) {
				for (i = 1; i <= n; i++) print block[i]
				n = 0
				return
			}
			local = 1
			for (i = 1; i <= n; i++) if (block[i] ~ /^source[[:space:]]*=/) local = 0
			for (i = 1; i <= n; i++) {
				if (local && block[i] ~ /^version[[:space:]]*=/) print "version = \"" version "\""
				else print block[i]
			}
			n = 0
		}
		/^\[\[package\]\]/ { flush(); in_package = 1 }
		{ block[++n] = $0 }
		END { flush() }'
}

check_tag_format() {
	[[ "$tag" =~ $tag_re ]] ||
		fail tag-format "'$tag' is not vX.Y.Z or vX.Y.Z-rc.N"
}

check_version_agrees() {
	local want="${tag#v}" workspace package
	workspace="$(workspace_version <Cargo.toml)"
	package="$(package_version || true)"
	[[ "$workspace" == "$want" ]] ||
		fail version-agrees "tag is $want but [workspace.package] version is '${workspace}'"
	[[ "$package" == "$want" ]] ||
		fail version-agrees "tag is $want but package winter's version is '${package}'"
}

check_notes_present() {
	local stable="${tag#v}"
	stable="${stable%%-*}"
	if [[ ! -f CHANGELOG.md ]] || ! grep -qxF "## $stable" CHANGELOG.md; then
		fail notes-present "CHANGELOG.md has no '## $stable' section"
	fi
	local leftover
	leftover="$(find changes/unreleased -type f -name '*.md' 2>/dev/null | sort || true)"
	[[ -z "$leftover" ]] ||
		fail notes-present "changes/unreleased/ still holds: $(echo "$leftover" | tr '\n' ' ')"
}

check_promotion() {
	[[ "$tag" =~ $stable_re ]] || return 0
	local stable="${tag#v}" candidate="" best=0 name n
	while IFS= read -r name; do
		[[ "$name" =~ ^v${stable//./\\.}-rc\.([1-9][0-9]*)$ ]] || continue
		n="${BASH_REMATCH[1]}"
		if ((n > best)); then
			best=$n
			candidate="$name"
		fi
	done < <(git tag --list "v${stable}-rc.*")
	if [[ -z "$candidate" ]]; then
		fail promotion "no v${stable}-rc.N candidate tag exists"
		return 0
	fi
	local state
	if ! state="$(gh release view "$candidate" --json isDraft,isPrerelease --jq '"\(.isDraft) \(.isPrerelease)"' 2>&1)"; then
		fail promotion "cannot confirm $candidate is a published prerelease: $state"
	elif [[ "$state" != "false true" ]]; then
		fail promotion "$candidate is not a published prerelease (draft/prerelease: $state)"
	fi
	if ! git rev-parse --quiet --verify "refs/tags/$tag" >/dev/null; then
		fail promotion "no local tag $tag to diff against $candidate"
		return 0
	fi
	local changed path
	changed="$(git diff --name-only "$candidate" "$tag")"
	while IFS= read -r path; do
		[[ -z "$path" || "$path" == Cargo.toml || "$path" == Cargo.lock ]] ||
			fail promotion "$path changed between $candidate and $tag"
	done <<<"$changed"
	local file
	for file in Cargo.toml Cargo.lock; do
		local normalize=normalize_manifest
		[[ "$file" == Cargo.lock ]] && normalize=normalize_lock
		if ! diff -q <(git show "$candidate:$file" | "$normalize" "$stable") <(git show "$tag:$file") >/dev/null; then
			fail promotion "$file differs between $candidate and $tag beyond the version"
		fi
	done
}

check_not_published() {
	local out
	if out="$(gh release view "$tag" 2>&1)"; then
		fail not-published "a GitHub Release already exists for $tag"
	elif [[ "$out" != *"release not found"* ]]; then
		fail not-published "cannot tell whether $tag is published: $out"
	fi
}

# The elements of a TOML string array `key = [...]`, comments dropped, possibly spread over lines.
toml_array() {
	local flat
	flat="$(sed 's/#.*//' dist-workspace.toml | tr '\n' ' ')"
	if [[ "$flat" =~ (^|[[:space:]])$1[[:space:]]*=[[:space:]]*\[([^]]*)\] ]]; then
		echo "${BASH_REMATCH[2]}"
	fi
}

check_required_jobs() {
	if [[ ! -f dist-workspace.toml ]]; then
		fail required-jobs "dist-workspace.toml is missing"
		return 0
	fi
	local plan publish post
	plan="$(toml_array plan-jobs)"
	publish="$(toml_array publish-jobs)"
	post="$(toml_array post-announce-jobs)"
	local job
	[[ "$plan" == *'"./release-check-plan"'* ]] || fail required-jobs "plan-jobs lacks ./release-check-plan"
	for job in ./release-check ./release-smoke ./release-formula; do
		[[ "$publish" == *"\"$job\""* ]] || fail required-jobs "publish-jobs lacks $job"
	done
	for job in ./release-verify ./release-body; do
		[[ "$post" == *"\"$job\""* ]] || fail required-jobs "post-announce-jobs lacks $job"
	done
	[[ "$publish" != *'"homebrew"'* ]] || fail required-jobs 'publish-jobs lists a "homebrew" job'
}

check_tag_format
if [[ "$tag" =~ $tag_re ]]; then
	check_version_agrees
	check_notes_present
	check_promotion
fi
check_not_published
check_required_jobs

exit "$failed"
