#!/usr/bin/env bash
# Removes cargo-dist's Homebrew install hint from a published GitHub Release body, until the tap is live. Runs as the
# release workflow's post-announce job, once per tag. Every other line of the body is left byte-identical.
# Usage: release-body.sh <tag>
# Needs gh (GH_TOKEN and GH_REPO set in CI). Edits only the release body, and only when the hint is present.
set -euo pipefail

[[ $# -eq 1 ]] || {
	echo "usage: release-body.sh <tag>" >&2
	exit 2
}
tag="$1"

fail() {
	echo "release-body: $1: $2"
	exit 1
}

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

# Reads the body with --template so no byte is added after it.
gh release view "$tag" --json body --template '{{.body}}' >"$work/body" 2>"$work/err" ||
	fail "read release body" "$(tr '\n' ' ' <"$work/err")"

# A trailing newline is only added back when the body had one.
ends_with_newline=0
if [[ ! -s "$work/body" ]] || [[ -z "$(tail -c1 "$work/body")" ]]; then
	ends_with_newline=1
fi

# The hint is the "### Install prebuilt binaries via Homebrew" subsection, which runs to the next heading outside a code
# fence, plus the "## Install" section's heading when nothing else is left in that section.
awk -v ends_with_newline="$ends_with_newline" '
	function plain(s) { sub(/\r$/, "", s); return s }
	{ line[NR] = $0 }
	END {
		in_fence = 0
		for (i = 1; i <= NR; i++) {
			text = plain(line[i])
			if (text ~ /^(```|~~~)/) { in_fence = !in_fence }
			heading[i] = (!in_fence && text ~ /^#+[[:space:]]/ && text !~ /^(```|~~~)/)
			level[i] = 0
			if (heading[i]) { h = text; sub(/[[:space:]].*$/, "", h); level[i] = length(h) }
		}
		hint = 0
		for (i = 1; i <= NR; i++) {
			if (heading[i] && plain(line[i]) == "### Install prebuilt binaries via Homebrew") { hint = i; break }
		}
		if (hint == 0) { for (i = 1; i <= NR; i++) out(i); exit }
		hint_end = NR + 1
		for (i = hint + 1; i <= NR; i++) if (heading[i]) { hint_end = i; break }
		for (i = 1; i <= NR; i++) drop[i] = 0
		for (i = hint; i < hint_end; i++) drop[i] = 1

		# The enclosing "## Install" section, when the hint sits directly in one.
		section = 0
		for (i = hint - 1; i >= 1; i--) {
			if (heading[i] && level[i] <= 2) { if (level[i] == 2 && plain(line[i]) ~ /^## Install([[:space:]]|$)/) section = i; break }
		}
		if (section > 0) {
			section_end = NR + 1
			for (i = section + 1; i <= NR; i++) if (heading[i] && level[i] <= 2) { section_end = i; break }
			empty = 1
			for (i = section + 1; i < section_end; i++) {
				if (!drop[i] && plain(line[i]) !~ /^[[:space:]]*$/) { empty = 0; break }
			}
			if (empty) for (i = section; i < section_end; i++) drop[i] = 1
		}
		for (i = 1; i <= NR; i++) if (!drop[i]) out(i)
	}
	function out(i) {
		if (i == NR && !ends_with_newline) printf "%s", line[i]
		else print line[i]
	}
' "$work/body" >"$work/stripped"

if cmp -s "$work/body" "$work/stripped"; then
	exit 0
fi

gh release edit "$tag" --notes-file "$work/stripped" >"$work/out" 2>"$work/err" ||
	fail "write release body" "$(tr '\n' ' ' <"$work/err")"
