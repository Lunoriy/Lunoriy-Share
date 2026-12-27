#!/bin/sh
# Installs Lunoriy Share for the current user, no root needed. --build compiles the core here, --remove takes everything but your files, key and settings away.
set -eu
cd "$(dirname "$0")"
version=0.1.0
id=io.github.lunoriy.Share
data="${XDG_DATA_HOME:-$HOME/.local/share}"; app="$data/lunoriy-share/app"; bin="$HOME/.local/bin/lunoriy-share"; desktop="$data/applications/$id.desktop"; icon="$data/icons/hicolor/scalable/apps/$id.svg"
glass="$data/icons/GlasIcons/scalable/apps/$id.svg"; unit="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user/lunoriy-share.service"
if [ "${1:-}" = "--remove" ]; then
  systemctl --user disable --now lunoriy-share 2>/dev/null || true
  rm -rf "${app:?}"; rm -f "$bin" "$desktop" "$icon" "$glass" "$unit"; systemctl --user daemon-reload
  echo "Removed. Your shared folder is untouched, key and settings are still in $data/lunoriy-share"; exit 0
fi
python3 -c 'import gi; gi.require_version("Adw","1"); from gi.repository import Adw; assert hasattr(Adw, "AlertDialog")' 2>/dev/null || {
  echo "Missing: GTK 4 for Python and libadwaita 1.5 or newer. Install them and start again:"
  echo "  Arch:           sudo pacman -S python-gobject libadwaita libnotify"
  echo "  Ubuntu/Debian:  sudo apt install python3-gi gir1.2-adw-1 libnotify-bin"
  echo "  Fedora:         sudo dnf install python3-gobject libadwaita libnotify"; exit 1; }
mkdir -p "$app" "$(dirname "$bin")" "$(dirname "$desktop")" "$(dirname "$icon")" "$(dirname "$unit")"
new="$app/core.new"; trap 'rm -f "$new"' EXIT
if [ "${1:-}" != "--build" ] && [ "$(uname -m)" = x86_64 ]; then
  echo "Downloading the core …"
  curl -fL --progress-bar -o "$new" "https://github.com/Lunoriy/Lunoriy-Share/releases/download/v$version/lunoriy-share-core-x86_64"
  echo "$(cat core.sha256)  $new" | sha256sum -c --quiet - || { echo "The download is damaged, nothing was installed."; exit 1; }
else
  command -v cargo >/dev/null || { echo "Rust is needed to build the core: https://rustup.rs"; exit 1; }
  (cd core && CARGO_TARGET_DIR=target cargo build --release --locked)
  cp core/target/release/lunoriy-share-core "$new"
fi
chmod +x "$new"; mv "$new" "$app/core"
rm -rf "${app:?}/lunoriyshare"; cp -r lunoriyshare "$app/"; rm -rf "$app/lunoriyshare/__pycache__"
cp lunoriyshare/icon.svg "$icon"; if [ -d "$(dirname "$glass")" ]; then cp lunoriyshare/icon.svg "$glass"; fi
cat > "$bin" <<END
#!/bin/sh
# without anything: the window, otherwise a command such as: invite, join <code>, status
if [ \$# -gt 0 ]; then exec "$app/core" "\$@"; fi
PYTHONPATH="$app" exec python3 -P -m lunoriyshare
END
chmod +x "$bin"
cat > "$desktop" <<END
[Desktop Entry]
Type=Application
Name=Lunoriy Share
GenericName=Shared folder
Comment=One folder on two computers, in any network
Exec=$bin
Icon=$id
Categories=Network;FileTransfer;
Keywords=Share;Folder;Sync;Send;Files;
StartupNotify=true
END
cat > "$unit" <<END
[Unit]
Description=Lunoriy Share, keeps the shared folder the same

[Service]
ExecStart="$app/core" daemon
Restart=on-failure
RestartSec=3

[Install]
WantedBy=default.target
END
systemctl --user daemon-reload; systemctl --user enable -q lunoriy-share; systemctl --user restart lunoriy-share
update-desktop-database "$data/applications" 2>/dev/null || true
for t in hicolor GlasIcons; do gtk-update-icon-cache -qtf "$data/icons/$t" 2>/dev/null || true; done
echo "Done. Start Lunoriy Share from the app menu or with: $bin"
