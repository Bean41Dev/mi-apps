#!/usr/bin/env bash
# Builds a portable release binary of one app in Docker and publishes it as a GitHub
# release: ./release.sh <app>. See docs/release.md.
set -euo pipefail
cd "$(dirname "$0")"

app=${1:-}
if [[ -z $app || ! -f $app/Cargo.toml || $app == mi-kit ]]; then
    echo "Usage: ./release.sh <app>   (e.g. mi-tasker)" >&2
    exit 1
fi
version=$(sed -n 's/^version = "\(.*\)"/\1/p' "$app/Cargo.toml" | head -1)
tag=$app-v$version
asset=$app-x86_64-linux.tar.gz # install.sh downloads this name
dist=target/dist/$app

if ! command -v cargo-about >/dev/null; then
    echo "cargo-about is missing: cargo install cargo-about --locked --features cli" >&2
    exit 1
fi
if [[ -n $(git status --porcelain) ]]; then
    echo "Working tree is not clean; commit first." >&2
    exit 1
fi
if git rev-parse -q --verify "refs/tags/$tag" >/dev/null; then
    echo "Tag $tag already exists; bump the version in $app/Cargo.toml." >&2
    exit 1
fi
# The release notes: the `## <version> (<date>)` section of the app's changelog, without the
# blank lines around it.
notes=$(awk -v head="## $version " 'index($0, head) == 1 { on = 1; next } on && /^## / { exit } on' \
    "$app/docs/CHANGELOG.md" | sed '/./,$!d')
if [[ -z $notes ]]; then
    echo "$app/docs/CHANGELOG.md has no '## $version (<date>)' section with notes; see docs/release.md." >&2
    exit 1
fi

# Debian 12 has glibc 2.36: a binary built against the host's newer glibc won't start on
# older distros.
docker run --rm --user "$(id -u):$(id -g)" -v "$PWD:/src" -w /src \
    -e CARGO_HOME=/src/target/docker/cargo -e CARGO_TARGET_DIR=/src/target/docker \
    rust:1-bookworm cargo build --release --locked -p "$app"

rm -rf "$dist"
mkdir -p "$dist"
cp "target/docker/release/$app" LICENSE-MIT LICENSE-APACHE "$app/README.md" "$dist/"
# The licences of everything bundled into the binary (about.toml, about.hbs).
cargo about generate --manifest-path "$app/Cargo.toml" about.hbs -o "$dist/THIRD-PARTY.md"
tar -czf "$dist/$asset" -C "$dist" "$app" LICENSE-MIT LICENSE-APACHE README.md THIRD-PARTY.md
(cd "$dist" && sha256sum "$asset" >"$asset.sha256")
echo "Built $dist/$asset (needs glibc $(objdump -T "$dist/$app" | grep -o 'GLIBC_[0-9.]*' | sort -uV | tail -1 | cut -d_ -f2))"

read -rp "Tag $tag, push it and publish the release? [y/N] " answer
[[ $answer == [yY] ]] || exit 0
git tag -a "$tag" -m "$app $version"
git push origin "$tag"
gh release create "$tag" "$dist/$asset" "$dist/$asset.sha256" --title "$app $version" \
    --notes "$notes"
