#!/usr/bin/env bash
# Judges a published release from outside, after the GitHub Release exists. Runs as the release workflow's
# release-verify post-announce job. Every check runs and reports; exit 1 when any fails.
# Usage: release-verify.sh <tag>
# Needs curl, jq, git, sha256sum, and gh (GITHUB_REPOSITORY set in CI). Downloads only public URLs and writes only a
# scratch directory. RELEASE_VERIFY_DOWNLOAD_URL and RELEASE_VERIFY_GIT_URL replace the repository's public release
# download and git URLs.
set -euo pipefail

[[ $# -eq 1 ]] || {
	echo "usage: release-verify.sh <tag>" >&2
	exit 2
}
tag="$1"
repository="${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is not set}"
base="${RELEASE_VERIFY_DOWNLOAD_URL:-https://github.com/$repository/releases/download/$tag}"
remote="${RELEASE_VERIFY_GIT_URL:-https://github.com/$repository.git}"
failed=0

fail() {
	echo "release-verify: $1: $2"
	failed=1
}

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

# Downloads one published asset into $work.
download() {
	curl --fail --silent --show-error --location --output "$work/$1" "$base/$1" 2>/dev/null
}

assets=()
published() {
	local name
	for name in "${assets[@]}"; do
		[[ "$name" == "$1" ]] && return 0
	done
	return 1
}

# The release's assets: dist-manifest.json and every artifact it lists. Each is downloaded; a missing one fails.
check_assets() {
	if ! download dist-manifest.json; then
		fail assets "dist-manifest.json is not published at $base/dist-manifest.json"
		return 1
	fi
	local listed name
	if ! listed="$(jq -r '.artifacts | keys[]' "$work/dist-manifest.json" 2>/dev/null)" || [[ -z "$listed" ]]; then
		fail assets "dist-manifest.json lists no artifacts"
		return 1
	fi
	assets=(dist-manifest.json)
	while IFS= read -r name; do
		assets+=("$name")
		download "$name" || fail assets "$name is not published at $base/$name"
	done <<<"$listed"
}

check_checksums() {
	local name sum recorded line
	if [[ ! -f "$work/sha256.sum" ]]; then
		fail assets "sha256.sum is not a published asset"
	fi
	for name in "${assets[@]}"; do
		[[ -f "$work/$name" && -f "$work/$name.sha256" ]] || continue
		sum="$(sha256sum "$work/$name" | cut -d' ' -f1)"
		recorded="$(cut -d' ' -f1 <"$work/$name.sha256")"
		[[ "$sum" == "$recorded" ]] ||
			fail assets "$name has sha256 $sum but $name.sha256 says $recorded"
		[[ -f "$work/sha256.sum" ]] || continue
		line="$(awk -v n="$name" '{ f = $2; sub(/^\*/, "", f); if (f == n) { print $1; exit } }' "$work/sha256.sum")"
		if [[ -z "$line" ]]; then
			fail assets "sha256.sum has no line for $name"
		elif [[ "$sum" != "$line" ]]; then
			fail assets "$name has sha256 $sum but sha256.sum says $line"
		fi
	done
}

# The commit the tag names, peeled through an annotated tag.
tag_commit() {
	local refs
	refs="$(git ls-remote "$remote" "refs/tags/$tag" "refs/tags/$tag^{}" 2>/dev/null)" || return 1
	local peeled plain
	peeled="$(awk '/\^\{\}$/ { print $1 }' <<<"$refs")"
	plain="$(awk '!/\^\{\}$/ { print $1 }' <<<"$refs")"
	echo "${peeled:-$plain}"
}

check_attestations() {
	local commit name out
	commit="$(tag_commit || true)"
	if [[ -z "$commit" ]]; then
		fail attestation "cannot resolve the commit $tag names at $remote"
		return 0
	fi
	local workflow="/.github/workflows/release.yml@refs/tags/$tag"
	for name in "${assets[@]}"; do
		[[ -f "$work/$name" ]] || continue
		if ! out="$(gh attestation verify "$work/$name" --repo "$repository" --format json 2>&1)"; then
			fail attestation "$name does not verify: $(head -n1 <<<"$out")"
			continue
		fi
		jq -e --arg c "$commit" '[.[].verificationResult.signature.certificate.sourceRepositoryDigest] | length > 0 and all(. == $c)' \
			<<<"$out" >/dev/null 2>&1 ||
			fail attestation "$name is attested for a commit other than $commit"
		jq -e --arg w "$workflow" '[.[].verificationResult.signature.certificate.buildSignerURI] | length > 0 and all(endswith($w))' \
			<<<"$out" >/dev/null 2>&1 ||
			fail attestation "$name was not built by release.yml at $tag"
	done
}

check_formula() {
	local formula="$work/winter.rb"
	if [[ ! -f "$formula" ]]; then
		fail formula "winter.rb is not a published asset"
		return 0
	fi
	local url name want sum seen=0
	while read -r url sum; do
		seen=1
		if [[ "$url" != "$base/"* ]]; then
			fail formula "url $url is outside the release's assets"
			continue
		fi
		name="${url#"$base"/}"
		if ! published "$name"; then
			fail formula "url $url is not a published asset of $tag"
			continue
		fi
		want="$(awk -v n="$name" '{ f = $2; sub(/^\*/, "", f); if (f == n) { print $1; exit } }' "$work/sha256.sum" 2>/dev/null || true)"
		[[ -n "$want" && "$sum" == "$want" ]] ||
			fail formula "url $url has sha256 '$sum' but the published checksum is '${want}'"
	done < <(awk '
		/^[[:space:]]*url[[:space:]]+"/ { u = $2; gsub(/"/, "", u); next }
		/^[[:space:]]*sha256[[:space:]]+"/ { s = $2; gsub(/"/, "", s); if (u != "") print u, s; u = "" }
		END { if (u != "") print u, "" }' "$formula")
	((seen)) || fail formula "winter.rb names no url"
}

if check_assets; then
	check_checksums
	check_attestations
	check_formula
fi

exit "$failed"
