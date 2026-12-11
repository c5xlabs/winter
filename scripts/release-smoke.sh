#!/usr/bin/env bash
# Smoke-tests one packaged release archive on the runner that built it, before anything is announced. Every check runs
# and reports; exit 1 when any fails.
# Usage: release-smoke.sh <archive-dir> <target> <tag>
# Needs tar and sha256sum or shasum; Linux targets also readelf and docker, macOS targets also codesign and otool,
# all found through PATH. Writes only under a temporary directory it removes on exit.
set -euo pipefail

[[ $# -eq 3 ]] || {
	echo "usage: release-smoke.sh <archive-dir> <target> <tag>" >&2
	exit 2
}
dir="$1"
target="$2"
tag="$3"
version="${tag#v}"
failed=0

# Pinned multi-arch index digests: one digest serves both Linux runners.
images=(
	"alpine:3@sha256:f59abe656b692d901e184be3445e084786602108599d2a51d229c0f5a48c71bf"
	"debian:oldstable-slim@sha256:9edc463cb71d29a0ca408fa1959c4123379438970d62f4760fa19da805b14933"
)

archive="winter-$target.tar.xz"
checksum_file="$archive.sha256"
name="winter-$target"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/extract" "$work/home"

# One line per failure: a tool's multi-line output is folded onto it.
fail() {
	local detail="${2//$'\n'/ }"
	echo "release-smoke: $target: $1: $detail"
	failed=1
}

# The SHA-256 of a file, by whichever tool the runner has.
sha256_of() {
	if command -v sha256sum >/dev/null 2>&1; then
		sha256sum "$1" | cut -c1-64
	else
		shasum -a 256 "$1" | cut -c1-64
	fi
}

extracted=0
exe="$work/extract/$name/winter"

check_checksum() {
	if [[ ! -f "$dir/$archive" || ! -f "$dir/$checksum_file" ]]; then
		fail checksum "cannot read $archive and $checksum_file in $dir"
		return 0
	fi
	local want got
	want="$(cut -c1-64 "$dir/$checksum_file")"
	got="$(sha256_of "$dir/$archive")"
	[[ "$want" == "$got" ]] ||
		fail checksum "$archive is $got but $checksum_file says $want"
}

check_layout() {
	local missing=0 asset
	for asset in "$archive" "$checksum_file"; do
		if [[ ! -f "$dir/$asset" ]]; then
			fail layout "asset $asset is missing from $dir"
			missing=1
		fi
	done
	((missing == 0)) || return 0
	local listing
	if ! listing="$(tar -tJf "$dir/$archive" 2>&1)"; then
		fail layout "cannot list $archive: $listing"
		return 0
	fi
	local entry file expected
	local -a found=()
	while IFS= read -r entry; do
		[[ -n "$entry" ]] || continue
		entry="${entry#./}"
		entry="${entry%/}"
		[[ "$entry" == "$name" ]] && continue
		found+=("$entry")
	done <<<"$listing"
	for file in winter LICENSE THIRD-PARTY-NOTICES.md README.md CHANGELOG.md; do
		expected="$name/$file"
		[[ " ${found[*]:-} " == *" $expected "* ]] ||
			fail layout "$archive lacks $expected"
	done
	for entry in "${found[@]:-}"; do
		[[ -n "$entry" ]] || continue
		case "$entry" in
		"$name/winter" | "$name/LICENSE" | "$name/THIRD-PARTY-NOTICES.md" | "$name/README.md" | "$name/CHANGELOG.md") ;;
		*winter-dev-sample* | *winter-test-harness*)
			fail layout "$archive holds $entry, which belongs to a workspace package that is never shipped"
			;;
		*)
			fail layout "$archive holds the unexpected entry $entry"
			;;
		esac
	done
	case "$target" in
	*-unknown-linux-musl | *-apple-darwin) ;;
	*) fail layout "target $target is neither *-unknown-linux-musl nor *-apple-darwin" ;;
	esac
	if tar -xJf "$dir/$archive" -C "$work/extract" 2>/dev/null; then
		extracted=1
	fi
}

# `winter --help` names no sample command and `winter --version` prints the tag's version. $1 labels the place the
# executable runs; the rest is the command prefix that runs it. Prints the failures it finds under $2 (a check name).
help_and_version() {
	local where="$1" check="$2"
	shift 2
	local out
	if ! out="$("$@" --help 2>&1)"; then
		fail "$check" "$where: winter --help did not exit 0"
	elif grep -qiw sample <<<"$out"; then
		fail "$check" "$where: winter --help names a sample command"
	fi
	if ! out="$("$@" --version 2>&1)"; then
		fail "$check" "$where: winter --version did not exit 0"
	elif [[ "$out" != "winter $version" ]]; then
		fail "$check" "$where: winter --version printed '$out', want 'winter $version'"
	fi
}

clean_env() {
	env -i HOME="$work/home" PATH=/usr/bin:/bin "$@"
}

check_run() {
	[[ -x "$exe" ]] || return 0
	help_and_version "$target" run clean_env "$exe"
}

check_no_sample() {
	[[ -x "$exe" ]] || return 0
	local decoy="$work/decoy" marker="$work/decoy-ran" code=0
	mkdir -p "$decoy"
	local program
	for program in winter sample winter-dev-sample; do
		printf '#!/bin/sh\nprintf decoy > "$MARKER"\n' >"$decoy/$program"
		chmod +x "$decoy/$program"
	done
	env -i HOME="$work/home" PATH="$decoy:/usr/bin:/bin" WINTER_DEV_SAMPLE_PATH="$decoy/sample" MARKER="$marker" \
		"$exe" sample >/dev/null 2>&1 || code=$?
	[[ "$code" -eq 2 ]] ||
		fail no-sample "winter sample exited $code, want 2"
	[[ ! -e "$marker" ]] ||
		fail no-sample "winter sample ran the decoy sample"
}

check_linux() {
	[[ -x "$exe" ]] || return 0
	local dynamic program_headers
	if ! dynamic="$(readelf -d "$exe" 2>&1)"; then
		fail linux "readelf -d failed: $dynamic"
	elif grep -q NEEDED <<<"$dynamic"; then
		fail linux "the executable is dynamically linked: $(grep NEEDED <<<"$dynamic" | head -n1 | sed 's/^[[:space:]]*//')"
	fi
	if ! program_headers="$(readelf -l "$exe" 2>&1)"; then
		fail linux "readelf -l failed: $program_headers"
	elif grep -q INTERP <<<"$program_headers"; then
		fail linux "the executable names a dynamic loader (INTERP)"
	fi
	local image out
	# --quiet: a runner without the image would otherwise mix docker's pull progress into the captured output.
	for image in "${images[@]}"; do
		if ! out="$(docker run --quiet --rm --network none -v "$work/extract/$name:/winter:ro" "$image" /winter/winter --version 2>&1)"; then
			fail linux "$image: winter --version did not run: $out"
			continue
		fi
		[[ "$out" == "winter $version" ]] ||
			fail linux "$image: winter --version printed '$out', want 'winter $version'"
		if ! out="$(docker run --quiet --rm --network none -v "$work/extract/$name:/winter:ro" "$image" /winter/winter --help 2>&1)"; then
			fail linux "$image: winter --help did not exit 0"
		elif grep -qiw sample <<<"$out"; then
			fail linux "$image: winter --help names a sample command"
		fi
	done
}

check_macos() {
	[[ -x "$exe" ]] || return 0
	local out
	out="$(codesign -v "$exe" 2>&1)" ||
		fail macos "codesign -v failed: $out"
	local load_commands minos
	if ! load_commands="$(otool -l "$exe" 2>&1)"; then
		fail macos "otool -l failed: $load_commands"
		return 0
	fi
	minos="$(awk '$1 == "minos" { print $2 }' <<<"$load_commands")"
	if [[ -z "$minos" ]]; then
		fail macos "otool -l reports no minimum OS version"
	elif [[ -n "$(grep -vx '15\.0' <<<"$minos" || true)" ]]; then
		fail macos "minimum OS version is $(sort -u <<<"$minos" | tr '\n' ' ')not 15.0"
	fi
}

check_checksum
check_layout
((extracted == 1)) || exe="$work/extract/none"
check_run
check_no_sample
case "$target" in
*-unknown-linux-musl) check_linux ;;
*-apple-darwin) check_macos ;;
esac

exit "$failed"
