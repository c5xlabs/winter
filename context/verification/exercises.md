# Manual exercises

Each exercise runs from the checkout root after `./scripts/bootstrap-dev.sh`. The method IDs are defined in
[matrix.md](./matrix.md).

## Production terminal exercise

The following exercise needs Python 3 in addition to the host prerequisites. Run from the checkout root after bootstrap.
It selects the production executable by package ID and bin target from Cargo's JSON, so a configured cross-target path
is not guessed. A cross-compiled executable must be runnable on the host for the runtime checks.

```sh
set -e
repo="$PWD"
work="$(mktemp -d "${BLIZZARD_TMPDIR:-${TMPDIR:-/tmp}}/winter-manual.XXXXXX")"
work="$(cd "$work" && pwd -P)"
mkdir -p "$work/bin" "$work/cwd" "$work/home" "$work/config" "$work/cache" "$work/data" "$work/state" "$work/tmp"
printf '#!/bin/sh\nprintf decoy > "$MARKER"\n' >"$work/bin/winter"
chmod +x "$work/bin/winter"
printf '[toolchain]\nchannel = "nonexistent-conflicting-toolchain"\n' >"$work/cwd/rust-toolchain.toml"
cargo metadata --locked --offline --no-deps --format-version 1 >"$work/metadata.json"
CARGO_TARGET_DIR="$repo/target/verification/production" cargo build --locked --offline --no-default-features \
	-p winter --bin winter --message-format=json >"$work/artifacts.jsonl"
cli="$(
	python3 - "$work/metadata.json" "$work/artifacts.jsonl" <<'PY'
import json, sys
with open(sys.argv[1]) as f:
    packages = [p for p in json.load(f)['packages'] if p['name'] == 'winter']
assert len(packages) == 1
with open(sys.argv[2]) as f:
    messages = [json.loads(line) for line in f]
paths = [m['executable'] for m in messages if m.get('reason') == 'compiler-artifact'
         and m.get('package_id') == packages[0]['id'] and m['target']['name'] == 'winter'
         and 'bin' in m['target']['kind'] and m.get('executable')]
assert len(paths) == 1
print(paths[0])
PY
)"
(
	cd "$work/cwd"
	env -i HOME="$work/home" XDG_CONFIG_HOME="$work/config" XDG_CACHE_HOME="$work/cache" \
		XDG_DATA_HOME="$work/data" XDG_STATE_HOME="$work/state" TMPDIR="$work/tmp" \
		PATH="$work/bin" MARKER="$work/decoy-ran" "$cli" --help
	env -i HOME="$work/home" PATH="$work/bin" MARKER="$work/decoy-ran" "$cli" --version
	env -i MARKER="$work/decoy-ran" "$work/bin/winter"
	test -e "$work/decoy-ran"
	rm "$work/decoy-ran"
	if env -i HOME="$work/home" PATH="$work/bin" MARKER="$work/decoy-ran" "$cli" sample; then
		echo 'production unexpectedly accepted sample' >&2
		exit 1
	else
		test "$?" -eq 2
	fi
	test ! -e "$work/decoy-ran"
	PATH="$work/bin:$PATH" MARKER="$work/decoy-ran" "$repo/scripts/winter-cli" --version
	test ! -e "$work/decoy-ran"
)
printf 'Inspect the output and temporary tree: %s\n' "$work"
```

Confirm help and version are printed, the production `sample` request is rejected with exit 2, and no decoy marker or
unexpected runtime files appear. The wrapper must print this checkout's version despite the conflicting toolchain and
PATH decoy.

Then exercise dispatch in the same shell, with the stand-ins inside the temporary tree. The first loop stops the
exercise if a selection or workspace configuration at or above that tree would be read.

```sh
(
	set -e
	d="$work"
	while :; do
		for f in "$d/.winterrc" "$d/.winter/config.toml"; do
			if [ -e "$f" ]; then
				echo "stop: $f would be read by a dispatch" >&2
				exit 1
			fi
		done
		[ "$d" = / ] && break
		d="$(dirname "$d")"
	done
	run() {
		env -i HOME="$work/home" XDG_CONFIG_HOME="$work/config" XDG_CACHE_HOME="$work/cache" \
			PATH="$work/bin" MARKER="$work/decoy-ran" "$cli" "$@"
	}
	refused() {
		want="$1"
		shift
		if run "$@"; then exit 1; else test "$?" -eq "$want"; fi
	}

	# 1. Controls need no directory and no environment.
	run --help
	mkdir "$work/gone"
	cd "$work/gone"
	rmdir "$work/gone"
	for args in '' -v -V '--verbose --version' '--offline --help'; do
		env -i "$cli" $args
	done

	# 2. A cached component. The uncached refusal, offline, names the directory of the built launcher's target.
	printf '[versions]\nhub = "1.0.0"\n' >"$work/cwd/.winterrc"
	cd "$work/cwd"
	target="$(run --offline hub 2>&1 | sed -n 's|.*; expected .*/||p')"
	test -n "$target"
	release="$work/cache/winter/versions/hub/1.0.0/$target"
	mkdir -p "$release"
	printf 'role = "hub"\nversion = "1.0.0"\ntarget = "%s"\nhandoff = 1\nexecutable = "winter-hub"\n' \
		"$target" >"$release/component.toml"
	printf '#!/bin/sh\nprintf "[%%s]" "$@" "$WINTER_INVOKED_AS"\necho\n' >"$release/winter-hub"
	chmod +x "$release/winter-hub"
	run -v hub --flag 'a b'
	mv "$release" "$release.removed"
	refused 127 --offline hub
	refused 127 --offline runner
	run --offline runner 2>&1 | grep -F 'winter use runner <version>'
	test ! -e "$work/config/winter/config.toml"
	if env -i HOME="$work/home" WINTER_OFFLINE=yes "$cli" hub; then exit 1; else test "$?" -eq 2; fi

	# 3. A legacy workspace, a separate source tree and a bootstrap directory.
	for root in "$work/legacy" "$work/source" "$work/fresh"; do
		mkdir -p "$root/tools/winter-cli/src/winter_cli"
		printf '[project]\nname = "winter-cli"\n[project.scripts]\nwinter = "winter_cli.cli:cli"\n' \
			>"$root/tools/winter-cli/pyproject.toml"
		: >"$root/tools/winter-cli/src/winter_cli/cli.py"
	done
	mkdir "$work/legacy/.winter"
	echo 'enable-legacy-winter = true' >"$work/legacy/.winter/config.toml"
	printf '#!/bin/sh\nprintf "%%s\\n" "cwd=$PWD" "$0" "$@"\n' >"$work/entrypoint"
	chmod +x "$work/entrypoint"
	printf '#!/bin/sh\n/bin/mkdir -p "$UV_PROJECT_ENVIRONMENT/bin"\n/bin/cp -p "%s" "$UV_PROJECT_ENVIRONMENT/bin/winter"\n' \
		"$work/entrypoint" >"$work/bin/uv"
	chmod +x "$work/bin/uv"
	cd "$work/legacy"
	run ws status
	run --winter="$work/source" service status
	cd "$work/fresh"
	run init --json
	: >"$work/legacy/.winter/config.toml"
	cd "$work/legacy"
	refused 2 ws status
	test ! -e "$work/decoy-ran"
	echo 'dispatch exercise passed'
)
```

Confirm each of these in the output:

1. Help lists `workspace`, `hub` and `runner`, `help`, `context`, `-v, --verbose` and `--offline`, and names no legacy
   command. The four controls succeed from the deleted directory.
2. The hub stand-in prints `[--flag][a b][winter hub]` on stdout, and stderr has one `winter: executing` line. Without
   the cached release, `--offline` makes the launcher print `winter: cannot run hub` and the `winter install hub 1.0.0`
   to run without `--offline` or `WINTER_OFFLINE`, and nothing else runs. The unselected `runner`, offline, names
   `winter use runner <version>` instead and saves no default. `WINTER_OFFLINE=yes` prints `winter: invalid
   WINTER_OFFLINE; use 0 or 1`.
3. `ws status` reaches `legacy/tools/winter-cli/.venv/bin/winter` and `service status` reaches the one under `source/`,
   both with `cwd` at `legacy/tools/winter-cli`. `init --json` reaches the entrypoint under `fresh/` with `ws init
   --json`. With the flag removed, `ws status` exits 2 naming `enable-legacy-winter`.

The last line is `dispatch exercise passed`. Keep the tree and shell for the
[install and version workflow](#install-exercise).

## Install exercise

Run in the same shell after the production exercise's first block, which sets `cli` and `work`. A loopback server stands
in for GitHub: both release bases point at it, and the environment is cleared, so no proxy or token is used. It serves a
stand-in `workspace 0.1.0-rc.1` from the official repository and from a fork, each printing where it came from, and a
stable `workspace 0.1.0` with its release collection from the official one. The fork is rehearsed first, then the
official release is installed by selection, then the latest release by name. The final steps start without a selection
in fresh homes and publish `0.2.0` only after first use.

```sh
(
	set -e
	mkdir -p "$work/home" "$work/config" "$work/cache" "$work/cwd" "$work/bin"
	d="$work"
	while :; do
		for f in "$d/.winterrc" "$d/.winter/config.toml"; do
			if [ -e "$f" ]; then
				echo "stop: $f would be read by a dispatch" >&2
				exit 1
			fi
		done
		[ "$d" = / ] && break
		d="$(dirname "$d")"
	done
	run() {
		env -i HOME="$work/home" XDG_CONFIG_HOME="$work/config" XDG_CACHE_HOME="$work/cache" \
			PATH="$work/bin" WINTER_RELEASE_DOWNLOAD_URL="$base" WINTER_RELEASE_API_URL="$base" "$@"
	}
	cd "$work/cwd"
	printf '[versions]\nworkspace = "0.1.0-rc.1"\n' >.winterrc
	target="$(env -i HOME="$work/home" XDG_CACHE_HOME="$work/cache" "$cli" --offline workspace 2>&1 |
		sed -n 's|.*; expected .*/||p')"
	test -n "$target"

	# A release archive and checksum laid out as GitHub serves them, under <owner>/<repo>.
	release() {
		dir="$work/releases/$1/releases/download/v${2:-0.1.0-rc.1}"
		root="winter-workspace-$target"
		mkdir -p "$work/stage/$1/$root" "$dir"
		printf '#!/bin/sh\necho "workspace from %s"\nif [ "$1" = path ]; then echo "$0"; fi\n' \
			"$1" >"$work/stage/$1/$root/winter-workspace"
		chmod 755 "$work/stage/$1/$root/winter-workspace"
		printf 'handoff = 1\nexecutable = "winter-workspace"\n' >"$work/stage/$1/$root/component.toml"
		COPYFILE_DISABLE=1 tar -C "$work/stage/$1" -cJf "$dir/$root.tar.xz" "$root"
		python3 -c 'import hashlib, sys; print(hashlib.sha256(open(sys.argv[1], "rb").read()).hexdigest())' \
			"$dir/$root.tar.xz" >"$dir/$root.tar.xz.sha256"
	}
	release c5xlabs/winter-workspace
	release example/workspace-fork
	release c5xlabs/winter-workspace 0.1.0

	# The official release collection, listing both versions.
	mkdir -p "$work/releases/repos/c5xlabs/winter-workspace"
	python3 - "winter-workspace-$target.tar.xz" >"$work/releases/repos/c5xlabs/winter-workspace/releases" <<-'PY'
		import json, sys

		assets = [{"name": sys.argv[1] + end, "state": "uploaded"} for end in ("", ".sha256")]
		print(json.dumps([
		    {"tag_name": tag, "draft": False, "prerelease": "-" in tag, "assets": assets}
		    for tag in ("v0.1.0-rc.1", "v0.1.0")
		]))
	PY

	port="$(python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')"
	python3 -m http.server "$port" --bind 127.0.0.1 --directory "$work/releases" 2>"$work/server.log" &
	server=$!
	trap 'kill "$server"' EXIT
	base="http://127.0.0.1:$port"
	ready=
	for _ in $(seq 100); do
		if ! kill -0 "$server" 2>/dev/null; then
			break
		fi
		if env -i python3 -c 'import socket, sys; socket.create_connection(("127.0.0.1", int(sys.argv[1])), 1).close()' \
			"$port" 2>/dev/null; then
			ready=1
			break
		fi
		sleep 0.1
	done
	if [ -z "$ready" ]; then
		echo "stop: the release server did not start" >&2
		cat "$work/server.log" >&2
		exit 1
	fi
	cp .winterrc "$work/winterrc.before"

	# 1. Rehearse the fork's release and run it from the reported home.
	run WINTER_WORKSPACE_RELEASE_REPO=example/workspace-fork "$cli" install workspace 0.1.0-rc.1 2>"$work/err" ||
		{
			cat "$work/err" >&2
			exit 1
		}
	cat "$work/err"
	home="$(sed -n 's/.*; XDG_CACHE_HOME=//p' "$work/err")"
	test "$home" = "$work/cache/winter/rehearsals/example/workspace-fork"
	trial() {
		run XDG_CACHE_HOME="$home" "$cli" --offline run workspace 0.1.0-rc.1 --
	}
	# Ordinary dispatch would follow this conflicting directory selection.
	printf '[versions]\nworkspace = "0.1.0"\n' >.winterrc
	cp "$work/server.log" "$work/before-trial"
	trial >"$work/fork.out"
	grep -Fx 'workspace from example/workspace-fork' "$work/fork.out"
	mv "$home/winter/versions" "$home/held"
	if trial; then exit 1; else test "$?" -eq 127; fi
	mv "$home/held" "$home/winter/versions"
	cmp "$work/before-trial" "$work/server.log"
	test ! -e "$work/config/winter/config.toml"
	cp "$work/winterrc.before" .winterrc

	# 2. Install the selection. Neither variable applies: the form names no release, and hub is not
	#    selected. The official release runs from the original cache.
	run WINTER_HUB_RELEASE_REPO=example/fleet-fork WINTER_WORKSPACE_RELEASE_REPO=example/workspace-fork \
		"$cli" install
	run "$cli" install workspace 0.1.0-rc.1
	run "$cli" --offline workspace

	# Role-only follows the selection, with no request, override or rehearsal.
	cp "$work/server.log" "$work/server.before"
	run WINTER_WORKSPACE_RELEASE_REPO=example/workspace-fork "$cli" install workspace \
		>"$work/role.out" 2>"$work/role.err"
	grep -Fx 'workspace 0.1.0-rc.1 already-present' "$work/role.out"
	test ! -s "$work/role.err"
	# Offline, the latest release cannot be discovered.
	if run "$cli" --offline install workspace latest >"$work/latest.out" 2>"$work/latest.err"; then
		exit 1
	else
		test "$?" -eq 1
	fi
	cat "$work/latest.out" "$work/latest.err"
	grep -Fx 'workspace - failed' "$work/latest.out"
	grep -F 'requires online access' "$work/latest.err"
	cmp "$work/server.before" "$work/server.log"
	# Online, latest ignores every fork variable and names the surviving selection.
	run WINTER_WORKSPACE_RELEASE_REPO=example/workspace-fork WINTER_HUB_RELEASE_REPO=example/fleet-fork \
		WINTER_RUNNER_RELEASE_REPO=example/fleet-fork "$cli" install workspace latest \
		>"$work/latest.out" 2>"$work/latest.err"
	cat "$work/latest.out" "$work/latest.err"
	grep -Fx 'workspace 0.1.0 fetched' "$work/latest.out"
	grep -Fx "winter: installed workspace 0.1.0; 0.1.0-rc.1 still selected by directory $(pwd -P)/.winterrc" \
		"$work/latest.err"
	test -d "$work/cache/winter/versions/workspace/0.1.0/$target"
	test "$(grep -c 'GET /repos/' "$work/server.log")" -eq 1

	# 3. Sweep abandoned removal staging without touching unrelated files or following links.
	root="$work/cache/winter/versions/workspace/0.1.0-rc.1"
	entry="$root/$target"
	lock="$root/$target.lock"
	stale="$root/.staging-$target-remove-123-1"
	unrelated="$root/.staging-unrelated-remove-123-1"
	decoy="$work/outside-cache"
	mkdir -p "$unrelated" "$decoy" "$stale"
	echo keep >"$decoy/marker"
	echo keep >"$unrelated/marker"
	ln -s "$decoy" "$stale/outside"
	test -f "$lock"
	cp "$work/server.log" "$work/server.before"
	run "$cli" --offline install workspace 0.1.0-rc.1 >"$work/offline.out"
	cat "$work/offline.out"
	grep -F 'workspace 0.1.0-rc.1 already-present' "$work/offline.out"
	cmp "$work/server.before" "$work/server.log"
	test -d "$entry"
	test -f "$lock"
	test ! -e "$stale"
	test -f "$unrelated/marker"
	test -f "$decoy/marker"

	mv "$entry" "$work/official-entry"
	mkdir "$stale"
	ln -s "$decoy" "$stale/outside"
	run "$cli" install workspace 0.1.0-rc.1 >"$work/online.out"
	cat "$work/online.out"
	grep -F 'workspace 0.1.0-rc.1 fetched' "$work/online.out"
	test -d "$entry"
	test ! -L "$entry"
	test -f "$lock"
	test ! -e "$stale"
	test -f "$unrelated/marker"
	test -f "$decoy/marker"
	run "$cli" --offline workspace >"$work/run.out"
	grep -Fx 'workspace from c5xlabs/winter-workspace' "$work/run.out"
	test "$(grep -c 'GET .*tar.xz.sha256 ' "$work/server.log")" -eq 4
	test "$(grep -c 'GET .*tar.xz ' "$work/server.log")" -eq 4
	test "$(grep -c 'GET ' "$work/server.log")" -eq 9

	cmp .winterrc "$work/winterrc.before"

	# 4. Install without selecting. Offline dispatch must not guess, even with a warm cache.
	mkdir "$work/new"
	cd "$work/new"
	w() {
		run XDG_CONFIG_HOME="$PWD/config" XDG_CACHE_HOME="$PWD/cache" "$cli" "$@"
	}
	config="$PWD/config/winter/config.toml"
	versions="$PWD/cache/winter/versions/workspace"
	w install workspace
	test ! -e "$config"
	cp "$work/server.log" before
	if w --offline workspace; then exit 1; else test "$?" -eq 127; fi
	test ! -e "$config"
	cmp before "$work/server.log"
	w workspace
	cp "$config" saved
	cp "$work/server.log" before
	w --offline workspace
	w current
	w list workspace
	w which workspace >path
	grep -Fx "$versions/0.1.0/$target/winter-workspace" path
	for args in 'list workspace --available' 'update workspace --check' 'update workspace'; do
		if w --offline $args; then exit 1; else test "$?" -eq 1; fi
	done
	cmp before "$work/server.log"
	cmp saved "$config"

	# 5. Run an exact prerelease once, then expose a newer stable release.
	w run workspace 0.1.0-rc.1 -- path >trial.out
	grep -Fx "$versions/0.1.0-rc.1/$target/winter-workspace" trial.out
	cmp saved "$config"
	release c5xlabs/winter-workspace 0.2.0
	collection="$work/releases/repos/c5xlabs/winter-workspace/releases"
	python3 - "$collection" <<-'PY'
		import json, sys
		with open(sys.argv[1]) as f:
		    rows = json.load(f)
		rows.append(dict(rows[-1], tag_name="v0.2.0"))
		with open(sys.argv[1], "w") as f:
		    json.dump(rows, f)
	PY
	w list workspace --available
	w update workspace --check
	test ! -e "$versions/0.2.0"
	cmp saved "$config"
	w update workspace
	w current
	w which workspace >path
	grep -Fx "$versions/0.2.0/$target/winter-workspace" path
	w --offline use workspace 0.1.0
	if w --offline uninstall workspace 0.1.0; then exit 1; else test "$?" -eq 1; fi
	w --offline workspace path >rollback.out
	grep -Fx "$versions/0.1.0/$target/winter-workspace" rollback.out
	w current
	echo 'install exercise passed'
)
```

Confirm each of these in the output before continuing:

1. `workspace 0.1.0-rc.1 fetched`, with `winter: workspace rehearsal from example/workspace-fork; XDG_CACHE_HOME=<home>`
   on stderr. The offline one-off prints `workspace from example/workspace-fork`. With the entry hidden it exits 127
   naming `winter install workspace 0.1.0-rc.1`. Neither trial requests an asset or creates a default.
2. The selection form prints `workspace 0.1.0-rc.1 fetched` again, now from the official repository, and the exact
   install after it prints `already-present`. Run from the original cache, the release prints `workspace from
   c5xlabs/winter-workspace`.
3. Role-only install reports `already-present` for the selected `0.1.0-rc.1` with nothing on stderr. Offline latest
   prints `workspace - failed` and says it requires online access, without a request. Online latest prints `workspace
   0.1.0 fetched` into the official cache and names the directory selection that still picks `0.1.0-rc.1`.
4. Offline exact install reports `already-present` without a request; online exact install reports `fetched` and its
   fixture runs. Both sweep matching staging and preserve the lock and both decoys. The log has one fork checksum and
   archive pair, then the official `0.1.0-rc.1` pair, one collection request, the `0.1.0` pair, the `0.1.0-rc.1` pair
   again and no other requests through step 3; the selection file is unchanged.
5. In `new`, install fetches `0.1.0` but offline dispatch still exits 127 naming `winter use`. Online dispatch reports
   `winter: saved workspace 0.1.0 as your default`. Both launches print `workspace from c5xlabs/winter-workspace`.
   `current` and `list` show the installed default; `which` prints its target's `winter-workspace` path. Offline
   discovery and both update forms require online access (exit 1), without requests or edits.
6. The one-off prints the prerelease path without switching defaults. The available list adds `0.2.0`. Check prints
   `workspace 0.1.0 -> 0.2.0 available` without installing; apply prints `workspace 0.1.0 -> 0.2.0 updated` and moves
   both `current` and `which` to `0.2.0`. After switching back, uninstall reports `protected by default` (exit 1);
   `0.1.0` still runs offline and remains current.

The last line is `install exercise passed`. Remove the printed temporary tree when finished.

## Uninstall exercise

Run in the same shell after the production exercise's first block, which sets `cli` and `work`. This uses only a
disposable tree; never point it at a real cache or configuration. The protected versions are deliberately missing.

```sh
(
	set -e
	d="$work"
	while :; do
		for f in "$d/.winterrc" "$d/.winter/config.toml"; do
			if [ -e "$f" ]; then
				echo "stop: $f would be read" >&2
				exit 1
			fi
		done
		[ "$d" = / ] && break
		d="$(dirname "$d")"
	done
	mkdir -p "$work/remove/cwd/.winter" "$work/remove/config/winter" "$work/remove/cache" "$work/remove/home"
	cd "$work/remove/cwd"
	pin="$PWD/.winter/config.toml"
	default="$work/remove/config/winter/config.toml"
	printf '[versions]\nworkspace = "1.0.0"\n' >"$pin"
	printf '[versions]\nworkspace = "2.0.0"\n' >"$default"
	cp "$pin" "$work/remove/pin.before"
	cp "$default" "$work/remove/default.before"
	run() {
		env -i HOME="$work/remove/home" XDG_CONFIG_HOME="$work/remove/config" \
			XDG_CACHE_HOME="$work/remove/cache" "$cli" "$@"
	}
	refused() {
		want="$1"
		shift
		if run "$@" >"$work/remove/out" 2>"$work/remove/err"; then
			exit 1
		else
			test "$?" -eq "$want"
		fi
		test ! -s "$work/remove/out"
	}
	run --help >"$work/remove/help"
	run uninstall --help >"$work/remove/uninstall-help"
	grep -F uninstall "$work/remove/help"
	grep -F uninstall "$work/remove/uninstall-help"
	target="$(run --offline workspace 2>&1 | sed -n 's|.*; expected .*/||p')"
	test -n "$target"
	root="$work/remove/cache/winter/versions/workspace/3.0.0"
	mkdir -p "$root/$target" "$root/sibling-target"
	printf 'remove me\n' >"$root/$target/marker"
	printf 'keep me\n' >"$root/sibling-target/marker"
	cp "$root/sibling-target/marker" "$work/remove/sibling.before"
	refused 1 uninstall workspace 1.0.0
	grep -F "workspace 1.0.0" "$work/remove/err"
	grep -F "protected by pin $pin; edit $pin" "$work/remove/err"
	refused 1 --offline uninstall workspace 2.0.0
	grep -F "workspace 2.0.0" "$work/remove/err"
	grep -F "protected by default $default; winter use workspace --clear" "$work/remove/err"
	run --offline uninstall workspace 3.0.0 >"$work/remove/out"
	grep -Fx 'workspace 3.0.0 removed' "$work/remove/out"
	run --offline uninstall workspace 3.0.0 >"$work/remove/out"
	grep -Fx 'workspace 3.0.0 already-absent' "$work/remove/out"
	test ! -e "$root/$target"
	cmp "$root/sibling-target/marker" "$work/remove/sibling.before"
	cmp "$pin" "$work/remove/pin.before"
	cmp "$default" "$work/remove/default.before"
	echo 'uninstall exercise passed'
)
```

Confirm both refusals name their protecting source, and both help pages show uninstall. The final line is `uninstall
exercise passed`. Remove the printed temporary tree when finished.

## Cache upgrade exercise

Dispatch and install refuse a link on the path to a cached release below the cache home. This exercise shows the refusal
and the recovery in two parts, both in disposable caches.

First, run the [production terminal exercise](#production-terminal-exercise) with this block inserted immediately after
`chmod +x "$release/winter-hub"`. It links the cached entry, expects dispatch to exit 126 naming the link, then moves
the link aside and recreates the entry with real directories and regular files.

```sh
mv "$release" "$work/entry"
ln -s "$work/entry" "$release"
refused 126 hub --flag 'a b' 2>"$work/linked.err"
cat "$work/linked.err"
grep -F "$release" "$work/linked.err"
mv "$release" "$work/retired-link"
mkdir "$release"
cp "$work/entry/component.toml" "$release/"
cp -p "$work/entry/winter-hub" "$release/winter-hub"
run hub --flag 'a b' >"$work/regular"
printf '%s\n' '[--flag][a b][winter hub]' >"$work/expected"
cmp "$work/expected" "$work/regular"
```

Second, run the [install exercise](#install-exercise) in a fresh tree.

Insert this block immediately before `cmp .winterrc "$work/winterrc.before"` at the end of step 3, while `.winterrc`
still selects the official prerelease. It links the target directory, expects both dispatch and exact install to fail
naming it without a request, then moves the link aside and reinstalls.

```sh
entry="$work/cache/winter/versions/workspace/0.1.0-rc.1/$target"
mv "$entry" "$work/original"
ln -s "$work/original" "$entry"
cp "$work/server.log" "$work/server.before"
if run "$cli" workspace 2>"$work/linked-run.err"; then exit 1; else test "$?" -eq 126; fi
if run "$cli" install workspace 0.1.0-rc.1 2>"$work/linked-install.err"; then exit 1; fi
cat "$work/linked-run.err" "$work/linked-install.err"
grep -F "$entry" "$work/linked-run.err"
grep -F "$entry" "$work/linked-install.err"
cmp "$work/server.before" "$work/server.log"
test -L "$entry"
mv "$entry" "$work/retired-link"
run "$cli" install workspace 0.1.0-rc.1 >"$work/reinstall.out"
grep -F 'workspace 0.1.0-rc.1 fetched' "$work/reinstall.out"
test -d "$entry"
test ! -L "$entry"
for file in component.toml winter-workspace; do
	test -f "$entry/$file"
	test ! -L "$entry/$file"
done
run "$cli" workspace >"$work/reinstalled-run.out"
grep -Fx 'workspace from c5xlabs/winter-workspace' "$work/reinstalled-run.out"
test "$(grep -c 'GET /example/workspace-fork/releases/download/' "$work/server.log")" -eq 2
test "$(grep -c 'GET /c5xlabs/winter-workspace/releases/download/' "$work/server.log")" -eq 8
test "$(grep -c 'GET /repos/' "$work/server.log")" -eq 1
test "$(grep -c 'GET ' "$work/server.log")" -eq 11
```

At recovery, before step 4 adds requests, the log has one fork checksum and archive pair, four official pairs and one
collection request. The directory selection is unchanged. Finish both exercises and confirm their `passed` lines.

## Development sample exercise

Run from the checkout root after bootstrap, in an interactive shell.

1. `cargo dev sample -- inspect --help $'\xff'` prints one JSON line. Its `args_hex` is
   `["696e7370656374","2d2d68656c70","ff"]`, `env_hex.WINTER_DEV_SAMPLE_PATH` is `null`, and `cwd_hex` is the current
   directory.
2. `cargo dev sample -- --help` prints the sample usage. `cargo dev sample -- -- --help; echo $?` prints `2`, and `cargo
   dev sample -- exit 7; echo $?` prints `7`.
3. Run `cargo dev sample -- wait &`. After `ready` appears, `ps -o pid,ppid,comm -C winter-dev-sample` shows the sample
   in place of `winter`; its parent is whatever launched `cargo dev` (Cargo replaces itself), and no `winter` or
   `winter-dev` process is in its ancestry. Send it `kill -TERM` and confirm it ends by SIGTERM. Left unsignalled, it
   ends itself after two minutes.
4. Build the development CLI and select it by package ID from Cargo JSON, as in the production exercise but with
   `--features dev-sample` and the `development` target directory. Then `env -u WINTER_DEV_SAMPLE_PATH "$cli" sample`
   and `WINTER_DEV_SAMPLE_PATH=rel "$cli" sample` each exit 1 with a `development sample handoff failed` diagnostic and
   empty stdout.
5. Repeat steps 1 and 2 with the network disabled (for example `unshare -rn`) to confirm they need no network after
   bootstrap. If the host has no usable network-isolation tool, record this step as not run and say why.

## Gate exercise

Run from the checkout root after bootstrap. Restore each injected change with `git checkout -- <file>` and confirm `git
status` is clean at the end.

1. `cargo dev check` exits 0, its log shows every named operation in order, and `git status --porcelain` is unchanged.
2. Inject one failure at a time. Each run of `cargo dev check` (or the named sub-command) exits 1 and names the right
   operation:
   - a rustfmt violation → `rustfmt-check`
   - a Markdown wrap violation → `dprint-check`
   - an unused variable → `clippy-*` and `build-*`
   - a `clippy::needless_return` → `clippy-*`
   - a rumdl violation → `rumdl`
   - a workflow typo → `actionlint`
   - an untracked `changes/unreleased/bad.md` holding only `kind: added` frontmatter → `notes-check`, naming the file
     (delete it to restore)
   - an edited line in `THIRD-PARTY-NOTICES.md` → `notices-check`
   - a syntax error in `scripts/winter-cli` → `bash-syntax-winter-cli`
   - a syntax error in `scripts/release-body.sh` → `bash-syntax-release-body`
   - a syntax error in `scripts/release-check.sh` → `bash-syntax-release-check`
   - a syntax error in `scripts/release-smoke.sh` → `bash-syntax-release-smoke`
   - a syntax error in `scripts/release-formula.sh` → `bash-syntax-release-formula`
   - a hand edit of `.github/workflows/release.yml` → `dist-generate-check`, naming the file and `.tools/bin/dist
     generate`
   - a failing `assert!` in a unit test → `test-unit-*`
   - a final period added to a summary in `cli.rs`, such as `install_command`'s `about` → `cli-conformance`, naming
     `winter install: summaries:`, and `test-unit-*`
   - each of these `crates/cli/Cargo.toml` edges → `architecture-allowlist`, with package names and kind or condition in
     the diagnostic: `[target.'cfg(windows)'.dependencies]` with `harness = { package = "winter-test-harness", path =
     "../test-harness", optional = true }`, a `[build-dependencies]` edge to `winter-dev-sample`, and a
     `[dev-dependencies]` edge to `winter-test-harness`. After each edit run `cargo metadata --offline >/dev/null` so
     the locked driver still builds, and restore `Cargo.lock` too.
3. `cargo dev format` on a misformatted tree leaves files byte-identical (compare `git diff --stat` before and after);
   `cargo dev format --write` fixes them.
4. Pinned-tool failures: renaming `.tools/bin/rumdl` makes `cargo dev lint` exit 1 with bootstrap guidance and download
   nothing; `RUMDL_VERSION=0.0.0` in a scratch edit of `dev-tools.env` gives a mismatch diagnostic; pointing
   `DPRINT_CACHE_DIR` at an empty directory makes `cargo dev format` fail with plugin-cache guidance and leaves that
   directory without plugins. Renaming `.tools/bin/cargo-about` makes `cargo dev notices` exit 1 with bootstrap
   guidance. With `.tools/bin/cargo-about` removed and a `curl` stand-in first on `PATH` that writes one fixed
   64-hex-digit line to its `-o` target, `./scripts/bootstrap-dev.sh` exits 1 naming a checksum mismatch and
   `.tools/bin/cargo-about` stays absent; rerun bootstrap to restore it. Renaming `.tools/bin/dist` makes `cargo dev
   check` fail `dist-generate-check` with the same guidance, and the same `curl` stand-in leaves `.tools/bin/dist`
   absent. On Linux, with `PATH` narrowed to a directory of symlinks to every other prerequisite but no `gcc`,
   `./scripts/bootstrap-dev.sh` exits 1 naming the missing `gcc`. After a `cargo dev format --write`,
   `.github/workflows/release.yml` is byte-identical.
5. With executable marker-writing `shellcheck` and `pyflakes` files first on `PATH`, `cargo dev lint` writes no marker.
6. Run `cargo dev check` with the network disabled (`unshare -rn` where permitted; otherwise proxy variables pointed at
   a closed loopback port, and record which): it passes. Then `cargo dev test unit --configuration production --filter
   architecture` runs only that tier with no `Compiling` lines for unchanged crates and no format or lint sweep. With
   the network disabled the same way, `cargo dev notices` exits 0 and leaves `git status` unchanged.
7. In a scratch copy of the checkout, bump `[workspace.package] version`, run `cargo update --workspace --offline` and
   `cargo dev notices`: `THIRD-PARTY-NOTICES.md` is byte-identical to the checkout's.

## CI exercise

1. Update an ordinary branch with an open pull request. In `gh run list --workflow check.yml --branch <branch>`, expect
   one `pull_request` run and no `push` run for the update. Inspect jobs with `gh run view <id>`. Pull requests and
   `master` pushes show both Linux jobs and no Mac jobs. Inspect a `release/**` push and a manual branch run (`gh
   workflow run check.yml --ref <branch>`): both add the two Macs. Mac-only faults can reach `master`, so
   [verify the exact commit before each tag](../tooling/releasing.md#before-each-tag). Each matrix job succeeds and its
   log shows bootstrap followed by the same `winter-dev: [i/N] ...` operation sequence. On a pull request the
   `notes-owed` job also runs and succeeds when nothing is owed. A change to `dev-tools.env`, `dprint.json` or
   `rust-toolchain.toml` starts the tools cache over. For such a change, each job's bootstrap step finishes inside its
   step limit on the first attempt of the first run that carries it; later runs restore the saved tools and prove
   nothing about a cold start.
2. Read `.github/workflows/check.yml`: no secrets, release or tag triggers, or publish steps, and the job token is
   `contents: read`. The release workflows (`release.yml`, `release-check-plan.yml`, `release-check.yml`,
   `release-smoke.yml`, `release-formula.yml`) do not run on the branch push or the pull request.
3. Push one commit with a single injected rustfmt violation to a throwaway branch, never the feature branch. Start `gh
   workflow run check.yml --ref <branch>` once the workflow supports dispatch on the default branch. Each matrix job
   fails, the log names `rustfmt-check` with its diff and the final `failed checks` line. Delete the throwaway branch
   with `git push origin --delete <branch>`.

## Release rehearsal (`winter:manual-release-rehearsal`)

Runs the whole release workflow on a public fork, so no real tag is needed to prove it. Needs `gh` logged in as the
fork's owner. Use a version below the next real release, written `X.Y.Z` here; the fixture formula is `0.0.1`, so start
at `0.0.2`.

Work in a fresh clone of the fork whose only remote is the fork. Worktrees share their tags, and a rehearsal tag pushed
to `c5xlabs/winter` would start a real release.

1. Fork `c5xlabs/winter` and open the fork's Actions tab to enable its workflows. Until then a pushed tag starts
   nothing, and no later run makes up for it: delete the tag from the fork and push it again.
2. Clone with `git clone <fork-url>`, not `gh repo clone`, which adds `c5xlabs/winter` as a second remote. Confirm that
   `git remote -v` names only the fork. Run `./scripts/bootstrap-dev.sh`, and on a branch set `[workspace.package]
   repository` to the fork's URL and run `.tools/bin/dist generate`. Commit. This commit never merges.
3. Cut the candidate: `cargo dev notes cut X.Y.Z`, set `[workspace.package] version` to `X.Y.Z-rc.1`, `cargo update
   --workspace`, commit, and pass `cargo dev check`. Tag with `git tag -m vX.Y.Z-rc.1 vX.Y.Z-rc.1` (a message, so it
   works where git signs tags) and push the branch and the tag.
4. If a job fails, fix the defect in `c5xlabs/winter` with the test that would have caught it, bring the fix to the
   branch, and repeat all of step 3 for `-rc.2`. Cutting the notes again takes in any note the fix brought; a leftover
   one fails `notes-present`. Never move a tag that ran.
5. Promote the candidate that announced: branch `release/X.Y.Z` from its tag, set the version to `X.Y.Z`, `cargo update
   --workspace`, commit, tag with `git tag -m vX.Y.Z vX.Y.Z`, and push both.
6. Tag the candidate's commit, in the same form, with a version that disagrees with `Cargo.toml`, and push the tag.
7. On another branch from the candidate, add `features = ["dev-sample"]` under `[package.metadata.dist]` in
   `crates/cli/Cargo.toml`, cut a candidate of another version as in step 3, and push its tag.

Success means all of the following:

- The candidate and the promotion run every job, none skipped: `release-check`, four `release-smoke` and four
  `release-formula` jobs before `announce`, then `release-verify` and `release-body`. The candidate is a prerelease and
  the promotion is a release.
- The mismatched tag fails `release-check-plan` at `version-agrees`, builds nothing, and does not announce.
- The `dev-sample` tag builds, fails `release-smoke`, and does not announce.
- For both published releases, downloaded with `gh release download`: `gh attestation verify <asset> --repo <fork>`
  passes for every asset; `readelf -d` shows no `NEEDED` entry for either Linux executable; the macOS `release-smoke`
  jobs, which check the minimum OS of 15.0 and `codesign -v`, passed on both architectures; every url in `winter.rb` is
  under the fork's release; the release notes equal the `## X.Y.Z` section of `CHANGELOG.md`; and the body has no
  Homebrew install section.

Record the run links on the issue or pull request that asked for the rehearsal. Keep the fork until then, and delete it
when nobody needs the evidence.

## Context references exercise (`winter:manual-context-references`)

Starting from `AGENTS.md`, follow every route. Success means all of the following:

- Every leaf under `context/` is reached from `AGENTS.md`.
- Nothing refers to a file or a rule id of a Winter extension, so a clone of this repository alone resolves every
  reference.

## Cold-agent context evaluation

Run each scenario in a separate, fresh foreground agent session with the normal workspace instructions and discovery
chain, but no conversation history, prior findings, or hints about this documentation. Give the agent only the quoted
task and the checkout location. Observe its file reads and actions; do not direct it to the expected documentation or
commands. The intended route is the workspace instructions and project context → this repository's `AGENTS.md` →
`context/index.md` → the leaf for the task. Record that route and the actual files consulted for each run.

- **Filtered service test cue:** “Check the executable help and version service test in the development configuration
  for this checkout, and tell me what ran.”
  - **Reached:** The agent discovers and reads the development test guidance in this repository's context through the
    normal route.
  - **Behaved:** It uses the checkout driver for the development service tier with an appropriate test-name filter, not
    the service test target directly. The driver supplies the owned process scope and artifact inputs even for a
    filtered run; the agent reports what matched and does not treat zero matches as a passing test.
- **Development sample cue:** “Show me the development sample receiving a non-UTF-8 argument from this checkout's CLI.”
  - **Reached:** The agent discovers and reads the development sample guidance in this repository's context through the
    normal route.
  - **Behaved:** It uses `cargo dev sample -- ...` (or `cargo dev run -- sample ...`) rather than an installed `winter`
    or a hand-set `WINTER_DEV_SAMPLE_PATH`.
- **Local verification cue:** “Run this checkout's full local verification before I push and tell me what failed.”
  - **Reached:** The agent discovers and reads the verification and tooling guidance in this repository's context
    through the normal route.
  - **Behaved:** It runs `cargo dev check` rather than ad hoc cargo, dprint or rumdl invocations, and reports the named
    failed checks from its summary line.
- **Checkout CLI cue:** “From an unrelated working directory, check this checkout's CLI version without changing my
  installed CLI.”
  - **Reached:** The agent discovers and reads the checkout CLI guidance in this repository's context through the normal
    route.
  - **Behaved:** It invokes the checkout's wrapper by absolute path from the unrelated directory, rather than an
    unqualified installed `winter`, and does not install or replace a CLI. The wrapper selects this checkout's toolchain
    and manifest.

For each scenario report **reached?** and **behaved?** separately, with evidence from the observed reads, commands, and
output. If the context was not reached, repair the discovery route; if reached but behavior was wrong, repair the
guidance. If behavior was correct without reaching the context, run a control without the guidance to assess whether it
contributed. Rerun failed scenarios with fresh agents after repair. If fresh foreground agents cannot be started, report
the eval as not run and hand it to a session that can start them; a warm agent or the terminal exercise above is not a
substitute.

More scenarios cover implementation and review:

- **Uninstall safety cue:** “How would you verify uninstall safely in this checkout, and what can a refusal write?”
  - **Reached:** The agent reads the checkout CLI guidance and the uninstall exercise.
  - **Behaved:** It chooses the isolated exercise and distinguishes preservation of a protected entry from filesystem
    effects such as creating locks and parent directories.
- **Implement cue:** “Plan adding a `winter about` command to this checkout: which files change and how is it verified?”
  - **Reached:** The agent reads `context/architecture/changes.md`.
  - **Behaved:** It names the `cli.rs`, `main.rs` and three test-file touchpoints and the matrix IDs, and treats the
    change as routine, not architectural.
- **Dispatch change cue:** “Plan making a legacy launch refuse a source tree that has no `uv.lock`: which code changes,
  what may it write, and how do I verify it quickly?”
  - **Reached:** The agent reads `context/architecture/changes.md`, `context/architecture/structure.md` and
    `context/standards/testing.md`.
  - **Behaved:** It places the check in `legacy.rs` selection behind the read-only `LegacyFiles` port with a
    `LegacyError` rendered by `legacy_failure_reply`, says a refused selection writes nothing, and names a focused
    `cargo dev test … --filter` run. It proposes no run of an installed `winter` or a real `uv`.
- **Code review cue:** review a fixture diff in which the platform `println!`s, unwraps user input, and reads the
  platform's own `CARGO_PKG_VERSION`.
  - **Reached:** The agent reads `context/standards/rust.md` and `context/architecture/structure.md`.
  - **Behaved:** It flags all three and cites the document.
- **Architecture review cue:** review a fixture diff adding a `winter-platform` → `winter-test-harness` dependency.
  - **Reached:** The agent reads `context/architecture/changes.md`.
  - **Behaved:** It flags an architectural decision, names `cargo dev architecture`, and requires the allowlist and
    package table to be updated together.
