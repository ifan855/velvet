#!/usr/bin/env bash
# Package the velvet Android demo APK without Gradle, without Java code.
#
# Inputs:
#   target/aarch64-linux-android/release/libvelvet_backend_android.so
#     (built by: cargo ndk -t arm64-v8a build --release -p velvet-backend-android --lib)
#   crates/velvet-backend-android/AndroidManifest.xml
#   crates/velvet/assets/            (demo HTML + fonts → APK assets/)
#
# Tools used (Android SDK build-tools + JDK keytool): aapt2, zip, zipalign,
# apksigner. No Gradle, no Java sources, no wrapper.
set -euo pipefail

SDK="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-/opt/android-sdk}}"
SO="${SO:-target/aarch64-linux-android/release/libvelvet_backend_android.so}"
ASSETS="${ASSETS:-crates/velvet/assets}"
MANIFEST="${MANIFEST:-crates/velvet-backend-android/AndroidManifest.xml}"
OUT="${OUT:-target/apk}"
APK_NAME="velvet-demo-arm64.apk"

if [[ ! -d "$SDK" ]]; then
  echo "ERROR: Android SDK not found (set ANDROID_HOME)" >&2
  exit 1
fi
BT="$(ls -d "$SDK/build-tools/"*/ 2>/dev/null | sort -V | tail -1)"
PLATFORM="$(ls -d "$SDK/platforms/android-"*/ 2>/dev/null | sort -V | tail -1)"
if [[ -z "${BT}" || -z "${PLATFORM}" ]]; then
  echo "ERROR: SDK needs build-tools and platforms installed:" >&2
  echo "  sdkmanager \"build-tools\" \"platforms;android-34\"" >&2
  exit 1
fi
if [[ ! -f "$SO" ]]; then
  echo "ERROR: missing $SO — build the android cdylib first" >&2
  exit 1
fi

echo "SDK build-tools: $BT"
AAPT2="${BT}aapt2"; ZIPALIGN="${BT}zipalign"; APKSIGNER="${BT}apksigner"

mkdir -p "$OUT/lib/arm64-v8a"
cp "$SO" "$OUT/lib/arm64-v8a/"

# Debug keystore (created once, reused).
KS="$OUT/debug.keystore"
if [[ ! -f "$KS" ]]; then
  keytool -genkeypair -keystore "$KS" -alias androiddebugkey \
    -storepass android -keypass android -keyalg RSA -validity 10000 \
    -dname "CN=Android Debug,O=Android,C=US" >/dev/null 2>&1
fi

# 1) resources.arsc + manifest + assets via aapt2.
rm -f "$OUT/base.apk"
"$AAPT2" link -o "$OUT/base.apk" \
  -I "${PLATFORM}android.jar" \
  --manifest "$MANIFEST" \
  -A "$ASSETS" \
  --min-sdk-version 24 --target-sdk-version 34 \
  --auto-add-overlay

# 2) native library — stored uncompressed so the loader can map it straight
#    from the APK (extractNativeLibs="false"; also required for devices with
#    16 KB page sizes).
( cd "$OUT" && zip -q -u -X -0 base.apk lib/arm64-v8a/$(basename "$SO") )

# 3) align (native libs page-aligned to 16 KB; other entries 4-byte) + sign.
"$ZIPALIGN" -f -P 16 4 "$OUT/base.apk" "$OUT/$APK_NAME"
"$APKSIGNER" sign --ks "$KS" --ks-pass pass:android \
  --out "$OUT/$APK_NAME" "$OUT/$APK_NAME" >/dev/null

echo "APK written: $OUT/$APK_NAME"
"$APKSIGNER" verify --print-certs "$OUT/$APK_NAME" | head -5 || true
