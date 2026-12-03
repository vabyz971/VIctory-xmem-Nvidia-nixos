#!/usr/bin/env bash
# A fixed short playthrough of the prologue, for measuring runs against each
# other: the same input at the same moments every time. Starts the game
# (run.sh play, the account picker passed), waits for the world to run, then
# presses keys in its window (tools/press.py, X11: the window gets the
# keyboard for a moment each time) and takes screenshots. Every step is logged
# with the time; the frame and memory lines are in the play log.
#
#   tools/route.sh [VAR=value...]      (settings as for run.sh play)
#
# ROUTE=street: from a save outside, walking off along the road into new
# ground, 10 steps of 6 s, a shot after each (fps, streaming, pipelines).
# ROUTE=wall: the same save, walking into the shop window ahead and standing
# there (WALK_STEPS, 10): a fixed view of a painted wall for texture tests.
# QUICK=1 with either: 30 s to settle and 3 steps (~3.5 min).
# ROUTE=open: from a save in the open world instead (VICTORY_DATA_DIR=<a
# data folder holding it>): four minutes standing, no keys (OPEN_MINUTES=n
# for longer). With
# SAVES_FROM=<a fixed copy of the save folder> SAVES_TO=<that folder in the
# data folder>, every run starts from the same save.
# OUT=<folder> keeps the screenshots and the step log (default
# local/route/<time>). The game is closed through its window at the end
# (so the driver keeps its caches), and killed if it does not go.
set -u
root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
out=${OUT:-$root/local/route/$(date +%Y%m%d-%H%M%S)}
mkdir -p "$out"
# One run at a time (two games at once hung the machine in NVIDIA's driver).
exec 9>"$root/local/route.lock"
if ! flock -n 9; then echo "another tools/route.sh is running" >&2; exit 1; fi
steps=$out/steps.txt
say() { echo "$(date -u +%H:%M:%S) $*" | tee -a "$steps"; }

game() { ps -eo args | grep -q '[r]elease/victory.exe run\|[d]iag/victory.exe run'; }
window() { wmctrl -l | awk '($4=="VIctory" && NF==4) || / \| VIctory [0-9.]+ fps/ {print $1; exit}'; }
stats() {
  sed 's/\x1b\[[0-9;]*m//g' "$log" | grep -E "stats: frame|[0-9.]+ fps, [0-9.]+ ms/frame" | tail -1 |
    sed -E 's/.* ([0-9.]+) fps, ([0-9.]+) ms\/frame.*GPU wait.*, ([0-9]+) draws\/frame.*/fps=\1 frame_ms=\2 draws=\3 gpu_wait_ms=0/'
}
shot() {
  local id x y w h sw sh prev
  id=$(window); [ -z "$id" ] && return
  eval "$(xwininfo -id "$id" | awk '/Absolute upper-left X/{print "x="$4} /Absolute upper-left Y/{print "y="$4} /Width/{print "w="$2} /Height/{print "h="$2}')"
  read -r sw sh <<<"$(xdpyinfo | awk '/dimensions/{split($2,a,"x"); print a[1], a[2]}')"
  (( x + w > sw )) && w=$((sw - x)); (( y + h > sh )) && h=$((sh - y))
  prev=$(xprop -root _NET_ACTIVE_WINDOW | awk '{print $NF}')
  wmctrl -i -a "$id"; sleep 0.4
  ffmpeg -loglevel error -y -f x11grab -video_size "${w}x${h}" -i ":0.0+$x,$y" -frames:v 1 -vf scale=1280:-1 "$out/$1.png"
  [ -n "$prev" ] && [ "$prev" != 0x0 ] && wmctrl -i -a "$prev"
  say "shot $1: $(stats | grep -oE 'fps=[0-9.]+|gpu_wait_ms=[0-9.]+' | tr '\n' ' ')$(memory)"
}
# the card's memory in use (nvidia-smi) and the game's resident memory
memory() {
  local vram rss pid
  vram=$(nvidia-smi --query-gpu=memory.used --format=csv,noheader,nounits 2>/dev/null | head -1)
  pid=$(ps -eo pid,rss,comm --sort=-rss | awk '$3=="main"{print $1; exit}')
  rss=$(awk '/^VmRSS/{print int($2/1024)}' "/proc/$pid/status" 2>/dev/null)
  echo " vram_mb=$vram rss_mb=$rss"
}
press() { say "keys $*"; python3 "$root/tools/press.py" ${PLAY_CMD:+--contains} "$@" || say "keys not pressed"; }
wait_for() { # seconds, then the condition
  local until=$(( $(date +%s) + $1 )); shift
  while ! "$@"; do (( $(date +%s) > until )) && return 1; game || return 1; sleep 3; done
}
in_world() { stats | grep -qE 'draws=[3-9][0-9]{3}'; }
smooth() { stats | grep -qE 'fps=(1[0-9]|[2-9][0-9])\.'; }
# The title shows an overlay (input context menu=true) for about a minute as
# the world comes up; a key pressed then does not reach the world.
menu_closed() {
  local last
  last=$(sed 's/\x1b\[[0-9;]*m//g' "$log" | grep 'input context changed' | tail -1)
  echo "$last" | grep -q 'menu=false' || return 1
  (( $(date +%s) - $(date -d "$(echo "$last" | cut -c1-19)Z" +%s) >= 10 ))
}
pause() { local until=$(( $(date +%s) + $1 )); while (( $(date +%s) < until )) && game; do sleep 3; done; }

# Memory the last run held comes back within a minute or two; run.sh gives
# the game what is available less 8 GB, so a start with less is a smaller game.
waited=0
until [ "$(awk '/MemAvailable/{print int($2/1024)}' /proc/meminfo)" -gt 25000 ] || (( waited >= 180 )); do sleep 5; waited=$((waited + 5)); done
# A run killed before it (out of memory) has left NVIDIA's driver with the
# card's memory and its processor window in use, and the next start then hung
# the whole machine in the driver (BAR1 "out of memory", "Failed to map VA
# range"): no start with more than 2 GB of the card in use.
used=$(nvidia-smi --query-gpu=memory.used --format=csv,noheader,nounits 2>/dev/null | head -1)
if [ -n "$used" ] && [ "$used" -gt 2048 ]; then
  say "not started: $used MB of the card in use before the start (a run before this one did not let go of it; restart the machine)"
  exit 1
fi
# SAVES_FROM and SAVES_TO: the saves folder put back from a fixed copy before
# the start. The title saves as it plays (the time of day moves on with
# every run), and a route from a save must start from the same one.
if [ -n "${SAVES_FROM:-}" ] && [ -n "${SAVES_TO:-}" ]; then
  rsync -a --delete "$SAVES_FROM/" "$SAVES_TO/" || { say "not started: saves not put back"; exit 1; }
  say "saves put back from $SAVES_FROM"
fi
# PLAY_CMD and LOG_DIR: another launcher, for comparison runs (its log the
# newest file in LOG_DIR); the account picker's key is pressed here then.
if [ -n "${PLAY_CMD:-}" ]; then
  before=$(ls -t "$LOG_DIR"/play-*.log 2>/dev/null | head -1)
  (nohup "$PLAY_CMD" play "$@" >/dev/null 2>&1 9>&- &)
  for _ in $(seq 60); do
    log=$(ls -t "$LOG_DIR"/play-*.log 2>/dev/null | head -1)
    [ -n "$log" ] && [ "$log" != "$before" ] && game && break
    sleep 2
  done
  (for _ in $(seq 30); do sleep 10; in_world && break; python3 "$root/tools/press.py" --contains Return >/dev/null 2>&1; done 9>&- &)
else
  before=$(ls -t "$HOME/.local/share/victory-xmem/run"/play-*.log 2>/dev/null | head -1)
  (AUTO_ENTER=1 nohup "$root/run.sh" play "$@" >/dev/null 2>&1 9>&- &)
  sleep 8
  log=$(ls -t "$HOME/.local/share/victory-xmem/run"/play-*.log | head -1)
  # run.sh refuses a second game (its guard matches any command line naming
  # the game's run mode, a shell's included): no new log, no run.
  if [ "$log" = "$before" ]; then say "not started: run.sh made no new log"; exit 1; fi
fi
say "log $log; settings: $*; available at start $(awk '/MemAvailable/{print int($2/1024)}' /proc/meminfo) MB"

wait_for 5400 in_world || { say "no world"; exit 1; }
say "world"
if [ "${ROUTE:-prologue}" = street ]; then
  # From the saved spot outside: the object in hand put down (X: the right
  # stick works the object while it is held), two seconds back off the porch,
  # then the same steps every run, 6 s each: left along the road, ahead, right,
  # each into ground not seen yet (garden, road, lawn, a fenced yard); a shot
  # after each. QUICK=1: the first three steps.
  if [ "${QUICK:-0}" = 1 ]; then pause 30; else pause 60; fi
  shot 00-street
  python3 "$root/tools/threads.py" > "$out/threads-start.txt" 2>/dev/null
  press x; pause 3
  press down:s sleep:2 up:s; pause 2
  # (Not `steps`: that is the step log's path.)
  walk=(${STREET_STEPS:-a a w d d d d d d d})
  [ "${QUICK:-0}" = 1 ] && walk=("${walk[@]:0:3}")
  n=0
  for k in "${walk[@]}"; do
    game || break
    n=$((n + 1))
    press "down:$k" sleep:6 "up:$k"
    pause 24
    shot "$(printf %02d $n)-street"
  done
  python3 "$root/tools/threads.py" > "$out/threads-end.txt" 2>/dev/null
elif [ "${ROUTE:-prologue}" = wall ] || [ "${ROUTE:-prologue}" = walk ]; then
  # From a save outside: a minute to settle, then the same steps every run,
  # WALK_STEPS times: walking ahead (W) for 6 s, standing 24 s, a shot after
  # each (the camera stays behind the player character; no camera keys).
  # QUICK=1: 30 s to settle and 3 steps (cache and pipeline tests, ~3.5 min).
  if [ "${QUICK:-0}" = 1 ]; then pause 30; else pause 60; fi
  shot 00-walk
  python3 "$root/tools/threads.py" > "$out/threads-start.txt" 2>/dev/null
  walks=${WALK_STEPS:-10}; [ "${QUICK:-0}" = 1 ] && walks=${WALK_STEPS:-3}
  for n in $(seq -w 1 "$walks"); do
    game || break
    press down:w sleep:6 up:w
    pause 24
    shot "$n-walk"
  done
  python3 "$root/tools/threads.py" > "$out/threads-end.txt" 2>/dev/null
elif [ "${ROUTE:-prologue}" = open ]; then
  # From a save in the open world: standing, no keys, the world streaming
  # around (traffic, people) for four minutes, the same for every build.
  pause 90
  shot 01-open
  python3 "$root/tools/threads.py" > "$out/threads-start.txt" 2>/dev/null
  say "keys none (standing)"
  # OPEN_MINUTES=<n> for a longer stand (a shot every 5 minutes past 4).
  if [ "${OPEN_MINUTES:-4}" -le 4 ]; then
    for n in 02 03 04 05 06 07 08; do pause 30; shot "$n-open"; done
  else
    for n in $(seq -w 2 $(( OPEN_MINUTES / 5 + 1 ))); do pause 300; game || break; shot "$n-open"; done
  fi
  python3 "$root/tools/threads.py" > "$out/threads-end.txt" 2>/dev/null
else
wait_for 600 smooth; pause 20
if [ -n "${PLAY_CMD:-}" ]; then pause 60; else wait_for 300 menu_closed || say "the title's overlay did not close"; fi
shot 01-window
# The window scene waits for the player: stepping back starts the dormitory
# cutscene, which walks the player character to the cell corridor (~3.5 minutes).
python3 "$root/tools/threads.py" > "$out/threads-start.txt" 2>/dev/null
press down:s sleep:3 up:s
for n in 02 03 04 05 06 07 08; do pause 30; shot "$n-cutscene"; done

python3 "$root/tools/threads.py" > "$out/threads-end.txt" 2>/dev/null
fi
say "end"
say "texture 'no room' lines in the log: $(sed 's/\x1b\[[0-9;]*m//g' "$log" | grep -c 'no room')"
id=$(window); [ -n "$id" ] && wmctrl -i -c "$id"
wait_for 60 bash -c '! ps -eo args | grep -q "[r]elease/victory.exe run\|[d]iag/victory.exe run"' ||
  { say "still running: killed"; ps -eo pid,args | grep -E '[v]ictory.exe run' | awk '{print $1}' | xargs -r kill; }
cp "$log" "$out/play.log"
say "done: $out"
