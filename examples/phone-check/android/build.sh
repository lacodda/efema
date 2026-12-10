#!/usr/bin/env bash
# Builds the check as an app: whole, and once for every step of the guide
# with that step left out. Needs the Android SDK and NDK, Gradle and Java 17, and the
# environment .github/actions/android sets for cargo.
#
#   build.sh <rust target>   the apps are in target/phone-check/*.apk
set -euo pipefail

target="${1:?usage: build.sh <rust target>}"
case "$target" in
    x86_64-linux-android) abi=x86_64 ;;
    aarch64-linux-android) abi=arm64-v8a ;;
    *) echo "no Android ABI for $target" >&2; exit 1 ;;
esac

root="$(cd "$(dirname "$0")/../../.." && pwd)"
parts="$root/target/phone-check"
rm -rf "$parts/jniLibs" "$parts/assets" "$parts"/*.apk
mkdir -p "$parts/jniLibs/$abi"

(cd "$root" && cargo build -p phone-check --lib --target "$target")
cp "$root/target/$target/debug/libphone_check.so" "$parts/jniLibs/$abi/"
sh "$root/examples/phone-check/certs.sh" "$parts/assets/certificates"

# Maven Central turns away a runner whose neighbours asked too much (429):
# that passes, and is asked again. Any other failure is the build's own.
build() {
    local log="$parts/gradle.log" attempt
    for attempt in 1 2 3 4 5; do
        gradle "$@" 2>&1 | tee "$log" && return
        grep -q "Received status code \(429\|5[0-9][0-9]\)" "$log" || return 1
        sleep $((attempt * 20))
    done
    return 1
}

for without in "" component kotlin keep; do
    build --project-dir "$root/examples/phone-check/android" --project-cache-dir "$parts/gradle" \
        --console plain --quiet ${without:+-Pwithout="$without"} assembleRelease
    cp "$parts/build-${without:-whole}/outputs/apk/release"/*.apk "$parts/${without:-whole}.apk"
done
ls -l "$parts"/*.apk
