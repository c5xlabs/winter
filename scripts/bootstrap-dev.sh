#!/usr/bin/env bash
# Prepares a checkout for development: pinned Rust toolchain, Cargo cache, and repo-local tools.
# Requires network access. Writes only inside the repository plus the rustup, Cargo, and dprint caches.
set -euo pipefail

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo"

die() {
	echo "bootstrap-dev: $*" >&2
	exit 1
}

# 2. Prerequisites (see context/tooling/development.md).
for tool in rustup cc curl tar xz; do
	command -v "$tool" >/dev/null 2>&1 || die "missing prerequisite '$tool'; see context/tooling/development.md"
done
# `ring` builds the Linux musl targets with gcc (.cargo/config.toml).
if [[ "$(uname -s)" == Linux ]]; then
	command -v gcc >/dev/null 2>&1 || die "missing prerequisite 'gcc'; see context/tooling/development.md"
fi
if command -v sha256sum >/dev/null 2>&1; then
	sha_check=(sha256sum -c)
elif command -v shasum >/dev/null 2>&1; then
	sha_check=(shasum -a 256 -c)
else
	die "missing prerequisite 'sha256sum' or 'shasum'; see context/tooling/development.md"
fi

# 3. Pins: parsed, never sourced.
DPRINT_VERSION="" RUMDL_VERSION="" ACTIONLINT_VERSION="" CARGO_ABOUT_VERSION="" CARGO_DIST_VERSION=""
while IFS= read -r line || [[ -n "$line" ]]; do
	[[ "$line" =~ ^[A-Z_]+=[^[:space:]]+$ ]] || die "dev-tools.env: invalid line: $line"
	key="${line%%=*}"
	value="${line#*=}"
	case "$key" in
	DPRINT_VERSION | RUMDL_VERSION | ACTIONLINT_VERSION | CARGO_ABOUT_VERSION | CARGO_DIST_VERSION) ;;
	*) die "dev-tools.env: unknown key: $line" ;;
	esac
	[[ -z "${!key}" ]] || die "dev-tools.env: duplicate key: $line"
	printf -v "$key" '%s' "$value"
done <dev-tools.env
for key in DPRINT_VERSION RUMDL_VERSION ACTIONLINT_VERSION CARGO_ABOUT_VERSION CARGO_DIST_VERSION; do
	[[ -n "${!key}" ]] || die "dev-tools.env: missing key: $key"
done

# 4. Rust toolchain from rust-toolchain.toml.
rustup toolchain install

# 5. Cargo cache.
cargo fetch --locked

tools="$repo/.tools"
mkdir -p "$tools/bin"

# 6. dprint and rumdl.
install_cargo_tool() {
	local name="$1" crate="$2" pin="$3"
	if [[ "$("$tools/bin/$name" --version 2>/dev/null || true)" == *" $pin" ]]; then
		echo "reusing $name $pin"
	else
		cargo install --locked --version "$pin" --root "$tools" "$crate"
	fi
}
install_cargo_tool dprint dprint "$DPRINT_VERSION"
install_cargo_tool rumdl rumdl "$RUMDL_VERSION"

# One scratch directory for the prebuilt downloads.
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

# 7. actionlint, verified against the release checksums.
if [[ "$("$tools/bin/actionlint" -version 2>/dev/null | head -n1 || true)" == "$ACTIONLINT_VERSION" ]]; then
	echo "reusing actionlint $ACTIONLINT_VERSION"
else
	case "$(uname -s)" in
	Linux) os=linux ;;
	Darwin) os=darwin ;;
	*) die "unsupported OS for actionlint: $(uname -s)" ;;
	esac
	case "$(uname -m)" in
	x86_64 | amd64) arch=amd64 ;;
	arm64 | aarch64) arch=arm64 ;;
	*) die "unsupported architecture for actionlint: $(uname -m)" ;;
	esac
	archive="actionlint_${ACTIONLINT_VERSION}_${os}_${arch}.tar.gz"
	checksums="actionlint_${ACTIONLINT_VERSION}_checksums.txt"
	base="https://github.com/rhysd/actionlint/releases/download/v${ACTIONLINT_VERSION}"
	(
		cd "$work"
		curl -fsSL -o "$archive" "$base/$archive"
		curl -fsSL -o "$checksums" "$base/$checksums"
		grep -F "  $archive" "$checksums" >expected || die "no checksum line for $archive"
		"${sha_check[@]}" expected || die "checksum mismatch for $archive"
		tar -xzf "$archive" actionlint
	)
	install -m 0755 "$work/actionlint" "$tools/bin/actionlint"
	[[ "$("$tools/bin/actionlint" -version | head -n1)" == "$ACTIONLINT_VERSION" ]] ||
		die "installed actionlint does not report $ACTIONLINT_VERSION"
	echo "installed actionlint $ACTIONLINT_VERSION (checksum verified)"
fi

# 8. cargo-about, verified against the release checksum.
if [[ "$("$tools/bin/cargo-about" --version 2>/dev/null || true)" == "cargo-about $CARGO_ABOUT_VERSION" ]]; then
	echo "reusing cargo-about $CARGO_ABOUT_VERSION"
else
	case "$(uname -s)" in
	Linux) os=unknown-linux-musl ;;
	Darwin) os=apple-darwin ;;
	*) die "unsupported OS for cargo-about: $(uname -s)" ;;
	esac
	case "$(uname -m)" in
	x86_64 | amd64) arch=x86_64 ;;
	arm64 | aarch64) arch=aarch64 ;;
	*) die "unsupported architecture for cargo-about: $(uname -m)" ;;
	esac
	release="cargo-about-${CARGO_ABOUT_VERSION}-${arch}-${os}"
	archive="$release.tar.gz"
	base="https://github.com/EmbarkStudios/cargo-about/releases/download/${CARGO_ABOUT_VERSION}"
	(
		cd "$work"
		curl -fsSL -o "$archive" "$base/$archive"
		curl -fsSL -o "$archive.sha256" "$base/$archive.sha256"
		# The release publishes the bare digest, without the file name the checker needs.
		printf '%s  %s\n' "$(<"$archive.sha256")" "$archive" >expected
		"${sha_check[@]}" expected || die "checksum mismatch for $archive"
		tar -xzf "$archive" "$release/cargo-about"
	)
	install -m 0755 "$work/$release/cargo-about" "$tools/bin/cargo-about"
	[[ "$("$tools/bin/cargo-about" --version)" == "cargo-about $CARGO_ABOUT_VERSION" ]] ||
		die "installed cargo-about does not report $CARGO_ABOUT_VERSION"
	echo "installed cargo-about $CARGO_ABOUT_VERSION (checksum verified)"
fi

# 9. cargo-dist, verified against the release checksum. Linux uses the static musl build.
if [[ "$("$tools/bin/dist" --version 2>/dev/null || true)" == "cargo-dist $CARGO_DIST_VERSION" ]]; then
	echo "reusing cargo-dist $CARGO_DIST_VERSION"
else
	case "$(uname -s)" in
	Linux) os=unknown-linux-musl ;;
	Darwin) os=apple-darwin ;;
	*) die "unsupported OS for cargo-dist: $(uname -s)" ;;
	esac
	case "$(uname -m)" in
	x86_64 | amd64) arch=x86_64 ;;
	arm64 | aarch64) arch=aarch64 ;;
	*) die "unsupported architecture for cargo-dist: $(uname -m)" ;;
	esac
	release="cargo-dist-${arch}-${os}"
	archive="$release.tar.xz"
	base="https://github.com/axodotdev/cargo-dist/releases/download/v${CARGO_DIST_VERSION}"
	(
		cd "$work"
		curl -fsSL -o "$archive" "$base/$archive"
		curl -fsSL -o "$archive.sha256" "$base/$archive.sha256"
		# The published checksum names the archive with a binary-mode marker, which both checkers accept.
		"${sha_check[@]}" "$archive.sha256" || die "checksum mismatch for $archive"
		tar -xJf "$archive" "$release/dist"
	)
	install -m 0755 "$work/$release/dist" "$tools/bin/dist"
	[[ "$("$tools/bin/dist" --version)" == "cargo-dist $CARGO_DIST_VERSION" ]] ||
		die "installed cargo-dist does not report $CARGO_DIST_VERSION"
	echo "installed cargo-dist $CARGO_DIST_VERSION (checksum verified)"
fi

# 10. Warm the dprint plugin cache.
"$tools/bin/dprint" output-resolved-config >/dev/null
echo "bootstrap complete"
