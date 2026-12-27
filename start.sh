#!/usr/bin/env bash
# Northforge — lanzador de la GUI sin necesidad de abrir una terminal.
# Uso: doble clic en Dolphin (Ejecutar) o ./start.sh
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
LOG="${XDG_CACHE_HOME:-$HOME/.cache}/northforge/northforge.log"
mkdir -p "$(dirname "$LOG")"

BIN="$HERE/target/release/northforge"
[ -x "$BIN" ] || BIN="$HERE/target/debug/northforge"
if [ ! -x "$BIN" ]; then
    echo "No se encontró el binario. Compila primero con:" >&2
    echo "  cargo build --release" >&2
    exit 1
fi

# Si ya hay una instancia corriendo, no duplicar.
if pgrep -f "$BIN gui" >/dev/null 2>&1; then
    echo "Northforge ya está en ejecución."
    exit 0
fi

setsid nohup "$BIN" gui >>"$LOG" 2>&1 < /dev/null &
echo "Northforge iniciado. (log: $LOG)"
