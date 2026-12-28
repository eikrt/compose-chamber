{ pkgs ? import <nixpkgs> {} }:
let
  guiLibs = with pkgs; [
    wayland
    libxkbcommon
    libGL
    vulkan-loader
    libx11
    libxcursor
    libxi
    libxrandr
    libxcb
  ];
in
pkgs.mkShell {
  nativeBuildInputs = [ pkgs.pkg-config ];
  buildInputs = [ pkgs.alsa-lib ] ++ guiLibs;
  # winit/glow/wgpu dlopen these at run time
  LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath ([ pkgs.alsa-lib ] ++ guiLibs);
}
