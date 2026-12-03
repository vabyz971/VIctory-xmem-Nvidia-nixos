#!/usr/bin/env bash
# Compressed swap in RAM (zram) of $1 (e.g. 16G), unless one is on already.
# Writes nothing to disk. Asks for sudo when it has to make one; lasts until
# reboot. NixOS: `zramSwap.enable = true;` makes it permanent instead.
size=${1:?usage: zram.sh <size, e.g. 16G>}
if swapon --show=NAME --noheadings | grep -q '^/dev/zram'; then
  exit 0
fi
echo "zram: making ${size} of compressed swap (sudo)"
sudo modprobe zram || exit 1
dev=$(sudo zramctl --find --size "$size" --algorithm zstd) || exit 1
sudo mkswap -q "$dev" && sudo swapon --priority 100 "$dev" || { sudo zramctl --reset "$dev"; exit 1; }
echo "zram: $dev on"
