root=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
[ -f "$root/run.conf" ] && source "$root/run.conf"
state=$root/local
# Tools setup.sh found under versioned names (clang-cl-20...), linked here.
[ -d "$root/deps/bin" ] && export PATH="$root/deps/bin:$PATH"
export WINEPREFIX=$state/prefix
export WINEDEBUG=${WINEDEBUG:--all}
export WINEFSYNC=${WINEFSYNC:-1}
export GLIBC_TUNABLES=${GLIBC_TUNABLES:-glibc.pthread.rseq=0}
# The card: AMD runs the RADV setup.sh builds; NVIDIA runs its own driver with
# nvidia/um-layer giving the same unified memory. VICTORY_GPU=amd|nvidia picks.
if [ -z "${VICTORY_GPU:-}" ]; then
  VICTORY_GPU=amd
  for dev in /sys/bus/pci/devices/*; do
    [[ $(cat "$dev/class" 2>/dev/null) = 0x03* ]] || continue
    case "$(cat "$dev/vendor" 2>/dev/null)" in
      0x1002) VICTORY_GPU=amd; break;;
      0x10de) VICTORY_GPU=nvidia;;
    esac
  done
fi
export VICTORY_GPU
if [ "$VICTORY_GPU" = nvidia ]; then
  for icd in /usr/share/vulkan/icd.d/nvidia_icd.json /etc/vulkan/icd.d/nvidia_icd.json /usr/share/vulkan/icd.d/nvidia_icd.x86_64.json /run/opengl-driver/share/vulkan/icd.d/nvidia_icd.json; do
    if [ -f "$icd" ]; then export VK_DRIVER_FILES=$icd; break; fi
  done
  # DXVK's dxgi reports an NVIDIA card as AMD by default; VIctory picks its paths by the real one.
  export DXVK_CONFIG="dxgi.hideNvidiaGpu = False${DXVK_CONFIG:+; $DXVK_CONFIG}"
  # NVIDIA's own shader cache stops at 1 GB by default and drops the oldest:
  # the title's ~95,000 pipelines take more, and dropped ones are compiled again.
  export __GL_SHADER_DISK_CACHE=1 __GL_SHADER_DISK_CACHE_SKIP_CLEANUP=1
  export __GL_SHADER_DISK_CACHE_SIZE=${__GL_SHADER_DISK_CACHE_SIZE:-32000000000}
  # A cache of the game's own, apart from ~/.cache/nvidia: the shared one,
  # grown to 9 GB through warms, gave back hardly any of the ~600 compute
  # pipelines NVIDIA makes slowly (590 ms each on average, every run); a
  # fresh one gave them back from its second run (164 ms, then 19 ms).
  # It must hold the play runs' pipelines alone: once the diagnostics
  # build's had gone in too, the same runs took 1,491 ms a compute pipeline,
  # worse than with an empty cache (114 ms). run.sh gives warm, shaders and
  # any other build a folder of their own.
  if [ -z "${__GL_SHADER_DISK_CACHE_PATH:-}" ]; then
    nvidia_cache_ours=1
    export __GL_SHADER_DISK_CACHE_PATH=$state/nvidia-shaders
  fi
  export VICTORY_UM_LAYER=$root/deps/um-layer
  export VK_LAYER_PATH=$VICTORY_UM_LAYER${VK_LAYER_PATH:+:$VK_LAYER_PATH}
  export VK_INSTANCE_LAYERS=VK_LAYER_VICTORY_unified_memory${VK_INSTANCE_LAYERS:+:$VK_INSTANCE_LAYERS}
else
  export VK_DRIVER_FILES=$root/deps/mesa-inst/share/vulkan/icd.d/radeon_icd.x86_64.json
fi
export MESA_SHADER_CACHE_DIR=$state/mesa-cache
export VKD3D_SHADER_CACHE_PATH=$state/vkd3d-cache

# Auto-detect Proton (matches the tested Proton-CachyOS / GE-Proton setup) unless
# USE_SYSTEM_WINE=1 is set. Users can also set PROTON=/path/to/proton in run.conf.
PROTON_DIR=""
if [ "${USE_SYSTEM_WINE:-0}" != 1 ]; then
  if [ -n "${PROTON:-}" ] && [ -x "$PROTON/files/bin/wine" ]; then
    PROTON_DIR="$PROTON"
  else
    for cand in \
      /usr/share/steam/compatibilitytools.d/proton-cachyos-slr \
      "$HOME/.local/share/Steam/compatibilitytools.d"/GE-Proton* \
      "$HOME/.local/share/Steam/steamapps/common/Proton - Experimental" \
      "$HOME/.local/share/Steam/steamapps/common"/Proton*; do
      if [ -x "$cand/files/bin/wine" ]; then
        PROTON_DIR="$cand"
        break
      fi
    done
  fi
fi

if [ -n "$PROTON_DIR" ]; then
  export PROTON_DIR
  # older Protons ship a 32-bit `wine` next to `wine64`; NixOS (nix-ld) only runs 64-bit binaries
  if [ -x "$PROTON_DIR/files/bin/wine64" ]; then
    export WINE_BIN="$PROTON_DIR/files/bin/wine64"
  else
    export WINE_BIN="$PROTON_DIR/files/bin/wine"
  fi
  export WINESERVER_BIN="${PATCHED_WINESERVER:-$PROTON_DIR/files/bin/wineserver}"
  # Protons without `wine64` (11 and later) start every program through their
  # 32-bit loader, which needs /lib/ld-linux.so.2: NixOS has none (nix-ld is
  # 64-bit only), steam-run's environment has. Wrappers run them there, or
  # directly once inside it (wine starting wineserver itself).
  if [ ! -e /lib/ld-linux.so.2 ] && [ -e "$PROTON_DIR/files/lib/wine/i386-unix/wine-preloader" ] &&
      [ ! -x "$PROTON_DIR/files/bin/wine64" ] && steam_run=$(command -v steam-run); then
    mkdir -p "$state/steam-run"
    for tool in WINE_BIN WINESERVER_BIN; do
      real=${!tool}
      wrap=$state/steam-run/$(basename "$real")
      printf '#!/usr/bin/env bash\nif [ -e /lib/ld-linux.so.2 ]; then exec "%s" "$@"; fi\nexec "%s" "%s" "$@"\n' \
        "$real" "$steam_run" "$real" > "$wrap"
      chmod +x "$wrap"
      export "$tool=$wrap"
    done
  fi
  export WINE_LIB_DIR="$PROTON_DIR/files/lib/x86_64-linux-gnu"
  if [ -d "$WINE_LIB_DIR" ]; then
    # after what's there: Proton's libxkbcommon 0.9 would shadow a newer one SDL3 needs (shell.nix)
    export LD_LIBRARY_PATH="${LD_LIBRARY_PATH:+$LD_LIBRARY_PATH:}$WINE_LIB_DIR"
  fi
else
  export WINE_BIN="$(command -v wine 2>/dev/null || echo wine)"
  export WINESERVER_BIN="${PATCHED_WINESERVER:-$(command -v wineserver 2>/dev/null || echo wineserver)}"
fi

win() { printf 'Z:%s' "${1//\//\\}"; }
