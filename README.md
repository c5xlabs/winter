# ❄️ Winter

Winter is a platform of agentic development tools, built to scale software development horizontally: more agents, each
working in parallel on its own piece of the work.

📚 **Documentation:** <https://paul-gross.github.io/winter-docs/>

## 🌲 Winter Ecosystem

- **[Winter Workspace](https://github.com/c5xlabs/winter-workspace)**: an agentic workspace where agents create and
  manage their own environments. It gives people rich, live information about every environment, and gives agents
  efficient tooling to set environments up, keep them in sync, and orchestrate their services. Run it as `winter
  workspace`.
- **[Winter Fleet](https://github.com/c5xlabs/winter-fleet)**: orchestration for distributed runners working off a
  central, deterministic hub. Work flows in from a backlog, the runners' agents build and review it in workspace
  environments, and the hub lands it as merged code or pull requests, calling a person in only when an agent is blocked.
  Run it as `winter hub` and `winter runner`.

## 🚀 Installation

On Linux, x86_64:

```sh
mkdir -p ~/.local/bin
curl -fsSL https://github.com/c5xlabs/winter/releases/latest/download/winter-x86_64-unknown-linux-musl.tar.xz |
	tar -xJ -C ~/.local/bin --strip-components=1 winter-x86_64-unknown-linux-musl/winter
winter --version
```

On another system, use its target in both places: `aarch64-unknown-linux-musl` for Linux on ARM64,
`aarch64-apple-darwin` for Apple silicon, `x86_64-apple-darwin` for an Intel Mac. Add `~/.local/bin` to your `PATH` if
it is not already there.

## ⚙️ Configuration

`winter` runs the version of each tool that you select, and `winter install` fetches it:

```toml
# ~/.config/winter/config.toml
[versions]
workspace = "0.1.0"
```

A workspace pins its own version in `.winter/config.toml`, and a `.winterrc` with the same table selects versions for a
directory tree. `winter install <role>` installs the selected version, or the latest stable release when the role has
none, and `winter install <role> latest` installs the latest stable release without changing a selection. `winter
--help` lists the tools and the launcher's commands, and `winter context` prints its guides.

| Variable                  | Effect                                                                                              |
| ------------------------- | --------------------------------------------------------------------------------------------------- |
| `XDG_CONFIG_HOME`         | Holds your default selection in `winter/config.toml`; `~/.config` when unset                        |
| `XDG_CACHE_HOME`          | Holds releases in `winter/versions` and normally defaults locks in `winter/`; `~/.cache` when unset |
| `GITHUB_TOKEN`            | Authenticates release lookups, raising GitHub's rate limit                                          |
| `HTTPS_PROXY`, `NO_PROXY` | The proxy for release downloads, and the hosts that bypass it                                       |

The defaults lock coordinates edits between launchers on one host that use the same view of the configuration directory.
Network-shared directories and overlapping mount views are not covered.

## 💭 Why the name, Winter?

Winter was built in the early winter of 2026, and the name stuck as the theme for everything around it.

It also works as a thematic alias. Ask an agent about a workspace or a repository and it reaches for what it already
knows about git. "Winter" means nothing in software development, so an agent cannot guess what a **winter** workspace
is: the word sends it to this platform's context to find out before it acts. The theme carries into the concepts around
it, which borrow their meaning from the season: a fleet's agents arrive as a blizzard, a methodical build moves like a
glacier, a batch of small changes comes down as a flurry.

## Contributing

Winter is built by the [Winter Fleet](https://github.com/c5xlabs/winter-fleet), whose agents write and land its changes.
Ideas and suggestions are very welcome. [CONTRIBUTING.md](./CONTRIBUTING.md) says how a change lands here.

## License

Source-available under the Functional Source License 1.1 (FSL-1.1-ALv2). Each version converts to Apache License 2.0 two
years after it is made available. See [LICENSE](./LICENSE).

Bundled crates' licenses are in [THIRD-PARTY-NOTICES.md](./THIRD-PARTY-NOTICES.md).
