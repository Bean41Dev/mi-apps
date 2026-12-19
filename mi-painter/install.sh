#!/bin/sh
# Installs or updates mi-painter in ~/.local/bin from the newest GitHub release, and adds it
# to the app menu:
#   curl -fsSL https://raw.githubusercontent.com/Bean41Dev/mi-apps/main/mi-painter/install.sh | sh
set -eu

app=mi-painter
repo=Bean41Dev/mi-apps
asset=$app-x86_64-linux.tar.gz
bin_dir=$HOME/.local/bin
apps_dir=${XDG_DATA_HOME:-$HOME/.local/share}/applications

if [ "$(uname -sm)" != "Linux x86_64" ]; then
    echo "$app: only x86_64 Linux builds are published; build from source instead." >&2
    exit 1
fi

# The repo holds several apps, so releases/latest may be another app's: take the highest
# $app-v* tag instead. The API sorts by tag name (v0.9.0 before v0.10.0), so sort versions.
tag=$(curl -fsSL "https://api.github.com/repos/$repo/releases?per_page=100" |
    grep -o "\"tag_name\": *\"$app-v[^\"]*\"" | cut -d'"' -f4 | sort -V | tail -1)
if [ -z "$tag" ]; then
    echo "$app: no release found on github.com/$repo" >&2
    exit 1
fi
url=https://github.com/$repo/releases/download/$tag/$asset

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cd "$tmp"

echo "Downloading $url"
curl -fsSLO "$url"
curl -fsSLO "$url.sha256"
sha256sum -c --quiet "$asset.sha256"
tar -xzf "$asset" "$app"

mkdir -p "$bin_dir"
# Write next to the target, then rename: replacing a running binary in place fails.
install -m 755 "$app" "$bin_dir/.$app.new"
mv -f "$bin_dir/.$app.new" "$bin_dir/$app"
echo "Installed $bin_dir/$app ($tag)"

# Named after the app id the window sets, so the desktop matches the window to this entry.
# Absolute Exec: the desktop session's PATH may not include ~/.local/bin.
mkdir -p "$apps_dir"
cat >"$apps_dir/$app.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=mi-painter
GenericName=Paint Program
Comment=Draw and edit pictures
Exec="$bin_dir/$app" %F
Icon=applications-graphics
Terminal=false
Categories=Graphics;2DGraphics;RasterGraphics;
MimeType=image/png;image/jpeg;image/bmp;
Keywords=paint;draw;image;picture;editor;
StartupWMClass=mi-painter
EOF
echo "Added $apps_dir/$app.desktop"
# Some desktops only list the app under "Open with" once the MIME cache knows the entry.
if command -v update-desktop-database >/dev/null; then
    update-desktop-database "$apps_dir" || true
fi

case ":$PATH:" in
*":$bin_dir:"*) ;;
*) echo "Note: $bin_dir is not on your PATH; add it, or run $bin_dir/$app" ;;
esac
