#!/usr/bin/env bash
source "$(dirname "$(readlink -f "$0")")/env.sh"
mode=$1; shift
case "$mode" in
  shaders|warm|play) ;;
  doctor) exec "$root/tools/doctor.sh" "$@";;
  *) echo "usage: run.sh doctor|shaders|warm|play [VAR=value...]"; exit 1;;
esac
if [ ! -d "${GAME:-}" ]; then echo "no game: write GAME=/path/to/your/dump in $root/run.conf"; exit 1; fi
if [ -z "${EXE:-}" ]; then
  if [ -f "$root/target/x86_64-pc-windows-msvc/release/victory.exe" ]; then
    exe="$root/target/x86_64-pc-windows-msvc/release/victory.exe"
  else
    exe="$root/target/x86_64-pc-windows-msvc/diag/victory.exe"
  fi
else
  exe="$EXE"
fi
# NVIDIA's cache of play runs keeps the release build's pipelines alone (env.sh).
if [ -n "${nvidia_cache_ours:-}" ]; then
  if [ "$mode" != play ]; then
    export __GL_SHADER_DISK_CACHE_PATH=$state/nvidia-shaders-$mode
  elif [ "$exe" != "$root/target/x86_64-pc-windows-msvc/release/victory.exe" ]; then
    # Another build (diagnostics): its compute pipelines took 106 ms each
    # without the driver's cache on disk, 1,490 ms with a new one of its own.
    export __GL_SHADER_DISK_CACHE=0 __GL_SHADER_DISK_CACHE_PATH=$state/nvidia-shaders-other
  fi
fi
# (The driver does not make the folder: without it, nothing is cached.)
[ "$VICTORY_GPU" = nvidia ] && mkdir -p "$__GL_SHADER_DISK_CACHE_PATH"
# A copy of a cache (local/nvidia-shaders-golden) put back before each release
# play run, VICTORY_NV_GOLDEN=1 only: it was the remedy for the cache's misses
# before their cause was found (the embedded samplers' places, above), and
# would now throw away what runs add.
if [ -n "${nvidia_cache_ours:-}" ] && [ "$__GL_SHADER_DISK_CACHE_PATH" = "$state/nvidia-shaders" ] &&
  [ -d "$state/nvidia-shaders-golden" ] && [ "${VICTORY_NV_GOLDEN:-0}" = 1 ]; then
  entries() { find "$1" -name '*.toc' -printf '%s\n' | awk '{n += $1 / 32} END {printf "%d", n}'; }
  echo "NVIDIA cache: $(entries "$__GL_SHADER_DISK_CACHE_PATH") entries; the golden copy's $(entries "$state/nvidia-shaders-golden") put back"
  rsync -a --delete "$state/nvidia-shaders-golden/" "$__GL_SHADER_DISK_CACHE_PATH/"
fi
# (Kept: the loop below unsets every VICTORY_ variable, this one too.)
gpu=${VICTORY_GPU:-}
if [ "$gpu" = nvidia ]; then driver=$VICTORY_UM_LAYER/libvictory_um.so; else driver=$VK_DRIVER_FILES; fi
if [ ! -f "$exe" ] || [ ! -f "$driver" ]; then echo "not built yet: run $root/setup.sh"; exit 1; fi
for dev in /sys/bus/pci/devices/*; do
  if [ "$(cat "$dev/vendor")" = 0x1002 ] && [[ $(cat "$dev/class") = 0x03* ]]; then
    echo on | sudo -n tee "$dev/power/control" >/dev/null 2>&1
  fi
done
for k in $(env | grep -o '^VICTORY_[A-Z0-9_]*'); do unset "$k"; done
export VICTORY_BVH_BUILDER=1 VICTORY_BVH_IN_PLACE=1
# NVIDIA: the layer gives the descriptor heap's embedded samplers the same
# places every run, so the driver's cache keeps pipelines with static samplers
# (nvidia/README.md; VICTORY_UM_SAMPLER_PLACES= empty: not).
[ "$gpu" = nvidia ] && export VICTORY_UM_SAMPLER_PLACES=$state/sampler-places.txt
# NVIDIA: its compiler takes 41-79 s for the ray-traced sun shadow pipelines;
# warm gives each 180 s (not 45) before it counts it as hung and lists it as bad.
[ "$gpu" = nvidia ] && export VICTORY_WARM_LONGEST_S=180
mkdir -p "$state/cache" "$state/data" "$state/run" "$state/mesa-cache" "$state/vkd3d-cache"
export WINEDLLOVERRIDES='mmdevapi=b;d3d12,d3d12core,dxgi=n;d3dcompiler_47=n,b;winemenubuilder.exe=d'
export VICTORY_GAME_DIR=$(win "$GAME") VICTORY_CACHE_DIR=$(win "$state/cache") VICTORY_DATA_DIR=$(win "$state/data")
export VICTORY_DXC=$(win "$root/deps/dxc") VICTORY_DXIL=$(win "$root/deps/dxc/dxil.dll")
if [ -f "$root/deps/fsr4/amd_fidelityfx_upscaler_dx12.dll" ]; then
  export VICTORY_FIDELITYFX_DIR=$(win "$root/deps/fsr4") FSR4_UPGRADE=1
fi
export DISABLE_LSFGVK=1
unset MLFG_UPGRADE FSR_FG_WATERMARK || true
export RADV_PERFTEST="${RADV_PERFTEST:+$RADV_PERFTEST,}nosam"
if [ "${MUTE:-0}" = 1 ]; then source "$root/tools/mute.sh"; mute; fi
# Re-apply user overrides from run.conf (so VICTORY_* settings in run.conf stick),
# then apply explicit CLI VAR=value arguments on top.
if [ -f "$root/run.conf" ]; then
  set -a
  source "$root/run.conf"
  set +a
fi
for kv in "$@"; do case "$kv" in *=*) export "$kv";; esac; done
# MANGOHUD=1: MangoHud's overlay in place of VIctory's own panel (which then
# starts hidden: F3 still shows it), with the panel's figures: MangoHud's own
# (frames, card, processor, memory) and VIctory's from the log
# (tools/hud-status.sh). MangoHud's table has three cells a row and every
# custom_text or exec takes the next one: a row here is a label and two
# figures. Right Shift+F12 hides it.
if [ "${MANGOHUD:-0}" = 1 ]; then
  export VICTORY_PANEL=${VICTORY_PANEL:-0}
  export MANGOHUD_CONFIGFILE=$state/MangoHud.conf
  hud="exec=$root/tools/hud-status.sh"
  cat > "$MANGOHUD_CONFIGFILE" <<EOF
legacy_layout=false
position=top-left
background_alpha=0.6
round_corners=8
font_size=20
toggle_hud=Shift_R+F12
custom_text_center=VIctory xmem
fps
fps_metrics=avg,0.01
frametime
frame_timing
gpu_stats
gpu_temp
gpu_core_clock
vram
cpu_stats
cpu_temp
ram
swap
procmem
custom_text=Draws
$hud draws
$hud dropped
custom_text=Wait/Prep
$hud wait
$hud prep
custom_text=Copy/Xfer
$hud copy
$hud transfers
custom_text=Textures
$hud due
$hud waiting
custom_text=Card heap
$hud cardused
$hud cardbudget
custom_text=xmem pool
$hud xmemv
$hud xmemr
custom_text=Pipelines
$hud pipelines
custom_text=to make
EOF
fi
# ZRAM_SIZE=16G: compressed swap in RAM before the game starts (tools/zram.sh).
if [ "$mode" = play ] && [ -n "${ZRAM_SIZE:-}" ]; then
  "$root/tools/zram.sh" "$ZRAM_SIZE" || echo "zram: not made, the game starts without it"
fi
# VICTORY_UM_LAYER_DISABLE=1: without NVIDIA's layer (unified memory then
# falls back to copies). The layer is named in VK_INSTANCE_LAYERS, and the
# loader keeps a layer named there whatever its disable_environment says.
if [ "${VICTORY_UM_LAYER_DISABLE:-0}" = 1 ] && [ -n "${VK_INSTANCE_LAYERS:-}" ]; then
  VK_INSTANCE_LAYERS=$(echo "$VK_INSTANCE_LAYERS" | tr ':' '\n' | grep -v '^VK_LAYER_VICTORY_unified_memory$' | paste -sd:)
  if [ -n "$VK_INSTANCE_LAYERS" ]; then export VK_INSTANCE_LAYERS; else unset VK_INSTANCE_LAYERS; fi
fi
if [ "${VICTORY_NATIVE_COMPUTE:-}" = 1 ] && [ -z "${VICTORY_NATIVE_COMPUTE_ONLY:-}" ]; then
  export VICTORY_NATIVE_COMPUTE_ONLY=$(win "$root/config/native-compute.txt")
fi
# One game (or warm) at a time: two hold the card's memory and its processor
# window (BAR1) together, and on NVIDIA that ran the driver out of mapping
# space and hung the whole machine.
if pgrep -f 'victory\.exe (run|warm)' >/dev/null; then
  echo "not started: VIctory is running already ($(pgrep -f 'victory\.exe (run|warm)' | head -3 | tr '\n' ' '))"
  exit 1
fi
avail=$(awk '/MemAvailable/{print int($2/1024)}' /proc/meminfo)
kept=$(sudo -n cat /sys/kernel/debug/ttm/page_pool 2>/dev/null | awk '/^total/{for(i=1;i<NF;i++) if($(i+1)=="of"){print int($i/256); exit}}')
avail=$((avail+${kept:-0}))
cap=$((avail-${KEEP_FREE:-8192}))
if (( cap < 2048 )); then
  if [ "$mode" != play ]; then echo "not enough free memory: $avail MiB available"; exit 1; fi
  cap=2048
fi
log=
if [ ! -f /proc/self/fd/1 ] || { [ "$mode" = play ] && [ -n "${AUTO_ENTER:-}" ] && [ "$AUTO_ENTER" != 0 ]; }; then
  log=$state/run/$mode-$(date +%Y%m%d-%H%M%S).log
  ln -sfn "$log" "$state/run/last.log"
  exec > >(tee "$log") 2>&1
fi
echo "Runtime: ${PROTON_DIR:-$WINE_BIN} | Binary: $exe"
# What the machine lacks, in short (run.sh doctor: everything); it does not
# stop the run.
if [ "$mode" = play ]; then
  "$root/tools/doctor.sh" --brief "$@" | sed 's/^/doctor: /'
  [ "${PIPESTATUS[0]}" = 0 ] || echo "doctor: something above FAILs; run.sh doctor tells more"
fi
# AUTO_ENTER=1: Enter at the game's account picker, pressed through the
# stand-in pad (VICTORY_KEYS: no focus, no X11 needed) at times past it, and no
# more once the world draws (VICTORY_KEYS_WORLD_DRAWS: 1,000 draws a frame or
# more; the picker, menus and loading screens draw a few hundred at most).
# Reported to work where key events sent to the window did not.
# AUTO_ENTER=xtest: as before, once its menu has stayed open a few seconds by
# its log (tools/press.py, X11; the keyboard goes back to the window that had it).
if [ "$mode" = play ] && [ "${AUTO_ENTER:-0}" = 1 ]; then
  export VICTORY_KEYS=${VICTORY_KEYS:-25:Enter,30:Enter,35:Enter,45:Enter,60:Enter,75:Enter,90:Enter}
  export VICTORY_KEYS_WORLD=${VICTORY_KEYS_WORLD:-100000:Enter}
  export VICTORY_KEYS_WORLD_DRAWS=${VICTORY_KEYS_WORLD_DRAWS:-1000:1000000}
elif [ "$mode" = play ] && [ "${AUTO_ENTER:-0}" = xtest ]; then
  (python3 "$root/tools/press.py" --log "$log" --wait 7200 --settle "${AUTO_ENTER_AFTER:-3}" Return >/dev/null 2>&1 &)
fi
cd "$root"
case "$mode" in
  shaders) args=(shaders "$(win "$GAME/shaders.rpf")");;
  warm) args=(warm --used); if [ "${WARM_AGAIN:-0}" = 1 ]; then args+=(--again); fi
    if [ -n "${WARM_LIMIT:-}" ]; then args+=(--limit "$WARM_LIMIT"); fi;;
  play) args=(run "$(win "$GAME/game_scarlett_master.exe")" --execute --console "${CONSOLE:-series-x}");;
esac
exec systemd-run --user --scope --collect -q --unit "um-$mode-$$" -p "MemoryMax=${cap}M" -p MemorySwapMax=2G -- \
  unshare -rnm --propagation private "$root/tools/play-wine.sh" "$exe" "${args[@]}"
