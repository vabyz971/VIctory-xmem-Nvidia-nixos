# VIctory xmem for NVIDIA

[VIctory](https://github.com/Marvisak/VIctory) on Linux with an NVIDIA RTX
card, built on [VIctory-xmem](https://github.com/lobomfz/VIctory-xmem). The
title's memory is the card driver's own memory, shown at the title's own
addresses to the processor and to the card at once, the way the console shares
it, so nothing is copied back and forth every frame.

No game files in here. Bring your own dump.

## How it gets past the memory wall

The console has one memory; a PC has two, with PCIe in between. Almost every
other build keeps a copy of title memory for the card and keeps both in step
on the processor every frame. xmem removes that copy on AMD by patching the
open Mesa driver.

NVIDIA's Vulkan driver cannot be patched, but its kernel side is open and
Linux's memory tools work with it. With NVIDIA's open kernel modules the
driver's memory (RAM, and the card's own through resizable BAR) is exported as
a Linux dma-buf; a Vulkan layer (`nvidia/um-layer/`) maps it at the title's
addresses with `mremap` and binds the same pages into the card's view through
sparse buffers. Title memory is then not copied at all; what is still copied
each frame (the rest, beside it) takes the processor 1-2 ms (`copy_ms` in the
play log). xmem has no path without this: it does not start without the
layer. Windows has no
public way to put driver memory at an address of the title's choosing, which
is why this is Linux only. Details and measurements:
[nvidia/README.md](nvidia/README.md).

## Status (2026-12-01)

About 14-17 fps at 2560x1440 (Series X profile, ray tracing on), steady for
hours, on the one machine tested: Ryzen 7 5800X, 32 GB, RTX 4070 12 GB,
Ubuntu 24.04, NVIDIA 615.71.09 with the open kernel modules. Not in that:
the decal heaps' defragmentation, left out on NVIDIA (15-21 ms of the card a
frame); one compute program that still needs waves of 64 lanes; and four
ray-traced sun shadow pipelines that NVIDIA's compiler takes over 45 s for.
In the prologue the card is the limit there, not the processor: it has work
queued 84-96 % of every frame, and no thread of ours or the title's takes a
whole core (the submitting thread 9-15 ms of a 55-77 ms frame). The title's
ray-traced light costs some 10 ms a frame (13.6-15.1 frames a second with
it, 16.1-18.5 without: `VICTORY_BVH_BUILDER=0`).

## Tested on

One machine: Ryzen 7 5800X, 32 GB RAM, RTX 4070 12 GB (Ada), Linux Mint /
Ubuntu 24.04 base under X11 (Cinnamon), NVIDIA 620.73.04 (since 2026-12-03;
615.71.09 before) with the open kernel modules, GE-Proton 11-15, 2560x1440.
Nothing else has been run here yet.

`./run.sh doctor` checks a machine against this (driver, kernel modules,
Resizable BAR, Vulkan extensions, card, Proton, RAM, disk, desktop) and says
PASS, WARN or FAIL with why; `play` prints its warnings in short.

## Needs

- An NVIDIA RTX card with the open kernel modules, driver 620.73 or 615
  (both tested here: 620.73.04 and 615.71.09; 595 was reported to work on an
  RTX 3090). Avoid 620.70.x, untested here, which can freeze the desktop on
  failed GPU mappings:
  [NVIDIA PR #1542](https://github.com/NVIDIA/open-gpu-kernel-modules/pull/1542).
- Resizable BAR on (BIOS: Above 4G Decoding and Re-Size BAR).
- At least 12 GB of VRAM. Cards with 8 GB do not get to the world (reported):
  in the world the card holds ~8.6 GB here (RTX 4070 12 GB, driver budget
  ~10 GB): ~3 GB of title memory, the 1.5 GB texture pool, render targets,
  the ray tracing structures and vkd3d-proton's own. `run.sh doctor` fails
  below ~11 GB.
- To build: LLVM 19 or newer (clang-cl, lld-link, llvm-lib; versioned names
  such as `clang-cl-20` are found), the MinGW toolchain with widl, Rust
  (rustup), glslang, meson's needs; `setup.sh` names what is missing with the
  command that installs it on Debian/Ubuntu/Mint, Fedora and Arch.

## NixOS

Tested on NixOS (RTX 3080 Ti 12 GB, driver 620.73, niri). `shell.nix` brings
the build tools, and the libraries Proton's Linux side loads that the Steam
runtime gives it otherwise (Vulkan loader, X11/Wayland, PulseAudio, SDL for
gamepads, FreeType). Run every script inside it, quoted:

```
nix-shell --run ./setup.sh
nix-shell --run './run.sh shaders'
nix-shell --run './run.sh play'
```

The system needs:

- `programs.nix-ld.enable = true;` Proton's binaries are made for FHS systems.
- `hardware.graphics.enable = true;` with the NVIDIA driver; the Vulkan ICD is
  taken from `/run/opengl-driver`.
- `steam-run` for GE-Proton 11 and later (`programs.steam.enable = true;` has
  it): those start every program through their 32-bit loader, and nix-ld
  has no `/lib/ld-linux.so.2`; `env.sh` then runs Wine through `steam-run`.
  GE-Proton 10 (with `wine64`) runs without it. Pick one with
  `PROTON=/path/to/GE-ProtonX` in `run.conf`.
- Optional: `zramSwap.enable = true;` (or `ZRAM_SIZE=16G` in `run.conf`,
  which makes one with sudo before `play` when none is on).

`MANGOHUD=1` in `run.conf` shows MangoHud in place of VIctory's panel (which
starts hidden then; F3 still shows it), with the panel's figures: MangoHud's
own (frames, 1% low, card, processor, memory) and VIctory's from the game's
log, read once a second (`tools/hud-status.sh`: draws, dropped, the card's
wait, preparing and copying, transfers, the texture queue, the pipelines
still being made, the card's heap, the xmem pools). Right Shift+F12 hides it.

## Known problems

- With driver 620.73 the player character's lips look pursed and pushed
  forward (not with 615.71.09); the cause is not found yet. It comes from
  the face network's programs (leaving them out gives a neutral mouth), and
  was not their translation's rounding of 16-bit floats, its forms for
  32-lane waves, nor the 16-bit typed buffer path, each tried on its own.
- Only Ada (RTX 40) is tested here. An RTX 3090 (Ampere) on driver 595 was
  reported to work (~14 fps over 40 minutes with ray tracing, the card the
  limit). Its world was black for the first 10-20 minutes before: NVIDIA's
  shader cache missed the large ray tracing pipelines every start (their
  embedded samplers' places differed from run to run), fixed since; see
  [nvidia/README.md](nvidia/README.md#shaders-and-pipelines).
- On Cinnamon the desktop was reported to crash with the game in a window:
  `VICTORY_FULLSCREEN=1`.
- The very first run on a new NVIDIA shader cache (and the first after a
  translator change) misses objects for its first minutes while pipelines
  are made.
- Where Enter does not reach the account screen (key events to the window
  lost), `AUTO_ENTER=1` presses it through the game's stand-in pad instead
  (at set times until the world draws); by hand:
  `VICTORY_KEYS=25:Enter,30:Enter,35:Enter,45:Enter,60:Enter,75:Enter,90:Enter`.
- `setup.sh` asks for Microsoft's license for the Windows SDK; without a
  terminal, read it and run it again with `ACCEPT_MS_LICENSE=1`.

## Run

```sh
./setup.sh
echo 'GAME=/path/to/your/dump' > run.conf
./run.sh shaders
./run.sh play
```

`setup.sh` fetches and builds vkd3d-proton, the NVIDIA layer, a wineserver for
your Wine, the Windows SDK and VIctory itself. It names any tool it misses.
Saves, caches and logs stay in `local/`.

The first `play` prepares every pipeline from your dump before the game opens:
on NVIDIA this takes hours the first time. If you interrupt it, run `play`
again and it resumes. Close the game through its window rather than killing
it, so the driver keeps its shader cache.

Settings go after the mode, or in `run.conf`:

| Setting | Effect |
|---------|--------|
| `CONSOLE=series-s` | Series S profile |
| `VICTORY_OUTPUT=2560x1440` | Render size |
| `VICTORY_FULLSCREEN=1` | Borderless full screen |
| `VICTORY_FULLSCREEN_RES=2560x1440` | Its size, if not the screen's |
| `VICTORY_BVH_BUILDER=0` | No ray tracing |
| `VICTORY_RENDER_SCALE=0.5` | The title's render scale (2/3 by default): 0.5 is 1280x720 inside 2560x1440, ~5-13 % more frames a second, a softer picture ([nvidia/README.md](nvidia/README.md)) |
| `VICTORY_SKIP_BINK=1` | Skip the title's movies that play once (logos, intro); `all` skips the looping menu backgrounds too (they stay dark). Off by default |
| `MUTE=1` | No sound |
| `AUTO_ENTER=1` | Pass the account screen by itself (Enter through the stand-in pad until the world draws; `AUTO_ENTER=xtest`: X11 key events to the window, as before) |

The NVIDIA settings are in [nvidia/README.md](nvidia/README.md#settings).

## Patches

`patches/` holds what changes in vkd3d-proton and Wine (and Mesa, for the AMD
path this came from). Edit under `deps/<name>`, rebuild with
`./setup.sh <name>`, save with `tools/patch.sh <name>`.

## Credits

This is a re-upload: the previous account got nuked. The earlier repository was CrumblePaste/VIctory-xmem-nvidia.

[VIctory-xmem](https://github.com/lobomfz/VIctory-xmem) by lobomfz, the
unified memory this builds on;
[victory-linux-nvidia](https://github.com/dfmbrollins/victory-linux-nvidia) by
dfmbrollins, for pair meetings and other NVIDIA fixes;
[VIctory](https://github.com/Marvisak/VIctory) by Marvisak and contributors,
through [avatarmanz](https://github.com/avatarmanz/VIctory-7900XTX),
[fxceless](https://github.com/fxceless/victory-fork),
[DexNom](https://github.com/DexNom/VIctory),
[Belobug](https://github.com/Belobug/VIctory-Belobug-AMD),
[FQY55kai](https://github.com/FQY55kai/ZJOU-VICTORY),
[myokex](https://github.com/myokex/victory-amd),
[triippywhale](https://github.com/triippywhale/VIctory-7900XTX),
[trustno1-coder](https://github.com/trustno1-coder/VIctory-NVIDIA),
[PastiiJay](https://github.com/PastiiJay/klbf-lab), Geckomacabre,
cxy0072019-sketch and gassy.

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).
