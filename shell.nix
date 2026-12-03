# NixOS: `nix-shell --run ./setup.sh` (or `nix-shell` then run the scripts).
{ pkgs ? import <nixpkgs> { } }:
let
  llvm = pkgs.llvmPackages;
  mingw = pkgs.pkgsCross.mingwW64.buildPackages;
  # the mingw cross gcc does not ship winpthreads; vkd3d links -lpthread statically
  pthreads = pkgs.pkgsCross.mingwW64.windows.pthreads;
in
pkgs.mkShell {
  packages = with pkgs; [
    git curl unzip gnutar xz python3 pkg-config ninja glslang gnumake flex bison
    llvm.clang-unwrapped llvm.lld llvm.llvm
    mingw.gcc mingw.binutils
    wineWowPackages.stable
    rustup
    systemd util-linux
    # mesa
    libdrm libxcb libX11 libXrandr libxshmfence wayland wayland-protocols wayland-scanner
    expat zlib zstd elfutils
  ];
  # read only by the mingw wrapper, so the host cc is untouched
  NIX_LDFLAGS_x86_64_w64_mingw32 = "-L${pthreads}/lib";
  # Proton runs through nix-ld, outside the Steam runtime that normally provides what
  # its unix side dlopens: vulkan loader, freetype, and the X11/Wayland display drivers' libs
  shellHook = ''
    # MangoHud's Vulkan layer, found by the loader; on only with MANGOHUD=1 (run.conf)
    export XDG_DATA_DIRS=${pkgs.mangohud}/share''${XDG_DATA_DIRS:+:$XDG_DATA_DIRS}
    export LD_LIBRARY_PATH=${pkgs.lib.makeLibraryPath (with pkgs; [
      vulkan-loader freetype fontconfig gnutls
      libX11 libXext libXrender libXcursor libXi libXrandr libXcomposite libXfixes libXinerama libXxf86vm
      wayland libxkbcommon
      libpulseaudio alsa-lib # winepulse / winealsa: no sound without them
      SDL2 sdl3 # winebus: xpad gamepads have no hidraw node, only SDL sees them (SDL2 is sdl2-compat, it dlopens SDL3)
    ])}''${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}
  '';
}
