# Installing Crimson

Crimson is one file with nothing else to install. You also need a [Saarlet](../README.md#saarlet)
node serving a chat model that can call tools, on this machine or one you can reach.

## From a release archive

Each release has an archive per system and a `SHA256SUMS` file:

| System | Archive |
|---|---|
| macOS, Apple silicon | `crimson-<version>-aarch64-apple-darwin.tar.gz` |
| macOS, Intel | `crimson-<version>-x86_64-apple-darwin.tar.gz` |
| Linux, x86-64 (static, any distribution) | `crimson-<version>-x86_64-unknown-linux-musl.tar.gz` |
| Linux, ARM64 (static, any distribution) | `crimson-<version>-aarch64-unknown-linux-musl.tar.gz` |
| Windows, x86-64 | `crimson-<version>-x86_64-pc-windows-msvc.zip` |

1. Check the download against `SHA256SUMS`:
   - macOS: `shasum -a 256 -c SHA256SUMS --ignore-missing`
   - Linux: `sha256sum -c SHA256SUMS --ignore-missing`
   - Windows (PowerShell): `Get-FileHash crimson-<version>-x86_64-pc-windows-msvc.zip` and compare
     with the line in `SHA256SUMS`.
2. Unpack it. It holds `crimson` (`crimson.exe` on Windows), this documentation and the licence.
3. Put the binary on your `PATH`:
   - macOS and Linux: `install -m 755 crimson ~/.local/bin/` (or `/usr/local/bin/` with `sudo`),
     and make sure that folder is on your `PATH`.
   - Windows: copy `crimson.exe` to a folder such as `%LOCALAPPDATA%\Programs\crimson\` and add it
     to your user `Path` (Settings → System → About → Advanced system settings → Environment
     Variables).
4. The binaries are not signed yet. On macOS, the first start is blocked: allow it once in System
   Settings → Privacy & Security, or run `xattr -d com.apple.quarantine crimson`. On Windows,
   SmartScreen may warn: choose "More info → Run anyway".
5. Check it: `crimson --version`, then `crimson models` to see the models your node serves.

## From source

With Rust 1.90 or later and a C compiler (for the code parsers memory uses):

```sh
git clone https://github.com/manishpatelUK/saarlet-crimson
cd saarlet-crimson
cargo build --release
# the binary is target/release/crimson
```

`scripts/build-release.sh` builds the archives for every system from a Mac (or the Linux and
Windows ones from Linux); its header lists the tools it needs.

## Updating

Replace the binary with the new one, the same way. Crimson's files in `~/.crimson/` (settings,
sessions, memory) are kept. A release that changes the format of any of them says so in its notes,
with how to carry them over; until then, a Crimson that finds memory in a format it does not know
turns memory off and names the folder, rather than changing it.

## Uninstalling

Delete the binary. To remove everything Crimson kept, also delete `~/.crimson/` (settings, sessions,
memory, the web cache) and the `.crimson/` folder in each project you used it in (the project's id
and permissions). An API key stored with `crimson key <name>` is in the keychain under the service
`crimson`: remove it with Keychain Access on macOS, or `secret-tool clear service crimson account
<name>` on Linux.
