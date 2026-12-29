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
  # what plugins built elsewhere expect to find on the system
  pluginLibs = with pkgs; [
    stdenv.cc.cc.lib
    libxcb-util
    libxcb-cursor
    glib
    cairo
    pango
    fontconfig
    freetype
  ];
in
pkgs.mkShell {
  nativeBuildInputs = [ pkgs.pkg-config ];
  buildInputs = [ pkgs.alsa-lib ] ++ guiLibs;
  # winit/glow/wgpu dlopen these at run time, and plugins link against them
  LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath ([ pkgs.alsa-lib ] ++ guiLibs ++ pluginLibs);
}
