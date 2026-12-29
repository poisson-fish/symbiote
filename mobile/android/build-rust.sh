#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
: "${ANDROID_NDK_HOME:?Set ANDROID_NDK_HOME to your NDK directory}"
case $(uname) in
    Darwin) host=darwin-x86_64 ;;
    Linux) host=linux-x86_64 ;;
esac
cc="$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/$host/bin/aarch64-linux-android29-clang"
cargo build --locked -p symbiote-mobile --target aarch64-linux-android --release
mkdir -p target/mobile/android/arm64-v8a
"$cc" -shared -fPIC -Wl,-z,max-page-size=16384 -Wl,--no-undefined -o target/mobile/android/arm64-v8a/libsymbiote.so \
    mobile/android/bridge.c target/aarch64-linux-android/release/libsymbiote_mobile.a -ldl -lm -llog
