#!/usr/bin/env bash
# Build the Ferry phone app on grouchly: ./android/build.sh  ->  prints the APK path.
# The signing key lives outside the repo (secrets), made once, so updates install in place.
set -euo pipefail
cd "$(dirname "$0")"
SECRETS=/mnt/nvme-storage/repos/ferry/secrets
export ANDROID_HOME="${ANDROID_HOME:-$HOME/Android/Sdk}"
export JAVA_HOME="${JAVA_HOME:-/usr/lib/jvm/java-17-openjdk-amd64}"
export FERRY_PHONE_KEYSTORE="$SECRETS/ferry-phone.keystore"
if [ ! -f "$SECRETS/ferry-phone.keystore.pass" ]; then
  umask 077
  head -c 24 /dev/urandom | base64 | tr -d '/+=' > "$SECRETS/ferry-phone.keystore.pass"
fi
export FERRY_PHONE_KEYSTORE_PASSWORD="$(cat "$SECRETS/ferry-phone.keystore.pass")"
if [ ! -f "$FERRY_PHONE_KEYSTORE" ]; then
  "$JAVA_HOME/bin/keytool" -genkeypair -keystore "$FERRY_PHONE_KEYSTORE" -alias ferry-phone \
    -keyalg RSA -keysize 3072 -validity 10000 -dname "CN=Ferry phone" \
    -storepass "$FERRY_PHONE_KEYSTORE_PASSWORD" -keypass "$FERRY_PHONE_KEYSTORE_PASSWORD" >/dev/null
fi
GRADLE="$(ls -d "$HOME"/.gradle/wrapper/dists/gradle-8.9-bin/*/gradle-8.9 | head -1)/bin/gradle"
# Build number: commits that touched android/, plus 3 (v1 shipped as 1).
export FERRY_PHONE_VERSION=$(( $(git rev-list --count HEAD -- .) + 3 ))
# Compile in-process with scratch on nvme: grouchly's /tmp is a quota'd tmpfs that other work
# fills, and the Kotlin daemon failed there with "Disk quota exceeded" (8 Dec).
SCRATCH=/mnt/nvme-storage/ferrytest-tmp/phone-build
mkdir -p "$SCRATCH"
export TMPDIR="$SCRATCH"
"$GRADLE" -q -Djava.io.tmpdir="$SCRATCH" -Pkotlin.compiler.execution.strategy=in-process assembleRelease
OUT="$PWD/app/build/outputs/apk/release"
printf '{"versionCode": %s}\n' "$FERRY_PHONE_VERSION" > "$OUT/version.json"
echo "$OUT/app-release.apk"
