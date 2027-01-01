#!/usr/bin/env bash
# Compilează static FFmpeg și Transmission, cu tot ce folosesc, din sursele din sources.txt.
# Rezultat: target/programs/out (programe/, licente/). Un pachet gata făcut nu se mai reface.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ ${1:-} != --inside ]]; then
  mkdir -p target/programs/sources
  # Descărcăm câte șase odată, în afara containerului; compilarea nu are acces la rețea.
  fetch() {
    local path=target/programs/sources/$1
    [[ -f $path ]] || { echo "descarc $1"; curl -fsSL --retry 5 --retry-all-errors --connect-timeout 20 -o "$path.part" "$2"; mv "$path.part" "$path"; }
    echo "$3  $path" | sha512sum -c --quiet - || { rm -f "$path"; exit 1; }
  }
  export -f fetch
  grep -v '^#' programs/sources.txt | cut -d' ' -f2- | xargs -P6 -n3 bash -euo pipefail -c 'fetch "$@"' fetch
  docker build -q -t boxtv-programs programs >/dev/null
  exec docker run --rm --init --network none --user "$(id -u):$(id -g)" -e HOME=/build -v "$PWD:/src:ro" -v "$PWD/target/programs:/build" \
    boxtv-programs bash /src/programs/build.sh --inside
fi

here=/src/programs B=/build P=/build/prefix
mkdir -p $B/{sources,work,done,log,out/programe,out/licente} $P
export PKG_CONFIG_PATH=$P/lib/pkgconfig CFLAGS="-O2 -fPIC -I$P/include" CXXFLAGS="-O2 -fPIC -I$P/include" LDFLAGS="-static -L$P/lib"
export CMAKE_GENERATOR=Ninja CMAKE_POLICY_VERSION_MINIMUM=3.5
jobs=$(nproc)

# Un program se reface și când se schimbă o bibliotecă din el.
declare -A uses=([curl]="zlib openssl" [transmission]="zlib openssl curl libevent" [ffmpeg]="zlib x264 x265 dav1d zimg")

# pachet NUME: îi dezarhivează sursa, aplică patch-urile și rulează funcția cu același nume.
package() {
  local name=$1 key file; file=$(awk -v n="$name" '$1==n{print $2}' $here/sources.txt)
  key=$(cat <(grep "^$name " $here/sources.txt) <(declare -f "build_$name") $(ls $here/patches/"$name"-*.patch 2>/dev/null) $(for u in ${uses[$name]:-}; do echo "$B/done/$u"; done) | sha256sum)
  [[ $(cat $B/done/$name 2>/dev/null) == "$key" ]] && return
  echo "compilez $name"
  rm -rf $B/work/$name; mkdir -p $B/work/$name
  tar xf $B/sources/$file -C $B/work/$name --strip-components=1
  cd $B/work/$name
  for p in $here/patches/$name-*.patch; do [[ -f $p ]] && patch -p1 <$p; done >$B/log/$name.log 2>&1
  # Într-un proces separat, ca `set -e` să oprească la prima eroare.
  export -f "build_$name" cmake_install
  P=$P B=$B jobs=$jobs bash -euo pipefail -c "build_$name" >>$B/log/$name.log 2>&1 || { tail -n 40 $B/log/$name.log; echo "EȘEC: $name"; exit 1; }
  for l in COPYING* LICENSE* LICENCE* Copyright*; do [[ -f $l ]] && install -Dm644 "$l" "$B/out/licente/$name/$l"; done
  echo "$key" >$B/done/$name
}
cmake_install() {
  cmake -S "${SOURCE:-.}" -B build -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX="$P" -DCMAKE_INSTALL_LIBDIR=lib \
    -DCMAKE_PREFIX_PATH="$P" -DBUILD_SHARED_LIBS=OFF "$@"
  cmake --build build -j "$jobs"; cmake --install build
}

build_zlib() { ./configure --prefix=$P --static; make -j$jobs; make install; }
build_openssl() {
  ./Configure --prefix=$P --libdir=lib --openssldir=/etc/ssl no-shared no-tests no-apps no-docs no-module no-legacy no-engine
  make -j$jobs; make install_sw
}
build_curl() {
  ./configure --prefix=$P --disable-shared --with-openssl=$P --with-zlib=$P --disable-ldap --disable-docs --disable-manual \
    --without-libpsl --without-brotli --without-zstd --without-nghttp2 --without-libidn2 --without-ca-bundle --without-ca-path
  make -j$jobs -C lib; make -C lib install; make -C include install; make install-pkgconfigDATA
}
build_libevent() { ./configure --prefix=$P --disable-shared --disable-openssl --disable-samples --disable-libevent-regress; make -j$jobs; make install; }
build_transmission() {
  cmake_install -DENABLE_DAEMON=ON -DENABLE_GTK=OFF -DENABLE_QT=OFF -DENABLE_MAC=OFF -DENABLE_CLI=OFF -DENABLE_UTILS=OFF \
    -DENABLE_TESTS=OFF -DENABLE_NLS=OFF -DINSTALL_DOC=OFF -DINSTALL_WEB=OFF -DINSTALL_LIB=OFF -DWITH_SYSTEMD=OFF \
    -DUSE_SYSTEM_DEFAULT=OFF -DUSE_SYSTEM_EVENT2=ON -DCMAKE_EXE_LINKER_FLAGS="-static -L$P/lib"
  install -s $P/bin/transmission-daemon $B/out/programe/
}
build_x264() { ./configure --prefix=$P --enable-static --enable-pic --disable-cli; make -j$jobs; make install; }
build_x265() {
  # 8 și 10 biți în aceeași bibliotecă: FFmpeg alege după imagine. Opțiunea LINKED_10BIT din CMake e ignorată fără EXTRA_LIB.
  local opts=(-S source -DCMAKE_BUILD_TYPE=Release -DENABLE_SHARED=OFF -DENABLE_CLI=OFF -DENABLE_LIBNUMA=OFF -DCMAKE_ASM_NASM_FLAGS=-w-macro-params-legacy)
  local ten=(); [[ $(uname -m) == aarch64 ]] && ten=(-DENABLE_ASSEMBLY=OFF)
  cmake -B ten "${opts[@]}" -DHIGH_BIT_DEPTH=ON -DEXPORT_C_API=OFF "${ten[@]}"; cmake --build ten -j$jobs
  cmake -B eight "${opts[@]}" -DCMAKE_INSTALL_PREFIX=$P -DCMAKE_CXX_FLAGS="$CXXFLAGS -DLINKED_10BIT=1"; cmake --build eight -j$jobs; cmake --install eight
  printf 'CREATE %s\nADDLIB eight/libx265.a\nADDLIB ten/libx265.a\nSAVE\nEND\n' $P/lib/libx265.a | ar -M
}
build_dav1d() {
  meson setup build --prefix=$P --libdir=lib --buildtype=release --default-library=static -Denable_tools=false -Denable_tests=false
  ninja -C build install
}
build_zimg() { autoreconf -fi; ./configure --prefix=$P --disable-shared; make -j$jobs; make install; }
build_ffmpeg() {
  local common=(--disable-shared --enable-static --enable-pic --disable-autodetect --disable-network --disable-doc --disable-debug
    --pkg-config-flags=--static --extra-cflags="-I$P/include")
  ./configure --prefix=$P "${common[@]}" --enable-gpl --enable-libx264 --enable-libx265 --enable-libdav1d --enable-libzimg \
    --enable-zlib --enable-v4l2-m2m --disable-ffplay --extra-ldflags="-static -L$P/lib" --extra-libs="-lstdc++ -lm"
  make -j$jobs ffmpeg ffprobe
  install -s ffmpeg ffprobe $B/out/programe/
}

# Șirurile nu depind unul de altul, deci merg în paralel și împart nucleele.
packages() { for p in "$@"; do (package "$p") || exit 1; done; }
packages zlib
jobs=$((($(nproc) + 1) / 2)) lanes=()
packages x264 x265 dav1d zimg ffmpeg & lanes+=($!)
packages openssl curl libevent transmission & lanes+=($!)
failed=; for l in "${lanes[@]}"; do wait "$l" || failed=1; done
[[ -z $failed ]] || exit 1
# Licențele pachetelor la care am renunțat nu mai au ce căuta în arhivă.
for l in $B/out/licente/*/; do grep -q "^$(basename "$l") " $here/sources.txt || rm -r "$l"; done
cp $B/sources/cacert-*.pem $B/out/programe/certificate.pem
cd $B/out/programe
for p in ffmpeg ffprobe transmission-daemon; do
  if [[ $(readelf -l $p) == *INTERP* ]]; then echo "EȘEC: $p nu e static"; exit 1; fi
done
# Fără `| grep -q`: cu pipefail, conducta închisă devreme ar da uneori eroare.
[[ $(./ffmpeg -v quiet -h encoder=libx265) == *yuv420p10le* ]] || { echo "EȘEC: libx265 fără 10 biți ar strica HDR"; exit 1; }
ls -lh
