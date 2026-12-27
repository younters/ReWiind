#!/bin/sh
# Copies a built `alchemii` and adds menu entries for this user: the app with real Wii Remotes
# on, and a terminal window that pairs a Remote and then shows what it reports.
# usage: install-desktop.sh <alchemii binary> <app directory> [alchemii home options...]
set -eu
[ $# -ge 2 ] || { echo "usage: $0 <alchemii binary> <app directory> [home options...]" >&2; exit 2; }
here=$(cd "$(dirname "$0")" && pwd)
binary=$1
mkdir -p "$2"
app=$(cd "$2" && pwd)
shift 2
# Replaced in one step, so a running app keeps its own copy.
install -m 755 "$binary" "$app/alchemii.new"
mv "$app/alchemii.new" "$app/alchemii"
install -m 755 "$here/pair-wii-remote.py" "$app/pair-wii-remote.py"

cat > "$app/pair-and-test.sh" <<EOF
#!/bin/sh
"$app/pair-wii-remote.py" && "$app/alchemii" remotes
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
cat > "$menu/alchemii.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Alchemii
Comment=Play your GameCube and Wii games
Exec="$app/alchemii" home --real-remotes$quoted
Icon=input-gaming
Categories=Game;
Terminal=false
EOF
cat > "$menu/alchemii-wii-remote.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Alchemii: Pair Wii Remote
Comment=Connect a Wii Remote and see what it reports
Exec="$app/pair-and-test.sh"
Icon=bluetooth
Categories=Game;
Terminal=true
EOF
echo "Installed in $app, with menu entries Alchemii and Alchemii: Pair Wii Remote."
