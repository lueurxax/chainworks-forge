#!/bin/bash
# Called on the packaging host, before sealing the enclosing app. The launch
# service never downloads executables or discovers PostgreSQL on PATH.
set -euo pipefail
component=${1:?new packaged runtime directory}
identity=${2:?signing identity}
script_dir="$(cd "$(dirname "$0")" && pwd -P)"
scratch="$(mktemp -d "${TMPDIR:-/tmp}/forge-runtime.XXXXXXXX")"
trap 'rm -rf -- "$scratch"' EXIT
bash "$script_dir/build-forge-postgresql.sh" "$scratch/server" "${FORGE_POSTGRESQL_SOURCE:-}"
chmod -R u+rwX,go+rX,go-w "$scratch/server"
for file in "$scratch/server/bin/"* "$scratch/server/lib/"*.dylib "$scratch/server/lib/postgresql/"*.dylib; do
    /usr/bin/codesign --force --options runtime --sign "$identity" --identifier "com.chainworks.forge.postgresql.${file##*/}" "$file"
    /usr/bin/codesign --verify --strict "$file"
done
test ! -L "$component"
mkdir -p "$(dirname "$component")"
if [[ -d "$component" ]]; then
    # Only replace an output of a previous packaging phase.
    [[ "$component" == */Contents/Resources/ForgePostgreSQL && -f "$component/SOURCE_SHA256" ]]
    mv "$component" "$scratch/previous"
fi
mv "$scratch/server" "$component"
