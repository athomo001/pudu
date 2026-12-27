#!/bin/sh
# Paquetes de compilación en Ubuntu 22.04 (el CI y las pruebas locales usan la misma lista).
set -eu
export DEBIAN_FRONTEND=noninteractive
apt-get update -qq
apt-get install -y -qq --no-install-recommends build-essential pkg-config cmake clang curl ca-certificates file rpm \
  libxcb1-dev libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libx11-xcb-dev libfontconfig-dev \
  libfreetype-dev libssl-dev libdbus-1-dev libvulkan-dev libasound2-dev libzstd-dev
