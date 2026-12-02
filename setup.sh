#!/bin/sh
# Linux: SteamOS / KDE (the main platform), or Ubuntu 24.04+ / Debian. Installs everything into this folder
# only: target/ (Dictate, built from core/ and app/), bin/ (llama.cpp) and models/. Safe to re-run. On
# Ubuntu/Debian it first installs the system pieces SteamOS already ships.
set -e
cd "$(dirname "$0")"

ubuntu_prereqs() {
    # GTK 4, PipeWire's pw-record/pw-play, and Vulkan for llama.cpp
    missing=""
    for p in libgtk-4-1 pipewire-bin libvulkan1 libgomp1; do
        dpkg -s "$p" >/dev/null 2>&1 || missing="$missing $p"
    done
    if [ -n "$missing" ]; then
        echo "Installing system packages (needs sudo):$missing"
        sudo apt-get update -q && sudo apt-get install -y $missing
    fi
    # The hotkey reads the keyboards and pasting uses a virtual keyboard (/dev/uinput). SteamOS allows both
    # for the logged-in user through Steam's udev rules; Ubuntu doesn't, so add an equivalent rule.
    readable=""
    for device in /dev/input/event*; do
        [ -r "$device" ] && readable=1
    done
    if [ -z "$readable" ] || [ ! -w /dev/uinput ]; then
        echo "Giving your login session access to keyboards and /dev/uinput (needs sudo)"
        sudo mkdir -p /etc/udev/rules.d
        sudo tee /etc/udev/rules.d/70-dictate.rules >/dev/null <<'EOR'
# Dictate: let the logged-in user read keyboards (global hotkey) and use /dev/uinput (pasting)
SUBSYSTEM=="input", KERNEL=="event*", ENV{ID_INPUT_KEYBOARD}=="1", TAG+="uaccess"
KERNEL=="uinput", SUBSYSTEM=="misc", TAG+="uaccess", OPTIONS+="static_node=uinput"
EOR
        sudo modprobe uinput || true
        sudo udevadm control --reload-rules
        sudo udevadm trigger --subsystem-match=input --subsystem-match=misc
        echo "If the hotkey doesn't work straight away, log out and back in."
    fi
}

ID="" ID_LIKE=""
[ -r /etc/os-release ] && . /etc/os-release
case " $ID $ID_LIKE " in
    *" ubuntu "* | *" debian "*) ubuntu_prereqs ;;
esac

python3 scripts/fetch.py
# Built with cargo if this machine can link C and has GTK 4's headers (it needs cmake too, for libopus);
# else in a container (SteamOS has no C compiler).
if command -v cargo >/dev/null && command -v cc >/dev/null && command -v cmake >/dev/null \
        && pkg-config --exists gtk4 2>/dev/null; then
    cargo build --release
elif command -v podman >/dev/null; then
    ./cargo.sh build --release
else
    echo "Dictate isn't built: install podman, or Rust (rustup.rs), a C compiler, cmake and libgtk-4-dev, and run ./setup.sh again." >&2
    exit 1
fi

cat > dictate.desktop <<EOD
[Desktop Entry]
Type=Application
Name=Dictate
Comment=Push-to-talk dictation
Categories=Utility;
Exec="$PWD/target/release/dictate"
Icon=$PWD/app/icon.png
StartupWMClass=dictate
EOD
# In the Start menu: a link, so deleting this folder leaves only a broken link, which menus skip
mkdir -p "$HOME/.local/share/applications"
ln -sf "$PWD/dictate.desktop" "$HOME/.local/share/applications/dictate.desktop"
echo "Done. Run: target/release/dictate (or Dictate, from the Start menu)"
