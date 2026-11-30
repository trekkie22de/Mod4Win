#!/bin/sh
set -eu

export DISPLAY="${DISPLAY:-:99}"
export WINEDEBUG="${WINEDEBUG:--all}"
export WINEDLLOVERRIDES="${WINEDLLOVERRIDES:-mscoree,mshtml,winemenubuilder.exe,winedbg.exe=d}"
export XDG_RUNTIME_DIR="/tmp/xdg-runtime"
mkdir -p "$XDG_RUNTIME_DIR"
chmod 0700 "$XDG_RUNTIME_DIR"

DISPLAY_NUM="${DISPLAY#:}"
rm -f "/tmp/.X${DISPLAY_NUM}-lock" "/tmp/.X11-unix/X${DISPLAY_NUM}" 2>/dev/null || true

# Starte Xvfb mit -noreset (kein X11-Server-Reset bei 0 Clients nach Template-Init!)
# plus leichtgewichtigem Auto-Respawn-Supervisor, falls Xvfb unter Dauerlast je abstürzt.
(
    while true; do
        rm -f "/tmp/.X${DISPLAY_NUM}-lock" "/tmp/.X11-unix/X${DISPLAY_NUM}" 2>/dev/null || true
        Xvfb "$DISPLAY" -screen 0 800x600x24 -maxclients 2048 -nolisten tcp -ac -noreset >/dev/null 2>&1 || true
        sleep 0.2
    done
) &
XVFB_SUP_PID=$!

cleanup() {
    kill "$XVFB_SUP_PID" 2>/dev/null || true
    pkill -f "Xvfb $DISPLAY" 2>/dev/null || true
}
trap cleanup EXIT INT TERM

# Warte kurz, bis der Xvfb-Socket bereitsteht
i=0
while [ ! -S "/tmp/.X11-unix/X${DISPLAY_NUM}" ] && [ "$i" -lt 50 ]; do
    sleep 0.05
    i=$((i + 1))
done

exec "$@"
