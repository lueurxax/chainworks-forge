#!/bin/bash
# Build the relocatable server on the packaging host, never on a user's first run.
set -euo pipefail
umask 077
version=18.7
sha=441dfae4280cae3e0425e5f876f80559fb0731c140f1aae22b3e5a54d0411bfd
dest=${1:?expected a new absolute destination}
[[ "$dest" == /* && ! -e "$dest" && ! -L "$dest" ]]
source_file=${2:-}
ssl=${FORGE_BUILD_OPENSSL_PREFIX:-/opt/homebrew/opt/openssl@3}
work=$(mktemp -d "${TMPDIR:-/tmp}/forge-pg-build.XXXXXXXX")
work=$(cd "$work" && pwd -P)
trap 'rm -rf -- "$work"' EXIT
cd "$work"
if [[ -z "$source_file" ]]; then
    source_file="$work/postgresql.tar.bz2"
    /usr/bin/curl -fSs --proto '=https' --max-time 180 "https://ftp.postgresql.org/pub/source/v$version/postgresql-$version.tar.bz2" -o "$source_file"
fi
[[ "$(/usr/bin/shasum -a 256 "$source_file" | awk '{print $1}')" == "$sha" ]]
/usr/bin/tar -xjf "$source_file"
cd "postgresql-$version"
# No dependency on a machine-wide Homebrew installation at runtime.
CONFIG_SITE=/dev/null CPPFLAGS="-I$ssl/include" LDFLAGS="-L$ssl/lib" \
    ./configure --prefix="$work/runtime" --without-readline --without-icu --with-ssl=openssl --disable-rpath
make -s -j4
make -s install
mkdir -p "$dest/bin" "$dest/lib/postgresql"
cp COPYRIGHT "$dest/"
cp "$ssl/LICENSE.txt" "$dest/OPENSSL-LICENSE.txt"
cp "$ssl/lib/libcrypto.3.dylib" "$ssl/lib/libssl.3.dylib" "$dest/lib/"
cp -R "$work/runtime/share" "$dest/"
for tool in postgres initdb pg_ctl pg_controldata pg_dump pg_restore pg_dumpall psql pg_isready; do
    cp "$work/runtime/bin/$tool" "$dest/bin/"
done
cp "$work/runtime/lib/libpq.5.dylib" "$dest/lib/"
cp "$work/runtime/lib/postgresql"/{plpgsql,dict_snowball}.dylib "$dest/lib/postgresql/"
for file in "$dest/bin/"* "$dest/lib/"*.dylib "$dest/lib/postgresql/"*.dylib; do
    prefix=@loader_path/../lib
    if [[ "$file" == *.dylib && "$file" != */lib/postgresql/* ]]; then
        prefix=@loader_path
        install_name_tool -id "$prefix/${file##*/}" "$file"
    fi
    if [[ "$file" == */lib/postgresql/* ]]; then prefix=@loader_path/..; fi
    while read -r library; do
        case "${library##*/}" in
            libpq.5.dylib|libcrypto.3.dylib|libssl.3.dylib)
                install_name_tool -change "$library" "$prefix/${library##*/}" "$file" ;;
        esac
    done < <(otool -L "$file" | tail -n +2 | awk '{print $1}')
    if otool -L "$file" | tail -n +2 | grep -vE '^[[:space:]]+(/usr/lib/|/System/Library/|@loader_path/)' ; then
        echo "foreign runtime dependency on $file" >&2
        exit 1
    fi
    codesign --force --sign - "$file"
done
printf '%s\n' "$version" > "$dest/VERSION"
printf '%s\n' "$sha" > "$dest/SOURCE_SHA256"
"$dest/bin/postgres" --version
"$dest/bin/pg_dump" --version
