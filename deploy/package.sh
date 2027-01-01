#!/usr/bin/env bash
# Face arhiva pentru calculatorul pe care rulează: target/pachet/boxtv-linux-ARHITECTURĂ.tar.gz.
# Totul e static și inclus, deci merge pe orice Linux, fără nimic instalat.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target/musl
programs/build.sh
docker run --rm -v "$PWD:/src:ro" -v "$PWD/target/musl:/build" -e OWNER="$(id -u):$(id -g)" rust:1-alpine sh -c \
  'apk add -q musl-dev && cargo build --release --locked --manifest-path /src/Cargo.toml --target-dir /build; s=$?; chown -R "$OWNER" /build; exit $s'
out=target/pachet
rm -rf $out/boxtv; mkdir -p $out/boxtv
cp target/musl/release/boxtv LICENSE README.md $out/boxtv/
cp -r target/programs/out/{programe,licente} $out/boxtv/
tar -C $out --owner=0 --group=0 -czf "$out/boxtv-linux-$(uname -m).tar.gz" boxtv
ls -lh $out/*.tar.gz
