#!/bin/sh
# Compila y arma dist/*.deb, *.rpm y *.AppImage. Requiere los paquetes de linux-deps.sh y cargo.
set -eu
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"/\1/p' crates/pudu/Cargo.toml)
target=${CARGO_TARGET_DIR:-target}

cargo build --release --locked -p pudu
cargo install --locked cargo-deb --version 3.8.0
cargo install --locked cargo-generate-rpm --version 0.21.1

mkdir -p dist
cargo deb -p pudu --no-build -o "dist/pudu-$version-amd64.deb"
cargo generate-rpm -p crates/pudu --target-dir "$target" -o "dist/pudu-$version-x86_64.rpm"

# linuxdeploy mete en el AppImage las librerías que el binario necesita. Versión y huella fijas.
tool="$target/linuxdeploy-x86_64.AppImage"
curl -sSfL -o "$tool" \
  https://github.com/linuxdeploy/linuxdeploy/releases/download/1-alpha-20251107-1/linuxdeploy-x86_64.AppImage
echo "c20cd71e3a4e3b80c3483cef793cda3f4e990aca14014d23c544ca3ce1270b4d  $tool" | sha256sum -c -
chmod +x "$tool"
rm -rf "$target/AppDir"
# Sin FUSE (contenedores y runners) la herramienta se extrae y corre.
APPIMAGE_EXTRACT_AND_RUN=1 LDAI_OUTPUT="dist/pudu-$version-x86_64.AppImage" "$tool" \
  --appdir "$target/AppDir" \
  --executable "$target/release/pudu" \
  --desktop-file installer/linux/pudu.desktop \
  --icon-file assets/pudu.png \
  --output appimage
ls -l dist
