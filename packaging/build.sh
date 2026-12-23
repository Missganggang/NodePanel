#!/bin/sh
# Builds what a release consists of: release/nodepanel.tar.gz and release/install.sh, which
# fetches it. GitHub runs this for every version tag, see .github/workflows/build.yml.
#
# Works on Linux and Windows (Git Bash). Needs Rust, Node.js with pnpm, and cargo-zigbuild, which
# builds for both kinds of Linux servers from either of them:
#   pip install cargo-zigbuild
#   rustup target add x86_64-unknown-linux-musl aarch64-unknown-linux-musl
set -eu
cd "$(dirname "$0")/.."

version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
name=nodepanel-$version

for tool in pnpm cargo cargo-zigbuild; do
    command -v "$tool" >/dev/null || {
        echo "$tool is missing. The first lines of this script say how to get what it needs." >&2
        exit 1
    }
done

echo "==> Building the interface"
(cd web && pnpm install --frozen-lockfile && pnpm build)

# Both at once would compete for the same build folder, so cargo takes them together.
echo "==> Building the program for x86_64 and aarch64"
cargo zigbuild --release --target x86_64-unknown-linux-musl --target aarch64-unknown-linux-musl

echo "==> Packing"
mkdir -p "release/$name"
for arch in x86_64 aarch64; do
    cp "target/$arch-unknown-linux-musl/release/nodepanel" "release/$name/nodepanel-linux-$arch"
done
cp packaging/install.sh README.md "release/$name/"
cp packaging/install.sh release/
(cd "release/$name" && sha256sum nodepanel-linux-x86_64 nodepanel-linux-aarch64 install.sh | sed 's/ \*/  /' >SHA256SUMS)
# Without the version in its name, the address of the latest package never changes. Unpacked by
# root, the files belong to root and not to whoever has the builder's number on that server.
tar -C release --owner=0 --group=0 --numeric-owner -czf release/nodepanel.tar.gz "$name"
echo "==> Done: release/nodepanel.tar.gz, version $version"
