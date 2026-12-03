#!/usr/bin/env bash
# One of VIctory's figures for MangoHud's `exec` (run.sh MANGOHUD=1), short
# enough for a cell of its table: draws, dropped, wait, prep, copy,
# transfers, due, waiting, pipelines, cardused, cardbudget, xmemv, xmemr.
# The log's tail is read at most once a second, in the background, into
# local/hud-status.txt; a call only reads that file back, so the overlay
# never waits on the log.
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
log=$root/local/run/last.log
cache=$root/local/hud-status.txt

printf -v now '%(%s)T' -1
made=0
if [ -f "$cache" ]; then
  read -r made < "$cache"
fi
if (( now - made >= 1 )) && mkdir "$cache.lock" 2>/dev/null; then
  (
    tail -c 2000000 "$log" 2>/dev/null | sed 's/\x1b\[[0-9;]*m//g' | awk -v now="$now" '
      /stats: frame / {
        for (i = 1; i <= NF; i++) { split($i, kv, "="); f[kv[1]] = kv[2] }
      }
      /the queue: / {
        if (match($0, /[0-9]+ of them due/)) { split(substr($0, RSTART, RLENGTH), a, " "); due = a[1] }
        if (match($0, /[0-9]+ waiting for their memory/)) { split(substr($0, RSTART, RLENGTH), a, " "); wait = a[1] }
      }
      /[0-9]+ being made/ {
        if (match($0, /[0-9]+ being made/)) { split(substr($0, RSTART, RLENGTH), a, " "); made = a[1] }
      }
      /um-layer: memory at/ {
        if (match($0, /heap 0 \(card\): [0-9]+ of [0-9]+/)) { split(substr($0, RSTART, RLENGTH), a, " "); cu = a[4]; cb = a[6] }
        n = split($0, parts, "in RAM:")
        if (match(parts[1], /title pools [0-9]+/)) { split(substr(parts[1], RSTART, RLENGTH), a, " "); pv = a[3] }
        if (n > 1 && match(parts[2], /title pools [0-9]+/)) { split(substr(parts[2], RSTART, RLENGTH), a, " "); pr = a[3] }
      }
      END {
        print now
        printf "draws %d/f\n", f["draws"]
        printf "dropped %d drop\n", f["dropped"]
        printf "wait %.1f ms\n", f["gpu_wait_ms"]
        printf "prep %.1f ms\n", f["preparing_ms"]
        printf "copy %.1f ms\n", f["copy_ms"]
        printf "transfers %.1f MB/f\n", f["copy_mb"] + f["texture_mb"]
        printf "due %d due\n", due
        printf "waiting %d wait\n", wait
        printf "pipelines %s\n", (made == "" ? "-" : made)
        printf "cardused %.1f GB\n", cu / 1024
        printf "cardbudget %.1f GB\n", cb / 1024
        printf "xmemv V %.1f GB\n", pv / 1024
        printf "xmemr R %.1f GB\n", pr / 1024
      }' > "$cache.new" && mv "$cache.new" "$cache"
    rmdir "$cache.lock"
  ) &
fi

# The figure asked for, as last made.
if [ -f "$cache" ]; then
  while read -r key rest; do
    if [ "$key" = "$1" ]; then
      printf '%s\n' "$rest"
      exit 0
    fi
  done < "$cache"
fi
echo -
