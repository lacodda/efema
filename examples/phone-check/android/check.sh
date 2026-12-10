#!/usr/bin/env bash
# Runs the apps build.sh made on the device adb is connected to: an emulator
# whose adbd takes root, since the authority is installed the way the
# settings screen leaves it, and no screen is there to be tapped.
set -euo pipefail

parts="$(cd "$(dirname "$0")/../../.." && pwd)/target/phone-check"
app=io.github.lacodda.efema.check

adb root
adb wait-for-device

# The first user's own authorities: a file each, under the hash of its name.
authority="$parts/assets/certificates/authority.pem"
added=/data/misc/user/0/cacerts-added
name="$(openssl x509 -subject_hash_old -noout -in "$authority").0"
adb shell "mkdir -p $added"
adb push "$authority" "$added/$name"
adb shell "chown -R system:system $added && chmod 755 $added && chmod 644 $added/$name && restorecon -R $added"

# run <app> <what it has to say>
run() {
    adb uninstall "$app" > /dev/null 2>&1 || true
    adb install "$parts/$1.apk" > /dev/null
    local said
    said="$(adb shell am instrument -w "$app/.Check")"
    echo "--- $1"
    echo "$said"
    if ! grep -qF "$2" <<< "$said"; then
        adb logcat -d -t 400
        echo "the app \"$1\" did not say: $2"
        exit 1
    fi
}

adb shell 'echo "Android $(getprop ro.build.version.release), Linux $(uname -r)"'
run whole "check=passed"
for without in component kotlin keep; do
    run "$without" "check=failed: init: the app does not carry a working org.rustls.platformverifier.CertificateVerifier"
done
