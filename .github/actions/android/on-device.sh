#!/usr/bin/env bash
# What `cargo test` runs a test program with: on the device adb is connected
# to, in the shell's own directory. adb hands back the program's exit code.
set -euo pipefail

program="$1"
shift
there=/data/local/tmp/efema
name="$(basename "$program")"
adb shell "mkdir -p $there/tmp"
adb push "$program" "$there/$name" > /dev/null
status=0
adb shell "cd $there && TMPDIR=$there/tmp RUST_BACKTRACE=1 ./$name $*" || status=$?
adb shell "rm -rf $there"
exit "$status"
