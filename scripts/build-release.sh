#!/usr/bin/env bash
# Builds Crimson for every supported system and packages each binary with the README, the user
# documentation (docs/) and the licence.
#
#   scripts/build-release.sh            all targets the machine can build
#   scripts/build-release.sh <target>…  only these
#
# Output: dist/<version>/crimson-<version>-<target>.tar.gz (.zip for Windows) and a SHA256SUMS file.
#
# On macOS this builds all five targets. It needs, once:
#   brew install zig llvm
#   cargo install --locked cargo-zigbuild cargo-xwin
#   rustup target add aarch64-apple-darwin x86_64-apple-darwin \
#     x86_64-unknown-linux-musl aarch64-unknown-linux-musl x86_64-pc-windows-msvc
# The first Windows build downloads Microsoft's Windows SDK and C runtime libraries (cargo-xwin),
# which accepts Microsoft's licence for them.
# On Linux it builds the two Linux targets (and Windows, with cargo-xwin and LLVM installed).
set -euo pipefail

cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
out="dist/$version"

all_targets() {
  case "$(uname -s)" in
    Darwin) echo aarch64-apple-darwin x86_64-apple-darwin x86_64-unknown-linux-musl aarch64-unknown-linux-musl x86_64-pc-windows-msvc ;;
    Linux) echo x86_64-unknown-linux-musl aarch64-unknown-linux-musl x86_64-pc-windows-msvc ;;
    *) echo "build on macOS or Linux (on Windows: cargo build --release)" >&2; exit 1 ;;
  esac
}

need() {
  command -v "$1" > /dev/null || { echo "missing: $1 ($2)" >&2; exit 1; }
}

targets=("$@")
[ ${#targets[@]} -eq 0 ] && read -ra targets <<< "$(all_targets)"

if command -v brew > /dev/null && [ -d "$(brew --prefix llvm 2>/dev/null)/bin" ]; then
  PATH="$(brew --prefix llvm)/bin:$PATH"
fi

# Keep the builder's home folder and checkout out of the binaries (Rust embeds source paths for
# panic messages): the last matching prefix wins, so the checkout comes after the home folder.
export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$HOME=~ --remap-path-prefix=$PWD=crimson"

if tar --version 2> /dev/null | grep -q "GNU tar"; then
  tar_flags=(--owner=0 --group=0 --numeric-owner)
else
  tar_flags=(--no-mac-metadata --no-xattrs --uid 0 --gid 0 --uname root --gname root)
fi

mkdir -p "$out"
for t in "${targets[@]}"; do
  echo "== $t"
  rustup target list --installed | grep -qx "$t" || { echo "missing Rust target: rustup target add $t" >&2; exit 1; }
  case "$t" in
    *-apple-darwin)
      [ "$(uname -s)" = Darwin ] || { echo "macOS targets build on macOS only" >&2; exit 1; }
      cargo build --release --locked --target "$t" ;;
    *-linux-musl)
      if [ "$(uname -s)" = Linux ] && [ "$(uname -m)" = "${t%%-*}" ] && command -v musl-gcc > /dev/null; then
        cargo build --release --locked --target "$t"
      else
        need zig "brew install zig"; need cargo-zigbuild "cargo install --locked cargo-zigbuild"
        cargo zigbuild --release --locked --target "$t"
      fi ;;
    *-windows-msvc)
      need cargo-xwin "cargo install --locked cargo-xwin"; need clang-cl "brew install llvm"
      # The TLS library's C code embeds its file names; its build maps them for other compilers, not
      # for clang-cl, so the mapping is added to the flags cargo-xwin gives the C compiler (its
      # setting replaces them).
      xwin_cflags=$(cargo xwin env --target "$t" 2>/dev/null | sed -n "s/^export CFLAGS_${t//-/_}='\(.*\)';$/\1/p")
      [ -n "$xwin_cflags" ] || { echo "could not read cargo-xwin's C flags" >&2; exit 1; }
      AWS_LC_SYS_CFLAGS="$xwin_cflags /clang:-ffile-prefix-map=$HOME=~" \
        cargo xwin build --release --locked --target "$t" ;;
    *) echo "unknown target $t" >&2; exit 1 ;;
  esac

  for b in target/"$t"/release/crimson target/"$t"/release/crimson.exe; do
    if [ -f "$b" ] && grep -qaF "$HOME" "$b"; then
      echo "$b contains $HOME: the path remapping did not apply" >&2; exit 1
    fi
  done

  name="crimson-$version-$t"
  stage=$(mktemp -d)
  mkdir "$stage/$name"
  cp -R README.md LICENSE docs "$stage/$name/"
  if [[ "$t" == *windows* ]]; then
    cp "target/$t/release/crimson.exe" "$stage/$name/"
    rm -f "$out/$name.zip"
    (cd "$stage" && zip -qrX "$OLDPWD/$out/$name.zip" "$name")
  else
    cp "target/$t/release/crimson" "$stage/$name/"
    # Without macOS file attributes (GNU tar warns about them) or the local user name.
    COPYFILE_DISABLE=1 tar "${tar_flags[@]}" -C "$stage" -czf "$out/$name.tar.gz" "$name"
  fi
  rm -rf "$stage"
done

(cd "$out" && { command -v sha256sum > /dev/null && sha256sum crimson-* || shasum -a 256 crimson-*; } | grep -v SHA256SUMS > SHA256SUMS)
echo
echo "built in $out:"
ls -l "$out"
