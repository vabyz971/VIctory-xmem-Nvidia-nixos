#!/usr/bin/env bash
# One figure from the running game's log, for MangoHud's `exec` (run.sh
# MANGOHUD=1): `pipelines` (host pipelines still being made) or `dropped`
# (draws left out per frame). Reads only the log's tail.
log=$(dirname "$(readlink -f "$0")")/../local/run/last.log
case "$1" in
  pipelines) pattern='[0-9]+ being made' ;;
  dropped) pattern='dropped=[0-9.]+' ;;
  *) echo "?"; exit 0 ;;
esac
value=$(tail -c 1000000 "$log" 2>/dev/null | sed "s/\x1b\[[0-9;]*m//g" | grep -aoE "$pattern" | tail -n 1 | grep -oE "[0-9.]+" | head -n 1)
echo "${value:--}"
