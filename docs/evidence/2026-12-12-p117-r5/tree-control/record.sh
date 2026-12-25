#!/bin/sh
set -eu
test "$(id -u)" != 0
printf '%s\n' 'process purpose: static control binary and /proc/self/exe lookup' 'first and restart: legacy/{idea.md,missing.md,absent-child} and writer/{payload.tmp,renamed} forbidden controls' 'markers for pid reporting, stderr for tracer diagnostics' >purposes
sha256sum purposes control.c verify.py >registration
gcc -static -Wall -Werror -O2 control.c -o control
for p in first restart; do mkdir -p "$p/legacy" "$p/writer"; printf hello >"$p/legacy/idea.md"; done
strace -ttt -ff -o event -yy -s 0 ./control >markers 2>stderr || { head -5 stderr;exit 1; }
cat markers; cat stderr
python3 -B verify.py >summary.json; head -23 summary.json; sha256sum --check registration
