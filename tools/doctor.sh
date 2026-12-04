#!/usr/bin/env bash
# What this setup needs of the machine, each with PASS, WARN or FAIL and why.
#
#   run.sh doctor            every check
#   run.sh doctor --brief    only WARN and FAIL (run.sh play runs this)
#
# Exits 1 if anything FAILs. Prints no paths of the user's or the game's.
source "$(dirname "$(readlink -f "$0")")/../env.sh"
brief=0
for a in "$@"; do
  case "$a" in --brief) brief=1;; *=*) export "$a";; esac
done
fails=0
say() { # level, what, why
  [ "$1" = FAIL ] && fails=$((fails + 1))
  [ $brief = 1 ] && [ "$1" = PASS ] && return
  printf '%-4s %s%s\n' "$1" "$2" "${3:+: $3}"
}
# Versions as numbers to compare: 615.71.09 -> 615071009.
vnum() { awk -F. '{printf "%d%03d%03d\n", $1, $2, $3}' <<<"$1"; }

# --- The card and its driver -------------------------------------------------
tested_driver="620.73.04 and 615.71.09"
if [ "$VICTORY_GPU" != nvidia ]; then
  say PASS "card" "not NVIDIA: the AMD path (RADV) is upstream's, see README.md"
else
  if [ ! -r /proc/driver/nvidia/version ]; then
    say FAIL "NVIDIA driver" "not loaded (/proc/driver/nvidia/version missing)"
  else
    line=$(head -1 /proc/driver/nvidia/version)
    ver=$(grep -oE '[0-9]{3}\.[0-9]+(\.[0-9]+)?' <<<"$line" | head -1)
    case "$line" in
      *"Open Kernel Module"*) say PASS "kernel modules" "the open ones";;
      *) say FAIL "kernel modules" "the proprietary ones: the layer needs the open kernel modules (nvidia-open), as tested";;
    esac
    if [ -z "$ver" ]; then
      say WARN "NVIDIA driver" "version not read"
    elif [[ $ver == 620.70.* ]]; then
      say FAIL "NVIDIA driver $ver" "620.70 corrupts a driver table on the kind of mapping the layer makes (open-gpu-kernel-modules #1540); use 615"
    elif [ "$(vnum "$ver")" -lt "$(vnum 615.0.0)" ]; then
      say WARN "NVIDIA driver $ver" "not tested here ($tested_driver is); 595 was reported to work (RTX 3090)"
    elif [ "${ver%%.*}" = 615 ]; then
      say PASS "NVIDIA driver $ver" "tested: $tested_driver"
    elif [[ $ver == 620.73.* ]]; then
      say PASS "NVIDIA driver $ver" "tested: $tested_driver"
      say WARN "faces on $ver" "the player character's lips look pursed and pushed forward with 620.73 (not with 615.71); cause not found yet"
    else
      say WARN "NVIDIA driver $ver" "newer than tested ($tested_driver)"
    fi
  fi
  if command -v nvidia-smi >/dev/null; then
    n=0
    while IFS=, read -r name cap mem; do
      n=$((n + 1))
      name=$(xargs <<<"$name"); cap=$(xargs <<<"$cap"); mem=$(xargs <<<"$mem")
      case "$cap" in
        8.9) say PASS "card $n: $name" "Ada (compute $cap), $mem: what is tested";;
        8.6|8.7|8.0) say WARN "card $n: $name" "Ampere (compute $cap): not tested here; reported to work (RTX 3090, driver 595, ~14 fps with ray tracing)";;
        7.5) say WARN "card $n: $name" "Turing (compute $cap): not tested";;
        12.*|10.*) say WARN "card $n: $name" "Blackwell (compute $cap): not tested here (others run it)";;
        *) say WARN "card $n: $name" "compute $cap: not tested";;
      esac
      mib=${mem%% *}
      [ "${mib:-0}" -lt 11000 ] 2>/dev/null && say FAIL "card $n memory" "$mem: needs 12 GB; in the world the card holds ~8.6 GB (~3 GB title memory, 1.5 GB texture pool, render targets, ray tracing structures); 8 GB cards do not get to the world"
    done < <(nvidia-smi --query-gpu=name,compute_cap,memory.total --format=csv,noheader 2>/dev/null)
    [ "$n" -gt 1 ] && say WARN "cards" "$n NVIDIA cards: Vulkan picks the first that has everything (see the probe below); untested"
    bar=$(nvidia-smi -q -d MEMORY 2>/dev/null | awk '/BAR1 Memory Usage/{f=1} f && /Total/{print $3; exit}')
    fb=$(nvidia-smi -q -d MEMORY 2>/dev/null | awk '/FB Memory Usage/{f=1} f && /Total/{print $3; exit}')
    if [ -z "$bar" ]; then
      say WARN "Resizable BAR" "BAR1 size not read"
    elif [ "$bar" -le 256 ]; then
      say FAIL "Resizable BAR" "off (BAR1 ${bar} MiB): turn on Above 4G Decoding and Resizable BAR in the firmware"
    elif [ -n "$fb" ] && [ "$bar" -lt "$fb" ]; then
      say WARN "Resizable BAR" "BAR1 ${bar} MiB, less than the card's ${fb} MiB"
    else
      say PASS "Resizable BAR" "BAR1 ${bar} MiB"
    fi
  else
    say FAIL "nvidia-smi" "missing: is the NVIDIA driver installed?"
  fi
fi

# --- Vulkan ------------------------------------------------------------------
probe=$root/deps/um-layer/vkprobe
if [ ! -x "$probe" ]; then
  say WARN "Vulkan" "not probed: run setup.sh (it builds deps/um-layer/vkprobe)"
else
  out=$(VK_LOADER_LAYERS_DISABLE='*' "$probe" 2>/dev/null)
  if grep -q '^error' <<<"$out" || [ -z "$out" ]; then
    say FAIL "Vulkan" "$(grep '^error' <<<"$out" | cut -d' ' -f2- | head -1)"
  else
    # The cards Vulkan sees: the NVIDIA one(s) checked, others named.
    while read -r _ idx vendor api driver name; do
      if [ "$vendor" != 10de ]; then
        [ "$VICTORY_GPU" = nvidia ] && [ $brief = 0 ] && say PASS "Vulkan device $idx" "$name (not used)"
        continue
      fi
      missing=$(awk -v i="$idx" '($1=="ext"||$1=="feature") && $2==i && $4=="NO"{print $3}' <<<"$out" | paste -sd' ')
      need=$(grep -oE 'VK_KHR_external_memory_fd|VK_EXT_external_memory_dma_buf|VK_KHR_timeline_semaphore|sparseBinding|sparseResidencyBuffer' <<<"$missing" | paste -sd' ')
      if [ -n "$need" ]; then
        say FAIL "Vulkan device $idx: $name" "missing what the layer needs: $need"
      elif [ -n "$missing" ]; then
        say WARN "Vulkan device $idx: $name" "Vulkan $api; missing: $missing"
      else
        say PASS "Vulkan device $idx: $name" "Vulkan $api; every extension asked for"
      fi
    done < <(grep '^gpu ' <<<"$out")
  fi
fi

# --- Wine / Proton -----------------------------------------------------------
tested_proton=GE-Proton11-15
if [ -n "${PROTON_DIR:-}" ]; then
  pv=$(head -1 "$PROTON_DIR/version" 2>/dev/null | awk '{print $NF}')
  pv=${pv:-$(basename "$PROTON_DIR")}
  if [[ $pv == *"$tested_proton"* ]] || [[ $(basename "$PROTON_DIR") == "$tested_proton"* ]]; then
    say PASS "Proton" "$pv (tested)"
  else
    say WARN "Proton" "$pv: tested with $tested_proton"
  fi
elif command -v "${WINE_BIN:-wine}" >/dev/null; then
  say WARN "Wine" "$("${WINE_BIN:-wine}" --version 2>/dev/null): not Proton; tested with $tested_proton"
else
  say FAIL "Wine/Proton" "none found: install $tested_proton (or set PROTON in run.conf)"
fi

# --- The build and the game --------------------------------------------------
[ -f "$root/target/x86_64-pc-windows-msvc/release/victory.exe" ] || [ -f "$root/target/x86_64-pc-windows-msvc/diag/victory.exe" ] &&
  say PASS "build" "victory.exe there" || say FAIL "build" "no victory.exe: run setup.sh"
if [ "$VICTORY_GPU" = nvidia ]; then
  [ -f "$root/deps/um-layer/libvictory_um.so" ] && say PASS "layer" "built" || say FAIL "layer" "not built: run setup.sh"
fi
if [ -z "${GAME:-}" ]; then
  say FAIL "game" "GAME= not set in run.conf"
elif [ ! -d "$GAME" ]; then
  say FAIL "game" "the folder GAME= names does not exist"
else
  say PASS "game" "folder found"
fi

# --- Memory, disk, desktop ---------------------------------------------------
ram=$(awk '/MemTotal/{print int($2/1048576)}' /proc/meminfo)
if [ "$ram" -lt 28 ]; then
  say WARN "RAM" "${ram} GB: tested with 32 GB; the process holds ~36-41 GB of mappings, much of it title memory"
else
  say PASS "RAM" "${ram} GB"
fi
free=$(df --output=avail -BG "$state" 2>/dev/null | tail -1 | tr -dc 0-9)
if [ -z "$free" ]; then
  say WARN "disk" "free space not read"
elif [ "$free" -lt 20 ]; then
  say WARN "disk" "${free} GB free: the pipeline cache alone takes ~40 GB after warm"
else
  say PASS "disk" "${free} GB free"
fi
desk=${XDG_CURRENT_DESKTOP:-}${DESKTOP_SESSION:+ ($DESKTOP_SESSION)}
case "${XDG_CURRENT_DESKTOP:-}" in
  *Cinnamon*|*X-Cinnamon*)
    if [ "${VICTORY_FULLSCREEN:-}" = 1 ]; then say PASS "desktop" "$desk, full screen"
    else say WARN "desktop" "$desk: Cinnamon was reported to crash with the game in a window; VICTORY_FULLSCREEN=1 (run.conf or the command line) avoids it"; fi;;
  "") say WARN "desktop" "not known (XDG_CURRENT_DESKTOP unset)";;
  *) say PASS "desktop" "$desk";;
esac
[ "${XDG_SESSION_TYPE:-}" = wayland ] && say WARN "session" "Wayland: tested under X11 (Xwayland untested)"

[ $fails -gt 0 ] && { [ $brief = 0 ] && echo "$fails FAIL: see above"; exit 1; }
exit 0
