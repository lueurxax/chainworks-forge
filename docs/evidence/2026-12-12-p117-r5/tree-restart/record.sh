#!/bin/sh
set -eu
here="$PWD"; cd "$HOME/p117"
export RUSTUP_HOME="$PWD/rustup" CARGO_HOME="$PWD/cargo" RUSTUP_TOOLCHAIN=1.95.0
export PATH="$CARGO_HOME/bin:$PATH"
export CHAINWORKS_XCODE_CARGO_TARGET_DIR="$HOME/Library/Caches/Chainworks Forge/cargo-target/p117-e1"
export CARGO_TARGET_DIR="$CHAINWORKS_XCODE_CARGO_TARGET_DIR" CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_BUILD_JOBS=2 CHAINWORKS_CARGO_SCCACHE=0 CHAINWORKS_AUTO_CACHE_CLEANUP=0
umask 077
cd "$here"
export LANG=C.UTF-8 GIT_CONFIG_NOSYSTEM=1
sha256sum purposes driver.py peer.py audit.py "$CARGO_TARGET_DIR/debug/control-plane" >registered
rc=0
strace -ttt -ff -o event -yy -s 0 -e trace=%file,%process,%desc,%memory python3 -B driver.py >observed.log 2>stderr || rc=$?
tail -9 observed.log|cut -c1-260;tail -10 stderr |cut -c1-226; if test "$rc" != 0;then grep -E "ERROR|WARN|panicked|not found|failed|Traceback" p117-db-*/daemon.log |tail -6|cut -c1-210;fi;du -sh .;test "$rc" = 0
python3 -B audit.py >analysis.json;tail -12 analysis.json
