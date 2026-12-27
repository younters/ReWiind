#!/bin/sh
# Copies a built `rewiind` and adds menu entries for this user: the app with real Wii Remotes
# on, and a terminal window that pairs a Remote and then shows what it reports.
# usage: install-desktop.sh <rewiind binary> <app directory> [rewiind home options...]
set -eu
[ $# -ge 2 ] || { echo "usage: $0 <rewiind binary> <app directory> [home options...]" >&2; exit 2; }
here=$(cd "$(dirname "$0")" && pwd)
binary=$1
mkdir -p "$2"
app=$(cd "$2" && pwd)
shift 2
# Replaced in one step, so a running app keeps its own copy.
install -m 755 "$binary" "$app/rewiind.new"
mv "$app/rewiind.new" "$app/rewiind"
install -m 644 "$here/../../docs/brand/app-icon.svg" "$app/rewiind.svg"
install -m 755 "$here/pair-wii-remote.py" "$app/pair-wii-remote.py"

cat > "$app/pair-and-test.sh" <<EOF
#!/bin/sh
"$app/pair-wii-remote.py" && "$app/rewiind" remotes
printf 'Press Return to close.'
read -r _
EOF
chmod 755 "$app/pair-and-test.sh"

quoted=
for option in "$@"; do
    quoted="$quoted \"$option\""
done
menu=${XDG_DATA_HOME:-$HOME/.local/share}/applications
mkdir -p "$menu"
cat > "$menu/rewiind.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=ReWiind
Comment=Play your GameCube and Wii games
Exec="$app/rewiind" home --real-remotes$quoted
Icon=$app/rewiind.svg
Categories=Game;
Terminal=false
EOF
cat > "$menu/rewiind-wii-remote.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=ReWiind: Pair Wii Remote
Comment=Connect a Wii Remote and see what it reports
Exec="$app/pair-and-test.sh"
Icon=bluetooth
Categories=Game;
Terminal=true
EOF
echo "Installed in $app, with menu entries ReWiind and ReWiind: Pair Wii Remote."
