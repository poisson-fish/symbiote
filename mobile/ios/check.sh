#!/bin/sh
# Link the unsigned app without a signing team or project generator.
set -eu
cd "$(dirname "$0")/../.."
cargo build --release --locked -p symbiote-mobile --target aarch64-apple-ios
mkdir -p target/mobile
xcrun --sdk iphoneos swiftc -parse-as-library -target arm64-apple-ios17.0 \
    -sdk "$(xcrun --sdk iphoneos --show-sdk-path)" \
    -import-objc-header mobile/bridge.h mobile/ios/Symbiote.swift \
    -L target/aarch64-apple-ios/release -lsymbiote_mobile -liconv \
    -o target/mobile/Symbiote
