# winter

Winter platform CLI launcher.

This checkout runs through `scripts/winter-cli` (use its absolute path) and `cargo dev`, never through an installed
`winter`, which is the separate workspace tool.

- Set up and develop: [context/tooling/development.md](context/tooling/development.md)
- Checks and manual exercises: [context/verification/matrix.md](context/verification/matrix.md)
- Architecture and contribution guidance: [context/index.md](context/index.md)

## Install

Download the archive for your target from the [latest release](https://github.com/c5xlabs/winter/releases/latest):

| System               | Archive                                    |
| -------------------- | ------------------------------------------ |
| Linux, x86_64        | `winter-x86_64-unknown-linux-musl.tar.xz`  |
| Linux, ARM64         | `winter-aarch64-unknown-linux-musl.tar.xz` |
| macOS, Intel         | `winter-x86_64-apple-darwin.tar.xz`        |
| macOS, Apple silicon | `winter-aarch64-apple-darwin.tar.xz`       |

Check the archive against its checksum and its build attestation, from the directory holding the download:

```sh
sha256sum --check winter- <target >.tar.xz.sha256
gh attestation verify winter- --repo c5xlabs/winter <target >.tar.xz
```

On macOS, where `sha256sum` may be absent, use `shasum -a 256 --check` instead.

Unpack it and put `winter` on your `PATH`:

```sh
tar -xf winter- <target >.tar.xz
```

An archive downloaded in a browser on macOS is quarantined and will not run until you clear the flag:

```sh
xattr -d com.apple.quarantine winter- <target >.tar.xz
```

Run it before unpacking. Downloads through `gh release download` or `curl` carry no flag.

Maintainers publishing a release: [context/tooling/releasing.md](context/tooling/releasing.md).

## License

Licensed under FSL-1.1-ALv2; see [LICENSE](LICENSE). Bundled crates' licenses are in
[THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md).
